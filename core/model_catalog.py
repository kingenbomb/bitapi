"""模型发布、分组可用性与价格差异。交易价格由 Pricing 统一解析。"""
import hashlib
import json
import threading
import time

from core import adapter

# 单 worker 下把提交和内存刷新串起来，避免较早的发布覆盖较新的结果。
write_lock = threading.RLock()


class StaleRevision(ValueError):
    pass


def reload_policies(db):
    with write_lock, db._conn() as c:
        rows = c.execute("""SELECT id,target,after_json FROM catalog_changes WHERE id IN
            (SELECT max(id) FROM catalog_changes WHERE kind='model' GROUP BY target)""")
        adapter.set_model_policies({r["target"]: dict(json.loads(r["after_json"]), revision=r["id"])
                                    for r in rows})


def _log(c, kind, target, actor_id, before, after):
    def encode(obj):
        return json.dumps(obj, ensure_ascii=False) if obj is not None else None
    return c.execute("""INSERT INTO catalog_changes
        (kind,target,actor_id,before_json,after_json,created_at) VALUES (?,?,?,?,?,?)""",
        (kind, target, actor_id, encode(before), encode(after), int(time.time()))).lastrowid


def history(db, kind, target, before, limit):
    sql = "SELECT * FROM catalog_changes WHERE kind=?"
    args = [kind]
    if target is not None:
        sql += " AND target=?"
        args.append(target)
    if before:
        sql += " AND id<?"
        args.append(before)
    with db._conn() as c:
        rows = c.execute(sql + " ORDER BY id DESC LIMIT ?", (*args, limit))
        return [{"id": r["id"], "target": r["target"], "actor_id": r["actor_id"],
                 "created_at": r["created_at"], "before": json.loads(r["before_json"] or "null"),
                 "after": json.loads(r["after_json"] or "null")} for r in rows]


def metadata(name):
    row = adapter.model_policy(name)
    return {"title": row.get("title", ""), "provider": row.get("provider", ""),
            "description": row.get("description", ""), "featured": row.get("featured", False),
            "display_order": row.get("display_order", 0)}


def model_config(name):
    row = adapter.model_policy(name)
    return {**metadata(name), "published": row.get("published", True),
            "replacement": row.get("replacement"),
            "disabled_channels": row.get("disabled_channels", []),
            "revision": row.get("revision", 0)}


def bindings():
    result = {name: [] for name in adapter.configured_models()}
    for channel, ad in adapter.all_adapters().items():
        for name in dict.fromkeys(ad.models):
            result.setdefault(name, []).append(channel)
    return result


def publish(db, pricing, actor_id, name, revision, config):
    with write_lock:
        known = bindings()
        previous = model_config(name)
        if revision != previous.pop("revision"):
            raise StaleRevision("模型配置已更新，请刷新后再编辑")
        if name not in known and adapter.get_adapter(name):
            raise ValueError("该名称已被渠道别名占用")
        replacement = config["replacement"]
        if replacement and (config["published"] or replacement == name or not known.get(replacement)
                            or not adapter.model_policy(replacement).get("published", True)):
            raise ValueError("下架时只能指定其他已上架且绑定渠道的替代型号")
        disabled = sorted(set(config["disabled_channels"]))
        if set(disabled) - set(known.get(name, [])) - set(previous["disabled_channels"]):
            raise ValueError("模型与渠道的绑定已变化，请刷新")
        config["disabled_channels"] = disabled
        if name in known and previous == config:
            return revision
        with db._conn() as c:
            rev = _log(c, "model", name, actor_id, previous if name in known else None, config)
        reload_policies(db)
        pricing.invalidate()
        return rev


def rule_index(rows):
    result = {}
    for row in rows:
        result.setdefault(row["group_id"], []).append(row)
    return result


def group_info(group, billing):
    return {"id": group["id"], "name": group["name"],
            "policy": billing.policy_of(group), "rate_multiplier": group.get("rate_multiplier") or 1.0}


