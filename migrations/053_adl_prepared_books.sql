ALTER TABLE adl_cases
    ADD COLUMN bankrupt_prepared_book JSONB,
    ADD COLUMN counterparty_prepared_book JSONB,
    ADD CHECK (bankrupt_prepared_book IS NULL OR bankrupt_commit_safe),
    ADD CHECK (counterparty_prepared_book IS NULL OR counterparty_commit_safe);
