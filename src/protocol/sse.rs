//! Shared event framing for upstream streams. Adapters interpret the payloads
//! and decide when a reply is complete.
use crate::{Error, Result};
use serde_json::{Value, json};

pub(crate) fn failure_event(kind: &str) -> Option<&'static str> {
    match kind {
        "error" | "response.failed" | "response.error" => Some("error"),
        "response.cancelled" | "response.canceled" | "cancelled" | "canceled" => {
            Some("response.cancelled")
        }
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Events {
    line: Vec<u8>,
    data: String,
    failure: Option<&'static str>,
    after_cr: bool,
    seen_line: bool,
}
impl Events {
    pub(crate) fn push(&mut self, b: u8) -> Result<Option<String>> {
        // CR, LF and CRLF are line endings, including across HTTP chunks.
        if std::mem::take(&mut self.after_cr) && b == b'\n' {
            return Ok(None);
        }
        if !matches!(b, b'\n' | b'\r') {
            if self.line.len() + self.data.len() >= 4 * 1024 * 1024 {
                return Err(Error::upstream("上游事件过长"));
            }
            self.line.push(b);
            return Ok(None);
        }
        self.after_cr = b == b'\r';
        let line =
            std::str::from_utf8(&self.line).map_err(|_| Error::upstream("无效的上游事件"))?;
        let line = if std::mem::replace(&mut self.seen_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        let mut event = None;
        if line.is_empty() {
            let failure = self.failure.take();
            if !self.data.is_empty() {
                let data = std::mem::take(&mut self.data);
                // Some providers put the only error discriminator in event:.
                // Normalize just these frames so all JSON consumers reject them.
                event = Some(if let Some(kind) = failure {
                    let mut v = serde_json::from_str::<Value>(&data)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    v["type"] = json!(kind);
                    v.to_string()
                } else {
                    data
                });
            }
        } else if let Some(name) = line.strip_prefix("event:") {
            self.failure = failure_event(name.trim());
        }
        if let Some(data) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
        }
        self.line.clear();
        Ok(event)
    }
}
