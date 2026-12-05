-- Status/fill changes that reached pg-writer before the order's insert
-- frame (several publisher threads share the persist queue, so a fill or a
-- cancel can overtake the insert). pg-writer parks the change here and
-- applies it, in the same transaction, when the insert lands; the parked
-- row is then removed. The orders row itself is never deleted.
CREATE TABLE IF NOT EXISTS order_parked_updates (
    id           BIGINT PRIMARY KEY,
    filled_atoms BIGINT NOT NULL,
    status       VARCHAR(20) NOT NULL,
    parked_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
