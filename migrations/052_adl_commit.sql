ALTER TABLE adl_cases
    DROP CONSTRAINT adl_cases_status_check,
    ADD COLUMN bankrupt_commit_safe BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN counterparty_commit_safe BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN committed_at TIMESTAMPTZ,
    ADD COLUMN bankrupt_applied_at TIMESTAMPTZ,
    ADD COLUMN counterparty_applied_at TIMESTAMPTZ,
    ADD CHECK (status IN ('pending', 'committed', 'completed', 'aborted')),
    ADD CHECK (NOT bankrupt_commit_safe OR bankrupt_prepared_until IS NOT NULL),
    ADD CHECK (NOT counterparty_commit_safe OR counterparty_prepared_until IS NOT NULL),
    ADD CHECK (
        (committed_at IS NULL AND status <> 'committed'
            AND bankrupt_applied_at IS NULL AND counterparty_applied_at IS NULL)
        OR (committed_at IS NOT NULL AND settlement_plan IS NOT NULL
            AND bankrupt_commit_safe AND counterparty_commit_safe
            AND (CASE WHEN bankrupt_applied_at IS NOT NULL AND counterparty_applied_at IS NOT NULL
                     THEN status = 'completed' ELSE status = 'committed' END))
    );

DROP INDEX adl_cases_open_position;
CREATE UNIQUE INDEX adl_cases_open_position
    ON adl_cases (symbol, bankrupt_user_id)
    WHERE status IN ('pending', 'committed');
