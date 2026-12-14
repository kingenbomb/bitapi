"""运营概览。调用指标按结算日志读取，收付按流水及已完成订单读取。"""

from datetime import datetime

from core.clock import SITE_TZ, day_start as site_day_start


def _window_stats(db, since, usage):
    """一个时间窗的经营读数:用量合计 + 流水按原因 + 已完成订单。"""
    ledger = db.ledger_by_reason(since)
    orders = db.orders_completed(since, recharge_only=True)

    def amt(reason):
        return (ledger.get(reason) or {}).get("amount") or 0.0

    return {
        "usage": usage,
        "orders": orders,
        # 进账:充值(订单真金白银)+ 兑换码(可能是站长送的也可能是卖的,分开列)
        "recharge": amt("recharge"),
        "redeem": amt("redeem"),
        # 消费:balance 策略下真实从余额扣掉的钱(usage 流水是负数,取反)
        "consumed": -amt("usage"),
        # 套餐售卖:购买是负数流水,取反就是卖出的额度
        "plans": -amt("plan"),
        # 营销支出:签到 + 注册赠额 + 返佣 + 管理员手工加的
        "giveaway": amt("checkin") + amt("signup") + amt("affiliate") + max(amt("admin"), 0.0),
        "ledger": ledger,
    }


def dashboard(db, *, now, days):
    """一次确定所有窗口，历史累计包含时间未知的旧记录。"""
    day_start = site_day_start(now)
    week = now - 7 * 86400
    month = now - 30 * 86400
    starts = {"today": day_start, "week": week, "month": month}
    usage = db.usage_windows({"all": None, **starts})
    windows = {key: _window_stats(db, start, usage[key]) for key, start in starts.items()}
    top_users = db.usage_group_by("user_id", since=week, limit=10)
    brief = db.users_brief([x["key"] for x in top_users])
    for x in top_users:
        x.update(brief.get(x["key"], {}))
    # 近 N 天按本地日历日补齐:没记录的日子也要有格子,折线不能把空天画成直连
    raw = {r["date"]: r for r in db.usage_daily_all(days=days, now=now)}
    series = []
    for k in range(days - 1, -1, -1):
        d = datetime.fromtimestamp(now - k * 86400, SITE_TZ).date().isoformat()
        r = raw.get(d) or {"requests": 0, "users": 0, "tokens": 0, "cost": 0.0}
        series.append({"date": d, "label": d[5:], "requests": r["requests"],
                       "users": r["users"], "tokens": r["tokens"], "cost": r["cost"]})
    return {
        "generated_at": now,
        "latest_call": db.latest_call(),
        "windows": windows,
        "total_usage": usage["all"],
        "series": series,
        "by_channel": db.usage_group_by("channel", since=week),
        "by_model": db.usage_group_by("model", since=week, limit=12),
        "top_users": top_users,
        "users": {
            "total": db.count_users(),
            "new_today": db.count_users_since(day_start),
            "new_week": db.count_users_since(week),
            "new_month": db.count_users_since(month),
            "active_today": windows["today"]["usage"]["users"],
            "active_week": windows["week"]["usage"]["users"],
            "active_month": windows["month"]["usage"]["users"],
        },
        "balances": db.balance_totals(),
    }
