//! Compatibility with the local, metadata-only detector. The main prompt audit takes precedence.
use super::*;
use regex::Regex;
use std::sync::LazyLock;
pub(crate) const MOBILE_PATTERN: &str = r"(?:^|\D)1[3-9]\d{9}(?:\D|$)";
pub(crate) const CREDENTIAL_PATTERN: &str = r"(?i)(?-u:\b)sk-[A-Za-z0-9_-]{12,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|(?-u:\b)bearer\s+\S{12,}";
static MOBILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(MOBILE_PATTERN).unwrap());
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(CREDENTIAL_PATTERN).unwrap());

// The Unicode domain pattern is expensive in the combined scanner. Only run
// it at an actual @, including one local-part character for the unanchored match.
pub(crate) fn has_email(s: &str) -> bool {
    static EMAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\w.+-]@[\w.-]{1,96}\.[A-Za-z]{2,20}(?-u:\b)").unwrap());
    s.match_indices('@').any(|(at, _)| {
        s[..at]
            .char_indices()
            .next_back()
            .is_some_and(|(start, _)| EMAIL.is_match(&s[start..]))
    })
}

fn policy(c: &Connection) -> Result<Value> {
    setting(
        c,
        "inspection",
        json!({"enabled":false,"groups":[],"detector":"local/all","hours":24,"until":0,"reason":"","revision":0}),
    )
}
pub(crate) fn record(
    app: &App,
    c: &Connection,
    who: &wallet::Identity,
    cx: &Call,
    rid: &str,
) -> Result<()> {
    let p = setting(c, "inspection", Value::Null)?;
    if p["enabled"] != true
        || app.admit_growth().is_err()
        || !p["groups"]
            .as_array()
            .is_some_and(|v| v.contains(&who.group["id"]))
    {
        return Ok(());
    }
    let owner = identity(&one(
        c,
        "SELECT id,created_at,aff_code FROM users WHERE id=?",
        [who.uid],
    )?);
    if app.vault.run(|v| zero(v, &owner))? {
        return Ok(());
    }
    let fields: Vec<_> = ["messages", "input", "prompt", "instructions", "system"]
        .into_iter()
        .filter_map(|k| cx.body.get(k))
        .collect();
    if fields.is_empty() {
        return Ok(());
    }
    let raw = serde_json::to_string(&fields).map_err(|_| Error::internal())?;
    let mut flags = vec![];
    let detector = text(&p["detector"]);
    if matches!(detector, "local/all" | "local/credential") && CREDENTIAL.is_match(&raw) {
        flags.push("credential");
    }
    if matches!(detector, "local/all" | "local/contact")
        && (MOBILE.is_match(&raw) || has_email(&raw))
    {
        flags.push("contact");
    }
    let diagnostic = (int(&p["until"]) > now()).then(|| {
        format!(
            "输入字符数 {} · {}",
            raw.chars().count(),
            if cx.body["stream"] == true {
                "流式"
            } else {
                "非流式"
            }
        )
    });
    if flags.is_empty() {
        if diagnostic.is_none() {
            return Ok(());
        }
        flags.push("diagnostic")
    }
    let flags = flags.join(",");
    let model = text(&cx.body["model"]);
    let bytes = flags.len() + model.len() + rid.len() + diagnostic.as_ref().map_or(0, String::len);
    app.vault.accounted(|v,usage|{
      if !zero(v,&owner)? && policy(c)?==p && usage.reserve(v,Bucket::Inspection,bytes)? {
        v.execute("INSERT INTO inspection(group_id,model,rid,flag,at,expires,diagnostic) VALUES(?,?,?,?,?,?,?)",params![int(&who.group["id"]),model,rid,flags,now(),now()+int(&p["hours"])*3600,diagnostic])?;
      }
      Ok(())
   })
}
fn save(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    let groups = b["groups"]
        .as_array()
        .ok_or_else(|| Error::bad("分组无效"))?;
    let enabled = b["enabled"]
        .as_bool()
        .ok_or_else(|| Error::bad("检测开关无效"))?;
    let minutes = b
        .get("minutes")
        .map_or(Some(0), Value::as_i64)
        .ok_or_else(|| Error::bad("诊断时间无效"))?;
    let hours = int(&b["hours"]);
    let reason = required(b, "reason")?;
    if groups.len() > 100
        || enabled && groups.is_empty()
        || groups.iter().any(|g| int(g) < 1)
        || !(0..=60).contains(&minutes)
        || !(1..=168).contains(&hours)
        || reason.chars().count() > 240
        || !matches!(
            text(&b["detector"]),
            "local/all" | "local/credential" | "local/contact"
        )
    {
        return Err(Error::bad("请检查分组、检测规则与时间"));
    }
    if enabled && setting(c, "prompt_audit", json!({}))?["enabled"] == true {
        return Err(Error::conflict("请先关闭提示词审计"));
    }
    if scalar(
        c,
        "SELECT count(*) FROM json_each(?) WHERE value NOT IN (SELECT id FROM groups)",
        [b["groups"].to_string()],
    )? > 0
    {
        return Err(Error::bad("分组不存在"));
    }
    if b["revision"] != policy(c)?["revision"] {
        return Err(Error::conflict("检测设置已被更新"));
    }
    let data = json!({"enabled":enabled,"groups":groups,"detector":b["detector"],"hours":hours,"until":if enabled&&minutes>0{now()+minutes*60}else{0},"reason":reason,"revision":int(&b["revision"])+1});
    put_setting(c, "inspection", &data)?;
    c.execute("INSERT INTO site_versions(domain,object_id,actor,at,action,snapshot) VALUES('inspection','policy',?,?,'update',?)",params![uid,now(),data.to_string()])?;
    Ok(data)
}
pub(crate) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    uid: i64,
    tail: &[&str],
) -> Result<Value> {
    let u = one(
        c,
        "SELECT id,aff_code,email,created_at,password_changed_at FROM users WHERE id=?",
        [uid],
    )?;
    if u.is_null() {
        return Err(Error::unauthorized());
    }
    match (cx.method.as_str(), tail) {
        ("PUT", []) => write(c, |tx| save(tx, uid, &cx.body)),
        ("POST", ["preview"]) => app
            .vault
            .run(|v| write(v, |tx| cleanup::preview(tx, &u, &cx.body, "purge"))),
        ("POST", ["cleanup"]) => app.vault.accounted(|v, usage| {
            let result = write(v, |tx| cleanup::confirm(tx, &u, &cx.body, "purge"))?;
            usage.invalidate(Bucket::Inspection);
            Ok(result)
        }),
        ("GET", []) => {
            let q = cx.query("q");
            let gid = cx.n("group_id", 0);
            let offset = cx.n("offset", 0);
            if q.chars().count() > 160 || !cx.query("group_id").is_empty() && gid <= 0 || offset < 0
            {
                return Err(Error::bad("筛选参数无效"));
            }
            let current = policy(c)?;
            let mut history = rows(
                c,
                "SELECT id,actor,at,action,snapshot FROM site_versions WHERE domain='inspection' AND object_id='policy' ORDER BY id DESC LIMIT 50",
                [],
            )?;
            for h in &mut history {
                h["snapshot"] = decode(&h["snapshot"], Value::Null)
            }
            app.vault.run(|v|{
                let clause="FROM inspection WHERE expires>?1 AND (CAST(?2 AS BIGINT)=0 OR group_id=?2) AND (?3='' OR rid=?3 OR instr(model,?3)>0 OR instr(flag,?3)>0)";
                let t=now();
                let total=scalar(v,&format!("SELECT count(*) {clause}"),params![t,gid,q])?;
                let items=rows(v,&format!("SELECT * {clause} ORDER BY id DESC LIMIT 20 OFFSET ?4"),params![t,gid,q,offset])?;
                let owner=identity(&u);
                let mut jobs=rows(v,"SELECT id,kind,state,created,expires,items FROM jobs WHERE owner=? AND kind='purge' ORDER BY created DESC LIMIT 50",[&owner])?;
                for j in &mut jobs{j["items"]=decode(&j["items"],json!({}))}
                log(v,&owner,"inspect",&format!("group={gid}"))?;
                Ok(json!({"current":current,"items":items,"total":total,"history":history,"jobs":jobs,"now":t}))
            })
        }
        _ => Err(Error::missing()),
    }
}
