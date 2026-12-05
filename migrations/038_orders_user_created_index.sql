-- Customer order lists (query service) filter by user and page newest
-- first by (created_at, id). Without this index a user with a long
-- history is read in full and sorted on every page.
CREATE INDEX IF NOT EXISTS idx_orders_user_created
    ON orders (user_id, created_at DESC, id DESC);
