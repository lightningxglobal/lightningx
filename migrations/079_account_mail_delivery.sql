ALTER TABLE account_notices ADD COLUMN retryable boolean NOT NULL DEFAULT false;
CREATE TABLE account_mail_delivery (
 id bigserial PRIMARY KEY,
 user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
 notice_id bigint,
 purpose text NOT NULL,
 outcome text NOT NULL CHECK(outcome IN ('accepted','failed','expired','captured')),
 created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX account_delivery_user ON account_mail_delivery(user_id,id DESC);
CREATE INDEX account_delivery_expiry ON account_mail_delivery(created_at);
