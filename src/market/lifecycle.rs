//! Site-local decisions survive a service restart or an updated distribution.
//! Only the admin plugin handlers may write this setting, inside their transaction.
use super::*;

const KEY: &str = "plugin_lifecycle";

pub(crate) fn states(c: &Connection) -> Result<Value> {
    setting(c, KEY, json!({}))
}

pub fn plugin_enabled(c: &Connection, id: &str) -> Result<bool> {
    Ok(states(c)?[id].is_null())
}

pub(crate) fn check(c: &Connection, id: &str) -> Result<()> {
    if states(c)?[id] == "deleted" {
        return Err(Error::conflict("插件已永久删除，无法重新安装或启用"));
    }
    Ok(())
}

pub(crate) fn confirm(b: &Value, id: &str) -> Result<()> {
    if b["confirm"] != id {
        return Err(Error::bad("请输入完整的插件标识以确认永久删除"));
    }
    Ok(())
}

pub(crate) fn delete(c: &Connection, id: &str) -> Result<()> {
    let mut state = states(c)?;
    state[id] = json!("deleted");
    put_setting(c, KEY, &state)
}

pub(super) fn deployed(app: &App, c: &Connection) -> Result<Vec<Value>> {
    let mut plugins = Vec::new();
    if app.alerts.configured {
        plugins.push(
            json!({"id":"alert_webhook","installed":true,"loaded":app.alerts.target.is_some()}),
        );
    }
    if let Some(ext) = edition::current().channels {
        plugins.extend(ext.deployed(c)?);
    }
    let state = states(c)?;
    plugins.retain(|p| state[text(&p["id"])] != "deleted");
    for p in &mut plugins {
        // The channel switch and the plugin card share one source of truth.
        let disabled = if p["channel"].is_string() {
            p["loaded"] == false
        } else {
            state[text(&p["id"])] == "disabled"
        };
        p["disabled"] = json!(disabled);
        if disabled {
            p["loaded"] = json!(false);
        }
    }
    Ok(plugins)
}

pub(crate) fn change(app: &App, c: &Connection, b: &Value) -> Result<Value> {
    let id = required(b, "id")?;
    let action = required(b, "action")?;
    write(c, |tx| {
        let item = deployed(app, tx)?
            .into_iter()
            .find(|p| p["id"] == id)
            .ok_or_else(Error::missing)?;
        match action {
            "delete" => {
                confirm(b, id)?;
                delete(tx, id)?;
            }
            "enable" | "disable" => {
                let off = action == "disable";
                if let Some(channel) = item["channel"].as_str() {
                    channels::set_disabled(tx, channel, off)?;
                } else {
                    let mut state = states(tx)?;
                    if off {
                        state[id] = json!("disabled");
                    } else {
                        state
                            .as_object_mut()
                            .ok_or_else(Error::internal)?
                            .remove(id);
                    }
                    put_setting(tx, KEY, &state)?;
                }
            }
            _ => return Err(Error::bad("不支持此操作")),
        }
        Ok(json!({"ok":true}))
    })
}
