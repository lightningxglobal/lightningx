CREATE TABLE IF NOT EXISTS catalog_operation_receipts (
    operation_id text PRIMARY KEY,
    request_hash bytea NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
