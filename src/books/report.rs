//! Cash basis. A completed external receipt is counted once, irrespective of
//! fulfilment, subsequent wallet spending, or estimated usage costs.
use crate::{Call, Error, Result, api_fields, db::rows, int, storage::Connection};
use rusqlite::params;
use serde_json::{Value, json};

// Apply pagination to the same source rows as the totals. Only the current
// page needs to fetch notes and subscription details. A missing timestamp is
// visible as an unverified receipt in an unbounded report. Keep the bounded
// predicate indexable on both completion time and manual posting time.
fn source(bounded: bool) -> String {
    let window = if bounded {
        "AND completed_at>=?1 AND completed_at<?2"
    } else {
        ""
    };
    format!("
WITH source AS (
    SELECT id, 'order' AS kind, provider AS platform, completed_at AS occurred_at,
           CASE WHEN paid_at>0 AND completed_at>0 AND trim(provider)<>'' AND trim(pay_merchant_id)<>''
                     AND trim(payment_trade_no)<>'' AND trim(out_trade_no)<>'' AND pay_amount>0
                THEN CASE
                  WHEN pay_amount=pay_amount_cny AND pay_amount_mao IS NULL
                       AND round(pay_amount*100)/100.0=pay_amount THEN 'cny'
                  WHEN pay_amount=pay_amount_mao AND pay_amount_cny IS NULL THEN 'mao'
                END
           END AS unit,
           pay_amount, NULL AS manual_fen, NULL AS manual_fee, NULL AS void_at
    FROM orders
    WHERE status='completed' AND provider NOT IN ('balance','mock')
      {window}
      AND ?3 IN ('','order') AND (?4='' OR provider=?4)
    UNION ALL
    SELECT id,kind,platform,occurred_at,NULL,NULL,amount_fen,fee_fen,void_at
    FROM book_entries
    WHERE occurred_at>=?1 AND occurred_at<?2
      AND (?3='' OR kind=?3) AND (?4='' OR platform=?4)")
}

// Convert the six-decimal price to millionths of a fen before multiplying.
// Splitting whole and fractional parts keeps large valid quotes within i64.
// The fee is rounded on each receipt, never on the platform total.
const POSTINGS: &str = "
), priced AS (
    SELECT s.*,
           CASE WHEN s.void_at IS NOT NULL THEN 'void'
                WHEN s.kind='order' AND unit IS NULL THEN 'unverified'
                WHEN unit='mao' AND r.mao_fen IS NULL THEN 'unconverted'
                ELSE 'posted' END AS state,
           CASE WHEN unit='mao' THEN CAST(pay_amount AS BIGINT) END AS mao,
           CASE WHEN unit='mao' THEN r.mao_fen END AS mao_fen,
           CAST(round(r.mao_fen*1000000) AS BIGINT) AS price,
           coalesce(r.bps,0) AS bps, coalesce(r.fixed_fen,0) AS fixed_fen
    FROM source s LEFT JOIN book_rates r ON r.id=(
        SELECT id FROM book_rates
        WHERE s.kind='order' AND platform=s.platform AND method='order' AND effective_at<=s.occurred_at
        ORDER BY effective_at DESC,id DESC LIMIT 1
    )
), amounts AS (
    SELECT p.*,
           CASE unit WHEN 'cny' THEN CAST(round(pay_amount*100) AS BIGINT)
                     WHEN 'mao' THEN mao*(price/1000000) + (mao*(price%1000000)+500000)/1000000
                     ELSE manual_fen END AS amount_fen
    FROM priced p
), postings AS (
    SELECT a.*,
           CASE WHEN kind='order' THEN (amount_fen/10000)*bps
                                      + ((amount_fen%10000)*bps+5000)/10000 + fixed_fen
                ELSE manual_fee END AS fee_fen
    FROM amounts a
)";

const GROUPS: &str = "
SELECT platform,count(*) AS count,
       count(*) FILTER(WHERE state='void') AS void_count,
       count(*) FILTER(WHERE state='unverified') AS unverified_count,
       count(*) FILTER(WHERE state='unconverted') AS unconverted_count,
       coalesce(sum(mao) FILTER(WHERE state='unconverted'),0) AS unconverted_mao,
       count(*) FILTER(WHERE state='posted' AND kind='order') AS order_count,
       coalesce(sum(amount_fen) FILTER(WHERE state='posted' AND kind='order'),0) AS order_fen,
       coalesce(sum(amount_fen) FILTER(WHERE state='posted' AND kind='sale'),0) AS sale_fen,
       coalesce(sum(amount_fen) FILTER(WHERE state='posted' AND kind='purchase'),0) AS purchase_fen,
       coalesce(sum(amount_fen) FILTER(WHERE state='posted' AND kind='expense'),0) AS expense_fen,
       coalesce(sum(amount_fen) FILTER(WHERE state='posted' AND kind='refund'),0) AS refund_fen,
       coalesce(sum(fee_fen) FILTER(WHERE state='posted'),0) AS fee_fen
FROM postings GROUP BY platform ORDER BY platform";

const DETAILS: &str = "
SELECT p.id,p.kind,p.platform,p.occurred_at,p.state,p.amount_fen,p.fee_fen,p.mao,p.mao_fen,
       CASE WHEN p.state<>'posted' THEN 0
            WHEN p.kind IN ('order','sale') THEN p.amount_fen-p.fee_fen
            ELSE -p.amount_fen-p.fee_fen END AS net_fen,
       coalesce(e.method,'order') AS method,e.group_name,e.units,e.multiplier,
       CASE WHEN e.kind='purchase' AND e.units>0
            THEN (e.amount_fen+e.fee_fen)*e.multiplier/e.units END AS unit_cost_fen,
       e.note,e.actor_id,coalesce(e.created_at,o.created_at) AS created_at,
       p.void_at,e.void_reason,e.void_by,o.out_trade_no,
       CASE WHEN p.kind='order' THEN coalesce(q.kind,'recharge') END AS order_kind
FROM postings p
LEFT JOIN book_entries e ON p.kind<>'order' AND e.id=p.id
LEFT JOIN orders o ON p.kind='order' AND o.id=p.id
LEFT JOIN checkout_quotes q ON q.order_id=o.id
ORDER BY p.occurred_at DESC NULLS LAST,p.kind,p.id DESC";

fn sum(mut values: impl Iterator<Item = i64>) -> Result<i64> {
    values
        .try_fold(0i64, i64::checked_add)
        .ok_or_else(|| Error::conflict("汇总金额超出范围"))
}

fn summarize(groups: &mut [Value]) -> Result<Value> {
    let mut summary = json!({});
    for key in [
        "count",
        "void_count",
        "unverified_count",
        "unconverted_count",
        "unconverted_mao",
        "order_count",
        "order_fen",
        "sale_fen",
        "purchase_fen",
        "expense_fen",
        "refund_fen",
        "fee_fen",
    ] {
        summary[key] = json!(sum(groups.iter().map(|g| int(&g[key])))?);
    }
    for g in groups.iter_mut().chain([&mut summary]) {
        let income = sum(["order_fen", "sale_fen"].into_iter().map(|k| int(&g[k])))?;
        let out = sum(["purchase_fen", "expense_fen", "refund_fen", "fee_fen"]
            .into_iter()
            .map(|k| int(&g[k])))?;
        g["income_fen"] = json!(income);
        g["out_fen"] = json!(out);
        g["profit_fen"] = json!(income - out);
    }
    Ok(summary)
}

pub(super) fn read(c: &Connection, cx: &Call) -> Result<Value> {
    let number = |key| match cx.query(key) {
        "" => Ok(None),
        s => s
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .map(Some)
            .ok_or_else(|| Error::bad("记账查询参数无效")),
    };
    let (since, until) = (number("since")?, number("until")?);
    if until.is_some_and(|end| end <= since.unwrap_or(0)) {
        return Err(Error::bad("结束时间应晚于开始时间"));
    }
    let (kind, platform) = (cx.query("kind"), cx.query("platform"));
    if !matches!(
        kind,
        "" | "order" | "sale" | "purchase" | "expense" | "refund"
    ) {
        return Err(Error::bad("记账类型无效"));
    }
    let page = number("page")?.unwrap_or(1).max(1);
    let size = number("size")?.unwrap_or(20).clamp(1, 100);
    let offset = (page - 1)
        .checked_mul(size)
        .ok_or_else(|| Error::bad("页码超出范围"))?;
    let source = source(since.is_some() || until.is_some());
    let (since, until) = (since.unwrap_or(0), until.unwrap_or(i64::MAX));
    let mut by_platform = rows(
        c,
        &format!("{source}{POSTINGS}{GROUPS}"),
        params![since, until, kind, platform],
    )?;
    let summary = summarize(&mut by_platform)?;
    let mut items = rows(
        c,
        &format!(
            "{source}
        ORDER BY occurred_at DESC NULLS LAST,kind,id DESC LIMIT ?5 OFFSET ?6
        {POSTINGS}{DETAILS}"
        ),
        params![since, until, kind, platform, size, offset],
    )?;
    let mut rates = rows(
        c,
        "SELECT id,platform,method,bps,fixed_fen,mao_fen,effective_at,created_at,actor_id
        FROM book_rates ORDER BY effective_at DESC,id DESC",
        [],
    )?;
    for r in items.iter_mut().chain(&mut rates) {
        api_fields::preserve_large_ids(r, &["id", "actor_id", "void_by"]);
    }
    let platforms = rows(
        c,
        "SELECT provider AS platform FROM orders WHERE provider NOT IN ('balance','mock')
         UNION SELECT platform FROM book_entries UNION SELECT platform FROM book_rates ORDER BY platform",
        [],
    )?.into_iter().map(|mut item| item["platform"].take()).collect::<Vec<_>>();
    Ok(
        json!({"summary":summary, "total":summary["count"], "items":items, "page":page, "size":size,
              "by_platform":by_platform, "rates":rates, "platforms":platforms}),
    )
}
