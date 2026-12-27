//! One budget for uploaded, registry and automatic plugin installations.
use super::*;
use std::{fs, io, time::SystemTime};

const PREFIX: &str = ".bit-api-install-";
const MARKER: &str = ".staging";
const STALE: Duration = Duration::from_secs(3600);

pub(super) fn check(size: u64, room: u64) -> Result<()> {
    if size > room {
        return Err(Error::conflict(
            "插件目录容量或磁盘可用空间不足，已停止安装",
        ));
    }
    Ok(())
}

// Count regular files, including previous versions and profile data. Never walk
// symlinks (Bun can create symlinks in node_modules/.bin).
fn remaining(root: &Path, mut room: u64) -> Result<u64> {
    let unreadable = |_| Error::conflict("无法核对插件目录用量，已停止安装");
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound && dir != root => continue,
            Err(e) => return Err(unreadable(e)),
        };
        for entry in entries {
            let entry = entry.map_err(unreadable)?;
            let info = match entry.metadata() {
                Ok(info) => info,
                // Bun moves cache entries while installation is running.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(unreadable(e)),
            };
            if info.is_dir() {
                dirs.push(entry.path());
            } else if info.is_file() {
                check(info.len(), room)?;
                room -= info.len();
            }
        }
    }
    Ok(room)
}

pub(super) fn stage(parent: &Path, limit: u64) -> Result<(tempfile::TempDir, u64)> {
    check(1, limit)?;
    fs::create_dir_all(parent).map_err(|_| Error::internal())?;
    let room = remaining(parent, limit)?.min(disk::available(parent));
    check(1, room)?;
    Ok((create_stage(parent)?, room))
}

fn create_stage(parent: &Path) -> Result<tempfile::TempDir> {
    let stage = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(16)
        .tempdir_in(parent)
        .map_err(|_| Error::internal())?;
    fs::File::create_new(stage.path().join(MARKER)).map_err(|_| Error::internal())?;
    fs::create_dir(stage.path().join("bundle")).map_err(|_| Error::internal())?;
    Ok(stage)
}

pub(super) async fn verify(root: &Path, limit: u64) -> Result<()> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        remaining(&root, limit)?;
        if disk::available(&root) == 0 {
            return Err(Error::conflict("磁盘预留空间不足，已停止安装"));
        }
        Ok(())
    })
    .await
    .map_err(|_| Error::internal())?
}

// Only our own interrupted staging areas are disposable. A committed bundle
// uses a different name and leaves the marker behind in its temporary parent.
fn prune(parent: &Path, at: SystemTime) -> io::Result<()> {
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix(PREFIX)) else {
            continue;
        };
        if id.len() != 16
            || !id.bytes().all(|c| c.is_ascii_alphanumeric())
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let path = entry.path();
        if let Ok(marker) = fs::symlink_metadata(path.join(MARKER))
            && marker.is_file()
            && marker.len() == 0
            && at
                .duration_since(marker.modified()?)
                .is_ok_and(|age| age >= STALE)
        {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

pub(super) async fn cleanup(app: &App) {
    let Ok(_guard) = app.market.installing.try_lock() else {
        return;
    };
    let Ok(parent) = store(app) else { return };
    if parent.is_dir()
        && !matches!(
            tokio::task::spawn_blocking(move || prune(&parent, SystemTime::now())).await,
            Ok(Ok(()))
        )
    {
        eprintln!("无法清理插件安装暂存目录");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_counts_old_files_and_only_expired_owned_staging_is_removed() -> Result<()> {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path();
        let old = root.join("0123456789abcdef0123456789abcdef");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("profile"), b"keep").unwrap();
        let unmarked = root.join(format!("{PREFIX}abcdefghijklmnop"));
        fs::create_dir(&unmarked).unwrap();
        fs::write(unmarked.join("manual"), b"x").unwrap();
        assert_eq!(remaining(root, 5)?, 0);
        assert!(stage(root, 5).is_err());
        let pending = create_stage(root)?.keep();
        fs::write(pending.join("bundle/partial"), b"abc").unwrap();
        assert!(remaining(root, 7).is_err());
        let start = fs::metadata(pending.join(MARKER))
            .unwrap()
            .modified()
            .unwrap();
        prune(root, start).unwrap();
        assert!(pending.exists());
        prune(root, start + STALE).unwrap();
        assert!(!pending.exists());
        assert_eq!(fs::read(old.join("profile")).unwrap(), b"keep");
        assert_eq!(fs::read(unmarked.join("manual")).unwrap(), b"x");
        Ok(())
    }

    #[test]
    fn upload_respects_the_expanded_size_before_writing() -> Result<()> {
        use std::io::Write;

        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, data) in [("package.json", "{}"), ("index.js", "demo")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let data = zip.finish().unwrap().into_inner();
        let dir = tempfile::tempdir().unwrap();
        assert!(upload::unpack(&data, Some((dir.path(), 5))).is_err());
        assert!(!dir.path().join("package").exists());
        upload::unpack(&data, Some((dir.path(), 6)))?;
        assert_eq!(remaining(dir.path(), 6)?, 0);
        Ok(())
    }
}
