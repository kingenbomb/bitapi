//! Non-unique query indexes only. Constraints, triggers and derived tables
//! remain part of the schema transaction.
use super::account_ids::{
    INJECTED_ID, SHADOW_PARENT, SHADOW_SCOPE, UNASSIGNED, injected_index_key,
};
use super::{
    Pg,
    postgres::{CONNECT_LIMIT, connect_session},
};
use anyhow::{Context, ensure};
use std::time::Duration;
use tokio::time::timeout;
use tokio_postgres::{Client, error::SqlState};

// Keep the server's full 30-minute budget for each individual operation.
const INDEX_LIMIT: Duration = Duration::from_secs(30 * 60 + 5);

pub(crate) fn shadow_index() -> String {
    format!(
        "CREATE INDEX IF NOT EXISTS ix_gpt_parent ON accounts(({SHADOW_PARENT})) WHERE {SHADOW_SCOPE};"
    )
}

pub(crate) fn origin_indexes(postgres: bool) -> String {
    let key = injected_index_key(postgres);
    // Give SQLite both equality terms before the time range. Otherwise it
    // prefers idx_usage_account_time and visits every injected request.
    // SQLite already carries the row ID, PostgreSQL needs it for log pages.
    let unassigned = if postgres {
        "created_at,billing_mode,id".to_owned()
    } else {
        format!("upstream_account_id,({INJECTED_ID}),created_at,billing_mode")
    };
    format!(
        "CREATE INDEX IF NOT EXISTS ix_usage_injected_spend ON usage_logs(
            ({key}),channel,created_at,id,account_cost)
         WHERE upstream_account_id IS NULL AND ({INJECTED_ID}) IS NOT NULL;
         CREATE INDEX IF NOT EXISTS ix_usage_unassigned_time ON usage_logs({unassigned}) WHERE {};",
        *UNASSIGNED
    )
}

pub(crate) fn definitions(postgres: bool) -> String {
    format!(
        "{}\n{}\n{}",
        include_str!("../report_indexes.sql"),
        shadow_index(),
        origin_indexes(postgres)
    )
}

// Read the same simple CREATE statements as offline import. Preserve whitespace
// inside SQL literals, in particular the injected-account ID character set.
fn statements(sql: &str) -> impl Iterator<Item = anyhow::Result<(&str, &str, &str)>> {
    sql.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|mut s| {
            while s.starts_with("--") {
                s = s
                    .split_once('\n')
                    .context("索引注释后缺少定义")?
                    .1
                    .trim_start();
            }
            let (name, body) = s
                .strip_prefix("CREATE INDEX IF NOT EXISTS ")
                .and_then(|s| s.split_once(" ON "))
                .context("仅允许非唯一查询索引")?;
            let (table, _) = body.split_once('(').context("索引缺少列定义")?;
            Ok((name, table.trim(), body))
        })
}

// IF NOT EXISTS alone silently skips invalid indexes left by a cancelled build.
async fn pending<'a>(client: &Client, sql: &'a str) -> anyhow::Result<Vec<(&'a str, String)>> {
    let rows = client.query(
        "SELECT idx.relname, tbl.relname, NOT i.indisunique AND i.indislive, i.indisready AND i.indisvalid
           FROM pg_index i JOIN pg_class idx ON idx.oid=i.indexrelid
           JOIN pg_class tbl ON tbl.oid=i.indrelid
          WHERE idx.relnamespace='bitapi'::regnamespace", &[]
    ).await?;
    let mut plan = Vec::new();
    for item in statements(sql) {
        let (name, table, body) = item?;
        let ddl = if let Some(row) = rows.iter().find(|row| row.get::<_, &str>(0) == name) {
            ensure!(
                row.get::<_, &str>(1) == table && row.get::<_, bool>(2),
                "索引 {name} 与目标表不匹配或正在移除"
            );
            if row.get::<_, bool>(3) {
                continue;
            }
            format!("REINDEX INDEX CONCURRENTLY bitapi.{name}")
        } else {
            format!("CREATE INDEX CONCURRENTLY {name} ON bitapi.{body}")
        };
        plan.push((name, ddl));
    }
    Ok(plan)
}

