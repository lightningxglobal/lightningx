-- A preparation expires until the coordinator has a durable commit decision.
ALTER TABLE adl_cases
    ADD COLUMN IF NOT EXISTS bankrupt_prepared_until TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS counterparty_prepared_until TIMESTAMPTZ;
