use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rsa::{
    Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey,
    pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey},
    pkcs8::{DecodePrivateKey, DecodePublicKey},
    traits::PublicKeyParts,
};
use serde_json::value::RawValue;
use sha2::Sha256;
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;
use time::{OffsetDateTime, UtcOffset, macros::format_description};
pub fn invalid() -> Error {
    Error::conflict("渠道数据或签名无效")
}
fn decode64(s: &str) -> Result<Vec<u8>> {
    STANDARD.decode(s).map_err(|_| invalid())
}
fn der(s: &str) -> Result<Vec<u8>> {
    let v = if s.starts_with("-----BEGIN ") {
        s.split("-----").nth(2).ok_or_else(invalid)?
    } else {
        s
    };
    decode64(&v.split_whitespace().collect::<String>())
}
fn private(s: &str) -> Result<RsaPrivateKey> {
    let b = der(s)?;
    RsaPrivateKey::from_pkcs8_der(&b)
        .or_else(|_| RsaPrivateKey::from_pkcs1_der(&b))
        .ok()
        .filter(|k| k.n().bits() >= 2048)
        .ok_or_else(invalid)
}
fn public(s: &str) -> Result<RsaPublicKey> {
    let b = der(s)?;
    RsaPublicKey::from_public_key_der(&b)
        .or_else(|_| RsaPublicKey::from_pkcs1_der(&b))
        .ok()
        .filter(|k| k.n().bits() >= 2048)
        .ok_or_else(invalid)
}
pub(super) fn validate(k: &str, s: &str) -> Result<()> {
    if s.len() > 16384
        || match k {
            "epay_key" => false,
            "wechat_api_key" => s.len() != 32 || !s.is_ascii(),
            _ if k.ends_with("private_key") => private(s).is_err(),
            _ => public(s).is_err(),
        }
    {
        return Err(Error::bad("请核对商户密钥或 RSA 密钥格式"));
    }
    Ok(())
}
fn sign(key: &str, bytes: &[u8]) -> Result<String> {
    Ok(STANDARD.encode(
        private(key)?
            .sign_with_rng(
                &mut rand::rngs::OsRng,
                Pkcs1v15Sign::new::<Sha256>(),
                &Sha256::digest(bytes),
            )
            .map_err(|_| invalid())?,
    ))
}
fn verify(key: &str, bytes: &[u8], sig: &str) -> Result<()> {
    public(key)?
        .verify(
            Pkcs1v15Sign::new::<Sha256>(),
            &Sha256::digest(bytes),
            &decode64(sig)?,
        )
        .map_err(|_| invalid())
}
pub fn canonical(d: &Value, ignore_type: bool) -> String {
    let mut pairs = d
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, v)| *k != "sign" && (!ignore_type || *k != "sign_type") && !text(v).is_empty())
        .map(|(k, v)| (k, text(v)))
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}
pub fn form(raw: &[u8]) -> Result<Value> {
    let mut v = json!({});
    for (k, val) in url::form_urlencoded::parse(raw) {
        if k.is_empty() || v.get(k.as_ref()).is_some() {
            return Err(invalid());
        }
        v[k.as_ref()] = json!(val);
    }
    Ok(v)
}
fn epay_sign(d: &Value, p: &Value) -> String {
    hex::encode(Md5::digest(format!(
        "{}{}",
        canonical(p, true),
        text(&d["epay_key"])
    )))
}
pub(crate) fn link(d: &Value, n: &str, order: &Value, title: &str) -> Result<String> {
    if let Some(p) = edition::payment(n) {
        return p.link(d, order);
    }
    let site = text(&d["site_url"]).trim_end_matches('/');
    if n == "mock" && mock_enabled() {
        let mut url = outbound::base(site)?;
        let number = required(order, "out_trade_no")?;
        url.set_path("/pay/notify/mock");
        url.query_pairs_mut()
            .append_pair("out_trade_no", number)
            .append_pair("pid", "mock")
            .append_pair("payer", &int(&order["user_id"]).to_string())
            .append_pair("trade_no", &format!("MOCK-{number}"))
            .append_pair(
                "amount",
                &decimal(&order["amount"])?.normalize().to_string(),
            );
        return Ok(url.into());
    }
    let mut p = json!({"pid":d["epay_pid"],"type":"alipay","out_trade_no":order["out_trade_no"],"notify_url":format!("{site}/pay/notify/epay"),"return_url":format!("{site}/pay/return/epay"),"name":title,"money":format!("{:.2}",num(&order["pay_amount_cny"])),"sign_type":"MD5"});
    p["sign"] = json!(epay_sign(d, &p));
    let mut url = outbound::base(&format!(
        "{}/submit.php",
        text(&d["epay_api_url"]).trim_end_matches('/')
    ))?;
    for (k, v) in p.as_object().unwrap() {
        url.query_pairs_mut().append_pair(k, text(v));
    }
    Ok(url.into())
}
fn unpack(d: &Value, h: &HeaderMap, raw: &[u8]) -> Result<Value> {
    let get = |key: &str| -> Result<&str> {
        if h.get_all(key).iter().count() != 1 {
            return Err(invalid());
        }
        h.get(key)
            .and_then(|x| x.to_str().ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)
    };
    let ts = get("wechatpay-timestamp")?;
    if get("wechatpay-serial")? != text(&d["wechat_key_id"])
        || ts.parse::<i64>().map_err(|_| invalid())?.abs_diff(now()) > 300
    {
        return Err(invalid());
    }
    let input = [
        format!("{ts}\n{}\n", get("wechatpay-nonce")?).as_bytes(),
        raw,
        b"\n",
    ]
    .concat();
    verify(
        required(d, "wechat_public_key")?,
        &input,
        get("wechatpay-signature")?,
    )?;
    parse_json(raw)
}
fn unique<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, &'de RawValue>, D::Error> {
    struct Fields;
    impl<'de> serde::de::Visitor<'de> for Fields {
        type Value = BTreeMap<String, &'de RawValue>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique fields")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut access: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut fields = BTreeMap::new();
            while let Some((k, v)) = access.next_entry()? {
                if fields.insert(k, v).is_some() {
                    return Err(serde::de::Error::custom("duplicate field"));
                }
            }
            Ok(fields)
        }
    }
    d.deserialize_map(Fields)
}
fn fields(raw: &[u8]) -> Result<BTreeMap<String, &RawValue>> {
    let mut de = serde_json::Deserializer::from_slice(raw);
    let obj = unique(&mut de).map_err(|_| invalid())?;
    de.end().map_err(|_| invalid())?;
    Ok(obj)
}
pub fn parse_json(raw: &[u8]) -> Result<Value> {
    let map = fields(raw)?;
    for k in ["amount", "resource", "data"] {
        if let Some(v) = map.get(k)
            && v.get().starts_with('{')
        {
            fields(v.get().as_bytes())?;
        }
    }
    serde_json::from_slice(raw).map_err(|_| invalid())
}
fn receipt(d: &Value, name: &str, v: &Value) -> Result<Option<Value>> {
    let (pid, trade, amount) = match name {
        "alipay" => {
            if !matches!(text(&v["trade_status"]), "TRADE_SUCCESS" | "TRADE_FINISHED") {
                return Ok(None);
            }
            (
                format!("{}/{}", required(v, "app_id")?, required(v, "seller_id")?),
                v["trade_no"].clone(),
                v["total_amount"].clone(),
            )
        }
        "wechat" => {
            if v["trade_state"] != "SUCCESS" {
                return Ok(None);
            }
            if v["trade_type"] != "NATIVE" || v["amount"]["currency"] != "CNY" {
                return Err(invalid());
            }
            let cents = v["amount"]["total"].as_i64().ok_or_else(invalid)?;
            (
                format!("{}/{}", required(v, "appid")?, required(v, "mchid")?),
                v["transaction_id"].clone(),
                json!(Decimal::new(cents, 2).to_string()),
            )
        }
        "epay" => {
            if v["type"] != "alipay" {
                return Err(invalid());
            }
            (
                v["pid"]
                    .as_i64()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| text(&v["pid"]).to_owned()),
                v["trade_no"].clone(),
                v["money"].clone(),
            )
        }
        "mock" if mock_enabled() => ("mock".into(), v["trade_no"].clone(), v["amount"].clone()),
        _ => return Err(invalid()),
    };
    if pid != merchant(d, name)
        || name == "mock" && v["pid"] != "mock"
        || text(&trade).trim().is_empty()
        || decimal(&amount)?.scale() > 2
    {
        return Err(invalid());
    }
    Ok(Some(
        json!({"pid":pid,"trade":trade,"amount":amount,"number":required(v,"out_trade_no")?,"payer":v["payer"]}),
    ))
}
pub(crate) fn notification(d: &Value, n: &str, h: &HeaderMap, raw: &[u8]) -> Result<Option<Value>> {
    if let Some(p) = edition::payment(n) {
        return p.notification(d, raw);
    }
    let v = match n {
        "alipay" => {
            let v = form(raw)?;
            if v["sign_type"] != "RSA2" {
                return Err(invalid());
            }
            verify(
                required(d, "alipay_public_key")?,
                canonical(&v, true).as_bytes(),
                required(&v, "sign")?,
            )?;
            v
        }
        "wechat" => {
            let outer = unpack(d, h, raw)?;
            let r = &outer["resource"];
            if outer["event_type"] != "TRANSACTION.SUCCESS" || r["algorithm"] != "AEAD_AES_256_GCM"
            {
                return Err(invalid());
            }
            let key = LessSafeKey::new(
                UnboundKey::new(&AES_256_GCM, required(d, "wechat_api_key")?.as_bytes())
                    .map_err(|_| invalid())?,
            );
            let mut b = decode64(required(r, "ciphertext")?)?;
            let nonce = Nonce::try_assume_unique_for_key(required(r, "nonce")?.as_bytes())
                .map_err(|_| invalid())?;
            parse_json(
                key.open_in_place(
                    nonce,
                    Aad::from(
                        r["associated_data"]
                            .as_str()
                            .ok_or_else(invalid)?
                            .as_bytes(),
                    ),
                    &mut b,
                )
                .map_err(|_| invalid())?,
            )?
        }
        "epay" => {
            let v = form(raw)?;
            if !bool::from(
                epay_sign(d, &v)
                    .as_bytes()
                    .ct_eq(required(&v, "sign")?.to_lowercase().as_bytes()),
            ) {
                return Err(invalid());
            }
            if !matches!(text(&v["trade_status"]), "TRADE_SUCCESS" | "SUCCESS") {
                return Ok(None);
            }
            v
        }
        "mock" if mock_enabled() => form(raw)?,
        _ => return Err(invalid()),
    };
    receipt(d, n, &v)
}
fn date(ts: i64) -> Result<String> {
    OffsetDateTime::from_unix_timestamp(ts)
        .map_err(|_| invalid())?
        .to_offset(UtcOffset::from_hms(8, 0, 0).unwrap())
        .format(format_description!(
            "[year]-[month]-[day] [hour]:[minute]:[second]"
        ))
        .map_err(|_| invalid())
}
pub async fn send(request: reqwest::RequestBuilder) -> Result<(HeaderMap, Vec<u8>)> {
    let mut response = request
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::conflict("暂时无法连接支付渠道"))?;
    let mut buf = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| invalid())? {
        if buf.len() + part.len() > 1024 * 1024 {
            return Err(invalid());
        }
        buf.extend_from_slice(&part)
    }
    Ok((response.headers().clone(), buf))
}
pub(crate) async fn call(
    app: &App,
    d: &Value,
    o: &Value,
    title: &str,
    qr: bool,
) -> Result<Option<Value>> {
    let number = required(o, "out_trade_no")?;
    if !number
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(invalid());
    }
    let name = required(o, "provider")?;
    if let Some(p) = edition::payment(name) {
        return p.query(app, d, number).await;
    }
    let notify = format!(
        "{}/pay/notify/{name}",
        text(&d["site_url"]).trim_end_matches('/')
    );
    let data = match name {
        "alipay" => {
            let method = if qr {
                "alipay.trade.precreate"
            } else {
                "alipay.trade.query"
            };
            let mut biz = json!({"out_trade_no":number});
            if qr {
                biz = json!({"out_trade_no":number,"seller_id":d["alipay_seller_id"],"subject":title,"total_amount":format!("{:.2}",num(&o["pay_amount_cny"])),"time_expire":date(int(&o["expires_at"]))?})
            }
            let mut p = json!({"app_id":d["alipay_app_id"],"method":method,"format":"JSON","charset":"utf-8","sign_type":"RSA2","timestamp":date(now())?,"version":"1.0","biz_content":biz.to_string()});
            if qr {
                p["notify_url"] = json!(notify)
            }
            p["sign"] = json!(sign(
                required(d, "alipay_private_key")?,
                canonical(&p, false).as_bytes()
            )?);
            let (_, raw) = send(
                app.client
                    .post("https://openapi.alipay.com/gateway.do")
                    .form(&p),
            )
            .await?;
            let envelope = fields(&raw)?;
            let payload = envelope
                .get(&format!("{}_response", method.replace('.', "_")))
                .ok_or_else(invalid)?
                .get()
                .as_bytes();
            let signature: String =
                serde_json::from_str(envelope.get("sign").ok_or_else(invalid)?.get())
                    .map_err(|_| invalid())?;
            verify(required(d, "alipay_public_key")?, payload, &signature)?;
            let data = parse_json(payload)?;
            if data["code"] != "10000" {
                return Err(Error::conflict("支付宝未受理订单"));
            }
            if qr {
                if data["out_trade_no"] != number || !text(&data["qr_code"]).starts_with("https://")
                {
                    return Err(invalid());
                }
                return Ok(Some(data["qr_code"].clone()));
            }
            data
        }
        "wechat" => {
            let (method, path, body) = if qr {
                let expires = OffsetDateTime::from_unix_timestamp(int(&o["expires_at"]))
                    .map_err(|_| invalid())?
                    .format(&time::format_description::well_known::Rfc3339)
                    .map_err(|_| invalid())?;
                let cents = (decimal(&o["pay_amount_cny"])? * Decimal::from(100))
                    .to_i64()
                    .ok_or_else(invalid)?;
                ("POST","/v3/pay/transactions/native".to_string(),json!({"appid":d["wechat_app_id"],"mchid":d["wechat_merchant_id"],"description":title,"out_trade_no":number,"time_expire":expires,"notify_url":notify,"amount":{"total":cents,"currency":"CNY"}}).to_string())
            } else {
                (
                    "GET",
                    format!(
                        "/v3/pay/transactions/out-trade-no/{number}?mchid={}",
                        text(&d["wechat_merchant_id"])
                    ),
                    String::new(),
                )
            };
            let ts = now();
            let nonce = crate::identifiers::random_hex::<16>();
            let sig = sign(
                required(d, "wechat_private_key")?,
                format!("{method}\n{path}\n{ts}\n{nonce}\n{body}\n").as_bytes(),
            )?;
            let authorization = format!(
                "WECHATPAY2-SHA256-RSA2048 mchid=\"{}\",nonce_str=\"{nonce}\",timestamp=\"{ts}\",serial_no=\"{}\",signature=\"{sig}\"",
                text(&d["wechat_merchant_id"]),
                text(&d["wechat_serial"])
            );
            let (h, raw) = send(
                app.client
                    .request(
                        if qr {
                            reqwest::Method::POST
                        } else {
                            reqwest::Method::GET
                        },
                        format!("https://api.mch.weixin.qq.com{path}"),
                    )
                    .body(body)
                    .header("Authorization", authorization)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json")
                    .header("Wechatpay-Serial", required(d, "wechat_key_id")?),
            )
            .await?;
            let data = unpack(d, &h, &raw)?;
            if qr {
                if !text(&data["code_url"]).starts_with("weixin://") {
                    return Err(invalid());
                }
                return Ok(Some(data["code_url"].clone()));
            }
            data
        }
        "epay" => {
            let url = outbound::base(&format!(
                "{}/api.php",
                text(&d["epay_api_url"]).trim_end_matches('/')
            ))?;
            let client = outbound::public_client(&url).await?;
            let (_,raw)=send(client.post(url).form(&json!({"act":"order","pid":d["epay_pid"],"key":d["epay_key"],"out_trade_no":number}))).await?;
            let v = parse_json(&raw)?;
            let inner = &v["data"];
            if !v
                .get("trade_status")
                .or_else(|| inner.get("trade_status"))
                .map(|x| matches!(text(x), "TRADE_SUCCESS" | "SUCCESS"))
                .unwrap_or_else(|| {
                    v.get("status")
                        .or_else(|| inner.get("status"))
                        .is_some_and(|x| x == 1 || x == "1")
                })
            {
                return Ok(None);
            }
            if inner.is_object() { inner.clone() } else { v }
        }
        "mock" => return Ok(None),
        _ => return Err(invalid()),
    };
    receipt(d, name, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
    #[test]
    fn signed_native_receipts_validate_original_bytes_and_explicit_identity() {
        let key = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
        let secret = STANDARD.encode(key.to_pkcs8_der().unwrap().as_bytes());
        let public = STANDARD.encode(key.to_public_key().to_public_key_der().unwrap().as_bytes());
        let api = "0123456789abcdef0123456789abcdef";
        let d = json!({"alipay_app_id":"a","alipay_seller_id":"b","alipay_public_key":public,"wechat_app_id":"a","wechat_merchant_id":"b","wechat_key_id":"WX","wechat_api_key":api,"wechat_public_key":public});
        let mut p = json!({"trade_status":"TRADE_SUCCESS","app_id":"a","seller_id":"b","total_amount":"1.20","out_trade_no":"N","trade_no":"A","sign_type":"RSA2"});
        let ali = |p: &Value| {
            let msg = canonical(p, true);
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            ser.append_pair("sign_type", "RSA2")
                .append_pair("sign", &sign(&secret, msg.as_bytes()).unwrap());
            format!("{msg}&{}", ser.finish())
        };
        let raw = ali(&p);
        assert_eq!(
            notification(&d, "alipay", &HeaderMap::new(), raw.as_bytes())
                .unwrap()
                .unwrap()["number"],
            "N"
        );
        assert!(
            notification(
                &d,
                "alipay",
                &HeaderMap::new(),
                format!("{raw}&trade_no=B").as_bytes()
            )
            .is_err()
        );
        p.as_object_mut().unwrap().remove("seller_id");
        assert!(notification(&d, "alipay", &HeaderMap::new(), ali(&p).as_bytes()).is_err());
        let mut ciphertext=serde_json::to_vec(&json!({"appid":"a","mchid":"b","out_trade_no":"N","transaction_id":"W","trade_state":"SUCCESS","trade_type":"NATIVE","amount":{"total":120,"currency":"CNY"}})).unwrap();
        let nonce = "000011112222";
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, api.as_bytes()).unwrap())
            .seal_in_place_append_tag(
                Nonce::try_assume_unique_for_key(nonce.as_bytes()).unwrap(),
                Aad::from(b"txn"),
                &mut ciphertext,
            )
            .unwrap();
        let body=json!({"event_type":"TRANSACTION.SUCCESS","resource":{"algorithm":"AEAD_AES_256_GCM","ciphertext":STANDARD.encode(ciphertext),"nonce":nonce,"associated_data":"txn"}}).to_string();
        let ts = now().to_string();
        let sig = sign(&secret, format!("{ts}\nx\n{body}\n").as_bytes()).unwrap();
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("wechatpay-nonce", "x"),
            ("wechatpay-serial", "WX"),
            ("wechatpay-timestamp", &ts),
            ("wechatpay-signature", &sig),
        ] {
            h.insert(k, v.parse().unwrap());
        }
        assert_eq!(
            notification(&d, "wechat", &h, body.as_bytes())
                .unwrap()
                .unwrap()["amount"],
            "1.20"
        );
        assert!(notification(&d, "wechat", &h, format!(" {body}").as_bytes()).is_err());
    }
}
