#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
定价与计价 —— 结对单价制(直接填真实美元单价),含长上下文阶梯。

解析链(命中即返回):
  1. model_pricing · group 专属 · 精确名
  2. model_pricing · group 专属 · prefix*
  3. model_pricing · 全局 · 精确名 → prefix*
  4. 内置价目表 → LiteLLM 价目表(pricing_catalog)
  5. 无价目时拒绝请求；免费模型须显式配置免费价。

价格单位:token 类为「美元/1M token」,per_request 为「美元/次」。

长上下文阶梯(整次跳档,非累进):
  total_ctx = input + cache_write + cache_read   (不含 output)
  total_ctx > long_threshold 时,该项换用长档单价;长档单价缺失则该项单独回落普通价。
  判定用严格大于(等于阈值仍算便宜档),对齐 new-api 的 `len <= T ? 便宜 : 贵`。
"""
import math
import threading
import time

MODE_TOKEN = "token"
MODE_PER_REQUEST = "per_request"
MODE_FREE = "free"

TIER_OFFICIAL = "official"
TIER_LONG = "long"

_MILLION = 1_000_000.0
_PRICE_REFERENCES = {"gpt-image-2-web": "gpt-image-2.5-flare"}

FREE_PRICING = {
    "model_pattern": None, "billing_mode": MODE_FREE, "source": "fallback",
    "input_price": 0.0, "output_price": 0.0,
    "cache_read_price": 0.0, "cache_write_price": 0.0,
    "per_request_price": 0.0, "long_threshold": 0,
}


class Pricing:
    def __init__(self, user_db, catalog=None, cache_ttl=30):
        self.db = user_db
        self.catalog = catalog
        self.cache_ttl = cache_ttl
        self._cache = {}
        self._epoch = 0
        self._lock = threading.Lock()

    def invalidate(self):
        with self._lock:
            self._epoch += 1
            self._cache.clear()

    # ---- 解析 ----

    def canonical(self, model):
        from core.adapter import model_to_channel
        names = model_to_channel()
        if model in names:
            return model
        text = str(model or "")
        base = text.rsplit("[", 1)[0] if text.endswith("]") and "[" in text else text
        for name in names:
            if name.casefold() == base.casefold():
                return name
        return base.casefold()

    def resolve(self, model, group_id=None):
        """返回定价 dict(必含 billing_mode 与各单价字段)+ source 标记。"""
        return self.resolve_listed(self.canonical(model), group_id)

    def resolve_listed(self, model, group_id):
        """已从渠道目录取得准确型号，批量展示时无需为每一行重建路由表。"""
        key = (model, group_id)
        now = time.time()
        with self._lock:
            epoch = self._epoch
            hit = self._cache.get(key)
            if hit and hit[0] > now:
                return hit[1]
        pricing = self._resolve_uncached(model, group_id)
        with self._lock:
            if epoch == self._epoch:
                self._cache[key] = (now + self.cache_ttl, pricing)
        return pricing

    def configured(self, model, group_id):
        try:
            self.resolve_listed(model, group_id)
            return True
        except ValueError:
            return False

    def preview(self, model, group_id, rules):
        """基于指定的分组规则快照试算，沿用正式解析顺序，不写缓存。"""
        try:
            return self._resolve_uncached(model, group_id, rules=rules)
        except ValueError:
            return None

    def _resolve_uncached(self, model, group_id, *, shared_reference=True, rules=None):
        def rows(gid):
            return self.db.list_pricing(gid) if rules is None else rules.get(gid, ())

        # 1~2: group 专属(精确 → prefix*)
        if group_id is not None:
            hit = self._match(rows(group_id), model)
            if hit:
                return dict(hit, source="group")
        # 3: 全局(精确 → prefix*)
        hit = self._match(rows(None), model)
        if hit:
            return dict(hit, source="global")
        reference = _PRICE_REFERENCES.get(model)
        if shared_reference and not reference:
            from core.adapter import get_adapter
            parts = model.split("/", 2)
            channel = parts[1] if len(parts) == 3 and parts[0] == "shared" else model
            ad = get_adapter(channel)
            if getattr(ad, "shared_key", False) and (model == ad.name or model in ad.models):
                reference = ad.upstream_model(model)
        if reference and reference != model:
            return dict(self._resolve_uncached(reference, group_id, shared_reference=False, rules=rules),
                        model_pattern=model, pricing_model=reference)
        # 4: 内置价目表 → LiteLLM 价目表
        if self.catalog is not None:
            cat = self.catalog.lookup(model)
            if cat:
                return dict(cat, source=cat.get("source") or "litellm")
        raise ValueError(f"model pricing not configured: {model}")

    @staticmethod
    def _match(rows, model):
        """精确名优先于 prefix*;多个 prefix* 命中时取最长前缀(更具体者胜)。"""
        best_prefix, best_len = None, -1
        for r in rows:
            pat = (r.get("model_pattern") or "").casefold()
            model = model.casefold()
            if pat == model:
                return r
            if pat == "*":
                if best_len < 0:
                    best_prefix, best_len = r, 0
            elif pat.endswith("*") and model.startswith(pat[:-1]):
                plen = len(pat) - 1
                if plen > best_len:
                    best_prefix, best_len = r, plen
        return best_prefix

    # ---- 计价 ----

    @staticmethod
    def compute(pricing, in_tok=0, out_tok=0, cache_read=0, cache_write=0,
                units=1, rate_multiplier=1.0, cache_write_ttls=None, size=None, effort=None, clock=None):
        """返回 (cost, actual_cost, snapshot)。cost 为原价,actual_cost 乘倍率后。

        snapshot 冻结本次计价参数(档位 + 实际生效单价 + total_ctx + 倍率),
        改价后历史账仍可复算。
        """
        for name, count in (("units", units), ("in_tok", in_tok), ("out_tok", out_tok),
                            ("cache_read", cache_read), ("cache_write", cache_write)):
            if type(count) is not int or not (1 if name == "units" else 0) <= count < 2**63:
                raise ValueError(f"无效的计费数量 {name}")
        mode = pricing.get("billing_mode") or MODE_FREE
        mult = _amount(rate_multiplier if rate_multiplier is not None else 1.0)
        reference = {"pricing_model": pricing["pricing_model"]} if pricing.get("pricing_model") else {}
        if pricing.get("price_rules") or pricing.get("_dimensions"):
            from core.price_rules import apply
            pricing, dimensions, factor = apply(pricing, in_tok + cache_read + cache_write,
                                                size, effort, clock)
            reference.update(dimensions)
            if factor != 1:
                reference["group_multiplier"] = mult
                mult = _amount(mult * _amount(factor))
        cache_meta = {}
        write_12h = 0
        if cache_write_ttls is not None:
            counts = [cache_write_ttls.get(key) for key in ("ttl_30m_tokens", "ttl_12h_tokens")]
            valid = all(isinstance(value, int) and not isinstance(value, bool) and value >= 0 for value in counts)
            valid = valid and sum(counts) <= (cache_write or 0)
            cache_meta["cache_write_ttl_valid"] = valid
            if valid:
                write_12h = counts[1]
                cache_meta.update(cache_write_30m_tokens=counts[0], cache_write_12h_tokens=counts[1],
                                  cache_write_unclassified_tokens=(cache_write or 0) - sum(counts))

        if mode == MODE_FREE:
            cost = 0.0
            snap = {"mode": MODE_FREE, "tier": TIER_OFFICIAL,
                    "rate_multiplier": mult, "source": pricing.get("source"), **reference, **cache_meta}
            return cost, 0.0, snap

        if mode == MODE_PER_REQUEST:
            unit_price = _amount(pricing.get("per_request_price"))
            cost = _amount(unit_price * units)
            snap = {"mode": MODE_PER_REQUEST, "tier": TIER_OFFICIAL,
                    "per_request_price": unit_price, "units": units,
                    "rate_multiplier": mult, "source": pricing.get("source"), **reference, **cache_meta}
            return cost, _amount(cost * mult), snap

        # token 模式
        total_ctx = in_tok + cache_write + cache_read
        threshold = pricing.get("long_threshold") or 0
        is_long = bool(threshold) and total_ctx > threshold
        tier = "context" if "context_min" in reference else TIER_LONG if is_long else TIER_OFFICIAL

        def pick(long_key, base_key):
            """逐项回落:长档生效且该项长档价已配置才用长档,否则用普通价。"""
            if is_long:
                lv = pricing.get(long_key)
                if lv is not None:
                    return _amount(lv)
            return _amount(pricing.get(base_key))

        in_p = pick("long_input_price", "input_price")
        out_p = pick("long_output_price", "output_price")
        cw_p = pick("long_cache_write_price", "cache_write_price")
        cr_p = pick("long_cache_read_price", "cache_read_price")

        cost = _amount((in_tok * in_p + out_tok * out_p + cache_write * cw_p
                        + write_12h * cw_p + cache_read * cr_p) / _MILLION)
        if cache_meta.get("cache_write_ttl_valid"):
            cache_meta.update(cache_write_30m_price=cw_p, cache_write_12h_price=_amount(2 * cw_p))
        snap = {
            "mode": MODE_TOKEN, "tier": tier, "total_ctx": total_ctx,
            "long_threshold": threshold,
            "input_price": in_p, "output_price": out_p,
            "cache_write_price": cw_p, "cache_read_price": cr_p,
            "rate_multiplier": mult, "source": pricing.get("source"), **reference, **cache_meta,
        }
        return cost, _amount(cost * mult), snap


def _amount(v):
    try:
        value = float(v) if v is not None else 0.0
    except (TypeError, ValueError, OverflowError) as exc:
        raise ValueError("无效的计费金额或倍率") from exc
    if isinstance(v, bool) or not math.isfinite(value) or value < 0:
        raise ValueError("计费金额和倍率必须是有限非负数")
    return value
