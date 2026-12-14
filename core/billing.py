#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
计费编排 —— 鉴权解析、限流预检、按策略计费结算。

三种计费策略(groups.billing_policy)平级可选:
  balance  余额扣费。按已知费用预占,结算走 credit(-actual_cost)
  quota    日/周/月用量限额(不扣钱)
  free     不计费,只限制并发

密钥级管控(api_keys 的 quota / allowed_models / allowed_ips)只能在分组基础上
「收紧」,不能扩权:模型必须同时过分组白名单与密钥白名单;额度是本密钥的累计
消费上限,钱仍从 users.balance 扣。用户自助创建的密钥因此无法给自己升级套餐。

用量(tokens)由 core.metering 归一(上游真实优先、tiktoken 估算兜底);
价格由 core.pricing 解析(手配定价 → 内置目录价 → LiteLLM → 免费);
钱的变动一律经 core.credit(幂等)。结算后 emit("usage.recorded")。

并发状态按用户计数,依赖单 worker。日/周/月额度从 usage_logs 实时聚合。
"""
import ipaddress
import json
import threading
import time

import config
from core import referrals, wallet
from core.hooks import emit
from core.user_db import personal_project

# 限流/计费错误码
LIMIT_CONCURRENCY = "CONCURRENCY_LIMIT_EXCEEDED"
LIMIT_DAILY = "DAILY_LIMIT_EXCEEDED"
LIMIT_WEEKLY = "WEEKLY_LIMIT_EXCEEDED"
LIMIT_MONTHLY = "MONTHLY_LIMIT_EXCEEDED"
INSUFFICIENT_BALANCE = "INSUFFICIENT_BALANCE"
KEY_QUOTA_EXHAUSTED = "KEY_QUOTA_EXHAUSTED"

POLICY_BALANCE = "balance"
POLICY_QUOTA = "quota"
POLICY_FREE = "free"

_DAY = 86400
_WEEK = 7 * 86400
_MONTH = 30 * 86400


class RateLimitError(Exception):
    """映射 429。"""

    def __init__(self, code, detail):
        super().__init__(detail)
        self.code = code
        self.detail = detail


class InsufficientBalanceError(Exception):
    """映射 402。"""

    def __init__(self, detail="insufficient balance", balance=0.0):
        super().__init__(detail)
        self.code = INSUFFICIENT_BALANCE
        self.detail = detail
        self.balance = balance


class KeyQuotaError(Exception):
    """密钥自身的消费上限用尽。也映射 402:语义同族(要加额度才能继续)。"""

    def __init__(self, used=0.0, quota=0.0):
        detail = f"key quota exhausted: {used:.6f}/{quota:.6f}"
        super().__init__(detail)
        self.code = KEY_QUOTA_EXHAUSTED
        self.detail = detail
        self.used = used
        self.quota = quota


class Billing:
    def __init__(self, user_db, cache_ttl=None, pricing=None):
        self.db = user_db
        self.cache_ttl = cache_ttl if cache_ttl is not None else config.AUTH_CACHE_TTL
        self.pricing = pricing
        self._cache = {}
        self._cache_epoch = 0
        self._cache_lock = threading.Lock()
        self._inflight = {}
        self._rpm = {}
        self._rpm_sweep = 0
        self._inflight_lock = threading.Lock()

    # ---- 鉴权解析 ----

    def resolve_user_by_key(self, key):
        """明文 key → (user, group)。禁用/过期/失效返回 None。带秒级缓存。

        密钥记录挂在 user["_api_key"] 上而不改返回元组:调用点很多,
        加第三个返回值会散落一片解包改动。"""
        from core import teams
        if key and key.startswith(teams.KEY_PREFIX):
            return teams.resolve(self.db, key)
        now = time.time()
        with self._cache_lock:
            epoch = self._cache_epoch
            hit = self._cache.get(key)
            if hit and hit[0] > now:
                return hit[1], hit[2]

        rec = self.db.get_api_key(key)
        if not rec or rec["status"] != "active":
            return None
        expires_at = rec.get("expires_at") or 0
        if expires_at and expires_at < now:
            return None
        user = self.db.get_user(rec["user_id"])
        if not user or user["status"] != "active":
            return None
        group = self.db.effective_group(user)
        user = dict(user, _api_key_id=rec["id"], _api_key=rec)
        # 缓存不得越过密钥到期时间
        ttl = self.cache_ttl
        if expires_at:
            ttl = min(ttl, max(0, expires_at - now))
        with self._cache_lock:
            # 读取用户/分组时若管理员刚清过缓存，不允许旧读把失效的权限重新写回来。
            if epoch == self._cache_epoch and ttl > 0:
                self._cache[key] = (now + ttl, user, group)
        return user, group

    def invalidate(self, key=None):
        with self._cache_lock:
            self._cache_epoch += 1
            if key:
                self._cache.pop(key, None)
            else:
                self._cache.clear()

    # ---- 模型白名单 ----

    @staticmethod
    def _match_patterns(patterns, model):
        """精确名与 '前缀*' 通配;'*' 全通。"""
        for p in patterns:
            if p == "*":
                return True
            if isinstance(p, str) and p.endswith("*"):
                if model.startswith(p[:-1]):
                    return True
            elif p == model:
                return True
        return False

    @classmethod
    def check_model_allowed(cls, group, model, key=None):
        """分组白名单(空列表=不允许) ∩ 密钥白名单(空列表=跟随分组)。

        两者语义故意不同:分组是管理员配的授权范围,没配就是没授权;
        密钥是用户自己配的收紧项,没配就是不额外收紧。"""
        if not group:
            return False
        patterns = group.get("supported_models") or []
        if not patterns or not cls._match_patterns(patterns, model):
            return False
        return cls.check_key_models(key, model)

    @classmethod
    def check_key_models(cls, key, model):
        """只看密钥级白名单。空/未配=不限制。"""
        allow = (key or {}).get("allowed_models") or []
        if not allow:
            return True
        return cls._match_patterns(allow, model)

    # ---- IP 白名单 ----

    @staticmethod
    def check_key_ip(key, client_ip):
        """密钥级 IP/CIDR 白名单。空=不限;配了却拿不到 IP 一律拒绝。"""
        allow = (key or {}).get("allowed_ips") or []
        if not allow:
            return True
        if not client_ip:
            return False
        try:
            ip = ipaddress.ip_address(str(client_ip).strip())
        except ValueError:
            return False
        for entry in allow:
            try:
                if ip in ipaddress.ip_network(str(entry).strip(), strict=False):
                    return True
            except ValueError:
                continue
        return False

    @staticmethod
    def policy_of(group):
        return (group or {}).get("billing_policy") or POLICY_FREE

    # ---- 请求前预检 ----

    def precheck(self, user, group):
        """密钥额度 → 按 billing_policy 分流。超限抛 RateLimitError,
        余额不足抛 InsufficientBalanceError,密钥额度用尽抛 KeyQuotaError。
        group 为 None 时只跳过分组额度检查,密钥额度仍然生效。"""
        from core.account_runtime import bind_group
        bind_group(group)
        self._check_key_quota(user)
        # 绑定套餐仍受模型、IP、并发及密钥额度约束，资金来源在预占事务中确定。
        if not group or user.get("_selected_subscription"):
            return
        uid = user["id"]

        policy = self.policy_of(group)
        if policy == POLICY_BALANCE:
            fresh = user if uid < 0 else self.db.get_user(uid) or user
            balance = fresh.get("balance") or 0.0
            if balance <= 0:
                raise InsufficientBalanceError(
                    f"balance {balance:.6f} is not enough", balance=balance)
        elif policy == POLICY_QUOTA:
            self._check_quota(uid, group)

    def acquire_concurrency(self, user, group):
        """占用一个用户并发名额,返回幂等释放函数。所有密钥与在线体验共用。

        不限额时也计数,让管理员调低上限后仍能正确识别正在执行的请求。
        调用方在完整响应结束(流式含断连后的排空与结算)后释放。
        """
        uid = user["id"]
        from collections import deque
        group_cap = (group or {}).get("concurrency_limit") or 0
        user_cap = user.get("signup_concurrency") or 0
        limit = min(group_cap, user_cap) if user_cap and group_cap else group_cap or user_cap
        rpm = user.get("signup_rpm") or 0
        with self._inflight_lock:
            active = self._inflight.get(uid, 0)
            if limit > 0 and active >= limit:
                raise RateLimitError(
                    LIMIT_CONCURRENCY, f"concurrent request limit {limit} exceeded")
            if rpm:
                now = time.monotonic()
                if now - self._rpm_sweep > 60:
                    self._rpm = {k: v for k, v in self._rpm.items() if v and v[-1] > now - 60}
                    self._rpm_sweep = now
                events = self._rpm.setdefault(uid, deque())
                while events and events[0] <= now - 60:
                    events.popleft()
                if len(events) >= rpm:
                    raise RateLimitError("RPM_LIMIT_EXCEEDED", f"request rate limit {rpm} exceeded")
                events.append(now)
            self._inflight[uid] = active + 1
        released = False

        def release():
            nonlocal released
            with self._inflight_lock:
                if released:
                    return
                released = True
                remaining = self._inflight[uid] - 1
                if remaining:
                    self._inflight[uid] = remaining
                else:
                    del self._inflight[uid]

        return release

    def _check_key_quota(self, user):
        """密钥自身的消费上限。网关另在预占事务中合并所有在途额度复查。

        没配上限的密钥(绝大多数)只读缓存快照就能判掉,不打库 —— 这是每个网关
        请求都走的热路径。配了上限才回库取实时 used_quota:缓存里的那份由
        touch_api_key 写入后不失效,会滞后一个 AUTH_CACHE_TTL,足够连续超额。
        改上限本身走 PATCH,那里会 invalidate,所以快照里的 quota 一定是新的。
        没有快照(直接调 precheck,如测试与非网关路径)时一律回库。"""
        kid = user.get("_api_key_id")
        if not kid:
            return
        cached = user.get("_api_key")
        if cached is not None and (cached.get("quota") or 0) <= 0:
            return
        rec = self.db.get_api_key_by_id(kid) or cached or {}
        quota = rec.get("quota") or 0
        if quota <= 0:
            return
        used = rec.get("used_quota") or 0
        if used >= quota:
            raise KeyQuotaError(used=used, quota=quota)

    def _check_quota(self, uid, group):
        unit = group.get("limit_unit") or "requests"
        now = int(time.time())
        windows = (("daily_limit", _DAY, LIMIT_DAILY),
                   ("weekly_limit", _WEEK, LIMIT_WEEKLY),
                   ("monthly_limit", _MONTH, LIMIT_MONTHLY))
        limits = [(key, now - span, code) for key, span, code in windows if (group.get(key) or 0) > 0]
        if not limits:
            return
        totals = self.db.group_usage_windows(uid, [start for _, start, _ in limits], unit)
        for (key, _, code), used in zip(limits, totals):
            if used >= group[key]:
                raise RateLimitError(code, f"{key} {group[key]} {unit} exceeded")

    # 兼容旧调用名
    check_rate_limit = precheck

    # ---- 结算 ----

    def record_usage(self, user, group, channel, model, adapter=None,
                     upstream_usage=None, request_messages=None, output_text=None,
                     stream=False, duration_ms=0, units=1,
                     request_id=None, end_reason=None, first_token_ms=None,
                      client_ip=None, upstream_account_id=None, account_multiplier=None, estimated_usage=None):
        """写 usage_logs 并按策略扣费。返回 usage_log 的 id(重复结算返回既有 id)。

          adapter          : 命中的 adapter(读 billing_mode 作计量提示)
          upstream_usage   : 上游 usage dict(官方反代/inceptionlabs 有)
          request_messages : 入站 OpenAI messages(估算 input)
          output_text      : 模型输出文本(估算 output)
          units            : per_request 模式的计费份数(图片张数等)
          request_id       : 幂等键来源。同一 request_id 重复结算只扣一次
          end_reason       : done | eof | client_gone | scanner_error | error
          first_token_ms   : 首字延迟(ms),流式争议时的复盘依据
          client_ip        : 按站点反代规则识别的客户端 IP

        有预占时按原报价结算，实际超出余额的部分记入欠费。
        """
        from core.adapter import BILL_ESTIMATE
        from core.metering import cache_tokens, cache_write_ttls, resolve_usage

        request_id = str(request_id).strip() if request_id is not None else None
        hold = wallet.lookup(self.db, user["id"], request_id)
        if hold:
            if hold["usage_id"] is not None:
                return hold["usage_id"]
            frozen = json.loads(hold["quote"])
            model = hold["model"]
            group = dict(group or {}, id=frozen["group_id"], billing_policy=hold["policy"],
                         rate_multiplier=frozen["multiplier"])
            user = dict(user, _api_key_id=hold["key_id"],
                        _price_quote=(model, frozen["group_id"], frozen["price"]))
        quote = user.get("_price_quote")
        if self.pricing and not (quote and quote[0] == model):
            model = self.pricing.canonical(model)

        mode_hint = getattr(adapter, "billing_mode", BILL_ESTIMATE) if adapter else BILL_ESTIMATE
        if callable(getattr(adapter, "billing_mode_for", None)):
            mode_hint = adapter.billing_mode_for(model)
        if getattr(adapter, "shared_key", False):
            # 用户控制的端点可自行填写 usage，钱包只采信本站对请求和输出的计量。
            upstream_usage = None
        in_tok, out_tok, source = resolve_usage(
            mode_hint, upstream_usage, request_messages, output_text, estimated_usage=estimated_usage)
        reported_read, reported_write = cache_tokens(upstream_usage)
        reported_ttls = cache_write_ttls(upstream_usage)
        cache_read, cache_write = reported_read or 0, reported_write or 0
        # 上游报的 prompt_tokens 是**总输入**(含缓存命中/写入的那部分):
        #   OpenAI 口径 prompt_tokens 含 cached;Anthropic 口径我们已在桥里
        #   拼成 input+cache_read+cache_write。
        # 而 compute() 会把 cache_read / cache_write 单独按缓存单价再算一遍 ——
        # 不把这两块从 in_tok 里扣掉,就等于**按输入价又收了一次缓存钱**。
        # 扣掉之后 total_ctx = in_tok + cache_write + cache_read 仍是真实总输入。
        if cache_read or cache_write:
            in_tok = max(0, int(in_tok) - cache_read - cache_write)

        mult = (group.get("rate_multiplier") if group else 1.0) or 1.0
        policy = self.policy_of(group)

        if self.pricing is not None:
            gid = (group or {}).get("id")
            priced = quote[2] if quote and quote[:2] == (model, gid) else self.pricing.resolve(model, gid)
            cost, actual_cost, snapshot = self.pricing.compute(
                priced, in_tok=in_tok, out_tok=out_tok,
                cache_read=cache_read, cache_write=cache_write,
                units=units, rate_multiplier=mult, cache_write_ttls=reported_ttls)
            if priced.get("id") is not None:
                snapshot["pricing_id"] = priced["id"]
                snapshot["model_pattern"] = priced.get("model_pattern")
            billing_mode = snapshot.get("mode", "free")
        else:
            cost = actual_cost = 0.0
            billing_mode = "free"
            snapshot = {"mode": "free", "tier": "official", "rate_multiplier": mult}

        # 上游失败保留用量日志，但不扣余额、密钥额度或产生消费返佣。
        # 主动断开只有实际产生输出才计费；旧调用没有 end_reason 时沿用成功结算。
        if (end_reason in {"eof", "scanner_error", "error", "idle_timeout", "first_output_timeout"}
                or (end_reason == "client_gone" and out_tok <= 0)):
            cost = actual_cost = 0.0

        # 保留实际参与计费的缓存读写量，日志无需再由 total_ctx 倒推。
        # 估算请求拿不到缓存明细，null 与上游明确的 0 分开。
        snapshot["cache_usage_version"] = 3
        snapshot["cache_read_tokens"] = reported_read
        snapshot["cache_write_tokens"] = reported_write
        if client_ip:
            try:
                snapshot["client_ip"] = str(ipaddress.ip_address(client_ip))
            except ValueError:
                pass  # 只保存有效 IP，代理头里的任意文本不能进入日志/CSV。
        if group:
            snapshot.update(group_id=group.get("id"), group_name=group.get("name"))
        snapshot["policy"] = policy
        if hold and frozen.get("subscription"):
            snapshot["subscription"] = frozen["subscription"]
        if user["id"] < 0:
            if not hold or not frozen.get("enterprise"):
                raise wallet.Conflict("企业调用缺少项目预占")
            snapshot.update(frozen["enterprise"])
        elif hold and frozen.get("team"):
            snapshot.update(frozen["team"])
        else:
            snapshot["project_id"] = personal_project(user["id"])["id"]
        if source == "estimate" and estimated_usage and estimated_usage.get("image_token_estimate"):
            snapshot["image_token_estimate"] = estimated_usage["image_token_estimate"]
        if request_id:
            snapshot["request_id"] = request_id
        if end_reason:
            snapshot["end_reason"] = end_reason
        if first_token_ms is not None:
            snapshot["frt_ms"] = first_token_ms

        from core.account_runtime import attribution, request_context
        attempts = request_context().pop("attempts", None)
        if attempts:
            snapshot["attempts"] = attempts
        account = attribution(channel)
        if upstream_account_id is None and account:
            upstream_account_id = account["id"]
        if account_multiplier is None:
            account_multiplier = account["rate_multiplier"] if account else 1

        usage = dict(
            user_id=user["id"], api_key_id=user.get("_api_key_id"), channel=channel, model=model,
            input_tokens=in_tok, output_tokens=out_tok, cost=cost, actual_cost=actual_cost,
            billing_mode=billing_mode, pricing_snapshot=snapshot, stream=stream,
            duration_ms=duration_ms, token_source=source, upstream_account_id=upstream_account_id,
            account_cost=cost * account_multiplier if upstream_account_id is not None else None)
        if hold:
            wallet.stage(self.db, hold["id"], usage)
        return self._commit_usage(user, group, usage, hold["id"] if hold else None)

    def retry_settlement(self, ident, actor):
        row = self.db._conn().execute(
            "SELECT user_id,quote,state,usage_id FROM wallet_holds WHERE id=?", (ident,)).fetchone()
        if not row or row["state"] not in ("pending", "settled"):
            raise wallet.Conflict("该请求没有可恢复的结算记录")
        if row["usage_id"]:
            return row["usage_id"]
        if row["user_id"] < 0:
            from core import organizations
            user = organizations.principal(self.db._conn(), -row["user_id"])
        else:
            user = self.db.get_user(row["user_id"])
        group = self.db.get_group(json.loads(row["quote"])["group_id"])
        return self._commit_usage(user, group, None, ident, actor)

    def _commit_usage(self, user, group, usage, hold_id, actor=None):
        log_id, effects = self.db.gateway_write(self._write_usage, user, usage, hold_id, actor)
        if effects is None:
            return log_id  # 幂等重放不能重复通知
        debit, reward, expire_gift, event = effects
        if debit or reward:
            from core.credit import publish_balance_change
            for entry in (debit, reward):
                if entry:
                    publish_balance_change(entry)
        emit("usage.recorded", log_id=log_id, user=user, group=group, **event)
        if expire_gift:
            wallet.expire(self.db, user["id"])
        return log_id

    def _write_usage(self, conn, user, usage, hold_id, actor):
        """在传入的写事务内查重、记用量、更新余额和密钥额度，只返回提交后需要发布的事实。"""
        uid = user["id"]
        debit = hold = reward = None
        if hold_id:
            hold = conn.execute("SELECT * FROM wallet_holds WHERE id=? AND user_id=?",
                                (hold_id, uid)).fetchone()
            if hold["usage_id"] is not None:
                return hold["usage_id"], None
            if hold["state"] != "pending":
                raise wallet.Conflict("缺少待结算计量")
            usage = json.loads(hold["payload"])
        snapshot, kid = usage["pricing_snapshot"], usage["api_key_id"]
        request_id, end_reason = snapshot.get("request_id"), snapshot.get("end_reason")
        model, channel = usage["model"], usage["channel"]
        cost, actual_cost = usage["cost"], usage["actual_cost"]
        charged = snapshot["policy"] == POLICY_BALANCE and actual_cost > 0
        if request_id:
            existing = self.db.settled_usage_id(conn, uid, request_id)
            if existing is not None:
                return existing, None

        if charged and request_id:
            # 老扣款键没有用户前缀，不能让另一用户的同号请求免单。
            if conn.execute("SELECT 1 FROM credit_ledger WHERE idem_key=? AND user_id=? "
                            "AND reason='usage'", (f"usage:{request_id}", uid)).fetchone():
                raise RuntimeError("legacy usage debit exists without its matching log")
            snapshot["ledger_key"] = f"usage-v2:{uid}:{request_id}"

        gift = wallet.spend_grants(conn, hold, actual_cost) if charged and hold else 0.0
        log_id = self.db.add_usage(**usage, transaction=conn)
        # 与扣款共用同一读写事务确定分成规则。仅提供给提交后事件，不改变用户定价快照。
        event_snapshot = snapshot
        if user.get("inviter_id") and actual_cost > 0 and snapshot["policy"] != "subscription":
            rule = referrals.consumption_rule(conn, user["inviter_id"])
            event_snapshot = dict(snapshot, referral_consumption={
                key: rule[key] for key in ("enabled", "percent", "revision", "personal_revision") if key in rule})
        if charged:
            from core.credit import REASON_USAGE, credit
            idem = snapshot.get("ledger_key") or f"usage:log:{log_id}"
            debit, created = credit(
                uid, -actual_cost, REASON_USAGE, idem,
                meta={"model": model, "channel": channel, "log_id": log_id,
                      "request_id": request_id, "end_reason": end_reason},
                transaction=conn)
            if not created:
                raise RuntimeError("usage debit already exists without its matching log")
        if end_reason in (None,"done") and user.get("inviter_id"):
            reward = referrals.award(self.db,conn,uid,log_id,int(time.time()))
        if kid and uid < 0:
            conn.execute("UPDATE org_keys SET last_used_at=?,used_quota=used_quota+? WHERE id=? AND org_id=?",
                         (int(time.time()), actual_cost, -kid, -uid))
        elif kid:
            self.db.touch_api_key(kid, spent=actual_cost, transaction=conn)
        if hold:
            if "subscription" in snapshot:
                conn.execute("UPDATE subscription_usage SET charge=? WHERE hold_id=?", (actual_cost,hold_id))
            wallet.finish(conn, hold, log_id, actual_cost if charged else 0.0, gift, actor)
            if charged and snapshot.get("member_id") and snapshot.get("team_id"):
                conn.execute("UPDATE team_members SET spent=spent+? WHERE id=? AND team_id=?",
                             (actual_cost,snapshot["member_id"],snapshot["team_id"]))

        event = dict(model=model, channel=channel, cost=cost, actual_cost=actual_cost,
                     input_tokens=usage["input_tokens"], output_tokens=usage["output_tokens"],
                     snapshot=event_snapshot, request_id=request_id, end_reason=end_reason)
        return log_id, (debit, reward, bool(hold and hold["gift_reserved"]), event)


def _cache_tokens(usage):
    """Numeric compatibility entry; snapshots retain omitted fields as None."""
    from core.metering import cache_tokens
    read, write = cache_tokens(usage)
    return read or 0, write or 0
