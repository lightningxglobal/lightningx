-- The bankrupt account's owner chooses the price for both settlement legs.
ALTER TABLE adl_cases ADD COLUMN IF NOT EXISTS settlement_price_ticks BIGINT
    CHECK (settlement_price_ticks > 0);
