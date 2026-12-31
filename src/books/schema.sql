CREATE TABLE IF NOT EXISTS book_entries (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('sale','purchase','expense','refund')),
    platform TEXT NOT NULL,
    method TEXT NOT NULL CHECK(method IN ('wechat','alipay','card','transfer','other')),
    group_name TEXT NOT NULL DEFAULT '',
    amount_fen INTEGER NOT NULL CHECK(amount_fen>0),
    fee_fen INTEGER NOT NULL CHECK(fee_fen>=0),
    fee_override_fen INTEGER,
    units REAL NOT NULL DEFAULT 0,
    multiplier REAL NOT NULL DEFAULT 1 CHECK(multiplier>0),
    note TEXT NOT NULL DEFAULT '',
    occurred_at INTEGER NOT NULL,
    actor_id INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    idem_key TEXT NOT NULL,
    void_at INTEGER,
    void_reason TEXT,
    void_by INTEGER,
    UNIQUE(actor_id,idem_key)
);
CREATE INDEX IF NOT EXISTS ix_book_entries_recent ON book_entries(occurred_at DESC,id DESC);

CREATE TABLE IF NOT EXISTS book_credits (
    ledger_id INTEGER PRIMARY KEY REFERENCES credit_ledger(id),
    kind TEXT NOT NULL CHECK(kind IN ('sale','gift')),
    amount_fen INTEGER NOT NULL,
    fee_fen INTEGER NOT NULL CHECK(fee_fen BETWEEN 0 AND amount_fen),
    method TEXT NOT NULL CHECK(method IN ('wechat','alipay','transfer','other')),
    note TEXT NOT NULL DEFAULT '',
    actor_id INTEGER NOT NULL,
    idem_key TEXT NOT NULL,
    UNIQUE(actor_id,idem_key),
    CHECK((kind='sale' AND amount_fen>0) OR (kind='gift' AND amount_fen=0 AND method='other'))
);

CREATE TABLE IF NOT EXISTS book_rates (
    id INTEGER PRIMARY KEY,
    platform TEXT NOT NULL,
    method TEXT NOT NULL CHECK(method IN ('wechat','alipay','card','transfer','other','order')),
    bps INTEGER NOT NULL CHECK(bps BETWEEN 0 AND 10000),
    fixed_fen INTEGER NOT NULL CHECK(fixed_fen>=0),
    mao_fen REAL CHECK(mao_fen>0),
    effective_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    actor_id INTEGER NOT NULL,
    idem_key TEXT NOT NULL,
    UNIQUE(actor_id,idem_key)
);
CREATE INDEX IF NOT EXISTS ix_book_rates_effective ON book_rates(platform,method,effective_at DESC,id DESC);
