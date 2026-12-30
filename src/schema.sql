-- Empty SQLite baseline, including the legacy gateway's indexes and constraints.
CREATE TABLE accounts (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    channel     TEXT NOT NULL,              -- 来源渠道名
    identity    TEXT NOT NULL,              -- 唯一标识 (email 等)
    secret      TEXT,                       -- 凭证 json (password/vendor 等)
    token       TEXT,                       -- 缓存的 access token
    token_exp   INTEGER DEFAULT 0,          -- token 过期 unix 时间
    balance     REAL,                       -- 余额/额度
    status      TEXT DEFAULT 'unchecked',
    meta        TEXT,                       -- 额外信息 json
    created_at  INTEGER,
    updated_at  INTEGER,
    last_check  INTEGER DEFAULT 0, name TEXT DEFAULT '', account_type TEXT DEFAULT '', priority INTEGER DEFAULT 50, concurrency INTEGER DEFAULT 0, rate_multiplier REAL DEFAULT 1, group_ids TEXT DEFAULT '[]', account_expires_at INTEGER DEFAULT 0, auto_pause_on_expired INTEGER DEFAULT 1, temp_until INTEGER DEFAULT 0, temp_reason TEXT DEFAULT '', last_used_at INTEGER DEFAULT 0, last_error TEXT DEFAULT '', proxy_id INTEGER, quota_limit REAL DEFAULT 0, quota_daily_limit REAL DEFAULT 0, quota_weekly_limit REAL DEFAULT 0, quota_reset_at INTEGER DEFAULT 0, quota_reset_log_id INTEGER DEFAULT 0, base_rpm INTEGER DEFAULT 0, window_cost_limit REAL DEFAULT 0, upstream_until INTEGER DEFAULT 0, upstream_reason TEXT DEFAULT '',
    UNIQUE(channel, identity)
);

CREATE TABLE admin_audit (
            id INTEGER PRIMARY KEY, at INTEGER NOT NULL, actor TEXT NOT NULL,
            action TEXT NOT NULL, target TEXT, before_state TEXT, after_state TEXT,
            changes TEXT, ip TEXT, status INTEGER NOT NULL DEFAULT 0, actor_email TEXT, actor_role TEXT, auth_type TEXT, request_id TEXT, user_agent TEXT, duration_ms INTEGER, event TEXT);

CREATE TABLE announcement_reads (
    announcement_id TEXT NOT NULL,
    user_id         INTEGER NOT NULL,
    read_at         INTEGER NOT NULL,
    PRIMARY KEY (announcement_id, user_id)
);

CREATE TABLE api_keys (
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
    route_group_id INTEGER REFERENCES groups(id), -- NULL follows the account or plan
    created_at    INTEGER,
    FOREIGN KEY(user_id) REFERENCES users(id)
);

CREATE TABLE case_audit(
 id INTEGER PRIMARY KEY,case_id INTEGER NOT NULL,actor INTEGER NOT NULL,staff INTEGER NOT NULL,
 action TEXT NOT NULL, result TEXT NOT NULL, at INTEGER NOT NULL);

CREATE TABLE case_events(
 id INTEGER PRIMARY KEY,case_id INTEGER NOT NULL,actor INTEGER NOT NULL, staff INTEGER NOT NULL,
 private INTEGER NOT NULL, action TEXT NOT NULL, note TEXT NOT NULL, previous TEXT NOT NULL,
 state TEXT NOT NULL, details TEXT NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE case_files(
 event_id INTEGER PRIMARY KEY,name TEXT NOT NULL, digest TEXT NOT NULL, size INTEGER NOT NULL, content BLOB NOT NULL);

CREATE TABLE case_notices(
 case_id INTEGER PRIMARY KEY,address_hash TEXT NOT NULL);

CREATE TABLE case_topics(
 case_id INTEGER PRIMARY KEY,topic TEXT NOT NULL);

CREATE TABLE case_views(
 case_id INTEGER NOT NULL,user_id INTEGER NOT NULL,staff INTEGER NOT NULL,last_event INTEGER NOT NULL,
 PRIMARY KEY(case_id,user_id,staff));

CREATE TABLE catalog_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    actor_id INTEGER NOT NULL,
    before_json TEXT,
    after_json TEXT,
    created_at INTEGER NOT NULL
);

