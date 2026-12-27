//! Local archives never go to an external registry. Preview stores compressed bytes for ten minutes.
use super::*;
use bytes::Bytes;
use catalog::Release;
use std::{
    collections::HashSet,
    fs,
    io::{Cursor, Read, Write},
};
pub(super) struct Staged {
    pub expires: i64,
    owner: i64,
    release: Release,
    data: Bytes,
}
fn invalid() -> Error {
    Error::bad("压缩包损坏、含链接、重复路径或不安全的文件名")
}
struct Contents {
    names: HashSet<String>,
    files: Vec<(String, Vec<u8>)>,
    size: usize,
}
impl Contents {
    fn add(&mut self, path: &str, source: impl Read) -> Result<()> {
        if path.len() > 512
            || path.contains([':', '\\', '\0'])
            || path.split('/').any(|v| {
                matches!(
                    v.to_ascii_lowercase().as_str(),
                    "" | "." | ".." | "node_modules" | ".git"
                ) || v.ends_with([' ', '.'])
            })
            || !self.names.insert(path.to_lowercase())
            || self.files.len() >= 6000
        {
            return Err(invalid());
        }
        let mut buf = Vec::new();
        source
            .take((24 << 20) + 1)
            .read_to_end(&mut buf)
            .map_err(|_| invalid())?;
        self.size += buf.len();
        if self.size > 96 << 20 || buf.len() > 24 << 20 {
            return Err(invalid());
        }
        self.files.push((path.to_owned(), buf));
        Ok(())
    }
}
pub(super) fn unpack(data: &[u8], output: Option<(&Path, u64)>) -> Result<Value> {
    let mut list = Contents {
        names: HashSet::new(),
        files: Vec::new(),
        size: 0,
    };
    if data.starts_with(b"PK\x03\x04") {
        let mut z = zip::ZipArchive::new(Cursor::new(data)).map_err(|_| invalid())?;
        if z.len() > 6000 {
            return Err(invalid());
        }
        let mut ranges = std::collections::BTreeMap::new();
        for i in 0..z.len() {
            let file = z.by_index(i).map_err(|_| invalid())?;
            let start = file.data_start();
            let end = start
                .checked_add(file.compressed_size())
                .ok_or_else(invalid)?;
            if end > data.len() as u64
                || ranges
                    .range(..end)
                    .next_back()
                    .is_some_and(|(_, last)| *last > start)
            {
                return Err(invalid());
            }
            if end > start {
                ranges.insert(start, end);
            }
            if file.is_symlink() || file.enclosed_name().is_none() || file.encrypted() {
                return Err(invalid());
            }
            if !file.is_dir() {
                let path = file.name().to_owned();
                list.add(&path, file)?;
            }
        }
    } else if data.starts_with(b"\x1f\x8b") {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(data));
        for (index, file) in tar.entries().map_err(|_| invalid())?.enumerate() {
            let f = file.map_err(|_| invalid())?;
            if index > 6000 {
                return Err(invalid());
            }
            if f.header().entry_type().is_dir() {
                continue;
            }
            if !f.header().entry_type().is_file() {
                return Err(invalid());
            }
            let name = f
                .path()
                .map_err(|_| invalid())?
                .to_str()
                .ok_or_else(invalid)?
                .to_owned();
            list.add(name.strip_prefix("./").unwrap_or(&name), f)?;
        }
    } else {
        return Err(Error::bad("请选择 ZIP、TGZ 或 TAR.GZ 插件包"));
    }
    if let Some((_, room)) = output {
        space::check(list.size as u64, room)?;
    }
    let prefix = if list.names.contains("package.json") {
        String::new()
    } else {
        let name = &list.files.first().ok_or_else(invalid)?.0;
        format!("{}/", name.split_once('/').ok_or_else(invalid)?.0)
    };
    let mut manifest = None;
    for (path, buf) in list.files {
        let name = path.strip_prefix(&prefix).ok_or_else(invalid)?;
        if name == "package.json" {
            if buf.len() > 512 << 10 {
                return Err(invalid());
            }
            manifest = Some(serde_json::from_slice::<Value>(&buf).map_err(|_| invalid())?);
        }
        if let Some((r, _)) = output {
            let dest = r.join("package").join(name);
            fs::create_dir_all(dest.parent().ok_or_else(invalid)?).map_err(|_| invalid())?;
            fs::File::create_new(dest)
                .and_then(|mut f| f.write_all(&buf))
                .map_err(|_| invalid())?;
        }
    }
    manifest.ok_or_else(|| Error::bad("缺少 package.json"))
}
pub(crate) async fn preview(app: &App, uid: i64, data: Bytes) -> Result<Value> {
    if data.is_empty() || data.len() > 12 << 20 {
        return Err(Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "请选择不超过 12 MiB 的插件包".into(),
        ));
    }
    let (mut release, data) = tokio::task::spawn_blocking(move || {
        let info = unpack(&data, None)?;
        let name = required(&info, "name")?;
        let mut meta = catalog::entry(&format!("upload:{name}"), &info["magpie"]);
        if meta["kind"] == "unknown" {
            let tags = format!("{} {}", name, info["keywords"]);
            if tags.contains("tools") || tags.contains("opencode-tool") {
                meta["kind"] = json!("tools")
            } else if !info["magpie"].is_object()
                && !tags.contains("opencode")
                && !tags.contains("magpie")
            {
                return Err(Error::bad("缺少插件清单"));
            }
        }
        meta["integrity"] = json!(integrity(&data));
        meta["source"] = json!("upload");
        meta["size"] = json!(data.len());
        let r = catalog::release(meta, &info, String::new())?;
        Ok::<_, Error>((r, data))
    })
    .await
    .map_err(|_| invalid())??;
    runtime::node().await?;
    if release.deps != json!({}) && !runtime::bun().await {
        return Err(Error::conflict("安装依赖需要 Bun"));
    }
    let package = required(&release.meta, "package")?.to_owned();
    let old = app.db.run(move |c| prior(c, &package)).await?;
    if !old["integrity"].is_null() && old["kind"] != release.meta["kind"] {
        return Err(Error::conflict("不能变更插件类型"));
    }
    release.meta["previous"] = old["integrity"].clone();
    release.meta["previous_version"] = old["version"].clone();
    let preview = release.meta.clone();
    let mut list = app.market.staged.lock().map_err(|_| Error::internal())?;
    list.retain(|s| {
        s.expires > now() && (s.owner != uid || s.release.meta["integrity"] != preview["integrity"])
    });
    if list.len() >= 4 {
        list.remove(0);
    }
    list.push(Staged {
        owner: uid,
        release,
        data,
        expires: now() + 600,
    });
    Ok(preview)
}
pub(super) fn take(app: &App, uid: i64, b: &Value) -> Result<(Release, Vec<u8>)> {
    let mut list = app.market.staged.lock().map_err(|_| Error::internal())?;
    let i = list
        .iter()
        .position(|s| {
            s.owner == uid
                && s.expires > now()
                && ["version", "package", "integrity", "previous"]
                    .iter()
                    .all(|k| b[*k] == s.release.meta[*k])
        })
        .ok_or_else(|| Error::conflict("本地包已失效，请重新上传"))?;
    let item = list.remove(i);
    Ok((item.release, item.data.to_vec()))
}
