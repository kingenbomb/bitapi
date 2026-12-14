"""支付宝当面付与微信支付 Native。预览只算报价，用户确认并建单后才请求渠道。"""
import base64
from datetime import datetime, timezone, timedelta
from decimal import Decimal, ROUND_HALF_UP
import json
import re
import secrets
import time
from urllib.parse import parse_qsl, urlencode

import httpx
from cryptography.exceptions import InvalidSignature
from cryptography.fernet import InvalidToken
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.exceptions import InvalidTag

import config as deployment
from core import portal_state, site_settings as settings, site_release, verification
from core.payments import NOT_PAID, PaymentProvider, register_provider

CHANNELS = ("alipay", "wechat")
FIELDS = {
    "alipay": ("alipay_app_id", "alipay_seller_id", "alipay_private_key", "alipay_public_key"),
    "wechat": ("wechat_app_id", "wechat_merchant_id", "wechat_serial", "wechat_key_id",
               "wechat_private_key", "wechat_public_key", "wechat_api_key"),
}
SECRETS = {k for keys in FIELDS.values() for k in keys if k.endswith("_key")}


def config(c, *, reveal=False):
    data = {}
    for names in FIELDS.values():
        for name in names:
            val = site_release.setting(c, name, "")
            if name in SECRETS:
                if val:
                    try:
                        val = verification._cipher(name).decrypt(val.encode()).decode()
                    except InvalidToken:
                        val = ""
                if not reveal:
                    data[name + "_set"] = bool(val)
                    continue
            data[name] = val
    return data


def _rsa(value, private=False):
    label = "PRIVATE KEY" if private else "PUBLIC KEY"
    # Password inputs can collapse line breaks when a PEM is pasted.
    pem = re.fullmatch(r"-----BEGIN ((?:RSA )?(?:PRIVATE|PUBLIC) KEY)-----(.*?)-----END \1-----", value, re.S)
    if pem:
        value = f"-----BEGIN {pem[1]}-----\n{''.join(pem[2].split())}\n-----END {pem[1]}-----"
    elif not value.startswith("-----BEGIN"):
        value = f"-----BEGIN {label}-----\n{value}\n-----END {label}-----"
    if private:
        key = serialization.load_pem_private_key(value.encode(), None)
        if not isinstance(key, rsa.RSAPrivateKey):
            raise ValueError
    else:
        key = serialization.load_pem_public_key(value.encode())
        if not isinstance(key, rsa.RSAPublicKey):
            raise ValueError
    if key.key_size < 2048:
        raise ValueError
    return key


def validate(c, patch):
    data = config(c, reveal=True)
    for k in data:
        if k not in patch:
            continue
        val = patch[k].strip()
        if k in SECRETS:
            if not val:
                patch.pop(k)
                continue
            try:
                if k == "wechat_api_key":
                    if len(val.encode("ascii")) != 32:
                        raise ValueError
                else:
                    _rsa(val, k.endswith("private_key"))
            except (TypeError, ValueError) as exc:
                raise ValueError("请核对微信 API v3 密钥长度或 RSA 密钥格式") from exc
            patch[k] = verification._cipher(k).encrypt(val.encode()).decode()
        elif val and not re.fullmatch("[A-Za-z0-9_-]{1,96}", val):
            raise ValueError("请核对应用 ID、商户号、证书序列号和公钥 ID")
        else:
            patch[k] = val
        data[k] = val
    selected = patch.get("payment_providers", site_release.setting(c, "payment_providers", deployment.PAYMENT_PROVIDERS))
    enabled = patch.get("payment_enabled", site_release.setting(c, "payment_enabled", True))
    site_url = patch.get("site_url", site_release.setting(c, "site_url", deployment.SITE_URL))
    for kind in CHANNELS:
        if kind in selected and enabled:
            if not all(data[k] for k in FIELDS[kind]):
                raise ValueError("请填写完整的商户配置后再启用" + ("支付宝" if kind == "alipay" else "微信支付"))
            if not site_url.startswith("https://"):
                raise ValueError("正式扫码支付需要 HTTPS 公网回调地址")


def _sign(key, raw):
    return base64.b64encode(_rsa(key, True).sign(raw, padding.PKCS1v15(), hashes.SHA256())).decode()


