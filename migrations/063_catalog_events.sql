-- Existing catalogs form the baseline. Only later writes produce events.
CREATE TABLE IF NOT EXISTS catalog_events (
    version BIGINT PRIMARY KEY CHECK (version > 0),
    event_type SMALLINT NOT NULL,
    payload BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS catalog_events_pending
    ON catalog_events (version) WHERE published_at IS NULL;
