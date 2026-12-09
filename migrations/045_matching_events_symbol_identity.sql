-- On a live, populated database operators can prebuild this index CONCURRENTLY.
CREATE UNIQUE INDEX IF NOT EXISTS matching_events_symbol_identity
    ON matching_events (symbol, response_stream_id, sequence);
ALTER TABLE matching_events
    DROP CONSTRAINT matching_events_pkey,
    ADD PRIMARY KEY USING INDEX matching_events_symbol_identity;
