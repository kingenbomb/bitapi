//! The shared event table also contains administrative and internal actions.
//! Only expose known actions performed by the account holder.
use super::*;

const TYPES: &[(&str, &str, &[&str])] = &[
    (
        "login",
        "登录与会话",
        &["登录", "退出登录", "退出其他会话", "退出设备"],
    ),
    (
        "security",
        "账户安全",
        &[
            "修改密码",
            "重置密码",
            "开启二次验证",
            "关闭二次验证",
            "验证并绑定邮箱",
            "开启登录邮件",
            "关闭登录邮件",
        ],
    ),
    (
        "profile",
        "个人资料",
        &["更新个人资料", "验证余额通知邮箱", "移除余额通知邮箱"],
    ),
    (
        "key",
        "API 密钥",
        &[
            "创建密钥",
            "修改密钥",
            "查看密钥",
            "删除密钥",
            "变更密钥计费",
        ],
    ),
    (
        "team",
        "团队",
        &[
            "创建团队",
            "加入团队",
            "重命名团队",
            "创建团队邀请",
            "撤销团队邀请",
            "设置成员累计额度",
            "移除团队成员",
            "解散团队",
        ],
    ),
];

// Historical items may contain arbitrary text. Do not pass through raw metadata.
fn remark(kind: &str, action: &str, item: &str) -> String {
    if action == "登录" {
        let (browser, platform) = item.split_once(" · ").unwrap_or((item, ""));
        if browser == "客户端" || BROWSERS.iter().any(|(_, name)| *name == browser) {
            return if PLATFORMS.iter().any(|(_, name)| *name == platform) {
                format!("{browser} · {platform}")
            } else {
                browser.to_owned()
            };
        }
        return String::new();
    }
    let label = match kind {
        "key" => "密钥",
        "team" if action == "创建团队邀请" => "邀请",
        "team" => "团队",
        _ => return String::new(),
    };
    let id = item.strip_prefix("密钥 #").unwrap_or(item);
    match id.parse::<i64>() {
        Ok(n) if n > 0 && id == n.to_string() => format!("{label} #{n}"),
        _ => String::new(),
    }
}

pub(super) fn list(c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    let kind = cx.query("type");
    let mut actions = std::collections::BTreeMap::new();
    let mut types = Vec::new();
    for &(key, label, names) in TYPES {
        types.push(json!({"value":key,"label":label}));
        if kind.is_empty() || kind == key {
            actions.extend(names.iter().map(|name| (*name, key)));
        }
    }
    if actions.is_empty() {
        return Err(Error::bad("请选择有效的操作类型"));
    }
    let names = json!(actions.keys().collect::<Vec<_>>()).to_string();
    let limit = cx.n("limit", 20).clamp(1, 50);
    let offset = cx.page().1;
    let filter = "FROM personal_events WHERE user_id=? AND actor_id=user_id
                  AND action IN (SELECT value FROM json_each(?))";
    read_snapshot(c, |tx| {
        let total = scalar(
            tx,
            &format!("SELECT count(*) {filter}"),
            params![uid, names],
        )?;
        let mut items = rows(
            tx,
            &format!(
                "SELECT id,at AS created_at,action,item {filter}
                      ORDER BY at DESC,id DESC LIMIT ? OFFSET ?"
            ),
            params![uid, names, limit, offset],
        )?;
        for row in &mut items {
            let action = text(&row["action"]);
            let key = actions.get(action).ok_or_else(Error::internal)?;
            let note = remark(key, action, text(&row["item"]));
            *row = json!({"id":row["id"],"created_at":row["created_at"],"type":key,
                          "action":action,"remark":note});
            crate::api_fields::preserve_large_ids(row, &["id"]);
        }
        Ok(json!({"items":items,"total":total,"types":types}))
    })
}
