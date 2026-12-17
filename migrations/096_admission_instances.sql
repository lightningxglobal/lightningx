CREATE TABLE IF NOT EXISTS admission_instances (
    kind text NOT NULL,
    instance text NOT NULL,
    version bigint NOT NULL,
    loaded_at bigint NOT NULL,
    refreshed_at bigint NOT NULL,
    denied_ip bigint,
    denied_10s bigint,
    denied_60s bigint,
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(kind, instance)
);
