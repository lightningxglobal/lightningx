"""Schedule with a private JSON config. libpq connection is supplied via PG*."""
from contextlib import contextmanager, ExitStack
import datetime
import fcntl
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


def sql(statement, cwd=None):
    try:
        return subprocess.check_output(
            ["psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-v", "VERBOSITY=verbose"],
            cwd=cwd, stderr=subprocess.PIPE,
            input=("SET TIME ZONE 'UTC'; SET lock_timeout='250ms';\n"+statement+"\n").encode()
        ).decode().strip()
    except subprocess.CalledProcessError as error:
        # Explicit RAISE EXCEPTION from archive validation is not a transient SQL failure.
        if b"P0001:" in (error.stderr or b""):
            raise ValueError("archive database validation failed") from error
        raise


def digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as src:
        for chunk in iter(lambda: src.read(1024*1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def verify(path, expected):
    if path.is_symlink() or digest(path) != expected:
        raise ValueError("archive checksum mismatch")


def archive(directory, day, remove=False, restore=False):
    suffix = day.strftime("%Y%m%d")
    table = "account_security_events_"+suffix
    path = directory/(suffix+".bin.gz")
    stamp = day.isoformat()
    previous = sql(f"SELECT sha256 FROM account_archive_manifest WHERE day='{stamp}'")
    with tempfile.TemporaryDirectory(dir=directory) as work:
        raw = Path(work)/"rows.bin"
        if not previous:
            if restore:
                raise ValueError("missing archive manifest")
            sql(fr"\copy (SELECT * FROM {table} ORDER BY id) TO 'rows.bin' WITH (FORMAT binary)",work)
            tmp = Path(work)/"archive.gz"
            with raw.open("rb") as src, tmp.open("wb") as out:
                with gzip.GzipFile(fileobj=out, mode="wb",mtime=0) as gz:
                    shutil.copyfileobj(src,gz)
                out.flush()
                os.fsync(out.fileno())
            previous = digest(tmp)
            if not path.exists():
                os.link(tmp,path)
                fd = os.open(directory,os.O_RDONLY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
        verify(path,previous)
        with gzip.open(path,"rb") as src, raw.open("wb") as out:
            shutil.copyfileobj(src,out)
        target = "recovered_"+suffix if restore else "stage"
        temp = "" if restore else "TEMP"
        load = fr"""BEGIN;
CREATE {temp} TABLE {target} (LIKE account_security_events);
\copy {target} FROM 'rows.bin' WITH (FORMAT binary)
"""
        if restore:
            sql(load+f"""CREATE INDEX ON {target}(actor_user_id,created_at);
DO $$ BEGIN IF (SELECT count(*) FROM {target}) IS DISTINCT FROM
 (SELECT rows_saved FROM account_archive_manifest WHERE day='{stamp}') THEN
 RAISE EXCEPTION 'restore count mismatch'; END IF; END $$;
COMMIT;""",work)
            print("Restored isolated table",target)
            return
        # Verify the exact set including anonymous rows before recording success.
        prune = ""
        if remove:
            if not sql(f"SELECT 1 FROM account_archive_manifest WHERE day='{stamp}' AND removed_at IS NULL"):
                raise ValueError("pruning requires an earlier verified run")
            prune = f"""DROP TABLE {table};
UPDATE account_archive_manifest SET removed_at=now() WHERE day='{stamp}';"""
        sql(load+f"""LOCK TABLE {table} IN SHARE MODE;
DO $$ BEGIN
 IF NOT EXISTS (SELECT 1 FROM pg_inherits WHERE inhparent='account_security_events'::regclass
 AND inhrelid='{table}'::regclass) OR EXISTS
 ((TABLE stage EXCEPT ALL TABLE {table}) UNION ALL (TABLE {table} EXCEPT ALL TABLE stage))
 OR EXISTS(SELECT 1 FROM stage WHERE created_at::date<>'{stamp}') THEN
 RAISE EXCEPTION 'partition mismatch'; END IF;
END $$;
INSERT INTO account_archive_manifest(day,rows_saved,sha256,path,format_version,verified_at)
SELECT '{stamp}',count(*),'{previous}','{path.name}',1,now() FROM stage
ON CONFLICT(day) DO UPDATE SET verified_at=now();
{prune}
COMMIT;""",work)
        print(stamp, "removed" if remove else "verified")


def retention(config):
    online = config.get("retention_days", 365)
    stored = config.get("archive_retention_days")
    for days in (online, stored if "archive_retention_days" in config else 1):
        if type(days) is not int or days < 1:
            raise ValueError("invalid retention days")
    prune = config.get("remove_verified") is True and config.get("restore_drill_confirmed") is True
    if config.get("remove_expired_archives") is True:
        if not prune or stored is None:
            raise ValueError("archive expiry requires explicit retention and verified removal")
        return online, prune, stored
    return online, prune, None


def expire(directory, days):
    rows = sql(f"""SELECT day, sha256, purge_started_at IS NOT NULL
 FROM account_archive_manifest
 WHERE removed_at < now()-make_interval(days=>{days}) AND purged_at IS NULL
 ORDER BY day""")
    for row in rows.splitlines():
        stamp, checksum, started = row.split("|")
        day = datetime.date.fromisoformat(stamp)
        path = directory/(day.strftime("%Y%m%d")+".bin.gz")
        if path.is_symlink():
            raise ValueError("archive symlink")
        if path.exists():
            verify(path, checksum)
        elif started != "t":
            raise ValueError("archive missing before expiry")
        if started != "t":
            sql(f"UPDATE account_archive_manifest SET purge_started_at=now() WHERE day='{stamp}'")
        path.unlink(missing_ok=True)
        sql(f"UPDATE account_archive_manifest SET purged_at=now() WHERE day='{stamp}'")
        print(stamp, "archive expired")


def run(config, started=None):
    directory = Path(config["directory"])
    if "restore_day" in config:
        return archive(directory,datetime.date.fromisoformat(config["restore_day"]),restore=True)
    days, prune, stored = retention(config)
    due = sql(f"""SELECT c.relname FROM pg_inherits i JOIN pg_class c ON c.oid=i.inhrelid
 WHERE inhparent='account_security_events'::regclass AND c.relname ~ '^account_security_events_[0-9]{{8}}$'
 AND right(c.relname,8)<to_char(current_date-{days},'YYYYMMDD') ORDER BY 1""")
    for name in due.splitlines():
        if not re.fullmatch(r"account_security_events_[0-9]{8}",name):
            raise ValueError("unexpected partition")
        day = datetime.datetime.strptime(name[-8:],"%Y%m%d").date()
        prior = sql(f"""SELECT verified_at < to_timestamp({started})
 FROM account_archive_manifest WHERE day='{day}'""")
        if not prior or (prune and prior == "t"):
            archive(directory, day, remove=bool(prune and prior))
    if stored is not None:
        expire(directory, stored)


@contextmanager
def exclusive(directory):
    if not directory.is_absolute() or directory.is_symlink() or not directory.is_dir() or directory.stat().st_mode & 0o077:
        raise OSError("provide an absolute private archive directory")
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
    finally:
        os.close(fd)


def main(config):
    os.umask(0o077)
    if "restore_day" in config:
        with exclusive(Path(config["directory"])):
            return run(config)
    with ExitStack() as stack:
        scheduled(config, stack)


def scheduled(config, stack):
    started = None
    locked = False
    for attempt in range(3):
        try:
            if not locked:
                stack.enter_context(exclusive(Path(config["directory"])))
                locked = True
            if started is None:
                started = sql("UPDATE account_archive_job SET started_at=clock_timestamp() RETURNING extract(epoch FROM started_at)")
            run(config, started)
            sql("UPDATE account_archive_job SET failed=false, last_success=clock_timestamp()")
            return
        except Exception as error:
            if not locked and isinstance(error, BlockingIOError):
                raise
            if attempt < 2 and isinstance(error, (OSError, subprocess.CalledProcessError)):
                print("account archive retry", attempt+1, type(error).__name__, file=sys.stderr)
                time.sleep(2**attempt)
                continue
            sql("UPDATE account_archive_job SET failed=true")
            raise


if __name__=="__main__":
    main(json.loads(Path(sys.argv[1]).read_text()))
