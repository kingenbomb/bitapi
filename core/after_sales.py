"""售后财务。按各自原始业务事实裁决，借用事务只返回待发布的流水。"""

from decimal import Decimal
import json
import time

from core import cases, refundable, wallet
from core.cases import check, emit, require
from core.refundable import dec
from core.wallet import Conflict

POLICIES = ("unused", "duplicate", "unauthorized", "failure", "platform", "contract")


def _person(c, uid):
    check(
        uid and c.execute("SELECT id FROM users WHERE id=? AND status='active'", (uid,)).fetchone(),
        "找不到有效账户",
    )


def invoices(c, actor, uid, req, staff, parent=None, orders=None):
    numbers = req.orders if orders is None else orders
    from core import site_release
    check(site_release.enabled(c,"invoices"),"站点已暂停新开票申请")
    if uid < 0:
        from core import organizations
        organizations.member(c, -uid, actor, True)
        names = {r[0] for n in numbers for r in c.execute(
            """SELECT x.payer FROM org_orders x JOIN orders o ON o.id=x.order_id
               WHERE x.org_id=? AND o.out_trade_no=?""",(-uid,n))}
        check(len(names)==1, "只能使用付款时的同一企业抬头")
        req = req.model_copy(update={"buyer":names.pop()})
    else:
        _person(c, uid)
    check(req.buyer and len(set(numbers)) == len(numbers) > 0, "请核对抬头并选择未占用的付款")
    options = {o["out_trade_no"]: o for o in refundable.facts(c, uid)["items"]}
    groups = {}
    for number in numbers:
        o = options.get(number)
        check(o and o["billable"] > 0, "所选付款不属于此账户、缺实付凭据或已占用")
        groups.setdefault(o["unit"], []).append(o)
    ids = []
    for unit, items in groups.items():
        amount = sum((dec(o["billable"]) for o in items), Decimal(0))
        title = "重开申请" if parent else "合并开票" if len(items) > 1 else ("企业开票" if uid<0 else "个人开票")
        cid = cases.create(
            c,
            actor,
            staff,
            uid,
            "invoice",
            title,
            req.note or "申请测试票据",
            category="enterprise" if uid < 0 else "personal",
            order=items[0]["out_trade_no"] if len(items) == 1 else None,
            state="review",
            parent=parent,
        )
        c.execute(
            "INSERT INTO service_invoices(case_id,buyer,seller,unit,total) VALUES(?,?,?,?,?)",
            (cid, req.buyer, "bit-api · 测试收款方", unit, float(amount)),
        )
        for o in items:
            refundable.lock(
                c, cid, uid, "invoice", o, dec(o["amount"]) - dec(o["refunded"]), o["billable"], 0
            )
        ids.append(cid)
    return ids


def reissue(c, r, actor, req, staff):
    check(r["kind"] == "invoice" and r["state"] == "red", "只能重开已红冲的原票")
    check(
        not c.execute(
            """SELECT id FROM service_cases WHERE parent_id=? AND kind='invoice'
          AND state<>'rejected'""",
            (r["id"],),
        ).fetchone(),
        "原票已申请重开",
    )
    lines = refundable.lines(c, r["id"])
    orders = [line["out_trade_no"] for line in lines]
    docs = invoices(c, actor, r["user_id"], req, staff, r["id"], orders)
    check(
        len(docs) == 1
        and [(l["order_id"], l["paid"]) for l in lines]
        == [(l["order_id"], l["paid"]) for l in refundable.lines(c, docs[0])],
        "原付款已退款或变更，请按剩余依据重新申请",
    )
    emit(c, r, actor, staff, "reissue", f"已申请重开，关联案件 #{docs[0]}")
    return docs[0]


