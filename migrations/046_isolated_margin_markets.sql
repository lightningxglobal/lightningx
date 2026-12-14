-- Owner-selected isolated markets. An absent row retains the legacy cross mode.
CREATE TABLE IF NOT EXISTS isolated_margin_markets (
    user_id BIGINT NOT NULL REFERENCES users(id),
    symbol TEXT NOT NULL,
    PRIMARY KEY (user_id, symbol)
);
