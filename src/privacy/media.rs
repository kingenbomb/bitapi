//! Short-lived bearer URLs for generated output. Only a registered, live name can resolve to a file.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs::File, io::Write};

const DEFAULT_BYTES: u64 = 1 << 30;
const MAX_FILES: i64 = 16_384;
// removed=-1 is a private reservation, never a downloadable or exportable link.
// On interruption the regular expiry sweep reclaims it even after a restart.
const WRITE_LEASE: i64 = 300;

pub(crate) async fn serve(app: &App, req: Request) -> Result<Response> {
    let name = req
        .uri()
        .path()
        .trim_start_matches("/media/gen/")
        .to_owned();
    let path = media_file(app, &name)?;
    let a = app.clone();
    let file = path.clone();
    tokio::task::spawn_blocking(move||a.vault.run(|c|{
        let size=scalar(c,"SELECT coalesce(max(size),-1) FROM media WHERE name=? AND expires>? AND removed IS NULL",params![name,now()])?;
        if size<0||!file.metadata().is_ok_and(|m|m.is_file()&&m.len()==size as u64){return Err(Error::missing())}
        Ok(())
    })).await.map_err(|_|Error::internal())??;
    let mut response = tower_http::services::ServeFile::new(path)
        .try_call(req)
        .await
        .map_err(|_| Error::missing())?
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

fn extension(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else if b.starts_with(b"GIF89a") || b.starts_with(b"GIF87a") {
        Some("gif")
    } else if b.get(4..8) == Some(b"ftyp") {
        Some("mp4")
    } else if b.starts_with(b"\x1aE\xdf\xa3") {
        Some("webm")
    } else {
        None
    }
}
fn room(v: &Connection, size: u64, limit: u64) -> Result<Option<u64>> {
    // Count reservations and expired / revoked files until unlink succeeds.
    let row = one(
        v,
        "SELECT count(*) AS files,coalesce(sum(size),0) AS used,
            coalesce(sum(CASE WHEN removed=-1 THEN size ELSE 0 END),0) AS pending FROM media",
        [],
    )?;
    let used = int(&row["used"]) as u64;
    if int(&row["files"]) >= MAX_FILES || size > limit.saturating_sub(used) {
        return Ok(None);
    }
    Ok(Some(size.saturating_add(int(&row["pending"]) as u64)))
}

fn reserve(v: &Connection, path: &Path, name: &str, owner: &str, size: u64) -> Result<File> {
    // Claim only an unused name. No payload is written until the reservation commits.
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let handle = options.open(path).map_err(|_| Error::internal())?;
    if let Err(e) = v.execute(
        "INSERT INTO media(name,owner,expires,size,removed) VALUES(?,?,?,?,-1)",
        params![name, owner, now() + WRITE_LEASE, size],
    ) {
        drop(handle);
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(handle)
}

fn store(app: &App, owner: &str, data: &[u8], ttl: i64, limit: u64) -> Result<String> {
    let ext = extension(data).ok_or_else(Error::missing)?;
    let size = data.len() as u64;
    if size > limit {
        return Err(Error::missing());
    }
    let name = format!("g7_{}.{ext}", crate::identifiers::random(20));
    let file = media_file(app, &name)?;
    let parent = file.parent().ok_or_else(Error::internal)?;
    std::fs::create_dir_all(parent).map_err(|_| Error::internal())?;
    // Check and reserve under the same per-instance lock, then release it for file IO.
    let mut out = app.vault.run(|v| {
        if zero(v, owner)? {
            return Err(Error::missing());
        }
        let needed = match room(v, size, limit)? {
            Some(needed) => needed,
            None => {
                sweep(app, v)?;
                room(v, size, limit)?.ok_or_else(Error::missing)?
            }
        };
        if !crate::disk::has_space(parent, needed) {
            return Err(Error::missing());
        }
        reserve(v, &file, &name, owner, size)
    })?;
    let written = out.write_all(data);
    drop(out);
    app.vault.run(|v| {
        if written.is_ok() && !zero(v, owner)? {
            if v.execute(
                "UPDATE media SET removed=NULL,expires=? WHERE name=? AND removed=-1",
                params![now().saturating_add(ttl), name],
            )? == 1
            {
                return Ok(name);
            }
        } else {
            v.execute(
                "UPDATE media SET expires=0 WHERE name=? AND removed=-1",
                [&name],
            )?;
            sweep(app, v)?;
        }
        Err(Error::missing())
    })
}
async fn fetch(raw: &str) -> Result<Vec<u8>> {
    let uri = url::Url::parse(raw).map_err(|_| Error::missing())?;
    let response = outbound::public_client(&uri)
        .await?
        .get(uri)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|_| Error::missing())?;
    if !response.status().is_success() || response.content_length().is_some_and(|n| n > 64 << 20) {
        return Err(Error::missing());
    }
    outbound::read_response(response).await
}
pub(crate) async fn publish(app: &App, uid: i64, reply: &mut Value, want_base64: bool) {
    let Some(items) = reply["data"].as_array_mut() else {
        return;
    };
    let ttl = opt("MEDIA_TTL", "1800").parse::<i64>().unwrap_or(1800);
    let Ok((owner, site)) = app
        .db
        .run(move |c| {
            let u = one(
                c,
                "SELECT id,created_at,aff_code FROM users WHERE id=?",
                [uid],
            )?;
            if u.is_null() {
                return Err(Error::missing());
            }
            Ok((
                identity(&u),
                text(&mail::config(c)?["site_url"])
                    .trim_end_matches('/')
                    .to_owned(),
            ))
        })
        .await
    else {
        return;
    };
    let limit = crate::disk::budget("MEDIA", DEFAULT_BYTES);
    let retain = ttl > 0
        && limit > 0
        && app
            .vault
            .run(|v| zero(v, &owner))
            .is_ok_and(|disabled| !disabled);
    if !retain && !want_base64 {
        return;
    }
    for item in items.iter_mut().take(16) {
        let Some(url) = item["url"].as_str() else {
            continue;
        };
        let Ok(data) = fetch(url).await else { continue };
        if extension(&data).is_none() {
            continue;
        }
        if want_base64 {
            item.as_object_mut().unwrap().remove("url");
            item["b64_json"] = json!(STANDARD.encode(&data));
        }
        if retain {
            let (a, o) = (app.clone(), owner.clone());
            if let Ok(Ok(name)) =
                tokio::task::spawn_blocking(move || store(&a, &o, &data, ttl, limit)).await
                && !want_base64
            {
                item["url"] = json!(format!("{site}/media/gen/{name}"))
            }
        }
    }
}
pub(super) fn sweep(app: &App, c: &Connection) -> Result<()> {
    let mut cursor = app
        .vault
        .media_cursor
        .lock()
        .map_err(|_| Error::internal())?;
    sweep_files(c, &mut cursor, |name| media_file(app, name))
}

fn sweep_files(
    c: &Connection,
    cursor: &mut String,
    resolve: impl Fn(&str) -> Result<PathBuf>,
) -> Result<()> {
    // Rotate past locked files without increasing the per-sweep IO under the vault lock.
    const BATCH: i64 = 500;
    let at = now();
    let page = |after: &str| {
        rows(
            c,
            "SELECT name FROM media WHERE expires<=? AND (removed IS NULL OR removed=-1)
            AND name>? ORDER BY name LIMIT ?",
            params![at, after, BATCH],
        )
    };
    let mut due = page(cursor)?;
    if due.is_empty() && !cursor.is_empty() {
        due = page("")?;
    }
    cursor.clear();
    if due.len() == BATCH as usize {
        cursor.push_str(text(&due[BATCH as usize - 1]["name"]));
    }
    for row in due {
        let name = text(&row["name"]);
        if let Ok(file) = resolve(name)
            && match std::fs::remove_file(file) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            }
        {
            c.execute("DELETE FROM media WHERE name=?", [name])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_expirations_do_not_starve_the_next_page() -> Result<()> {
        let v = Connection::open_in_memory()?;
        v.execute_batch(schema::PRIVACY)?;
        v.execute_batch(
            "WITH RECURSIVE t(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM t WHERE i<500)
             INSERT INTO media(name,owner,expires,size) SELECT 'a'||i,'owner',0,1 FROM t;
             INSERT INTO media(name,owner,expires,size) VALUES ('z','owner',0,1);",
        )?;
        let dir = tempfile::tempdir().unwrap();
        let mut cursor = String::new();
        sweep_files(&v, &mut cursor, |_| Err(Error::missing()))?;
        assert_eq!(scalar(&v, "SELECT count(*) FROM media", [])?, 501);
        sweep_files(&v, &mut cursor, |name| {
            assert_eq!(name, "z");
            Ok(dir.path().join(name))
        })?;
        assert_eq!(scalar(&v, "SELECT count(*) FROM media", [])?, 500);
        assert!(cursor.is_empty());
        Ok(())
    }

    #[test]
    fn reservations_count_toward_capacity_and_interrupted_writes_expire() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let db = path("media.db");
        let v = Connection::open(&db)?;
        v.execute_batch(schema::PRIVACY)?;
        std::fs::write(path("unregistered"), b"keep").unwrap();
        assert!(reserve(&v, &path("unregistered"), "unregistered", "owner", 1).is_err());
        for (name, removed) in [("live", None), ("revoked", Some(now()))] {
            std::fs::write(path(name), b"keep").unwrap();
            v.execute(
                "INSERT INTO media VALUES(?,'owner',?,4,?)",
                params![name, now() + 600, removed],
            )?;
        }
        assert_eq!(room(&v, 5, 12)?, None);
        assert_eq!(room(&v, 4, 12)?, Some(4));
        let mut handle = reserve(&v, &path("partial"), "partial", "owner", 4)?;
        handle.write_all(b"ab").unwrap();
        drop(handle);
        assert_eq!(room(&v, 1, 12)?, None);
        assert_eq!(room(&v, 1, 13)?, Some(5));
        assert_eq!(media_list(&v, "owner")?.len(), 1);
        sweep_files(&v, &mut String::new(), |name| Ok(path(name)))?;
        assert!(path("partial").is_file());
        drop(v);

        let v = Connection::open(&db)?;
        assert_eq!(room(&v, 1, 12)?, None);
        v.execute("UPDATE media SET expires=1 WHERE name='partial'", [])?;
        sweep_files(&v, &mut String::new(), |name| Ok(path(name)))?;
        assert!(!path("partial").exists());
        assert_eq!(room(&v, 4, 12)?, Some(4));
        for name in ["unregistered", "live", "revoked"] {
            assert_eq!(std::fs::read(path(name)).unwrap(), b"keep");
        }
        Ok(())
    }
}