def invoice_action(c, r, actor, perms, req):
    cid = r["id"]
    a = req.action
    if a == "red":
        require(perms, "review_case")
        check(r["state"] == "issued", "只可对已开具的原票整张红冲")
        c.execute("UPDATE service_invoices SET red_document=? WHERE case_id=?", (f"RED-{cid:08d}", cid))
        refundable.release(c, cid)
        state = "red"
    elif a == "issue":
        require(perms, "execute_case")
        check(r["state"] == "approved", "尚未批准开票")
        decision = c.execute("SELECT * FROM service_decisions WHERE case_id=?", (cid,)).fetchone()
        check(actor != decision["reviewer"], "复核人与开具人必须不同")
        c.execute("UPDATE service_invoices SET document=? WHERE case_id=?", (f"TEST-{cid:08d}", cid))
        c.execute(
            "UPDATE service_decisions SET executor=?,execution_at=? WHERE case_id=?",
            (actor, int(time.time()), cid),
        )
        state = "issued"
    else:
        require(perms, "review_case")
        check(r["state"] == "review" and a in ("approve", "reject"), "票据已处理或操作无效")
        check(actor != r["creator"], "不可审核自己补录的申请")
        inv = c.execute("SELECT total FROM service_invoices WHERE case_id=?", (cid,)).fetchone()
        c.execute(
            """INSERT INTO service_decisions(case_id,maker,policy,amount,reason,reviewer,decision,reviewed_at)
             VALUES(?,?,'invoice',?,?,?,?,?)""",
            (cid, r["creator"], inv[0], req.note, actor, a, int(time.time())),
        )
        state = "approved" if a == "approve" else "rejected"
        if a == "reject":
            refundable.release(c, cid)
    emit(c, r, actor, True, a, req.note, state=state)


def document(c, r, red):
    inv = c.execute("SELECT * FROM service_invoices WHERE case_id=?", (r["id"],)).fetchone()
    check(inv and inv["document"] and (not red or inv["red_document"]), "票据尚未生成")
    code = inv["red_document"] if red else inv["document"]
    lines = [
        "测试票据 · 非税务凭证 · 不可报销",
        "红冲记录" if red else ("企业测试票据" if r["user_id"]<0 else "个人测试票据"),
        f"编号  {code}",
        f"购买方  {inv['buyer']}",
        f"销售方  {inv['seller']}",
    ]
    if red:
        lines.append("原票  " + inv["document"])
    for line in refundable.lines(c, r["id"]):
        lines.append(f"{line['out_trade_no']}   {line['paid']} {line['unit']}")
    lines.append(f"合计  {'-' if red else ''}{inv['total']} {inv['unit']}")
    return code + ".txt", ("\ufeff" + "\n".join(lines)).encode()


def prepare(c, r, actor, perms, req):
    require(perms, "prepare_case")
    cid = r["id"]
    check(r["assignee"] == actor, "请由当前经办人处理")
    check(r["state"] in (*cases.MESSAGE_STATES, "draft"), "提交后不可改写草稿")
    if req.action == "withdraw":
        check(r["state"] == "draft", "没有可撤回的草稿")
        emit(c, r, actor, True, "withdraw", req.note, state="working", private=True)
        return
    if req.action == "draft":
        check(req.policy in POLICIES and req.amount, "请填写退款金额和政策依据")
        refundable.plan(c, r, req.amount)
        c.execute(
            """INSERT INTO service_decisions(case_id,maker,policy,amount,reason) VALUES(?,?,?,?,?)
         ON CONFLICT(case_id) DO UPDATE SET maker=excluded.maker,policy=excluded.policy,
         amount=excluded.amount,reason=excluded.reason""",
            (cid, actor, req.policy, req.amount, req.note),
        )
        emit(
            c,
            r,
            actor,
            True,
            "draft",
            req.note,
            private=True,
            state="draft",
            details={"amount": req.amount, "policy": req.policy},
        )
        return
    check(req.action == "submit" and r["state"] == "draft", "请先保存退款草稿")
    draft = c.execute("SELECT * FROM service_decisions WHERE case_id=?", (cid,)).fetchone()
    check(draft["maker"] == actor, "转派后请重新核对并保存草稿")
    from core import site_settings

    for o, take, paid in refundable.plan(c, r, draft["amount"]):
        check(
            o["provider"] == ("sandbox_bank" if r["user_id"] < 0 else "mock")
            and "mock" in site_settings.payment_providers(),
            "仅支持已启用的模拟支付原路退款，其他渠道不会冻结本金",
        )
        refundable.lock(c, cid, r["user_id"], "refund", o, take, paid, take)
    emit(c, r, actor, True, "submit", req.note, state="review")


