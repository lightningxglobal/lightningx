CREATE TABLE funding_samples (
    instrument_id INTEGER NOT NULL REFERENCES symbols(instrument_id),
    sampled_at_ms BIGINT NOT NULL,
    index_price_atoms BIGINT NOT NULL CHECK (index_price_atoms > 0),
    impact_bid_atoms BIGINT NOT NULL,
    impact_ask_atoms BIGINT NOT NULL,
    impact_notional_atoms BIGINT NOT NULL,
    premium_e9 BIGINT NOT NULL,
    premium_avg_e9 BIGINT NOT NULL,
    predicted_rate_e9 BIGINT NOT NULL,
    PRIMARY KEY (instrument_id, sampled_at_ms)
);

CREATE TABLE funding_decisions (
    instrument_id INTEGER NOT NULL REFERENCES symbols(instrument_id),
    settled_at_ms BIGINT NOT NULL,
    next_settlement_at_ms BIGINT NOT NULL CHECK (next_settlement_at_ms > settled_at_ms),
    rate_e9 BIGINT NOT NULL,
    mark_price_ticks BIGINT NOT NULL CHECK (mark_price_ticks > 0),
    index_price_atoms BIGINT NOT NULL CHECK (index_price_atoms > 0),
    premium_avg_e9 BIGINT NOT NULL,
    interest_rate_e9 BIGINT NOT NULL,
    interval_secs INTEGER NOT NULL CHECK (interval_secs > 0),
    sample_count INTEGER NOT NULL CHECK (sample_count >= 0),
    published_at TIMESTAMPTZ,
    PRIMARY KEY (instrument_id, settled_at_ms)
);
CREATE INDEX funding_unpublished ON funding_decisions (settled_at_ms, instrument_id)
    WHERE published_at IS NULL;

-- Legacy settlements have no sample provenance. Keep it unknown.
ALTER TABLE funding_history
    ADD UNIQUE (instrument_id, settled_at),
    ADD COLUMN index_price_atoms BIGINT,
    ADD COLUMN premium_avg_e9 BIGINT,
    ADD COLUMN interest_rate_e9 BIGINT,
    ADD COLUMN interval_secs INTEGER,
    ADD COLUMN sample_count INTEGER;
DROP INDEX idx_funding_history_instrument_time;
CREATE OR REPLACE VIEW funding_history_readable AS
SELECT h.id, h.rate_e9, h.mark_price_ticks, h.settled_at, h.long_paid_atoms,
       h.short_received_atoms, h.fund_residue_atoms, h.instrument_id, s.symbol,
       h.index_price_atoms, h.premium_avg_e9, h.interest_rate_e9, h.interval_secs, h.sample_count
FROM funding_history h JOIN symbols s USING (instrument_id);

-- The account update emits receipts before the same transaction writes
-- final totals to history. A missing boundary must abort the commit.
CREATE TABLE funding_payments (
    user_id BIGINT NOT NULL,
    instrument_id INTEGER NOT NULL,
    settled_at TIMESTAMPTZ NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('long','short')),
    qty_lots BIGINT NOT NULL,
    amount_atoms BIGINT NOT NULL CHECK (amount_atoms <> 0),
    PRIMARY KEY (user_id, settled_at, instrument_id),
    FOREIGN KEY (instrument_id, settled_at) REFERENCES funding_history(instrument_id, settled_at)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);
