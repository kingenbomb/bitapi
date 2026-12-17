use crate::*;
use axum::extract::{FromRequest, Multipart};
use base64::Engine;
use bytes::Bytes;

pub const MAX_IMAGES: usize = 4;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const SKIP_FORM_KEYS: &[&str] = &[
    "model",
    "prompt",
    "subscription_id",
    "api_key_id",
    "project_id",
    "images",
    "mask",
    "kind",
];

#[derive(Clone)]
pub struct ImageFile {
    filename: String,
    mime: String,
    data: Bytes,
}

#[derive(Clone)]
pub struct Upload {
    images: Vec<ImageFile>,
    mask: Option<ImageFile>,
}

impl Upload {
    pub fn form(&self, model: &str, body: &Value) -> Result<reqwest::multipart::Form> {
        let mut form = reqwest::multipart::Form::new().text("model", model.to_string());
        if let Some(prompt) = body["prompt"].as_str() {
            form = form.text("prompt", prompt.to_string());
        }
        let field_name = if self.images.len() == 1 {
            "image"
        } else {
            "image[]"
        };
        for img in &self.images {
            let part = reqwest::multipart::Part::stream(img.data.clone())
                .file_name(img.filename.clone())
                .mime_str(&img.mime)
                .map_err(|_| Error::bad("无效的图片格式"))?;
            form = form.part(field_name, part);
        }
        if let Some(mask) = &self.mask {
            let part = reqwest::multipart::Part::stream(mask.data.clone())
                .file_name(mask.filename.clone())
                .mime_str(&mask.mime)
                .map_err(|_| Error::bad("无效的蒙版图片格式"))?;
            form = form.part("mask", part);
        }
        if let Some(obj) = body.as_object() {
            for (k, v) in obj {
                if SKIP_FORM_KEYS.contains(&k.as_str()) || v.is_null() {
                    continue;
                }
                let text_val = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => continue,
                };
                form = form.text(k.clone(), text_val);
            }
        }
        Ok(form)
    }
}

pub fn edit_url(route_url: &str, route_base: &str) -> String {
    let trimmed = route_url.trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/images/generations") {
        format!("{prefix}/images/edits")
    } else {
        format!("{}/images/edits", route_base.trim_end_matches('/'))
    }
}

fn sniff_image(data: &[u8]) -> Option<(&'static str, &'static str)> {
    if data.len() >= 8 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        Some(("image/png", "png"))
    } else if data.len() >= 3 && &data[..3] == b"\xff\xd8\xff" {
        Some(("image/jpeg", "jpg"))
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        Some(("image/gif", "gif"))
    } else {
        None
    }
}

fn clean_filename(raw: Option<&str>, fallback_stem: &str, ext: &str) -> Result<String> {
    let name = raw
        .unwrap_or("")
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim();
    if name.len() > 255 || name.chars().any(char::is_control) {
        return Err(Error::bad("图片文件名无效"));
    }
    if name.is_empty() {
        Ok(format!("{fallback_stem}.{ext}"))
    } else {
        Ok(name.to_owned())
    }
}

fn build_file(data: Bytes, filename: Option<&str>, fallback_stem: &str) -> Result<ImageFile> {
    if data.is_empty() {
        return Err(Error::bad("参考图片不能为空"));
    }
    if data.len() > MAX_IMAGE_BYTES {
        return Err(Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "单张参考图片不能超过 10MB".into(),
        ));
    }
    let (mime, ext) = sniff_image(&data)
        .ok_or_else(|| Error::bad("仅支持 PNG、JPEG、WEBP 或 GIF 格式的参考图片"))?;
    let filename = clean_filename(filename, fallback_stem, ext)?;
    Ok(ImageFile {
        filename,
        mime: mime.to_owned(),
        data,
    })
}

fn decode_base64_image(raw: &str) -> Result<Vec<u8>> {
    let trimmed = raw.trim();
    let b64 = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest
            .split_once(',')
            .ok_or_else(|| Error::bad("参考图片编码格式无效"))?;
        if !meta.to_ascii_lowercase().contains(";base64") {
            return Err(Error::bad("参考图片必须为 Base64 编码"));
        }
        payload.trim()
    } else {
        trimmed
    };
    if b64.is_empty() {
        return Err(Error::bad("参考图片不能为空"));
    }
    if b64.len() > (MAX_IMAGE_BYTES / 3 + 1) * 4 {
        return Err(Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "单张参考图片不能超过 10MB".into(),
        ));
    }
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| Error::bad("参考图片 Base64 解码失败"))
}

