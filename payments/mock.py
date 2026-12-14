#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
mock 支付渠道 —— 本地测试与二次开发用。

create_payment 返回一个"确认支付"页面链接;打开即触发回调路径,视为付款成功。
verify_notify 只校验单号存在(无签名),生产环境不要启用。
"""
import urllib.parse

from core import site_settings as S
from core.payments import PaymentProvider, register_provider


class MockProvider(PaymentProvider):
    name = "mock"
    display_name = "本地测试(mock)"

    def create_payment(self, order):
        # 直接指向本站的 notify 端点,GET 也能触发(仅 mock 如此)
        qs = urllib.parse.urlencode({
            "out_trade_no": order["out_trade_no"],
            "trade_no": "MOCK-" + str(order["id"]),
            "amount": order["amount"],
            **({"payer": order["user_id"],"pid":"mock"} if order.get("checkout") else {}),
        })
        return {"pay_url": f"{S.site_url().rstrip('/')}/pay/notify/mock?{qs}",
                "note": "mock 渠道:打开链接即视为付款成功"}

    def verify_notify(self, headers, raw_body, params=None):
        data = dict(params or {})
        if not data and raw_body:
            data = {k: v[0] for k, v in
                    urllib.parse.parse_qs(raw_body.decode("utf-8", "replace")).items()}
        out_trade_no = data.get("out_trade_no")
        if not out_trade_no:
            return None
        amount = data.get("amount")
        try:
            amount = float(amount) if amount is not None else None
        except (TypeError, ValueError):
            amount = None
        return {"out_trade_no": out_trade_no,
                "trade_no": data.get("trade_no") or "",
                "payer": data.get("payer"), "pid": data.get("pid"),
                "amount": amount}

    def query_order(self, out_trade_no):
        return None


register_provider(MockProvider())


def refund_result(db, line, query_only):
    """仅本地模拟。渠道凭据先独立提交，查单不能生成新的成功回执。"""
    import json

    with db._conn() as c:
        if not query_only:
            data = dict(execution=line["execution"], order=line["out_trade_no"],
                        channel_trade=line["payment_trade_no"], merchant=line["pay_merchant_id"],
                        paid=line["paid"], unit=line["unit"], result="success",
                        receipt="MOCK-RETURN-"+line["execution"])
            c.execute("""INSERT INTO mock_returns(execution,reply) VALUES(?,?)
                         ON CONFLICT(execution) DO NOTHING""", (line["execution"],json.dumps(data)))
        stored = c.execute("SELECT reply FROM mock_returns WHERE execution=?", (line["execution"],)).fetchone()
    return json.loads(stored["reply"]) if stored else None
