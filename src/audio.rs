use crate::*;
use axum::extract::{FromRequest, Multipart};
use bytes::Bytes;

#[derive(Clone)]
pub(super) struct Upload {
    filename: String,
    mime: String,
    data: Bytes,
}
impl Upload {
    pub fn form(&self, model: &str) -> Result<reqwest::multipart::Form> {
        let file = reqwest::multipart::Part::stream(self.data.clone())
            .file_name(self.filename.clone())
            .mime_str(&self.mime)
            .map_err(|_| Error::bad("无效的文件格式"))?;
        Ok(reqwest::multipart::Form::new()
            .text("model", model.to_string())
            .part("file", file))
    }
}
pub fn limit() -> usize {
    opt("MAX_AUDIO_BYTES", "")
        .parse::<usize>()
        .unwrap_or(26 * 1024 * 1024)
        .max(1)
}

pub(super) fn valid_speech(mime: &str, raw: &[u8]) -> bool {
    let media = mime.split(';').next().unwrap_or_default().trim();
    !raw.is_empty()
        && (media == "application/octet-stream"
            || media
                .strip_prefix("audio/")
                .is_some_and(|subtype| !subtype.is_empty()))
}
fn invalid() -> Error {
    Error::bad("请使用 multipart/form-data 提交 model 和一个音频文件")
}
fn too_large() -> Error {
    Error::new(StatusCode::PAYLOAD_TOO_LARGE, "音频文件过大".into())
}
pub(super) async fn parse(app: &App, call: &mut Call, upload: Request) -> Result<()> {
    let (cx, check) = (call.clone(), app.clone());
    app.db
        .run(move |c| wallet::Identity::load(c, &cx, &check).map(|_| ()))
        .await?;
    if call
        .header("content-length")
        .parse::<usize>()
        .is_ok_and(|n| n > limit())
    {
        return Err(too_large());
    }
    let mut form = Multipart::from_request(upload, &())
        .await
        .map_err(|_| invalid())?;
    let err = |e: axum::extract::multipart::MultipartError| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            too_large()
        } else {
            invalid()
        }
    };
    let mut count = 0;
    while let Some(field) = form.next_field().await.map_err(err)? {
        count += 1;
        if count > 21 {
            return Err(invalid());
        }
        match field.name() {
            Some("file") if call.audio.is_none() => {
                let filename = field
                    .file_name()
                    .unwrap_or("audio.bin")
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or_default();
                if filename.len() > 255 || filename.chars().any(char::is_control) {
                    return Err(invalid());
                }
                let filename = filename.to_owned();
                let mime = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let data = field.bytes().await.map_err(err)?;
                if data.is_empty() {
                    return Err(invalid());
                }
                if data.len() > limit() {
                    return Err(too_large());
                }
                call.audio = Some(Upload {
                    filename,
                    mime,
                    data,
                });
            }
            Some("model") if call.body["model"].is_null() => {
                let model = field.text().await.map_err(err)?;
                if !channels::valid_model(&model) {
                    return Err(invalid());
                }
                call.body["model"] = json!(model);
            }
            Some("file" | "model") => return Err(invalid()),
            _ if field.file_name().is_some() => return Err(invalid()),
            _ => (),
        }
    }
    if call.audio.is_none() {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_requires_a_nonempty_audio_body() {
        assert!(valid_speech("audio/wav; rate=24000", b"audio"));
        assert!(valid_speech("application/octet-stream", b"audio"));
        assert!(!valid_speech("application/octet-stream-json", b"{}"));
        assert!(!valid_speech("application/json", b"{}"));
        assert!(!valid_speech("audio/", b"audio"));
        assert!(!valid_speech("audio/mpeg", b""));
    }
}