CREATE TABLE channels (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    type        TEXT NOT NULL DEFAULT 'openai',   -- openai / image / video / speech / 反代插件 ID
    base_url    TEXT NOT NULL,                    -- 如 https://api.example.com/v1
    chat_path   TEXT DEFAULT '/chat/completions',
    video_specs TEXT,                             -- 可选的分辨率与秒数组合
    models      TEXT,                             -- JSON 数组:对外模型名
    model_map   TEXT,                             -- JSON 对象:对外名 → 上游名
    headers     TEXT,                             -- JSON 对象:额外请求头
    param_override TEXT,                          -- JSON 对象:转发前合并进请求体(禁 model/stream)
    timeout     INTEGER DEFAULT 0,                -- 秒,0 = 用 BITAPI_TIMEOUT
    key_concurrency INTEGER DEFAULT 0,            -- 每个号同时处理的请求上限,0=不限
    shared_key INTEGER NOT NULL DEFAULT 0,         -- 用户自建的共享 Key 渠道
    notes       TEXT,
    created_at  INTEGER,
    updated_at  INTEGER
);

CREATE TABLE checkout_quotes(
 token TEXT PRIMARY KEY, user_id INTEGER NOT NULL, kind TEXT NOT NULL, version_id INTEGER,
 subscription_id INTEGER, previous INTEGER, terms TEXT NOT NULL, created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL, order_id INTEGER UNIQUE, pay_url TEXT, cancelled_at INTEGER);

