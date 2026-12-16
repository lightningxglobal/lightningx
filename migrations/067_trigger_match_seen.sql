-- Recovery needs one bit for pending trigger children even without event history.
ALTER TABLE orders_active ADD COLUMN trigger_match_seen boolean NOT NULL DEFAULT false;
CREATE INDEX idx_active_unseen_trigger ON orders_active (id)
    WHERE source = 3 AND status = 1 AND NOT trigger_match_seen;
