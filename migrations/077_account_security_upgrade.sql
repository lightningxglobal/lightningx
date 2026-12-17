ALTER TABLE account_totp ADD COLUMN key_version integer NOT NULL DEFAULT 1 CHECK (key_version > 0);
CREATE INDEX account_totp_version ON account_totp(key_version, user_id);
CREATE TABLE account_passkeys (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    handle uuid NOT NULL,
    credential_id bytea UNIQUE NOT NULL,
    credential jsonb NOT NULL,
    sign_count bigint NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used timestamptz
);
CREATE INDEX account_passkey_owner ON account_passkeys(user_id);
CREATE TABLE account_webauthn (
    ticket uuid PRIMARY KEY,
    registration_sid text,
    security_version bigint,
    handle uuid,
    source text NOT NULL,
    summary text NOT NULL,
    state jsonb NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '2 minutes'
);
CREATE INDEX account_webauthn_expiry ON account_webauthn(expires_at);
CREATE INDEX account_audit_history ON audit_log(actor_user_id, id DESC);
