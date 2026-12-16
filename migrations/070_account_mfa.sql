CREATE TABLE account_totp (
    user_id bigint PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    encrypted_seed bytea NOT NULL,
    enabled boolean NOT NULL DEFAULT false,
    pending_until timestamptz NOT NULL DEFAULT now()+interval '10 minutes',
    last_step bigint NOT NULL DEFAULT -1,
    failure_since timestamptz,
    failures int NOT NULL DEFAULT 0,
    locked_until timestamptz
);
CREATE TABLE account_recovery_codes (
    user_id bigint REFERENCES account_totp(user_id) ON DELETE CASCADE,
    digest bytea NOT NULL,
    PRIMARY KEY(user_id,digest)
);
CREATE TABLE account_known_devices (
    user_id bigint REFERENCES users(id) ON DELETE CASCADE,
    summary text NOT NULL,
    source text NOT NULL,
    PRIMARY KEY (user_id,summary,source)
);
INSERT INTO account_known_devices SELECT DISTINCT user_id,summary,source FROM account_sessions;
CREATE TABLE account_login_tickets (
    digest bytea PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    version bigint NOT NULL,
    summary text NOT NULL,
    source text NOT NULL,
    email_digest bytea,
    failures int NOT NULL DEFAULT 0,
    expires_at timestamptz NOT NULL DEFAULT now()+interval '5 minutes'
);
CREATE INDEX account_ticket_expiry ON account_login_tickets(expires_at);
