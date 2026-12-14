#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
订单 —— 创建、回调处理、到账。

状态机: pending → paid → recharging → completed,旁支 expired / failed。

回调安全六层(缺一不可):
  1. provider.verify_notify 内验签(core 不知道各渠道签名规则)
  2. 渠道必须在启用列表里 + 单号的 provider 必须与回调入口一致
     (否则可以用弱渠道建单、拿单号去打强渠道的 notify)
  3. 金额闸门:实付人民币与下单时冻结的应收人民币比对,少付不到账
  4. out_trade_no 唯一索引(建单时)
  5. 状态条件更新:mark_order_paid 只在 pending/expired/failed 时生效,
     rowcount==0 即视为已处理(重放直接返回成功)
  6. 租约乐观锁:paid→recharging 抢占并递增 lease_version,
     completed 时校验版本,防并发重复到账

到账不直接改 balance,而是造一张内部兑换码再兑付 —— 复用兑换码的并发安全。

迟到的合法回调**不设时间上界**:签名伪造不出来,能进来的就是用户真付了钱,
所以 expired → paid 是允许的(tests/test_orders.py 的 test_expire_orders 锁了这条)。
"""
import math
import secrets
import time
from decimal import Decimal, InvalidOperation

from core.hooks import emit
from core.payments import NOT_PAID, get_provider
from core import checkout, referrals, subscriptions
from core import site_settings as S
from core.wallet import Conflict
from core.redeem import redeem
from core.credit import publish_balance_change



def _reject(reason, provider_name, otn=None, extra=""):
    """拒绝一笔回调时留痕。不打回调原文 —— 里面有签名和可能的 PII。"""
    print(f"[bitapi] 支付回调拒绝 provider={provider_name} "
          f"out_trade_no={otn or '-'} reason={reason}"
          + (f" {extra}" if extra else ""), flush=True)


class OrderError(Exception):
    def __init__(self, code, detail):
        super().__init__(detail)
        self.code = code
        self.detail = detail


def _out_trade_no():
    return f"PG{int(time.time())}{secrets.token_hex(4).upper()}"


def create_order(db, user, amount, provider_name):
    """建单并向渠道发起支付。返回 (order, pay_info)。"""
    try:
        amount = float(amount)
    except (TypeError, ValueError) as e:
        raise OrderError("INVALID_AMOUNT", "amount must be a number") from e
    if not math.isfinite(amount) or amount <= 0:
        raise OrderError("INVALID_AMOUNT", "amount must be positive")
    min_topup = S.min_topup()
    if amount < min_topup:
        raise OrderError("BELOW_MIN_TOPUP",
                         f"minimum topup is {min_topup:g} USD")
    provider = get_provider(provider_name)
    if not S.payment_enabled() or provider is None or provider_name not in S.payment_providers():
        raise OrderError("PROVIDER_UNAVAILABLE", f"unknown provider: {provider_name}")

    if provider_name in ("wechat", "alipay"):
        raise OrderError("QUOTE_REQUIRED", "扫码支付请通过收银台确认报价")
    now = int(time.time())
    for _ in range(5):  # out_trade_no 撞号重试
        otn = _out_trade_no()
        if db.get_order_by_trade_no(otn) is None:
            break
    else:
        raise OrderError("ORDER_ALLOC_FAILED", "failed to allocate order no")

    # 到账用的内部兑换码(与订单一一对应,幂等的物理载体)
    recharge_code = f"PAY-{otn}"
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        from core import site_release
        if not site_release.enabled(c, "recharge"):
            raise OrderError("PROVIDER_UNAVAILABLE", "站点已暂停充值")
        rule = checkout.rules(c)
        if rule["recharge_channels"] and provider_name not in rule["recharge_channels"]:
            raise OrderError("PROVIDER_UNAVAILABLE", "channel not enabled for topup")
        try:
            checkout.check_pending(c,user["id"],now,rule)
        except Conflict as exc:
            raise OrderError("PENDING_LIMIT",str(exc)) from exc
        oid = db.create_order(user["id"],otn,amount,provider_name,expires_at=now+rule["ttl"],
                              recharge_code=recharge_code,transaction=c)
    order = db.get_order(oid)
    try:
        pay_info = provider.create_payment(dict(order,payment_title=rule["title"]+"-"+otn) if rule["revision"] else order)
    except Exception as e:
        # 渠道没接上就别留一张无主 pending 单在列表里污染统计
        db.fail_order(otn)
        raise OrderError("PROVIDER_ERROR", str(e)) from e
    # 冻结应收人民币:此后回调金额比对以这个值为准,改汇率不影响在途单
    cny = pay_info.get("amount_cny")
    if provider_name == "epay" and cny is None:
        db.fail_order(otn)
        raise OrderError("BAD_PAYABLE", "missing CNY quote")
    if cny is not None:
        # 与配置无关的下限:0 元应收不是合法订单,不该有能落库的路径。
        # 冻结值一旦是 0(汇率填 0)或负数,金额闸门的比大小就恒成立,
        # 用户零成本拿全额额度 —— 所以这里拒绝建单,而不是留给闸门去挡。
        if not math.isfinite(float(cny)) or not (float(cny) >= 0.01):
            db.fail_order(otn)
            raise OrderError("BAD_PAYABLE",
                             f"payable amount {cny} is not chargeable"
                             f" (check the exchange rate setting)")
        if (provider_name == "epay" and not pay_info.get("merchant_id")) or not db.set_order_pay_amount_cny(
                otn, cny, pay_info.get("merchant_id")):
            db.fail_order(otn)
            raise OrderError("BAD_PAYABLE", "missing merchant or frozen quote")
        order = db.get_order(oid)
    if pay_info.get("pay_url"):
        with db._conn() as c:
            c.execute("""INSERT INTO checkout_quotes(token,user_id,kind,terms,created_at,expires_at,order_id,pay_url)
                VALUES(?,?,'recharge','{}',?,?,?,?)""", (secrets.token_urlsafe(24),user["id"],now,
                order["expires_at"],oid,pay_info["pay_url"]))
    return order, pay_info


def _payment_matches(order, payment):
    """人工查单、巡检与异步回调使用同一个冻结报价。"""
    if not isinstance(payment, dict):
        return False
    if order["provider"] == "mock" and order.get("pay_merchant_id") == "mock":
        return (payment.get("pid") == "mock" and str(payment.get("payer")) == str(order["user_id"])
                and payment.get("out_trade_no") == order["out_trade_no"]
                and payment.get("trade_no") == "MOCK-" + order["out_trade_no"]
                and payment.get("amount") == order["amount"])
    if order["provider"] in ("alipay", "wechat"):
        if (not order.get("pay_merchant_id") or payment.get("pid") != order["pay_merchant_id"]
                or payment.get("out_trade_no") != order["out_trade_no"]
                or payment.get("type") != order["provider"] or not str(payment.get("trade_no") or "").strip()
                or order.get("pay_amount_cny") is None):
            return False
    if order["provider"] == "epay":
        if (not order.get("pay_merchant_id") or payment.get("pid") != order["pay_merchant_id"]
                or payment.get("out_trade_no") != order["out_trade_no"]
                or payment.get("type") != "alipay" or not str(payment.get("trade_no") or "").strip()
                or order.get("pay_amount_cny") is None):
            return False
    want = order.get("pay_amount_cny")
    if want is None:
        return True
    try:
        expected = Decimal(str(want))
        got = Decimal(str(payment.get("amount_cny")))
        return (got.is_finite() and expected.is_finite() and got >= expected >= Decimal("0.01")
                and (order["provider"] not in ("alipay","wechat") or got == expected)
                and got == got.quantize(Decimal("0.01")))
    except InvalidOperation:
        return False


def settle_query(db, order, result):
    order = db.get_order_by_trade_no(order["out_trade_no"])
    if (not order or order["provider"] not in S.payment_providers() or not result
            or result.get("status") != "paid" or not checkout.accept(db,order,result,"query")):
        return False
    return fulfil(db, order["out_trade_no"])


def handle_notify(db, provider_name, headers, raw_body, params=None):
    """处理支付回调。返回 (ok:bool, message:str)。

    ok=True 表示「已受理,别再重试」—— 包括未知订单、已完成、以及一笔正常失败的
    通知。只有验签失败和明确的拒绝(渠道不匹配、金额不符)才返回 False。
    真正的到账只在状态机允许时发生一次。
    """
    provider = get_provider(provider_name)
    if provider is None:
        _reject("unknown provider", provider_name)
        return False, f"unknown provider: {provider_name}"
    if provider_name not in S.payment_providers():
        # 建单侧查了这个,回调侧原先没查 —— 关掉一个渠道之后它的入账口还开着
        _reject("provider disabled", provider_name)
        return False, f"provider disabled: {provider_name}"
    try:
        verified = provider.verify_notify(headers, raw_body, params=params)
    except TypeError:  # provider 未实现 params 形参
        verified = provider.verify_notify(headers, raw_body)

    if verified is NOT_PAID:
        # 验签通过,只是这笔没成功。必须 ack,否则渠道会无限重试一笔正常失败的通知。
        return True, "success"
    if not verified:
        _reject("bad signature", provider_name)
        return False, "signature verification failed"

    otn = verified.get("out_trade_no")
    order = db.get_order_by_trade_no(otn)
    if order is None:
        checkout.note(db,provider_name,verified,"未匹配到本站订单")
        _reject("unknown order", provider_name, otn)
        return True, "unknown order (ignored)"
    if order["provider"] != provider_name:
        # 用弱渠道建单、拿单号去打强渠道的 notify
        checkout.note(db,provider_name,verified,"支付渠道不匹配")
        _reject("provider mismatch", provider_name, otn,
                f"order.provider={order['provider']}")
        return False, "provider mismatch"
    if not checkout.accept(db,order,verified,"notify"):
        _reject("amount mismatch", provider_name, otn)
        return False, "amount or merchant mismatch"
    if order["status"] == "completed":
        return True, "already completed"
    fulfil(db, otn)
    return True, "ok"


def fulfil(db, out_trade_no):
    """到账:租约抢占 → 造码兑付 → completed。可安全重试。"""
    order = db.get_order_by_trade_no(out_trade_no)
    if order is None or order["status"] == "completed":
        return False

    lease = db.acquire_order_lease(out_trade_no)
    if lease is None:
        # 别的执行流正在处理(recharging),或状态不是 paid
        return False

    order = db.get_order_by_trade_no(out_trade_no)
    try:
        return _fulfil_lease(db,order,lease)
    except Conflict as exc:
        # 用户已收到同系列赠送、原订阅已续费等情况，保留已收款事实，不能覆盖权益。
        with db._conn() as c:
            if c.execute("""UPDATE orders SET status='paid' WHERE id=? AND lease_version=?
                    AND status='recharging'""",(order["id"],lease)).rowcount:
                amount_key = "amount_cny" if order["pay_amount_cny"] is not None else "amount"
                checkout.record(c,order["provider"],{"out_trade_no":out_trade_no,
                    "trade_no":order["payment_trade_no"],amount_key:order["pay_amount"]},str(exc),"fulfil")
        return False


def _fulfil_lease(db, order, lease):
    out_trade_no = order["out_trade_no"]
    user = db.get_user(order["user_id"])
    code = order.get("recharge_code") or f"PAY-{out_trade_no}"

    ledger = None
    idem = f"recharge:{out_trade_no}"
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        # 先验证租约，后续任一步失败时完成状态也在同一事务内回滚。
        if not db.complete_order(out_trade_no, lease, transaction=c):
            return False
        sale = c.execute("SELECT * FROM checkout_quotes WHERE order_id=? AND version_id IS NOT NULL",
                         (order["id"],)).fetchone()
        if sale:
            subscriptions.activate(c,order["user_id"],sale["version_id"],out_trade_no,sale["kind"],
                                   order["amount"],int(time.time()),target=sale["subscription_id"],
                                   previous=sale["previous"])
            return True
        existing = db.get_code(code, transaction=c)
        if not existing:
            db.create_code(code, order["amount"], type="balance", notes=f"order {out_trade_no}", transaction=c)
            existing = db.get_code(code, transaction=c)
        if existing["type"] != "balance" or existing["value"] != order["amount"]:
            raise OrderError("CODE_MISMATCH", "recharge code value mismatch")
        if existing["status"] == "used":
            # 兼容旧版已占用后中断的订单。禁止将他人的流水视为本单入账。
            if existing["used_by"] != user["id"]:
                raise OrderError("CODE_MISMATCH", "recharge code owner mismatch")
            row, created = db.apply_credit(user["id"], order["amount"], "recharge", idem,
                {"order_id": order["id"], "out_trade_no": out_trade_no, "code": code}, transaction=c)
            if row["user_id"] != user["id"] or row["amount"] != order["amount"] or row["reason"] != "recharge":
                raise OrderError("CREDIT_MISMATCH", "recharge ledger mismatch")
            if created:
                ledger = row
        else:
            ledger, _ = redeem(db, code, user, reason="recharge", idem_key=idem,
                meta={"order_id": order["id"], "out_trade_no": out_trade_no}, notify=False, transaction=c)
        managed_rebate = referrals.recharge(c,order,user)
    if ledger:
        publish_balance_change(ledger)
    order = db.get_order_by_trade_no(out_trade_no)
    inviter_id = (user or {}).get("inviter_id")
    if managed_rebate:
        order["managed_rebate"] = True
    emit("order.paid", order=order, user=user,
         inviter=db.get_user(inviter_id) if inviter_id else None)
    return True


def poll_pending(db, limit=200):
    """主动查单兜底。返回补到账的笔数。

    扫描范围含 expired,不只是 pending:ORDER_TTL 默认 1800 秒而对账 600 秒一跳,
    用户扫码后去吃饭、四十分钟回来才付款,订单早已被翻成 expired ——
    只扫 pending 的话这种单永久失联,而钱是真付了的。
    """
    done = 0
    enabled = set(S.payment_providers())
    for status in ("pending", "expired"):
        for order in db.list_orders(status=status, limit=limit):
            if order["provider"] not in enabled:
                # 与 handle_notify 同一个开关:关掉渠道就该两条路一起关。
                # 少了这句,「关渠道」关得住回调却关不住查单补账,
                # 同一个开关在两条路上有两种解释。
                continue
            provider = get_provider(order["provider"])
            if provider is None:
                continue
            try:
                res = provider.query_order(order["out_trade_no"])
            except Exception as e:
                print(f"[bitapi] 查单失败 {order['out_trade_no']}: {e}", flush=True)
                continue
            if res and res.get("status") == "paid":
                if settle_query(db, order, res):
                    done += 1
                    print(f"[bitapi] 查单补到账 {order['out_trade_no']}", flush=True)
    return done


# paid / recharging 停留超过这么久就算卡住。fulfil 本身是毫秒级的;留这么宽是给
# 「回调线程刚 mark_paid、fulfil 还没跑完」和「对账循环恰好同时扫到」让路。
STUCK_AFTER = 600


def recover_stuck(db, now=None, limit=200):
    """把卡在 paid / recharging 的单重新走完到账。返回 (补到账笔数, 仍卡住的订单列表)。

    poll_pending 只扫 pending/expired:一笔单在 mark_order_paid 之后、fulfil 之前
    进程死掉,状态就是 paid,钱收了、额度没到,而且再也没有任何路径会碰它 ——
    原先只有站长手点「查单」能救。这里不问上游(已经知道付了),直接 fulfil。
    仍完成不了的发 order.stuck 事件,由告警插件通知站长。
    """
    now = int(now if now is not None else time.time())
    db.release_stale_leases(now - STUCK_AFTER)
    recovered, stuck = 0, []
    for order in db.list_orders(status="paid", limit=limit):
        try:
            if fulfil(db, order["out_trade_no"]):
                recovered += 1
                print(f"[bitapi] 卡住的已付订单补到账 {order['out_trade_no']}", flush=True)
                continue
        except Exception as e:
            print(f"[bitapi] 订单 {order['out_trade_no']} 到账失败: {e}", flush=True)
        fresh = db.get_order_by_trade_no(order["out_trade_no"])
        if (fresh and fresh["status"] in ("paid", "recharging")
                and (fresh.get("paid_at") or now) < now - STUCK_AFTER):
            stuck.append(fresh)
    for order in stuck:
        emit("order.stuck", order=order, age=now - (order.get("paid_at") or now))
    return recovered, stuck


def reconcile_orders(db, now=None):
    """对账一跳:**先查上游、再救卡单、后写过期**。返回 (补到账笔数, 新过期笔数)。

    顺序是关键。反过来先过期再查单,同一跳里刚被翻成 expired 的单要等下一跳才被查,
    而 poll_pending 若只扫 pending 就永远等不到。

    这个函数是同步的、可直接调用的 —— 它就是 server.py 那个 async 循环里的订单部分,
    抽出来是为了能测:一个 async while True 里的逻辑没法写断言。
    """
    now = int(now if now is not None else time.time())
    credited = poll_pending(db)
    recovered, _ = recover_stuck(db, now)
    expired = db.expire_orders(now)
    return credited + recovered, expired
