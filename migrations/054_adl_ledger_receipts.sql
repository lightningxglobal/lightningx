ALTER TABLE adl_cases
    ADD COLUMN bankrupt_projection JSONB,
    ADD COLUMN counterparty_projection JSONB,
    ADD COLUMN ledger_receipt JSONB,
    ADD CHECK (bankrupt_projection IS NULL OR bankrupt_prepared_until IS NOT NULL),
    ADD CHECK (counterparty_projection IS NULL OR counterparty_prepared_until IS NOT NULL),
    ADD CHECK (ledger_receipt IS NULL OR status = 'completed');
