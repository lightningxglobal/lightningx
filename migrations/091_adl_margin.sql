-- Drain active cases before upgrading. Historical rows have no reliable mode.
ALTER TABLE adl_cases
    ADD COLUMN bankrupt_mode SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN counterparty_mode SMALLINT NOT NULL DEFAULT 0,
    ADD CONSTRAINT adl_case_modes CHECK (
        (bankrupt_mode IN (1,2) AND counterparty_mode IN (1,2))
        OR (status IN ('completed','aborted') AND bankrupt_mode=0 AND counterparty_mode=0)
    );
ALTER TABLE adl_cases
    ALTER COLUMN bankrupt_mode DROP DEFAULT,
    ALTER COLUMN counterparty_mode DROP DEFAULT;
DROP VIEW adl_cases_readable;
CREATE VIEW adl_cases_readable AS
SELECT a.*, s.symbol FROM adl_cases a JOIN symbols s ON s.instrument_id = a.instrument_id;