def refund_review(c, r, actor, perms, req):
    require(perms, "review_case")
    cid = r["id"]
    check(r["state"] == "review" and req.action in ("approve", "reject"), "当前退款未在审核中")
    draft = c.execute("SELECT * FROM service_decisions WHERE case_id=?", (cid,)).fetchone()
    check(actor != draft["maker"], "经办人不可复核自己的申请")
    if req.action == "approve":
        require(cases.caps(c, draft["maker"]), "prepare_case", "desk", "amounts", "care")
        check(wallet.balances(c, r["user_id"])["debt"] <= 1e-12, "账户出现欠费，请先核对或驳回")
        state = "approved"
    else:
        state = "rejected"
        refundable.release(c, cid)
    c.execute(
        "UPDATE service_decisions SET reviewer=?,decision=?,reviewed_at=? WHERE case_id=?",
        (actor, req.action, int(time.time()), cid),
    )
    emit(c, r, actor, True, req.action, req.note, state=state)


def decide_usage(db, c, r, actor, perms, req):
    require(perms, "review_case")
    check(
        r["state"] in cases.MESSAGE_STATES and req.action in ("correct", "reject"), "此争议已处理或动作无效"
    )
    cid = r["id"]
    entries = []
    amount = 0
    if req.action == "correct":
        e = json.loads(r["evidence"])
        check(e == cases.owned_request(c, r["user_id"], r["request_id"]), "原计量凭据有变，请人工核对")
        check(e.get("hold_id") and req.amount, "缺少结算凭据或更正金额")
        covered = e["pricing"].get("policy") == "subscription"
        ceiling = dec(e["actual_cost"]) if covered else dec(e.get("debit")) - dec(e.get("gift"))
        check(dec(req.amount) <= ceiling, "更正不能超过原套餐消耗或实际扣款中的非赠款部分")
        amount = req.amount
        if not covered:
            check(e.get("ledger_id"), "原扣费流水缺失")
            entry, created = db.apply_credit(
                r["user_id"],
                amount,
                "usage_correction",
                f"usage-correct:{e['id']}",
                {"case_id": cid, "request_id": r["request_id"], "original": e["ledger_id"]},
                transaction=c,
            )
            check(created, "原请求已更正")
            entries.append(entry)
        c.execute(
            "INSERT INTO usage_adjustments VALUES(?,?,?,?,?)",
            (e["id"], cid, amount, entries[0]["id"] if entries else None, e["hold_id"]),
        )
    ledger_id = entries[0]["id"] if entries else None
    c.execute(
        """INSERT INTO service_decisions(case_id,maker,policy,amount,reason,reviewer,decision,reviewed_at,ledger_id)
        VALUES(?,?,'usage',?,?,?,?,?,?)""",
        (cid, r["creator"], amount, req.note, actor, req.action, int(time.time()), ledger_id),
    )
    emit(c, r, actor, True, req.action, req.note, state="corrected" if amount else "rejected")
    return entries


