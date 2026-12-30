//! Process environment and defaults shared by the admin and runtime paths.
use std::path::PathBuf;

pub fn opt(name: &str, default: &str) -> String {
    std::env::var(format!("BITAPI_{name}"))
        .or_else(|_| std::env::var(format!("POOLGATE_{name}")))
        .unwrap_or_else(|_| default.to_owned())
}

pub(crate) fn default_site_url() -> String {
    opt("SITE_URL", "http://127.0.0.1:8181")
}

pub(crate) fn default_mail_enabled() -> bool {
    !matches!(
        opt("MAIL_ENABLED", "true").to_lowercase().as_str(),
        "0" | "false" | "off"
    )
}

pub struct Config {
    pub bind: String,
    pub path: PathBuf,
    pub assets: PathBuf,
    pub auto_setup: bool,
    pub email: String,
    pub password: String,
    pub group: String,
    pub jwt: String,
    pub admin_key: String,
    pub api_key: String,
    pub secure: bool,
    pub ttl: i64,
}
impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let option = |k: &str, default: &str| {
            opt(k, &std::env::var(k).unwrap_or_else(|_| default.to_string()))
        };
        let auto_setup = match option("AUTO_SETUP", "false").trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" | "" => false,
            _ => anyhow::bail!("AUTO_SETUP 应设置为 true 或 false"),
        };
        Ok(Self {
            bind: format!("{}:{}", opt("HOST", "127.0.0.1"), opt("PORT", "8181")),
            path: opt("DB", "data/bitapi-rust.db").into(),
            assets: opt("ASSETS", ".").into(),
            auto_setup,
            email: option("ADMIN_EMAIL", "admin@example.com"),
            password: option("ADMIN_PASSWORD", ""),
            jwt: opt("JWT_SECRET", ""),
            admin_key: opt("ADMIN_KEY", ""),
            api_key: opt("API_KEY", ""),
            group: opt("DEFAULT_GROUP", "free"),
            secure: {
                let site = opt("SITE_URL", "");
                let insecure_flag = matches!(
                    opt("INSECURE_COOKIES", "")
                        .trim()
                        .to_ascii_lowercase()
                        .as_str(),
                    "1" | "true" | "yes" | "on"
                );
                let local_http = url::Url::parse(&site).is_ok_and(|u| {
                    u.scheme() == "http"
                        && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
                });
                let secure = !(insecure_flag || local_http);
                if secure && !site.trim().to_ascii_lowercase().starts_with("https://") {
                    eprintln!(
                        "bit-api: Cookie Secure is enabled (SITE_URL is not https://). For non-loopback HTTP deployments, set BITAPI_INSECURE_COOKIES=true."
                    );
                }
                secure
            },
            ttl: opt("JWT_TTL", "604800").parse::<i64>()?.max(1),
        })
    }
}
