-- Margin accounts persist cash (equity without unrealized PnL) so a restart
-- does not turn the snapshot's unrealized profit into available margin.
-- NULL = row written by a legacy frame; hydrate falls back to equity.
ALTER TABLE risk_accounts ADD COLUMN IF NOT EXISTS cash_atoms BIGINT NULL;
-- Snapshot version: pg-writer only applies a frame newer than the row.
ALTER TABLE risk_accounts ADD COLUMN IF NOT EXISTS version BIGINT NOT NULL DEFAULT 0;