def register(c, actor, req):
    check(req.external and req.title and req.note, "请填写外部案件编号、主题和登记依据")
    if req.kind == "difference":
        check(req.batch, "请填写银行对账批次")
        check(req.category in ("missing", "amount", "duplicate", "unfulfilled", "other"), "请选择差异类型")
        owner = c.execute("SELECT user_id FROM orders WHERE out_trade_no=?", (req.order_no,)).fetchone()
        check(not owner or (owner[0] != actor and not cases.affiliated(c, owner[0], actor)), "不能经办本人的对账差异")
        return cases.create(
            c,
            actor,
            True,
            owner and owner[0],
            "difference",
            req.title,
            req.note,
            category=req.category,
            external=req.external,
            order=req.order_no,
            evidence={"batch": req.batch, "difference": req.difference, "unit": req.unit},
            file=req.file,
        )
    row = c.execute("SELECT * FROM orders WHERE out_trade_no=?", (req.order_no,)).fetchone()
    check(row and row["user_id"] != actor and not cases.affiliated(c, row["user_id"], actor), "请选择其他客户的原订单")
    uid = row["user_id"]
    if req.kind == "complaint":
        return cases.create(
            c,
            actor,
            True,
            uid,
            req.kind,
            req.title,
            req.note,
            external=req.external,
            order=req.order_no,
            evidence={"provider": row["provider"]},
            file=req.file,
        )
    check(req.kind == "chargeback" and req.amount, "请填写拒付金额")
    from core import site_settings

    check("mock" in site_settings.payment_providers(), "只支持启用模拟支付后登记拒付")
    basis = refundable.facts(c, uid)
    o = next((item for item in basis["items"] if item["id"] == row["id"]), None)
    check(
        o
        and o["kind"] == "recharge"
        and o["verified"]
        and not o["lock"]
        and dec(req.amount) <= dec(o["amount"]) - dec(o["refunded"]),
        "拒付须有实付充值凭据，且不能重复占用",
    )
    check(o["provider"] == "mock", "当前只支持模拟支付的拒付结果")
    cid = cases.create(
        c,
        actor,
        True,
        uid,
        "chargeback",
        req.title,
        req.note,
        order=req.order_no,
        external=req.external,
        state="evidence",
        file=req.file,
    )
    refundable.lock(
        c,
        cid,
        uid,
        "chargeback",
        o,
        req.amount,
        refundable.receipt_share(o, dec(req.amount)),
        min(o["refundable"], req.amount),
    )
    return cid


def settle_line(db, c, r, line, receipt):
    uid, cid = r["user_id"], r["id"]
    check(
        c.execute(
            """UPDATE service_locks SET state='settled',receipt=?
        WHERE case_id=? AND order_id=? AND state='locked'""",
            (receipt, cid, line["order_id"]),
        ).rowcount,
        "原单已结算",
    )
    entry, new = db.apply_credit(
        uid,
        -line["amount"],
        r["kind"],
        f"return:{line['execution']}",
        {
            "case_id": cid,
            "order_id": line["order_id"],
            "out_trade_no": line["out_trade_no"],
            "receipt": receipt,
            "unit": line["unit"],
            "paid": line["paid"],
        },
        transaction=c,
    )
    check(new, "已有同一执行编号的账务结果")
    c.execute("UPDATE service_locks SET ledger_id=? WHERE execution=?", (entry["id"], line["execution"]))
    rebate = refundable.recover_rebate(db, c, line)
    return [entry, rebate] if rebate else [entry]


def chargeback(db, c, r, actor, perms, req):
    cid = r["id"]
    if req.action == "evidence":
        require(perms, "prepare_case")
        check(r["state"] == "evidence", "举证已结束")
        emit(c, r, actor, True, "evidence", req.note, state="review", private=True, file=req.file)
        return []
    require(perms, "review_case")
    check(r["state"] == "review" and req.action in ("win", "lose"), "请先完成拒付举证")
    check(actor != r["creator"], "登记人不可自行裁决拒付")
    line = refundable.lines(c, cid)[0]
    if req.action == "win":
        refundable.release(c, cid)
        state = "won"
        entries = []
    else:
        entries = settle_line(db, c, r, line, r["external_ref"])
        state = "lost"
    emit(c, r, actor, True, req.action, req.note, state=state, private=True)
    return entries


def action(db, c, r, actor, perms, req):
    check(r["user_id"] != actor, "不得经办自己的案件")
    if cases.staff_action(c, r, actor, perms, req):
        return []
    check(req.note, "请填写处理依据")
    check(not req.file or req.action == "evidence", "附件请通过回复或内部备注提交")
    if r["kind"] == "refund":
        if req.action in ("draft", "withdraw", "submit"):
            prepare(c, r, actor, perms, req)
        else:
            refund_review(c, r, actor, perms, req)
    elif r["kind"] == "invoice":
        invoice_action(c, r, actor, perms, req)
    elif r["kind"] == "dispute":
        return decide_usage(db, c, r, actor, perms, req)
    elif r["kind"] == "chargeback":
        return chargeback(db, c, r, actor, perms, req)
    else:
        raise Conflict("当前阶段不能执行该动作")
    return []


