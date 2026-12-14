"""按请求冻结分辨率、思考等级和时段，按实测输入选取上下文区间。"""
import re
import time
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

Amount = Annotated[float, Field(ge=0, le=10**9, allow_inf_nan=False)]
Factor = Annotated[float, Field(ge=0, le=1000, allow_inf_nan=False)]
Clock = Annotated[str, Field(pattern=r"^(?:[01]\d|2[0-3]):[0-5]\d$")]
Resolution = Literal["1K", "2K", "4K"]
Effort = Literal["none", "minimal", "low", "medium", "high", "xhigh", "max"]


class StrictRule(BaseModel):
    model_config = ConfigDict(extra="forbid")


class Tier(StrictRule):
    minimum: int = Field(ge=0, le=2**53-1)
    maximum: int | None = Field(None, ge=0, le=2**53-1)
    input_price: Amount
    output_price: Amount
    cache_read_price: Amount | None = None
    cache_write_price: Amount | None = None


class Window(StrictRule):
    start: Clock
    end: Clock
    multiplier: Factor


class Rules(StrictRule):
    image: dict[Resolution, Amount] = {}
    tiers: list[Tier] = Field(default_factory=list, max_length=32)
    effort: dict[Effort, Factor] = {}
    windows: list[Window] = Field(default_factory=list, max_length=48)

    @model_validator(mode="after")
    def distinct(self):
        self.tiers.sort(key=lambda row: row.minimum)
        last = -1
        for tier in self.tiers:
            high = tier.maximum if tier.maximum is not None else float("inf")
            if tier.minimum <= last or high < tier.minimum:
                raise ValueError("上下文区间不能重叠，上下限均包含在内")
            last = high
        spans = []
        for row in self.windows:
            if row.start == row.end:
                raise ValueError("时段起止不能相同")
            spans.extend(parts(row.start, row.end))
        spans.sort()
        if any(right[0] < left[1] for left, right in zip(spans, spans[1:])):
            raise ValueError("倍率时段不能重叠")
        return self


def parts(start, end):
    if start > end:
        return [(start, "24:00"), ("00:00", end)] if end != "00:00" else [(start, "24:00")]
    return [(start, end)]


def image_class(size):
    if not isinstance(size, str):
        return None
    if size.upper() in ("1K", "2K", "4K"):
        return size.upper()
    match = re.fullmatch(r"([1-9]\d{1,4})[xX×]([1-9]\d{1,4})", size)
    if match:
        edge = min(map(int, match.groups()))
        return "1K" if edge <= 1024 else "2K" if edge <= 2048 else "4K"
    return None


def freeze(price, body, now, endpoint=None, *, clock=None, media_kind=None):
    """只保留计价维度，不将用户正文或任意参数写入报价，不改共享缓存。"""
    if price is None:
        return None
    body = body if isinstance(body, dict) else {}
    reasoning = body.get("reasoning")
    effort = body.get("reasoning_effort") or (reasoning.get("effort") if isinstance(reasoning, dict) else None)
    rules = price.get("price_rules") or {}
    fields = {}
    if endpoint:
        fields["endpoint"] = endpoint
    if effort in ("none", "minimal", "low", "medium", "high", "xhigh", "max"):
        fields["reasoning_effort"] = effort
        if price.get("billing_mode") == "token" and effort in rules.get("effort", {}):
            fields["effort_multiplier"] = rules["effort"][effort]
    image = media_kind == "image" or (endpoint and "images/" in endpoint)
    if price.get("billing_mode") == "per_request" and (not endpoint or image):
        resolution = image_class(body.get("size") or ("1024x1024" if image else None))
        if resolution:
            fields["resolution"] = resolution
    if rules.get("windows"):
        stamp = clock or time.strftime("%H:%M", time.gmtime(now + 8*3600))
        for row in rules["windows"]:
            if any(a <= stamp < b for a, b in parts(row["start"], row["end"])):
                fields.update(time_multiplier=row["multiplier"], time_window=row["start"]+"–"+row["end"])
                break
    return dict(price, _dimensions=fields)


def apply(price, context, size, effort, clock):
    rules = price.get("price_rules") or {}
    dims = price.get("_dimensions")
    if dims is None:
        dims = freeze(price, {"size": size, "reasoning_effort": effort}, time.time(), clock=clock)["_dimensions"]
    if price.get("billing_mode") == "per_request":
        value = rules.get("image", {}).get(dims.get("resolution"))
        if value is not None:
            price = dict(price, per_request_price=value)
            dims = dict(dims, image_price=value)
    elif rules.get("tiers"):
        price = dict(price, long_threshold=0)
        for tier in rules["tiers"]:
            if tier["minimum"] <= context and (tier.get("maximum") is None or context <= tier["maximum"]):
                price.update({k: v for k, v in tier.items() if k.endswith("_price") and v is not None})
                dims = dict(dims, context_min=tier["minimum"], context_max=tier.get("maximum"))
                break
    return price, dims, dims.get("effort_multiplier", 1) * dims.get("time_multiplier", 1)
