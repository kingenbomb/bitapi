//! Verification of interrupted holds without a durable usage event.
//! Only the original quote may supply a price. The reference stays private.
use super::*;

// The portal sends large IDs as canonical decimal strings. Both lookup
// and manual review must bind to the same payer and original request.
pub(crate) fn matches_hold(body: &Value, hold: &Value) -> bool {
    let uid = int(&hold["user_id"]);
    body["request_id"] == hold["request_id"]
        && (body["user_id"] == uid || body["user_id"].as_str() == Some(uid.to_string().as_str()))
}

fn count(values: &[&Value]) -> Result<Option<i64>> {
    let mut result = None;
    for value in values.iter().filter(|v| !v.is_null()) {
        let n = value
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| Error::bad("用量须为非负整数"))?;
        if result.is_some_and(|previous| previous != n) {
            return Err(Error::bad("用量字段相互矛盾"));
        }
        result = Some(n);
    }
    Ok(result)
}

#[derive(Clone, Copy)]
enum Evidence<'a> {
    Manual(&'a Value),
    Upstream {
        proof: &'a Value,
        receipt: &'a Value,
    },
}

fn measured(ticket: &Ticket, evidence: Evidence) -> Result<Value> {
    let (usage, account, channel, multiplier, request_id) = match evidence {
        Evidence::Manual(body) => (&body["usage"], None, "", None, None),
        Evidence::Upstream { proof, receipt } => {
            let usage = &receipt["usage"];
            // Retrieval is only available for a single stored Chat completion.
            // A partial usage block cannot confirm an upstream reconciliation.
            if ["prompt_tokens", "completion_tokens", "total_tokens"]
                .iter()
                .any(|&k| usage[k].as_i64().is_none())
            {
                return Err(Error::bad("上游回查缺少完整的 Chat 用量"));
            }
            let account = proof["account"]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| Error::conflict("缺少原始上游账号"))?;
            let multiplier = match proof.get("multiplier") {
                Some(Value::Null) => None,
                Some(n) if n.as_f64().is_some_and(|v| v >= 0.) => n.as_f64(),
                _ => return Err(Error::conflict("原始上游倍率无效")),
            };
            (
                usage,
                Some(account),
                required(proof, "channel")?,
                multiplier,
                receipt["request_id"].as_str().filter(|s| !s.is_empty()),
            )
        }
    };
    if usage.get("cache_read_tokens").is_some() || usage.get("cache_creation_tokens").is_some() {
        return Err(Error::bad("请提供上游原始用量，不能使用已换算的缓存统计"));
    }
    let price = &ticket.price;
    let units_only = usage.as_object().is_some_and(|v| v.is_empty())
        && matches!(text(&price["billing_mode"]), "per_request" | "free")
        && (ticket.group["billing_policy"] != "quota" || ticket.group["limit_unit"] == "requests");
    if !units_only {
        let input = count(&[&usage["input_tokens"], &usage["prompt_tokens"]])?;
        let output = count(&[&usage["output_tokens"], &usage["completion_tokens"]])?;
        let (Some(input), Some(_)) = (input, output) else {
            return Err(Error::bad("请提供上游完整的输入和输出用量"));
        };
        let details = &usage["prompt_tokens_details"];
        let native = &usage["input_tokens_details"];
        if [
            details,
            native,
            &usage["cache_creation"],
            &usage["cache_write_tokens_details"],
            &details["cache_write_tokens_details"],
            &native["cache_write_tokens_details"],
        ]
        .iter()
        .any(|v| !v.is_null() && !v.is_object())
        {
            return Err(Error::bad("用量明细须为对象"));
        }
        let write = count(&[
            &usage["cache_creation_input_tokens"],
            &usage["cache_write_tokens"],
            &details["cache_write_tokens"],
            &native["cache_write_tokens"],
        ])?;
        let meter = if price["price_rules"]["image_tokens"].is_object() {
            ticket
                .image_usage(usage)
                .ok_or_else(|| Error::bad("图片用量不完整"))?
        } else {
            Usage::upstream(usage, ticket.units)
        };
        // Usage::upstream accepts zero placeholders alongside positive hits.
        for value in [
            &usage["cache_read_input_tokens"],
            &usage["prompt_cache_hit_tokens"],
            &details["cached_tokens"],
            &native["cached_tokens"],
        ] {
            if count(&[value])?.is_some_and(|n| n > 0 && n != meter.read) {
                return Err(Error::bad("缓存命中用量与输入明细不符"));
            }
        }
        let inclusive =
            !usage["prompt_tokens"].is_null() || details.is_object() || native.is_object();
        if inclusive && meter.write > input - meter.read
            || count(&[&usage["prompt_cache_miss_tokens"]])?
                .is_some_and(|n| n != input - meter.read)
            || write.is_some_and(|n| n != meter.write)
            || [meter.ttls, meter.short_ttls]
                .into_iter()
                .flatten()
                .any(|(a, b)| a < 0 || b < 0)
        {
            return Err(Error::bad("缓存用量与输入明细不符"));
        }
    }
    // Only the frozen dispatch proof can establish the original account.
    // Lookup latency and client metadata do not describe the original call.
    let mut log = ticket.meter(Outcome {
        attempts: Vec::new(),
        partial_units: 0,
        reason: "done",
        failure_reason: None,
        http_status: None,
        upstream_http_status: None,
        user_agent: String::new(),
        upstream_endpoint: None,
        upstream_request_id: request_id.map(str::to_owned),
        channel: channel.to_owned(),
        account: account.unwrap_or_default(),
        injected: false,
        multiplier,
        elapsed: 0,
        first: None,
        usage: usage.clone(),
        output: String::new(),
    })?;
    if !units_only {
        let snap = &log["pricing_snapshot"];
        // Stored Chat lists may omit the cache split. Missing does not
        // establish zero hits when the effective tier prices differ.
        if account.is_some()
            && int(&log["input_tokens"]) > 0
            && num(&snap["input_price"]) != num(&snap["cache_read_price"])
            && snap["cache_read_tokens"].is_null()
        {
            return Err(Error::bad("上游缺少影响计价的缓存命中明细，请手动核对"));
        }
        let total = [
            &log["input_tokens"],
            &log["output_tokens"],
            &snap["cache_read_tokens"],
            &snap["cache_write_tokens"],
        ]
        .into_iter()
        .try_fold(0_i64, |n, v| n.checked_add(int(v)));
        if log["token_source"] != "upstream"
            || total.is_none_or(|n| n <= 0)
            || count(&[&usage["total_tokens"]])?.is_some_and(|n| Some(n) != total)
        {
            return Err(Error::bad("用量不完整或与上游总量不符"));
        }
    }
    if account.is_none() {
        log["token_source"] = json!(if units_only { "per_request" } else { "manual" });
        log["upstream_account_id"] = Value::Null;
        log["account_cost"] = Value::Null;
    }
    log["duration_ms"] = Value::Null;
    let snap = log["pricing_snapshot"]
        .as_object_mut()
        .ok_or_else(Error::internal)?;
    snap.remove("client_ip");
    let flag = if account.is_some() {
        "upstream_reconciliation"
    } else {
        "manual_reconciliation"
    };
    snap.insert(flag.into(), json!(true));
    Ok(log)
}

