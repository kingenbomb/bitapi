//! The privacy store must not roll back with a business database restore.
use crate::storage::{Connection, schema};
use crate::{db::*, *};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::path::Path;
mod cleanup;
pub(crate) mod inspection;
pub(crate) mod media;
pub mod package;
mod quota;
pub(crate) use quota::{Bucket, store_approval};

pub struct Vault {
    state: Mutex<(Connection, quota::Usage)>,
    postgres: Option<String>,
    media_cursor: Mutex<String>,
}
impl Vault {
    pub fn open(path: &Path, postgres: Option<&str>, reuse: bool) -> anyhow::Result<Self> {
        let mut name = path.as_os_str().to_os_string();
        name.push(".privacy.sqlite3");
        let path = Path::new(&name);
        let c = if let Some(url) = postgres {
            let c = Connection::postgres_privacy(url)?;
            if !schema::privacy_exists(&c)? {
                anyhow::ensure!(
                    !reuse && !path.try_exists()?,
                    "缺少 PostgreSQL 隐私库，请停服后使用 --import-privacy-sqlite 导入"
                );
                write(&c, schema::create_privacy)?;
            }
            c
        } else {
            let c = Connection::open(path)?;
            c.busy_timeout(Duration::from_secs(8))?;
            c.execute_batch("PRAGMA secure_delete=ON;")?;
            if scalar(&c, "PRAGMA user_version", [])? < 3 {
                write(&c, |tx| {
                    tx.execute_batch(schema::PRIVACY)?;
                    Ok(())
                })?;
            }
            c
        };
        c.execute(
            "UPDATE guard_queue SET state='retry' WHERE state='processing'",
            [],
        )?;
        c.execute(
            "UPDATE jobs SET state=CASE WHEN expires<=? THEN 'expired' ELSE 'failed' END,payload=NULL
             WHERE kind='personal' AND state IN ('queued','building')",
            [now()],
        )?;
        Ok(Self {
            state: Mutex::new((c, quota::Usage::default())),
            postgres: postgres.map(str::to_owned),
            media_cursor: Mutex::default(),
        })
    }
    pub fn run<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.accounted(|c, _| f(c))
    }
    pub(crate) fn accounted<T>(
        &self,
        f: impl FnOnce(&Connection, &mut quota::Usage) -> Result<T>,
    ) -> Result<T> {
        let mut state = self.state.lock().map_err(|_| Error::internal())?;
        let (c, usage) = &mut *state;
        if let Some(url) = &self.postgres
            && !c.is_autocommit()
        {
            *c = Connection::postgres_privacy(url)?;
            *usage = quota::Usage::default();
        }
        // The same lock serializes all vault writes. Publish counters only after commit.
        let mut pending = *usage;
        let result = f(c, &mut pending)?;
        *usage = pending;
        Ok(result)
    }
    pub fn maintain(&self, app: &App) -> Result<()> {
        quota::expire(self, now())?;
        self.run(|c| {
            write(c, |tx| {
                cleanup::pending(app, tx)?;
                media::sweep(app, tx)?;
                Ok(())
            })
        })
    }
}
pub fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}
pub fn identity(u: &Value) -> String {
    digest(&format!(
        "{}|{}|{}",
        u["id"],
        u["created_at"],
        text(&u["aff_code"])
    ))
}
fn proof(u: &Value) -> String {
    let changed = u["password_changed_at"]
        .as_i64()
        .map_or_else(|| "None".into(), |v| v.to_string());
    digest(&format!(
        "{}|{}|{}",
        identity(u),
        changed,
        text(&u["email"])
    ))
}
pub fn log(c: &Connection, who: &str, action: &str, target: &str) -> Result<()> {
    c.execute(
        "INSERT INTO audit_actions(owner,action,target,at) VALUES(?,?,?,?)",
        params![who, action, target, now()],
    )?;
    Ok(())
}
pub fn zero(c: &Connection, owner: &str) -> Result<bool> {
    Ok(scalar(
        c,
        "SELECT EXISTS(SELECT 1 FROM choices WHERE owner=? AND zero=1)",
        [owner],
    )? != 0)
}
fn summary(c: &Connection, user: &Value) -> Result<Value> {
    let owner = identity(user);
    let at = now();
    let mut items = rows(
        c,
        "SELECT id,kind,state,created,expires,items,size,downloads,proof FROM jobs WHERE owner=? AND kind NOT IN ('audit','purge') ORDER BY created DESC,rowid DESC LIMIT 50",
        [&owner],
    )?;
    let signed = proof(user);
    for row in &mut items {
        let authorized = row["proof"] == signed;
        row.as_object_mut().unwrap().remove("proof");
        if row["kind"] == "personal"
            && matches!(text(&row["state"]), "queued" | "building" | "ready")
        {
            if int(&row["expires"]) <= at {
                row["state"] = json!("expired")
            } else if !authorized {
                row["state"] = json!("revoked")
            }
        }
        row["items"] = decode(&row["items"], json!([]));
    }
    let media = one(
        c,
        "SELECT count(*) n,coalesce(sum(size),0) size FROM media WHERE owner=? AND removed IS NULL AND expires>?",
        params![owner, at],
    )?;
    let packages = scalar(
        c,
        "SELECT count(*) FROM jobs WHERE owner=? AND kind='personal' AND expires>? AND state IN ('queued','building','ready')",
        params![owner, at],
    )?;
    Ok(
        json!({"zero":zero(c,&owner)?,"jobs":items,"media_count":media["n"],"media_size":media["size"],"packages":packages}),
    )
}
pub fn handle(app: &App, c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    let u = one(
        c,
        "SELECT id,aff_code,email,created_at,password_changed_at FROM users WHERE id=?",
        [uid],
    )?;
    if u.is_null() {
        return Err(Error::unauthorized());
    }
    let owner = identity(&u);
    app.vault.accounted(|v,usage|match(cx.method.as_str(),path){
        ("GET",[])=>summary(v,&u),
        ("POST",["preview"])=>write(v,|tx|cleanup::preview(tx,&u,&cx.body,"clean")),
        ("POST",["cleanup"])=>write(v,|tx|cleanup::confirm(tx,&u,&cx.body,"clean")),
        ("PUT",["retention"])=>{
            let result=write(v,|tx|{
                let enabled=cx.body["zero"].as_bool().ok_or_else(||Error::bad("请选择零留存开关"))?;
                tx.execute("INSERT INTO choices VALUES(?,?,?) ON CONFLICT(owner) DO UPDATE SET zero=excluded.zero,changed=excluded.changed",params![owner,enabled,now()])?;
                if enabled{
                    tx.execute("DELETE FROM guard_queue WHERE owner=?",[&owner])?;
                    if tx.execute("DELETE FROM response_sessions WHERE owner=?",[&owner])?>0 {
                        usage.invalidate(Bucket::Response);
                    }
                }
                log(tx,&owner,"zero",if enabled{"True"}else{"False"})?;
                Ok(json!({"zero":enabled}))
            })?;
            // Commit the choice first. Keep the vault locked until queued and
            // running guard tasks have been cancelled, even if zero is toggled back.
            if result["zero"]==true{app.guard.forget(&owner);}
            Ok(result)
        },
        _=>Err(Error::missing())
    })
}

