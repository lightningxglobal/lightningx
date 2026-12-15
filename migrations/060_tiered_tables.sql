-- P-026: tiered order / trade / fill / matching-event tables.
-- Orders: active (not finished) and recent (finished < 7 days) are HASH(user_id)
-- partitioned; archive is monthly RANGE(closed_at). Trades, fills and matching
-- events have recent (HASH) and archive (monthly RANGE(created_at)) tiers.
-- The old tables are not touched here; writers and readers switch later.

CREATE FUNCTION p026_orders_columns() RETURNS TEXT LANGUAGE sql IMMUTABLE AS $$
SELECT 'id BIGINT NOT NULL, user_id BIGINT NOT NULL,
  trading_account_no SMALLINT NOT NULL DEFAULT 0, side SMALLINT NOT NULL,
  order_type SMALLINT NOT NULL, time_in_force SMALLINT NOT NULL,
  flags SMALLINT NOT NULL DEFAULT 0, source SMALLINT NOT NULL,
  price_atoms BIGINT, quantity_atoms BIGINT NOT NULL,
  filled_atoms BIGINT NOT NULL DEFAULT 0, trigger_price_atoms BIGINT,
  trigger_direction SMALLINT, parent_order_id BIGINT,
  status SMALLINT NOT NULL, reason SMALLINT,
  client_order_id VARCHAR(32),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  instrument_id INTEGER NOT NULL'
$$;

CREATE FUNCTION p026_orders_checks() RETURNS TEXT LANGUAGE sql IMMUTABLE AS $$
SELECT 'CHECK (filled_atoms >= 0 AND filled_atoms <= quantity_atoms),
  CHECK (client_order_id IS NULL OR client_order_id ~ ''^[0-9A-Za-z_.:-]{1,32}$''),
  CHECK (order_type IN (1, 2)), CHECK (price_atoms IS NULL OR price_atoms > 0),
  CHECK (quantity_atoms > 0), CHECK (reason IS NULL OR reason > 0),
  CHECK (side IN (1, 2)), CHECK (source BETWEEN 1 AND 6),
  CHECK (status BETWEEN 1 AND 7), CHECK (time_in_force BETWEEN 1 AND 4),
  CHECK (trigger_direction IS NULL OR trigger_direction IN (1, 2))'
$$;

-- Active orders: not finished.
DO $$ BEGIN
  EXECUTE format('CREATE TABLE orders_active (%s, %s, PRIMARY KEY (user_id, id),
    FOREIGN KEY (user_id) REFERENCES users (id),
    FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id))
    PARTITION BY HASH (user_id)', p026_orders_columns(), p026_orders_checks());
  EXECUTE format('CREATE TABLE orders_recent (%s, closed_at TIMESTAMPTZ NOT NULL DEFAULT now(), %s,
    PRIMARY KEY (user_id, id),
    FOREIGN KEY (user_id) REFERENCES users (id),
    FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id))
    PARTITION BY HASH (user_id)', p026_orders_columns(), p026_orders_checks());
  FOR i IN 0..15 LOOP
    EXECUTE format('CREATE TABLE orders_active_p%s PARTITION OF orders_active FOR VALUES WITH (MODULUS 16, REMAINDER %s)', i, i);
    EXECUTE format('CREATE TABLE orders_recent_p%s PARTITION OF orders_recent FOR VALUES WITH (MODULUS 16, REMAINDER %s)', i, i);
  END LOOP;
END $$;

-- Per-partition lookups by order id alone (frames without user_id) and the
-- indexes the readers use.
CREATE INDEX idx_orders_active_id ON orders_active (id);
CREATE UNIQUE INDEX idx_orders_active_user_coid ON orders_active (user_id, client_order_id) WHERE client_order_id IS NOT NULL;
CREATE INDEX idx_orders_active_instrument_created ON orders_active (instrument_id, created_at DESC);
CREATE INDEX idx_orders_active_parent ON orders_active (parent_order_id) WHERE parent_order_id IS NOT NULL;
CREATE INDEX idx_orders_active_untriggered ON orders_active (instrument_id) WHERE status = 7;
CREATE INDEX idx_orders_active_user_created ON orders_active (user_id, created_at DESC, id DESC);

CREATE INDEX idx_orders_recent_id ON orders_recent (id);
CREATE UNIQUE INDEX idx_orders_recent_user_coid ON orders_recent (user_id, client_order_id) WHERE client_order_id IS NOT NULL;
CREATE INDEX idx_orders_recent_instrument_created ON orders_recent (instrument_id, created_at DESC);
CREATE INDEX idx_orders_recent_parent ON orders_recent (parent_order_id) WHERE parent_order_id IS NOT NULL;
CREATE INDEX idx_orders_recent_user_created ON orders_recent (user_id, created_at DESC, id DESC);
CREATE INDEX idx_orders_recent_closed ON orders_recent (closed_at);