pub(crate) fn resolve(c: &Connection, id: i64, actor: i64, b: &Value) -> Result<Value> {
    review(c, id, Some(actor), Evidence::Manual(b))
}

pub(crate) fn settle_upstream(
    c: &Connection,
    id: i64,
    actor: Option<i64>,
    proof: &Value,
    receipt: &Value,
) -> Result<Value> {
    review(c, id, actor, Evidence::Upstream { proof, receipt })
}

fn review(c: &Connection, id: i64, actor: Option<i64>, evidence: Evidence) -> Result<Value> {
    let (b, confirm, outcome, reference) = match evidence {
        Evidence::Manual(b) => (
            b,
            b["confirm"]
                .as_bool()
                .ok_or_else(|| Error::bad("请明确是否确认核对"))?,
            required(b, "outcome")?,
            required(b, "reference")?,
        ),
        Evidence::Upstream { receipt, .. } => (receipt, true, "upstream", required(receipt, "id")?),
    };
    if reference.chars().count() > 500 {
        return Err(Error::bad("核对依据不能超过 500 个字符"));
    }
    if ["amount", "actual_cost", "paid", "cost"]
        .iter()
        .any(|k| b.get(*k).is_some())
    {
        return Err(Error::bad("只能按原报价核对用量，不可直接指定金额"));
    }
    let review = |tx: &Connection| {
        if let Some(actor) = actor
            && scalar(
                tx,
                "SELECT count(*) FROM users WHERE id=? AND role='admin' AND status='active'",
                [actor],
            )? != 1
        {
            return Err(Error::forbidden("仅管理员可核对遗留计量"));
        }
        let h = one(tx, "SELECT * FROM wallet_holds WHERE id=?", [id])?;
        let uid = int(&h["user_id"]);
        let rid = text(&h["request_id"]);
        let mut quote = decode(&h["quote"], Value::Null);
        if h["state"] == "held" && remote_wait(&quote) {
            return Err(Error::conflict("请先完成远程计量凭据核验"));
        }
        if h["state"] != "held"
            || !h["released_at"].is_null()
            || !h["payload"].is_null()
            || !h["usage_id"].is_null()
            || quote["meter_missing"] != 1
            || uid <= 0
            || rid.is_empty()
        {
            return Err(Error::conflict("原预占不匹配或已处理，请刷新后核对"));
        }
        match evidence {
            Evidence::Manual(b) => {
                if !matches_hold(b, &h) {
                    return Err(Error::conflict("核对用户或请求号与原预占不符"));
                }
                if !matches!(outcome, "measured" | "no_charge") {
                    return Err(Error::bad("请选择据实计费或无可计费用量"));
                }
            }
            Evidence::Upstream { proof, .. } => {
                if h["units"] != 1
                    || quote["lookup"] != *proof
                    || proof["meter_id"] != quote["meter_id"]
                    || ["meter_id", "nonce", "model", "fingerprint"]
                        .iter()
                        .any(|&k| text(&proof[k]).trim().is_empty())
                {
                    return Err(Error::conflict("上游回查凭据与原预占不符"));
                }
            }
        }
        if let Some(journal) = tx.meters() {
            journal.check_pending(&h, &quote)?;
        }
        if scalar(
            tx,
            usage_id_sql!(
                "SELECT EXISTS(SELECT 1 FROM usage_logs WHERE user_id=?1 AND (",
                ")=?2) OR EXISTS(SELECT 1 FROM credit_ledger WHERE user_id=?1 AND reason='usage' AND idem_key IN (?3,?4))"
            ),
            params![
                uid,
                rid,
                format!("usage:{rid}"),
                format!("usage-v2:{uid}:{rid}")
            ],
        )? != 0
        {
            return Err(Error::conflict("原请求已有调用记录或扣费流水"));
        }
        let (ticket, log, units) = if outcome == "no_charge" {
            if !b["units"].is_null() && b["units"] != 0
                || !b["usage"].is_null() && !b["usage"].as_object().is_some_and(|v| v.is_empty())
            {
                return Err(Error::bad("无可计费用量时请勿提交用量或成功份数"));
            }
            (None, Value::Null, 0)
        } else {
            let units = match evidence {
                Evidence::Upstream { .. } => 1,
                Evidence::Manual(b) => b["units"]
                    .as_i64()
                    .filter(|n| (1..=int(&h["units"])).contains(n))
                    .ok_or_else(|| Error::bad("实际成功份数须在原请求份数内"))?,
            };
            if !quote["multiplier"].is_number()
                || !quote["price"].is_object()
                || !matches!(
                    text(&h["policy"]),
                    "balance" | "subscription" | "quota" | "free"
                )
            {
                return Err(Error::conflict("原始计费报价不完整"));
            }
            // Older quotes only recorded whether token limits were active.
            // Never substitute the user's current group or stream settings.
            let stream = quote["stream"].as_bool();
            let unit = if quote["group_token_limit"] == 1 {
                json!("tokens")
            } else {
                quote["limit_unit"].clone()
            };
            let ticket = Ticket {
                id,
                meter_id: text(&quote["meter_id"]).to_owned(),
                uid,
                kid: int(&h["key_id"]),
                rid: rid.to_owned(),
                price: quote["price"].clone(),
                group: json!({"id":quote["group_id"],"name":quote["group_name"],
                        "billing_policy":h["policy"],"rate_multiplier":quote["multiplier"],
                        "limit_unit":unit}),
                model: text(&h["model"]).to_owned(),
                input: 0,
                units,
                stream: stream.unwrap_or_default(),
                team: quote["team"].clone(),
                subscription: quote["subscription"].clone(),
                ip: std::net::Ipv4Addr::UNSPECIFIED.into(),
            };
            let mut log = measured(&ticket, evidence)?;
            log["stream"] = json!(stream);
            validate_meter(&h, &quote, &log)?;
            (Some(ticket), log, units)
        };
        let actual = num(&log["actual_cost"]);
        let paid = if h["policy"] == "balance" { actual } else { 0. };
        let mut result = json!({"id":id,"user_id":uid,"request_id":rid,"outcome":outcome,
            "actual_cost":actual,"paid":paid,"input_tokens":int(&log["input_tokens"]),
            "output_tokens":int(&log["output_tokens"]),"units":units,"token_source":log["token_source"],
            "confirmed":confirm,"usage_id":null});
        portal::preserve_large_ids(&mut result, &["id", "user_id"]);
        if !confirm {
            return Ok(result);
        }
        if matches!(evidence, Evidence::Manual(_)) && b["expected_cost"].as_f64() != Some(actual) {
            return Err(Error::conflict("核对金额与预览不符，请重新预览"));
        }
        let at = now();
        quote
            .as_object_mut()
            .ok_or_else(Error::internal)?
            .remove("meter_missing");
        quote["reconciliation"] = json!({"actor":actor,"reference":reference,"outcome":outcome,
            "at":at,"units":units,"actual_cost":actual});
        let changed = if ticket.is_some() {
            tx.execute(
                "UPDATE wallet_holds SET state='pending',payload=?,quote=?,recovered_by=?
                WHERE id=? AND state='held' AND released_at IS NULL AND payload IS NULL",
                params![log.to_string(), quote.to_string(), actor, id],
            )?
        } else {
            tx.execute(
                "UPDATE wallet_holds SET state='released',released_at=?,released=reserved,
                release_reason='manual_no_charge',quote=?,recovered_by=?
                WHERE id=? AND state='held' AND released_at IS NULL AND payload IS NULL",
                params![at, quote.to_string(), actor, id],
            )?
        };
        if changed != 1 {
            return Err(Error::conflict("原预占状态已改变"));
        }
        if let Some(ticket) = ticket {
            result["paid"] = json!(ticket.finish(tx, log)?);
            result["usage_id"] = json!(scalar(
                tx,
                "SELECT usage_id FROM wallet_holds WHERE id=?",
                [id]
            )?);
            portal::preserve_large_ids(&mut result, &["usage_id"]);
        }
        Ok(result)
    };
    if confirm {
        write(c, review)
    } else {
        read_snapshot(c, review)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<Connection> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code,role) VALUES
                (1,'payer@example.org','mock','payer','user'),(2,'admin@example.org','mock','admin','admin');
             INSERT INTO api_keys(user_id,key) VALUES(1,'fixture');
             INSERT INTO accounts(id,channel,identity,last_used_at) VALUES(0,'demo','stored',77);",
        )?;
        write(&c, |tx| credit(tx, 1, 1., "admin", "fixture", json!({})))?;
        for id in 1..=3 {
            let mut quote = json!({"meter_id":id.to_string(),"meter_missing":1,"stream":true,
                "group_id":1,"group_name":"frozen","limit_unit":"requests","multiplier":1,
                "price":{"billing_mode":"per_request","per_request_price":0.125}});
            if id == 1 {
                quote["price"] = json!({"billing_mode":"token","input_price":1000,"output_price":2000,
                    "cache_read_price":500,"_dimensions":{"endpoint":"/v1/chat/completions"}});
            }
            c.execute(
                "INSERT INTO wallet_holds(user_id,request_id,key_id,model,policy,quote,created_at,
                    units,estimate,reserved,gift_reserved,key_reserved,state)
                 VALUES(1,?,1,'local','balance',?,1,3,0.1,0.1,0,0.1,'held')",
                params![format!("request-{id}"), quote.to_string()],
            )?;
        }
        Ok(c)
    }

    #[test]
    fn measured_reconciliation_uses_the_frozen_quote_and_commits_once() -> Result<()> {
        let c = fixture()?;
        let mut b = json!({"user_id":"1","request_id":"request-1","reference":"provider receipt 17",
            "confirm":false,"outcome":"measured","units":1,"usage":{"prompt_tokens":250,
            "completion_tokens":50,"prompt_tokens_details":{"cached_tokens":100},"total_tokens":300}});
        assert_eq!(resolve(&c, 1, 1, &b).unwrap_err().0, StatusCode::FORBIDDEN);
        assert!(resolve(&c, 2, 2, &b).is_err());
        for invalid in [
            json!({"total_tokens":300}),
            json!({"input_tokens":100}),
            json!({"prompt_tokens":1,"completion_tokens":1,"total_tokens":4}),
            json!({"input_tokens":0,"output_tokens":0}),
            json!({"prompt_tokens":2,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":3}}),
            json!({"prompt_tokens":2,"completion_tokens":1,"cache_write_tokens":3}),
            json!({"prompt_tokens":2,"completion_tokens":1,"prompt_tokens_details":"bad"}),
            json!({"input_tokens":150,"output_tokens":50,"cache_read_tokens":100}),
            json!({"input_tokens":150,"output_tokens":50,"cache_creation_tokens":100}),
        ] {
            let mut bad = b.clone();
            bad["usage"] = invalid;
            assert!(resolve(&c, 1, 2, &bad).is_err());
        }
        let before = c.total_changes();
        let preview = resolve(&c, 1, 2, &b)?;
        assert_eq!(c.total_changes(), before);
        assert_eq!(preview["input_tokens"], 150);
        assert_eq!(preview["output_tokens"], 50);
        assert_eq!(num(&preview["actual_cost"]), 0.30);
        let mut flat = b.clone();
        flat["usage"]["prompt_cache_hit_tokens"] = json!(100);
        flat["usage"]["prompt_tokens_details"]["cached_tokens"] = json!(0);
        assert_eq!(resolve(&c, 1, 2, &flat)?, preview);
        b["confirm"] = json!(true);
        assert!(resolve(&c, 1, 2, &b).is_err());
        b["expected_cost"] = json!(0.1);
        assert!(resolve(&c, 1, 2, &b).is_err());
        b["expected_cost"] = preview["actual_cost"].clone();
        c.execute_batch(
            "CREATE TRIGGER fail_log BEFORE INSERT ON usage_logs
            BEGIN SELECT RAISE(ABORT,'simulated failure'); END;",
        )?;
        assert!(resolve(&c, 1, 2, &b).is_err());
        assert_eq!(num(&funds(&c, 1)?["balance"]), 1.);
        assert_eq!(scalar(&c, "SELECT count(*) FROM credit_ledger", [])?, 1);
        c.execute_batch("DROP TRIGGER fail_log;")?;
        let result = resolve(&c, 1, 2, &b)?;
        assert_eq!(result["usage_id"], 1);
        assert_eq!(num(&result["paid"]), 0.30);
        assert!(resolve(&c, 1, 2, &b).is_err());
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 1);
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM credit_ledger WHERE reason='usage'",
                []
            )?,
            1
        );
        assert_eq!(
            scalar(&c, "SELECT last_used_at FROM accounts WHERE id=0", [])?,
            77
        );
        let log = one(&c, "SELECT * FROM usage_logs", [])?;
        assert!(log["upstream_account_id"].is_null());
        assert!(log["account_cost"].is_null());
        assert_eq!(log["stream"], 1);
        assert_eq!(log["token_source"], "manual");
        assert!(!text(&log["pricing_snapshot"]).contains("provider receipt"));
        let key = one(&c, "SELECT used_quota FROM api_keys WHERE id=1", [])?;
        assert_eq!(num(&key["used_quota"]), 0.30);
        let hold = one(&c, "SELECT * FROM wallet_holds WHERE id=1", [])?;
        assert_eq!(hold["recovered_by"], 2);
        let quote = decode(&hold["quote"], Value::Null);
        assert_eq!(quote["reconciliation"]["reference"], b["reference"]);
        Ok(())
    }

    #[test]
    fn upstream_recovery_rechecks_dispatch_and_bills_once_under_the_original_rates() -> Result<()> {
        let c = fixture()?;
        c.execute("INSERT INTO accounts(id,channel,identity,rate_multiplier) VALUES(7,'vendor','account',9)", [])?;
        let proof = json!({"meter_id":"1","nonce":"unique","channel":"vendor","account":7,
            "model":"mapped","fingerprint":"original","multiplier":0.5});
        let receipt = json!({"id":"chatcmpl-receipt","request_id":"provider-1",
            "usage":{"prompt_tokens":250,"completion_tokens":50,"total_tokens":300,
                     "prompt_tokens_details":{"cached_tokens":100}}});
        let row = one(&c, "SELECT quote FROM wallet_holds WHERE id=1", [])?;
        let mut quote = decode(&row["quote"], Value::Null);
        quote["lookup"] = proof.clone();
        quote["multiplier"] = json!(2);
        c.execute(
            "UPDATE wallet_holds SET quote=? WHERE id=1",
            [quote.to_string()],
        )?;
        assert!(settle_upstream(&c, 1, None, &proof, &receipt).is_err());
        quote["meter_id"] = json!("different");
        c.execute(
            "UPDATE wallet_holds SET units=1,quote=? WHERE id=1",
            [quote.to_string()],
        )?;
        assert!(settle_upstream(&c, 1, None, &proof, &receipt).is_err());
        quote["meter_id"] = json!("1");
        c.execute(
            "UPDATE wallet_holds SET quote=? WHERE id=1",
            [quote.to_string()],
        )?;
        let mut stale = proof.clone();
        stale["nonce"] = json!("previous");
        assert!(settle_upstream(&c, 1, None, &stale, &receipt).is_err());
        assert_eq!(
            settle_upstream(&c, 1, Some(1), &proof, &receipt)
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        for usage in [
            json!({"prompt_tokens":2,"completion_tokens":1}),
            json!({"prompt_tokens":2,"completion_tokens":1,"total_tokens":4}),
            json!({"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}),
            json!({"prompt_tokens":2,"completion_tokens":1,"total_tokens":3,"cache_read_tokens":1}),
            json!({"prompt_tokens":2,"completion_tokens":1,"total_tokens":3,"prompt_tokens_details":{"cached_tokens":3}}),
        ] {
            let mut bad = receipt.clone();
            bad["usage"] = usage;
            assert!(settle_upstream(&c, 1, None, &proof, &bad).is_err());
        }
        let mut manual = json!({"user_id":1,"request_id":"request-1","outcome":"upstream",
            "confirm":true,"expected_cost":0.6,"reference":"test","units":1,"usage":receipt["usage"]});
        assert!(resolve(&c, 1, 2, &manual).is_err());
        assert_eq!(num(&funds(&c, 1)?["balance"]), 1.);
        let result = settle_upstream(&c, 1, None, &proof, &receipt)?;
        assert_eq!(result["outcome"], "upstream");
        assert_eq!(result["token_source"], "upstream");
        assert_eq!(result["usage_id"], 1);
        assert_eq!(result["request_id"], "request-1");
        assert_eq!(result["units"], 1);
        assert_eq!(num(&result["paid"]), 0.6);
        manual["outcome"] = json!("measured");
        assert!(resolve(&c, 1, 2, &manual).is_err());
        assert!(settle_upstream(&c, 1, Some(2), &proof, &receipt).is_err());
        let hold = one(&c, "SELECT * FROM wallet_holds WHERE id=1", [])?;
        assert!(hold["recovered_by"].is_null());
        let quote = decode(&hold["quote"], Value::Null);
        assert!(quote["reconciliation"]["actor"].is_null());
        assert_eq!(quote["reconciliation"]["outcome"], "upstream");
        assert_eq!(quote["reconciliation"]["reference"], receipt["id"]);
        let log = one(&c, "SELECT * FROM usage_logs", [])?;
        assert_eq!(log["channel"], "vendor");
        assert_eq!(log["upstream_account_id"], 7);
        assert_eq!(num(&log["account_cost"]), 0.15);
        assert!(log["duration_ms"].is_null());
        let snap = decode(&log["pricing_snapshot"], Value::Null);
        assert_eq!(snap["upstream_reconciliation"], true);
        assert_eq!(snap["upstream_request_id"], "provider-1");
        assert!(snap["client_ip"].is_null());
        assert!(snap["manual_reconciliation"].is_null());
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 1);
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM credit_ledger WHERE reason='usage'",
                []
            )?,
            1
        );
        assert_eq!(num(&funds(&c, 1)?["balance"]), 0.4);
        Ok(())
    }

    #[test]
    fn legacy_quota_requires_real_tokens_and_keeps_unknown_fields_null() -> Result<()> {
        let c = fixture()?;
        let mut quote = json!({"meter_id":"2","journal_id":"original","meter_missing":1,
            "group_id":1,"multiplier":1,
            "price":{"billing_mode":"per_request","per_request_price":0.125}});
        let mut b = json!({"user_id":1,"request_id":"request-2","reference":"archived usage",
            "confirm":false,"outcome":"measured","usage":{},"units":1});
        for limited in [false, true] {
            if limited {
                quote["group_token_limit"] = json!(1);
            }
            c.execute(
                "UPDATE wallet_holds SET policy='quota',quote=? WHERE id=2",
                [quote.to_string()],
            )?;
            assert!(resolve(&c, 2, 2, &b).is_err());
        }
        b["usage"] = json!({"input_tokens":10,"output_tokens":15});
        let preview = resolve(&c, 2, 2, &b)?;
        assert_eq!(num(&preview["actual_cost"]), 0.125);
        assert_eq!(num(&preview["paid"]), 0.);
        b["confirm"] = json!(true);
        b["expected_cost"] = preview["actual_cost"].clone();
        resolve(&c, 2, 2, &b)?;
        let log = one(&c, "SELECT * FROM usage_logs", [])?;
        assert!(log["stream"].is_null());
        assert!(decode(&log["pricing_snapshot"], Value::Null)["group_name"].is_null());
        assert_eq!(log["input_tokens"], 10);
        assert_eq!(log["output_tokens"], 15);
        assert_eq!(num(&funds(&c, 1)?["balance"]), 1.);
        Ok(())
    }

    #[test]
    fn actual_units_apply_only_to_measured_calls_and_no_charge_only_releases() -> Result<()> {
        let c = fixture()?;
        let mut b = json!({"user_id":1,"request_id":"request-2","reference":"two successful images",
            "confirm":false,"outcome":"measured","usage":{},"units":4});
        assert!(resolve(&c, 2, 2, &b).is_err());
        b["units"] = json!(2);
        let preview = resolve(&c, 2, 2, &b)?;
        assert_eq!(num(&preview["actual_cost"]), 0.25);
        b["confirm"] = json!(true);
        b["expected_cost"] = preview["actual_cost"].clone();
        resolve(&c, 2, 2, &b)?;
        let release = json!({"user_id":1,"request_id":"request-3","reference":"provider confirmed no usage",
            "confirm":true,"outcome":"no_charge","expected_cost":0});
        c.execute("UPDATE wallet_holds SET quote='{}' WHERE id=3", [])?;
        assert!(resolve(&c, 3, 2, &release).is_err());
        c.execute(
            "UPDATE wallet_holds SET quote=? WHERE id=3",
            [json!({"meter_id":"3","meter_missing":1}).to_string()],
        )?;
        assert!(resolve(&c, 3, 2, &release)?["usage_id"].is_null());
        assert!(resolve(&c, 3, 2, &release).is_err());
        let hold = one(&c, "SELECT * FROM wallet_holds WHERE id=3", [])?;
        assert_eq!(hold["state"], "released");
        assert_eq!(hold["recovered_by"], 2);
        assert_eq!(num(&hold["released"]), 0.1);
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 1);
        assert_eq!(num(&funds(&c, 1)?["balance"]), 0.75);
        Ok(())
    }
}
