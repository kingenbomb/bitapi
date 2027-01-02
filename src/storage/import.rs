//! Explicit offline import. A read-only SQLite snapshot, an unused PostgreSQL
//! schema, and a single target transaction. Never run from normal startup.
use super::*;
use bytes::Bytes;
use futures_executor::block_on;
use futures_util::SinkExt;
use rusqlite::{Connection as Source, OpenFlags};
use std::collections::BTreeSet;

fn tables(c: &Source, privacy: bool) -> anyhow::Result<BTreeSet<String>> {
    // Rebuild derived counters in the destination, including the local probe
    // revision. No request survives an offline import.
    let mut s=c.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' AND (? OR name NOT IN ('usage_daily','usage_totals','quota_daily','ledger_daily','ledger_global','ledger_revisions','monitor_inventory'))")?;
    Ok(s.query_map([privacy], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
fn columns(c: &Source, t: &str) -> anyhow::Result<Vec<(String, String, i64)>> {
    Ok(
        c.prepare("SELECT name,type,pk FROM pragma_table_xinfo(?) ORDER BY cid")?
            .query_map([t], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?,
    )
}

fn encode(v: ValueRef<'_>, out: &mut String) -> anyhow::Result<()> {
    use std::fmt::Write;
    match v {
        ValueRef::Null => out.push_str("\\N"),
        ValueRef::Integer(x) => write!(out, "{x}")?,
        ValueRef::Real(x) => {
            anyhow::ensure!(x.is_finite(), "无法迁移非有限数值");
            write!(out, "{x}")?;
        }
        ValueRef::Blob(x) => {
            out.push_str("\\\\x");
            out.push_str(&hex::encode(x));
        }
        ValueRef::Text(x) => {
            for c in std::str::from_utf8(x)?.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\t' => out.push_str("\\t"),
                    '\r' => out.push_str("\\r"),
                    '\n' => out.push_str("\\n"),
                    '\0' => anyhow::bail!("PostgreSQL 文本不支持 NUL 字符"),
                    _ => out.push(c),
                }
            }
        }
    }
    Ok(())
}

// Offline import checks the PostgreSQL destination definition. Legacy SQLite
// snapshots may predate the separate usage request ID as well as shared additions.
fn may_omit(table: &str, field: &str) -> bool {
    (table == "usage_logs" && field == "request_id")
        || schema::legacy_columns(true)
            .any(|(t, columns)| t == table && columns.iter().any(|&(column, _)| column == field))
}

#[test]
fn missing_import_fields_are_scoped_to_their_table() {
    assert!(may_omit("api_keys", "route_group_id"));
    assert!(!may_omit("groups", "route_group_id"));
    assert!(may_omit("usage_logs", "request_id"));
    assert!(!may_omit("wallet_holds", "request_id"));
    assert!(!may_omit("usage_logs", "pricing_snapshot"));
    assert!(!may_omit("usage_logs", "actual_cost"));
}

fn copy(src: &Source, base: &Source, dst: &Connection, table: &str) -> anyhow::Result<u64> {
    let Driver::Postgres(pg) = &dst.driver else {
        anyhow::bail!("导入目标必须为 PostgreSQL")
    };
    let expected = columns(base, table)?;
    let actual = columns(src, table)?;
    for (name, _, _) in &actual {
        anyhow::ensure!(
            expected.iter().any(|(n, _, _)| n == name),
            "存在未识别字段，停止导入"
        );
    }
    let mut fields = Vec::new();
    let mut keys = Vec::new();
    for (name, kind, pk) in expected {
        if !actual.iter().any(|(n, _, _)| n == &name) {
            anyhow::ensure!(may_omit(table, &name), "缺少字段 {name}");
            continue;
        }
        fields.push(format!("\"{name}\""));
        if pk > 0 {
            keys.push((pk, name, kind));
        }
    }
    keys.sort();
    anyhow::ensure!(!keys.is_empty(), "表缺少可核验的主键");
    let cols = fields.join(",");
    let select = format!("SELECT {cols} FROM {table} ORDER BY ");
    let ordered = |collation: &str| {
        keys.iter()
            .map(|(_, n, k)| {
                if k == "TEXT" {
                    format!("\"{n}\" COLLATE {collation}")
                } else {
                    format!("\"{n}\"")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut read = src.prepare(&format!("SELECT {cols} FROM {table} ORDER BY rowid"))?;
    let mut input = read.query([])?;
    let sink = block_on(
        pg.client
            .copy_in::<_, Bytes>(&format!("COPY {table} ({cols}) FROM STDIN")),
    )?;
    let mut sink = std::pin::pin!(sink);
    let mut count = 0;
    let mut buf = String::new();
    while let Some(row) = input.next()? {
        for i in 0..fields.len() {
            if i > 0 {
                buf.push('\t')
            }
            encode(row.get_ref(i)?, &mut buf)?;
        }
        buf.push('\n');
        count += 1;
        if buf.len() >= 256 * 1024 {
            block_on(sink.send(Bytes::from(std::mem::take(&mut buf))))?;
        }
    }
    if !buf.is_empty() {
        block_on(sink.send(Bytes::from(buf)))?;
    }
    anyhow::ensure!(block_on(sink.as_mut().finish())? == count, "导入行数不一致");
    drop(input);
    if count > 0 {
        // Round-trip every value including nulls, raw JSON, blobs and f64 money.
        let mut verify = dst.prepare(&(select + &ordered("\"C\"")))?;
        let mut results = verify.query([])?;
        let mut read =
            src.prepare(&(format!("SELECT {cols} FROM {table} ORDER BY ") + &ordered("BINARY")))?;
        let mut input = read.query([])?;
        while let Some(row) = input.next()? {
            let saved = results
                .next_row()?
                .ok_or_else(|| anyhow::anyhow!("导入后缺行"))?;
            for (i, field) in fields.iter().enumerate() {
                anyhow::ensure!(
                    row.get_ref(i)? == saved.get_ref(i)?,
                    "字段 {field} 回读不一致"
                );
            }
        }
        anyhow::ensure!(results.next_row()?.is_none(), "导入后出现多余行");
    }
    if schema::has_identity(table) {
        let high:i64=src.query_row(&format!("SELECT max(coalesce(max(id),0),coalesce((SELECT seq FROM sqlite_sequence WHERE name=?),0)) FROM {table}"),[table],|r|r.get(0))?;
        if high > 0 {
            dst.execute_batch(&format!(
                "SELECT setval(pg_get_serial_sequence('{table}','id'),{high},true)"
            ))?;
        }
    }
    Ok(count)
}

pub(crate) fn run(path: &Path, url: &str, privacy: bool) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    ensure!(
        path.is_absolute() && path.is_file(),
        "需要现有 SQLite 文件的绝对路径"
    );
    let mut src = Source::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let snapshot = src.transaction()?;
    let base = if privacy {
        ensure!(
            snapshot.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? == 3,
            "隐私库版本不匹配"
        );
        let base = Source::open_in_memory()?;
        base.execute_batch(schema::PRIVACY)?;
        base
    } else {
        schema::definitions()?
    };
    let mut names = tables(&base, privacy)?;
    let actual = tables(&snapshot, privacy)?;
    // Accept snapshots before books, or before automatic credits. Reject
    // partial schemas at either stage.
    if !privacy && !actual.contains("book_credits") {
        names.remove("book_credits");
        if !actual.contains("book_entries") && !actual.contains("book_rates") {
            names.remove("book_entries");
            names.remove("book_rates");
        }
    }
    ensure!(
        names == actual,
        "源库与当前版本表集合不一致，缺少 {} 张表，未知 {} 张表",
        names.difference(&actual).count(),
        actual.difference(&names).count()
    );
    let dst = if privacy {
        let dst = Connection::postgres_privacy(url)?;
        ensure!(schema::exists(&dst)?, "请先导入主库");
        ensure!(
            !schema::privacy_exists(&dst)?,
            "目标已存在 bitapi_privacy，拒绝覆盖"
        );
        dst
    } else {
        let dst = Connection::postgres(url)?;
        ensure!(!schema::exists(&dst)?, "目标已存在 bitapi schema，拒绝覆盖");
        dst
    };
    let tx = dst.write_transaction()?;
    tx.execute_batch("SET LOCAL statement_timeout=0")?;
    if privacy {
        schema::create_privacy(&tx)?;
    } else {
        schema::create(&tx)?;
    }
    tx.execute_batch("SET CONSTRAINTS ALL DEFERRED")?;
    let mut total = 0;
    for table in &names {
        total +=
            copy(&snapshot, &base, &tx, table).with_context(|| format!("导入表 {table} 失败"))?;
    }
    tx.execute_batch("SET CONSTRAINTS ALL IMMEDIATE")?;
    if privacy {
        tx.commit()?;
        println!("已核验并导入 {} 张隐私表，共 {total} 行", names.len());
        return Ok(());
    }
    // Only upgrade after the source rows have been verified verbatim. A
    // previously upgraded source already includes the marker in settings.
    schema::upgrade_key_groups(&tx)?;
    schema::install_reports(&tx)?;
    for name in names.iter().map(String::as_str).chain([
        "usage_daily",
        "usage_totals",
        "quota_daily",
        "ledger_daily",
        "ledger_global",
    ]) {
        tx.execute_batch(&format!("ANALYZE {name}"))?;
    }
    tx.commit()?;
    println!("已核验并导入 {} 张业务表，共 {total} 行", names.len());
    Ok(())
}
