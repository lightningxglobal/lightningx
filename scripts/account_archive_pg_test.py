"""Disposable PostgreSQL regression tests for scheduled account governance."""
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

import account_archive as job


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


def exercise(directory):
    sql = job.sql
    for migration in ("017_audit_log", "084_account_events", "085_account_governance"):
        sql((Path(__file__).resolve().parents[1]/"migrations"/(migration+".sql")).read_text())
    sql("""INSERT INTO account_security_events (created_at,action,detail)
           VALUES ('2020-01-01 23:59:59+00','login_ok','{"ok":true}'),
                  ('2020-01-02 00:00:00+00','login_failed',null)""")
    original = sql("SELECT * FROM account_event_history ORDER BY id")
    # Force an error after detaching DEFAULT. The transaction must restore both rows.
    sql("CREATE TABLE account_security_events_20200101(dummy int)")
    try:
        sql("SELECT repair_account_day()")
        raise AssertionError("expected a partition name collision")
    except subprocess.CalledProcessError:
        pass
    assert sql("SELECT count(*) FROM account_security_events_default") == "2"
    assert sql("SELECT * FROM account_event_history ORDER BY id") == original
    sql("DROP TABLE account_security_events_20200101; SELECT repair_account_day()")
    assert sql("SELECT count(*) FROM account_security_events_default") == "1"
    for table in ("account_security_events_default", "account_security_events_20200101"):
        try:
            sql("DELETE FROM "+table)
            raise AssertionError("immutable event deleted")
        except ValueError as error:
            assert b"audit_log is append-only" in error.__cause__.stderr
    sql("SELECT repair_account_day(); SELECT repair_account_day()")
    assert sql("SELECT * FROM account_event_history ORDER BY id") == original
    cfg = dict(directory=str(directory), retention_days=30, remove_verified=True,
               restore_drill_confirmed=True, archive_retention_days=45)
    job.main(cfg)
    assert sql("SELECT count(*) FROM account_security_events") == "2"
    path = directory/"20200101.bin.gz"
    saved = path.read_bytes()
    path.write_bytes(b"broken")
    try:
        job.main(cfg)
        raise AssertionError("accepted damaged archive")
    except ValueError:
        pass
    assert sql("SELECT failed FROM account_archive_job") == "t"
    assert sql("SELECT count(*) FROM account_security_events") == "2"
    path.write_bytes(saved)
    job.main(cfg)
    assert sql("SELECT failed FROM account_archive_job") == "f"
    assert sql("SELECT count(*) FROM account_security_events") == "0"
    sql("""INSERT INTO account_security_events(created_at,action) VALUES ('2020-01-01','late');
           SELECT repair_account_day()""")
    assert sql("SELECT count(*) FROM account_security_events_default") == "1"
    job.main(dict(cfg,restore_day="2020-01-01"))
    assert sql("SELECT * FROM recovered_20200101") == original.splitlines()[0]
    cfg["remove_expired_archives"] = True
    job.main(cfg)
    assert path.exists()
    sql("UPDATE account_archive_manifest SET removed_at=now()-interval '46 days' WHERE day='2020-01-01'")
    path.unlink()
    try:
        job.main(cfg)
        raise AssertionError("missing file reported as purged")
    except ValueError:
        pass
    assert sql("SELECT count(*) FROM account_archive_manifest WHERE purge_started_at IS NOT NULL") == "0"
    path.write_bytes(saved)
    job.main(cfg)
    assert not path.exists() and (directory/"20200102.bin.gz").exists()
    sql("""UPDATE account_archive_manifest SET removed_at=now()-interval '46 days',
           purge_started_at=now() WHERE day='2020-01-02'""")
    (directory/"20200102.bin.gz").unlink()
    job.main(cfg)
    assert sql("SELECT count(*) FROM account_archive_manifest WHERE purged_at IS NOT NULL") == "2"
    print("UTC repair, rollback, immutability, restore, failure recovery and expiry passed")


if __name__ == "__main__":
    for name in list(os.environ):
        if name.startswith("PG"):
            del os.environ[name]
    os.environ.update(POSTGRES_PASSWORD=secrets.token_hex(24))
    container = docker("run", "-d", "--rm", "--tmpfs", "/var/lib/postgresql/data",
                       "-e", "POSTGRES_PASSWORD", "-p", "127.0.0.1::5432", "postgres:16")
    try:
        port = docker("port", container, "5432/tcp").split(":")[-1]
        os.environ.update(PGHOST="127.0.0.1", PGPORT=port, PGUSER="postgres",
                          PGDATABASE="postgres", PGPASSWORD=os.environ["POSTGRES_PASSWORD"])
        for _ in range(100):
            if subprocess.run(["pg_isready", "-q", "-t", "1"]).returncode == 0:
                break
            time.sleep(.1)
        with tempfile.TemporaryDirectory() as tmp:
            exercise(Path(tmp))
    finally:
        docker("rm", "-fv", container)
