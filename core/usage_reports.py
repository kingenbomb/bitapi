"""调用日志的只读查询。列表、导出、过滤统计和运营概览共用筛选语义。"""

import sqlite3
from contextlib import contextmanager


# 无效历史快照只视为缺少附加信息，日志中的次数、用量和金额仍参与统计。
USAGE_SNAPSHOT_SQL = "CASE WHEN json_valid(pricing_snapshot) THEN pricing_snapshot END"
# 历史快照是请求号的唯一来源。索引保留重复的旧记录，不改写任何金额。
USAGE_REQUEST_SQL = ("CASE WHEN json_valid(pricing_snapshot) "
                  "THEN json_extract(pricing_snapshot,'$.request_id') END")


def window_sums(conn, starts, measure, predicate, params):
    """仅由两处额度预检传入固定 SQL 片段，所有请求值使用占位符。"""
    if not starts:
        return ()
    columns = ",".join(f"COALESCE(SUM(CASE WHEN created_at>=? THEN {measure} END),0)"
                       for _ in starts)
    return tuple(conn.execute(
        f"SELECT {columns} FROM usage_logs WHERE {predicate} AND created_at>=?",
        (*starts, *params, min(starts))).fetchone())


def filters(user_id=None, api_key_id=None, model=None, channel=None,
                 since=0, until=None, end_reason=None, request_id=None, slow_ms=None, first_ms=None,
                 mode=None, policy=None, group_id=None, account_id=None, stream=None, effort=None,
                 resolution=None, min_cost=None, max_cost=None, min_tokens=None, max_tokens=None,
                 max_ms=None, max_first_ms=None, keyword=None, client_ip=None):
    """过滤条件拼装,检索与计数共用同一份,否则「共 N 条」和列表对不上。

    model 支持 prefix* 通配(与定价、白名单同一写法);end_reason 存在
    pricing_snapshot 的 JSON 里,用 json_extract 过滤 —— 列上没有索引,
    这条只在管理员点了「只看异常」时才加。"""
    where, args = ["1=1"], []
    if user_id is not None:
        where.append("l.user_id=?")
        args.append(int(user_id))
    if request_id:
        where.append(f"({USAGE_REQUEST_SQL})=?")
        args.append(request_id)
    if api_key_id is not None:
        where.append("l.api_key_id=?")
        args.append(int(api_key_id))
    if model:
        if "," in model and not model.endswith("*"):
            names = [v.strip() for v in model.split(",") if v.strip()]
            where.append("l.model IN (" + ",".join("?" for _ in names) + ")")
            args.extend(names)
        elif model.endswith("*"):
            where.append("l.model LIKE ? ESCAPE '\\'")
            args.append(model[:-1].replace("%", "\\%").replace("_", "\\_") + "%")
        else:
            where.append("l.model=?")
            args.append(model)
    if channel:
        where.append("l.channel=?")
        args.append(channel)
    if since:
        where.append("l.created_at>=?")
        args.append(int(since))
    if until:
        where.append("l.created_at<?")
        args.append(int(until))
    if slow_ms is not None:
        where.append("l.duration_ms>?")
        args.append(int(slow_ms))
    if first_ms is not None:
        where.append(f"json_type({USAGE_SNAPSHOT_SQL},'$.frt_ms') IN ('integer','real') "
                     f"AND json_extract({USAGE_SNAPSHOT_SQL},'$.frt_ms')>?")
        args.append(int(first_ms))
    if keyword:
        where.append(f"""(instr(lower(l.model),lower(?)) OR instr(({USAGE_REQUEST_SQL}),?) OR
            l.user_id IN (SELECT id FROM users WHERE instr(lower(email),lower(?)) OR instr(lower(display_name),lower(?)))
            OR l.api_key_id IN (SELECT id FROM api_keys WHERE instr(lower(name),lower(?))))""")
        args.extend([keyword.strip()] * 5)
    for col, value in (("billing_mode",mode), ("upstream_account_id",account_id), ("stream",stream)):
        if value is not None:
            where.append(f"l.{col}=?")
            args.append(value)
    for field, value in (("policy",policy), ("group_id",group_id), ("reasoning_effort",effort),
                         ("resolution",resolution), ("client_ip",client_ip)):
        if value is not None:
            where.append(f"json_extract({USAGE_SNAPSHOT_SQL},'$.{field}')=?")
            args.append(value)
    tokens = f"(COALESCE(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx'),l.input_tokens)+l.output_tokens)"
    for expr, low, high in (("l.actual_cost",min_cost,max_cost), (tokens,min_tokens,max_tokens),
                             ("l.duration_ms",None,max_ms),
                             (f"json_extract({USAGE_SNAPSHOT_SQL},'$.frt_ms')",None,max_first_ms)):
        if low is not None:
            where.append(expr+">=?")
            args.append(low)
        if high is not None:
            where.append(expr+"<=?")
            args.append(high)
    if end_reason == "done":
        where.append(f"COALESCE(json_extract({USAGE_SNAPSHOT_SQL},'$.end_reason'),'done')='done'")
    elif end_reason == "failed":
        # 「只看异常」:done 之外的一切。没有快照的老行视同 done
        where.append(f"COALESCE(json_extract({USAGE_SNAPSHOT_SQL},'$.end_reason'),'done')!='done'")
    elif end_reason:
        where.append(f"json_extract({USAGE_SNAPSHOT_SQL},'$.end_reason')=?")
        args.append(end_reason)
    return " AND ".join(where), args

