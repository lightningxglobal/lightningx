-- Fail fast instead of queueing behind long reads: the ALTER TABLEs below
-- need a brief ACCESS EXCLUSIVE lock on trades and trade_side_pnl, and a
-- queued one would block every writer behind it. The whole file is one
-- transaction, so a timeout applies nothing; RESET at the end keeps the
-- setting off the pooled connection that ran it.
SET lock_timeout = '5s';

-- Per-side trading fees. pg-writer stores each side's fee on the trade row
-- (trades.buy_fee_atoms / sell_fee_atoms). The trade row and the two side
-- frames are published by different threads and can land in any order or
-- batch, so the side's fee is also kept on its trade_side_pnl row: a trade
-- row inserted after its sides reads the fees from there.
ALTER TABLE trade_side_pnl
    ADD COLUMN IF NOT EXISTS fee_atoms BIGINT NOT NULL DEFAULT 0;

-- Fees may be negative (maker rebates). Prices and quantities stay
-- non-negative. Every existing row already satisfies the stricter old
-- check, so the new one is added NOT VALID: no table scan, enforced for
-- new and updated rows.
ALTER TABLE trades DROP CONSTRAINT IF EXISTS trades_atoms_nonnegative;
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'trades_price_quantity_nonnegative'
    ) THEN
        ALTER TABLE trades
            ADD CONSTRAINT trades_price_quantity_nonnegative
            CHECK (price_atoms >= 0 AND quantity_atoms >= 0) NOT VALID;
    END IF;
END $$;

RESET lock_timeout;
