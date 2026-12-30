use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
fn invalid() -> Error {
    Error::upstream("插件进程终止或响应格式不正确")
}
pub(super) fn command(program: &str) -> Command {
    // Resolve tools before clearing the child environment (Docker installs in /usr/local/bin).
    #[cfg(unix)]
    let program = std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(program))
                .find(|path| path.is_file())
        })
        .unwrap_or_else(|| program.into());
    let mut p = Command::new(program);
    p.kill_on_drop(true).env_clear().stderr(Stdio::null());
    for name in ["WINDIR", "SYSTEMROOT", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(name) {
            p.env(name, v);
        }
    }
    #[cfg(windows)]
    p.creation_flags(0x08000000);
    p
}
pub(super) async fn node() -> Result<()> {
    if timeout(
        Duration::from_secs(4),
        command("node").arg("--version").output(),
    )
    .await
    .is_ok_and(|r| r.is_ok_and(|v| v.status.success() && v.stdout.starts_with(b"v24.")))
    {
        Ok(())
    } else {
        Err(Error::conflict("插件运行需要 Node.js 24"))
    }
}
pub(super) async fn bun() -> bool {
    timeout(
        Duration::from_secs(4),
        command("bun").arg("--version").output(),
    )
    .await
    .is_ok_and(|r| r.is_ok_and(|v| v.status.success()))
}
pub(super) struct Worker {
    child: JoinHandle<Result<()>>,
    stop: oneshot::Sender<()>,
    budget: Option<Arc<space::RuntimeBudget>>,
    writer: ChildStdin,
    reader: BufReader<ChildStdout>,
    seq: u64,
}

// A delayed middleware callback may arrive after a package upgrade cleared
// the map. Reuse the process only for its exact bundle, even for equal versions.
pub(super) struct CachedWorker {
    bundle: String,
    worker: Worker,
}

fn writable(p: &mut Command, data: &Path, scratch: &space::Scratch) -> Result<()> {
    if data.is_symlink() {
        return Err(invalid());
    }
    std::fs::create_dir_all(data).map_err(|_| invalid())?;
    p.arg(format!("--allow-fs-read={}", data.display()))
        .arg(format!("--allow-fs-write={}", data.display()))
        .arg(format!("--allow-fs-read={}", scratch.path.display()))
        .arg(format!("--allow-fs-write={}", scratch.path.display()))
        .env("HOME", data)
        .env("USERPROFILE", data);
    for name in ["TMP", "TEMP", "TMPDIR", "XDG_CACHE_HOME"] {
        p.env(name, &scratch.path);
    }
    Ok(())
}

// A page service can write without receiving an RPC. Supervise until the
// process exits, even if its caller is idle. Reap before removing scratch.
async fn supervise(
    mut child: Child,
    stop: oneshot::Receiver<()>,
    budget: Option<Arc<space::RuntimeBudget>>,
    scratch: Option<space::Scratch>,
) -> Result<()> {
    let result = tokio::select! {
        status = child.wait() => status.map(|_| ()).map_err(|_| invalid()),
        _ = stop => child.kill().await.map_err(|_| invalid()),
        _ = async {
            if let Some(budget) = &budget {
                while let Ok(next) = budget.check().await {
                    tokio::time::sleep_until(next).await;
                }
            }
        }, if budget.is_some() => {
            eprintln!("插件存储空间不足或无法核对用量，已停止可写插件进程");
            child.kill().await.map_err(|_| invalid())
        }
    };
    if let Some(dir) = scratch {
        let _ = tokio::task::spawn_blocking(move || dir.close()).await;
    }
    result
}

