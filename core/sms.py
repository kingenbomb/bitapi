"""Registration SMS adapters. Build requests separately so previews never contact a provider."""
import base64
import hashlib
import hmac
import ipaddress
import json
import re
import time
import urllib.parse
import urllib.request
import uuid
from datetime import datetime, timezone

from core import public_http

PROVIDERS = {
    "aliyun": "阿里云短信",
    "aliyun_pnvs": "阿里云号码认证",
    "tencent": "腾讯云短信",
    "twilio": "Twilio",
    "webhook": "通用 HTTPS 网关",
}


def phone_number(raw):
    phone = re.sub(r"[ ()-]", "", str(raw or "").strip())
    if re.fullmatch(r"1[3-9][0-9]{9}", phone):
        phone = "+86" + phone
    if not re.fullmatch(r"\+[1-9][0-9]{7,14}", phone):
        raise ValueError("请输入大陆手机号或含国际区号的号码，例如 +8613800000000")
    return phone


def validate(cfg, *, required=False):
    provider = cfg["sms_provider"]
    if provider not in PROVIDERS:
        raise ValueError("暂不支持此短信服务商")
    if cfg["sms_url"]:
        try:
            url = urllib.parse.urlsplit(cfg["sms_url"])
            host = url.hostname
            if (url.scheme != "https" or not host or url.username is not None or
                    url.query or url.fragment or url.port == 0 or host.rstrip(".") == "localhost"):
                raise ValueError
            try:
                ip = ipaddress.ip_address(host)
            except ValueError:
                ip = None
            if ip and (not ip.is_global or ip.is_multicast):
                raise ValueError
        except ValueError:
            raise ValueError("网关必须使用公网 HTTPS 地址，不含账号、查询参数或片段") from None
    if not required:
        return
    keys = ["sms_secret"]
    if provider == "webhook":
        keys.append("sms_url")
    else:
        keys.extend(["sms_access_id", "sms_sign"])
        if provider == "twilio":
            if not re.fullmatch(r"AC[0-9a-fA-F]{32}", cfg["sms_access_id"]):
                raise ValueError("请填写有效的 Twilio Account SID")
            if "{code}" not in cfg["sms_text"]:
                raise ValueError("短信正文必须含有 {code}")
        else:
            keys.append("sms_template")
            if provider == "tencent":
                keys.append("sms_app_id")
    if any(not cfg[key] for key in keys):
        raise ValueError("请先补齐短信服务商的必填参数及密钥")


def _sha(data):
    return hashlib.sha256(data).hexdigest()


def _mac(key, text):
    return hmac.digest(key, text.encode(), "sha256")


def _aliyun(cfg, phone, code):
    pnvs = cfg["sms_provider"] == "aliyun_pnvs"
    host = "dypnsapi.aliyuncs.com" if pnvs else "dysmsapi.aliyuncs.com"
    params = {"code": code}
    if cfg["sms_include_minutes"]:
        params["min"] = str(cfg["sms_minutes"])
    fields = {"PhoneNumber" if pnvs else "PhoneNumbers": phone.removeprefix("+86"),
              "SignName": cfg["sms_sign"], "TemplateCode": cfg["sms_template"],
              "TemplateParam": json.dumps(params, separators=(",", ":"))}
    if pnvs:
        fields["ValidTime"] = cfg["sms_minutes"] * 60
        fields["Interval"] = cfg["code_cooldown"]
    body = urllib.parse.urlencode(fields).encode()
    headers = {"host": host, "x-acs-action": "SendSmsVerifyCode" if pnvs else "SendSms",
               "x-acs-content-sha256": _sha(body),
               "x-acs-date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
               "x-acs-signature-nonce": str(uuid.uuid4()), "x-acs-version": "2017-05-25"}
    names = ";".join(sorted(headers))
    canonical = "".join(f"{k}:{headers[k]}\n" for k in sorted(headers))
    request = f"POST\n/\n\n{canonical}\n{names}\n{_sha(body)}"
    sign = _mac(cfg["sms_secret"].encode(), "ACS3-HMAC-SHA256\n" + _sha(request.encode())).hex()
    headers["Authorization"] = (f"ACS3-HMAC-SHA256 Credential={cfg['sms_access_id']},"
                                f"SignedHeaders={names},Signature={sign}")
    return urllib.request.Request("https://" + host + "/", data=body, headers=headers)