def rows(conn, where, args, *, limit, offset, with_user):
    """先定当页日志，再查对应的流水、用户和密钥。金额仍取原始记录。"""
    columns = "l.*, b.id AS ledger_id, b.amount AS ledger_amount"
    joins = """
        LEFT JOIN credit_ledger b ON b.user_id=l.user_id AND b.reason='usage'
          AND b.idem_key=CASE WHEN json_valid(l.pricing_snapshot) THEN
              COALESCE(json_extract(l.pricing_snapshot,'$.ledger_key'),
                       'usage:' || json_extract(l.pricing_snapshot,'$.request_id'),
                       'usage:log:' || l.id) END"""
    if with_user:
        columns += ", u.email AS email,u.display_name AS display_name, COALESCE(k.name,ek.name) AS key_name"
        joins += """
        LEFT JOIN users u ON u.id=l.user_id
        LEFT JOIN api_keys k ON k.id=l.api_key_id AND k.user_id=l.user_id
        LEFT JOIN org_keys ek ON ek.id=-l.api_key_id AND ek.org_id=-l.user_id"""
    return conn.execute(f"""
        SELECT {columns}
        FROM (SELECT l.* FROM usage_logs l WHERE {where}
              ORDER BY l.id DESC LIMIT ? OFFSET ?) l
        {joins}
        ORDER BY l.id DESC""", [*args, int(limit), int(offset)]).fetchall()


@contextmanager
def read_snapshot(conn):
    """统计卡与明细共用读快照。借用连接上已有的事务时不结束它。"""
    if conn.in_transaction:
        yield
        return
    conn.execute("BEGIN")
    try:
        yield
    finally:
        conn.rollback()  # 只读，释放 WAL 快照。


# 仅物化过滤后的数字和结束原因，不复制请求正文、完整价格快照或用户信息。
# 旧版 SQLite 没有 MATERIALIZED 语法，CTE 是否复用由查询优化器决定。
_MATERIALIZE = "MATERIALIZED" if sqlite3.sqlite_version_info >= (3, 35) else ""
_METRICS = """
    COUNT(*) reqs, COUNT(DISTINCT user_id) users,
    COALESCE(SUM(input_tokens),0) in_tok, COALESCE(SUM(output_tokens),0) out_tok,
    COALESCE(SUM(cache_tok),0) cache_tok,
    COALESCE(SUM(cost),0) cost, COALESCE(SUM(actual_cost),0) actual_cost,
    COALESCE(SUM(duration_ms),0) dur_ms, COUNT(CASE WHEN duration_ms>0 THEN 1 END) dur_rows,
    AVG(frt_ms) frt_ms, COUNT(frt_ms) frt_rows, COALESCE(SUM(is_long),0) long_rows"""


