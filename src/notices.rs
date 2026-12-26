use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use std::cmp::Reverse;

fn all(c: &Connection) -> Result<Vec<Value>> {
    let mut items = setting(c, "announcements", json!([]))?
        .as_array()
        .cloned()
        .ok_or_else(Error::internal)?;
    items.sort_by_key(|v| {
        Reverse((
            v["pinned"] == true,
            int(&v["priority"]),
            int(&v["created_at"]),
        ))
    });
    Ok(items)
}
fn visible(c: &Connection, group: Option<i64>) -> Result<Vec<Value>> {
    let at = now();
    Ok(all(c)?
        .into_iter()
        .filter(|a| {
            a["active"] == true
                && int(&a["starts_at"]) <= at
                && (int(&a["ends_at"]) == 0 || int(&a["ends_at"]) >= at)
                && match text(&a["audience"]) {
                    "public" => true,
                    "group" => group.is_some() && group == a["group_id"].as_i64(),
                    "" | "members" => group.is_some(),
                    _ => false,
                }
        })
        .collect())
}
pub fn public(c: &Connection) -> Result<Value> {
    let mut list = visible(c, None)?;
    for item in &mut list {
        item.as_object_mut().unwrap().retain(|k, _| {
            matches!(
                k.as_str(),
                "title" | "level" | "body" | "link" | "starts_at" | "ends_at" | "priority"
            )
        });
    }
    Ok(json!(list))
}

fn version(item: &Value) -> i64 {
    int(&item["updated_at"])
        .max(int(&item["created_at"]))
        .max(1)
}

pub fn members(c: &Connection, u: &Value, mark: Option<&Value>) -> Result<Value> {
    let uid = int(&u["id"]);
    if portal::site(c)?["features"]["announcements"] != true {
        return if mark.is_some() {
            Err(Error::forbidden("公告已关闭"))
        } else {
            Ok(json!({"announcements":[],"unread":0}))
        };
    }
    let mut list = visible(c, Some(int(&group(c, u)?["id"])))?;
    if let Some(body) = mark {
        let ids = keys::list_values(&body["ids"])?;
        // Versioned reads refer to exactly one displayed notice. Legacy ids
        // and the explicit read-all action still target the current list.
        let expected = match body.get("version") {
            None => None,
            Some(v) if ids.len() == 1 && body["ids"].as_array().is_some_and(|a| a.len() == 1) => {
                Some(
                    text(v)
                        .parse::<i64>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or_else(|| Error::bad("公告版本无效"))?,
                )
            }
            Some(_) => return Err(Error::bad("请指定该版本对应的单条公告")),
        };
        let mut n = 0;
        for row in list {
            let id = required(&row, "id")?;
            let current = version(&row);
            if (ids.is_empty() || ids.iter().any(|k| k == id))
                && expected.is_none_or(|v| v == current)
            {
                c.execute("INSERT INTO announcement_reads(announcement_id,user_id,read_at) VALUES(?,?,?)
                    ON CONFLICT(announcement_id,user_id) DO UPDATE SET read_at=max(read_at,excluded.read_at)",params![id,uid,now().max(current)])?;
                n += 1;
            }
        }
        return Ok(json!({"ok":true,"marked":n}));
    }
    let mut times = HashMap::new();
    for r in rows(
        c,
        "SELECT announcement_id,read_at FROM announcement_reads WHERE user_id=?",
        [uid],
    )? {
        times.insert(text(&r["announcement_id"]).to_owned(), int(&r["read_at"]));
    }
    let mut unread = 0;
    for r in &mut list {
        r.as_object_mut().unwrap().remove("by");
        r.as_object_mut().unwrap().remove("group_id");
        let read = times.get(text(&r["id"])).copied().unwrap_or(0);
        r["read_at"] = json!(read);
        let current = version(r);
        // Keep adjacent i64 versions distinct in JavaScript.
        r["version"] = json!(current.to_string());
        let new = read < current;
        if new {
            unread += 1;
        }
        r["unread"] = json!(new);
    }
    Ok(json!({"announcements":list,"unread":unread}))
}
pub fn history(c: &Connection, id: &str) -> Result<Value> {
    let mut data = if id.is_empty() {
        rows(
            c,
            "SELECT object_id,id,action,at,actor,json_extract(snapshot,'$.title') title FROM site_versions WHERE domain='notice' ORDER BY id DESC",
            [],
        )?
    } else {
        rows(
            c,
            "SELECT * FROM site_versions WHERE domain='notice' AND object_id=? ORDER BY id DESC",
            [id],
        )?
    };
    if !id.is_empty() {
        for v in &mut data {
            v["snapshot"] = decode(&v["snapshot"], Value::Null);
        }
    }
    Ok(json!({"items":data}))
}
fn validate(c: &Connection, row: &Value) -> Result<()> {
    if required(row, "title")?.chars().count() > 120
        || required(row, "body")?.chars().count() > 4000
        || !matches!(
            text(&row["level"]),
            "info" | "warning" | "error" | "success"
        )
        || !matches!(text(&row["notify_mode"]), "silent" | "popup")
        || !matches!(text(&row["audience"]), "group" | "public" | "members")
        || !row["pinned"].is_boolean()
        || !row["active"].is_boolean()
        || !row["priority"]
            .as_i64()
            .is_some_and(|v| (0..=99).contains(&v))
    {
        return Err(Error::bad("请检查公告内容、类型和优先级"));
    }
    if !row["starts_at"].is_u64()
        || !row["ends_at"].is_u64()
        || int(&row["ends_at"]) != 0 && int(&row["ends_at"]) <= int(&row["starts_at"])
    {
        return Err(Error::bad("公告时间无效"));
    }
    if row["audience"] == "group"
        && scalar(
            c,
            "SELECT count(*) FROM groups WHERE id=?",
            [int(&row["group_id"])],
        )? != 1
    {
        return Err(Error::bad("目标分组无效"));
    }
    let href = text(&row["link"]);
    if !href.is_empty()
        && (href.len() > 500
            || href.contains('\\')
            || href.chars().any(|x| x.is_whitespace() || x.is_control())
            || !(href.starts_with('/') && !href.starts_with("//")
                || url::Url::parse(href).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.has_host()
                        && url.username().is_empty()
                        && url.password().is_none()
                })))
    {
        return Err(Error::bad("仅支持站内路径或 HTTPS 链接"));
    }
    Ok(())
}
// A read can be later than publication and in the same second as an
// edit. Keep the read history and advance only this notice's version.
fn edit_version(c: &Connection, item: &Value, at: i64) -> Result<i64> {
    let latest_read = scalar(
        c,
        "SELECT coalesce(max(read_at),0) FROM announcement_reads WHERE announcement_id=?",
        [text(&item["id"])],
    )?;
    let previous = version(item).max(latest_read);
    Ok(at.max(
        previous
            .checked_add(1)
            .ok_or_else(|| Error::conflict("公告版本超出范围"))?,
    ))
}

