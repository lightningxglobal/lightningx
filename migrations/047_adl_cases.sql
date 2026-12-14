CREATE TABLE IF NOT EXISTS adl_cases (
    symbol TEXT NOT NULL,
    ioc_order_id NUMERIC(20, 0) NOT NULL CHECK (ioc_order_id > 0),
    bankrupt_user_id BIGINT NOT NULL CHECK (bankrupt_user_id > 0),
    bankrupt_owner SMALLINT NOT NULL CHECK (bankrupt_owner BETWEEN 0 AND 99),
    bankrupt_epoch NUMERIC(20, 0) NOT NULL CHECK (bankrupt_epoch > 0),
    bankrupt_side SMALLINT NOT NULL CHECK (bankrupt_side IN (0, 1)),
    bankrupt_version NUMERIC(20, 0) NOT NULL CHECK (bankrupt_version >= 0),
    counterparty_user_id BIGINT NOT NULL CHECK (counterparty_user_id > 0),
    counterparty_owner SMALLINT NOT NULL CHECK (counterparty_owner BETWEEN 0 AND 99),
    counterparty_epoch NUMERIC(20, 0) NOT NULL CHECK (counterparty_epoch > 0),
    counterparty_version NUMERIC(20, 0) NOT NULL CHECK (counterparty_version >= 0),
    decision_epoch NUMERIC(20, 0) NOT NULL CHECK (decision_epoch > 0),
    qty_lots BIGINT NOT NULL CHECK (qty_lots > 0),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'completed', 'aborted')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (bankrupt_user_id <> counterparty_user_id),
    PRIMARY KEY (symbol, bankrupt_user_id, bankrupt_epoch, ioc_order_id)
);

-- New IOC orders may arrive while the previous ADL case awaits its owners.
CREATE UNIQUE INDEX IF NOT EXISTS adl_cases_open_position
    ON adl_cases (symbol, bankrupt_user_id)
    WHERE status = 'pending';
