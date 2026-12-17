CREATE TABLE IF NOT EXISTS oms_account_controls (
    user_id bigint PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    close_only boolean NOT NULL,
    block_outflow boolean NOT NULL,
    max_leverage smallint CHECK (max_leverage BETWEEN 1 AND 255),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS oms_admin_actions (
    user_id bigint REFERENCES users(id) ON DELETE CASCADE,
    request_id text NOT NULL,
    symbol text,
    status text NOT NULL,
    order_id bigint,
    requested_lots bigint,
    remaining_lots bigint,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, request_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS oms_one_active_action ON oms_admin_actions(user_id)
    WHERE status IN ('draining','submitting','unknown');
