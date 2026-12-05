-- 042: trades keyed by (symbol, trade_id); one `fills` row per side.
--
-- Recreates `trades` empty: the key is the matching engine's per-symbol
-- trade sequence, `taker_side` is new, and the fee columns are gone (fees
-- and realized PnL live on `fills`). The generated price / quantity
-- columns stay only for the ticker and kline readers. `trade_side_pnl` is
-- dropped: `fills` replaces it. Enum columns are lightning_model codes.
--
-- Deployment wipes the database first (design D9). On a database that
-- still has trade rows this file refuses to run and changes nothing: the
-- whole file is one transaction.
SET lock_timeout = '5s';

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM trades) THEN
        RAISE EXCEPTION 'trades is not empty: wipe the database before 042 (design D9)';
    END IF;
END $$;

DROP TABLE trade_side_pnl;
DROP TABLE trades;

CREATE TABLE trades (
    symbol         TEXT NOT NULL CHECK (length(symbol) BETWEEN 1 AND 16),
    trade_id       BIGINT NOT NULL CHECK (trade_id > 0),
    buy_order_id   BIGINT NOT NULL,
    sell_order_id  BIGINT NOT NULL,
    -- Side: buy=1 sell=2.
    taker_side     SMALLINT NOT NULL CHECK (taker_side IN (1, 2)),
    price_atoms    BIGINT NOT NULL CHECK (price_atoms > 0),
    quantity_atoms BIGINT NOT NULL CHECK (quantity_atoms > 0),
    price          float8 GENERATED ALWAYS AS (price_atoms::float8 / 1e8) STORED,
    quantity       float8 GENERATED ALWAYS AS (quantity_atoms::float8 / 1e8) STORED,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (symbol, trade_id)
);

CREATE INDEX idx_trades_symbol_created ON trades (symbol, created_at DESC);
CREATE INDEX idx_trades_buy_order ON trades (buy_order_id);
CREATE INDEX idx_trades_sell_order ON trades (sell_order_id);

CREATE TABLE fills (
    symbol             TEXT NOT NULL CHECK (length(symbol) BETWEEN 1 AND 16),
    trade_id           BIGINT NOT NULL CHECK (trade_id > 0),
    -- Liquidity: maker=1 taker=2.
    liquidity          SMALLINT NOT NULL CHECK (liquidity IN (1, 2)),
    order_id           BIGINT NOT NULL,
    user_id            BIGINT NOT NULL,
    trading_account_no SMALLINT NOT NULL DEFAULT 0,
    -- Side: buy=1 sell=2.
    side               SMALLINT NOT NULL CHECK (side IN (1, 2)),
    price_atoms        BIGINT NOT NULL CHECK (price_atoms > 0),
    quantity_atoms     BIGINT NOT NULL CHECK (quantity_atoms > 0),
    -- Signed: negative = maker rebate.
    fee_atoms          BIGINT NOT NULL,
    realized_pnl_atoms BIGINT NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (symbol, trade_id, liquidity)
);

-- Customer fill lists, newest first.
CREATE INDEX idx_fills_user_created ON fills (user_id, created_at DESC, symbol, trade_id DESC);
CREATE INDEX idx_fills_order ON fills (order_id);

-- Read-only views for people: every code with its lightning_model name.
CREATE VIEW trades_readable AS
SELECT t.*,
       CASE t.taker_side WHEN 1 THEN 'buy' WHEN 2 THEN 'sell' END AS taker_side_name
  FROM trades t;

CREATE VIEW fills_readable AS
SELECT f.*,
       CASE f.side WHEN 1 THEN 'buy' WHEN 2 THEN 'sell' END AS side_name,
       CASE f.liquidity WHEN 1 THEN 'maker' WHEN 2 THEN 'taker' END AS liquidity_name
  FROM fills f;

RESET lock_timeout;
