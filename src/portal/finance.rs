//! Synchronous finance routes. The staff module owns permission rules,
//! statements owns the read models and each write retains its transaction.
use crate::storage::Connection;
use crate::{Call, Error, Result, api_fields, funds, int, staff, statements, wallet};
use serde_json::Value;

pub(super) fn handle(c: &Connection, cx: &Call, u: &Value, path: &[&str]) -> Result<Value> {
    let admin = u["role"] == "admin";
    let uid = int(&u["id"]);
    let b = &cx.body;
    let parse = |s: &str| s.parse::<i64>().map_err(|_| Error::missing());
    match (cx.method.as_str(), path) {
        ("POST", ["funds", "retry", id]) if admin => {
            let mut result = wallet::retry(c, parse(id)?, uid)?;
            api_fields::preserve_large_ids(&mut result, &["usage_id"]);
            Ok(result)
        }
        ("POST", ["funds", "reconcile", id]) if admin => {
            let mut result = wallet::reconcile::resolve(c, parse(id)?, uid, b)?;
            api_fields::preserve_large_ids(&mut result, &["usage_id"]);
            Ok(result)
        }
        ("GET", ["finance"]) => {
            staff::require(c, u, &["finance", "amounts"])?;
            statements::finance(c, cx)
        }
        ("GET", ["commerce"]) => {
            staff::require(c, u, &["finance", "amounts"])?;
            statements::commerce(c, cx)
        }
        ("POST", ["funds", "changes"]) => {
            let mut result = funds::submit(c, uid, b)?;
            api_fields::preserve_large_ids(&mut result, &["id"]);
            Ok(result)
        }
        ("POST", ["funds", "changes", id, "decision"]) if admin => {
            funds::decide(c, uid, parse(id)?, b)
        }
        ("GET", ["funds"]) => {
            staff::require(c, u, &["finance", "amounts", "funds"])?;
            statements::queue(c, cx, uid)
        }
        ("GET", ["funds", target]) => {
            staff::require(c, u, &["finance", "amounts", "funds"])?;
            statements::read(c, cx, parse(target)?, Some(uid))
        }
        ("POST", ["funds", "changes", _, "decision"])
        | (_, ["funds", "retry" | "reconcile", _])
            if !admin =>
        {
            Err(Error::forbidden("仅限管理员"))
        }
        _ => Err(Error::missing()),
    }
}