def _verify(key, raw, signature):
    _rsa(key).verify(base64.b64decode(signature, validate=True), raw, padding.PKCS1v15(), hashes.SHA256())


def _canonical(fields):
    return "&".join(f"{k}={v}" for k, v in sorted(fields.items()) if v and k != "sign").encode()


def _unique(pairs):
    d = dict(pairs)
    if len(d) != len(pairs):
        raise ValueError("duplicate parameter")
    return d


class Native(PaymentProvider):
    def _settings(self):
        return config(portal_state.USER_DB._conn(), reveal=True)

    def _ready(self):
        fields = self._settings()
        return settings.site_url().startswith("https://") and all(fields[k] for k in FIELDS[self.name])

    def create_payment(self, order):
        d = self._settings()
        paid = (Decimal(str(order["amount"])) * Decimal(str(settings.epay_usd_rate()))).quantize(
            Decimal("0.01"), rounding=ROUND_HALF_UP)
        return dict(merchant_id=self.merchant(d), amount_cny=float(paid), pay_url=None)

    def verify_notify(self, headers, raw_body, params=None):
        try:
            return self._notify(self._settings(), headers, raw_body)
        except (InvalidSignature, InvalidTag, KeyError, TypeError, ValueError, AttributeError):
            return None


class Alipay(Native):
    name = "alipay"
    display_name = "支付宝"

    def merchant(self, d):
        return d["alipay_app_id"] + "/" + d["alipay_seller_id"]

    def _call(self, d, method, biz):
        fields = dict(app_id=d["alipay_app_id"], method=method, format="JSON", charset="utf-8",
                      sign_type="RSA2", timestamp=datetime.now(timezone(timedelta(hours=8))).strftime("%Y-%m-%d %H:%M:%S"),
                      version="1.0", biz_content=json.dumps(biz, ensure_ascii=False, separators=(",", ":")))
        if method.endswith("precreate"):
            fields["notify_url"] = settings.site_url().rstrip("/") + "/pay/notify/alipay"
        fields["sign"] = _sign(d["alipay_private_key"], _canonical(fields))
        response = httpx.post("https://openapi.alipay.com/gateway.do", data=fields, timeout=10, trust_env=False)
        response.raise_for_status()
        raw = response.content.decode("utf-8")
        name = method.replace(".", "_") + "_response"
        envelope = json.loads(raw, object_pairs_hook=_unique)
        match = re.match(r'\s*\{\s*"' + name + r'"\s*:\s*', raw)
        if not match:
            raise ValueError("支付宝响应不完整")
        payload, end = json.JSONDecoder(object_pairs_hook=_unique).raw_decode(raw, match.end())
        _verify(d["alipay_public_key"], raw[match.end():end].encode(), envelope["sign"])
        if payload.get("code") != "10000":
            raise ValueError("支付宝未受理订单")
        return payload

    def qr(self, d, order):
        data = self._call(d, "alipay.trade.precreate", dict(out_trade_no=order["out_trade_no"],
            seller_id=d["alipay_seller_id"], total_amount=f"{order['pay_amount_cny']:.2f}",
            subject=order["title"], time_expire=datetime.fromtimestamp(order["expires_at"],
                timezone(timedelta(hours=8))).strftime("%Y-%m-%d %H:%M:%S")))
        if data.get("out_trade_no") != order["out_trade_no"] or not data["qr_code"].startswith("https://"):
            raise ValueError("支付宝订单不匹配")
        return data["qr_code"]

    def _result(self, d, p):
        if p.get("trade_status") not in ("TRADE_SUCCESS", "TRADE_FINISHED"):
            return NOT_PAID
        if not p.get("seller_id") or not p.get("app_id") or p["seller_id"] != d["alipay_seller_id"] or p["app_id"] != d["alipay_app_id"]:
            return None
        return dict(status="paid", pid=p["app_id"] + "/" + p["seller_id"], type="alipay",
                    out_trade_no=p["out_trade_no"], trade_no=p["trade_no"], amount_cny=p["total_amount"])

    def _notify(self, d, headers, raw):
        p = _unique(parse_qsl(raw.decode(), keep_blank_values=True, strict_parsing=True))
        if p.pop("sign_type") != "RSA2":
            return None
        _verify(d["alipay_public_key"], _canonical(p), p["sign"])
        return self._result(d, p)

    def query_order(self, out_trade_no):
        d = self._settings()
        row = self._call(d, "alipay.trade.query", {"out_trade_no": out_trade_no})
        result = self._result(d, row)
        return result if isinstance(result, dict) else None


