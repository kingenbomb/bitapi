//! Registration freezes fixed rewards. Consumption uses the rule at settlement.
use crate::storage::{Connection, params_from_iter};
use crate::{db::*, *};
use rusqlite::params;

pub(crate) fn terms(c: &Connection, owner: i64) -> Result<Value> {
    let r=one(c,"SELECT r.id revision,r.trigger,r.rate,t.spec FROM referral_rules r LEFT JOIN referral_terms t ON t.revision=r.id
        WHERE owner=? ORDER BY id DESC LIMIT 1",[owner])?;
    Ok(decode_terms(&r))
}
fn decode_terms(r: &Value) -> Value {
    if r["revision"].is_null() {
        return json!({"revision":0});
    }
    let mut v = decode(
        &r["spec"],
        json!({"trigger":r["trigger"],"rate":r["rate"],"legacy":true}),
    );
    v["revision"] = r["revision"].clone();
    v
}
// The three original switches are read as settings only. No external code is loaded.
fn configured(name: &str, old: &str) -> bool {
    opt("REFERRAL_REWARDS", "")
        .split(',')
        .any(|s| s.trim() == name)
        || opt("PLUGINS", "").split(',').any(|s| s.trim() == old)
}
fn recharge_enabled() -> bool {
    configured("recharge", "affiliate_percent")
}
fn recharge_default() -> Value {
    if recharge_enabled() {
        json!({"rate":0.2,"min_amount":0.0,"max_per_event":0.0,"on_redeem":true,"first_only":false})
    } else {
        Value::Null
    }
}
pub fn fixed_defaults() -> Value {
    let enabled = configured("registration", "affiliate_fixed");
    json!({"enabled":enabled,"amount":if enabled {1.0} else {0.0},"max_invitees":0})
}
pub fn defaults(c: &Connection) -> Result<Value> {
    let share = consumption(c, &Value::Null)?;
    let registration = if configured("registration", "affiliate_fixed") {
        json!({"inviter_bonus":1.0,"invitee_bonus":0.0,"max_invitees":0,"require_verified_email":false})
    } else {
        Value::Null
    };
    Ok(
        json!({"registration":registration,"recharge":recharge_default(),"consumption":payout(&share)}),
    )
}
pub fn fixed(c: &Connection, personal: &Value) -> Result<Value> {
    let mut v = setting(c, "invite_rewards", fixed_defaults())?;
    for key in ["amount", "max_invitees"] {
        if let Some(value) = personal.get(key) {
            v[key] = value.clone()
        }
    }
    v["enabled"] = json!(v["enabled"] == true && num(&v["amount"]) > 0.);
    Ok(v)
}
pub(crate) fn rule(c: &Connection, owner: i64, personal: &Value) -> Result<Value> {
    let mut v = one(
        c,
        "SELECT id,owner,trigger,rate FROM referral_rules WHERE owner=0 ORDER BY id DESC LIMIT 1",
        [],
    )?;
    if v.is_null() {
        v = json!({"id":0,"owner":0,"trigger":"registration","rate":null})
    }
    if owner > 0 && personal.as_object().is_some_and(|m| m.len() > 1) {
        if (num(&v["rate"]) > 0. || v["rate"].is_null() && recharge_enabled())
            && personal["rate"].is_number()
        {
            v["rate"] = personal["rate"].clone();
        }
        if personal["trigger"].is_string() {
            v["trigger"] = personal["trigger"].clone();
        }
        v["owner"] = json!(owner);
        v["id"] = personal["revision"].clone();
    }
    Ok(v)
}
// Explicit order rates use transferable order_rebates. Legacy direct payments
// participate in the same transaction as the recharge or balance redemption.
pub(crate) fn recharge(c: &Connection, uid: i64, amount: f64, source: Recharge) -> Result<()> {
    if amount <= 0. || matches!(source, Recharge::Code(_)) && !recharge_enabled() {
        return Ok(());
    }
    let owner = scalar(
        c,
        "SELECT coalesce(inviter_id,0) FROM users WHERE id=?",
        [uid],
    )?;
    if owner <= 0 || owner == uid {
        return Ok(());
    }
    let rule = rule(c, owner, &terms(c, owner)?)?;
    let percent = rule["rate"].as_f64();
    let (idem, mut meta) = match source {
        Recharge::Order(oid) if percent.is_some() => {
            let rate = num(&rule["rate"]);
            let rebate = (amount * rate * 1e6).round() / 1e8;
            if rebate > 0. && rate <= 100. {
                c.execute("INSERT INTO order_rebates(order_id,owner,revision,amount,rate,created_at) VALUES(?,?,?,?,?,?) ON CONFLICT(order_id) DO NOTHING",params![oid,owner,int(&rule["id"]),rebate,rate,now()])?;
            }
            return Ok(());
        }
        Recharge::Order(oid) if recharge_enabled() => (
            format!("aff:order:{oid}"),
            json!({"kind":"recharge","order_id":oid}),
        ),
        Recharge::Order(_) => return Ok(()),
        Recharge::Code(id) => (
            format!("aff:code:{id}"),
            json!({"kind":"redeem","code_id":id}),
        ),
    };
    let rate = percent.unwrap_or(20.) / 100.;
    if rate > 0.
        && rate <= 1.
        && scalar(
            c,
            "SELECT count(*) FROM credit_ledger WHERE idem_key=?",
            [&idem],
        )? == 0
    {
        meta["rate"] = json!(rate);
        meta["source_user_id"] = json!(uid);
        wallet::credit(c, owner, amount * rate, "affiliate", &idem, meta)?;
    }
    Ok(())
}
pub(crate) enum Recharge {
    Order(i64),
    Code(i64),
}

fn consumption(c: &Connection, personal: &Value) -> Result<Value> {
    let mut v = setting(
        c,
        "referral_consumption",
        json!({"enabled":configured("consumption","affiliate_revshare"),"percent":5.0,"revision":0,"actor":null,"updated_at":null}),
    )?;
    if v["enabled"] == true && personal["percent"].is_number() {
        v["percent"] = personal["percent"].clone();
        v["enabled"] = json!(num(&v["percent"]) > 0.);
        v["personal_revision"] = personal["revision"].clone();
    }
    Ok(v)
}
fn payout(v: &Value) -> Value {
    if v["enabled"] == true {
        json!({"rate":num(&v["percent"])/100.,"min_payout":0.000001})
    } else {
        Value::Null
    }
}
// Read the consumption terms once so the subsidy calculation and the actual
// referral credit use the same inviter, thresholds and revision.
pub(crate) struct Consumption {
    owner: i64,
    rule: Value,
    rate: f64,
    minimum: f64,
}
pub(crate) fn consumption_terms(c: &Connection, uid: i64) -> Result<Option<Consumption>> {
    let owner = scalar(
        c,
        "SELECT coalesce(inviter_id,0) FROM users WHERE id=?",
        [uid],
    )?;
    if owner == 0 || uid == owner {
        return Ok(None);
    }
    let rule = consumption(c, &terms(c, owner)?)?;
    let fee = payout(&rule);
    let rate = num(&fee["rate"]);
    Ok((rate > 0. && rate <= 1.).then_some(Consumption {
        owner,
        rule,
        rate,
        minimum: num(&fee["min_payout"]),
    }))
}
impl Consumption {
    pub(crate) fn amount(&self, charge: f64) -> f64 {
        let amount = charge * self.rate;
        if amount >= self.minimum { amount } else { 0. }
    }
    pub(crate) fn reward(&self, c: &Connection, uid: i64, log_id: i64, cost: f64) -> Result<()> {
        let amount = self.amount(cost);
        if amount == 0. {
            return Ok(());
        }
        wallet::credit(
            c,
            self.owner,
            amount,
            "affiliate",
            &format!("aff:usage:{log_id}"),
            json!({"kind":"revshare","source_user_id":uid,"log_id":log_id,"rate":self.rate,
            "consumption_revision":self.rule["revision"],"personal_revision":self.rule["personal_revision"]}),
        )?;
        Ok(())
    }
}
pub fn invite(c: &Connection, u: &Value) -> Result<Value> {
    let uid = int(&u["id"]);
    let policy = registration::policy(c)?;
    let mut info=one(c,"SELECT (SELECT count(*) FROM users WHERE inviter_id=?1) invitees,
        (SELECT code FROM referral_codes WHERE owner=?1 AND active=1) aff_code,
        coalesce(sum(amount),0) earned,count(CASE WHEN json_extract(meta,'$.kind')='fixed_invite' THEN 1 END) rewarded_invitees
        FROM credit_ledger WHERE user_id=?1 AND reason='affiliate'",[uid])?;
    if info["aff_code"].is_null() {
        info["aff_code"] = u["aff_code"].clone()
    }
    info["original_code"] = u["aff_code"].clone();
    info["reward_policy"] = fixed(c, &terms(c, uid)?)?;
    info["require_invite"] = policy["require_invite"].clone();
    info["registration_policy"] = policy;
    Ok(info)
}
pub fn invitees(c: &Connection, uid: i64, (limit, offset): (i64, i64)) -> Result<Value> {
    let total = scalar(c, "SELECT count(*) FROM users WHERE inviter_id=?", [uid])?;
    // Registration establishes the relationship even when no fixed reward was offered.
    let items = rows(
        c,
        "SELECT CASE WHEN u.status='deleted' THEN '已删除用户'
            ELSE substr(coalesce(nullif(trim(u.display_name),''),u.email),1,1)||'***' END name,
            u.created_at,t.result
         FROM users u LEFT JOIN referral_tasks t ON t.invitee=u.id AND t.owner=u.inviter_id
         WHERE u.inviter_id=? ORDER BY u.id DESC LIMIT ? OFFSET ?",
        params![uid, limit, offset],
    )?;
    Ok(json!({"items":items,"total":total}))
}
pub fn account(c: &Connection, uid: i64) -> Result<Value> {
    let personal = terms(c, uid)?;
    let mut tasks = rows(
        c,
        "SELECT revision,trigger,result,created_at,ledger_id,json_extract(spec,'$.amount') amount FROM referral_tasks WHERE owner=? ORDER BY invitee DESC",
        [uid],
    )?;
    let mut rebates = rows(
        c,
        "SELECT id,revision,round(amount-coalesce((SELECT sum(x.amount) FROM rebate_recoveries x WHERE x.order_id=order_rebates.order_id),0),8) amount,rate,created_at,ledger_id,transferred_at,reversed_at FROM order_rebates WHERE owner=? ORDER BY id DESC",
        [uid],
    )?;
    for item in tasks.iter_mut().chain(&mut rebates) {
        api_fields::preserve_large_ids(item, &["id", "revision", "ledger_id"]);
    }
    let available = wallet::total(
        rebates
            .iter()
            .filter(|r| int(&r["ledger_id"]) == 0 && int(&r["reversed_at"]) == 0)
            .map(|r| num(&r["amount"])),
    );
    // A transfer moves value from available to the ledger. Count it only once,
    // and include recoveries of rebates already transferred to the wallet.
    let credited = one(
        c,
        "SELECT coalesce(sum(amount),0) amount FROM credit_ledger
         WHERE user_id=? AND reason IN ('affiliate','rebate_reversal')",
        [uid],
    )?;
    Ok(
        json!({"tasks":tasks,"rebates":rebates,"available":available,"rule":rule(c,uid,&personal)?,
        "historical":available+num(&credited["amount"]),
        "recharge_default":recharge_default(),"consumption":payout(&consumption(c,&personal)?)}),
    )
}
pub fn transfer(c: &Connection, uid: i64, id: i64) -> Result<Value> {
    write(c, |tx| {
        let row=one(tx,"SELECT *,round(amount-coalesce((SELECT sum(x.amount) FROM rebate_recoveries x WHERE x.order_id=order_rebates.order_id),0),8) remaining
            FROM order_rebates WHERE owner=? AND id=?",params![uid,id])?;
        if row.is_null() || !text(&row["refund_ref"]).is_empty() || int(&row["reversed_at"]) > 0 {
            return Err(Error::conflict("返利不存在或已冲正"));
        }
        if int(&row["ledger_id"]) > 0 {
            return Ok(json!({"ledger_id":row["ledger_id"]}));
        }
        let money = num(&row["remaining"]);
        if money <= 0. {
            return Err(Error::conflict("可结转返利已全部冲回"));
        }
        let entry = wallet::credit(
            tx,
            uid,
            money,
            "affiliate",
            &format!("aff:transfer:{}", row["order_id"]),
            json!({"kind":"transfer","order_id":row["order_id"],"rebate_id":id,"rule":row["revision"]}),
        )?;
        tx.execute(
            "UPDATE order_rebates SET ledger_id=?,transferred_at=? WHERE id=?",
            params![entry, now(), id],
        )?;
        Ok(json!({"ledger_id":entry}))
    })
}
fn check(v: &Value, limit: f64) -> Result<f64> {
    v.as_f64()
        .filter(|n| *n >= 0. && *n <= limit && (n * 10000.).round() / 10000. == *n)
        .ok_or_else(|| Error::bad("金额或比例无效，最多四位小数"))
}
fn set_consumption(c: &Connection, b: &Value, actor: i64) -> Result<Value> {
    let percent = check(&b["percent"], 100.)?;
    let enabled = b["enabled"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择分成开关"))?;
    if enabled && percent == 0. {
        return Err(Error::bad("分成比例须大于 0"));
    }
    let current = consumption(c, &Value::Null)?;
    if api_fields::record_id(&b["revision"]) != current["revision"].as_i64() {
        return Err(Error::conflict("消费分成已更新，请刷新"));
    }
    let revision = int(&current["revision"]);
    if revision > 0
        && enabled == (current["enabled"] == true)
        && num(&current["percent"]) == percent
    {
        return Ok(current);
    }
    let next = revision
        .checked_add(1)
        .ok_or_else(|| Error::conflict("消费分成版本超出范围"))?;
    let v = json!({"enabled":enabled,"percent":percent,"revision":next,"actor":actor,"updated_at":now()});
    put_setting(c, "referral_consumption", &v)?;
    Ok(v)
}
fn validate_fixed(f: &Value) -> Result<()> {
    if f["max_invitees"].as_i64().is_none_or(|n| n < 0)
        || !f["enabled"].is_boolean()
        || f.as_object().is_none_or(|o| o.len() != 3)
        || check(&f["amount"], f64::MAX)? == 0. && f["enabled"] == true
    {
        return Err(Error::bad("请检查固定奖励及人数上限"));
    }
    Ok(())
}
fn save(c: &Connection, actor: i64, owner: i64, b: &Value, legacy: bool) -> Result<Value> {
    if owner < 0 || owner > 0 && scalar(c, "SELECT count(*) FROM users WHERE id=?", [owner])? == 0 {
        return Err(Error::missing());
    }
    let old = terms(c, owner)?;
    if !legacy && api_fields::record_id(&b["revision"]) != old["revision"].as_i64() {
        return Err(Error::conflict("规则已更新，请刷新"));
    }
    let mut spec = json!({});
    if legacy && owner > 0 && old["legacy"] != true {
        spec = old.clone();
        spec.as_object_mut().unwrap().remove("revision");
    }
    if !b["trigger"].is_null() || owner == 0 || legacy {
        if !matches!(text(&b["trigger"]), "registration" | "first_call") {
            return Err(Error::bad("请选择发放条件"));
        }
        spec["trigger"] = b["trigger"].clone();
    }
    if !b["rate"].is_null() {
        spec["rate"] = json!(check(&b["rate"], 100.)?)
    } else {
        spec.as_object_mut().unwrap().remove("rate");
    }
    if owner > 0 && !legacy {
        for k in ["percent", "amount"] {
            if !b[k].is_null() {
                spec[k] = json!(check(&b[k], if k == "percent" { 100. } else { f64::MAX })?)
            }
        }
        if !b["max_invitees"].is_null() {
            if b["max_invitees"]
                .as_i64()
                .is_none_or(|n| !(0..(1 << 53)).contains(&n))
            {
                return Err(Error::bad("人数上限无效"));
            }
            spec["max_invitees"] = b["max_invitees"].clone();
        }
        let code = b["code"].as_str().unwrap_or("").trim().to_ascii_uppercase();
        c.execute(
            "UPDATE referral_codes SET active=0 WHERE owner=? AND active=1",
            [owner],
        )?;
        if !code.is_empty() {
            if !(3..=32).contains(&code.len())
                || !code
                    .bytes()
                    .all(|x| x.is_ascii_alphanumeric() || x == b'-' || x == b'_')
            {
                return Err(Error::bad(
                    "专属码需为 3 到 32 位英文字母、数字、下划线或短横线",
                ));
            }
            if scalar(
                c,
                "SELECT EXISTS(SELECT 1 FROM users WHERE aff_code=?1 UNION ALL SELECT 1 FROM redeem_codes WHERE code=?1 UNION ALL SELECT 1 FROM referral_codes WHERE code=?1 AND owner<>?2)",
                params![code, owner],
            )? > 0
            {
                return Err(Error::conflict("此码已被使用或保留"));
            }
            c.execute("INSERT INTO referral_codes(code,owner,active) VALUES(?,?,1) ON CONFLICT(code) DO UPDATE SET active=1",params![code,owner])?;
            spec["code"] = json!(code);
        }
    } else if owner == 0 && !legacy {
        let f = &b["fixed"];
        validate_fixed(f)?;
        let current = fixed(c, &Value::Null)?;
        let prev = &b["previous_fixed"];
        if current["enabled"] != prev["enabled"]
            || current["max_invitees"] != prev["max_invitees"]
            || prev["amount"].as_f64() != current["amount"].as_f64()
        {
            return Err(Error::conflict("固定奖励已更新，请刷新"));
        }
        put_setting(c, "invite_rewards", f)?;
        spec["fixed"] = f.clone();
        if num(&b["rate"]) > 0. {
            spec["recharge_percent"] = b["rate"].clone()
        } else if !b["recharge_percent"].is_null() {
            spec["recharge_percent"] = json!(check(&b["recharge_percent"], 100.)?)
        }
    }
    c.execute(
        "INSERT INTO referral_rules(owner,trigger,rate,actor,created_at) VALUES(?,?,?,?,?)",
        params![
            owner,
            spec["trigger"].as_str().unwrap_or("registration"),
            spec["rate"].as_f64(),
            actor,
            now()
        ],
    )?;
    let revision = c.last_insert_rowid();
    if !legacy || owner > 0 && int(&old["revision"]) > 0 && old["legacy"] != true {
        c.execute(
            "INSERT INTO referral_terms(revision,spec) VALUES(?,?)",
            params![revision, spec.to_string()],
        )?;
    }
    if owner == 0 || legacy {
        Ok(json!({"id":revision}))
    } else {
        terms(c, owner)
    }
}

fn users(c: &Connection, cx: &Call) -> Result<Value> {
    let q = cx.query("q").trim();
    let id = cx.n("owner", 0);
    let custom = matches!(cx.query("custom_only"), "1" | "true");
    let mut filter = String::from(" FROM users u LEFT JOIN referral_rules r ON r.id=(SELECT max(id) FROM referral_rules WHERE owner=u.id)
        LEFT JOIN referral_terms t ON t.revision=r.id LEFT JOIN referral_codes code ON code.owner=u.id AND code.active=1
        WHERE 1=1");
    let mut args = Vec::new();
    if id != 0 {
        filter.push_str(" AND u.id=?");
        args.push(rusqlite::types::Value::Integer(id));
    }
    if custom {
        filter.push_str(" AND r.id IS NOT NULL AND coalesce(t.spec,'')<>'{}'");
    }
    if !q.is_empty() {
        let p = args.len() + 1;
        filter.push_str(&format!(" AND (instr(lower(u.email),lower(?{p}))>0 OR instr(lower(u.display_name),lower(?{p}))>0 OR u.aff_code=upper(?{p})
            OR code.code=upper(?{p}) OR cast(u.id AS TEXT)=ltrim(?{p},'#'))"));
        args.push(q.to_owned().into());
    }
    let total = if id == 0 && !custom && q.is_empty() {
        scalar(c, "SELECT count(*) FROM users", [])?
    } else {
        scalar(
            c,
            &format!("SELECT count(*){filter}"),
            params_from_iter(&args),
        )?
    };
    args.push(cx.page().1.into());
    let mut items = rows(
        c,
        &format!(
            "SELECT u.id,u.email,u.display_name name,u.aff_code original_code,u.status,
                r.id revision,r.trigger,r.rate,t.spec{filter} ORDER BY u.id DESC LIMIT 20 OFFSET ?"
        ),
        params_from_iter(&args),
    )?;
    for u in &mut items {
        let mut terms = decode_terms(u);
        api_fields::preserve_large_ids(&mut terms, &["revision"]);
        let row = u.as_object_mut().unwrap();
        for key in ["revision", "trigger", "rate", "spec"] {
            row.remove(key);
        }
        api_fields::preserve_large_ids(u, &["id"]);
        u["terms"] = terms;
    }
    Ok(json!({"items":items,"total":total}))
}
fn history(c: &Connection, cx: &Call) -> Result<Value> {
    let owner = if cx.query("owner").is_empty() {
        None
    } else {
        Some(
            cx.query("owner")
                .parse::<i64>()
                .map_err(|_| Error::bad("邀请人无效"))?,
        )
    };
    let (table,cols)=match cx.query("view"){
        ""|"rules"=>("referral_rules","r.*,(SELECT spec FROM referral_terms WHERE revision=r.id) spec"),
        "tasks"=>("referral_tasks","r.invitee id,r.owner,r.revision,r.trigger,r.result,r.usage_id,r.ledger_id,r.created_at,json_extract(r.spec,'$.amount') amount"),
        "rebates"=>("order_rebates","r.id,r.owner,r.revision,r.amount,r.rate,r.created_at,r.ledger_id,r.transferred_at,r.reversed_at,r.reversal_ledger,
          (SELECT out_trade_no FROM orders WHERE id=r.order_id) out_trade_no,
          (SELECT coalesce(sum(amount),0) FROM rebate_recoveries WHERE order_id=r.order_id) recovered"),
        _=>return Err(Error::bad("未知视图"))
    };
    let mut from = format!("FROM {table} r");
    if owner.is_some() {
        from.push_str(" WHERE r.owner=?");
    }
    let total = scalar(
        c,
        &format!("SELECT count(*) {from}"),
        params_from_iter(owner),
    )?;
    let mut items = rows(
        c,
        &format!("SELECT {cols} {from} ORDER BY id DESC LIMIT 20 OFFSET ?"),
        params_from_iter(owner.into_iter().chain([cx.page().1])),
    )?;
    for row in &mut items {
        crate::api_fields::preserve_large_ids(
            row,
            &[
                "id",
                "owner",
                "ledger_id",
                "reversal_ledger",
                "revision",
                "usage_id",
                "actor",
            ],
        );
        if !row["spec"].is_null() {
            row["spec"] = decode(&row["spec"], Value::Null);
        }
    }
    let mut consumption = consumption(c, &Value::Null)?;
    api_fields::preserve_large_ids(&mut consumption, &["revision", "actor"]);
    let id = owner.unwrap_or(0);
    let personal = terms(c, id)?;
    let mut global_rule = terms(c, 0)?;
    api_fields::preserve_large_ids(&mut global_rule, &["revision"]);
    Ok(
        json!({"total":total,"items":items,"global_rule":global_rule,"owner":owner,"rule":rule(c,id,&personal)?,
        "fixed":fixed(c,&personal)?,"defaults":defaults(c)?,"consumption":consumption}),
    )
}
pub fn handle(c: &Connection, cx: &Call, actor: i64, tail: &[&str]) -> Result<Value> {
    let b = &cx.body;
    match (cx.method.as_str(), tail) {
        ("GET", []) => read_snapshot(c, |tx| history(tx, cx)),
        ("GET", ["users"]) => read_snapshot(c, |tx| users(tx, cx)),
        ("PUT", ["consumption"]) => write(c, |tx| set_consumption(tx, b, actor)),
        ("PUT", ["users", id]) => write(c, |tx| {
            save(
                tx,
                actor,
                id.parse()
                    .ok()
                    .filter(|v| *v > 0)
                    .ok_or_else(Error::missing)?,
                b,
                false,
            )
        }),
        ("PUT", ["defaults"]) => write(c, |tx| save(tx, actor, 0, b, false)),
        ("POST", []) => write(c, |tx| {
            save(
                tx,
                actor,
                b["owner"].as_i64().ok_or_else(Error::missing)?,
                b,
                true,
            )
        }),
        _ => Err(Error::missing()),
    }
}

#[cfg(test)]
#[test]
fn invitees_include_unrewarded_users_and_mask_their_identity() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute_batch(
        "INSERT INTO users(id,email,password_hash,aff_code,inviter_id,created_at) VALUES
         (1,'owner@example.org','test','a',NULL,1),
         (2,'alice@example.org','test','b',1,2),
         (3,'bob@example.org','test','c',1,3),
         (4,'other@example.org','test','d',2,4);
         INSERT INTO referral_tasks(invitee,owner,revision,spec,trigger,created_at)
         VALUES(2,1,1,'{}','first_call',2);
         INSERT INTO order_rebates(order_id,owner,revision,amount,rate,created_at)
         VALUES(1,1,1,2,10,3);
         INSERT INTO rebate_recoveries(order_id,case_id,amount) VALUES(1,1,0.5);",
    )?;
    assert_eq!(
        invitees(&c, 1, (1, 0))?,
        json!({"total":2,"items":[{"name":"b***","created_at":3,"result":null}]})
    );
    assert_eq!(
        invitees(&c, 1, (1, 1))?,
        json!({"total":2,"items":[{"name":"a***","created_at":2,"result":"waiting"}]})
    );
    assert_eq!(account(&c, 1)?["historical"], 1.5);
    transfer(&c, 1, 1)?;
    assert_eq!(account(&c, 1)?["historical"], 1.5);
    write(&c, |tx| {
        wallet::credit(
            tx,
            1,
            -0.5,
            "rebate_reversal",
            "test:reversal",
            json!({"order_id":1}),
        )
    })?;
    assert_eq!(account(&c, 1)?["historical"], 1.);
    Ok(())
}
