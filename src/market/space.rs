//! One budget for plugin installations, writable profiles and temporary files.
use super::*;
use std::{fs, io, time::SystemTime};
use tokio::time::Instant;

const PREFIX: &str = ".bit-api-install-";
const RUNTIME: &str = ".bit-api-runtime-";
const MARKER: &str = ".staging";
const STALE: Duration = Duration::from_secs(3600);
const INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn limit() -> u64 {
    disk::budget("PLUGIN", 2 << 30)
}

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
    let room = remaining(parent, limit)?.min(disk::plugin_available(parent));
    check(1, room)?;
    Ok((create_stage(parent)?, room))
}

fn temporary(parent: &Path, prefix: &str) -> Result<(tempfile::TempDir, fs::File)> {
    let stage = tempfile::Builder::new()
        .prefix(prefix)
        .rand_bytes(16)
        .tempdir_in(parent)
        .map_err(|_| Error::internal())?;
    let marker = fs::File::create_new(stage.path().join(MARKER)).map_err(|_| Error::internal())?;
    Ok((stage, marker))
}

fn create_stage(parent: &Path) -> Result<tempfile::TempDir> {
    let (stage, _) = temporary(parent, PREFIX)?;
    fs::create_dir(stage.path().join("bundle")).map_err(|_| Error::internal())?;
    Ok(stage)
}

// All writable children of an app share a single scan. Read-only workers do
// not create files and need neither a scan nor a write lease.
pub(super) struct RuntimeBudget {
    root: PathBuf,
    max: u64,
    sample: AsyncMutex<Option<(Instant, Result<()>)>>,
}

impl RuntimeBudget {
    pub(super) fn new(root: PathBuf, max: u64) -> Self {
        Self {
            root,
            max,
            sample: AsyncMutex::new(None),
        }
    }

    pub(super) async fn check(&self) -> Result<Instant> {
        let mut sample = self.sample.lock().await;
        if let Some((next, status)) = &*sample
            && *next > Instant::now()
        {
            return status.clone().map(|_| *next);
        }
        let root = self.root.clone();
        let max = self.max;
        let status = tokio::task::spawn_blocking(move || {
            if root.is_symlink()
                || disk::plugin_available(&root) == 0
                || !remaining(&root, max).is_ok_and(|room| room > 0)
            {
                return Err(Error::new(
                    StatusCode::INSUFFICIENT_STORAGE,
                    "插件存储空间不足或无法核对用量，可写插件已暂停".into(),
                )
                .with_code("storage_capacity"));
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::internal())?;
        let next = Instant::now() + INTERVAL;
        *sample = Some((next, status.clone()));
        status.map(|_| next)
    }

    pub(super) async fn scratch(&self) -> Result<Scratch> {
        self.check().await?;
        let (dir, marker) = temporary(&self.root, RUNTIME)?;
        marker.try_lock().map_err(|_| Error::internal())?;
        let path = dir.path().join("scratch");
        fs::create_dir(&path).map_err(|_| Error::internal())?;
        Ok(Scratch {
            path,
            _lock: marker,
            dir,
        })
    }
}

// The worker only has access to scratch/, never to its lease marker.
pub(super) struct Scratch {
    pub path: PathBuf,
    _lock: fs::File,
    dir: tempfile::TempDir,
}

impl Scratch {
    pub(super) fn close(self) {
        if discard(&self.dir.keep()).is_err() {
            eprintln!("插件临时目录清理未完成，将在租期结束后重试");
        }
    }
}

pub(super) async fn verify(root: &Path, limit: u64) -> Result<()> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        remaining(&root, limit)?;
        if disk::plugin_available(&root) == 0 {
            return Err(Error::conflict("磁盘预留空间不足，已停止安装"));
        }
        Ok(())
    })
    .await
    .map_err(|_| Error::internal())?
}

fn marked(path: &Path) -> io::Result<bool> {
    let owned_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(PREFIX).or_else(|| s.strip_prefix(RUNTIME)))
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|c| c.is_ascii_alphanumeric()));
    if !owned_name || !fs::symlink_metadata(path)?.is_dir() {
        return Ok(false);
    }
    let marker = fs::symlink_metadata(path.join(MARKER))?;
    Ok(marker.is_file() && marker.len() == 0)
}

/// Backup filter for direct children of the plugin store. A matching scratch
/// directory can disappear between read_dir and either metadata check.
pub fn is_transient_directory(path: &Path) -> bool {
    marked(path).unwrap_or_else(|error| {
        error.kind() == io::ErrorKind::NotFound
            && fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    })
}

// Keep the ownership marker until the bulky payload is gone. A failed or
// interrupted removal can then be retried and stays out of recovery backups.
fn discard(path: &Path) -> io::Result<()> {
    for name in ["scratch", "bundle"] {
        let child = path.join(name);
        if let Ok(info) = fs::symlink_metadata(&child)
            && !info.is_dir()
        {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        if let Err(error) = fs::remove_dir_all(child)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    fs::remove_dir_all(path)
}

fn prune(parent: &Path, at: SystemTime) -> io::Result<()> {
    let mut result = Ok(());
    for entry in fs::read_dir(parent)? {
        let path = entry?.path();
        if marked(&path).unwrap_or(false)
            && let Ok(marker) = fs::File::options()
                .read(true)
                .write(true)
                .open(path.join(MARKER))
            && at
                .duration_since(marker.metadata()?.modified()?)
                .is_ok_and(|age| age >= STALE)
            && marker.try_lock().is_ok()
        {
            // One busy or damaged directory must not block all later leases.
            if let Err(error) = discard(&path) {
                result = Err(error);
            }
        }
    }
    result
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
        eprintln!("无法清理插件暂存目录");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn active_scratch_is_never_pruned_but_an_abandoned_lease_expires() -> Result<()> {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path();
        let budget = RuntimeBudget::new(root.to_owned(), 128);
        let scratch = budget.scratch().await?;
        let dir = scratch.path.parent().unwrap().to_owned();
        assert!(is_transient_directory(&dir));
        let at = fs::metadata(dir.join(MARKER)).unwrap().modified().unwrap();
        prune(root, at + STALE).unwrap();
        assert!(scratch.path.exists());
        drop(scratch._lock);
        assert_eq!(scratch.dir.keep(), dir);
        prune(root, at).unwrap();
        assert!(dir.is_dir());
        prune(root, at + STALE).unwrap();
        assert!(!dir.exists());
        assert!(is_transient_directory(&dir));
        assert!(!is_transient_directory(&root.join("fingerprint-data")));
        Ok(())
    }

    #[test]
    fn failed_removal_leaves_its_marker_but_does_not_block_other_leases() {
        let root = tempfile::tempdir().unwrap();
        let blocked = create_stage(root.path()).unwrap().keep();
        fs::write(blocked.join("scratch"), b"busy").unwrap();
        let other = create_stage(root.path()).unwrap().keep();
        let at = SystemTime::now() + STALE + Duration::from_secs(10);
        assert!(prune(root.path(), at).is_err());
        assert!(marked(&blocked).unwrap());
        assert!(!other.exists());
    }

    #[test]
    fn upgrade_counts_old_files_and_only_expired_owned_staging_is_removed() -> Result<()> {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path();
        let old = root.join("0123456789abcdef0123456789abcdef");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("profile"), b"keep").unwrap();
        let unmarked = root.join(format!("{PREFIX}abcdefghijklmnop"));
        fs::create_dir(&unmarked).unwrap();
        assert!(!is_transient_directory(&unmarked));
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
