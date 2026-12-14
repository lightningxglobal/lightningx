-- 055: inputs the liquidator needs to judge a position, carried by the OMS in its
-- position persist frames. The liquidator starts from these rows and then follows the
-- OMS's change events, so everything it decides on must be stored. Margin mode is not
-- here: it is read from isolated_margin_markets.
--
-- All four are 0 for "absent": rows written before this migration, and frames from an
-- OMS that does not send them yet.
ALTER TABLE positions
    ADD COLUMN IF NOT EXISTS maintenance_atoms      BIGINT NOT NULL DEFAULT 0 CHECK (maintenance_atoms >= 0),
    ADD COLUMN IF NOT EXISTS bankruptcy_price_ticks BIGINT NOT NULL DEFAULT 0 CHECK (bankruptcy_price_ticks >= 0),
    ADD COLUMN IF NOT EXISTS remainder_order_id     BIGINT NOT NULL DEFAULT 0 CHECK (remainder_order_id >= 0),
    ADD COLUMN IF NOT EXISTS remainder_qty_lots    BIGINT NOT NULL DEFAULT 0 CHECK (remainder_qty_lots >= 0);