def _tencent(cfg, phone, code):
    host = "sms.tencentcloudapi.com"
    stamp = int(time.time())
    date = datetime.fromtimestamp(stamp, timezone.utc).strftime("%Y-%m-%d")
    params = [code]
    if cfg["sms_include_minutes"]:
        params.append(str(cfg["sms_minutes"]))
    body = json.dumps({"SmsSdkAppId": cfg["sms_app_id"], "PhoneNumberSet": [phone],
                       "SignName": cfg["sms_sign"], "TemplateId": cfg["sms_template"],
                       "TemplateParamSet": params}, ensure_ascii=False).encode()
    mime = "application/json; charset=utf-8"
    names = "content-type;host"
    request = f"POST\n/\n\ncontent-type:{mime}\nhost:{host}\n\n{names}\n{_sha(body)}"
    scope = date + "/sms/tc3_request"
    key = _mac(("TC3" + cfg["sms_secret"]).encode(), date)
    key = _mac(_mac(key, "sms"), "tc3_request")
    signature = _mac(key, f"TC3-HMAC-SHA256\n{stamp}\n{scope}\n{_sha(request.encode())}").hex()
    headers = {"Host": host, "Content-Type": mime, "X-TC-Action": "SendSms",
               "X-TC-Timestamp": str(stamp), "X-TC-Version": "2021-01-11",
               "X-TC-Region": "ap-guangzhou",
               "Authorization": f"TC3-HMAC-SHA256 Credential={cfg['sms_access_id']}/{scope}, "
                                f"SignedHeaders={names}, Signature={signature}"}
    return urllib.request.Request("https://" + host + "/", data=body, headers=headers)


def build(cfg, phone, code):
    validate(cfg, required=True)
    provider = cfg["sms_provider"]
    if provider.startswith("aliyun"):
        return _aliyun(cfg, phone, code)
    if provider == "tencent":
        return _tencent(cfg, phone, code)
    if provider == "twilio":
        account = cfg["sms_access_id"]
        credentials = base64.b64encode(f"{account}:{cfg['sms_secret']}".encode()).decode()
        text = cfg["sms_text"].replace("{code}", code).replace("{minutes}", str(cfg["sms_minutes"]))
        return urllib.request.Request(
            f"https://api.twilio.com/2010-04-01/Accounts/{account}/Messages.json",
            data=urllib.parse.urlencode({"From": cfg["sms_sign"], "To": phone, "Body": text}).encode(),
            headers={"Authorization": "Basic " + credentials})
    return urllib.request.Request(cfg["sms_url"], data=json.dumps({
        "phone": phone, "code": code, "expires_in": cfg["sms_minutes"] * 60,
        "template": cfg["sms_template"], "sign": cfg["sms_sign"]}).encode(),
        headers={"Content-Type": "application/json", "Authorization": "Bearer " + cfg["sms_secret"]})


def send(cfg, phone, code):
    result = public_http.post_json_response(build(cfg, phone, code))
    provider = cfg["sms_provider"]
    if provider.startswith("aliyun"):
        return result.get("Code") == "OK"
    if provider == "tencent":
        statuses = result.get("Response", {}).get("SendStatusSet") or []
        return len(statuses) == 1 and statuses[0].get("Code") == "Ok"
    if provider == "twilio":
        return bool(result.get("sid")) and result.get("status") not in ("failed", "undelivered")
    return result.get("success") is True
