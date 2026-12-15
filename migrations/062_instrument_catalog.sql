-- Each change appends only the affected object. A committed version names
-- a consistent cut across assets, definitions, rules and lifecycle changes.
BEGIN;
CREATE TABLE IF NOT EXISTS instrument_catalog_head (
    singleton boolean PRIMARY KEY CHECK (singleton),
    version bigint NOT NULL CHECK (version >= 0)
);
INSERT INTO instrument_catalog_head VALUES (true, 0) ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS assets (
    asset_id integer NOT NULL CHECK (asset_id BETWEEN 1 AND 65535),
    version bigint NOT NULL CHECK (version > 0),
    definition jsonb NOT NULL,
    PRIMARY KEY (asset_id, version)
);

-- Keep the existing ID allocator and all historical foreign keys intact.
CREATE TABLE IF NOT EXISTS instruments (
    instrument_id integer NOT NULL REFERENCES symbols(instrument_id),
    version bigint NOT NULL CHECK (version > 0),
    definition jsonb NOT NULL,
    PRIMARY KEY (instrument_id, version)
);
COMMIT;