pub fn manage(c: &Connection, cx: &Call, user: &Value, path: &[&str]) -> Result<Value> {
    if path.is_empty() && cx.method == "GET" {
        let mut items = all(c)?;
        for r in &mut items {
            let count=one(c,"SELECT count(*) user_count,count(x.user_id) read_count FROM users u LEFT JOIN announcement_reads x
                ON x.user_id=u.id AND x.announcement_id=? AND x.read_at>=? WHERE u.status='active' AND (? OR
                CASE WHEN u.plan_group_id IS NOT NULL AND (coalesce(u.plan_expires_at,0)=0 OR u.plan_expires_at>?) THEN u.plan_group_id ELSE u.group_id END=?)",
                params![text(&r["id"]),version(r),r["audience"]!="group",now(),int(&r["group_id"])])?;
            r["user_count"] = count["user_count"].clone();
            r["read_count"] = count["read_count"].clone();
        }
        return Ok(json!({"announcements":items}));
    }
    write(c, |tx| {
        let mut items = all(tx)?;
        let at = now();
        let uid = int(&user["id"]);
        let (action, mut item) = match (cx.method.as_str(), path) {
            ("POST", []) => {
                if items.len() >= 50 {
                    return Err(Error::conflict("最多保留 50 条公告"));
                }
                (
                    "create",
                    json!({"id":auth::random_hex::<6>(),"level":"info","pinned":false,"active":true,"audience":"members","group_id":null,
                    "link":"","priority":0,"notify_mode":"silent","starts_at":0,"ends_at":0,"created_at":at,"by":user["email"]}),
                )
            }
            ("PATCH" | "DELETE", [id]) => {
                let i = items
                    .iter()
                    .position(|x| x["id"] == *id)
                    .ok_or_else(Error::missing)?;
                let old = items.remove(i);
                tx.execute("INSERT INTO site_versions(domain,object_id,actor,at,action,snapshot)
                    SELECT 'notice',?1,?2,?3,'prior',?4 WHERE NOT EXISTS(SELECT 1 FROM site_versions WHERE domain='notice' AND object_id=?1)",params![id,uid,at,old.to_string()])?;
                (
                    if cx.method == "PATCH" {
                        "update"
                    } else {
                        "remove"
                    },
                    old,
                )
            }
            _ => return Err(Error::missing()),
        };
        if action == "remove" {
            tx.execute(
                "DELETE FROM announcement_reads WHERE announcement_id=?",
                [text(&item["id"])],
            )?;
        } else {
            for key in [
                "title",
                "body",
                "level",
                "pinned",
                "active",
                "audience",
                "group_id",
                "link",
                "priority",
                "notify_mode",
                "starts_at",
                "ends_at",
            ] {
                if let Some(v) = cx.body.get(key).filter(|x| !x.is_null()) {
                    item[key] = if let Some(s) = v.as_str() {
                        json!(s.trim())
                    } else {
                        v.clone()
                    };
                }
            }
            if item["audience"] != "group" {
                item["group_id"] = Value::Null;
            }
            // updated_at can advance past wall time to supersede prior reads.
            item["edited_at"] = json!(at);
            item["updated_at"] = json!(if action == "update" {
                edit_version(tx, &item, at)?
            } else {
                at
            });
            validate(tx, &item)?;
            items.push(item.clone());
        }
        tx.execute("INSERT INTO site_versions(domain,object_id,actor,at,action,snapshot) VALUES('notice',?,?,?,?,?)",
            params![text(&item["id"]),uid,at,action,item.to_string()])?;
        put_setting(tx, "announcements", &json!(items))?;
        Ok(json!({"ok":true,"announcement":item}))
    })
}
