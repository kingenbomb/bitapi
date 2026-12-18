//! Opt-in operational notifications. Only send selected fields after the
//! operation has finished. No request body, upstream error body or mail address.
use super::*;
use crate::db::{one, rows};
use crate::storage::Connection;
use tokio::sync::Semaphore;
use url::Url;

pub(crate) struct Alerts {
    pub configured: bool,
    pub target: Option<Url>,
    pub threshold: f64,
    last: Mutex<HashMap<(&'static str, String), i64>>,
    slots: Arc<Semaphore>,
    since: i64,
}
impl Alerts {
    pub(crate) fn configured() -> Self {
        let configured = opt("PLUGINS", "")
            .split(',')
            .any(|p| p.trim() == "alert_webhook");
        let url = opt("ALERT_WEBHOOK_URL", "");
        let target = Url::parse(url.trim())
            .ok()
            .filter(|u| configured && matches!(u.scheme(), "https" | "http") && u.host().is_some());
        let threshold = opt("ALERT_EXPENSIVE_REQUEST", "0")
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.)
            .unwrap_or(0.);
        Self {
            configured,
            target,
            threshold,
            last: Default::default(),
            slots: Arc::new(Semaphore::new(8)),
            since: now(),
        }
    }
    fn due(&self, event: &'static str, key: &str, at: i64) -> bool {
        let Ok(mut last) = self.last.lock() else {
            return false;
        };
        let id = (event, key.to_string());
        if last.get(&id).is_some_and(|t| at - *t < 600) {
            return false;
        }
        if last.len() >= 4096 {
            last.retain(|_, t| at - *t < 600);
            if last.len() >= 4096 {
                return false;
            }
        }
        last.insert(id, at);
        true
    }
}

pub(crate) fn body(target: &Url, title: &str, content: &str, kind: &str, data: Value) -> Value {
    let site = opt("SITE_NAME", "bit-api");
    let title = format!("[{site}] {title}");
    let message = format!("{title}\n{content}");
    match target.host_str() {
        Some("api.telegram.org") => {
            json!({"text":message,"chat_id":target.query_pairs().find(|(k,_)|k=="chat_id").map(|(_,v)|v.into_owned()),"disable_web_page_preview":true})
        }
        Some("day.app" | "api.day.app") => json!({"title":title,"body":content,"group":site}),
        _ => {
            json!({"title":title,"text":message,"content":message,"site":site,"event":kind,"payload":data})
        }
    }
}
impl App {
    pub(crate) fn alert(
        &self,
        kind: &'static str,
        key: &str,
        title: &str,
        content: &str,
        data: Value,
    ) {
        let Some(url) = self.alerts.target.as_ref() else {
            return;
        };
        let Ok(permit) = self.alerts.slots.clone().try_acquire_owned() else {
            return;
        };
        let db = self.db.clone();
        let alerts = self.alerts.clone();
        let key = key.to_owned();
        let req = self
            .client
            .post(url.clone())
            .json(&body(url, title, content, kind, data))
            .timeout(Duration::from_secs(5));
        tokio::spawn(async move {
            let _permit = permit;
            if !db
                .run(|c| edition::plugin_enabled(c, "alert_webhook"))
                .await
                .unwrap_or(false)
                || !alerts.due(kind, &key, now())
            {
                return;
            }
            if !req.send().await.is_ok_and(|r| r.status().is_success()) {
                eprintln!("Webhook delivery failed for {kind}")
            }
        });
    }
    pub(crate) fn alert_pending(&self, c: &Connection) -> Result<()> {
        if self.alerts.target.is_none() {
            return Ok(());
        }
        let at = now();
        let row = one(
            c,
            "SELECT id,kind FROM delivery_log WHERE state='failed' AND updated_at>=? ORDER BY id DESC LIMIT 1",
            [self.alerts.since.max(at - 120)],
        )?;
        if row["id"].is_number() {
            self.alert(
                "mail.failed",
                "smtp",
                "邮件发送失败",
                "请核对后台发件记录和邮件设置",
                row,
            );
        }
        for row in rows(
            c,
            "SELECT out_trade_no,user_id,amount,status,unixepoch()-paid_at age FROM orders WHERE status IN ('paid','recharging') AND paid_at>0 AND paid_at<? ORDER BY paid_at LIMIT 100",
            [at - 600],
        )? {
            let number = text(&row["out_trade_no"]).to_owned();
            self.alert(
                "order.stuck",
                &number,
                "已付订单未到账",
                &format!("订单 {number} 已等待 {} 分钟", int(&row["age"]) / 60),
                row,
            );
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notification_cooldown_and_shapes() {
        let a = Alerts::configured();
        assert!(a.due("pool.empty", "demo", 1000));
        assert!(!a.due("pool.empty", "demo", 1599));
        assert!(a.due("pool.empty", "demo", 1600));
        assert!(a.due("upstream.failed", "demo", 1600));
        let shape = |url: &str| {
            body(
                &Url::parse(url).unwrap(),
                "title",
                "content",
                "pool.empty",
                json!({"model":"example"}),
            )
        };
        assert_eq!(
            shape("https://api.telegram.org/sendMessage?chat_id=123")["chat_id"],
            "123"
        );
        assert_eq!(shape("https://api.day.app/sample")["body"], "content");
        assert_eq!(shape("https://example.org")["event"], "pool.empty");
    }
}