pub fn from_playground(body: &Value) -> Result<Option<Upload>> {
    let list = match body.get("images") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(Error::bad("参考图片参数格式无效")),
    };
    if list.is_empty() {
        return Ok(None);
    }
    if list.len() > MAX_IMAGES {
        return Err(Error::bad(format!("最多支持 {MAX_IMAGES} 张参考图片")));
    }
    let mut images = Vec::with_capacity(list.len());
    let mut total = 0usize;
    let total_limit = audio::limit();
    for (idx, item) in list.iter().enumerate() {
        let (raw, filename) = if let Some(s) = item.as_str() {
            (s, None)
        } else if let Some(obj) = item.as_object() {
            let data = obj
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::bad("参考图片缺少数据"))?;
            let name = obj.get("filename").and_then(Value::as_str);
            (data, name)
        } else {
            return Err(Error::bad("参考图片参数格式无效"));
        };
        let bytes = decode_base64_image(raw)?;
        total = total.saturating_add(bytes.len());
        if total > total_limit {
            return Err(Error::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "参考图片总大小超出限制".into(),
            ));
        }
        images.push(build_file(
            Bytes::from(bytes),
            filename,
            &format!("image-{}", idx + 1),
        )?);
    }
    Ok(Some(Upload { images, mask: None }))
}

fn invalid() -> Error {
    Error::bad("请使用 multipart/form-data 提交 model、prompt 和至少一张参考图片")
}

fn too_large() -> Error {
    Error::new(StatusCode::PAYLOAD_TOO_LARGE, "图片文件过大".into())
}

