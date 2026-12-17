-- Drain the old writer before migration. Only current positions have a known mode.
ALTER TABLE positions ADD COLUMN margin_mode smallint NOT NULL DEFAULT 1
    CHECK (margin_mode IN (1, 2));
UPDATE positions p SET margin_mode = 2
FROM isolated_margin_markets m
WHERE p.user_id = m.user_id AND p.instrument_id = m.instrument_id;
ALTER TABLE positions DROP CONSTRAINT positions_pkey,
    ADD PRIMARY KEY (user_id, instrument_id, margin_mode);
CREATE OR REPLACE VIEW positions_readable AS
SELECT p.user_id, p.side, p.qty_lots, p.entry_price_ticks, p.leverage,
       p.used_margin_atoms, p.updated_at, p.cost_atoms, p.maintenance_atoms,
       p.bankruptcy_price_ticks, p.remainder_order_id, p.remainder_qty_lots,
       p.instrument_id, s.symbol, p.margin_mode
FROM positions p JOIN symbols s ON s.instrument_id = p.instrument_id;
