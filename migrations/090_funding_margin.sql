-- Historical payments have no reliable mode. Never infer it from today's position.
ALTER TABLE funding_payments
    ADD COLUMN margin_mode SMALLINT NOT NULL DEFAULT 0 CHECK (margin_mode IN (0, 1, 2)),
    DROP CONSTRAINT funding_payments_pkey;
ALTER TABLE funding_payments
    ALTER COLUMN margin_mode DROP DEFAULT,
    ADD PRIMARY KEY (user_id, settled_at, instrument_id, margin_mode);
