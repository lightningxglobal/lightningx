-- Share the original sequence to preserve cursor pagination during rolling upgrades.
CREATE TABLE account_security_events (
 id bigint NOT NULL DEFAULT nextval('audit_log_id_seq'),
 actor_user_id bigint,action varchar(40) NOT NULL,ip text,detail jsonb,
 created_at timestamptz NOT NULL DEFAULT now(),
 PRIMARY KEY(created_at,id)
) PARTITION BY RANGE(created_at);
CREATE INDEX account_events_actor ON account_security_events(actor_user_id,id DESC);
CREATE INDEX account_events_failure ON account_security_events(actor_user_id,created_at DESC) WHERE action='login_failed';
CREATE TRIGGER events_no_mutate BEFORE UPDATE OR DELETE ON account_security_events
 FOR EACH ROW EXECUTE FUNCTION audit_log_immutable();

CREATE FUNCTION prepare_account_days() RETURNS void LANGUAGE plpgsql SET timezone='UTC' AS $$
DECLARE d date; name text;
BEGIN
 IF NOT pg_try_advisory_xact_lock(840031) THEN RETURN; END IF;
 FOR i IN 0..7 LOOP
  d=current_date+i;
  name='account_security_events_'||to_char(d,'YYYYMMDD');
  IF to_regclass(name) IS NULL THEN
   IF to_regclass('account_security_events_default') IS NOT NULL THEN
    IF EXISTS (SELECT 1 FROM account_security_events_default WHERE created_at>=d AND created_at<d+1) THEN CONTINUE; END IF;
   END IF;
   EXECUTE format('CREATE TABLE %I PARTITION OF account_security_events FOR VALUES FROM (%L) TO (%L)',name,d,d+1);
  END IF;
 END LOOP;
END $$;
SELECT prepare_account_days();
CREATE TABLE account_security_events_default PARTITION OF account_security_events DEFAULT;
CREATE VIEW account_event_history AS SELECT id,actor_user_id,action,ip,detail,created_at FROM audit_log
 UNION ALL SELECT id,actor_user_id,action,ip,detail,created_at FROM account_security_events;
CREATE TABLE account_archive_manifest(
 day date PRIMARY KEY, rows_saved bigint NOT NULL, sha256 text NOT NULL, path text NOT NULL,
 format_version int NOT NULL, verified_at timestamptz NOT NULL, removed_at timestamptz
);
