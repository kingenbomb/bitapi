//! Short-lived bearer URLs for generated output. Only a registered, live name can resolve to a file.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Write;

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
fn store(app: &App, owner: &str, data: &[u8], ttl: i64) -> Result<String> {
    let ext = extension(data).ok_or_else(Error::missing)?;
    let name = format!("g7_{}.{ext}", auth::random(20));
    let file = media_file(app, &name)?;
    let parent = file.parent().ok_or_else(Error::internal)?;
    std::fs::create_dir_all(parent).map_err(|_| Error::internal())?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::internal())?;
    tmp.write_all(data).map_err(|_| Error::internal())?;
    app.vault.run(|v| {
        if zero(v, owner)? {
            return Err(Error::missing());
        }
        tmp.persist_noclobber(&file)
            .map_err(|_| Error::internal())?;
        if let Err(e) = v.execute(
            "INSERT INTO media(name,owner,expires,size) VALUES(?,?,?,?)",
            params![name, owner, now().saturating_add(ttl), data.len()],
        ) {
            let _ = std::fs::remove_file(file);
            return Err(e.into());
        }
        Ok(name)
    })
}
async fn fetch(raw: &str) -> Result<Vec<u8>> {
    let uri = url::Url::parse(raw).map_err(|_| Error::missing())?;
    let response = channels::public_client(&uri)
        .await?
        .get(uri)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|_| Error::missing())?;
    if !response.status().is_success() || response.content_length().is_some_and(|n| n > 64 << 20) {
        return Err(Error::missing());
    }
    gateway::read_response(response).await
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
    let retain = ttl > 0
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
                tokio::task::spawn_blocking(move || store(&a, &o, &data, ttl)).await
                && !want_base64
            {
                item["url"] = json!(format!("{site}/media/gen/{name}"))
            }
        }
    }
}
pub(super) fn sweep(app: &App, c: &Connection) -> Result<()> {
    for row in rows(
        c,
        "SELECT name FROM media WHERE expires<=? AND removed IS NULL LIMIT 500",
        [now()],
    )? {
        let name = text(&row["name"]);
        if let Ok(file) = media_file(app, name)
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
