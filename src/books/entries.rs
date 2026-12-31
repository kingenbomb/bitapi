use crate::storage::Connection;
use crate::{Error, Result, api_fields, calendar, db::one, int, now, required};
use rusqlite::params;
use serde_json::{Value, json};

const MAX_FEN: i64 = 1_000_000_000_000;

fn field<'a>(b: &'a Value, name: &str, limit: usize, optional: bool) -> Result<&'a str> {
    let value = if optional {
        if b[name].is_null() {
            return Ok("");
        }
        b[name]
            .as_str()
            .ok_or_else(|| Error::bad("需要文本"))?
            .trim()
    } else {
        required(b, name)?
    };
    if value.contains('\0') || value.chars().count() > limit {
        return Err(Error::bad(format!("{name} 内容无效或超过 {limit} 字")));
    }
    Ok(value)
}

fn method(b: &Value, allow_order: bool) -> Result<&str> {
    let method = required(b, "method")?;
    if matches!(method, "wechat" | "alipay" | "card" | "transfer" | "other")
        || allow_order && method == "order"
    {
        Ok(method)
    } else {
        Err(Error::bad("收付方式无效"))
    }
}

fn fen(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .filter(|n| (0..=MAX_FEN).contains(n))
        .ok_or_else(|| Error::bad("金额或手续费须为非负整数分，最多 100 亿元"))
}

fn number(value: &Value, default: f64) -> Result<f64> {
    if value.is_null() {
        return Ok(default);
    }
    value
        .as_f64()
        .filter(|n| (0.0..=1_000_000_000_000.0).contains(n))
        .ok_or_else(|| Error::bad("额度、倍率或折算价无效"))
}

// A retry without an explicit time must use the original default, including
// when a new fee rule has since become effective.
fn timestamp(value: &Value, old: &Value, created: i64) -> Result<i64> {
    if value.is_null() {
        return Ok(old["created_at"].as_i64().unwrap_or(created));
    }
    value
        .as_i64()
        .filter(|&t| t >= 0 && calendar::local(t).is_some())
        .ok_or_else(|| Error::bad("请提供有效的 Unix 秒时间戳"))
}

fn receipt(id: i64, replayed: bool) -> Value {
    let mut result = json!({"ok":true,"id":id,"replayed":replayed});
    api_fields::preserve_large_ids(&mut result, &["id"]);
    result
}

fn conflict() -> Error {
    Error::conflict("此提交编号已用于不同内容，请刷新后核对记录")
}

pub(super) fn add_rate(tx: &Connection, actor: i64, b: &Value) -> Result<Value> {
    let key = field(b, "idem_key", 128, false)?;
    let platform = field(b, "platform", 120, false)?;
    let method = method(b, true)?;
    let bps = b["bps"]
        .as_i64()
        .filter(|x| (0..=10_000).contains(x))
        .ok_or_else(|| Error::bad("费率须为 0 至 10000 的整数，单位为万分之一"))?;
    let fixed = if b["fixed_fen"].is_null() {
        0
    } else {
        fen(&b["fixed_fen"])?
    };
    let mao = if b["mao_fen"].is_null() {
        None
    } else {
        let price = number(&b["mao_fen"], 0.)?;
        if !(0.000001..=1_000_000.).contains(&price)
            || (price * 1_000_000.).round() / 1_000_000. != price
        {
            return Err(Error::bad(
                "每毛折算价须大于零且不超过 100 万分，最多六位小数",
            ));
        }
        Some(price)
    };
    let old = one(
        tx,
        "SELECT id,platform,method,bps,fixed_fen,mao_fen,effective_at,created_at
         FROM book_rates WHERE actor_id=? AND idem_key=?",
        params![actor, key],
    )?;
    let created = now();
    let effective = timestamp(&b["effective_at"], &old, created)?;
    if !old.is_null() {
        if old["platform"] != platform
            || old["method"] != method
            || old["bps"] != bps
            || old["fixed_fen"] != fixed
            || old["mao_fen"].as_f64() != mao
            || old["effective_at"] != effective
        {
            return Err(conflict());
        }
        return Ok(receipt(int(&old["id"]), true));
    }
    tx.execute(
        "INSERT INTO book_rates(platform,method,bps,fixed_fen,mao_fen,effective_at,created_at,actor_id,idem_key)
         VALUES(?,?,?,?,?,?,?,?,?)",
        params![platform,method,bps,fixed,mao,effective,created,actor,key],
    )?;
    Ok(receipt(tx.last_insert_rowid(), false))
}

