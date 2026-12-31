//! Manual entries never change balances. Credits are posted by user management.
use crate::storage::Connection;
use crate::{Call, Error, Result, db};
use serde_json::Value;

mod entries;
mod report;
pub(crate) use entries::credit;

pub(crate) fn handle(c: &Connection, cx: &Call, actor: i64, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("GET", []) => db::read_snapshot(c, |tx| report::read(tx, cx)),
        ("POST", ["entries"]) => db::write(c, |tx| entries::record(tx, actor, &cx.body)),
        ("POST", ["entries", id, "void"]) => {
            let id = id.parse().map_err(|_| Error::missing())?;
            db::write(c, |tx| entries::void(tx, actor, id, &cx.body))
        }
        ("POST", ["rates"]) => db::write(c, |tx| entries::add_rate(tx, actor, &cx.body)),
        _ => Err(Error::missing()),
    }
}
