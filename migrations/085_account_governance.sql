-- Keep the manifest after file expiry. A recorded intent distinguishes an interrupted
-- unlink from a file that disappeared before the job approved its removal.
ALTER TABLE account_archive_manifest ADD COLUMN purge_started_at timestamptz,
 ADD COLUMN purged_at timestamptz;
CREATE TABLE account_archive_job (
 singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
 started_at timestamptz, last_success timestamptz, failed boolean NOT NULL DEFAULT false
);
INSERT INTO account_archive_job DEFAULT VALUES;

CREATE FUNCTION repair_account_day() RETURNS void LANGUAGE plpgsql SET timezone='UTC' AS $$
DECLARE d date;
BEGIN
 IF NOT pg_try_advisory_xact_lock(840031) THEN RETURN; END IF;
 SELECT min(created_at)::date INTO d FROM account_security_events_default e
 WHERE created_at<current_date AND NOT EXISTS
 (SELECT 1 FROM account_archive_manifest m WHERE m.day=e.created_at::date);
 IF d IS NULL THEN RETURN; END IF;

 -- Detach only inside this transaction. The parent trigger is cloned again on ATTACH.
 LOCK TABLE ONLY account_security_events IN ACCESS EXCLUSIVE MODE;
 ALTER TABLE account_security_events DETACH PARTITION account_security_events_default;
 EXECUTE format('CREATE TABLE %I PARTITION OF account_security_events FOR VALUES FROM (%L) TO (%L)',
                'account_security_events_'||to_char(d,'YYYYMMDD'),d,d+1);
 WITH moved AS (
    DELETE FROM account_security_events_default WHERE created_at>=d AND created_at<d+1 RETURNING *
 )
 INSERT INTO account_security_events SELECT * FROM moved;
 ALTER TABLE account_security_events ATTACH PARTITION account_security_events_default DEFAULT;
END $$;
