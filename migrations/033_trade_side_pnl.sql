CREATE TABLE IF NOT EXISTS trade_side_pnl (
    buy_order_id BIGINT NOT NULL,
    sell_order_id BIGINT NOT NULL,
    order_id BIGINT NOT NULL CHECK (order_id IN (buy_order_id, sell_order_id)),
    realized_pnl_atoms BIGINT NOT NULL,
    PRIMARY KEY (buy_order_id, sell_order_id, order_id)
);
