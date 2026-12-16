-- Client IDs are searchable labels. The exchange order ID identifies each submission.
DROP INDEX idx_orders_active_user_coid;
DROP INDEX idx_orders_recent_user_coid;
CREATE INDEX idx_orders_active_user_coid ON orders_active (user_id, client_order_id)
    WHERE client_order_id IS NOT NULL;
CREATE INDEX idx_orders_recent_user_coid ON orders_recent (user_id, client_order_id)
    WHERE client_order_id IS NOT NULL;