class WeChat(Native):
    name = "wechat"
    display_name = "微信支付"

    def merchant(self, d):
        return d["wechat_app_id"] + "/" + d["wechat_merchant_id"]

    def _unpack(self, d, headers, raw):
        h = {k.lower(): v for k, v in headers.items()}
        ts = h["wechatpay-timestamp"]
        if h["wechatpay-serial"] != d["wechat_key_id"] or abs(int(ts) - time.time()) > 300:
            raise ValueError("微信支付签名信息无效")
        data = (ts + "\n" + h["wechatpay-nonce"] + "\n").encode() + raw + b"\n"
        _verify(d["wechat_public_key"], data, h["wechatpay-signature"])
        return json.loads(raw, object_pairs_hook=_unique)

    def _call(self, d, path, body=None):
        method = "GET" if body is None else "POST"
        raw = "" if body is None else json.dumps(body, ensure_ascii=False, separators=(",", ":"))
        ts, nonce = str(int(time.time())), secrets.token_hex(16)
        sig = _sign(d["wechat_private_key"], f"{method}\n{path}\n{ts}\n{nonce}\n{raw}\n".encode())
        auth = (f'WECHATPAY2-SHA256-RSA2048 mchid="{d["wechat_merchant_id"]}",nonce_str="{nonce}",'
                f'timestamp="{ts}",serial_no="{d["wechat_serial"]}",signature="{sig}"')
        response = httpx.request(method, "https://api.mch.weixin.qq.com" + path, content=raw.encode(),
            headers={"Authorization": auth, "Content-Type": "application/json", "Accept": "application/json",
                     "Wechatpay-Serial": d["wechat_key_id"]}, timeout=10, trust_env=False)
        response.raise_for_status()
        return self._unpack(d, response.headers, response.content)

    def qr(self, d, order):
        data = self._call(d, "/v3/pay/transactions/native", dict(appid=d["wechat_app_id"],
            mchid=d["wechat_merchant_id"], description=order["title"], out_trade_no=order["out_trade_no"],
            time_expire=datetime.fromtimestamp(order["expires_at"], timezone.utc).isoformat(),
            notify_url=settings.site_url().rstrip("/") + "/pay/notify/wechat",
            amount=dict(total=int(Decimal(str(order["pay_amount_cny"])) * 100), currency="CNY")))
        if not data["code_url"].startswith("weixin://"):
            raise ValueError("微信付款码无效")
        return data["code_url"]

    def _result(self, d, value):
        if value.get("trade_state") != "SUCCESS":
            return NOT_PAID
        if (value.get("appid") != d["wechat_app_id"] or value.get("mchid") != d["wechat_merchant_id"]
                or value.get("trade_type") != "NATIVE" or value["amount"]["currency"] != "CNY"
                or type(value["amount"]["total"]) is not int):
            return None
        return dict(status="paid", pid=value["appid"] + "/" + value["mchid"], type="wechat",
                    out_trade_no=value["out_trade_no"], trade_no=value["transaction_id"],
                    amount_cny=str(Decimal(value["amount"]["total"]) / 100))

    def _notify(self, d, headers, raw):
        outer = self._unpack(d, headers, raw)
        item = outer["resource"]
        if outer.get("event_type") != "TRANSACTION.SUCCESS" or item["algorithm"] != "AEAD_AES_256_GCM":
            return None
        plain = AESGCM(d["wechat_api_key"].encode()).decrypt(item["nonce"].encode(),
                base64.b64decode(item["ciphertext"], validate=True), item["associated_data"].encode())
        return self._result(d, json.loads(plain, object_pairs_hook=_unique))

    def query_order(self, out_trade_no):
        d = self._settings()
        if not re.fullmatch("[A-Za-z0-9_-]+", out_trade_no):
            return None
        path = "/v3/pay/transactions/out-trade-no/" + out_trade_no + "?" + urlencode({"mchid": d["wechat_merchant_id"]})
        result = self._result(d, self._call(d, path))
        return result if isinstance(result, dict) else None


register_provider(Alipay())
register_provider(WeChat())
