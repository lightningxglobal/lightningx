CREATE TABLE account_tier_pin (
    user_id bigint PRIMARY KEY REFERENCES users(id),
    tier smallint NOT NULL CHECK(tier BETWEEN 0 AND 15),
    reason text NOT NULL,
    operator_id bigint NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE test_coin_requests(
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id),
    trading_id bigint NOT NULL REFERENCES users(id),
    operation_id text NOT NULL,
    amount_atoms bigint NOT NULL CHECK(amount_atoms>0),
    failure text,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE(user_id,operation_id)
);
CREATE INDEX test_coin_history ON test_coin_requests(user_id,id DESC);
CREATE INDEX test_coin_quota ON test_coin_requests(user_id,created_at DESC) WHERE failure IS NULL;
