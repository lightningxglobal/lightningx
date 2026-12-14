-- Batch 3 of storing instruments by id: klines, adl_cases, engine_snapshots and
-- exchange_config keep `instrument_id` (symbols.instrument_id) instead of the
-- symbol text. `*_readable` views show the symbol again. `symbols` itself is
-- the dictionary and keeps its text key.

INSERT INTO symbols (symbol, base_asset, quote_asset, active)
SELECT DISTINCT n.symbol, split_part(n.symbol, '_', 1),
       COALESCE(NULLIF(split_part(n.symbol, '_', 2), ''), 'USDT'), FALSE
  FROM (SELECT symbol::text FROM klines UNION SELECT symbol FROM adl_cases
        UNION SELECT symbol FROM engine_snapshots UNION SELECT symbol FROM exchange_config) n
ON CONFLICT (symbol) DO NOTHING;

-- klines
ALTER TABLE klines ADD COLUMN instrument_id INTEGER;
UPDATE klines SET instrument_id = instrument_id_of(symbol);
ALTER TABLE klines ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE klines DROP CONSTRAINT klines_pkey;
DROP INDEX idx_klines_symbol_interval;
ALTER TABLE klines DROP COLUMN symbol;
ALTER TABLE klines ADD PRIMARY KEY (instrument_id, "interval", open_time);
CREATE INDEX idx_klines_instrument_interval ON klines (instrument_id, "interval", open_time DESC);

-- adl_cases
ALTER TABLE adl_cases ADD COLUMN instrument_id INTEGER;
UPDATE adl_cases SET instrument_id = instrument_id_of(symbol);
ALTER TABLE adl_cases ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
DROP INDEX adl_cases_open_position;
ALTER TABLE adl_cases DROP CONSTRAINT adl_cases_pkey;
ALTER TABLE adl_cases DROP COLUMN symbol;
ALTER TABLE adl_cases ADD PRIMARY KEY (instrument_id, bankrupt_user_id, bankrupt_epoch, ioc_order_id);
CREATE UNIQUE INDEX adl_cases_open_position ON adl_cases (instrument_id, bankrupt_user_id)
    WHERE status = ANY (ARRAY['pending'::text, 'committed'::text]);

-- engine_snapshots
ALTER TABLE engine_snapshots ADD COLUMN instrument_id INTEGER;
UPDATE engine_snapshots SET instrument_id = instrument_id_of(symbol);
ALTER TABLE engine_snapshots ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
DROP INDEX idx_engine_snapshots_latest;
ALTER TABLE engine_snapshots DROP COLUMN symbol;
CREATE INDEX idx_engine_snapshots_latest ON engine_snapshots (instrument_id, snapshot_seq DESC);

-- exchange_config
ALTER TABLE exchange_config ADD COLUMN instrument_id INTEGER;
UPDATE exchange_config SET instrument_id = instrument_id_of(symbol);
ALTER TABLE exchange_config ALTER COLUMN instrument_id SET NOT NULL,
    ADD FOREIGN KEY (instrument_id) REFERENCES symbols (instrument_id);
ALTER TABLE exchange_config DROP CONSTRAINT exchange_config_pkey;
ALTER TABLE exchange_config DROP COLUMN symbol;
ALTER TABLE exchange_config ADD PRIMARY KEY (instrument_id);

CREATE VIEW klines_readable AS
SELECT k.*, s.symbol FROM klines k JOIN symbols s ON s.instrument_id = k.instrument_id;
CREATE VIEW adl_cases_readable AS
SELECT a.*, s.symbol FROM adl_cases a JOIN symbols s ON s.instrument_id = a.instrument_id;
CREATE VIEW engine_snapshots_readable AS
SELECT e.*, s.symbol FROM engine_snapshots e JOIN symbols s ON s.instrument_id = e.instrument_id;
CREATE VIEW exchange_config_readable AS
SELECT c.*, s.symbol FROM exchange_config c JOIN symbols s ON s.instrument_id = c.instrument_id;
