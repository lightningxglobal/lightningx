CREATE TABLE account_public_keys (
    key_id text PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id),
    public_key bytea NOT NULL UNIQUE CHECK(octet_length(public_key)=32),
    scope text[] NOT NULL,
    ip_allowlist text[] NOT NULL,
    label text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT now()+interval '180 days',
    revoked_at timestamptz
);
CREATE INDEX account_public_keys_owner ON account_public_keys(user_id,created_at);
CREATE TABLE account_signatures (
    digest bytea PRIMARY KEY,
    expires_at timestamptz NOT NULL
);
CREATE INDEX account_signatures_expiry ON account_signatures(expires_at);
