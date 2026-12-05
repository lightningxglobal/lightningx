-- Order rows are permanent: a cancel or a fill only changes the status.
-- The open-order reads (OMS boot preload, Redis hydrate, open-order lists,
-- engine boot) must stay cheap as closed rows pile up, so they get a
-- partial index that holds only the open rows.
CREATE INDEX IF NOT EXISTS idx_orders_open
    ON orders (user_id)
    WHERE status IN ('PENDING', 'TRADING');
