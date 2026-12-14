-- Batch 1 of storing instruments by id: positions, orders and
-- isolated_margin_markets keep `instrument_id` (symbols.instrument_id), not the
-- symbol text. The *_readable views show the symbol for people and for readers
-- that want text; `instrument_id_of(symbol)` is for SQL that has only the text.

-- The well-known default symbols get the first ids, in the OMS default order of
-- creation. Any other symbol already named by these tables is added as inactive.
INSERT INTO symbols (symbol, base_asset, quote_asset, active) VALUES
    ('BTC_USDT', 'BTC', 'USDT', TRUE),
    ('ETH_USDT', 'ETH', 'USDT', TRUE),
    ('SOL_USDT', 'SOL', 'USDT', TRUE)
ON CONFLICT (symbol) DO NOTHING;

INSERT INTO symbols (symbol, base_asset, quote_asset, active)
SELECT DISTINCT n.symbol, split_part(n.symbol, '_', 1),
       COALESCE(NULLIF(split_part(n.symbol, '_', 2), ''), 'USDT'), FALSE
  FROM (SELECT symbol FROM positions UNION SELECT symbol FROM orders
        UNION SELECT symbol FROM isolated_margin_markets) n
ON CONFLICT (symbol) DO NOTHING;

CREATE FUNCTION instrument_id_of(name text) RETURNS integer LANGUAGE plpgsql STABLE AS $$
DECLARE
    found integer;
BEGIN
    SELECT instrument_id INTO found FROM symbols WHERE symbol = name;
    IF found IS NULL THEN
        RAISE EXCEPTION 'unknown symbol %', name;
    END IF;
    RETURN found;
END;
$$;

DROP VIEW orders_readable;

-- positions
ALTER TABLE positions ADD COLUMN instrument_id INTEGER;
UPDATE positions SET instrument_id = instrument_id_of(symbol);
ALTER TABLE positions ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE positions DROP CONSTRAINT positions_pkey;
DROP INDEX idx_positions_symbol;
ALTER TABLE positions DROP COLUMN symbol;
ALTER TABLE positions ADD PRIMARY KEY (user_id, instrument_id);
CREATE INDEX idx_positions_instrument ON positions (instrument_id);

-- orders
ALTER TABLE orders ADD COLUMN instrument_id INTEGER;
UPDATE orders SET instrument_id = instrument_id_of(symbol);
ALTER TABLE orders ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
DROP INDEX idx_orders_symbol_created;
DROP INDEX idx_orders_untriggered;
ALTER TABLE orders DROP COLUMN symbol;
CREATE INDEX idx_orders_instrument_created ON orders (instrument_id, created_at DESC);
CREATE INDEX idx_orders_untriggered ON orders (instrument_id) WHERE status = 7;

-- isolated_margin_markets
ALTER TABLE isolated_margin_markets ADD COLUMN instrument_id INTEGER;
UPDATE isolated_margin_markets SET instrument_id = instrument_id_of(symbol);
ALTER TABLE isolated_margin_markets ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE isolated_margin_markets DROP CONSTRAINT isolated_margin_markets_pkey;
ALTER TABLE isolated_margin_markets DROP COLUMN symbol;
ALTER TABLE isolated_margin_markets ADD PRIMARY KEY (user_id, instrument_id);

CREATE VIEW orders_readable AS
SELECT o.*, s.symbol,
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
  FROM orders o JOIN symbols s ON s.instrument_id = o.instrument_id;

CREATE VIEW positions_readable AS
SELECT p.*, s.symbol FROM positions p JOIN symbols s ON s.instrument_id = p.instrument_id;

CREATE VIEW isolated_margin_markets_readable AS
SELECT m.*, s.symbol FROM isolated_margin_markets m JOIN symbols s ON s.instrument_id = m.instrument_id;