-- Archive: finished more than 7 days ago, append only, monthly partitions.
DO $$ BEGIN
  EXECUTE format('CREATE TABLE orders_archive (%s, closed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (closed_at, user_id, id)) PARTITION BY RANGE (closed_at)', p026_orders_columns());
END $$;
CREATE INDEX idx_orders_archive_user_created ON orders_archive (user_id, created_at DESC, id DESC);
CREATE INDEX idx_orders_archive_id ON orders_archive (id);

-- Trades.
CREATE TABLE trades_recent (
  trade_id BIGINT NOT NULL CHECK (trade_id > 0),
  buy_order_id BIGINT NOT NULL, sell_order_id BIGINT NOT NULL,
  taker_side SMALLINT NOT NULL CHECK (taker_side IN (1, 2)),
  price_atoms BIGINT NOT NULL CHECK (price_atoms > 0),
  quantity_atoms BIGINT NOT NULL CHECK (quantity_atoms > 0),
  price DOUBLE PRECISION GENERATED ALWAYS AS (price_atoms::double precision / 100000000::numeric::double precision) STORED,
  quantity DOUBLE PRECISION GENERATED ALWAYS AS (quantity_atoms::double precision / 100000000::numeric::double precision) STORED,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  instrument_id INTEGER NOT NULL REFERENCES symbols (instrument_id),
  PRIMARY KEY (instrument_id, trade_id)
) PARTITION BY HASH (instrument_id);
CREATE TABLE trades_archive (
  trade_id BIGINT NOT NULL, buy_order_id BIGINT NOT NULL, sell_order_id BIGINT NOT NULL,
  taker_side SMALLINT NOT NULL, price_atoms BIGINT NOT NULL, quantity_atoms BIGINT NOT NULL,
  price DOUBLE PRECISION GENERATED ALWAYS AS (price_atoms::double precision / 100000000::numeric::double precision) STORED,
  quantity DOUBLE PRECISION GENERATED ALWAYS AS (quantity_atoms::double precision / 100000000::numeric::double precision) STORED,
  created_at TIMESTAMPTZ NOT NULL, instrument_id INTEGER NOT NULL,
  PRIMARY KEY (created_at, instrument_id, trade_id)
) PARTITION BY RANGE (created_at);
CREATE INDEX idx_trades_recent_buy_order ON trades_recent (buy_order_id);
CREATE INDEX idx_trades_recent_sell_order ON trades_recent (sell_order_id);
CREATE INDEX idx_trades_recent_instrument_created ON trades_recent (instrument_id, created_at DESC);
CREATE INDEX idx_trades_archive_buy_order ON trades_archive (buy_order_id);
CREATE INDEX idx_trades_archive_sell_order ON trades_archive (sell_order_id);
CREATE INDEX idx_trades_archive_instrument_created ON trades_archive (instrument_id, created_at DESC);

-- Fills.
CREATE TABLE fills_recent (
  trade_id BIGINT NOT NULL CHECK (trade_id > 0),
  liquidity SMALLINT NOT NULL CHECK (liquidity IN (1, 2)),
  order_id BIGINT NOT NULL, user_id BIGINT NOT NULL,
  trading_account_no SMALLINT NOT NULL DEFAULT 0,
  side SMALLINT NOT NULL CHECK (side IN (1, 2)),
  price_atoms BIGINT NOT NULL CHECK (price_atoms > 0),
  quantity_atoms BIGINT NOT NULL CHECK (quantity_atoms > 0),
  fee_atoms BIGINT NOT NULL, realized_pnl_atoms BIGINT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL,
  instrument_id INTEGER NOT NULL REFERENCES symbols (instrument_id),
  PRIMARY KEY (user_id, instrument_id, trade_id, liquidity)
) PARTITION BY HASH (user_id);
CREATE TABLE fills_archive (
  trade_id BIGINT NOT NULL, liquidity SMALLINT NOT NULL, order_id BIGINT NOT NULL,
  user_id BIGINT NOT NULL, trading_account_no SMALLINT NOT NULL DEFAULT 0,
  side SMALLINT NOT NULL, price_atoms BIGINT NOT NULL, quantity_atoms BIGINT NOT NULL,
  fee_atoms BIGINT NOT NULL, realized_pnl_atoms BIGINT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL, instrument_id INTEGER NOT NULL,
  PRIMARY KEY (created_at, user_id, instrument_id, trade_id, liquidity)
) PARTITION BY RANGE (created_at);
CREATE INDEX idx_fills_recent_order ON fills_recent (order_id);
CREATE INDEX idx_fills_recent_user_created ON fills_recent (user_id, created_at DESC, instrument_id, trade_id DESC);
CREATE INDEX idx_fills_archive_order ON fills_archive (order_id);
CREATE INDEX idx_fills_archive_user_created ON fills_archive (user_id, created_at DESC, instrument_id, trade_id DESC);

