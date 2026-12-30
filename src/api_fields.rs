//! JSON field contracts shared by API consumers, independent of routing and storage.
use crate::{Error, Result};
use serde_json::Value;
use std::collections::HashSet;

pub fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}
pub fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.)
}
pub fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
pub fn has(list: &Value, s: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|x| x == s))
}
pub fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let value = text(&v[key]).trim();
    if value.is_empty() {
        Err(Error::bad(format!("缺少 {key}")))
    } else {
        Ok(value)
    }
}

pub(crate) fn needs_id_text(id: i64) -> bool {
    id.unsigned_abs() >= 1 << 53
}

// 写接口继续接受 JSON 整数。只为超出浏览器安全范围的编号接受规范的十进制文本。
pub(crate) fn record_id(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let text = value.as_str()?;
        let id = text.parse::<i64>().ok()?;
        (needs_id_text(id) && id.to_string() == text).then_some(id)
    })
}

// 保留原数字字段。浏览器不能精确表示的 SQLite 整数另带十进制文本。
pub(crate) fn preserve_large_ids(row: &mut Value, fields: &[&str]) {
    for &field in fields {
        if let Some(id) = row[field].as_i64()
            && needs_id_text(id)
        {
            row[format!("{field}_str")] = Value::String(id.to_string());
        } else if let Some(ids) = row[field].as_array()
            && ids.iter().any(|v| v.as_i64().is_some_and(needs_id_text))
        {
            row[format!("{field}_str")] =
                Value::Array(ids.iter().map(|v| Value::String(v.to_string())).collect());
        }
    }
}

// Keep duplicates until the caller has decided whether to reject or merge them.
pub(crate) fn list_entries(v: &Value) -> Result<Vec<&str>> {
    let items = match v {
        Value::Array(a) => a
            .iter()
            .map(|x| x.as_str().ok_or_else(|| Error::bad("需要字符串数组")))
            .collect::<Result<Vec<_>>>()?,
        Value::String(s) => s.split([',', '\n']).collect(),
        Value::Null => vec![],
        _ => return Err(Error::bad("需要列表")),
    };
    Ok(items
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect())
}
pub(crate) fn list_values(v: &Value) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    Ok(list_entries(v)?
        .into_iter()
        .filter(|s| seen.insert(*s))
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_ids_round_trip_across_the_browser_integer_boundary() {
        let mut row = json!({"small":9007199254740991_i64,"large":9007199254740992_i64,
            "negative":i64::MIN, "ids":[1,9007199254740993_i64]});
        preserve_large_ids(&mut row, &["small", "large", "negative", "ids"]);
        assert!(row.get("small_str").is_none());
        assert_eq!(row["large_str"], "9007199254740992");
        assert_eq!(row["ids_str"], json!(["1", "9007199254740993"]));
        assert_eq!(record_id(&row["small"]), Some(9007199254740991));
        assert_eq!(record_id(&row["negative_str"]), Some(i64::MIN));
        assert_eq!(record_id(&row["large_str"]), Some(9007199254740992));
        for invalid in [
            "1",
            "9007199254740991",
            "09007199254740992",
            "+9007199254740992",
        ] {
            assert_eq!(record_id(&json!(invalid)), None);
        }
    }

    #[test]
    fn only_list_values_deduplicates_in_input_order() {
        for input in [json!([" b ", "a", "", "b"]), json!(" b ,a\n,b")] {
            assert_eq!(list_entries(&input).unwrap(), ["b", "a", "b"]);
            assert_eq!(list_values(&input).unwrap(), ["b", "a"]);
        }
        assert!(list_values(&Value::Null).unwrap().is_empty());
        assert!(list_entries(&json!(["a", 1])).is_err());
    }
}