impl Worker {
    pub(super) async fn stop(self) -> Result<()> {
        let _ = self.stop.send(());
        self.child.await.map_err(|_| invalid())?
    }
    pub(super) fn alive(&self) -> bool {
        !self.child.is_finished()
    }
    pub(super) async fn admit(&self) -> Result<()> {
        if let Some(budget) = &self.budget {
            budget.check().await?;
        }
        Ok(())
    }
    pub(super) async fn start(
        app: &App,
        base: &Path,
        kind: &str,
        remote: &str,
        profile: bool,
    ) -> Result<Self> {
        node().await?;
        let page = kind == "fingerprint";
        let provider = kind == "provider";
        let core = std::path::absolute(app.cfg.assets.join("core")).map_err(|_| invalid())?;
        let script = core.join(if page {
            "magpie_page.mjs"
        } else if provider {
            "magpie_worker.mjs"
        } else {
            "magpie_extension.mjs"
        });
        if !script.is_file() || script.is_symlink() {
            return Err(Error::conflict("缺少插件运行文件"));
        }
        let mut p = command("node");
        let root = std::path::absolute(base).map_err(|_| invalid())?;
        p.current_dir(&root)
            .args([
                "--permission",
                "--no-warnings",
                "--experimental-transform-types",
                "--max-old-space-size=256",
            ])
            .arg(format!("--allow-fs-read={}", root.display()))
            .arg(format!("--allow-fs-read={}", script.display()));
        if provider {
            p.arg(format!(
                "--allow-fs-read={}",
                core.join("magpie_login.mjs").display()
            ));
        }
        let data = if page {
            store(app)?.join("fingerprint-data")
        } else {
            root.join(format!("profile-{}", hash(remote)))
        };
        let (budget, scratch) = if profile || page {
            let parent = store(app)?;
            let budget = app
                .market
                .runtime_budget
                .get_or_init(|| Arc::new(space::RuntimeBudget::new(parent, space::limit())));
            let scratch = budget.scratch().await?;
            writable(&mut p, &data, &scratch)?;
            (Some(budget.clone()), Some(scratch))
        } else {
            (None, None)
        };
        p.arg(script).arg(root);
        if !page {
            p.arg(if provider { remote } else { kind });
        }
        if profile || page {
            p.arg(&data);
        }
        let mut child = p
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| invalid())?;
        let reader = BufReader::new(child.stdout.take().ok_or_else(invalid)?);
        let writer = child.stdin.take().ok_or_else(invalid)?;
        let (stop, signal) = oneshot::channel();
        let child = tokio::spawn(supervise(child, signal, budget.clone(), scratch));
        Ok(Self {
            child,
            stop,
            budget,
            writer,
            reader,
            seq: 0,
        })
    }
    pub(super) async fn line(&mut self) -> Result<Value> {
        let mut buf = vec![];
        let n = (&mut self.reader)
            .take((8 << 20) + 1)
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|_| invalid())?;
        if n == 0 || n > 8 << 20 {
            return Err(invalid());
        }
        serde_json::from_slice(&buf).map_err(|_| invalid())
    }
    pub(super) async fn write(&mut self, mut req: Value, secs: u64) -> Result<()> {
        self.admit().await?;
        self.seq += 1;
        req["timeout"] = json!(secs);
        self.command(json!({"id":self.seq,"request":req})).await
    }
    pub(super) async fn grant_dispatch(&mut self, dispatched: impl FnOnce()) -> Result<()> {
        // Continue the current RPC without incrementing its sequence. Once
        // the grant is written, settle RPM before yielding to cancellation.
        self.command(json!({"dispatch":self.seq})).await?;
        dispatched();
        Ok(())
    }
    async fn command(&mut self, frame: Value) -> Result<()> {
        let mut payload = serde_json::to_vec(&frame).map_err(|_| invalid())?;
        drop(frame);
        payload.push(b'\n');
        self.writer
            .write_all(&payload)
            .await
            .map_err(|_| invalid())?;
        Ok(())
    }
    pub(super) async fn frame(&mut self, rejection: impl FnOnce(bool)) -> Result<Value> {
        let v = self.line().await?;
        if v["id"] != self.seq {
            return Err(invalid());
        }
        if let Some(code) = v["error"].as_u64() {
            let error = Error::new(
                match code {
                    400 => StatusCode::BAD_REQUEST,
                    401 => StatusCode::UNAUTHORIZED,
                    402 if v["upstream_http"] == true => StatusCode::PAYMENT_REQUIRED,
                    403 => StatusCode::FORBIDDEN,
                    409 => StatusCode::CONFLICT,
                    422 => StatusCode::UNPROCESSABLE_ENTITY,
                    429 => StatusCode::TOO_MANY_REQUESTS,
                    _ => StatusCode::BAD_GATEWAY,
                },
                "插件执行失败，请检查授权和输入".into(),
            );
            return Err(if v["upstream_http"] == true {
                rejection(v["credential_matches"] == true);
                let error = error.with_upstream_http();
                if code == 429 {
                    error.with_retry_until(gateway::cooldown::from_hints(
                        |name| v["limits"][name].as_str(),
                        now(),
                    ))
                } else {
                    error
                }
            } else {
                error
            });
        }
        Ok(v)
    }
    pub(super) async fn invoke(&mut self, req: Value, secs: u64) -> Result<Value> {
        timeout(Duration::from_secs(secs + 1), async {
            self.write(req, secs).await?;
            let v = self.frame(|_| {}).await?;
            v.get("result").cloned().ok_or_else(invalid)
        })
        .await
        .map_err(|_| Error::upstream("插件响应超时"))?
    }
}
pub(super) async fn worker(app: &App, p: &Value) -> Result<Worker> {
    let kind = p["kind"].as_str().unwrap_or("provider");
    let profile = p["methods"]
        .as_array()
        .is_some_and(|a| a.iter().any(|m| m["type"] == "oauth"));
    Worker::start(app, &root(app, p)?, kind, text(&p["remote"]), profile).await
}
pub(super) async fn invoke(app: &App, p: &Value, request: Value, secs: u64) -> Result<Value> {
    let id = p["id"]
        .as_str()
        .or_else(|| p["package"].as_str())
        .ok_or_else(invalid)?;
    let bundle = required(p, "bundle")?;
    let slot = app
        .market
        .workers
        .lock()
        .await
        .entry(id.to_string())
        .or_default()
        .clone();
    let mut guard = slot.lock().await;
    let mut cached = match guard.take() {
        Some(w) if w.bundle == bundle && w.worker.alive() => w,
        _ => CachedWorker {
            bundle: bundle.to_owned(),
            worker: worker(app, p).await?,
        },
    };
    let result = cached.worker.invoke(request, secs).await?;
    *guard = Some(cached);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_writer_is_stopped_and_only_its_scratch_is_reclaimed() -> Result<()> {
        let parent = tempfile::tempdir().unwrap();
        let profile = parent.path().join("fingerprint-data");
        let budget = Arc::new(space::RuntimeBudget::new(parent.path().to_owned(), 8));
        let scratch = budget.scratch().await?;
        let dir = scratch.path.parent().unwrap().to_owned();
        let mut p = command("node");
        p.arg("--permission");
        writable(&mut p, &profile, &scratch)?;
        let child = p
            .arg("-e")
            .arg(
                r#"
            const fs = require("node:fs"), path = require("node:path");
            fs.writeFileSync(path.join(process.env.HOME, "settings"), "keep");
            fs.writeFileSync(path.join(process.env.XDG_CACHE_HOME, "cache"), "abc");
            fs.writeFileSync(path.join(require("node:os").tmpdir(), "tmp"), "x");
            setInterval(() => {}, 10000);
        "#,
            )
            .spawn()
            .unwrap();
        let (_stop, signal) = oneshot::channel();
        timeout(
            Duration::from_secs(10),
            supervise(child, signal, Some(budget.clone()), Some(scratch)),
        )
        .await
        .unwrap()?;
        assert_eq!(std::fs::read(profile.join("settings")).unwrap(), b"keep");
        assert!(!dir.exists());
        assert_eq!(
            budget.check().await.unwrap_err().0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        Ok(())
    }
}
