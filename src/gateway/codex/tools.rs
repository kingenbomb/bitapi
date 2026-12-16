//! Only restore call names declared in the current request. A delimiter in an
//! ordinary tool name must never be interpreted as a namespace by itself.
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Default, Clone)]
pub(crate) struct Namespaces(HashMap<String, (String, String)>);

fn call(v: &Value) -> bool {
    matches!(
        text(&v["type"]),
        "function_call" | "custom_tool_call" | "tool_call" | "mcp_tool_call"
    )
}
fn flatten_name(v: &mut Value) -> Result<()> {
    let ns = text(&v["namespace"]);
    if !matches!(ns, "" | "image_gen") {
        let key = format!("{ns}__{}", required(v, "name")?);
        v["name"] = json!(key);
        v.as_object_mut().unwrap().remove("namespace");
    }
    Ok(())
}
impl Namespaces {
    pub(crate) fn restore(&self, v: &mut Value) {
        if call(v)
            && let Some((ns, name)) = self.0.get(text(&v["name"]))
        {
            v["namespace"] = json!(ns);
            v["name"] = json!(name);
        }
        match v {
            Value::Object(map) => map.values_mut().for_each(|v| self.restore(v)),
            Value::Array(list) => list.iter_mut().for_each(|v| self.restore(v)),
            _ => {}
        }
    }
    fn expand(&mut self, mut tool: Value, out: &mut Vec<Value>) -> Result<()> {
        if tool["type"] != "namespace" || tool["name"] == "image_gen" {
            out.push(tool);
            return Ok(());
        }
        let ns = required(&tool, "name")?.to_string();
        for mut child in take_list(&mut tool["tools"])? {
            let name = required(&child, "name")?.to_owned();
            let flat = format!("{ns}__{name}");
            self.0.insert(flat.clone(), (ns.clone(), name));
            child["name"] = json!(flat);
            out.push(child);
        }
        Ok(())
    }
}

fn take_list(v: &mut Value) -> Result<Vec<Value>> {
    match v.take() {
        Value::Array(list) if list.iter().all(Value::is_object) => Ok(list),
        _ => Err(Error::bad("工具和输入项必须是对象数组")),
    }
}

pub(super) fn prepare(
    payload: &mut Value,
    policy: &Value,
    compact: bool,
) -> Result<Option<Namespaces>> {
    let flatten = policy["flatten_namespaces"] == true;
    let mut names = Namespaces::default();
    let defined = payload.get("tools").is_some();
    let mut tools = if defined {
        take_list(&mut payload["tools"])?
    } else {
        Vec::new()
    };
    let mut items = Vec::new();
    let mut searched = false;
    for mut item in take_list(&mut payload["input"])? {
        if item["type"] == "additional_tools" {
            tools.extend(take_list(&mut item["tools"])?);
            continue;
        }
        searched |= item["type"] == "web_search_call";
        if flatten && call(&item) {
            flatten_name(&mut item)?
        }
        items.push(item);
    }
    payload["input"] = Value::Array(items);
    if searched
        && !tools
            .iter()
            .any(|t| matches!(text(&t["type"]), "web_search" | "web_search_preview"))
    {
        tools.push(json!({"type":"web_search"}))
    }
    if flatten {
        let mut flat = Vec::new();
        for tool in tools {
            names.expand(tool, &mut flat)?
        }
        let mut seen = HashSet::new();
        if flat
            .iter()
            .filter_map(|t| t["name"].as_str())
            .any(|n| !seen.insert(n))
        {
            return Err(Error::bad("命名空间展开后的工具名称冲突"));
        }
        if let Some(choice) = payload.get_mut("tool_choice") {
            flatten_name(choice)?
        }
        tools = flat;
    }
    let has_image = tools.iter().any(|t| t["type"] == "image_generation");
    let spark = text(&payload["model"])
        .to_ascii_lowercase()
        .contains("spark");
    if spark || policy["image_tool"] == "disabled" {
        if has_image || payload["tool_choice"]["type"] == "image_generation" {
            return Err(Error::bad("该账号或模型不支持图片生成工具"));
        }
    } else if policy["image_tool"] == "enabled" && !compact && !has_image {
        tools.push(json!({"type":"image_generation"}))
    }
    if defined || !tools.is_empty() {
        payload["tools"] = Value::Array(tools)
    }
    Ok((!names.0.is_empty()).then_some(names))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn namespace_roundtrip_preserves_history_and_rejects_ambiguity() {
        let policy = json!({"flatten_namespaces":true});
        let ns =
            json!({"type":"namespace","name":"shop","tools":[{"type":"function","name":"list"}]});
        let call =
            json!({"type":"function_call","namespace":"shop","name":"list","arguments":"{}"});
        let mut request = json!({"input":[{"type":"additional_tools","tools":[ns]},call,{"type":"web_search_call"}],
             "tool_choice":{"type":"function","namespace":"shop","name":"list"}});
        let names = prepare(&mut request, &policy, false).unwrap().unwrap();
        assert_eq!(request["tools"][0]["name"], "shop__list");
        assert_eq!(request["tools"][1]["type"], "web_search");
        assert_eq!(request["tool_choice"]["name"], "shop__list");
        assert_eq!(request["input"][0]["name"], "shop__list");
        assert!(request["input"][0].get("namespace").is_none());
        let mut event = json!({"response":{"output":[request["input"][0],{"type":"function_call","name":"plain__name"}]}});
        names.restore(&mut event);
        assert_eq!(event["response"]["output"][0], call);
        assert_eq!(event["response"]["output"][1]["name"], "plain__name");
        let mut duplicate =
            json!({"tools":[ns,{"type":"function","name":"shop__list"}],"input":[]});
        assert!(prepare(&mut duplicate, &policy, false).is_err());
        let mut image =
            json!({"input":[{"type":"additional_tools","tools":[{"type":"image_generation"}]}]});
        assert!(prepare(&mut image, &json!({"image_tool":"disabled"}), false).is_err());
    }
}
