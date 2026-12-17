CREATE TABLE IF NOT EXISTS admin_operations (
    operation_id text PRIMARY KEY,
    operator text NOT NULL REFERENCES admin_operators(name),
    idem_key text NOT NULL,
    fingerprint bytea NOT NULL,
    action text NOT NULL,
    target text NOT NULL,
    reason text NOT NULL,
    ticket text NOT NULL,
    state text NOT NULL CHECK(state IN ('pending','unknown','applied','failed')),
    receipt jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz,
    UNIQUE(operator,idem_key)
);
CREATE INDEX IF NOT EXISTS admin_operations_pending ON admin_operations(created_at)
    WHERE state IN ('pending','unknown');
CREATE TABLE IF NOT EXISTS admin_audit_events (
    event_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT now(),
    operation_id text REFERENCES admin_operations(operation_id),
    operator text NOT NULL,
    business text NOT NULL,
    action text NOT NULL,
    target text NOT NULL,
    result text NOT NULL,
    ticket text NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS admin_audit_actor ON admin_audit_events(operator,event_id);
CREATE INDEX IF NOT EXISTS admin_audit_operation ON admin_audit_events(operation_id);