def execute(db, cid, actor, req):
    """先提交执行意图。崩溃或响应不明时仅查原执行编号，不创建第二次退款。"""
    from core import site_settings
    from payments import mock

    enabled = "mock" in site_settings.payment_providers()
    querying = req.action == "query"
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        r, perms = cases.visible(c, cid, actor, True)
        require(perms, "execute_case")
        check(r["kind"] == "refund" and actor != r["user_id"], "不可执行此退款")
        if r["state"] == "refunded":
            return {"id": cid, "state": "refunded"}
        check(r["revision"] == req.revision, "案件有变更，请刷新后查看")
        check(req.note, "请填写执行依据")
        d = c.execute("SELECT * FROM service_decisions WHERE case_id=?", (cid,)).fetchone()
        check(d and d["decision"] == "approve" and actor != d["reviewer"], "须经其他复核人批准后再执行")
        active = [s for s in refundable.lines(c, cid) if s["state"] == "locked"]
        check(
            active
            and enabled
            and all(
                (s["provider"] == "mock"
                 and s["pay_merchant_id"] == "mock"
                 and s["payment_trade_no"] == "MOCK-" + s["out_trade_no"])
                or (r["user_id"] < 0 and s["provider"] == s["pay_merchant_id"] == "sandbox_bank"
                    and refundable.bank_receipt(c, r["user_id"], s["order_id"], s["payment_trade_no"], s["original"]))
                for s in active
            ),
            "当前仅支持已启用的本地模拟原路退款",
        )
        if querying:
            check(r["state"] in ("processing", "unknown"), "当前没有待查证的执行结果")
        else:
            check(r["state"] in ("approved", "failed"), "结果不明时请先查询原执行编号")
            check(wallet.balances(c, r["user_id"])["debt"] <= 1e-12, "请先核对欠费")
            c.execute(
                "UPDATE service_decisions SET executor=?,execution_at=? WHERE case_id=?",
                (actor, int(time.time()), cid),
            )
            emit(c, r, actor, True, "execute", req.note, state="processing", private=True)
    results = {}
    for line in active:
        try:
            results[line["execution"]] = mock.refund_result(db, line, querying)
        except Exception:
            results[line["execution"]] = None
    entries = []
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        r = dict(c.execute("SELECT * FROM service_cases WHERE id=?", (cid,)).fetchone())
        if r["state"] not in ("processing", "unknown"):
            return {"id": cid, "state": r["state"]}
        state = "refunded"
        for line in refundable.lines(c, cid):
            if line["state"] == "settled":
                continue
            reply = results.get(line["execution"])
            if not (
                isinstance(reply, dict)
                and reply.get("execution") == line["execution"]
                and reply.get("order") == line["out_trade_no"]
                and reply.get("merchant") == line["pay_merchant_id"]
                and reply.get("channel_trade") == line["payment_trade_no"]
                and reply.get("paid") == line["paid"]
                and reply.get("unit") == line["unit"]
                and reply.get("receipt") == "MOCK-RETURN-" + line["execution"]
            ):
                state = "unknown"
            elif reply.get("result") == "success":
                entries.extend(settle_line(db, c, r, line, reply["receipt"]))
            elif reply.get("result") == "failed":
                if state != "unknown":
                    state = "failed"
            else:
                state = "unknown"
        text = {
            "unknown": "渠道结果待查证，未结部分继续冻结",
            "refunded": "模拟原路退款已完成",
            "failed": "模拟渠道明确返回失败，等待按原执行编号重试",
        }[state]
        emit(c, r, actor, True, "query" if querying else "result", text, state=state)
    for entry in entries:
        wallet.publish_balance_change(entry)
    return {"id": cid, "state": state}
