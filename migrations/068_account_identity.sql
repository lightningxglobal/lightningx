ALTER TABLE users
    ADD COLUMN login_name text,
    ADD COLUMN phone text,
    ADD COLUMN security_version bigint NOT NULL DEFAULT 0,
    ADD COLUMN admin_frozen boolean NOT NULL DEFAULT false,
    ADD COLUMN self_frozen boolean NOT NULL DEFAULT false,
    ADD COLUMN withdrawal_blocked_until timestamptz,
    ADD COLUMN failed_logins int NOT NULL DEFAULT 0,
    ADD COLUMN failure_window timestamptz,
    ADD COLUMN locked_until timestamptz;
CREATE UNIQUE INDEX users_email_canonical ON users(lower(btrim(email)));
CREATE UNIQUE INDEX users_login_name ON users(login_name) WHERE login_name IS NOT NULL;
CREATE UNIQUE INDEX users_phone ON users(phone) WHERE phone IS NOT NULL;
CREATE TABLE account_sessions (
    sid text PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id),
    device_id text UNIQUE NOT NULL,
    summary text NOT NULL,
    source text NOT NULL,
    security_version bigint NOT NULL,
    started_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT now() + interval '12 hours',
    last_seen timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz
);
CREATE INDEX account_sessions_user ON account_sessions(user_id, started_at DESC);
CREATE INDEX account_sessions_revoked ON account_sessions(expires_at) WHERE revoked_at IS NOT NULL;
CREATE TABLE account_operations (
    owner_id bigint NOT NULL,
    kind text NOT NULL,
    operation_id text NOT NULL,
    fingerprint bytea NOT NULL,
    result_id text NOT NULL,
    PRIMARY KEY(owner_id, kind, operation_id)
);
CREATE TABLE account_revoked_keys (
    fingerprint text PRIMARY KEY,
    revoked_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX account_security_changes ON users(id)
    WHERE security_version > 0 OR self_frozen OR admin_frozen;
