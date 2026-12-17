CREATE INDEX insurance_balance_time ON insurance_balance_log(created_at DESC, id DESC);
CREATE TABLE insurance_policy (
    id int PRIMARY KEY CHECK (id = 1),
    policy jsonb NOT NULL,
    paused_peak bigint NOT NULL DEFAULT 0
);
CREATE TABLE insurance_iocs (
    order_id bigint PRIMARY KEY,
    user_id bigint NOT NULL,
    instrument_id integer NOT NULL,
    reserved_atoms bigint NOT NULL CHECK (reserved_atoms >= 0),
    state text NOT NULL CHECK (state IN ('held','diverted','settled')),
    actual_atoms bigint,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE UNIQUE INDEX insurance_user_held ON insurance_iocs(user_id) WHERE state='held';

-- Include the balance carried into the window, even on a quiet market.
CREATE FUNCTION insurance_peak(seconds int) RETURNS bigint LANGUAGE sql STABLE AS $$
    WITH cutoff AS (SELECT statement_timestamp() - make_interval(secs => seconds) AS t)
    SELECT greatest(
        (SELECT max(balance_atoms) FROM insurance_balance_log, cutoff WHERE created_at >= t),
        (SELECT balance_atoms FROM insurance_balance_log, cutoff WHERE created_at < t
          ORDER BY created_at DESC, id DESC LIMIT 1), 0)
$$;

CREATE FUNCTION insurance_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    peak bigint;
    threshold numeric;
    paused bigint;
BEGIN
    SELECT policy,paused_peak INTO p,paused FROM insurance_policy WHERE id=1;
    IF NOT FOUND THEN RETURN NEW; END IF;
    peak := greatest(insurance_peak((p->>'drawdown_window_secs')::int), OLD.balance_atoms);
    threshold := greatest((p->>'reserve_floor_atoms')::bigint,
        ceil(peak::numeric * (10000-(p->>'max_drawdown_bps')::int)/10000));
    IF NEW.balance_atoms < OLD.balance_atoms AND NEW.balance_atoms <
        threshold + (SELECT coalesce(sum(reserved_atoms),0) FROM insurance_iocs WHERE state='held')
    THEN RAISE EXCEPTION 'insurance budget exceeded'; END IF;
    IF NEW.balance_atoms <= threshold THEN
        UPDATE insurance_policy SET paused_peak=greatest(paused,peak) WHERE id=1;
    ELSIF paused > 0 AND NEW.balance_atoms >=
        greatest((p->>'reserve_floor_atoms')::bigint,ceil(paused::numeric*(10000-(p->>'max_drawdown_bps')::int)/10000))
        + ceil(paused::numeric*(p->>'recovery_buffer_bps')::int/10000) THEN
        UPDATE insurance_policy SET paused_peak=0 WHERE id=1;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER insurance_budget BEFORE UPDATE OF balance_atoms ON insurance_fund
    FOR EACH ROW EXECUTE FUNCTION insurance_guard();