pub(crate) async fn prepare(url: &str) -> anyhow::Result<()> {
    // A session outside the pool and outside the business transaction. A
    // session-level lock serializes the CLI and server without blocking writers.
    let mut config = Pg::config(url)?;
    config.application_name("bit-api-indexes");
    let setup = "SET search_path TO bitapi; SET jit=off; SET lock_timeout='30s';
         SET statement_timeout='30min'; SET max_parallel_maintenance_workers=0";
    let (client, _driver, _) = connect_session(config, setup, CONNECT_LIMIT).await?;
    let check = timeout(INDEX_LIMIT, client.query_one(
        "SELECT current_setting('server_version_num')::integer >= 160000,
                to_regclass('bitapi.usage_daily') IS NOT NULL AND to_regclass('bitapi.usage_totals') IS NOT NULL,
                pg_try_advisory_lock(186699102,3)", &[]
    )).await??;
    ensure!(check.get::<_, bool>(0), "需要 PostgreSQL 16 或更高版本");
    ensure!(
        check.get::<_, bool>(1),
        "缺少既有报表汇总表，请先完成离线初始化"
    );
    ensure!(check.get::<_, bool>(2), "已有建索引任务在运行");

    let sql = definitions(true);
    let plan = timeout(INDEX_LIMIT, pending(&client, &sql)).await??;
    let built = plan.len();
    // Let PostgreSQL notice a dead installer during a long scan, not just
    // when returning the result. Some server kernels do not support polling.
    if built > 0
        && let Err(err) = timeout(
            INDEX_LIMIT,
            client.batch_execute("SET client_connection_check_interval='5s'"),
        )
        .await?
    {
        if !matches!(
            err.code(),
            Some(&SqlState::INVALID_PARAMETER_VALUE | &SqlState::FEATURE_NOT_SUPPORTED)
        ) {
            return Err(err.into());
        }
        eprintln!("PostgreSQL 不支持查询中检测连接断开，沿用语句超时");
    }
    for (name, ddl) in plan {
        eprintln!("正在准备查询索引 {name}");
        // Each concurrent DDL must be sent on its own, without BEGIN.
        timeout(INDEX_LIMIT, client.batch_execute(&ddl))
            .await
            .with_context(|| format!("准备索引 {name} 时等待数据库响应超时"))?
            .with_context(|| format!("准备索引 {name} 失败"))?;
    }
    if built > 0
        && let Some((name, _)) = timeout(INDEX_LIMIT, pending(&client, &sql)).await??.first()
    {
        anyhow::bail!("查询索引 {name} 不可用");
    }
    eprintln!("PostgreSQL 查询索引已就绪，本次创建或修复 {built} 个");
    Ok(())
}

#[test]
fn online_indexes_are_only_the_non_unique_report_indexes() {
    let sql = definitions(true);
    let mut names = std::collections::BTreeSet::new();
    for statement in statements(&sql) {
        let (name, table, body) = statement.unwrap();
        assert!(names.insert(name));
        assert!(name.starts_with("ix_") && !table.is_empty());
        if name == "ix_usage_injected_spend" {
            assert!(body.contains(INJECTED_ID));
        }
    }
    assert_eq!(names.len(), 28);
    assert!(names.contains("ix_holds_gift_owner"));
    assert!(names.contains("ix_pool_due"));
    assert!(names.contains("ix_checkin_page"));
    assert!(names.contains("ix_adjustments_ledger"));
    assert!(names.contains("ix_orders_code"));
    assert!(names.contains("ix_cleanup_quotes"));
    assert!(names.contains("ix_cleanup_status"));
    assert!(names.contains("ix_latest_session"));
    assert!(names.contains("ix_usage_injected_spend"));
    assert!(names.contains("ix_usage_unassigned_time"));
    assert!(names.contains("ix_gpt_parent"));
    assert!(!names.contains("ix_usage_idempotency"));
}
