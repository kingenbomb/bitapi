"""历史回款与可退余额的联查表。团队消费使用个人账本。"""
SCHEMA = """
CREATE TABLE IF NOT EXISTS org_orders(
 order_id INTEGER PRIMARY KEY,org_id INTEGER NOT NULL,actor INTEGER NOT NULL,offer_id INTEGER,
 payer TEXT NOT NULL,registration TEXT NOT NULL,submission TEXT NOT NULL, UNIQUE(org_id,submission));
CREATE TABLE IF NOT EXISTS org_receipts(
 id INTEGER PRIMARY KEY,reference TEXT UNIQUE NOT NULL,payer TEXT NOT NULL,registration TEXT NOT NULL,
 amount REAL NOT NULL,kind TEXT NOT NULL,state TEXT NOT NULL,created_at INTEGER NOT NULL,actor INTEGER NOT NULL,
 order_id INTEGER UNIQUE,resolved INTEGER,resolver INTEGER,note TEXT);
"""