def inventory(db, billing, group):
    rules = rule_index(db.list_pricing())
    groups = db.list_groups()
    enabled = adapter.enabled_adapters()
    visible = {n: set(adapter.listed_models(a, group["id"])) for n, a in enabled.items()}
    items = []
    for name, channels in sorted(bindings().items()):
        config = model_config(name)
        routes = []
        for channel in channels:
            ad = adapter.get_adapter(channel)
            priority, weight = adapter.routing_of(channel)
            routes.append({"name": channel, "online": channel in enabled,
                           "active": name in visible.get(channel, ()),
                           "priority": priority, "weight": weight,
                           "chat": ad.supports_chat(name), "kind": getattr(ad, "kind", "chat")})
        routes.sort(key=lambda r: (-r["priority"], -r["weight"]))
        allowed = [g["id"] for g in groups if billing.check_model_allowed(g, name)]
        price = billing.pricing.preview(name, group["id"], rules)
        if not config["published"]:
            state = "hidden"
        elif not routes:
            state = "unbound"
        elif group["id"] not in allowed:
            state = "denied"
        elif not any(r["active"] for r in routes):
            state = "offline"
        elif not price:
            state = "unpriced"
        else:
            state = "listed"
        items.append(dict(config, model=name, routes=routes, price=price, state=state, allowed_groups=allowed))
    items.sort(key=lambda r: (not r["featured"], -r["display_order"], r["model"]))
    return {"models": items, "group": group_info(group, billing),
            "groups": [group_info(g, billing) for g in groups]}


def rule_version(rows):
    return hashlib.sha256(json.dumps(sorted(rows, key=lambda r: r["id"]),
                                     sort_keys=True).encode()).hexdigest()


def _find(rows, data):
    for r in rows:
        if r["group_id"] == data["group_id"] and r["model_pattern"].casefold() == data["model_pattern"].casefold():
            if r["model_pattern"] != data["model_pattern"]:
                raise ValueError("存在大小写不同的同名规则，请编辑已有规则")
            return r
    return None


def preview_change(db, billing, data, removing, sample):
    rows = db.list_pricing()
    previous = _find(rows, data)
    if removing and not previous:
        raise ValueError("原规则已不存在")
    updated = [r for r in rows if r is not previous]
    if not removing:
        updated.append({**(previous or {}), **data})
    old_rules, new_rules = rule_index(rows), rule_index(updated)
    def comparable(rule):
        return {k: rule.get(k) for k in (*db.PRICING_FIELDS, "source", "pricing_model")
                if k != "notes"} if rule else None

    impacts = []
    names = set(bindings())
    if "*" not in data["model_pattern"]:
        names.add(data["model_pattern"])
    for group in db.list_groups():
        gid = group["id"]
        if data["group_id"] not in (None, gid):
            continue
        info = group_info(group, billing)

        def quote(price):
            if not price:
                return None
            _, actual, snap = billing.pricing.compute(price, rate_multiplier=info["rate_multiplier"], **sample)
            return dict(snap, amount=actual, pattern=price.get("model_pattern"))

        for model in sorted(names):
            if not billing.check_model_allowed(group, model):
                continue
            old = billing.pricing.preview(model, gid, old_rules)
            new = billing.pricing.preview(model, gid, new_rules)
            if comparable(old) != comparable(new):
                impacts.append({"model": model, "group": info, "before": quote(old), "after": quote(new)})
    return {"version": rule_version(rows), "impacts": impacts, "previous": previous}


def _save_price(db, c, actor_id, data, before):
    pid = db.upsert_pricing(**data, transaction=c)
    after = db._row(c.execute("SELECT * FROM model_pricing WHERE id=?", (pid,)).fetchone())
    _log(c, "price", data["model_pattern"], actor_id, before, after)
    return after


def import_prices(db, pricing, actor_id, entries):
    """有效行与变更历史共同提交，重复规则按导入顺序合并。"""
    if not entries:
        return []
    skipped = []
    with write_lock:
        with db._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            current = {(r["group_id"], r["model_pattern"].casefold()): r for r in db.list_pricing()}
            for index, data in entries:
                key = (data["group_id"], data["model_pattern"].casefold())
                before = current.get(key)
                if before and before["model_pattern"] != data["model_pattern"]:
                    skipped.append({"row": index, "error": "存在大小写不同的同名规则，请编辑已有规则"})
                    continue
                current[key] = _save_price(db, c, actor_id, data, before)
        if len(entries) != len(skipped):
            pricing.invalidate()
    return skipped


def change_price(db, pricing, actor_id, *, data=None, remove_id=None, version=None):
    with write_lock:
        rows = db.list_pricing()
        if version is not None and version != rule_version(rows):
            raise StaleRevision("价格规则已变化，请刷新后重新预览")
        if remove_id is not None:
            before = next((r for r in rows if r["id"] == remove_id), None)
            if not before:
                raise LookupError("pricing not found")
            data = before
        else:
            before = _find(rows, data)
        with db._conn() as c:
            if remove_id is not None:
                db.delete_pricing(remove_id, transaction=c)
                _log(c, "price", data["model_pattern"], actor_id, before, None)
                pid = remove_id
            else:
                pid = _save_price(db, c, actor_id, data, before)["id"]
        pricing.invalidate()
        return pid
