use super::*;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

// Explicit projections keep credentials, full snapshots and internal case notes out of exports.
const TABLES: &[(&str, &str)] = &[
    (
        "profile",
        "SELECT id,email,display_name,created_at,group_id,plan_group_id,plan_expires_at,balance FROM users WHERE id=?",
    ),
    (
        "keys",
        "SELECT id,status,quota,used_quota,created_at,expires_at FROM api_keys WHERE user_id=?",
    ),
    (
        "usage",
        usage_id_sql!(
            "SELECT id,model,input_tokens,output_tokens,cost,actual_cost,token_source,billing_mode,created_at,",
            " request_id FROM usage_logs WHERE user_id=?"
        ),
    ),
    (
        "ledger",
        "SELECT id,amount,reason,balance_after,created_at FROM credit_ledger WHERE user_id=?",
    ),
    (
        "holds",
        "SELECT id,request_id,model,policy,state,reserved,paid,gift_used,created_at FROM wallet_holds WHERE user_id=?",
    ),
    (
        "orders",
        "SELECT id,out_trade_no,amount,pay_amount,pay_amount_cny,pay_amount_mao,provider,status,created_at,completed_at FROM orders WHERE user_id=?",
    ),
    (
        "subscriptions",
        "SELECT s.id,p.version_id,p.starts_at,p.ends_at,p.paid,p.origin FROM customer_subscriptions s JOIN subscription_periods p ON p.subscription_id=s.id WHERE s.user_id=?",
    ),
    (
        "service",
        "SELECT id,kind,order_no,request_id,CASE state WHEN 'draft' THEN 'working' ELSE state END state,created_at FROM service_cases WHERE kind IN ('ticket','refund','invoice','dispute') AND user_id=?",
    ),
    (
        "invoices",
        "SELECT i.case_id,i.unit,i.total,i.document,i.red_document FROM service_invoices i JOIN service_cases s ON s.id=i.case_id WHERE s.user_id=?",
    ),
];
const MAX: usize = 64 * 1024 * 1024;
fn ensure_capacity(c: &Connection, extra: u64, limit: u64) -> Result<()> {
    // Include the actual encrypted payload and its envelope, not the public ZIP
    // size. A pending media cleanup also uses jobs.payload and must stay separate.
    let used = scalar(
        c,
        "SELECT coalesce(sum(octet_length(payload)),0) FROM jobs
         WHERE kind='personal' AND payload IS NOT NULL",
        [],
    )? as u64;
    if extra > limit || used > limit - extra {
        return Err(Error::conflict(
            "临时资料包容量不足，请清理旧资料包或稍后重试",
        ));
    }
    disk::ensure_local(c, extra)
}
fn key(app: &App, id: &str) -> Result<LessSafeKey> {
    let material = auth::sign(&app.cfg.jwt, &format!("privacy-package:{id}"));
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &material).map_err(|_| Error::internal())?,
    ))
}
type Archive = ZipWriter<Cursor<Vec<u8>>>;
fn entry(zip: &mut Archive, name: &str) -> Result<()> {
    zip.start_file(name, SimpleFileOptions::default())
        .map_err(|_| Error::internal())
}
fn append(zip: &mut Archive, bytes: &[u8], size: &mut usize) -> Result<()> {
    *size += bytes.len();
    if *size > MAX {
        return Err(Error::conflict("资料包超过 64 MB"));
    }
    zip.write_all(bytes).map_err(|_| Error::internal())
}
fn contents(app: &App, c: &Connection, uid: i64, media: &[Value]) -> Result<(Vec<u8>, Value)> {
    let mut zip = Archive::new(Cursor::new(Vec::new()));
    let mut counts = json!({"project":1,"media":media.len()});
    let mut size = 0;
    entry(&mut zip, "project.jsonl")?;
    append(
        &mut zip,
        format!("{}\n", site::personal_project(uid)).as_bytes(),
        &mut size,
    )?;
    let tx = c.unchecked_transaction()?;
    for &(name, sql) in TABLES {
        entry(&mut zip, &format!("{name}.jsonl"))?;
        let mut stmt = tx.prepare(sql)?;
        let mut count = 0;
        let mut data = stmt.query([uid])?;
        while let Some(row) = data.next_row()? {
            append(
                &mut zip,
                format!("{}\n", db::row(&row)?).as_bytes(),
                &mut size,
            )?;
            count += 1;
        }
        counts[name] = json!(count);
    }
    tx.commit()?;
    for (idx, m) in media.iter().enumerate() {
        let file = media_file(app, text(&m["name"]))?;
        let ext = file
            .extension()
            .and_then(|p| p.to_str())
            .ok_or_else(Error::missing)?;
        let n = int(&m["size"]);
        if n < 0 || n as u64 > (MAX - size) as u64 {
            return Err(Error::conflict("资料包超过 64 MB"));
        }
        let buf = read_media(&file, n)?;
        entry(&mut zip, &format!("media/{}.{ext}", idx + 1))?;
        append(&mut zip, &buf, &mut size)?;
    }
    entry(&mut zip, "manifest.json")?;
    append(&mut zip, counts.to_string().as_bytes(), &mut size)?;
    Ok((
        zip.finish().map_err(|_| Error::internal())?.into_inner(),
        counts,
    ))
}
fn build(app: &App, c: &Connection, uid: i64, owner: &str, id: &str) -> Result<()> {
    let media = app.vault.run(|v| {
        write(v, |tx| {
            if tx.execute(
                "UPDATE jobs SET state='building' WHERE id=? AND owner=? AND state='queued' AND expires>?",
                params![id, owner, now()],
            )? != 1
            {
                return Err(Error::conflict("资料包已撤销或到期"));
            }
            if zero(tx, owner)? {
                Ok(vec![])
            } else {
                media_list(tx, owner)
            }
        })
    })?;
    let (mut raw, counts) = contents(app, c, uid, &media)?;
    let size = raw.len();
    let nonce = rand::random::<[u8; 12]>();
    key(app, id)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(owner.as_bytes()),
            &mut raw,
        )
        .map_err(|_| Error::internal())?;
    raw.splice(..0, nonce);
    let user = one(
        c,
        "SELECT id,email,aff_code,created_at,password_changed_at FROM users WHERE id=? AND status='active'",
        [uid],
    )?;
    if user.is_null() || identity(&user) != owner {
        return Err(Error::conflict("授权已变化"));
    }
    app.vault.run(|v|write(v,|tx|{
        if !media.is_empty()&&(zero(tx,owner)?||media_list(tx,owner)?!=media){return Err(Error::conflict("媒体范围已变化"))}
        app.admit_growth()?;
        ensure_capacity(tx,raw.len() as u64,disk::budget("EXPORT", 1 << 30))?;
        let n=tx.execute("UPDATE jobs SET state='ready',items=?,size=?,payload=? WHERE id=? AND state='building' AND proof=? AND expires>?",
            params![counts.to_string(),size,raw,id,proof(&user),now()])?;
        if n!=1{return Err(Error::conflict("授权已变化"))}
        Ok(())
    }))
}
fn check_slots(tx: &Connection, owner: &str, at: i64) -> Result<()> {
    let slots = one(
        tx,
        "SELECT count(CASE WHEN state IN ('queued','building') THEN 1 END) pending,
                count(CASE WHEN state='ready' THEN 1 END) ready
         FROM jobs WHERE owner=? AND kind='personal' AND expires>?",
        params![owner, at],
    )?;
    if int(&slots["pending"]) > 0 {
        return Err(Error::conflict("当前已有任务正在生成"));
    }
    if int(&slots["ready"]) >= 3 {
        return Err(Error::conflict("已有三份有效资料包，请先下载或等候到期"));
    }
    Ok(())
}
pub async fn submit(app: &App, user: &Value, input: &Value) -> Result<Value> {
    app.admit_growth()?;
    let uid = int(&user["id"]);
    let owner = identity(user);
    let signed = proof(user);
    let worker = app.clone();
    let id = hex::encode(rand::random::<[u8; 12]>());
    let job = id.clone();
    let notify = input["notify"] == true;
    let u = user.clone();
    let handle = app.clone();
    app.db.run(move|c|{
        if notify&&!mail::can_notify(c,&u)?{return Err(Error::conflict("请先验证邮箱并确认已配置发信服务"))}
        handle.vault.run(|v|write(v,|tx|{
            check_slots(tx,&owner,now())?;
            // Reject a full store before building. The final check uses the
            // encrypted size under the same write lock as the ready transition.
            ensure_capacity(tx,1,disk::budget("EXPORT",1 << 30))?;
            tx.execute("INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof) VALUES(?,?,'personal','queued',?,?,'{}',?)",
              params![job,owner,now(),now()+86400,signed])?;
            log(tx,&owner,"enqueue",&job)
        }))
    }).await?;
    let signed = proof(user);
    let owner = identity(user);
    let job = id.clone();
    tokio::spawn(async move {
        let db = worker.db.clone();
        let result=db.run(move|c|{
            if let Err(err)=build(&worker,c,uid,&owner,&job){
                let msg=if matches!(err.0,StatusCode::CONFLICT | StatusCode::INSUFFICIENT_STORAGE){err.1}else{"生成失败，请核对文件有效期并重试".into()};
                worker.vault.run(|v|{
                    v.execute("UPDATE jobs SET state=CASE WHEN expires<=? THEN 'expired' ELSE 'failed' END,items=?
                        WHERE id=? AND state IN ('queued','building')",params![now(),json!({"error":msg}).to_string(),job])?;
                    Ok(())
                })?;
            }else if notify{
                let current=one(c,"SELECT * FROM users WHERE id=? AND status='active'",[uid])?;
                if proof(&current)==signed&&mail::can_notify(c,&current)?{
                    let cfg=mail::config(c)?;
                    let link=format!("{}/portal#/profile",text(&cfg["site_url"]).trim_end_matches('/'));
                    let _=mail::deliver(c,text(&current["email"]),"export",&json!({"link":link}));
                }
            }
            Ok(())
        }).await;
        if let Err(e) = result {
            eprintln!("Privacy export failed: {e}")
        }
    });
    Ok(json!({"id":id,"state":"queued"}))
}
pub fn download(app: &App, user: &Value, id: &str) -> Result<Response> {
    if id.len() != 24 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::missing());
    }
    let owner = identity(user);
    let raw=app.vault.run(|v|write(v,|tx|{
        let mut data:Vec<u8>=tx.query_row("SELECT payload FROM jobs WHERE id=? AND owner=? AND kind='personal' AND state='ready' AND expires>? AND proof=?",
            params![id,owner,now(),proof(user)],|r|r.get(0)).map_err(|_|Error::conflict("文件未就绪、已到期或访问权已撤销"))?;
        let invalid=||Error::conflict("文件校验失败，请重新申请");
        let (nonce,body)=data.split_at_mut_checked(12).ok_or_else(invalid)?;
        let raw=key(app,id)?.open_in_place(Nonce::try_assume_unique_for_key(nonce).map_err(|_|invalid())?,Aad::from(owner.as_bytes()),body).map_err(|_|invalid())?;
        tx.execute("UPDATE jobs SET downloads=downloads+1 WHERE id=?",[id])?;
        log(tx,&owner,"download",id)?;
        Ok(raw.to_vec())
    }))?;
    let filename = format!("attachment; filename=\"bit-personal-{id}.zip\"");
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::CONTENT_DISPOSITION, &filename),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        raw,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_builds_release_slots_before_maintenance() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(schema::PRIVACY)?;
        c.execute_batch(
            "INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof) VALUES
                ('a','one','personal','building',0,10,'{}',''),
                ('b','one','personal','queued',0,10,'{}',''),
                ('c','two','personal','queued',0,11,'{}','')",
        )?;
        assert!(check_slots(&c, "one", 9).is_err());
        check_slots(&c, "one", 10)?;
        assert!(check_slots(&c, "two", 10).is_err());
        c.execute("UPDATE jobs SET state='ready', owner='one'", [])?;
        assert!(check_slots(&c, "one", 9).is_err());
        check_slots(&c, "one", 10)
    }

    #[test]
    fn export_budget_counts_ciphertext_from_all_owners_but_not_cleanup_tasks() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(schema::PRIVACY)?;
        c.execute_batch(
            "
            INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof,payload) VALUES
                ('a','one','personal','ready',0,20,'{}','',X'1122'),
                ('b','two','personal','ready',0,20,'{}','',X'33'),
                ('c','one','clean','cleaning',0,0,'{}','',X'445566')
        ",
        )?;
        ensure_capacity(&c, 2, 5)?;
        assert!(ensure_capacity(&c, 3, 5).is_err());
        assert!(ensure_capacity(&c, 1, 0).is_err());
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM jobs WHERE payload IS NOT NULL",
                []
            )?,
            3
        );
        Ok(())
    }
}