def _rollup(starts, columns, group=""):
    """每个窗口独立去重、求平均。起点用绑定参数，None 表示全部历史。"""
    parts, params = [], []
    for index, start in enumerate(starts):
        statement = f"SELECT {index} AS period, {columns} FROM samples"
        if start is not None:
            statement += " WHERE created_at>=?"
            params.append(start)
        parts.append(statement + group)
    return " UNION ALL ".join(parts), params


def totals(conn, where, args, windows):
    """一次读取匹配日志，按同一份快照计算每个窗口的指标与全部结束原因。"""
    metrics, bounds = _rollup(windows.values(), _METRICS)
    reasons, reason_bounds = _rollup(windows.values(), "reason, COUNT(*) n", " GROUP BY reason")
    result = conn.execute(f"""
        WITH samples AS {_MATERIALIZE} (
            SELECT user_id,created_at,input_tokens,output_tokens,cost,actual_cost,duration_ms,
                   MAX(json_extract(snap,'$.total_ctx')-input_tokens,0) cache_tok,
                   CASE WHEN json_type(snap,'$.frt_ms') IN ('integer','real')
                        THEN json_extract(snap,'$.frt_ms') END frt_ms,
                   json_extract(snap,'$.tier')='long' is_long,
                   COALESCE(json_extract(snap,'$.end_reason'),'done') reason
            FROM (SELECT l.*, {USAGE_SNAPSHOT_SQL} snap FROM usage_logs l WHERE {where})
        ), metrics AS ({metrics}), reasons AS ({reasons})
        SELECT * FROM metrics LEFT JOIN reasons USING (period)
        """, [*args, *bounds, *reason_bounds])

    keys = tuple(windows)
    totals_by_key, ends = {}, {key: {} for key in keys}
    for row in result:
        key = keys[row["period"]]
        totals_by_key[key] = row
        if row["n"] is not None:
            ends[key][row["reason"]] = row["n"]
    return {key: _format_totals(totals_by_key[key], ends[key]) for key in keys}


def _format_totals(r, ends):
    return {
        "requests": r["reqs"], "users": r["users"],
        "input_tokens": r["in_tok"], "output_tokens": r["out_tok"],
        "cache_tokens": r["cache_tok"],
        "tokens": r["in_tok"] + r["out_tok"] + r["cache_tok"],
        "cost": r["cost"], "actual_cost": r["actual_cost"],
        "avg_ms": (r["dur_ms"] / r["dur_rows"]) if r["dur_rows"] else 0,
        "frt_ms": r["frt_ms"], "frt_samples": r["frt_rows"] or 0,
        "duration_samples": r["dur_rows"] or 0,
        "long": r["long_rows"] or 0,
        "failed": sum(n for k, n in ends.items() if k != "done"),
        "end_reasons": ends,
    }


def traffic(conn, now):
    """全站只读概览，显式刷新时查今天与历史，定时刷新仅查近五分钟。"""
    start = (now + 28800) // 86400 * 86400 - 28800
    return dict(conn.execute(f"""SELECT
        COALESCE(SUM(CASE WHEN created_at>=? AND policy='balance' THEN actual_cost END),0) wallet,
        COALESCE(SUM(CASE WHEN created_at>=? AND policy='subscription' THEN actual_cost END),0) plans,
        SUM(json_extract(snap,'$.cache_read_tokens')) reads,
        SUM(COALESCE(json_extract(snap,'$.total_ctx'),input_tokens)) inputs
        FROM (SELECT created_at,actual_cost,input_tokens,{USAGE_SNAPSHOT_SQL} snap,
              json_extract({USAGE_SNAPSHOT_SQL},'$.policy') policy FROM usage_logs)""", (start,start)).fetchone())


def pace(conn, now):
    return dict(conn.execute(f"""SELECT COUNT(*)/5.0 rpm,
        COALESCE(SUM(COALESCE(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx'),input_tokens)+output_tokens),0)/5.0 tpm
        FROM usage_logs WHERE created_at>? AND created_at<=?""", (now-300,now)).fetchone())