CREATE TABLE checkout_rules(
 id INTEGER PRIMARY KEY, spec TEXT NOT NULL, actor INTEGER NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE credit_ledger (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL,
    amount        REAL NOT NULL,          -- 正=入账,负=扣费
    reason        TEXT NOT NULL,          -- recharge|redeem|affiliate|admin|usage|...
    idem_key      TEXT NOT NULL UNIQUE,   -- 幂等键,重复写入静默返回既有记录
    meta          TEXT,                   -- JSON 附加信息(订单号/来源用户等)
    balance_after REAL,
    created_at    INTEGER
);

CREATE TABLE customer_subscriptions(
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, family TEXT NOT NULL, current_period INTEGER,
 auto_renew INTEGER NOT NULL DEFAULT 0, overage INTEGER NOT NULL DEFAULT 0);

CREATE TABLE delivery_log(
 id INTEGER PRIMARY KEY,kind TEXT NOT NULL,recipient TEXT NOT NULL,ref TEXT NOT NULL,
 target_id INTEGER,state TEXT NOT NULL,attempts INTEGER NOT NULL,updated_at INTEGER NOT NULL,
 UNIQUE(kind,ref,recipient));

CREATE TABLE email_verifications (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL,
    email        TEXT NOT NULL,
    code         TEXT NOT NULL,
    expires_at   INTEGER,
    verified_at  INTEGER DEFAULT 0,
    created_at   INTEGER
, attempts INTEGER NOT NULL DEFAULT 0);

CREATE TABLE gpt_actions (
                    request_id TEXT PRIMARY KEY, account_id INTEGER NOT NULL,
                    admin_id INTEGER NOT NULL, action TEXT NOT NULL, state TEXT NOT NULL,
                    created_at INTEGER NOT NULL, intent TEXT NOT NULL, result TEXT
                );

CREATE TABLE groups (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    name              TEXT NOT NULL UNIQUE,
    rate_multiplier   REAL DEFAULT 1.0,
    supported_models  TEXT,            -- JSON: ["kg-*","xxx-yyy",...] 支持前缀通配
    key_access        TEXT NOT NULL DEFAULT 'assigned',
    key_user_ids      TEXT NOT NULL DEFAULT '[]',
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

CREATE TABLE incident_events (
    id INTEGER PRIMARY KEY, incident_id INTEGER NOT NULL, action TEXT NOT NULL, at INTEGER NOT NULL,
    actor_id INTEGER, note TEXT NOT NULL DEFAULT '', delivery TEXT);

CREATE TABLE mock_returns(execution TEXT PRIMARY KEY, reply TEXT NOT NULL);

CREATE TABLE model_pricing (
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
, price_rules TEXT NOT NULL DEFAULT '{}');

CREATE TABLE model_status (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    channel     TEXT NOT NULL,
    model       TEXT NOT NULL,
    ok          INTEGER NOT NULL,
    latency_ms  INTEGER DEFAULT 0,
    ttft_ms     INTEGER,
    error       TEXT,
    checked_at  INTEGER NOT NULL
);

CREATE TABLE order_rebates(
 id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL UNIQUE, owner INTEGER NOT NULL, revision INTEGER NOT NULL,
 amount REAL NOT NULL, rate REAL NOT NULL, created_at INTEGER NOT NULL,
 ledger_id INTEGER, transferred_at INTEGER, refund_ref TEXT UNIQUE, reversed_at INTEGER, reversal_ledger INTEGER);

CREATE TABLE orders (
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

CREATE TABLE org_keys(
 id INTEGER PRIMARY KEY AUTOINCREMENT,org_id INTEGER NOT NULL,project_id INTEGER NOT NULL,issuer INTEGER NOT NULL,
 holder INTEGER,service_id INTEGER,prefix TEXT UNIQUE NOT NULL,mac TEXT UNIQUE NOT NULL,name TEXT NOT NULL,
 status TEXT NOT NULL,expires_at INTEGER NOT NULL,created_at INTEGER NOT NULL,last_used_at INTEGER,
 used_quota REAL NOT NULL DEFAULT 0,submission TEXT NOT NULL, UNIQUE(issuer,submission),
 CHECK((holder IS NULL)<>(service_id IS NULL)));

CREATE TABLE org_members(
 org_id INTEGER NOT NULL REFERENCES organizations(id),user_id INTEGER NOT NULL REFERENCES users(id),
 role TEXT NOT NULL,joined INTEGER NOT NULL,ended INTEGER, PRIMARY KEY(org_id,user_id));

CREATE TABLE org_orders(
 order_id INTEGER PRIMARY KEY,org_id INTEGER NOT NULL,actor INTEGER NOT NULL,offer_id INTEGER,
 payer TEXT NOT NULL,registration TEXT NOT NULL,submission TEXT NOT NULL, UNIQUE(org_id,submission));

CREATE TABLE org_receipts(
 id INTEGER PRIMARY KEY,reference TEXT UNIQUE NOT NULL,payer TEXT NOT NULL,registration TEXT NOT NULL,
 amount REAL NOT NULL,kind TEXT NOT NULL,state TEXT NOT NULL,created_at INTEGER NOT NULL,actor INTEGER NOT NULL,
 order_id INTEGER UNIQUE,resolved INTEGER,resolver INTEGER,note TEXT);

CREATE TABLE organizations(
 id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, registration TEXT NOT NULL UNIQUE,
 group_id INTEGER NOT NULL REFERENCES groups(id), balance REAL NOT NULL DEFAULT 0,total_spent REAL NOT NULL DEFAULT 0,
 origin TEXT NOT NULL,created_at INTEGER NOT NULL,revision INTEGER NOT NULL DEFAULT 1);

CREATE TABLE password_resets (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL,
    token_hash  TEXT NOT NULL UNIQUE,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER DEFAULT 0,
    created_at  INTEGER NOT NULL,
    FOREIGN KEY(user_id) REFERENCES users(id)
);

CREATE TABLE payment_cancellations(order_id INTEGER PRIMARY KEY,user_id INTEGER,at INTEGER);

CREATE TABLE payment_checks(
 id INTEGER PRIMARY KEY, provider TEXT NOT NULL, trade_no TEXT, out_trade_no TEXT,
 unit TEXT, amount TEXT, reason TEXT NOT NULL, origin TEXT NOT NULL,
 created_at INTEGER NOT NULL, reviewer INTEGER, note TEXT, reviewed_at INTEGER);

CREATE TABLE personal_events (
    id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, actor_id INTEGER NOT NULL,
    action TEXT NOT NULL, item TEXT NOT NULL, at INTEGER NOT NULL);

CREATE TABLE personal_sessions (
    sid TEXT PRIMARY KEY, user_id INTEGER NOT NULL, device TEXT NOT NULL, issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL, revoked_at INTEGER, login_network TEXT,
    login_method TEXT, last_active_at INTEGER);

CREATE TABLE pool_proxies (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
                    url TEXT NOT NULL UNIQUE, enabled INTEGER NOT NULL DEFAULT 1
                );

CREATE TABLE pool_proxy_info (
                    proxy_id INTEGER PRIMARY KEY, region TEXT, exit_ip TEXT, expires_at INTEGER,
                    created_at INTEGER, checked_at INTEGER, latency_ms INTEGER, http_status INTEGER,
                    ok INTEGER, message TEXT
                );

CREATE TABLE pool_test_plans (
                    account_id INTEGER PRIMARY KEY, model TEXT NOT NULL,
                    interval_seconds INTEGER NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
                    next_run INTEGER NOT NULL, last_run INTEGER, last_result TEXT
                );

CREATE TABLE pool_test_results (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, account_id INTEGER NOT NULL,
                    created_at INTEGER NOT NULL, model TEXT NOT NULL, result TEXT NOT NULL
                );

CREATE TABLE portal_terms (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, content TEXT NOT NULL, language TEXT NOT NULL,
    active INTEGER NOT NULL, actor_id INTEGER NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE rebate_recoveries(
 order_id INTEGER NOT NULL,case_id INTEGER NOT NULL,amount REAL NOT NULL,ledger_id INTEGER,
 PRIMARY KEY(order_id,case_id));

CREATE TABLE redeem_codes (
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

CREATE TABLE referral_codes(code TEXT PRIMARY KEY, owner INTEGER NOT NULL, active INTEGER NOT NULL);

CREATE TABLE referral_rules(
 id INTEGER PRIMARY KEY, owner INTEGER NOT NULL, trigger TEXT NOT NULL, rate REAL,
 actor INTEGER NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE referral_tasks(
 invitee INTEGER PRIMARY KEY, owner INTEGER NOT NULL, revision INTEGER NOT NULL,
 spec TEXT NOT NULL, trigger TEXT NOT NULL, created_at INTEGER NOT NULL,
 result TEXT NOT NULL DEFAULT 'waiting', usage_id INTEGER, ledger_id INTEGER);

CREATE TABLE referral_terms(revision INTEGER PRIMARY KEY, spec TEXT NOT NULL);

CREATE TABLE registration_codes (
    email       TEXT PRIMARY KEY,
    code_hash   TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    sent        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE registration_sms (
    phone_hash  TEXT PRIMARY KEY,
    proof       TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    sent        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE sales_listings(
 kind TEXT NOT NULL, code TEXT NOT NULL, version_id INTEGER NOT NULL, revision INTEGER NOT NULL,
 enabled INTEGER NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(kind,code));

CREATE TABLE sales_versions(
 id INTEGER PRIMARY KEY, kind TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL,
 spec TEXT NOT NULL, author INTEGER NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE service_cases(
 id INTEGER PRIMARY KEY,kind TEXT NOT NULL, user_id INTEGER, creator INTEGER NOT NULL,
 title TEXT NOT NULL, category TEXT NOT NULL, statement TEXT NOT NULL, expected TEXT NOT NULL,
 order_no TEXT, request_id TEXT, external_ref TEXT, parent_id INTEGER, evidence TEXT NOT NULL,
 state TEXT NOT NULL, assignee INTEGER, priority TEXT NOT NULL DEFAULT 'normal',
 revision INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);

CREATE TABLE service_decisions(
 case_id INTEGER PRIMARY KEY, maker INTEGER NOT NULL, policy TEXT NOT NULL, amount REAL NOT NULL,
 reason TEXT NOT NULL, reviewer INTEGER, decision TEXT, reviewed_at INTEGER, executor INTEGER,
 execution_at INTEGER, ledger_id INTEGER);

CREATE TABLE service_incidents (
    id INTEGER PRIMARY KEY, channel TEXT NOT NULL, model TEXT NOT NULL, state TEXT NOT NULL,
    signal TEXT NOT NULL, started_at INTEGER NOT NULL, last_at INTEGER NOT NULL, last_probe INTEGER NOT NULL,
    occurrences INTEGER NOT NULL, owner INTEGER, revision INTEGER NOT NULL, closed_at INTEGER);

CREATE TABLE service_invoices(
 case_id INTEGER PRIMARY KEY, buyer TEXT NOT NULL,seller TEXT NOT NULL,unit TEXT NOT NULL,
 total REAL NOT NULL, document TEXT, red_document TEXT);

CREATE TABLE service_locks(
 case_id INTEGER NOT NULL, order_id INTEGER NOT NULL, user_id INTEGER NOT NULL,
 kind TEXT NOT NULL, amount REAL NOT NULL, unit TEXT NOT NULL, paid REAL NOT NULL,
 locked REAL NOT NULL, start_ledger INTEGER NOT NULL, end_ledger INTEGER,
 state TEXT NOT NULL, execution TEXT UNIQUE, receipt TEXT, ledger_id INTEGER,
 PRIMARY KEY(case_id,order_id));

CREATE TABLE service_submissions(
 actor INTEGER NOT NULL, submission TEXT NOT NULL, digest TEXT NOT NULL, ids TEXT NOT NULL,
 PRIMARY KEY(actor,submission));

CREATE TABLE settings (
    key    TEXT PRIMARY KEY,
    value  TEXT
);

CREATE TABLE signup_defaults (
    user_id INTEGER PRIMARY KEY, group_id INTEGER, entry TEXT NOT NULL, registered_at INTEGER NOT NULL, limits TEXT);

CREATE TABLE signup_limits(
    user_id INTEGER PRIMARY KEY, concurrent INTEGER NOT NULL, rpm INTEGER NOT NULL);

CREATE TABLE site_versions(
 id INTEGER PRIMARY KEY,domain TEXT NOT NULL,object_id TEXT NOT NULL,actor INTEGER NOT NULL,
 at INTEGER NOT NULL,action TEXT NOT NULL,snapshot TEXT NOT NULL);

CREATE TABLE staff_access (
    user_id INTEGER PRIMARY KEY, profiles TEXT NOT NULL, denied TEXT NOT NULL,
    revision INTEGER NOT NULL, actor_id INTEGER NOT NULL, changed_at INTEGER NOT NULL);

CREATE TABLE staff_requests (
    id INTEGER PRIMARY KEY, actor_id INTEGER NOT NULL, target_id INTEGER NOT NULL,
    action TEXT NOT NULL, note TEXT NOT NULL, version TEXT NOT NULL, created_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending', reviewer INTEGER, reviewed_at INTEGER, result_note TEXT);

CREATE TABLE status_publications (
    id INTEGER PRIMARY KEY, model TEXT NOT NULL, state TEXT NOT NULL, at INTEGER NOT NULL,
    actor_id INTEGER NOT NULL, incident_id INTEGER NOT NULL);

CREATE TABLE subscription_gifts(
 change_id INTEGER PRIMARY KEY, version_id INTEGER NOT NULL, starts_at INTEGER);

CREATE TABLE subscription_keys(
 key_id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, subscription_id INTEGER NOT NULL);

CREATE TABLE subscription_periods(
 id INTEGER PRIMARY KEY, subscription_id INTEGER NOT NULL, version_id INTEGER NOT NULL,
 anchor INTEGER NOT NULL, starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL, replaced_at INTEGER,
 origin TEXT NOT NULL, business_key TEXT NOT NULL UNIQUE, paid REAL NOT NULL, ledger_id INTEGER,
 created_at INTEGER NOT NULL);

CREATE TABLE subscription_preferences(
 id INTEGER PRIMARY KEY,subscription_id INTEGER NOT NULL, period_id INTEGER NOT NULL, changed_at INTEGER NOT NULL,
 auto_renew INTEGER NOT NULL,overage INTEGER NOT NULL, authorized_price REAL);

CREATE TABLE subscription_renewals(
 period_id INTEGER PRIMARY KEY, attempted_at INTEGER NOT NULL, result TEXT NOT NULL, next_period INTEGER);

CREATE TABLE subscription_usage(
 hold_id INTEGER PRIMARY KEY, subscription_id INTEGER NOT NULL, period_id INTEGER NOT NULL,
 version_id INTEGER NOT NULL, source TEXT NOT NULL, charge REAL);

CREATE TABLE team_calls(
 hold_id INTEGER PRIMARY KEY, member_id INTEGER NOT NULL REFERENCES team_members(id),
 seat_id INTEGER, at INTEGER NOT NULL);

CREATE TABLE team_invitations(
 id INTEGER PRIMARY KEY, team_id INTEGER NOT NULL REFERENCES teams(id), digest TEXT UNIQUE NOT NULL,
 recipient INTEGER, registration_floor INTEGER, created INTEGER NOT NULL, expires INTEGER NOT NULL,
 accepted INTEGER, accepted_by INTEGER, revoked INTEGER);

CREATE TABLE team_keys(
 key_id INTEGER PRIMARY KEY, member_id INTEGER NOT NULL REFERENCES team_members(id));

CREATE TABLE team_members(
 id INTEGER PRIMARY KEY, team_id INTEGER NOT NULL REFERENCES teams(id), user_id INTEGER NOT NULL REFERENCES users(id),
 joined INTEGER NOT NULL, ended INTEGER, allocation REAL NOT NULL DEFAULT 0, spent REAL NOT NULL DEFAULT 0);

CREATE TABLE team_seats(
 subscription_id INTEGER PRIMARY KEY, member_id INTEGER NOT NULL REFERENCES team_members(id));

CREATE TABLE teams(
 id INTEGER PRIMARY KEY, name TEXT NOT NULL, owner_id INTEGER NOT NULL REFERENCES users(id),
 created INTEGER NOT NULL, dissolved INTEGER);

CREATE TABLE terms_consent (
    user_id INTEGER NOT NULL, terms_id INTEGER NOT NULL, accepted_at INTEGER NOT NULL,
    entry TEXT NOT NULL, group_id INTEGER, PRIMARY KEY(user_id,terms_id));

CREATE TABLE usage_adjustments(
 usage_id INTEGER PRIMARY KEY,case_id INTEGER UNIQUE, amount REAL NOT NULL, ledger_id INTEGER,
 hold_id INTEGER UNIQUE);

CREATE TABLE usage_logs (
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
, upstream_account_id INTEGER, account_cost REAL);

CREATE TABLE user_preferences (
    user_id INTEGER PRIMARY KEY, login_email INTEGER NOT NULL DEFAULT 0,
    balance_enabled INTEGER NOT NULL DEFAULT 0, balance_threshold REAL,
    balance_email TEXT, balance_verification TEXT,
    balance_sent INTEGER NOT NULL DEFAULT 0, balance_retry_at INTEGER NOT NULL DEFAULT 0);

CREATE TABLE users (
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
    created_at        INTEGER, password_changed_at INTEGER DEFAULT 0, totp_secret TEXT, totp_pending TEXT, totp_last_step INTEGER DEFAULT 0,
    FOREIGN KEY(group_id) REFERENCES groups(id),
    FOREIGN KEY(inviter_id) REFERENCES users(id)
);

CREATE TABLE wallet_allocations (
 hold_id INTEGER NOT NULL, grant_id INTEGER NOT NULL, reserved REAL NOT NULL, spent REAL NOT NULL DEFAULT 0,
 PRIMARY KEY(hold_id,grant_id));

CREATE TABLE wallet_changes (
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, actor INTEGER NOT NULL, action TEXT NOT NULL,
 amount REAL NOT NULL, model TEXT, expires_at INTEGER, reason TEXT NOT NULL, version TEXT NOT NULL,
 created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending', reviewer INTEGER,
 decision TEXT, reviewed_at INTEGER, ledger_id INTEGER);

CREATE TABLE wallet_grants (
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, amount REAL NOT NULL, remaining REAL NOT NULL,
 model TEXT, expires_at INTEGER NOT NULL, reason TEXT NOT NULL, ledger_id INTEGER NOT NULL UNIQUE);

CREATE TABLE wallet_holds (
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, request_id TEXT NOT NULL, key_id INTEGER,
 model TEXT NOT NULL, policy TEXT NOT NULL, quote TEXT NOT NULL, created_at INTEGER NOT NULL,
 input_estimate INTEGER, output_limit INTEGER, units INTEGER NOT NULL,
 estimate REAL NOT NULL, reserved REAL NOT NULL, gift_reserved REAL NOT NULL, key_reserved REAL NOT NULL,
 state TEXT NOT NULL, released_at INTEGER, release_reason TEXT, released REAL NOT NULL DEFAULT 0,
 settled_at INTEGER, usage_id INTEGER, paid REAL, gift_used REAL, debt REAL, payload TEXT, recovered_by INTEGER,
 UNIQUE(user_id,request_id));

CREATE TABLE wallet_preferences (user_id INTEGER PRIMARY KEY, warning REAL NOT NULL);

CREATE INDEX idx_annread_user ON announcement_reads(user_id);

CREATE INDEX idx_apikey_user ON api_keys(user_id);

CREATE INDEX idx_audit_at ON admin_audit(at);

CREATE INDEX idx_catalog_target ON catalog_changes(kind, target, id);

CREATE INDEX idx_channel_status ON accounts(channel, status);

CREATE INDEX idx_code_status ON redeem_codes(status);

CREATE INDEX idx_dispatch_order ON accounts(
                    channel,status,priority,(balance IS NULL),balance DESC,last_check);

CREATE INDEX idx_emailverif_user ON email_verifications(user_id);

CREATE INDEX idx_gpt_actions_account ON gpt_actions(account_id,created_at);

CREATE INDEX idx_ledger_reason ON credit_ledger(reason);

CREATE INDEX idx_ledger_user_time ON credit_ledger(user_id, created_at);

CREATE INDEX idx_model_status_key_time
    ON model_status(channel, model, checked_at);

CREATE INDEX idx_order_status ON orders(status);

CREATE INDEX idx_order_user ON orders(user_id);

CREATE INDEX idx_pool_test_account ON pool_test_results(account_id,id);

CREATE INDEX idx_pricing_group ON model_pricing(group_id);

CREATE INDEX idx_pwreset_user ON password_resets(user_id);

CREATE INDEX idx_usage_account_time ON usage_logs(upstream_account_id, created_at);

CREATE INDEX idx_usage_key_time ON usage_logs(api_key_id, created_at);

CREATE INDEX idx_usage_request_user ON usage_logs((CASE WHEN json_valid(pricing_snapshot) THEN json_extract(pricing_snapshot,'$.request_id') END), user_id);

CREATE INDEX idx_usage_time ON usage_logs(created_at);

CREATE INDEX idx_usage_user_time ON usage_logs(user_id, created_at);

CREATE INDEX ix_allocation_grant ON wallet_allocations(grant_id);

CREATE INDEX ix_cancellations ON payment_cancellations(user_id,at);

CREATE INDEX ix_case_audit ON case_audit(case_id,id);

CREATE INDEX ix_case_events ON case_events(case_id,id);

CREATE UNIQUE INDEX ix_cases_external ON service_cases(kind,external_ref) WHERE external_ref IS NOT NULL;

CREATE INDEX ix_cases_order ON service_cases(order_no);

CREATE INDEX ix_cases_owner ON service_cases(user_id,kind,id);

CREATE INDEX ix_cases_queue ON service_cases(kind,state,assignee,id);

CREATE INDEX ix_cases_request ON service_cases(user_id,request_id);

CREATE INDEX ix_checks_trade ON payment_checks(out_trade_no,id);

CREATE UNIQUE INDEX ix_disputed_usage ON service_cases(user_id,request_id) WHERE kind='dispute';

CREATE INDEX ix_grant_user ON wallet_grants(user_id,expires_at);

CREATE INDEX ix_incident_events ON incident_events(incident_id,id);

CREATE UNIQUE INDEX ix_invoice_doc ON service_invoices(document);

CREATE INDEX ix_key_pending ON wallet_holds(key_id) WHERE state IN ('held','pending') AND released_at IS NULL;

CREATE INDEX ix_personal_events ON personal_events(user_id, at, id);

CREATE INDEX ix_personal_sessions ON personal_sessions(user_id, expires_at);

CREATE INDEX ix_quotes_owner ON checkout_quotes(user_id,created_at);

CREATE INDEX ix_rebate_owner ON order_rebates(owner,id);

CREATE INDEX ix_receipt_trade ON orders(provider,payment_trade_no);

CREATE UNIQUE INDEX ix_referral_code_owner ON referral_codes(owner) WHERE active=1;

CREATE INDEX ix_referral_rules ON referral_rules(owner,id);

CREATE INDEX ix_referral_tasks ON referral_tasks(owner,invitee);

CREATE INDEX ix_service_locked_user ON service_locks(user_id,state);

CREATE INDEX ix_site_version ON site_versions(domain,object_id,id);

CREATE INDEX ix_staff_requests ON staff_requests(state, actor_id, id);

CREATE INDEX ix_status_model ON status_publications(model,id);

CREATE INDEX ix_sub_owner ON customer_subscriptions(user_id,family);

CREATE INDEX ix_sub_period ON subscription_periods(subscription_id,id);

CREATE INDEX ix_subscription_usage ON subscription_usage(subscription_id,source,period_id);

CREATE UNIQUE INDEX ix_team_active_member ON team_members(team_id,user_id) WHERE ended IS NULL;

CREATE INDEX ix_team_calls ON team_calls(member_id,at);

CREATE INDEX ix_team_invites ON team_invitations(team_id,id);

CREATE INDEX ix_team_keys ON team_keys(member_id);

CREATE INDEX ix_team_person ON team_members(user_id,ended);

CREATE INDEX ix_team_seats ON team_seats(member_id);

CREATE INDEX ix_users_inviter ON users(inviter_id);

CREATE INDEX ix_versions_code ON sales_versions(kind,code,id);

CREATE INDEX ix_wallet_changes ON wallet_changes(user_id,state);

CREATE INDEX ix_wallet_open ON wallet_holds(user_id,state,key_id);

CREATE INDEX ix_wallet_request ON wallet_holds(request_id);

CREATE UNIQUE INDEX ux_pricing_pattern_group
    ON model_pricing(model_pattern, IFNULL(group_id, -1));

CREATE UNIQUE INDEX ux_service_locked ON service_locks(order_id) WHERE state='locked';

CREATE UNIQUE INDEX ux_service_open ON service_incidents(channel,model) WHERE closed_at IS NULL;

CREATE TRIGGER reserved_referral_redeem BEFORE INSERT ON redeem_codes
WHEN EXISTS(SELECT 1 FROM referral_codes WHERE code=upper(NEW.code))
BEGIN SELECT RAISE(ABORT,'redeem_codes.code already reserved'); END;

CREATE TRIGGER reserved_referral_user BEFORE INSERT ON users
WHEN EXISTS(SELECT 1 FROM referral_codes WHERE code=upper(NEW.aff_code))
BEGIN SELECT RAISE(ABORT,'users.aff_code already reserved'); END;
