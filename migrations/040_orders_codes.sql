-- 040: orders stored with lightning_model codes (SMALLINT) and atoms only.
--
-- Recreates `orders` and `order_parked_updates` empty: status / side /
-- order type / time in force / source are SMALLINT codes, `reason` is new,
-- the f64 generated columns (021) and `freeze_price_atoms` are gone. Codes
-- are the lightning_model ones: never renumbered, 0 is never stored.
--
-- Deployment wipes the database first (design D9). On a database that
-- still has order rows this file refuses to run and changes nothing: the
-- whole file is one transaction.
SET lock_timeout = '5s';

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM orders) THEN
        RAISE EXCEPTION 'orders is not empty: wipe the database before 040 (design D9)';
    END IF;
END $$;

DROP TABLE order_parked_updates;
DROP TABLE orders;

CREATE TABLE orders (
    id                  BIGINT PRIMARY KEY,
    user_id             BIGINT NOT NULL REFERENCES users(id),
    trading_account_no  SMALLINT NOT NULL DEFAULT 0,
    symbol              TEXT NOT NULL CHECK (length(symbol) BETWEEN 1 AND 16),
    -- Side: buy=1 sell=2.
    side                SMALLINT NOT NULL CHECK (side IN (1, 2)),
    -- OrderType: limit=1 market=2.
    order_type          SMALLINT NOT NULL CHECK (order_type IN (1, 2)),
    -- TimeInForce: gtc=1 ioc=2 fok=3 post_only=4.
    time_in_force       SMALLINT NOT NULL CHECK (time_in_force BETWEEN 1 AND 4),
    -- OrderFlags bits: reduce_only=0x01.
    flags               SMALLINT NOT NULL DEFAULT 0,
    -- OrderSource: api_rest=1 api_ws=2 trigger=3 liquidation=4 adl=5 admin=6.
    source              SMALLINT NOT NULL CHECK (source BETWEEN 1 AND 6),
    -- NULL only for a market order sent without a price cap.
    price_atoms         BIGINT CHECK (price_atoms IS NULL OR price_atoms > 0),
    quantity_atoms      BIGINT NOT NULL CHECK (quantity_atoms > 0),
    filled_atoms        BIGINT NOT NULL DEFAULT 0 CHECK (filled_atoms BETWEEN 0 AND quantity_atoms),
    trigger_price_atoms BIGINT,
    -- TriggerDirection: rising=1 falling=2.
    trigger_direction   SMALLINT CHECK (trigger_direction IS NULL OR trigger_direction IN (1, 2)),
    parent_order_id     BIGINT,
    -- OrderStatus: pending=1 open=2 partially_filled=3 filled=4 canceled=5
    -- rejected=6 untriggered=7. Live = 1, 2, 3; terminal = 4, 5, 6.
    status              SMALLINT NOT NULL CHECK (status BETWEEN 1 AND 7),
    -- OrderReason code; NULL = none.
    reason              SMALLINT CHECK (reason IS NULL OR reason > 0),
    client_order_id     VARCHAR(32) CHECK (client_order_id ~ '^[0-9A-Za-z_.:-]{1,32}$'),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Live orders only: OMS boot preload, Redis hydrate, open-order lists,
-- engine boot.
CREATE INDEX idx_orders_live ON orders (user_id) WHERE status IN (1, 2, 3);
-- Customer order lists, newest first by (created_at, id).
CREATE INDEX idx_orders_user_created ON orders (user_id, created_at DESC, id DESC);
CREATE INDEX idx_orders_symbol_created ON orders (symbol, created_at DESC);
CREATE INDEX idx_orders_untriggered ON orders (symbol) WHERE status = 7;
CREATE INDEX idx_orders_parent ON orders (parent_order_id) WHERE parent_order_id IS NOT NULL;
CREATE UNIQUE INDEX idx_orders_user_client_order_id
    ON orders (user_id, client_order_id) WHERE client_order_id IS NOT NULL;

-- Status / fill changes that reached pg-writer before the order's insert
-- frame (see 037). Same codes as orders.
CREATE TABLE order_parked_updates (
    id           BIGINT PRIMARY KEY,
    filled_atoms BIGINT NOT NULL,
    status       SMALLINT NOT NULL,
    reason       SMALLINT,
    parked_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Read-only view for people: every code with its lightning_model name.
CREATE VIEW orders_readable AS
SELECT o.*,
       CASE o.side WHEN 1 THEN 'buy' WHEN 2 THEN 'sell' END AS side_name,
       CASE o.order_type WHEN 1 THEN 'limit' WHEN 2 THEN 'market' END AS order_type_name,
       CASE o.time_in_force
           WHEN 1 THEN 'gtc' WHEN 2 THEN 'ioc' WHEN 3 THEN 'fok' WHEN 4 THEN 'post_only'
       END AS time_in_force_name,
       CASE o.source
           WHEN 1 THEN 'api_rest' WHEN 2 THEN 'api_ws' WHEN 3 THEN 'trigger'
           WHEN 4 THEN 'liquidation' WHEN 5 THEN 'adl' WHEN 6 THEN 'admin'
       END AS source_name,
       CASE o.status
           WHEN 1 THEN 'pending' WHEN 2 THEN 'open' WHEN 3 THEN 'partially_filled'
           WHEN 4 THEN 'filled' WHEN 5 THEN 'canceled' WHEN 6 THEN 'rejected'
           WHEN 7 THEN 'untriggered'
       END AS status_name,
       CASE o.reason
           WHEN 1 THEN 'user_canceled' WHEN 2 THEN 'admin_canceled'
           WHEN 3 THEN 'ioc_remainder' WHEN 4 THEN 'fok_not_filled'
           WHEN 5 THEN 'post_only_would_take' WHEN 6 THEN 'liquidation_canceled'
           WHEN 7 THEN 'instrument_delisted' WHEN 8 THEN 'reduce_only_canceled'
           WHEN 9 THEN 'triggered'
           WHEN 20 THEN 'invalid_symbol' WHEN 21 THEN 'instrument_not_trading'
           WHEN 22 THEN 'invalid_side' WHEN 23 THEN 'invalid_order_type'
           WHEN 24 THEN 'invalid_price' WHEN 25 THEN 'invalid_quantity'
           WHEN 26 THEN 'below_min_notional' WHEN 27 THEN 'above_max_order_qty'
           WHEN 28 THEN 'price_out_of_band' WHEN 29 THEN 'invalid_client_order_id'
           WHEN 30 THEN 'duplicate_client_order_id' WHEN 31 THEN 'insufficient_margin'
           WHEN 32 THEN 'position_limit' WHEN 33 THEN 'open_interest_limit'
           WHEN 34 THEN 'too_many_open_orders' WHEN 35 THEN 'reduce_only_would_increase'
           WHEN 36 THEN 'account_restricted' WHEN 37 THEN 'no_mark_price'
           WHEN 38 THEN 'rate_limited' WHEN 39 THEN 'system_busy'
           WHEN 40 THEN 'engine_symbol_mismatch' WHEN 41 THEN 'engine_unavailable'
           WHEN 42 THEN 'circuit_breaker'
       END AS reason_name,
       CASE o.trigger_direction WHEN 1 THEN 'rising' WHEN 2 THEN 'falling' END AS trigger_direction_name
  FROM orders o;

RESET lock_timeout;
