#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
用户接入层存储 —— users / api_keys / groups / usage_logs / email_verifications。

与号池库(core/db.py 的 accounts 表)共用同一个 SQLite 文件,但表相互独立。
分组套餐模式(subscription 型):用户属于某 group,group 决定可用模型白名单、
倍率、日/周/月用量上限、每用户并发。余额策略按预占和实耗结算，配额与免费策略只计量。
"""
import json
import sqlite3
import time
from contextlib import nullcontext

from core import auth, cases, organizations, enterprise_trade, site_release, checkout, incidents, referrals, refundable, subscriptions, teams, wallet, workforce
from core import usage_reports, verification
from core.db import ThreadConns
from core.usage_reports import USAGE_REQUEST_SQL, USAGE_SNAPSHOT_SQL

# 用户状态
US_ACTIVE = "active"
US_DISABLED = "disabled"

# API key 状态
KS_ACTIVE = "active"
KS_DISABLED = "disabled"


def personal_project(user_id):
    """个人空间随账号存在。旧 Key 按持有人解析，旧日志不反推归属。"""
    return {"id": f"personal-{user_id}", "name": "默认项目",
            "workspace": "个人空间", "owner_id": user_id}


SCHEMA = workforce.SCHEMA + incidents.SCHEMA + wallet.SCHEMA + subscriptions.SCHEMA + """
CREATE TABLE IF NOT EXISTS groups (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    name              TEXT NOT NULL UNIQUE,
    rate_multiplier   REAL DEFAULT 1.0,
    supported_models  TEXT,            -- JSON: ["kg-*","xxx-yyy",...] 支持前缀通配
    billing_policy    TEXT DEFAULT 'free',  -- balance | quota | free
    concurrency_limit INTEGER DEFAULT 0,   -- 每用户同时处理的请求上限,0=不限
    daily_limit       INTEGER DEFAULT 0,   -- 日用量上限(单位 limit_unit),0=不限
    weekly_limit      INTEGER DEFAULT 0,
    monthly_limit     INTEGER DEFAULT 0,
    limit_unit        TEXT DEFAULT 'requests',  -- requests | tokens
    is_default        INTEGER DEFAULT 0,
    status            TEXT DEFAULT 'active',
    -- 订阅套餐(时长卡)。listed=0 的分组只是管理员分配用的内部档位,
    -- 不出现在用户端可购列表里;duration_hours=0 表示不限时(买了永久有效)。
    listed            INTEGER DEFAULT 0,   -- 是否上架售卖
    price             REAL DEFAULT 0,      -- 售价(美元)
    duration_hours    INTEGER DEFAULT 0,   -- 有效时长(小时):1=小时卡 24=天卡 720=月卡
    notes             TEXT,                -- 卖点文案,展示在用户端套餐卡上
    created_at        INTEGER
);

CREATE TABLE IF NOT EXISTS users (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    email             TEXT NOT NULL UNIQUE,
    password_hash     TEXT NOT NULL,     -- pbkdf2 格式串
    role              TEXT DEFAULT 'user',   -- user | admin
    status            TEXT DEFAULT 'active',
    group_id          INTEGER,               -- 当前套餐组
    balance           REAL DEFAULT 0,        -- 账面余额(美元),credit_ledger 的投影
    total_spent       REAL DEFAULT 0,        -- 累计消费(美元)
    email_verified_at INTEGER DEFAULT 0,
    display_name      TEXT,                  -- 昵称,空则回落邮箱前缀
    avatar            TEXT,                  -- data URI,上限 20KB(前端压,后端硬校验)
    inviter_id        INTEGER,               -- 邀请人(一次性终身绑定)
    aff_code          TEXT NOT NULL UNIQUE,  -- 专属永久返佣码,不作为邀请制通行证
    -- 当前订阅。为空 = 没买套餐,走 group_id(默认分组)按量计费。
    -- 到期不靠定时任务改库,读的时候判断(见 effective_group_id):定时任务
    -- 漏跑一次,用户就白用过期套餐,而且漏跑本身没人会发现。
    plan_group_id     INTEGER,               -- 订阅的套餐组
    plan_expires_at   INTEGER DEFAULT 0,     -- 到期 unix 秒,0=不限时
    created_at        INTEGER,
    FOREIGN KEY(group_id) REFERENCES groups(id),
    FOREIGN KEY(inviter_id) REFERENCES users(id)
);

CREATE TABLE IF NOT EXISTS api_keys (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL,
    key           TEXT NOT NULL UNIQUE,   -- sk- 前缀明文
    name          TEXT,
    status        TEXT DEFAULT 'active',
    expires_at    INTEGER DEFAULT 0,      -- 0=永不过期
    last_used_at  INTEGER DEFAULT 0,
    quota         REAL DEFAULT 0,         -- 本密钥累计消费上限(美元),0=不限
    used_quota    REAL DEFAULT 0,         -- 已消费(结算时累加,只增不减)
    allowed_models TEXT,                  -- JSON:密钥级模型白名单,空=跟随分组
    allowed_ips   TEXT,                   -- JSON:IP/CIDR 白名单,空=不限
    created_at    INTEGER,
    FOREIGN KEY(user_id) REFERENCES users(id)
);
CREATE INDEX IF NOT EXISTS idx_apikey_user ON api_keys(user_id);