-- Matching events: no primary key, one identity.
CREATE TABLE matching_events_recent (
  sequence BIGINT NOT NULL, response_stream_id INTEGER NOT NULL DEFAULT 0,
  event_kind SMALLINT NOT NULL, order_id BIGINT NOT NULL,
  client_order_id BIGINT NOT NULL DEFAULT 0, participant_id BIGINT NOT NULL DEFAULT 0,
  counterparty_order_id BIGINT NOT NULL DEFAULT 0, price_ticks BIGINT NOT NULL DEFAULT 0,
  quantity_lots BIGINT NOT NULL DEFAULT 0, remaining_lots BIGINT NOT NULL DEFAULT 0,
  ts_ns BIGINT NOT NULL, payload_version SMALLINT NOT NULL DEFAULT 1,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  instrument_id INTEGER NOT NULL REFERENCES symbols (instrument_id)
) PARTITION BY HASH (instrument_id);
CREATE UNIQUE INDEX matching_events_recent_identity ON matching_events_recent (instrument_id, response_stream_id, sequence);
CREATE INDEX idx_matching_events_recent_instrument_seq ON matching_events_recent (instrument_id, sequence DESC);
CREATE INDEX idx_matching_events_recent_order_id ON matching_events_recent (order_id);
CREATE TABLE matching_events_archive (
  sequence BIGINT NOT NULL, response_stream_id INTEGER NOT NULL DEFAULT 0,
  event_kind SMALLINT NOT NULL, order_id BIGINT NOT NULL,
  client_order_id BIGINT NOT NULL DEFAULT 0, participant_id BIGINT NOT NULL DEFAULT 0,
  counterparty_order_id BIGINT NOT NULL DEFAULT 0, price_ticks BIGINT NOT NULL DEFAULT 0,
  quantity_lots BIGINT NOT NULL DEFAULT 0, remaining_lots BIGINT NOT NULL DEFAULT 0,
  ts_ns BIGINT NOT NULL, payload_version SMALLINT NOT NULL DEFAULT 1,
  created_at TIMESTAMPTZ NOT NULL, instrument_id INTEGER NOT NULL
) PARTITION BY RANGE (created_at);
CREATE UNIQUE INDEX matching_events_archive_identity ON matching_events_archive (created_at, instrument_id, response_stream_id, sequence);
CREATE INDEX idx_matching_events_archive_instrument_seq ON matching_events_archive (instrument_id, sequence DESC);
CREATE INDEX idx_matching_events_archive_order_id ON matching_events_archive (order_id);

DO $$ BEGIN
  FOR i IN 0..7 LOOP
    EXECUTE format('CREATE TABLE trades_recent_p%s PARTITION OF trades_recent FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i);
    EXECUTE format('CREATE TABLE matching_events_recent_p%s PARTITION OF matching_events_recent FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i);
  END LOOP;
  FOR i IN 0..15 LOOP
    EXECUTE format('CREATE TABLE fills_recent_p%s PARTITION OF fills_recent FOR VALUES WITH (MODULUS 16, REMAINDER %s)', i, i);
  END LOOP;
END $$;

-- Monthly archive partitions are created on demand: the archive job calls this
-- for the month of every row it is about to move.
CREATE FUNCTION p026_ensure_month(parent TEXT, month DATE) RETURNS VOID LANGUAGE plpgsql AS $$
DECLARE
  child TEXT := parent || '_' || to_char(month, 'YYYYMM');
BEGIN
  IF to_regclass(child) IS NULL THEN
    EXECUTE format('CREATE TABLE %I PARTITION OF %I FOR VALUES FROM (%L) TO (%L)',
      child, parent, date_trunc('month', month)::timestamptz,
      (date_trunc('month', month) + interval '1 month')::timestamptz);
  END IF;
END $$;

SELECT p026_ensure_month(t, CURRENT_DATE)
  FROM unnest(ARRAY['orders_archive', 'trades_archive', 'fills_archive', 'matching_events_archive']) t;

-- Frames without user_id park by order id alone; V3 frames also carry the user.
ALTER TABLE order_parked_updates ADD COLUMN user_id BIGINT;

DROP FUNCTION p026_orders_columns();
DROP FUNCTION p026_orders_checks();
