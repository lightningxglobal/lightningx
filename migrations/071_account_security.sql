ALTER TABLE users ADD COLUMN email_changed_at timestamptz,
                  ADD COLUMN verification_required boolean NOT NULL DEFAULT false,
                  ADD COLUMN anti_phishing text NOT NULL DEFAULT '',
                  ADD COLUMN notify_address boolean NOT NULL DEFAULT true,
                  ADD COLUMN notify_device boolean NOT NULL DEFAULT true;
CREATE TABLE withdrawal_addresses (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id),
    network text NOT NULL,
    address text NOT NULL,
    label text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    available_at timestamptz NOT NULL DEFAULT now()+interval '24 hours',
    removed_at timestamptz
);
CREATE UNIQUE INDEX withdrawal_addresses_active ON withdrawal_addresses(user_id,network,address) WHERE removed_at IS NULL;
CREATE INDEX withdrawal_addresses_user ON withdrawal_addresses(user_id,id);
CREATE TABLE account_notices (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    address text NOT NULL,
    kind text NOT NULL,
    phrase text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    next_attempt timestamptz NOT NULL DEFAULT now(),
    attempts int NOT NULL DEFAULT 0
);
CREATE INDEX account_notices_pending ON account_notices(next_attempt);
CREATE INDEX account_notices_user ON account_notices(user_id,created_at);
CREATE INDEX account_notices_cleanup ON account_notices(created_at);
