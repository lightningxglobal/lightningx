-- The split OMS rebuilds each order worker's client order id map at boot
-- from the newest orders that carry one (ORDER BY id DESC). This partial
-- index holds only those rows. orders is recreated empty under the phase-1
-- wipe (040), so a plain CREATE INDEX takes no meaningful lock.
CREATE INDEX IF NOT EXISTS idx_orders_client_order_id_id
    ON orders (id) WHERE client_order_id IS NOT NULL;
