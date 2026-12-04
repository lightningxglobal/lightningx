-- Wallet <-> trading-account transfers. direction / status / reject_reason
-- hold lightning_model::{TransferDirection, TransferStatus,
-- TransferRejectReason} codes. Every state change is guarded by
-- `WHERE status = 1` (Pending) so money moves at most once per row.
CREATE TABLE IF NOT EXISTS transfers (
    id                 BIGSERIAL PRIMARY KEY,
    user_id            BIGINT NOT NULL REFERENCES users(id),
    trading_account_no SMALLINT NOT NULL DEFAULT 0,
    asset              VARCHAR(20) NOT NULL,
    direction          SMALLINT NOT NULL,
    amount_atoms       BIGINT NOT NULL CHECK (amount_atoms > 0),
    status             SMALLINT NOT NULL,
    reject_reason      SMALLINT,
    client_transfer_id TEXT NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at        TIMESTAMPTZ,
    UNIQUE (user_id, client_transfer_id)
);
CREATE INDEX IF NOT EXISTS transfers_pending ON transfers (id) WHERE status = 1;
