-- Announcement edits advance past the most recent acknowledgement.
CREATE INDEX IF NOT EXISTS ix_annread_version ON announcement_reads(announcement_id, read_at);

-- Stream the first probe batch even when all active accounts share a priority.
CREATE INDEX IF NOT EXISTS ix_probe_schedule ON accounts(channel, priority, last_used_at, last_check, id)
    WHERE status='active';
CREATE INDEX IF NOT EXISTS ix_pool_due ON pool_test_plans(next_run) WHERE enabled=1;

-- Directory versions use the most recent approval for one target.
CREATE INDEX IF NOT EXISTS ix_review_target ON staff_requests(target_id, id) WHERE state='approved';
CREATE INDEX IF NOT EXISTS ix_review_queue ON staff_requests((state='pending') DESC, id DESC);
CREATE INDEX IF NOT EXISTS ix_review_actor ON staff_requests(actor_id, (state='pending') DESC, id DESC);

-- Keep page ordering independent of the timestamp (legacy data may arrive out of order).
CREATE INDEX IF NOT EXISTS ix_usage_user_page ON usage_logs(user_id, id);
CREATE INDEX IF NOT EXISTS ix_usage_model_page ON usage_logs(model, id);
CREATE INDEX IF NOT EXISTS ix_usage_account_spend ON usage_logs(upstream_account_id,created_at,id,account_cost)
    WHERE account_cost IS NOT NULL;
CREATE INDEX IF NOT EXISTS ix_ledger_user_page ON credit_ledger(user_id, id);
CREATE INDEX IF NOT EXISTS ix_ledger_window ON credit_ledger(created_at, reason, amount);
-- The merged timeline needs only reward timestamps and IDs, not the full ledger.
CREATE INDEX IF NOT EXISTS ix_checkin_page ON credit_ledger(reason,created_at,id) WHERE reason='checkin';
CREATE INDEX IF NOT EXISTS ix_adjustments_ledger ON usage_adjustments(ledger_id);
CREATE INDEX IF NOT EXISTS ix_holds_user_page ON wallet_holds(user_id, id);
-- Avoid parsing every historical debit if no reservation ever used a gift.
CREATE INDEX IF NOT EXISTS ix_holds_gift_owner ON wallet_holds(user_id) WHERE gift_used<>0;
CREATE INDEX IF NOT EXISTS ix_holds_created ON wallet_holds(user_id, created_at, reserved);
CREATE INDEX IF NOT EXISTS ix_holds_settled ON wallet_holds(user_id, settled_at, paid);
CREATE INDEX IF NOT EXISTS ix_holds_released ON wallet_holds(user_id, released_at, released);
CREATE INDEX IF NOT EXISTS ix_holds_active ON wallet_holds(user_id, created_at)
    WHERE state IN ('held','pending') AND released_at IS NULL;
CREATE INDEX IF NOT EXISTS ix_holds_pending ON wallet_holds(id)
    WHERE state='pending' AND released_at IS NULL;
CREATE INDEX IF NOT EXISTS ix_orders_completed ON orders(completed_at) WHERE status='completed';
-- Legacy internal codes need not be unique. Also checked inside the redemption transaction.
CREATE INDEX IF NOT EXISTS ix_orders_code ON orders(recharge_code) WHERE recharge_code IS NOT NULL;

-- Restrict maintenance to abandoned quotes and expired probe samples.
CREATE INDEX IF NOT EXISTS ix_cleanup_quotes ON checkout_quotes(order_id,expires_at)
    WHERE order_id IS NULL AND pay_url IS NULL AND cancelled_at IS NULL;
CREATE INDEX IF NOT EXISTS ix_cleanup_status ON model_status(checked_at);
CREATE INDEX IF NOT EXISTS ix_latest_session ON personal_sessions(user_id,issued_at);
