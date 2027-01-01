//! Native additions are linked by the distribution's binary, never loaded from
//! untrusted settings. Registration is immutable after the first App is opened.
use crate::storage::Connection;
use crate::{App, Call, Result};
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
mod probe_tests;

pub use crate::gateway::{Route, http_failure, throttle};
pub use crate::market::lifecycle::plugin_enabled;
pub use crate::outbound::read_response;
pub use crate::proxies::client as proxy_client;
pub use crate::verification::cipher;
pub mod identity {
    pub use crate::auth::{complete, equal, response};
    pub use crate::identifiers::{random, random_hex};
    pub use crate::registration::{create, email, inviter, policy};
}
pub mod channel {
    pub use crate::api_fields::has;
    pub use crate::channels::{load, model_kind, plugin_timeout_secs, valid_model};
    pub use crate::outbound::base;
}
pub mod payment {
    pub use crate::payment::wire::{canonical, form, invalid, parse_json, send};
    pub use crate::payment::{channels, decimal};
}

#[derive(Default)]
pub struct Edition {
    pub login: Option<&'static dyn Login>,
    pub payments: &'static [&'static dyn Payment],
    pub channels: Option<&'static dyn Channels>,
    pub schema: &'static str,
    pub schema_checks: &'static [&'static str],
    pub extra_prices: &'static str,
    /// Optional draft for administrators. Not part of the public terms history.
    pub acceptable_use_policy: Option<&'static str>,
    pub site_defaults: bool,
    pub legacy_prices: bool,
    pub legacy_accounts: bool,
}
static EDITION: OnceLock<Edition> = OnceLock::new();

pub(crate) fn install(edition: Edition) -> anyhow::Result<()> {
    EDITION
        .set(edition)
        .map_err(|_| anyhow::anyhow!("distribution already initialized"))
}
pub(crate) fn current() -> &'static Edition {
    EDITION.get_or_init(Edition::default)
}

pub trait Login: Sync {
    fn start(&self) -> &'static str;
    fn finish(&self) -> &'static str;
    fn callback_path(&self) -> &'static str;
    fn callback<'a>(&self, app: &'a App, call: &'a Call) -> BoxFuture<'a, Result<Response>>;
    fn handle<'a>(
        &self,
        app: &'a App,
        call: Arc<Call>,
        user: Value,
    ) -> BoxFuture<'a, Result<Response>>;
    fn check_registration(&self) -> Result<()>;
    fn method(&self) -> &'static str;
    fn require_invite(&self) -> bool;
    fn bonus(&self) -> f64;
    fn profile(&self, db: &Connection, user_id: i64, out: &mut Value) -> Result<()>;
    fn policy(&self, db: &Connection, out: &mut Value) -> Result<()>;
    fn settings(&self, defaults: &mut Value);
    fn admin(&self, out: &mut Value);
    fn accepts(&self, key: &str, value: Option<&Value>) -> bool;
}

pub(crate) fn login_path(path: &str) -> bool {
    current()
        .login
        .is_some_and(|l| path == l.start() || path == l.finish())
}

// Payment extensions supply provider-specific transport and verification.
// Order ownership, frozen quotes and ledger writes stay in the core.
pub trait Payment: Sync {
    fn name(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn unit(&self) -> &'static str;
    fn amount_key(&self) -> &'static str;
    fn response_key(&self) -> &'static str;
    fn settings(&self) -> &'static [&'static str];
    fn defaults(&self, out: &mut Value);
    fn config(&self, db: &Connection, app: Option<&App>, out: &mut Value) -> Result<()>;
    fn set(&self, app: &App, db: &Connection, key: &str, value: &Value) -> Result<()>;
    fn ready(&self, config: &Value) -> bool;
    fn subscriptions(&self) -> bool;
    fn merchant(&self, config: &Value) -> String;
    fn quote(&self, config: &Value, amount: f64) -> Result<Value>;
    fn freeze(&self, db: &Connection, number: &str, quote: &Value) -> Result<()>;
    fn link(&self, config: &Value, order: &Value) -> Result<String>;
    fn notification(&self, config: &Value, raw: &[u8]) -> Result<Option<Value>>;
    fn query<'a>(
        &self,
        app: &'a App,
        config: &'a Value,
        number: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>>>;
}
pub(crate) fn payment(name: &str) -> Option<&'static dyn Payment> {
    current()
        .payments
        .iter()
        .copied()
        .find(|p| p.name() == name)
}

pub trait Channels: Sync {
    /// Opt in to bounded, counter-only diagnostics for missing cache measurements.
    fn trace_cache_usage(&self, _name: &str) -> bool {
        false
    }
    /// Public identifier for an enabled route in the model catalog.
    fn catalog_name<'a>(&self, name: &'a str) -> &'a str {
        name
    }
    fn mount(&self, db: &Connection, out: &mut Vec<Value>) -> Result<()>;
    fn registered(&self, name: &str) -> bool;
    fn normalize<'a>(&self, name: &'a str) -> &'a str;
    fn deployed(&self, db: &Connection) -> Result<Vec<Value>>;
    fn model_kind<'a>(&self, channel: &'a Value, model: &str) -> &'a str {
        crate::channels::default_model_kind(channel, model)
    }
    fn supports(&self, channel: &Value, kind: &str, model: &str) -> bool;
    fn accounts(&self, channel: &Value) -> Option<Vec<Value>>;
    fn transport(&self, channel: &Value) -> Option<&'static str>;
    fn needs_key(&self, channel: &Value) -> bool;
    fn tools(&self, provider: &str) -> bool;
    /// Whether a Chat request can return more than one choice (n > 1).
    fn multiple_choices(&self, _provider: &str) -> bool {
        true
    }
    fn send<'a>(
        &self,
        app: &'a App,
        route: &'a Route,
        body: &'a Value,
    ) -> BoxFuture<'a, Result<reqwest::Response>>;
    /// Legacy extensions count a diagnostic when it enters their send method.
    /// Override this to defer RPM consumption until model dispatch. Use
    /// Route::send_request for the model HTTP request or mark_probe_dispatched
    /// at the equivalent transport boundary. Login, refresh and polling do
    /// not dispatch a model request.
    fn send_probe<'a>(
        &self,
        app: &'a App,
        route: &'a Route,
        body: &'a Value,
    ) -> BoxFuture<'a, Result<reqwest::Response>> {
        route.mark_probe_dispatched();
        self.send(app, route, body)
    }
    fn endpoint(&self, call: &mut Call) -> Option<&'static str>;
    fn url(&self, kind: &str) -> Option<&'static str>;
}
