//! Translate the small set of SQLite expressions used by the shared queries.
//! Only SQL from the program enters this module. Values never pass through it.
use regex::{Captures, Regex};
use std::sync::LazyLock;

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)'(?:''|[^'])*'|"(?:""|[^"])*"|--[^\n]*|/\*[\s\S]*?\*/|\?(\d*)|\bIS( NOT)?\s+\?(\d*)|\bLIKE\b|\bIFNULL\b|\bAS REAL\b|\bjson_each\b|\bjson_object\b|\bgroup_concat\b|\bjson_group_object\b"#).unwrap()
});
static EXTRACT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"json_extract\(([\w.]+|\(CASE WHEN json_valid\(l\.pricing_snapshot\) THEN l\.pricing_snapshot ELSE '\{\}' END\)),'\$\.([\w.]+)'\)").unwrap()
});
static IDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\b(?:\w+_)?id IN \(SELECT value FROM |FROM )(api_each)(\(\$\d+\)(?:\s+j JOIN accounts|\s+WHERE value NOT IN \(SELECT id)?)").unwrap()
});
static NULL_TEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\$\d+) IS NULL").unwrap());
static INSERT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*INSERT INTO\s+(\w+)").unwrap());

pub(crate) fn statement(sql: &str) -> String {
    let mut n = 0;
    let translated = TOKENS.replace_all(sql, |c: &Captures| {
        let word = &c[0];
        if let Some(id) = c.get(1).or_else(|| c.get(3)) {
            let i = id.as_str().parse::<usize>().unwrap_or(n + 1);
            n = n.max(i);
            let op = if c.get(2).is_some() {
                "IS DISTINCT FROM "
            } else if c.get(3).is_some() {
                "IS NOT DISTINCT FROM "
            } else {
                ""
            };
            return format!("{op}${i}");
        }
        match word.to_ascii_lowercase().as_str() {
            "like" => "ILIKE",
            "ifnull" => "coalesce",
            "as real" => "AS double precision",
            "json_each" => "api_each",
            "json_object" => "api_object",
            "json_group_object" => "api_object_agg",
            "group_concat" => "string_agg",
            _ => word,
        }
        .to_string()
    });
    let translated = EXTRACT.replace_all(&translated, |c: &Captures| {
        let field = c[2].rsplit('.').next().unwrap();
        let cast = match field {
            "total_ctx"
            | "frt_ms"
            | "cache_read_tokens"
            | "cache_write_tokens"
            | "cache_write_1h_tokens"
            | "cache_usage_version"
            | "input_tokens"
            | "output_tokens"
            | "default_output_tokens"
            | "ignored_output_limit"
            | "unbounded_native"
            | "group_token_limit"
            | "group_id"
            | "subscription_id"
            | "parent_account_id"
            | "seat_user_id"
            | "order_id"
            | "effective_at"
            | "checked_at"
            | "started"
            | "shared_at"
            | "admin_paused"
            | "cost_rate_confirmed"
            | "auto_reset"
            | "automatic"
            | "shared_key" => "::bigint",
            "units"
            | "rate"
            | "amount"
            | "cost"
            | "actual_cost"
            | "multiplier"
            | "input_price"
            | "output_price"
            | "cache_write_1h_price"
            | "per_request_price"
            | "cache_switch_subsidy"
            | "debt_increase"
            | "before_subsidy_cost" => "::double precision",
            _ => "",
        };
        format!("{}{cast}", &c[0])
    });
    let translated = NULL_TEST.replace_all(&translated, "$1::bigint IS NULL");
    let mut sql = IDS
        .replace_all(&translated, |c: &Captures| {
            if c[1].contains("SELECT value")
                || c[3].contains("JOIN accounts")
                || c[3].contains("SELECT id")
            {
                format!("{}api_ids{}", &c[1], &c[3])
            } else {
                c[0].to_string()
            }
        })
        .into_owned();
    for (from, to) in [
        (
            "created DESC,rowid DESC",
            "created DESC,insertion_order DESC",
        ),
        ("CAST(payload AS TEXT)", "convert_from(payload,'UTF8')"),
        ("CAST(prompt AS TEXT)", "convert_from(prompt,'UTF8')"),
        ("$2 IS NOT NULL", "$2::text IS NOT NULL"),
        (" INDEXED BY ix_ledger_window", ""),
        (
            "json_set(secret,'$.magpie',$1)",
            "api_set(secret,'$.magpie',to_jsonb($1::text))",
        ),
        (
            "json_set(meta,'$.gpt_auto_reset_state.checked_at',$1)",
            "api_set(meta,'$.gpt_auto_reset_state.checked_at',to_jsonb($1::bigint))",
        ),
        (
            "json_set(intent,'$.started',$1)",
            "api_set(intent,'$.started',to_jsonb($1::bigint))",
        ),
        ("json_set(", "api_set("),
        ("json($1)", "$1::jsonb"),
        ("json($2)", "$2::jsonb"),
        ("json('{}')", "'{}'::jsonb"),
        (
            "api_object_agg(reason,n)",
            "coalesce(json_object_agg(reason,n)::text,'{}')",
        ),
        (
            "json_extract(meta,'$.magpie')",
            "json_extract(meta,'$.magpie')::bigint",
        ),
        ("max(0,", "greatest(0,"),
        ("max(balance,0)", "greatest(balance,0)"),
        ("min(balance,0)", "least(balance,0)"),
        (
            "max(last_event,excluded.last_event)",
            "greatest(case_views.last_event,excluded.last_event)",
        ),
        (
            "max(read_at,excluded.read_at)",
            "greatest(announcement_reads.read_at,excluded.read_at)",
        ),
        ("date(day,'unixepoch','+8 hours')", "api_day(day)"),
        ("date(a.at,'unixepoch','+8 hours')", "api_day(a.at)"),
        (
            "strftime('%Y-%m-%dT%H:%M:%SZ','now')",
            "to_char(now(),'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
        ),
        ("substr(k.key,-4)", "right(k.key,4)"),
        (
            "issued_at DESC,rowid DESC",
            "issued_at DESC,insertion_order DESC",
        ),
        (
            "created_at DESC,rowid DESC",
            "created_at DESC,insertion_order DESC",
        ),
        ("email=$1 COLLATE NOCASE", "lower(email)=lower($1)"),
        (
            "display_name=$2 COLLATE NOCASE",
            "lower(display_name)=lower($2)",
        ),
        (
            "m.value COLLATE NOCASE IN ($1,$2)",
            "lower(m.value) IN (lower($1),lower($2))",
        ),
    ] {
        if sql.contains(from) {
            sql = sql.replace(from, to);
        }
    }
    if let Some(c) = INSERT.captures(&sql)
        && super::schema::has_identity(&c[1])
        && !sql.contains(" RETURNING ")
    {
        sql = sql.trim_end().trim_end_matches(';').to_string() + " RETURNING id";
    }
    sql
}