async fn read_field_bounded(
    mut field: axum::extract::multipart::Field<'_>,
    max_single: usize,
    remaining: usize,
) -> Result<Bytes> {
    let cap = max_single.min(remaining);
    let mut buf = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            too_large()
        } else {
            invalid()
        }
    })? {
        if buf.len().saturating_add(chunk.len()) > cap {
            return Err(too_large());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

pub(super) async fn submit(app: &App, mut call: Call, upload: Request) -> Result<Response> {
    let (cx, check) = (call.clone(), app.clone());
    app.db
        .run(move |c| wallet::Identity::load(c, &cx, &check).map(|_| ()))
        .await?;
    let limit = audio::limit();
    if call
        .header("content-length")
        .parse::<usize>()
        .is_ok_and(|n| n > limit)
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
    let mut images = Vec::new();
    let mut mask: Option<ImageFile> = None;
    let mut total_bytes = 0usize;
    let mut count = 0usize;
    let mut body = json!({});
    while let Some(field) = form.next_field().await.map_err(err)? {
        count += 1;
        if count > 32 {
            return Err(invalid());
        }
        let name = field.name().unwrap_or("").to_owned();
        match name.as_str() {
            "image" | "image[]" => {
                if images.len() >= MAX_IMAGES {
                    return Err(Error::bad(format!("最多支持 {MAX_IMAGES} 张参考图片")));
                }
                let filename = field.file_name().map(str::to_owned);
                let data =
                    read_field_bounded(field, MAX_IMAGE_BYTES, limit.saturating_sub(total_bytes))
                        .await?;
                total_bytes = total_bytes.saturating_add(data.len());
                images.push(build_file(
                    data,
                    filename.as_deref(),
                    &format!("image-{}", images.len() + 1),
                )?);
            }
            "mask" if mask.is_none() => {
                let filename = field.file_name().map(str::to_owned);
                let data =
                    read_field_bounded(field, MAX_IMAGE_BYTES, limit.saturating_sub(total_bytes))
                        .await?;
                total_bytes = total_bytes.saturating_add(data.len());
                mask = Some(build_file(data, filename.as_deref(), "mask")?);
            }
            "mask" => return Err(invalid()),
            "model" if body["model"].is_null() => {
                let model = field.text().await.map_err(err)?;
                if !channels::valid_model(&model) {
                    return Err(invalid());
                }
                body["model"] = json!(model);
            }
            "prompt" if body["prompt"].is_null() => {
                let prompt = field.text().await.map_err(err)?;
                if prompt.trim().is_empty() || prompt.chars().count() > 12000 {
                    return Err(Error::bad("提示词不能为空且不能超过 12000 字"));
                }
                body["prompt"] = json!(prompt);
            }
            "n" if body["n"].is_null() => {
                let raw = field.text().await.map_err(err)?;
                let n = raw
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| Error::bad("生成份数无效"))?;
                if !(1..=10).contains(&n) {
                    return Err(Error::bad("生成份数无效"));
                }
                body["n"] = json!(n);
            }
            "size" | "output_format" | "response_format" | "quality" | "background"
            | "input_fidelity" | "user" => {
                let val = field.text().await.map_err(err)?;
                let trimmed = val.trim();
                if trimmed.len() > 256 {
                    return Err(Error::bad(format!("参数 {name} 过长")));
                }
                if !trimmed.is_empty() {
                    body[&name] = json!(trimmed);
                }
            }
            "model" | "prompt" | "n" => return Err(invalid()),
            _ if field.file_name().is_some() => return Err(invalid()),
            _ => (),
        }
    }
    if images.is_empty() || body["model"].is_null() || body["prompt"].is_null() {
        return Err(invalid());
    }
    call.body = body;
    call.image_edit = Some(Upload { images, mask });
    gateway::handle(app, call).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";

    #[test]
    fn edit_url_replaces_generations_suffix() {
        assert_eq!(
            edit_url(
                "https://api.example.com/v1/images/generations",
                "https://api.example.com/v1"
            ),
            "https://api.example.com/v1/images/edits"
        );
        assert_eq!(
            edit_url(
                "https://api.example.com/v1/images/generations/",
                "https://api.example.com/v1/"
            ),
            "https://api.example.com/v1/images/edits"
        );
        assert_eq!(
            edit_url(
                "https://api.example.com/v1/chat/completions",
                "https://api.example.com/v1/"
            ),
            "https://api.example.com/v1/images/edits"
        );
    }

    #[test]
    fn sniff_image_detects_supported_formats() {
        assert_eq!(sniff_image(TINY_PNG), Some(("image/png", "png")));
        assert_eq!(
            sniff_image(b"\xff\xd8\xff\xe0"),
            Some(("image/jpeg", "jpg"))
        );
        assert_eq!(
            sniff_image(b"RIFF\x00\x00\x00\x00WEBP"),
            Some(("image/webp", "webp"))
        );
        assert_eq!(sniff_image(b"GIF89a"), Some(("image/gif", "gif")));
        assert_eq!(sniff_image(b"not-an-image"), None);
    }

    #[test]
    fn from_playground_parses_and_validates_images() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(TINY_PNG);
        let data_url = format!("data:image/png;base64,{b64}");

        assert!(from_playground(&json!({"prompt":"hi"})).unwrap().is_none());
        assert!(from_playground(&json!({"images":[]})).unwrap().is_none());

        let up = from_playground(&json!({
            "images": [
                {"data": data_url, "filename": "ref.png"},
                b64
            ]
        }))
        .unwrap()
        .unwrap();
        assert_eq!(up.images.len(), 2);
        assert_eq!(up.images[0].filename, "ref.png");
        assert_eq!(up.images[0].mime, "image/png");
        assert_eq!(up.images[1].filename, "image-2.png");

        let form = up.form(
            "gpt-image-1",
            &json!({"prompt":"edit it","size":"1024x1024","n":2}),
        );
        assert!(form.is_ok());

        let bad = from_playground(&json!({
            "images": [base64::engine::general_purpose::STANDARD.encode(b"plain text")]
        }));
        assert!(bad.is_err());

        let too_many = from_playground(&json!({
            "images": [b64, b64, b64, b64, b64]
        }));
        assert!(too_many.is_err());

        let non_array = from_playground(&json!({"images": data_url}));
        assert!(non_array.is_err());
    }
}