fn fee(amount_fen: i64, bps: i64, fixed_fen: i64) -> Result<i64> {
    let percent = (i128::from(amount_fen) * i128::from(bps) + 5_000) / 10_000;
    i64::try_from(percent + i128::from(fixed_fen)).map_err(|_| Error::bad("手续费超出范围"))
}

pub(super) fn record(tx: &Connection, actor: i64, b: &Value) -> Result<Value> {
    let key = field(b, "idem_key", 128, false)?;
    let kind = required(b, "kind")?;
    if !matches!(kind, "sale" | "purchase" | "expense" | "refund") {
        return Err(Error::bad("账目类型无效"));
    }
    let platform = field(b, "platform", 120, false)?;
    let method = method(b, false)?;
    let group = field(b, "group_name", 120, true)?;
    let note = field(b, "note", 1000, true)?;
    let units = number(&b["units"], 0.)?;
    let multiplier = number(&b["multiplier"], 1.)?;
    let amount = fen(&b["amount_fen"])?;
    if amount == 0 || multiplier == 0. {
        return Err(Error::bad("金额和倍率须大于零"));
    }
    if matches!(kind, "sale" | "purchase") && units == 0. {
        return Err(Error::bad("收款或采购须填写大于零的额度"));
    }
    let manual = if b["fee_fen"].is_null() {
        None
    } else {
        Some(fen(&b["fee_fen"])?)
    };
    let old = one(
        tx,
        "SELECT id,kind,platform,method,group_name,amount_fen,fee_fen,fee_override_fen,
                units,multiplier,note,occurred_at,created_at
         FROM book_entries WHERE actor_id=? AND idem_key=?",
        params![actor, key],
    )?;
    let created = now();
    let occurred = timestamp(&b["occurred_at"], &old, created)?;
    if occurred > created {
        return Err(Error::bad("发生时间不能晚于现在"));
    }
    if !old.is_null() {
        if old["kind"] != kind
            || old["platform"] != platform
            || old["method"] != method
            || old["group_name"] != group
            || old["amount_fen"] != amount
            || old["fee_override_fen"].as_i64() != manual
            || old["units"] != units
            || old["multiplier"] != multiplier
            || old["note"] != note
            || old["occurred_at"] != occurred
        {
            return Err(conflict());
        }
        let mut result = receipt(int(&old["id"]), true);
        result["fee_fen"] = old["fee_fen"].clone();
        return Ok(result);
    }
    let charged = match manual {
        Some(fee) => fee,
        None => {
            let rate = one(tx,
                "SELECT bps,fixed_fen FROM book_rates WHERE platform=? AND method=? AND effective_at<=?
                 ORDER BY effective_at DESC,id DESC LIMIT 1",
                params![platform,method,occurred],
            )?;
            fee(amount, int(&rate["bps"]), int(&rate["fixed_fen"]))?
        }
    };
    tx.execute(
        "INSERT INTO book_entries(kind,platform,method,group_name,amount_fen,fee_fen,fee_override_fen,
                units,multiplier,note,occurred_at,actor_id,created_at,idem_key)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![kind,platform,method,group,amount,charged,manual,units,multiplier,note,occurred,actor,created,key],
    )?;
    let mut result = receipt(tx.last_insert_rowid(), false);
    result["fee_fen"] = json!(charged);
    Ok(result)
}

pub(super) fn void(tx: &Connection, actor: i64, id: i64, b: &Value) -> Result<Value> {
    let reason = field(b, "reason", 1000, false)?;
    if tx.execute(
        "UPDATE book_entries SET void_at=?,void_reason=?,void_by=? WHERE id=? AND void_at IS NULL",
        params![now(), reason, actor, id],
    )? == 1
    {
        return Ok(receipt(id, false));
    }
    let old = one(
        tx,
        "SELECT void_reason,void_by FROM book_entries WHERE id=?",
        [id],
    )?;
    if old.is_null() {
        return Err(Error::missing());
    }
    if old["void_by"] != actor || old["void_reason"] != reason {
        return Err(Error::conflict("该记录已作废，不能覆盖原作废信息"));
    }
    Ok(receipt(id, true))
}
