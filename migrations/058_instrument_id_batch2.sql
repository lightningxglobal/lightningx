-- Batch 2 of storing instruments by id: trades, fills, matching_events,
-- funding_history and funding_state keep `instrument_id` (symbols.instrument_id)
-- instead of the symbol text. `*_readable` views show the symbol again.

INSERT INTO symbols (symbol, base_asset, quote_asset, active)
SELECT DISTINCT n.symbol, split_part(n.symbol, '_', 1),
       COALESCE(NULLIF(split_part(n.symbol, '_', 2), ''), 'USDT'), FALSE
  FROM (SELECT symbol FROM trades UNION SELECT symbol FROM fills
        UNION SELECT symbol::text FROM matching_events
        UNION SELECT symbol FROM funding_history UNION SELECT symbol FROM funding_state) n
ON CONFLICT (symbol) DO NOTHING;

DROP VIEW trades_readable;
DROP VIEW fills_readable;

-- trades
ALTER TABLE trades ADD COLUMN instrument_id INTEGER;
UPDATE trades SET instrument_id = instrument_id_of(symbol);
ALTER TABLE trades ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE trades DROP CONSTRAINT trades_pkey;
DROP INDEX idx_trades_symbol_created;
ALTER TABLE trades DROP COLUMN symbol;
ALTER TABLE trades ADD PRIMARY KEY (instrument_id, trade_id);
CREATE INDEX idx_trades_instrument_created ON trades (instrument_id, created_at DESC);

-- fills
ALTER TABLE fills ADD COLUMN instrument_id INTEGER;
UPDATE fills SET instrument_id = instrument_id_of(symbol);
ALTER TABLE fills ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE fills DROP CONSTRAINT fills_pkey;
DROP INDEX idx_fills_user_created;
ALTER TABLE fills DROP COLUMN symbol;
ALTER TABLE fills ADD PRIMARY KEY (instrument_id, trade_id, liquidity);
CREATE INDEX idx_fills_user_created ON fills (user_id, created_at DESC, instrument_id, trade_id DESC);

-- matching_events
ALTER TABLE matching_events ADD COLUMN instrument_id INTEGER;
UPDATE matching_events SET instrument_id = instrument_id_of(symbol);
ALTER TABLE matching_events ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE matching_events DROP CONSTRAINT matching_events_symbol_identity;
DROP INDEX idx_matching_events_symbol_seq;
ALTER TABLE matching_events DROP COLUMN symbol;
CREATE UNIQUE INDEX matching_events_instrument_identity
    ON matching_events (instrument_id, response_stream_id, sequence);
CREATE INDEX idx_matching_events_instrument_seq ON matching_events (instrument_id, sequence DESC);

-- funding_history
ALTER TABLE funding_history ADD COLUMN instrument_id INTEGER;
UPDATE funding_history SET instrument_id = instrument_id_of(symbol);
ALTER TABLE funding_history ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
DROP INDEX idx_funding_history_symbol_time;
ALTER TABLE funding_history DROP COLUMN symbol;
CREATE INDEX idx_funding_history_instrument_time ON funding_history (instrument_id, settled_at DESC);

-- funding_state
ALTER TABLE funding_state ADD COLUMN instrument_id INTEGER;
UPDATE funding_state SET instrument_id = instrument_id_of(symbol);
ALTER TABLE funding_state ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE funding_state DROP CONSTRAINT funding_state_pkey;
ALTER TABLE funding_state DROP COLUMN symbol;
ALTER TABLE funding_state ADD PRIMARY KEY (instrument_id);

CREATE VIEW trades_readable AS
SELECT s.symbol, t.trade_id, t.buy_order_id, t.sell_order_id, t.taker_side, t.price_atoms,
       t.quantity_atoms, t.price, t.quantity, t.created_at,
       CASE t.taker_side WHEN 1 THEN 'buy'::text WHEN 2 THEN 'sell'::text ELSE NULL::text END AS taker_side_name,
       t.instrument_id
  FROM trades t JOIN symbols s ON s.instrument_id = t.instrument_id;

CREATE VIEW fills_readable AS
SELECT s.symbol, f.trade_id, f.liquidity, f.order_id, f.user_id, f.trading_account_no, f.side,
       f.price_atoms, f.quantity_atoms, f.fee_atoms, f.realized_pnl_atoms, f.created_at,
       CASE f.side WHEN 1 THEN 'buy'::text WHEN 2 THEN 'sell'::text ELSE NULL::text END AS side_name,
       CASE f.liquidity WHEN 1 THEN 'maker'::text WHEN 2 THEN 'taker'::text ELSE NULL::text END AS liquidity_name,
       f.instrument_id
  FROM fills f JOIN symbols s ON s.instrument_id = f.instrument_id;

CREATE VIEW matching_events_readable AS
SELECT e.*, s.symbol FROM matching_events e JOIN symbols s ON s.instrument_id = e.instrument_id;

CREATE VIEW funding_history_readable AS
SELECT h.*, s.symbol FROM funding_history h JOIN symbols s ON s.instrument_id = h.instrument_id;

CREATE VIEW funding_state_readable AS
SELECT f.*, s.symbol FROM funding_state f JOIN symbols s ON s.instrument_id = f.instrument_id;
