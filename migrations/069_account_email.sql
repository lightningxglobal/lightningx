ALTER TABLE users ADD COLUMN email_verified_at timestamptz,
                  ADD COLUMN google_sub text UNIQUE;

CREATE TABLE google_challenges (
    nonce_hash bytea PRIMARY KEY,
    browser_hash bytea NOT NULL,
    session_id text,
    expires_at timestamptz NOT NULL DEFAULT (now()+interval '5 minutes')
);
CREATE INDEX google_challenges_expiry ON google_challenges(expires_at);

CREATE TABLE account_email_codes (
    user_id bigint REFERENCES users(id) ON DELETE CASCADE,
    purpose text NOT NULL,
    address text NOT NULL,
    version bigint NOT NULL,
    digest bytea NOT NULL UNIQUE,
    expires_at timestamptz NOT NULL,
    failures integer NOT NULL DEFAULT 0,
    locked_until timestamptz,
    PRIMARY KEY(user_id,purpose)
);
CREATE TABLE account_email_sends (
    address_hash bytea NOT NULL,
    purpose text NOT NULL,
    sent_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX account_email_budget ON account_email_sends(address_hash,sent_at);
CREATE INDEX account_email_expiry ON account_email_sends(sent_at);