fn media_list(v: &Connection, owner: &str) -> Result<Vec<Value>> {
    rows(
        v,
        "SELECT name,size,expires FROM media WHERE owner=? AND removed IS NULL AND expires>? ORDER BY name",
        params![owner, now()],
    )
}
fn media_file(app: &App, name: &str) -> Result<PathBuf> {
    let (token, ext) = name.split_once('.').ok_or_else(Error::missing)?;
    if !token.starts_with("g7_")
        || token.len() != 30
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || ext.is_empty()
        || !ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(Error::missing());
    }
    let root = opt("MEDIA_DIR", "");
    let root = if root.is_empty() {
        app.cfg.path.with_file_name("media")
    } else {
        PathBuf::from(root)
    };
    if root.is_symlink() {
        return Err(Error::missing());
    }
    let file = root.join(name);
    if file.is_symlink() {
        return Err(Error::missing());
    }
    Ok(file)
}
fn read_media(file: &Path, n: i64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = vec![];
    let bad = || Error::conflict("生成媒体过大或已变化");
    if !(0..=64 * 1024 * 1024).contains(&n) {
        return Err(bad());
    }
    std::fs::File::open(file)
        .map_err(|_| bad())?
        .take(n as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| bad())?;
    if n as usize != buf.len() {
        return Err(bad());
    }
    Ok(buf)
}