CREATE TABLE IF NOT EXISTS usage_logs (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id          INTEGER NOT NULL,
    api_key_id       INTEGER,
    channel          TEXT,
    model            TEXT,
    input_tokens     INTEGER DEFAULT 0,
    output_tokens    INTEGER DEFAULT 0,
    cost             REAL DEFAULT 0,            -- 原价(未乘倍率)
    actual_cost      REAL DEFAULT 0,            -- 实扣(乘倍率后)
    billing_mode     TEXT DEFAULT 'free',       -- token | per_request | free
    pricing_snapshot TEXT,                      -- JSON:冻结当次单价/档位/倍率,供改价后复算
    token_source     TEXT DEFAULT 'estimate',   -- upstream | estimate | per_request
    stream           INTEGER DEFAULT 0,
    duration_ms      INTEGER DEFAULT 0,
    created_at       INTEGER
);
CREATE INDEX IF NOT EXISTS idx_usage_user_time ON usage_logs(user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_usage_time ON usage_logs(created_at);
CREATE INDEX IF NOT EXISTS idx_usage_key_time ON usage_logs(api_key_id, created_at);

CREATE TABLE IF NOT EXISTS email_verifications (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL,
    email        TEXT NOT NULL,
    code         TEXT NOT NULL,
    expires_at   INTEGER,
    verified_at  INTEGER DEFAULT 0,
    created_at   INTEGER
);
CREATE INDEX IF NOT EXISTS idx_emailverif_user ON email_verifications(user_id);

-- 注册前的邮箱所有权证明；仅保留最新验证码的加盐哈希，不创建待验证用户。
CREATE TABLE IF NOT EXISTS registration_codes (
    email       TEXT PRIMARY KEY,
    code_hash   TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    sent        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS registration_sms (
    phone_hash  TEXT PRIMARY KEY,
    proof       TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    sent        INTEGER NOT NULL DEFAULT 0
);

-- 找回密码的一次性令牌。只存 SHA-256:库泄露时拿不到能直接用的链接。
-- 用掉(used_at)或过期(expires_at)都作废;同一用户新发一张时旧的一并作废。
CREATE TABLE IF NOT EXISTS password_resets (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL,
    token_hash  TEXT NOT NULL UNIQUE,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER DEFAULT 0,
    created_at  INTEGER NOT NULL,
    FOREIGN KEY(user_id) REFERENCES users(id)
);
CREATE INDEX IF NOT EXISTS idx_pwreset_user ON password_resets(user_id);

CREATE TABLE IF NOT EXISTS settings (
    key    TEXT PRIMARY KEY,
    value  TEXT
);

-- 公告已读状态。公告正文存 settings 的 announcements 列表(个位数量级,不值得建表),
-- 但「谁读过哪条」是按用户增长的,且必须跨设备一致,所以单独落表。
-- 存 read_at 而不是布尔值:公告被编辑后 updated_at 会大于 read_at,自动重新算未读。
CREATE TABLE IF NOT EXISTS announcement_reads (
    announcement_id TEXT NOT NULL,
    user_id         INTEGER NOT NULL,
    read_at         INTEGER NOT NULL,
    PRIMARY KEY (announcement_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_annread_user ON announcement_reads(user_id);

-- 余额变动的唯一入口。充值/兑码/返佣/调额/消费扣费全部写这里,
-- users.balance 只是它的投影。idem_key 唯一索引保证幂等。
CREATE TABLE IF NOT EXISTS credit_ledger (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL,
    amount        REAL NOT NULL,          -- 正=入账,负=扣费
    reason        TEXT NOT NULL,          -- recharge|redeem|affiliate|admin|usage|...
    idem_key      TEXT NOT NULL UNIQUE,   -- 幂等键,重复写入静默返回既有记录
    meta          TEXT,                   -- JSON 附加信息(订单号/来源用户等)
    balance_after REAL,
    created_at    INTEGER
);
CREATE INDEX IF NOT EXISTS idx_ledger_user_time ON credit_ledger(user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_ledger_reason ON credit_ledger(reason);

CREATE TABLE IF NOT EXISTS redeem_codes (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    code        TEXT NOT NULL UNIQUE,
    -- balance=余额兑换码;invitation=注册邀请码(不入账,面额恒 0,只在注册时消耗)
    type        TEXT DEFAULT 'balance',
    value       REAL NOT NULL,            -- 允许负数(扣款/纠错)
    status      TEXT DEFAULT 'unused',    -- unused | used | disabled
    used_by     INTEGER,
    used_at     INTEGER,
    expires_at  INTEGER DEFAULT 0,        -- 0=永不过期
    notes       TEXT,
    created_at  INTEGER
);
CREATE INDEX IF NOT EXISTS idx_code_status ON redeem_codes(status);

CREATE TABLE IF NOT EXISTS orders (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id          INTEGER NOT NULL,
    out_trade_no     TEXT NOT NULL UNIQUE,  -- 商户单号
    amount           REAL NOT NULL,         -- 应到账(美元)
    pay_amount       REAL,                  -- 实付
    -- 下单那一刻算出的应收人民币。冻在这里而不是回调时按汇率反算:汇率是可变配置,
    -- 乘一次再除回去,中途改一次两边就永久对不上,金额校验也就不可能成立。
    pay_amount_cny   REAL,
    pay_amount_mao   INTEGER,
    pay_merchant_id  TEXT,
    provider         TEXT NOT NULL,
    payment_trade_no TEXT,                  -- 三方单号
    status           TEXT DEFAULT 'pending', -- pending|paid|recharging|completed|expired|failed
    recharge_code    TEXT,                  -- 到账用的内部兑换码
    lease_version    INTEGER DEFAULT 0,     -- 幂等租约版本号(乐观锁)
    expires_at       INTEGER,
    paid_at          INTEGER,
    completed_at     INTEGER,
    created_at       INTEGER
);
CREATE INDEX IF NOT EXISTS idx_order_user ON orders(user_id);
CREATE INDEX IF NOT EXISTS idx_order_status ON orders(status);

-- 数据渠道:管理台建的 OpenAI 兼容上游。代码渠道(adapters/*.py)不在这张表里,
-- 两者在 core/adapter 注册表里平级;name 同时也是 accounts.channel。
CREATE TABLE IF NOT EXISTS channels (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    type        TEXT NOT NULL DEFAULT 'openai',   -- openai / image / video / speech / 反代插件 ID
    base_url    TEXT NOT NULL,                    -- 如 https://api.example.com/v1
    chat_path   TEXT DEFAULT '/chat/completions',
    video_specs TEXT,                             -- 可选的分辨率与秒数组合
    models      TEXT,                             -- JSON 数组:对外模型名
    model_map   TEXT,                             -- JSON 对象:对外名 → 上游名
    headers     TEXT,                             -- JSON 对象:额外请求头
    timeout     INTEGER DEFAULT 0,                -- 秒,0 = 用 BITAPI_TIMEOUT
    key_concurrency INTEGER DEFAULT 0,            -- 每个号同时处理的请求上限,0=不限
    shared_key INTEGER NOT NULL DEFAULT 0,         -- 用户自建的共享 Key 渠道
    notes       TEXT,
    created_at  INTEGER,
    updated_at  INTEGER
);

-- 结对单价定价表。价格单位:token 类为「美元/1M token」,per_request 为「美元/次」。
-- long_* 为长上下文阶梯(整次跳档):total_ctx > long_threshold 时该项换用长档单价。
-- 模型以最后一次发布的完整配置为准，定价仍以 model_pricing 为准。
CREATE TABLE IF NOT EXISTS catalog_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    actor_id INTEGER NOT NULL,
    before_json TEXT,
    after_json TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_catalog_target ON catalog_changes(kind, target, id);

CREATE TABLE IF NOT EXISTS model_pricing (
    id                     INTEGER PRIMARY KEY AUTOINCREMENT,
    model_pattern          TEXT NOT NULL,          -- 精确名或 'prefix*'
    group_id               INTEGER,                -- NULL=全局
    billing_mode           TEXT DEFAULT 'token',   -- token | per_request | free
    input_price            REAL DEFAULT 0,
    output_price           REAL DEFAULT 0,
    cache_read_price       REAL DEFAULT 0,
    cache_write_price      REAL DEFAULT 0,
    per_request_price      REAL DEFAULT 0,
    long_threshold         INTEGER DEFAULT 0,      -- 0/NULL=不启用阶梯
    long_input_price       REAL,
    long_output_price      REAL,
    long_cache_read_price  REAL,
    long_cache_write_price REAL,
    notes                  TEXT,
    updated_at             INTEGER
);
-- 用表达式索引而非 UNIQUE(model_pattern, group_id):SQLite 把 NULL 视为互不相同,
-- 全局定价(group_id IS NULL)会因此插入重复行,使 upsert 退化为 insert。
CREATE UNIQUE INDEX IF NOT EXISTS ux_pricing_pattern_group
    ON model_pricing(model_pattern, IFNULL(group_id, -1));
CREATE INDEX IF NOT EXISTS idx_pricing_group ON model_pricing(group_id);

-- 模型状态(小时级巡检,追加式历史):每次检测一行,保留 7 天。
-- ok 1=实测通过 0=实测失败 -1=号池空(没法测,对用户=暂不可用);
-- ttft_ms 首字延迟(流式探测才有);error 存上游原话(截断)。
-- 界面状态条 = 最近 7 天按天聚合(红/绿/黄),最新状态 = 每键最新一行。
CREATE TABLE IF NOT EXISTS model_status (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    channel     TEXT NOT NULL,
    model       TEXT NOT NULL,
    ok          INTEGER NOT NULL,
    latency_ms  INTEGER DEFAULT 0,
    ttft_ms     INTEGER,
    error       TEXT,
    checked_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_model_status_key_time
    ON model_status(channel, model, checked_at);
CREATE TABLE IF NOT EXISTS signup_limits(
    user_id INTEGER PRIMARY KEY, concurrent INTEGER NOT NULL, rpm INTEGER NOT NULL);
""" + checkout.SCHEMA + referrals.SCHEMA + cases.SCHEMA + refundable.SCHEMA + site_release.SCHEMA + organizations.SCHEMA + enterprise_trade.SCHEMA + teams.SCHEMA

_JSON_COLS = {"price_rules", "supported_models", "meta", "pricing_snapshot",
              "allowed_models", "allowed_ips", "models", "model_map", "headers", "video_specs"}


class RegistrationInviteError(RuntimeError):
    pass


class RegistrationEmailConflict(RuntimeError):
    pass


class RegistrationCodeError(ValueError):
    pass


class RegistrationCodeCooldown(ValueError):
    def __init__(self, retry_after):
        self.retry_after = retry_after
        super().__init__(f"请 {retry_after} 秒后再发送验证码")


class UserDB:
    def __init__(self, path):
        self.path = path
        # 连接的开与关都交给 ThreadConns —— 短命线程漏 fd 那条见 core/db.py 的说明
        self._conns = ThreadConns(path, (
            "PRAGMA journal_mode=WAL",
            "PRAGMA busy_timeout=5000",
            "PRAGMA foreign_keys=ON",
        ))
        with self._conn() as c:
            c.executescript(SCHEMA)
            self._migrate(c)

    def _migrate(self, c):
        """轻量列迁移:老库补新增列(SQLite 无 IF NOT EXISTS for ADD COLUMN)。"""
        def cols(table):
            return {r["name"] for r in c.execute(f"PRAGMA table_info({table})")}

        if "price_rules" not in cols("model_pricing"):
            c.execute("ALTER TABLE model_pricing ADD COLUMN price_rules TEXT NOT NULL DEFAULT '{}'")
        if "attempts" not in cols("email_verifications"):
            c.execute("ALTER TABLE email_verifications ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0")
        c.execute("""CREATE TABLE IF NOT EXISTS admin_audit (
            id INTEGER PRIMARY KEY, at INTEGER NOT NULL, actor TEXT NOT NULL,
            action TEXT NOT NULL, target TEXT, before_state TEXT, after_state TEXT,
            changes TEXT, ip TEXT, status INTEGER NOT NULL DEFAULT 0)""")

        if "login_network" not in cols("personal_sessions"):
            c.execute("ALTER TABLE personal_sessions ADD COLUMN login_network TEXT")
        c.execute("CREATE INDEX IF NOT EXISTS ix_users_inviter ON users(inviter_id)")
        audit_cols = cols("admin_audit")
        for column in ("actor_email", "actor_role", "auth_type", "request_id", "user_agent", "duration_ms", "event"):
            if column not in audit_cols:
                kind = "INTEGER" if column == "duration_ms" else "TEXT"
                c.execute(f"ALTER TABLE admin_audit ADD COLUMN {column} {kind}")
        c.execute("CREATE INDEX IF NOT EXISTS idx_audit_at ON admin_audit(at)")

        # model_status 旧版是 (channel,model) 主键的"只存最新"表,还带 probe 列;
        # 改成追加式历史表。该表数据由小时巡检可再生,直接重建(SCHEMA 全是
        # IF NOT EXISTS,重跑只会补回这一张)。
        ms_cols = cols("model_status")
        if ms_cols and ("probe" in ms_cols or "id" not in ms_cols):
            c.execute("DROP TABLE model_status")
            c.executescript(SCHEMA)

        # 现有分组数值直接改为并发含义,保留分组与订阅引用。重复启动不重复迁移。
        if "rpm_limit" in cols("groups"):
            c.execute("ALTER TABLE groups RENAME COLUMN rpm_limit TO concurrency_limit")

        # 数据渠道的「每号并发」:老库没有这一列,0 = 沿用原来不限并发的口径。
        if "key_concurrency" not in cols("channels"):
            c.execute("ALTER TABLE channels ADD COLUMN key_concurrency INTEGER DEFAULT 0")
        if "video_specs" not in cols("channels"):
            c.execute("ALTER TABLE channels ADD COLUMN video_specs TEXT")
        if "shared_key" not in cols("channels"):
            c.execute("ALTER TABLE channels ADD COLUMN shared_key INTEGER NOT NULL DEFAULT 0")

        old_flows = cols("community_auth_flows")
        if old_flows and "community_level" not in old_flows:
            c.execute("ALTER TABLE community_auth_flows ADD COLUMN community_level INTEGER")
        if old_flows and "referral_code" not in old_flows:
            c.execute("ALTER TABLE community_auth_flows ADD COLUMN referral_code TEXT")

        added = cols("usage_logs")
        for name, ddl in (
                ("token_source", "TEXT DEFAULT 'estimate'"),
                ("actual_cost", "REAL DEFAULT 0"),
                ("billing_mode", "TEXT DEFAULT 'free'"),
                ("pricing_snapshot", "TEXT"),
                ("upstream_account_id", "INTEGER"),
                ("account_cost", "REAL")):
            if name not in added:
                c.execute(f"ALTER TABLE usage_logs ADD COLUMN {name} {ddl}")
        c.execute("CREATE INDEX IF NOT EXISTS idx_usage_request_user "
                  f"ON usage_logs(({USAGE_REQUEST_SQL}), user_id)")
        c.execute("CREATE INDEX IF NOT EXISTS idx_usage_account_time ON usage_logs(upstream_account_id, created_at)")
        c.execute("INSERT OR IGNORE INTO settings(key,value) VALUES('pool_usage_tracking_since',?)",
                  (json.dumps(int(time.time())),))

        ucols = cols("users")
        for name, ddl in (("balance", "REAL DEFAULT 0"),
                          ("total_spent", "REAL DEFAULT 0"),
                          ("display_name", "TEXT"),
                          ("avatar", "TEXT"),
                          # 改密时间:早于它签发的 JWT 一律作废。找回密码的意义之一
                          # 就是把偷走会话的人踢出去,不作废旧会话等于没改。
                          ("password_changed_at", "INTEGER DEFAULT 0"),
                          # TOTP:secret 非空 = 已开启;pending 是扫了码还没验证的候选;
                          # last_step 防同一个码 30 秒内重放
                          ("totp_secret", "TEXT"),
                          ("totp_pending", "TEXT"),
                          ("totp_last_step", "INTEGER DEFAULT 0")):
            if name not in ucols:
                c.execute(f"ALTER TABLE users ADD COLUMN {name} {ddl}")

        # 密钥级管控:默认值让老密钥行为不变(额度不限、模型跟随分组、IP 不限)
        kcols = cols("api_keys")
        for name, ddl in (("expires_at", "INTEGER DEFAULT 0"),
                          ("quota", "REAL DEFAULT 0"),
                          ("used_quota", "REAL DEFAULT 0"),
                          ("allowed_models", "TEXT"),
                          ("allowed_ips", "TEXT")):
            if name not in kcols:
                c.execute(f"ALTER TABLE api_keys ADD COLUMN {name} {ddl}")

        if "billing_policy" not in cols("groups"):
            c.execute("ALTER TABLE groups ADD COLUMN billing_policy TEXT DEFAULT 'free'")

        # 订阅套餐(时长卡)。默认值让所有老分组保持「不上架、不售卖」——
        # listed=0 的分组只能由管理员分配,不会出现在用户端的可购列表里,
        # 所以加这几列不会让现有分组突然变成商品。
        gcols = cols("groups")
        for name, ddl in (("listed", "INTEGER DEFAULT 0"),
                          ("price", "REAL DEFAULT 0"),
                          ("duration_hours", "INTEGER DEFAULT 0"),
                          ("notes", "TEXT")):
            if name not in gcols:
                c.execute(f"ALTER TABLE groups ADD COLUMN {name} {ddl}")

        # 用户当前订阅。plan_group_id 为空 = 没买套餐 = 走默认分组按量计费。
        # 到期不靠定时任务改库,而是在读的时候判断(见 effective_group_id):
        # 定时任务一旦漏跑,用户就会白用过期套餐,而且漏跑这件事没人会发现。
        for name, ddl in (("plan_group_id", "INTEGER"),
                          ("plan_expires_at", "INTEGER DEFAULT 0")):
            if name not in ucols:
                c.execute(f"ALTER TABLE users ADD COLUMN {name} {ddl}")

        # 应收人民币冻结列。老库的在途订单没有这个值,回调时按「没冻结就跳过金额比对」
        # 处理(见 core/orders.py),不能拿 NULL 当 0 去比,否则老单全被判少付。
        if "pay_amount_cny" not in cols("orders"):
            c.execute("ALTER TABLE orders ADD COLUMN pay_amount_cny REAL")
        if "pay_amount_mao" not in cols("orders"):
            c.execute("ALTER TABLE orders ADD COLUMN pay_amount_mao INTEGER")
        if "pay_merchant_id" not in cols("orders"):
            c.execute("ALTER TABLE orders ADD COLUMN pay_merchant_id TEXT")

    def _conn(self):
        return self._conns.get()

    def gateway_write(self, action, *args):
        """在网关写入队列中执行短事务，提交成功后才向调用方返回。"""
        return self._conns.gateway_write(action, *args)

    @staticmethod
    def _row(r):
        if r is None:
            return None
        d = dict(r)
        for k in _JSON_COLS:
            if d.get(k):
                try:
                    d[k] = json.loads(d[k])
                except Exception:
                    pass
        return d

    # ---- groups ----

    def create_group(self, name, rate_multiplier=1.0, supported_models=None,
                     concurrency_limit=0, daily_limit=0, weekly_limit=0, monthly_limit=0,
                     limit_unit="requests", is_default=0, status="active",
                     billing_policy="free", listed=0, price=0.0,
                     duration_hours=0, notes=None):
        now = int(time.time())
        with self._conn() as c:
            if is_default:
                c.execute("UPDATE groups SET is_default=0")
            cur = c.execute(
                "INSERT INTO groups(name,rate_multiplier,supported_models,billing_policy,"
                "concurrency_limit,daily_limit,weekly_limit,monthly_limit,limit_unit,"
                "is_default,status,listed,price,duration_hours,notes,created_at) "
                "VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (name, rate_multiplier,
                 json.dumps(supported_models or []), billing_policy,
                 concurrency_limit, daily_limit, weekly_limit, monthly_limit,
                 limit_unit, is_default, status, listed, price,
                 duration_hours, notes, now))
            return cur.lastrowid

    def get_group(self, group_id):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM groups WHERE id=?", (group_id,)).fetchone())

    def get_group_by_name(self, name):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM groups WHERE name=?", (name,)).fetchone())

    def get_default_group(self):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM groups WHERE is_default=1 ORDER BY id LIMIT 1").fetchone())

    def list_groups(self):
        with self._conn() as c:
            return [self._row(r) for r in
                    c.execute("SELECT * FROM groups ORDER BY id").fetchall()]

    def list_listed_groups(self):
        """上架售卖的套餐(用户端可购列表)。停用的分组不卖。"""
        with self._conn() as c:
            return [self._row(r) for r in c.execute(
                "SELECT * FROM groups WHERE listed=1 AND status='active' "
                "ORDER BY price, id").fetchall()]

    @staticmethod
    def effective_group_id(user, now=None):
        """生效分组 id:未过期的订阅优先,否则回落 group_id(默认分组,按量计费)。

        到期在**读的时候**判断,不靠定时任务把过期订阅写回默认组 —— 定时任务
        漏跑一次,用户就白用过期套餐,而且漏跑这件事没有任何症状,不会有人发现。
        判断一个时间戳很便宜,而这条路径每个请求都会走。
        """
        pid = user.get("plan_group_id")
        if pid:
            exp = user.get("plan_expires_at") or 0
            if exp == 0 or exp > (now if now is not None else time.time()):
                return pid
        return user.get("group_id")

    def effective_group(self, user):
        gid = self.effective_group_id(user)
        return self.get_group(gid) if gid else None

    def update_group(self, group_id, **fields):
        """改分组。is_default 在这里保证唯一 —— 表上没有唯一约束,而
        ensure_default_group() 只按名字找组、不看这个标记,所以两个组同时挂着
        「默认」不会报错也不会被纠正,只会让面板显示两个默认、而新用户实际进
        哪个组要看 DEFAULT_GROUP 那个名字。在写入口一处收敛,比让每个调用方
        自己记得清旧值可靠。"""
        if not fields:
            return
        cols, vals = [], []
        for k, v in fields.items():
            if k in _JSON_COLS and not isinstance(v, str):
                v = json.dumps(v)
            cols.append(f"{k}=?")
            vals.append(v)
        vals.append(group_id)
        with self._conn() as c:
            if fields.get("is_default"):
                c.execute("UPDATE groups SET is_default=0 WHERE id!=?", (group_id,))
            c.execute(f"UPDATE groups SET {','.join(cols)} WHERE id=?", vals)

    def count_group_refs(self, group_id):
        """还有多少用户挂在这个组上。默认分组(group_id)与订阅(plan_group_id)都算 ——
        后者过期了也算:字段还指着它,清掉组就等于把那段历史指空。"""
        with self._conn() as c:
            return c.execute(
                "SELECT COUNT(*) + (SELECT COUNT(*) FROM organizations WHERE group_id=?) n "
                "FROM users WHERE group_id=? OR plan_group_id=?",
                (group_id, group_id, group_id)).fetchone()["n"]

    def delete_group(self, group_id):
        """删组,连带删掉挂在它名下的分组专属定价。

        留着那些定价行没有任何用处:解析链按 group_id 找价,组不存在就永远命中不到,
        而它们照旧出现在管理台定价列表里,显示一个查不出名字的分组。"""
        with self._conn() as c:
            c.execute("DELETE FROM model_pricing WHERE group_id=?", (group_id,))
            return c.execute("DELETE FROM groups WHERE id=?",
                             (group_id,)).rowcount > 0

    # ---- users ----

    def reserve_registration_code(self, email, code_hash):
        now = int(time.time())
        with self._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            policy = verification.values(c)
            cooldown, ttl = policy["code_cooldown"], policy["code_minutes"] * 60
            c.execute("DELETE FROM registration_codes WHERE expires_at<=? AND created_at<=?",
                      (now, now - cooldown))
            previous = c.execute("SELECT created_at FROM registration_codes WHERE email=?",
                                 (email,)).fetchone()
            if previous and previous["created_at"] + cooldown > now:
                raise RegistrationCodeCooldown(previous["created_at"] + cooldown - now)
            c.execute("INSERT OR REPLACE INTO registration_codes"
                      "(email,code_hash,created_at,expires_at,attempts,sent) VALUES(?,?,?,?,0,0)",
                      (email, code_hash, now, now + ttl))
            return cooldown, ttl

    def finish_registration_mail(self, email, code_hash, sent):
        with self._conn() as c:
            if sent:
                c.execute("UPDATE registration_codes SET sent=1 WHERE email=? AND code_hash=?",
                          (email, code_hash))
            else:
                c.execute("DELETE FROM registration_codes WHERE email=? AND code_hash=?",
                          (email, code_hash))

    def register_verified_user(self, email, code, password_hash, aff_code,
                               group_id, invite_code, require_invite, terms_id=None, referral_code="",
                               phone="", sms_code=""):
        """邮箱证明、邀请码占用、建号同一事务；失败不消耗验证码或邀请码。"""
        now = int(time.time())
        with self._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            proof = c.execute("SELECT * FROM registration_codes WHERE email=?", (email,)).fetchone()
            if not proof or not proof["sent"]:
                raise RegistrationCodeError("请先获取邮件验证码")
            if proof["expires_at"] <= now:
                raise RegistrationCodeError("验证码已过期，请重新获取")
            if proof["attempts"] >= verification.values(c)["code_attempts"]:
                raise RegistrationCodeError("验证码错误次数过多，请重新获取")
            if not auth.verify_password(code, proof["code_hash"]):
                c.execute("UPDATE registration_codes SET attempts=attempts+1 WHERE email=?", (email,))
                c.commit()  # 错误次数必须保留，不能随下面的异常回滚。
                raise RegistrationCodeError("邮件验证码不正确")
            if c.execute("SELECT id FROM users WHERE email=?", (email,)).fetchone():
                raise RegistrationEmailConflict("email already registered")
            try:
                verification.consume_sms(c, email, phone, sms_code, now)
            except verification.InvalidProof as exc:
                c.commit()  # 到这里仅可能写入短信失败计数。
                raise RegistrationCodeError(str(exc)) from exc
            role = "user" if c.execute("SELECT 1 FROM users LIMIT 1").fetchone() else "admin"
            inviter_id = None
            claimed = None
            if role != "admin":
                if require_invite and not invite_code:
                    raise RegistrationInviteError("invite code required")
                if invite_code:
                    inviter = None if require_invite else referrals.find_inviter(c, invite_code)
                    if inviter:
                        inviter_id = inviter["id"]
                    else:
                        invite = c.execute("SELECT * FROM redeem_codes WHERE code=?", (invite_code,)).fetchone()
                        if (not invite or invite["type"] != "invitation" or invite["status"] != "unused"
                                or (invite["expires_at"] and invite["expires_at"] < now)):
                            raise RegistrationInviteError("invalid invite code")
                        claimed = invite_code
                if referral_code:
                    referrer = referrals.find_inviter(c, referral_code)
                    if not referrer or (inviter_id and inviter_id != referrer["id"]):
                        raise RegistrationInviteError("返佣码失效或与邀请来源不一致")
                    inviter_id = referrer["id"]
            cur = c.execute(
                "INSERT INTO users(email,password_hash,role,group_id,inviter_id,aff_code,created_at,email_verified_at) "
                "VALUES(?,?,?,?,?,?,?,?)",
                (email, password_hash, role, group_id, inviter_id, aff_code, now, now))
            uid = cur.lastrowid
            concurrent = site_release.setting(c, "signup_concurrency", 0)
            rpm = site_release.setting(c, "signup_rpm", 0)
            if concurrent or rpm:
                c.execute("INSERT INTO signup_limits(user_id,concurrent,rpm) VALUES(?,?,?)", (uid, concurrent, rpm))
            workforce.registration(c, uid, "email", group_id, terms_id, now)
            self._grant_invite_reward(c, uid, now)
            if claimed:
                c.execute("UPDATE redeem_codes SET status='used',used_by=?,used_at=? WHERE code=?",
                          (uid, now, claimed))
            c.execute("DELETE FROM registration_codes WHERE email=?", (email,))
            return uid, role, inviter_id

    def create_user(self, email, password_hash, aff_code, group_id=None,
                    inviter_id=None, role="user", status=US_ACTIVE):
        now = int(time.time())
        with self._conn() as c:
            cur = c.execute(
                "INSERT INTO users(email,password_hash,role,status,group_id,"
                "inviter_id,aff_code,created_at) VALUES(?,?,?,?,?,?,?,?)",
                (email, password_hash, role, status, group_id,
                 inviter_id, aff_code, now))
            return cur.lastrowid

    def get_user(self, user_id):
        with self._conn() as c:
            return self._row(c.execute(
                """SELECT u.*, l.concurrent signup_concurrency,l.rpm signup_rpm
                FROM users u LEFT JOIN signup_limits l ON u.id=l.user_id WHERE u.id=?""", (user_id,)).fetchone())

    def get_user_by_email(self, email):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM users WHERE email=?", (email,)).fetchone())

    def get_user_by_aff_code(self, aff_code):
        with self._conn() as c:
            return self._row(c.execute(
                """SELECT * FROM users WHERE aff_code=? OR id=(
                    SELECT owner FROM referral_codes WHERE code=? AND active=1)""", (aff_code, aff_code)).fetchone())

    def count_users(self):
        with self._conn() as c:
            return c.execute("SELECT COUNT(*) n FROM users").fetchone()["n"]

    def count_invitees(self, user_id):
        with self._conn() as c:
            return c.execute(
                "SELECT COUNT(*) n FROM users WHERE inviter_id=?",
                (user_id,)).fetchone()["n"]

    def _grant_invite_reward(self, conn, user_id, now):
        """注册事务内判定资格、人数上限并入账，和建号共同提交。"""
        user = conn.execute("SELECT * FROM users WHERE id=?", (user_id,)).fetchone()
        if not user["inviter_id"] or not user["email_verified_at"]:
            return
        inviter = conn.execute("SELECT * FROM users WHERE id=? AND status=?",
                               (user["inviter_id"], US_ACTIVE)).fetchone()
        if not inviter:
            return
        policy = referrals.fixed_policy(conn, inviter["id"])
        if not policy["enabled"]:
            return
        referrals.registered(self,conn,inviter["id"],user_id,policy,now)

    def invite_reward_count(self, user_id):
        with self._conn() as conn:
            return conn.execute(
                "SELECT COUNT(*) FROM credit_ledger WHERE user_id=? AND reason='affiliate' "
                "AND json_extract(meta,'$.kind')='fixed_invite'", (user_id,)).fetchone()[0]

    def update_user(self, user_id, **fields):
        if not fields:
            return
        cols = ",".join(f"{k}=?" for k in fields)
        vals = list(fields.values()) + [user_id]
        with self._conn() as c:
            c.execute(f"UPDATE users SET {cols} WHERE id=?", vals)

    def list_users(self, limit=100, offset=0):
        with self._conn() as c:
            return [self._row(r) for r in c.execute(
                "SELECT * FROM users ORDER BY id LIMIT ? OFFSET ?",
                (limit, offset)).fetchall()]

    def active_admin_count(self):
        return self._conn().execute(
            "SELECT COUNT(*) FROM users WHERE role='admin' AND status='active'"
        ).fetchone()[0]

    def admin_user_context(self):
        """筛选器只需要分组名称。管理员数量始终取全站，不随当前分页变化。"""
        groups = self._conn().execute("SELECT id, name FROM groups ORDER BY id")
        return {"groups": [dict(row) for row in groups], "active_admins": self.active_admin_count()}

    def user_overview(self, since):
        c = self._conn()
        return dict(c.execute("""SELECT COUNT(*) total, COUNT(CASE WHEN created_at>=? THEN 1 END) created,
            COUNT(CASE WHEN email_verified_at>0 THEN 1 END) verified,
            COUNT(CASE WHEN status='active' THEN 1 END) enabled,
            (SELECT COUNT(DISTINCT l.user_id) FROM usage_logs l JOIN users u ON u.id=l.user_id
             WHERE l.created_at>=?) used FROM users""", (since, since)).fetchone())

    def search_users(self, q=None, group_id=None, status=None, role=None,
                     limit=100, offset=0, *, wallet_queue=None, wallet_request=None, team_only=False,
                     verified=None, totp=None, user_id=None, custom_only=False, scope=None, since=0, sort=None):
        """管理台的用户检索。返回 (rows, total)。

        q 同时匹配邮箱与昵称的子串、返佣码的精确值,以及纯数字时的用户 id ——
        站长手里通常只有其中一样:用户报障给的是邮箱,流水里看到的是 id,
        邀请纠纷拿的是返佣码。三样都能直接贴进同一个框。
        LIKE 的 % 与 _ 要转义,否则输入一个 _ 会匹配所有人。"""
        where, args = [], []
        if user_id is not None:
            where.append("id=?")
            args.append(user_id)
        q = (q or "").strip()
        if q:
            like = "%" + q.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_") + "%"
            clause = ("(email LIKE ? ESCAPE '\\' OR display_name LIKE ? ESCAPE '\\' "
                      "OR aff_code = ? OR id IN (SELECT owner FROM referral_codes WHERE active=1 AND code=?)")
            args += [like, like, q.upper(), q.upper()]
            if q.isdecimal() and len(q) <= 19 and int(q) < 2**63:
                clause += " OR id = ?"
                args.append(int(q))
            where.append(clause + ")")
        if group_id is not None:
            where.append("group_id = ?")
            args.append(int(group_id))
        if status:
            where.append("status = ?")
            args.append(status)
        if role:
            where.append("role = ?")
            args.append(role)
        if verified is not None:
            where.append("(COALESCE(email_verified_at,0)>0)=?")
            args.append(int(verified))
        if totp is not None:
            where.append("(COALESCE(totp_secret,'')<>'')=?")
            args.append(int(totp))
        teams_sql = "EXISTS(SELECT 1 FROM team_members m WHERE m.user_id=users.id AND m.ended IS NULL)"
        if scope in ("team", "personal"):
            where.append(teams_sql if scope == "team" else "NOT " + teams_sql)
        if scope == "created":
            where.append("created_at>=?")
            args.append(since)
        if scope == "used":
            where.append("EXISTS(SELECT 1 FROM usage_logs l WHERE l.user_id=users.id AND l.created_at>=?)")
            args.append(since)
        order = {"balance":"balance DESC,id DESC", "spent":"total_spent DESC,id DESC", "oldest":"id ASC",
                 "last":"(SELECT MAX(created_at) FROM usage_logs WHERE user_id=users.id) DESC, id DESC"}.get(sort, "id DESC")
        if custom_only:
            where.append("""EXISTS(SELECT 1 FROM referral_rules r LEFT JOIN referral_terms t ON t.revision=r.id
                WHERE r.id=(SELECT max(id) FROM referral_rules WHERE owner=users.id)
                AND (t.spec IS NULL OR t.spec<>'{}'))""")
        if team_only:
            # 岗位仍在但部分权限被明确拒绝的成员也应出现在团队名册。
            where.append("(role='admin' OR EXISTS(SELECT 1 FROM staff_access "
                         "WHERE user_id=users.id AND json_array_length(profiles)>0))")
        if wallet_queue == "changes":
            where.append("EXISTS(SELECT 1 FROM wallet_changes WHERE user_id=users.id AND state='pending')")
        if wallet_queue == "pending" and not wallet_request:
            where.append("EXISTS(SELECT 1 FROM wallet_holds WHERE user_id=users.id AND state='pending')")
        if wallet_request:
            if wallet_queue == "pending":
                where.append("EXISTS(SELECT 1 FROM wallet_holds WHERE user_id=users.id "
                             "AND request_id=? AND state='pending')")
                args.append(wallet_request)
            else:
                where.append("(EXISTS(SELECT 1 FROM wallet_holds WHERE user_id=users.id AND request_id=?) "
                             f"OR EXISTS(SELECT 1 FROM usage_logs WHERE user_id=users.id AND ({USAGE_REQUEST_SQL})=?))")
                args += [wallet_request, wallet_request]
        sql_where = (" WHERE " + " AND ".join(where)) if where else ""
        with self._conn() as c:
            total = c.execute("SELECT COUNT(*) n FROM users" + sql_where, args).fetchone()["n"]
            rows = c.execute(
                """SELECT *, (SELECT code FROM referral_codes WHERE owner=users.id AND active=1) custom_code
                   FROM users""" + sql_where + " ORDER BY " + order + " LIMIT ? OFFSET ?",
                args + [limit, offset]).fetchall()
        return [self._row(r) for r in rows], total

    def admin_user_activity(self, users, now, days=7):
        """仅按当前页用户批量读取个人调用与密钥数量。没有调用、没有密钥的用户也保留。"""
        if not users:
            return
        ids = [u["id"] for u in users]
        marks = ",".join("?" for _ in ids)
        with self._conn() as c:
            keys = {r["user_id"]: r for r in c.execute(
                "SELECT user_id,COUNT(*) n FROM api_keys "
                f"WHERE user_id IN ({marks}) GROUP BY user_id", ids)}
            profiles = {r["id"]: dict(r) for r in c.execute(f"""SELECT u.id, s.issued_at login_at,
                  s.login_network, lim.concurrent,lim.rpm,
                  (SELECT COUNT(*) FROM users WHERE inviter_id=u.id) invited,
                  (SELECT COALESCE(SUM(amount),0) FROM credit_ledger WHERE user_id=u.id AND reason='affiliate') rewards,
                  (SELECT group_concat(t.name,'、') FROM team_members m JOIN teams t ON m.team_id=t.id
                   WHERE m.user_id=u.id AND m.ended IS NULL) teams
                FROM users u LEFT JOIN signup_limits lim ON lim.user_id=u.id
                LEFT JOIN personal_sessions s ON s.sid=(SELECT sid FROM personal_sessions
                  WHERE user_id=u.id ORDER BY issued_at DESC,rowid DESC LIMIT 1)
                WHERE u.id IN ({marks})""", ids)}
            limits = dict(c.execute("SELECT id,concurrency_limit FROM groups"))
            success = f"COALESCE(json_extract({USAGE_SNAPSHOT_SQL},'$.end_reason'),'done')='done'"
            recent = {r["user_id"]: r for r in c.execute(
                f"SELECT user_id,COUNT(*) n, COUNT(CASE WHEN {success} THEN 1 END) succeeded, "
                "SUM(input_tokens) input,SUM(output_tokens) output,"
                "SUM(actual_cost) cost FROM usage_logs "
                f"WHERE user_id IN ({marks}) AND created_at>=? GROUP BY user_id",
                [*ids, now - days * 86400])}
            last = {r["id"]: r for r in c.execute(
                "SELECT id, (SELECT MAX(created_at) FROM usage_logs WHERE user_id=users.id) last_call, "
                f"(SELECT created_at FROM usage_logs WHERE user_id=users.id AND {success} "
                "ORDER BY created_at DESC LIMIT 1) last_success "
                f"FROM users WHERE id IN ({marks})", ids)}
        for u in users:
            uid = u["id"]
            row = recent.get(uid)
            profile = profiles[uid]
            profile.pop("id")
            caps = (profile.pop("concurrent"), limits.get(self.effective_group_id(u, now)))
            u["activity"] = {
                **profile, "concurrency": min((v for v in caps if v), default=0),
                "succeeded": row["succeeded"] if row else 0,
                "keys": keys[uid]["n"] if uid in keys else 0,
                "last_call": last[uid]["last_call"], "last_success": last[uid]["last_success"],
                "requests": row["n"] if row else 0, "cost": (row["cost"] or 0) if row else 0,
                "input": (row["input"] or 0) if row else 0, "output": (row["output"] or 0) if row else 0,
                "effective_group_id": self.effective_group_id(u, now),
            }

    def count_users_since(self, since):
        with self._conn() as c:
            return c.execute("SELECT COUNT(*) n FROM users WHERE created_at>=?",
                             (since,)).fetchone()["n"]

    # ---- api_keys ----

    KEY_FIELDS = ("name", "status", "expires_at", "quota",
                  "allowed_models", "allowed_ips")

    def create_api_key(self, user_id, key, name=None, expires_at=0, *, transaction=None, **extra):
        now = int(time.time())
        allowed = {k: v for k, v in extra.items()
                   if k in self.KEY_FIELDS and k not in ("name", "expires_at")}
        allowed = {k: (json.dumps(v) if k in _JSON_COLS and not isinstance(v, str)
                       else v) for k, v in allowed.items()}
        cols = ["user_id", "key", "name", "status", "expires_at",
                "created_at"] + list(allowed)
        vals = [user_id, key, name, KS_ACTIVE, expires_at or 0,
                now] + list(allowed.values())
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            cur = c.execute(
                f"INSERT INTO api_keys({','.join(cols)}) "
                f"VALUES({','.join('?' for _ in cols)})", vals)
            return cur.lastrowid

    def get_api_key(self, key):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM api_keys WHERE key=?", (key,)).fetchone())

    def get_api_key_by_id(self, key_id, user_id=None):
        q = "SELECT * FROM api_keys WHERE id=?"
        args = [key_id]
        if user_id is not None:
            q += " AND user_id=?"
            args.append(user_id)
        with self._conn() as c:
            return self._row(c.execute(q, args).fetchone())

    def list_api_keys(self, user_id):
        with self._conn() as c:
            return [self._row(r) for r in c.execute(
                "SELECT * FROM api_keys WHERE user_id=? ORDER BY id DESC",
                (user_id,)).fetchall()]

    def update_api_key(self, key_id, user_id, **fields):
        allowed = {k: v for k, v in fields.items() if k in self.KEY_FIELDS}
        if not allowed:
            return 0
        for k in list(allowed):
            if k in _JSON_COLS and not isinstance(allowed[k], str):
                allowed[k] = json.dumps(allowed[k])
        cols = ",".join(f"{k}=?" for k in allowed)
        vals = list(allowed.values()) + [key_id, user_id]
        active_guard = ""
        if allowed.get("status") == "active":
            active_guard = """ AND NOT EXISTS (SELECT 1 FROM team_keys x JOIN team_members m
               ON m.id=x.member_id WHERE x.key_id=api_keys.id AND m.ended IS NOT NULL)"""
        with self._conn() as c:
            return c.execute(
                f"UPDATE api_keys SET {cols} WHERE id=? AND user_id=? AND status<>'compromised'{active_guard}",
                vals).rowcount

    def delete_api_key(self, key_id, user_id):
        with self._conn() as c:
            return c.execute(
                "DELETE FROM api_keys WHERE id=? AND user_id=?",
                (key_id, user_id)).rowcount

    def touch_api_key(self, key_id, spent=0.0, *, transaction=None):
        """结算后回写:最后使用时间 + 累加已用额度。
        spent 用 SQL 里累加而非读改写,避免并发结算互相覆盖。"""
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            c.execute(
                "UPDATE api_keys SET last_used_at=?, "
                "used_quota=COALESCE(used_quota,0)+? WHERE id=?",
                (int(time.time()), float(spent or 0.0), key_id))

    def api_key_usage(self, key_id, since=0):
        """单个密钥的用量汇总(请求数/tokens/花费),供密钥列表展示。"""
        with self._conn() as c:
            r = c.execute(
                "SELECT COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens+output_tokens),0) tokens, "
                "COALESCE(SUM(actual_cost),0) cost "
                "FROM usage_logs WHERE api_key_id=? AND created_at>=?",
                (key_id, since)).fetchone()
            return {"requests": r["reqs"], "tokens": r["tokens"], "cost": r["cost"]}

    def api_key_usage_map(self, user_id, since=0):
        """一次 GROUP BY 拿到该用户所有密钥的用量,替代逐把密钥查一次。
        返回 {api_key_id: {requests, tokens, cost}};没有用量的密钥不出现,
        调用方按缺省 0 处理。"""
        with self._conn() as c:
            rows = c.execute(
                "SELECT api_key_id, COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens+output_tokens),0) tokens, "
                "COALESCE(SUM(actual_cost),0) cost "
                "FROM usage_logs WHERE api_key_id IN (SELECT id FROM api_keys WHERE user_id=?) "
                "AND created_at>=? GROUP BY api_key_id",
                (user_id, since)).fetchall()
        return {r["api_key_id"]: {"requests": r["reqs"], "tokens": r["tokens"],
                                  "cost": r["cost"]} for r in rows}

    # ---- usage_logs ----

    @staticmethod
    def settled_usage_id(transaction, user_id, request_id):
        """持有 BEGIN IMMEDIATE 写锁后查首笔，查重到插入之间不会有第二个写者。"""
        row = transaction.execute(
            f"SELECT id FROM usage_logs WHERE ({USAGE_REQUEST_SQL})=? AND user_id=? "
            "ORDER BY id LIMIT 1", (request_id, user_id)).fetchone()
        return row["id"] if row else None

    def add_usage(self, user_id, api_key_id=None, channel=None, model=None,
                  input_tokens=0, output_tokens=0, cost=0.0, actual_cost=0.0,
                  billing_mode="free", pricing_snapshot=None, stream=0,
                  duration_ms=0, token_source="estimate", upstream_account_id=None,
                  account_cost=None, *, transaction=None):
        """写一条 usage_logs。

        transaction: 调用方已开启的事务连接。传了就复用(不自己提交),让"扣费 + 写日志"
        落在同一个事务里 —— 否则扣费成功而这里失败,用户被扣钱却查不到用量明细,
        且重试会因幂等键已存在而静默跳过。不传则维持原行为(自带事务)。
        """
        now = int(time.time())
        snap = (json.dumps(pricing_snapshot, ensure_ascii=False)
                if pricing_snapshot is not None else None)
        if transaction is not None:
            return self._add_usage_row(transaction, user_id, api_key_id, channel,
                                       model, input_tokens, output_tokens, cost,
                                       actual_cost, billing_mode, snap, stream,
                                       duration_ms, token_source,
                                       upstream_account_id, account_cost, now)
        with self._conn() as c:
            return self._add_usage_row(c, user_id, api_key_id, channel, model,
                                       input_tokens, output_tokens, cost,
                                       actual_cost, billing_mode, snap, stream,
                                       duration_ms, token_source,
                                       upstream_account_id, account_cost, now)

    @staticmethod
    def _add_usage_row(c, user_id, api_key_id, channel, model, input_tokens,
                       output_tokens, cost, actual_cost, billing_mode, snap,
                       stream, duration_ms, token_source, upstream_account_id,
                       account_cost, now):
        """所有 usage_logs 写入共用这一条;调用方负责事务边界。"""
        cur = c.execute(
            "INSERT INTO usage_logs(user_id,api_key_id,channel,model,"
            "input_tokens,output_tokens,cost,actual_cost,billing_mode,"
            "pricing_snapshot,token_source,stream,duration_ms,created_at,upstream_account_id,account_cost) "
            "VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            (user_id, api_key_id, channel, model, input_tokens,
             output_tokens, cost, actual_cost, billing_mode, snap,
             token_source, 1 if stream else 0, duration_ms, now,
             upstream_account_id, account_cost))
        return cur.lastrowid

    def usage_overview(self, user_id, since=0):
        """概览用的一次性聚合:请求数、输入/输出 token、原价与实扣、耗时。

        缓存 token 未落列,只能由 pricing_snapshot.total_ctx 反推
        (total_ctx = input + cache_write + cache_read,不含 output)。
        没有 snapshot 的行 json_extract 返回 NULL,max(NULL,0) 也是 NULL,
        被 SUM 跳过 —— 这正是想要的语义:承认不知道,而不是当成 0。
        cache_rows 报有多少行能算出缓存,前端据此判断该数是否完整。"""
        with self._conn() as c:
            r = c.execute(
                "SELECT COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens),0) in_tok, "
                "COALESCE(SUM(output_tokens),0) out_tok, "
                f"COALESCE(SUM(MAX(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx') "
                "  - input_tokens, 0)),0) cache_tok, "
                f"SUM(CASE WHEN json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx') "
                "  IS NOT NULL THEN 1 ELSE 0 END) cache_rows, "
                "COALESCE(SUM(cost),0) cost, "
                "COALESCE(SUM(actual_cost),0) actual_cost, "
                "COALESCE(SUM(duration_ms),0) dur_ms, "
                "SUM(CASE WHEN duration_ms>0 THEN 1 ELSE 0 END) dur_rows, "
                "MIN(created_at) first_at, MAX(created_at) last_at "
                "FROM usage_logs WHERE user_id=? AND created_at>=?",
                (user_id, since)).fetchone()
        return {
            "requests": r["reqs"],
            "input_tokens": r["in_tok"],
            "output_tokens": r["out_tok"],
            "cache_tokens": r["cache_tok"],
            "cache_rows": r["cache_rows"] or 0,
            "cost": r["cost"],
            "actual_cost": r["actual_cost"],
            "duration_ms": r["dur_ms"],
            "duration_rows": r["dur_rows"] or 0,
            "first_at": r["first_at"],
            "last_at": r["last_at"],
        }

    def token_leaderboard(self, user_id, since=0, until=None, page=1, page_size=20, metric="total_tokens"):
        """启用账号的用量榜；无调用账号也在主体集合内，分页和本人排名用同一快照。

        榜单按所选指标排名，总 Token 只计输入和输出。
        并列用量同名次，分页顺序按用户 ID 稳定排列。
        """
        until = int(time.time()) if until is None else until
        if metric not in {"total_tokens","input_tokens","output_tokens","requests"}:
            raise ValueError("unknown ranking metric")
        offset = (page - 1) * page_size
        with self._conn() as c:
            rows = c.execute(f"""
                WITH totals AS (
                    SELECT u.id AS user_id, u.display_name, u.email,
                        COUNT(l.id) AS requests,
                        COALESCE(SUM(l.input_tokens),0) AS input_tokens,
                        COALESCE(SUM(l.output_tokens),0) AS output_tokens,
                        COUNT(CASE WHEN json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx')
                            IS NOT NULL THEN 1 END) AS cache_rows,
                        COALESCE(SUM(MAX(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx')
                            - l.input_tokens,0)),0) AS cache_tokens
                    FROM users u LEFT JOIN usage_logs l ON l.user_id=u.id
                        AND l.created_at>=? AND l.created_at<=?
                    WHERE u.status=? GROUP BY u.id
                ), scored AS (
                    -- 榜单只算**真实吞吐**:输入 + 输出。缓存命中/写入是同一段
                    -- prompt 被重复利用,算进来等于把「省下来的钱」也当用量,
                    -- 命中越多排名越虚高 —— 与榜单「谁在真干活」的口径不符。
                    SELECT *, input_tokens+output_tokens AS total_tokens
                    FROM totals
                ), ranked AS (
                    SELECT *, RANK() OVER (ORDER BY {metric} DESC) AS rank,
                        ROW_NUMBER() OVER (ORDER BY {metric} DESC,user_id) AS position,
                        COUNT(*) OVER () AS total_users,
                        SUM(total_tokens) OVER () AS all_tokens
                    FROM scored
                )
                SELECT * FROM ranked
                WHERE (position>? AND position<=?) OR user_id=? OR (position=1 AND ?=0)
                ORDER BY position
                """, (since, until, US_ACTIVE, offset, offset + page_size, user_id, user_id)).fetchall()
        records = [dict(row) for row in rows]
        return {
            "rows": [r for r in records if offset < r["position"] <= offset + page_size],
            "me": next((r for r in records if r["user_id"] == user_id), None),
            "total_users": records[0]["total_users"] if records else 0,
            "total_tokens": records[0]["all_tokens"] if records else 0,
        }

    def usage_daily(self, user_id, days=14):
        """按北京时间日历日分桶的近 N 天用量,供概览折线/柱状图。

        用 date(...,'+8 hours') 而不是「now - k*86400」滚动窗口:图表的 X 轴
        是日期标签,滚动窗口切出来的桶边界落在半天上,标签会对不上。
        只返回有记录的日子,补零交给前端(它才知道要画多少格)。

        tokens 与 usage_overview 口径一致:含由 total_ctx 反推的缓存 token,
        否则图表「合计」会小于卡片上的「累计 Token」,看着像有一处算错。"""
        since = int(time.time()) - max(1, days) * 86400
        with self._conn() as c:
            rows = c.execute(
                "SELECT date(created_at,'unixepoch','+8 hours') d, "
                "COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens),0) in_tok, "
                "COALESCE(SUM(output_tokens),0) out_tok, "
                f"COALESCE(SUM(MAX(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx') "
                "  - input_tokens, 0)),0) cache_tok, "
                "COALESCE(SUM(actual_cost),0) cost "
                "FROM usage_logs WHERE user_id=? AND created_at>=? "
                "GROUP BY d ORDER BY d", (user_id, since)).fetchall()
        return [{"date": r["d"], "requests": r["reqs"],
                 "input_tokens": r["in_tok"], "output_tokens": r["out_tok"],
                 "cache_tokens": r["cache_tok"],
                 "tokens": r["in_tok"] + r["out_tok"] + r["cache_tok"],
                 "cost": r["cost"]}
                for r in rows]

    def usage_by_model(self, user_id, since=0, limit=8):
        """按模型聚合(请求数、token、实扣),供概览的模型占比图。
        token 含反推的缓存,与 usage_overview / usage_daily 同口径。
        limit 之外的并进「其他」由调用方决定,这里只排序截断。"""
        with self._conn() as c:
            rows = c.execute(
                "SELECT model, COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens+output_tokens),0) tokens, "
                f"COALESCE(SUM(MAX(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx') "
                "  - input_tokens, 0)),0) cache_tok, "
                "COALESCE(SUM(actual_cost),0) cost "
                "FROM usage_logs WHERE user_id=? AND created_at>=? "
                "GROUP BY model ORDER BY tokens DESC", (user_id, since)).fetchall()
        out = [{"model": r["model"] or "—", "requests": r["reqs"],
                "tokens": r["tokens"] + r["cache_tok"], "cost": r["cost"]}
               for r in rows]
        out.sort(key=lambda x: x["tokens"], reverse=True)
        return out[:limit], out[limit:]

    # 旧时长卡只统计原分组调用。无快照或历史数据不可解析时保留原口径。
    _GROUP_USAGE = (" AND CASE WHEN json_valid(pricing_snapshot)"
                    " THEN json_type(pricing_snapshot,'$.subscription') IS NULL ELSE 1 END")

    def group_usage_windows(self, user_id, starts, unit):
        """一次索引范围查询同时检查已开启的日、周、月限额，仍排除订阅。"""
        measure = "input_tokens+output_tokens" if unit == "tokens" else "1"
        return usage_reports.window_sums(self._conn(), starts, measure,
                                         "user_id=?" + self._GROUP_USAGE, (user_id,))

    def usage_count(self, user_id, since):
        return self.group_usage_windows(user_id, [since], "requests")[0]

    def usage_tokens(self, user_id, since):
        return self.group_usage_windows(user_id, [since], "tokens")[0]

    def usage_summary(self, user_id, since):
        """仪表盘聚合:总请求/总 token/总 cost + 按模型分布。"""
        with self._conn() as c:
            tot = c.execute(
                "SELECT COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens),0) in_tok, "
                "COALESCE(SUM(output_tokens),0) out_tok, "
                "COALESCE(SUM(cost),0) cost "
                "FROM usage_logs WHERE user_id=? AND created_at>=?",
                (user_id, since)).fetchone()
            by_model = c.execute(
                "SELECT model, COUNT(*) reqs, "
                "COALESCE(SUM(input_tokens+output_tokens),0) tokens "
                "FROM usage_logs WHERE user_id=? AND created_at>=? "
                "GROUP BY model ORDER BY reqs DESC",
                (user_id, since)).fetchall()
            return {
                "requests": tot["reqs"],
                "input_tokens": tot["in_tok"],
                "output_tokens": tot["out_tok"],
                "cost": tot["cost"],
                "by_model": [dict(r) for r in by_model],
            }

    def latest_call(self, user_id=None):
        """概览只取最近一笔，不为取一行重算全历史统计。"""
        where = " WHERE user_id=?" if user_id is not None else ""
        with self._conn() as c:
            row = c.execute(
                f"SELECT user_id,model,actual_cost,({USAGE_REQUEST_SQL}) AS request_id,"
                "CASE WHEN json_valid(pricing_snapshot) THEN "
                "json_extract(pricing_snapshot,'$.end_reason') END AS end_reason "
                f"FROM usage_logs{where} ORDER BY id DESC LIMIT 1",
                (user_id,) if user_id is not None else ()).fetchone()
        return dict(row) if row else None

    def recent_usage(self, user_id, limit=50):
        with self._conn() as c:
            return [self._row(r) for r in c.execute(
                "SELECT * FROM usage_logs WHERE user_id=? "
                "ORDER BY id DESC LIMIT ?", (user_id, limit)).fetchall()]

    # ---- usage_logs · 检索与全站聚合(管理台日志页 / 看板 / 用户侧分页) ----

    _usage_where = staticmethod(usage_reports.filters)

    def _usage_rows(self, where, args, limit, offset, with_user):
        rows = usage_reports.rows(self._conn(), where, args, limit=limit,
                                  offset=offset, with_user=with_user)
        return [self._row(r) for r in rows]

    def usage_page(self, limit=50, offset=0, with_user=False, **filters):
        """用户使用记录与管理端调用记录。总条数直接取同一快照中的请求数。"""
        where, args = self._usage_where(**filters)
        conn = self._conn()
        with usage_reports.read_snapshot(conn):
            totals = usage_reports.totals(conn, where, args, {"filtered": None})["filtered"]
            rows = self._usage_rows(where, args, limit, offset, with_user)
        return rows, totals

    def export_usage(self, limit, with_user=False, **filters):
        """导出仅取限额内的行，不另做整表计数或统计。"""
        return self._usage_rows(*self._usage_where(**filters), limit, 0, with_user)

    def query_usage(self, limit=50, offset=0, with_user=False, **filters):
        """保留需要 (明细, 条数) 的调用方，不强迫它们计算完整画像。"""
        where, args = self._usage_where(**filters)
        conn = self._conn()
        with usage_reports.read_snapshot(conn):
            total = conn.execute(f"SELECT COUNT(*) FROM usage_logs l WHERE {where}", args).fetchone()[0]
            rows = self._usage_rows(where, args, limit, offset, with_user)
        return rows, total

    def live_usage(self, now, day_start, *, user_id=None):
        """全站或指定用户的今日实扣与最近 60 秒请求/Token，使用同一统计时点。"""
        minute_start = now - 60
        scope = " AND user_id=?" if user_id is not None else ""
        args = (day_start, minute_start, minute_start, min(day_start, minute_start), now)
        if user_id is not None:
            args += (user_id,)
        with self._conn() as c:
            row = c.execute(
                "SELECT COALESCE(SUM(CASE WHEN created_at>=? THEN actual_cost ELSE 0 END),0) today_cost, "
                "COUNT(CASE WHEN created_at>? THEN 1 END) rpm, "
                "COALESCE(SUM(CASE WHEN created_at>? THEN "
                "COALESCE(input_tokens,0)+COALESCE(output_tokens,0)+"
                f"COALESCE(MAX(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx')-input_tokens,0),0) "
                "ELSE 0 END),0) tpm "
                "FROM usage_logs WHERE created_at>=? AND created_at<=?" + scope, args).fetchone()
        return {"today_cost": row["today_cost"], "rpm": row["rpm"], "tpm": row["tpm"]}

    @staticmethod
    def _cache_usage_row(values):
        row = dict(values)
        row["total_input_tokens"] = row["input_tokens"] + (row["cache_tokens"] or 0)
        row["tokens"] = row["total_input_tokens"] + row["output_tokens"]
        row["cache_rate"] = (row["cache_tokens"] / row["total_input_tokens"] * 100
                             if row["cache_tokens"] is not None and row["total_input_tokens"] else None)
        return row

    @classmethod
    def cache_usage_summary(cls, rows):
        fields = ("requests", "input_tokens", "output_tokens", "cache_rows",
                  "cache_read_rows", "cache_write_rows", "actual_cost", "cost")
        summary = {field: sum(row[field] for row in rows) for field in fields}
        for field in ("cache_tokens", "cache_read_tokens", "cache_write_tokens"):
            known = [row[field] for row in rows if row[field] is not None]
            summary[field] = sum(known) if known else None
        return cls._cache_usage_row(summary)

    def model_cache_usage(self, *, user_id=None, since=0, until=None, model=None, models=None, daily=False):
        """按模型或北京时间日期聚合缓存；多模型比较保留各自日期，模型精确匹配。"""
        where, args = self._usage_where(user_id=user_id, since=since, until=until)
        if model is not None:
            where += " AND COALESCE(NULLIF(l.model,''),'未记录模型')=?"
            args.append(model)
        if models:
            where += " AND COALESCE(NULLIF(l.model,''),'未记录模型') IN (SELECT value FROM json_each(?))"
            args.append(json.dumps(models, ensure_ascii=False))
        dimension = "date(created_at,'unixepoch','+8 hours') AS date" if daily else "model"
        grouping = "date" if daily else "model"
        if daily and models:
            dimension = "model, " + dimension
            grouping = "model, date"
        with self._conn() as c:
            raw = c.execute(
                "WITH samples AS (SELECT COALESCE(NULLIF(l.model,''),'未记录模型') model, l.created_at, l.input_tokens, l.output_tokens, l.actual_cost, l.cost, "
                f"CASE WHEN json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx') IS NOT NULL "
                f"THEN MAX(json_extract({USAGE_SNAPSHOT_SQL},'$.total_ctx')-l.input_tokens,0) END cache_tok, "
                f"json_extract({USAGE_SNAPSHOT_SQL},'$.cache_read_tokens') read_tok, "
                f"CASE WHEN COALESCE(json_extract({USAGE_SNAPSHOT_SQL},'$.cache_usage_version'),0)>0 "
                f"OR json_extract({USAGE_SNAPSHOT_SQL},'$.cache_write_tokens')<>0 "
                f"THEN json_extract({USAGE_SNAPSHOT_SQL},'$.cache_write_tokens') END write_tok "
                f"FROM usage_logs l WHERE {where}) "
                f"SELECT {dimension}, COUNT(*) requests, COALESCE(SUM(input_tokens),0) input_tokens, "
                "COALESCE(SUM(output_tokens),0) output_tokens, SUM(cache_tok) cache_tokens, "
                "COUNT(cache_tok) cache_rows, SUM(read_tok) cache_read_tokens, COUNT(read_tok) cache_read_rows, "
                "SUM(write_tok) cache_write_tokens, COUNT(write_tok) cache_write_rows, "
                f"COALESCE(SUM(actual_cost),0) actual_cost, COALESCE(SUM(cost),0) cost FROM samples GROUP BY {grouping}", args).fetchall()
        rows = [self._cache_usage_row(row) for row in raw]
        if daily:
            rows.sort(key=lambda row: (row["date"], row.get("model", "")))
        else:
            rows.sort(key=lambda row: (-(row["cache_tokens"] or 0), -row["requests"], row["model"] or ""))
        return {"series" if daily else "models": rows, "summary": self.cache_usage_summary(rows)}

    def usage_totals(self, **filters):
        where, args = self._usage_where(**filters)
        return usage_reports.totals(self._conn(), where, args, {"filtered": None})["filtered"]

    def usage_windows(self, windows):
        return usage_reports.totals(self._conn(), "1=1", [], windows)

    def usage_daily_all(self, days=14, *, now=None):
        """全站按北京时间日历日的日序列。"""
        since = (int(time.time()) if now is None else now) - max(1, days) * 86400
        with self._conn() as c:
            rows = c.execute(
                "SELECT date(created_at,'unixepoch','+8 hours') d, COUNT(*) reqs, "
                "COUNT(DISTINCT user_id) users, "
                "COALESCE(SUM(input_tokens+output_tokens),0) tokens, "
                "COALESCE(SUM(actual_cost),0) cost "
                "FROM usage_logs WHERE created_at>=? GROUP BY d ORDER BY d",
                (since,)).fetchall()
        return [{"date": r["d"], "requests": r["reqs"], "users": r["users"],
                 "tokens": r["tokens"], "cost": r["cost"]} for r in rows]

    def usage_group_by(self, column, since=0, until=None, limit=20):
        """按 channel / model / user_id 聚合。column 只接受这三个字面量 ——
        它拼进 SQL,不能来自请求参数。"""
        assert column in ("channel", "model", "user_id")
        where, args = self._usage_where(since=since, until=until)
        with self._conn() as c:
            rows = c.execute(
                f"SELECT l.{column} AS k, COUNT(*) reqs, "
                "COALESCE(SUM(l.input_tokens),0) in_tok, "
                "COALESCE(SUM(l.output_tokens),0) out_tok, "
                "COALESCE(SUM(l.cost),0) cost, COALESCE(SUM(l.actual_cost),0) actual_cost "
                f"FROM usage_logs l WHERE {where} GROUP BY l.{column} "
                "ORDER BY actual_cost DESC, reqs DESC LIMIT ?",
                args + [int(limit)]).fetchall()
        return [{"key": r["k"], "requests": r["reqs"],
                 "input_tokens": r["in_tok"], "output_tokens": r["out_tok"],
                 "tokens": r["in_tok"] + r["out_tok"],
                 "cost": r["cost"], "actual_cost": r["actual_cost"]} for r in rows]

    def users_brief(self, ids):
        """id → {email, display_name}。给聚合结果里的 user_id 配上能看的名字。"""
        ids = [int(i) for i in ids if i is not None]
        if not ids:
            return {}
        marks = ",".join("?" * len(ids))
        with self._conn() as c:
            rows = c.execute(
                f"SELECT id,email,display_name,status FROM users WHERE id IN ({marks})",
                ids).fetchall()
        return {r["id"]: {"email": r["email"], "display_name": r["display_name"],
                          "status": r["status"]} for r in rows}

    def ledger_by_reason(self, since=0, until=None):
        """全站流水按 reason 求和:recharge/redeem 是进账,usage 是消费(负),
        signup/checkin/affiliate/admin 是站长的营销支出。看板据此算「收了多少、
        送了多少、被消费了多少」。"""
        q = "SELECT reason, COALESCE(SUM(amount),0) s, COUNT(*) n FROM credit_ledger WHERE created_at>=?"
        args = [int(since)]
        if until:
            q += " AND created_at<?"
            args.append(int(until))
        with self._conn() as c:
            rows = c.execute(q + " GROUP BY reason", args).fetchall()
        return {r["reason"]: {"amount": r["s"], "count": r["n"]} for r in rows}

    def orders_completed(self, since=0, until=None, *, recharge_only=False):
        """已完成订单的美元额度，以及分开统计的人民币与毛。"""
        q = ("SELECT COUNT(*) n, COALESCE(SUM(amount),0) usd, "
             "COALESCE(SUM(pay_amount_cny),0) cny, "
             "COALESCE(SUM(pay_amount_mao),0) mao, "
             "SUM(CASE WHEN pay_amount_cny IS NOT NULL THEN pay_amount END) received_cny, "
             "SUM(CASE WHEN pay_amount_mao IS NOT NULL THEN pay_amount END) received_mao FROM orders "
             "WHERE status='completed' AND completed_at>=?")
        if recharge_only:
            q += self._ONLY_TOPUPS
        args = [int(since)]
        if until:
            q += " AND completed_at<?"
            args.append(int(until))
        with self._conn() as c:
            r = c.execute(q, args).fetchone()
        return {"count": r["n"], "usd": r["usd"], "cny": r["cny"], "mao": r["mao"],
                "received_cny": r["received_cny"], "received_mao": r["received_mao"]}

    def balance_totals(self):
        """所有用户余额之和 —— 这是站长对用户的负债,看板上必须有这个数。"""
        with self._conn() as c:
            r = c.execute(
                "SELECT COALESCE(SUM(CASE WHEN balance>0 THEN balance ELSE 0 END),0) owed, "
                "COALESCE(SUM(CASE WHEN balance<0 THEN balance ELSE 0 END),0) overdrawn, "
                "COUNT(*) users FROM users").fetchone()
        return {"owed": r["owed"], "overdrawn": r["overdrawn"], "users": r["users"]}

    def start_admin_audit(self, actor, action, target, before, ip, *, auth_type=None, request_id=None,
                          user_agent=None, event=None):
        with self._conn() as c:
            identity = c.execute("SELECT email,role FROM users WHERE id=?", (actor[5:],)).fetchone() \
                if actor.startswith("user:") else None
            email, role = identity or (None, None)
            return c.execute("""INSERT INTO admin_audit(at,actor,action,target,before_state,ip,
                actor_email,actor_role,auth_type,request_id,user_agent,event) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)""",
                (int(time.time()), actor, action, json.dumps(target), json.dumps(before), ip,
                 email, role, auth_type, request_id, user_agent, event)).lastrowid

    def finish_admin_audit(self, audit_id, status, changes, after, duration_ms=None):
        with self._conn() as c:
            c.execute("UPDATE admin_audit SET status=?,changes=?,after_state=?,duration_ms=? WHERE id=?",
                      (status, json.dumps(changes), json.dumps(after), duration_ms, audit_id))

    def list_admin_audit(self, limit=100, offset=0):
        with self._conn() as c:
            rows = [dict(row) for row in c.execute("SELECT * FROM admin_audit ORDER BY id DESC LIMIT ? OFFSET ?",
                    (max(1, min(limit, 500)), max(0, offset)))]
        from core.admin_audit import safe_action
        for row in rows:
            row["action"] = safe_action(row["action"])
            for key in ("target", "before_state", "after_state", "changes"):
                row[key] = json.loads(row[key]) if row[key] else None
        return rows

    # ---- email_verifications ----

    def add_email_verification(self, user_id, email, code, ttl=900):
        import hashlib
        now = int(time.time())
        with self._conn() as c:
            c.execute("UPDATE email_verifications SET verified_at=? WHERE user_id=? AND verified_at=0",
                      (now, user_id))
            cur = c.execute(
                "INSERT INTO email_verifications(user_id,email,code,expires_at,created_at) "
                "VALUES(?,?,?,?,?)", (user_id, email, hashlib.sha256(code.encode()).hexdigest(), now + ttl, now))
            return cur.lastrowid

    def verify_and_bind_email(self, user_id, code):
        import hashlib
        from core.security import secret_equal
        now, error = int(time.time()), None
        with self._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            proof = c.execute("SELECT * FROM email_verifications WHERE user_id=? ORDER BY id DESC LIMIT 1",
                              (user_id,)).fetchone()
            if not proof or proof["verified_at"] or proof["expires_at"] <= now or proof["attempts"] >= 5:
                error = "验证码无效或已过期，请重新获取"
            elif not secret_equal(hashlib.sha256(code.encode()).hexdigest(), proof["code"]):
                c.execute("UPDATE email_verifications SET attempts=attempts+1 WHERE id=?", (proof["id"],))
                error = "验证码不正确"
            elif c.execute("SELECT 1 FROM users WHERE email=? AND id<>?", (proof["email"], user_id)).fetchone():
                error = "该邮箱已被其他账号绑定"
            else:
                c.execute("UPDATE users SET email=?,email_verified_at=? WHERE id=?", (proof["email"], now, user_id))
                c.execute("UPDATE email_verifications SET verified_at=? WHERE id=?", (now, proof["id"]))
        if error:
            raise ValueError(error)

    def get_latest_verification(self, user_id, email):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM email_verifications WHERE user_id=? AND email=? "
                "ORDER BY id DESC LIMIT 1", (user_id, email)).fetchone())

    def get_latest_verification_by_user(self, user_id):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM email_verifications WHERE user_id=? "
                "ORDER BY id DESC LIMIT 1", (user_id,)).fetchone())

    def mark_verification_used(self, verif_id):
        with self._conn() as c:
            c.execute("UPDATE email_verifications SET verified_at=? WHERE id=?",
                      (int(time.time()), verif_id))

    # ---- password_resets ----

    def create_password_reset(self, user_id, token_hash, ttl):
        """发一张新令牌,同时作废该用户之前没用掉的:用户连点两次「发送」,
        只有最后一封邮件里的链接有效,别让早先那封也能改密码。"""
        now = int(time.time())
        with self._conn() as c:
            c.execute("UPDATE password_resets SET used_at=? "
                      "WHERE user_id=? AND used_at=0", (now, user_id))
            c.execute("INSERT INTO password_resets(user_id,token_hash,expires_at,created_at) "
                      "VALUES(?,?,?,?)", (user_id, token_hash, now + int(ttl), now))

    def consume_password_reset(self, token_hash, now=None):
        """原子占用:只有「未用且未过期」的那一行能被翻成已用。返回 user_id 或 None。
        条件更新而不是先查再改 —— 同一链接被并发点两次,只能有一次成功。"""
        now = int(now if now is not None else time.time())
        with self._conn() as c:
            row = c.execute("SELECT id,user_id FROM password_resets WHERE token_hash=?",
                            (token_hash,)).fetchone()
            if row is None:
                return None
            ok = c.execute(
                "UPDATE password_resets SET used_at=? "
                "WHERE id=? AND used_at=0 AND expires_at>?",
                (now, row["id"], now)).rowcount
            return row["user_id"] if ok else None

    def set_password(self, user_id, password_hash, now=None):
        """改密的唯一入口:同时推进 password_changed_at,让旧会话作废。"""
        now = int(now if now is not None else time.time())
        with self._conn() as c:
            c.execute("UPDATE personal_sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL", (now, user_id))
            c.execute("UPDATE users SET password_hash=?, password_changed_at=? WHERE id=?",
                      (password_hash, now, user_id))

    # ---- settings(运行时可改配置,存库) ----

    def get_setting(self, key, default=None):
        # 读取可能发生在钱包、报价或注册事务中，不能退出连接上下文提交调用方的写入。
        r = self._conn().execute("SELECT value FROM settings WHERE key=?", (key,)).fetchone()
        if r is None:
            return default
        try:
            return json.loads(r["value"])
        except Exception:
            return r["value"]

    def set_setting(self, key, value, *, transaction=None):
        sql = ("INSERT INTO settings(key,value) VALUES(?,?) "
               "ON CONFLICT(key) DO UPDATE SET value=excluded.value")
        args = (key, json.dumps(value))
        if transaction is not None:
            transaction.execute(sql, args)
            return
        with self._conn() as c:
            c.execute(sql, args)

    def delete_setting(self, key):
        """删掉一条运行时设置,让它回落到环境变量默认值。

        没有这个,「未设置」在库里就无法表达 —— 管理员想恢复默认只能往框里敲空格,
        而空串在 present-wins 语义下是「明确设为空」,两个意图会被混成一个。
        """
        with self._conn() as c:
            return c.execute("DELETE FROM settings WHERE key=?", (key,)).rowcount

    # ---- 公告已读状态(正文在 settings,已读按用户落表) ----

    def announcement_reads(self, user_id):
        """返回 {announcement_id: read_at}。"""
        with self._conn() as c:
            rows = c.execute(
                "SELECT announcement_id, read_at FROM announcement_reads "
                "WHERE user_id=?", (user_id,)).fetchall()
        return {r["announcement_id"]: r["read_at"] for r in rows}

    def mark_announcements_read(self, user_id, ann_ids, when=None):
        """标记已读。重复标记刷新 read_at —— 公告改过之后再读一次要能重新盖住
        新的 updated_at,否则红点永远消不掉。返回写入条数。"""
        ids = [str(a) for a in (ann_ids or []) if a]
        if not ids:
            return 0
        now = int(when if when is not None else time.time())
        conn = self._conn()
        with conn:
            conn.executemany(
                "INSERT INTO announcement_reads(announcement_id,user_id,read_at) "
                "VALUES(?,?,?) ON CONFLICT(announcement_id,user_id) "
                "DO UPDATE SET read_at=excluded.read_at",
                [(i, user_id, now) for i in ids])
        return len(ids)

    def drop_announcement_reads(self, ann_id):
        """公告被删除时清掉它的已读记录,不留孤儿行。"""
        with self._conn() as c:
            return c.execute("DELETE FROM announcement_reads WHERE announcement_id=?",
                             (str(ann_id),)).rowcount

    def announcement_read_count(self, ann_id):
        """读过这条公告的人数(管理端列表用)。"""
        with self._conn() as c:
            return c.execute(
                "SELECT COUNT(*) n FROM announcement_reads WHERE announcement_id=?",
                (str(ann_id),)).fetchone()["n"]

    # ---- credit_ledger(余额变动唯一入口,幂等由 idem_key 保证) ----

    def apply_credit(self, user_id, amount, reason, idem_key, meta=None, *, transaction=None, now=None):
        """单事务写流水 + 增量更新余额。返回 (ledger_row, created:bool)。
        idem_key 已存在则不重复记账,返回既有记录与 created=False。"""
        import math
        if not math.isfinite(float(amount)):
            raise ValueError("amount must be finite")
        now = int(time.time()) if now is None else now
        if transaction is not None:
            return self._apply_credit_row(transaction, user_id, amount, reason, idem_key, meta, now)
        conn = self._conn()
        with conn:  # BEGIN..COMMIT,异常回滚
            # 先拿写锁再查幂等键。原先是 SELECT → UPDATE balance → INSERT ledger,
            # 两个并发请求都可能先查到不存在,输掉唯一键竞争的那次虽会回滚加钱,
            # 却把 IntegrityError 抛到 HTTP 层。签到按钮快速双击就会偶发 500。
            conn.execute("BEGIN IMMEDIATE")
            return self._apply_credit_row(conn, user_id, amount, reason, idem_key, meta, now)

    def _apply_credit_row(self, conn, user_id, amount, reason, idem_key, meta, now):
        """所有入账共用同一条事实写入；调用方负责事务边界。"""
        existing = conn.execute("SELECT * FROM credit_ledger WHERE idem_key=?", (idem_key,)).fetchone()
        if existing is not None:
            return self._row(existing), False
        if amount < 0 and reason not in ("usage", "grant_expiry", "chargeback", "rebate_reversal", "refund"):
            b = wallet.balances(conn, user_id)
            if (reason in ("plan", "subscription") or b["reserved"] or b["frozen"] or b["gifts"]) and -amount > b["available"] + 1e-12:
                raise wallet.Conflict("可用余额不足，冻结、预占与赠款不可挪用")
        # 正编号归个人。企业使用独立的负计费编号，写入同一份幂等账本。
        account = "organizations" if user_id < 0 else "users"
        conn.execute(
            f"UPDATE {account} SET balance = COALESCE(balance,0) + ?, "
            "total_spent = COALESCE(total_spent,0) + ? WHERE id=?",
            (amount, -amount if amount < 0 and reason not in ("grant_expiry","rebate_reversal","refund","chargeback") else 0, abs(user_id)))
        row = conn.execute(f"SELECT balance,total_spent FROM {account} WHERE id=?", (abs(user_id),)).fetchone()
        if user_id < 0 and not row:
            raise wallet.Conflict("企业钱包不存在")
        import math
        if row and not all(math.isfinite(float(row[key] or 0)) for key in ("balance", "total_spent")):
            raise ValueError("resulting balance and total_spent must be finite")
        balance_after = row["balance"] if row else None
        cur = conn.execute(
            "INSERT INTO credit_ledger(user_id,amount,reason,idem_key,meta,balance_after,created_at) "
            "VALUES(?,?,?,?,?,?,?)", (user_id, amount, reason, idem_key,
             json.dumps(meta, ensure_ascii=False) if meta is not None else None, balance_after, now))
        return self._row(conn.execute("SELECT * FROM credit_ledger WHERE id=?", (cur.lastrowid,)).fetchone()), True

    def get_ledger_by_idem(self, idem_key):
        with self._conn() as c:
            row = c.execute(
                "SELECT * FROM credit_ledger WHERE idem_key=?", (idem_key,)).fetchone()
        return self._row(row)

    def list_ledger(self, user_id, limit=100, offset=0, reason=None, *, with_count=False):
        sql = " FROM credit_ledger WHERE user_id=?"
        args = [user_id]
        if reason:
            sql += " AND reason=?"
            args.append(reason)
        with self._conn() as c:
            if with_count:
                c.execute("BEGIN")
                total = c.execute("SELECT count(*)" + sql, args).fetchone()[0]
            rows = c.execute("SELECT *" + sql + " ORDER BY id DESC LIMIT ? OFFSET ?", (*args, limit, offset))
            entries = [self._row(r) for r in rows]
            return {"entries": entries, "total": total} if with_count else entries

    def ledger_sum(self, user_id, reason=None, since=0):
        q = ("SELECT COALESCE(SUM(amount),0) s FROM credit_ledger "
             "WHERE user_id=? AND created_at>=?")
        args = [user_id, since]
        if reason:
            q += " AND reason=?"
            args.append(reason)
        with self._conn() as c:
            return c.execute(q, args).fetchone()["s"] or 0.0

    def count_ledger(self, user_id, reason=None):
        """某用户某类流水有几笔。共享 Key 的每人上限按这个数判 —— 走流水而不是
        另建一张表:奖励本来就是流水的一行,数一遍就是事实,不必再存一份可能对不上。"""
        q = "SELECT COUNT(*) n FROM credit_ledger WHERE user_id=?"
        args = [user_id]
        if reason:
            q += " AND reason=?"
            args.append(reason)
        with self._conn() as c:
            return c.execute(q, args).fetchone()["n"]

    # ---- redeem_codes ----

    def create_code(self, code, value, type="balance", expires_at=0, notes=None, *, transaction=None):
        now = int(time.time())
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            cur = c.execute(
                "INSERT INTO redeem_codes(code,type,value,status,expires_at,notes,created_at) "
                "VALUES(?,?,?,?,?,?,?)",
                (code, type, value, "unused", expires_at, notes, now))
            return cur.lastrowid

    def get_code(self, code, *, transaction=None):
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            return self._row(c.execute(
                "SELECT * FROM redeem_codes WHERE code=?", (code,)).fetchone())

    def claim_code(self, code, user_id, *, transaction=None):
        """原子占用:仅当 status='unused' 时置为 used。返回是否抢到(rowcount==1)。

        user_id 允许为 None —— 给「码先占位、用户后建」的流程留口子。当前唯一调用方
        (core/redeem.py)在调用时已有用户 id,这个口子暂时用不到。
        """
        now = int(time.time())
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            return c.execute(
                "UPDATE redeem_codes SET status='used', used_by=?, used_at=? "
                "WHERE code=? AND status='unused' AND (expires_at IS NULL OR expires_at=0 OR expires_at>=?)",
                (user_id, now, code, now)).rowcount == 1

    def code_records(self, *, status, kind, state, q, user_id, code_id, source, since, until, limit, offset):
        # 充值订单内部占用的码不能再用于手动兑换。聚合旧订单避免重复引用放大统计。
        sql = """SELECT r.*,u.email AS used_email,o.out_trade_no,o.order_id,o.n IS NOT NULL AS internal,
            CASE WHEN r.status='unused' AND r.expires_at<>0 AND r.expires_at<? THEN 'expired'
                 WHEN r.status='unused' AND o.n IS NOT NULL THEN 'reserved'
                 WHEN r.status='unused' THEN 'usable' ELSE r.status END AS state
            FROM redeem_codes r LEFT JOIN users u ON u.id=r.used_by
            LEFT JOIN (SELECT recharge_code,count(*) n,CASE WHEN count(*)=1 THEN min(id) END order_id,
                       CASE WHEN count(*)=1 THEN min(out_trade_no) END out_trade_no
                       FROM orders WHERE recharge_code IS NOT NULL GROUP BY recharge_code) o ON o.recharge_code=r.code
            WHERE 1=1"""
        args = [int(time.time())]
        for col, value in (("r.type", kind), ("r.status", status), ("r.used_by", user_id), ("r.id", code_id)):
            if value:
                sql += " AND " + col + "=?"
                args.append(value)
        if source:
            sql += " AND o.n IS " + ("NULL" if source == "manual" else "NOT NULL")
        if q:
            sql += """ AND (instr(upper(r.code),upper(?)) OR instr(r.notes,?) OR instr(lower(u.email),lower(?))
                       OR CAST(r.id AS TEXT)=? OR o.out_trade_no=?)"""
            args.extend([q] * 5)
        if since:
            sql += " AND r.created_at>=?"
            args.append(since)
        if until:
            sql += " AND r.created_at<?"
            args.append(until)
        records = " FROM (" + sql + ") x"
        if state:
            records += " WHERE x.state=?"
            args.append(state)
        with self._conn() as c:
            c.execute("BEGIN")
            stats = dict(c.execute("""SELECT count(*) total,count(CASE WHEN state='usable' THEN 1 END) usable,
                count(CASE WHEN state='used' THEN 1 END) used,count(CASE WHEN state='expired' THEN 1 END) expired,
                count(CASE WHEN state='disabled' THEN 1 END) disabled,
                COALESCE(sum(CASE WHEN state='used' THEN value END),0) used_value""" + records, args).fetchone())
            page = "SELECT x.*" + records + " ORDER BY x.id DESC LIMIT ? OFFSET ?"
            rows = c.execute("""SELECT x.*,l.id ledger_id FROM (""" + page + """) x
                LEFT JOIN credit_ledger l ON x.type='balance' AND x.status='used' AND l.user_id=x.used_by
                AND ((NOT x.internal AND l.reason='redeem' AND l.idem_key='redeem:'||x.code)
                  OR (x.out_trade_no IS NOT NULL AND l.reason='recharge' AND l.idem_key='recharge:'||x.out_trade_no))
                ORDER BY x.id DESC""", (*args, limit, offset))
            return dict(stats, codes=[dict(r) for r in rows])

    def ledger_records(self, *, user_id, entry_id, reason, direction, q, since, until, limit, offset):
        sql = """ FROM credit_ledger l LEFT JOIN users u ON u.id=l.user_id AND l.user_id>0
                  LEFT JOIN organizations g ON g.id=-l.user_id AND l.user_id<0 WHERE 1=1"""
        args = []
        for col, value in (("l.user_id", user_id), ("l.reason", reason), ("l.id", entry_id)):
            if value:
                sql += " AND " + col + "=?"
                args.append(value)
        if direction:
            sql += " AND l.amount" + {"in": ">0", "out": "<0", "zero": "=0"}[direction]
        if since:
            sql += " AND l.created_at>=?"
            args.append(since)
        if until:
            sql += " AND l.created_at<?"
            args.append(until)
        if q:
            sql += """ AND (CAST(l.id AS TEXT)=? OR instr(lower(u.email),lower(?)) OR instr(g.name,?)
                OR (CASE WHEN json_valid(l.meta) THEN
                      json_extract(l.meta,'$.request_id')=? OR json_extract(l.meta,'$.out_trade_no')=? END)
                OR (l.reason='recharge' AND l.idem_key='recharge:'||?)
                OR (CASE WHEN json_valid(l.meta) THEN json_extract(l.meta,'$.order_id') END
                    IN (SELECT id FROM orders WHERE out_trade_no=?)))"""
            args.extend([q] * 7)
        with self._conn() as c:
            c.execute("BEGIN")
            stats = dict(c.execute("""SELECT count(*) total,
                COALESCE(sum(CASE WHEN l.amount>0 THEN l.amount END),0) income,
                COALESCE(sum(CASE WHEN l.amount<0 THEN -l.amount END),0) expense,
                COALESCE(sum(l.amount),0) net""" + sql, args).fetchone())
            page = """SELECT l.*,COALESCE(u.email,g.name) account""" + sql + " ORDER BY l.id DESC LIMIT ? OFFSET ?"
            rows = c.execute("""SELECT x.*,r.id redeemed_id,o.out_trade_no linked_number FROM (""" + page + """) x
                LEFT JOIN redeem_codes r ON x.reason='redeem' AND x.idem_key LIKE 'redeem:%'
                    AND r.code=substr(x.idem_key,8) AND r.used_by=x.user_id
                LEFT JOIN orders o ON o.id=CASE WHEN json_valid(x.meta) THEN json_extract(x.meta,'$.order_id') END
                ORDER BY x.id DESC""", (*args, limit, offset))
            entries = []
            for row in rows:
                item = dict(row)
                raw = item.pop("meta")
                key = item.pop("idem_key")
                try:
                    meta = json.loads(raw or "{}")
                except ValueError:
                    meta = {}
                keys = ("request_id", "out_trade_no", "order_id", "log_id", "model", "source_user_id", "grant_id", "case_id",
                        "kind", "inviter_id", "rule", "rebate_id", "reviewer", "change_id", "code_id",
                        "seat_member_id", "seat_user_id")
                item["reference"] = ref = {k: meta[k] for k in keys if isinstance(meta, dict)
                                           and isinstance(meta.get(k), (int, str))}
                if item["reason"] == "affiliate" and ref.get("kind") == "revshare":
                    rate = meta.get("rate")
                    if type(rate) in (float, int) and 0 <= rate <= 1:
                        ref["consumption_percent"] = round(rate * 100, 8)
                    if type(meta.get("consumption_revision")) is int:
                        ref["consumption_revision"] = meta["consumption_revision"]
                if isinstance(meta, dict) and item["reason"] in {"admin", "grant", "adjust", "compensate"}:
                    for k in ("by", "actor", "notes", "reason"):
                        if isinstance(meta.get(k), (int, str)):
                            ref[k] = meta[k]
                if item["linked_number"]:
                    ref["out_trade_no"] = item["linked_number"]
                if item["reason"] == "recharge" and key.startswith("recharge:"):
                    ref.setdefault("out_trade_no", key[9:])
                if item["redeemed_id"]:
                    ref["code_id"] = item["redeemed_id"]
                item.pop("linked_number")
                item.pop("redeemed_id")
                entries.append(item)
            return dict(stats, entries=entries)

    def list_codes(self, status=None, type=None, limit=100, offset=0):
        q, args = "SELECT * FROM redeem_codes WHERE 1=1", []
        if status:
            q += " AND status=?"
            args.append(status)
        if type:
            q += " AND type=?"
            args.append(type)
        q += " ORDER BY id DESC LIMIT ? OFFSET ?"
        args += [limit, offset]
        with self._conn() as c:
            return [self._row(r) for r in c.execute(q, args).fetchall()]

    def disable_code(self, code):
        with self._conn() as c:
            return c.execute(
                "UPDATE redeem_codes SET status='disabled' "
                "WHERE code=? AND status='unused'", (code,)).rowcount

    # ---- orders ----

    def create_order(self, user_id, out_trade_no, amount, provider,
                     expires_at=0, recharge_code=None, *, transaction=None):
        now = int(time.time())
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            cur = c.execute(
                "INSERT INTO orders(user_id,out_trade_no,amount,provider,status,"
                "recharge_code,expires_at,created_at) VALUES(?,?,?,?,?,?,?,?)",
                (user_id, out_trade_no, amount, provider, "pending",
                 recharge_code, expires_at, now))
            return cur.lastrowid

    def fail_order(self, out_trade_no):
        """建单后渠道发起支付失败:标 failed,别留无主 pending 单。
        仍允许被迟到的合法回调救回(mark_order_paid 收 failed)。"""
        with self._conn() as c:
            return c.execute(
                "UPDATE orders SET status='failed' "
                "WHERE out_trade_no=? AND status='pending'",
                (out_trade_no,)).rowcount == 1

    def set_order_pay_amount_cny(self, out_trade_no, cny, merchant_id=None):
        """冻结应收人民币。渠道算出金额后回写一次,此后不再变 —— 汇率改了也不动在途单。"""
        with self._conn() as c:
            return c.execute(
                "UPDATE orders SET pay_amount_cny=?,pay_merchant_id=? WHERE out_trade_no=? "
                "AND status='pending' AND pay_amount_cny IS NULL",
                (float(cny), merchant_id, out_trade_no)).rowcount == 1

    def get_order(self, order_id):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM orders WHERE id=?", (order_id,)).fetchone())

    def get_order_by_trade_no(self, out_trade_no):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM orders WHERE out_trade_no=?", (out_trade_no,)).fetchone())

    def mark_order_paid(self, out_trade_no, payment_trade_no=None, pay_amount=None, *, transaction=None):
        """条件更新:仅 pending/expired/failed → paid。rowcount==0 表示已处理过。"""
        now = int(time.time())
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            return c.execute(
                "UPDATE orders SET status='paid', payment_trade_no=?, pay_amount=?, "
                "paid_at=? WHERE out_trade_no=? AND status IN ('pending','expired','failed')",
                (payment_trade_no, pay_amount, now, out_trade_no)).rowcount == 1

    def acquire_order_lease(self, out_trade_no):
        """paid → recharging 并递增 lease_version(乐观锁)。返回新版本号或 None。"""
        with self._conn() as c:
            ok = c.execute(
                "UPDATE orders SET status='recharging', lease_version=lease_version+1 "
                "WHERE out_trade_no=? AND status='paid'", (out_trade_no,)).rowcount
            if not ok:
                return None
            r = c.execute("SELECT lease_version FROM orders WHERE out_trade_no=?",
                          (out_trade_no,)).fetchone()
            return r["lease_version"] if r else None

    def complete_order(self, out_trade_no, lease_version, *, transaction=None):
        """recharging + 版本匹配 → completed。防并发下重复完成。"""
        now = int(time.time())
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            return c.execute(
                "UPDATE orders SET status='completed', completed_at=? "
                "WHERE out_trade_no=? AND status='recharging' AND lease_version=?",
                (now, out_trade_no, lease_version)).rowcount == 1

    _ONLY_TOPUPS = (" AND NOT EXISTS (SELECT 1 FROM checkout_quotes q WHERE q.order_id=orders.id"
                    " AND q.version_id IS NOT NULL)")

    def list_orders(self, user_id=None, status=None, limit=100, offset=0, *, recharge_only=False):
        q, args = "SELECT * FROM orders WHERE 1=1", []
        if recharge_only:
            q += self._ONLY_TOPUPS
        if user_id is not None:
            q += " AND user_id=?"
            args.append(user_id)
        if status:
            q += " AND status=?"
            args.append(status)
        q += " ORDER BY id DESC LIMIT ? OFFSET ?"
        args += [limit, offset]
        with self._conn() as c:
            return [self._row(r) for r in c.execute(q, args).fetchall()]

    def expire_orders(self, before_ts):
        with self._conn() as c:
            return c.execute(
                "UPDATE orders SET status='expired' "
                "WHERE status='pending' AND expires_at>0 AND expires_at<?",
                (before_ts,)).rowcount

    def release_stale_leases(self, before_ts):
        """recharging 是毫秒级的中间态。付款时间早于 before_ts 还停在这个状态,
        只能是 fulfil 跑到一半进程死了 —— 翻回 paid 让对账重做。lease_version 在
        重新抢占时会再加一,原先那个僵尸执行流即便还活着也过不了 complete 的版本校验。"""
        with self._conn() as c:
            return c.execute(
                "UPDATE orders SET status='paid' "
                "WHERE status='recharging' AND paid_at IS NOT NULL AND paid_at<?",
                (before_ts,)).rowcount

    # ---- channels(数据渠道) ----

    CHANNEL_FIELDS = ("type", "video_specs", "base_url", "chat_path", "models", "model_map",
                      "headers", "timeout", "key_concurrency", "notes")

    def list_channels(self):
        with self._conn() as c:
            return [self._row(r) for r in c.execute(
                "SELECT * FROM channels ORDER BY name").fetchall()]

    def get_channel(self, name):
        with self._conn() as c:
            return self._row(c.execute("SELECT * FROM channels WHERE name=?",
                                       (name,)).fetchone())

    def create_channel(self, name, *, shared_key=False, transaction=None, **fields):
        now = int(time.time())
        data = {k: v for k, v in fields.items() if k in self.CHANNEL_FIELDS}
        for k in ("models", "model_map", "headers", "video_specs"):
            if k in data and data[k] is not None and not isinstance(data[k], str):
                data[k] = json.dumps(data[k], ensure_ascii=False)
        cols = ["name", "shared_key"] + list(data) + ["created_at", "updated_at"]
        vals = [name, int(shared_key)] + list(data.values()) + [now, now]
        sql = f"INSERT INTO channels({','.join(cols)}) VALUES({','.join('?' * len(cols))})"
        if transaction is not None:
            return transaction.execute(sql, vals).lastrowid
        with self._conn() as c:
            return c.execute(sql, vals).lastrowid

    def update_channel(self, name, **fields):
        data = {k: v for k, v in fields.items() if k in self.CHANNEL_FIELDS}
        if not data:
            return False
        for k in ("models", "model_map", "headers", "video_specs"):
            if k in data and data[k] is not None and not isinstance(data[k], str):
                data[k] = json.dumps(data[k], ensure_ascii=False)
        data["updated_at"] = int(time.time())
        sets = ",".join(f"{k}=?" for k in data)
        with self._conn() as c:
            return c.execute(f"UPDATE channels SET {sets} WHERE name=?",
                             list(data.values()) + [name]).rowcount == 1

    def delete_channel_config(self, name):
        with self._conn() as c:
            c.execute("DELETE FROM model_status WHERE channel=?", (name,))
            return c.execute("DELETE FROM channels WHERE name=?", (name,)).rowcount == 1

    # ---- model_status(模型状态巡检,追加式历史) ----

    def add_model_status(self, channel, model, ok, latency_ms=0, ttft_ms=None,
                         error=None, checked_at=None):
        with self._conn() as c:
            at = int(checked_at or time.time())
            probe = c.execute(
                "INSERT INTO model_status(channel,model,ok,latency_ms,ttft_ms,"
                "error,checked_at) VALUES(?,?,?,?,?,?,?)",
                (channel, model, int(ok), int(latency_ms or 0),
                 int(ttft_ms) if ttft_ms else None,
                 (str(error)[:500] if error else None),
                 at))
            return incidents.observe(c, channel, model, probe.lastrowid, at, int(ok),
                                     int(latency_ms or 0), int(ttft_ms or 0))

    def latest_model_status(self, channel=None):
        """每个 (channel, model) 的最近一行。channel 给定时只看该渠道。"""
        sql = ("SELECT * FROM (SELECT *, ROW_NUMBER() OVER "
               "(PARTITION BY channel, model ORDER BY checked_at DESC, id DESC) rn "
               "FROM model_status")
        args = []
        if channel:
            sql += " WHERE channel=?"
            args.append(channel)
        sql += ") WHERE rn=1 ORDER BY channel, model"
        with self._conn() as c:
            return [self._row(r) for r in c.execute(sql, args).fetchall()]

    def history_model_status(self, since):
        """最近 7 天的原始检测行(状态条按天聚合用)。"""
        with self._conn() as c:
            return [self._row(r) for r in c.execute(
                "SELECT * FROM model_status WHERE checked_at>=? ORDER BY checked_at",
                (int(since),)).fetchall()]

    def get_model_status(self, channel, model):
        with self._conn() as c:
            return self._row(c.execute(
                "SELECT * FROM model_status WHERE channel=? AND model=? "
                "ORDER BY checked_at DESC, id DESC LIMIT 1",
                (channel, model)).fetchone())

    def prune_model_status(self, before):
        with self._conn() as c:
            return c.execute("DELETE FROM model_status WHERE checked_at<?",
                             (int(before),)).rowcount

    # ---- model_pricing ----

    PRICING_FIELDS = (
        "model_pattern", "group_id", "billing_mode", "input_price", "output_price",
        "cache_read_price", "cache_write_price", "per_request_price",
        "long_threshold", "long_input_price", "long_output_price",
        "long_cache_read_price", "long_cache_write_price", "price_rules", "notes")

    def upsert_pricing(self, model_pattern, group_id=None, *, transaction=None, **fields):
        """按 (model_pattern, group_id) upsert。未给的字段保持原值(新建时取默认)。"""
        now = int(time.time())
        allowed = {k: v for k, v in fields.items() if k in self.PRICING_FIELDS}
        if "price_rules" in allowed:
            allowed["price_rules"] = json.dumps(allowed["price_rules"], allow_nan=False)
        cols = ["model_pattern", "group_id"] + list(allowed)
        vals = [model_pattern, group_id] + list(allowed.values())
        placeholders = ",".join("?" for _ in cols)
        updates = ",".join(f"{k}=excluded.{k}" for k in allowed)
        updates = (updates + "," if updates else "") + "updated_at=excluded.updated_at"
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            c.execute(
                f"INSERT INTO model_pricing({','.join(cols)},updated_at) "
                f"VALUES({placeholders},?) "
                f"ON CONFLICT(model_pattern, IFNULL(group_id,-1)) DO UPDATE SET {updates}",
                vals + [now])
            r = c.execute(
                "SELECT id FROM model_pricing WHERE model_pattern=? "
                "AND IFNULL(group_id,-1)=IFNULL(?,-1)",
                (model_pattern, group_id)).fetchone()
            return r["id"] if r else None

    def list_pricing(self, group_id="__all__"):
        """group_id 传 None 只取全局;传具体 id 只取该组;默认取全部。"""
        if group_id == "__all__":
            q, args = "SELECT * FROM model_pricing ORDER BY model_pattern", []
        elif group_id is None:
            q, args = ("SELECT * FROM model_pricing WHERE group_id IS NULL "
                       "ORDER BY model_pattern"), []
        else:
            q, args = ("SELECT * FROM model_pricing WHERE group_id=? "
                       "ORDER BY model_pattern"), [group_id]
        with self._conn() as c:
            return [self._row(r) for r in c.execute(q, args).fetchall()]

    def delete_pricing(self, pricing_id, *, transaction=None):
        with (nullcontext(transaction) if transaction is not None else self._conn()) as c:
            return c.execute("DELETE FROM model_pricing WHERE id=?",
                             (pricing_id,)).rowcount

