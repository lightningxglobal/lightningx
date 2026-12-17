"""Run only from the isolated account stack, never against a deployed database."""
import json
import os
import secrets
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import Request
from unittest.mock import patch

import account_rollout
from catalog_fixture import docker, http, stop, wait
from run_gateway_oms_smoke import free_ports


def archive(root, env, sql):
    db = urlsplit(env.database)
    directory = root / "archive"
    directory.mkdir(mode=0o700)
    config = root / "archive.json"
    command = [sys.executable, "-B", str(Path(account_rollout.__file__).with_name("account_archive.py")), str(config)]
    local = dict(os.environ, PGHOST=db.hostname, PGPORT=str(db.port), PGDATABASE="postgres",
                 PGUSER=db.username, PGPASSWORD=db.password)
    sql("""CREATE TABLE account_security_events_20200101 PARTITION OF account_security_events
           FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-01-02 00:00+00');
           INSERT INTO account_security_events(actor_user_id,action,created_at)
           VALUES(NULL,'login_failed','2020-01-01 23:59+00');
           INSERT INTO audit_log(actor_user_id,action,created_at) VALUES(11,'login_failed','2020-01-02 00:00+00')""")
    config.write_text(json.dumps(dict(directory=str(root/"unavailable"))))
    result=subprocess.run(command,env=local,capture_output=True)
    assert result.returncode!=0 and b"private archive directory" in result.stderr
    assert sql("SELECT count(*) FROM account_security_events_20200101")=="1"
    config.write_text(json.dumps(dict(directory=str(directory))))
    subprocess.run(command, check=True, env=local)
    assert sql("SELECT count(*) FROM account_security_events_20200101")=="1"
    config.write_text(json.dumps(dict(directory=str(directory), restore_day="2020-01-01")))
    subprocess.run(command, check=True, env=local)
    assert sql("SELECT count(*) FROM recovered_20200101 WHERE actor_user_id IS NULL")=="1"
    assert sql("SELECT count(*) FROM account_event_history WHERE created_at BETWEEN '2020-01-01' AND '2020-01-02'")=="2"
    print("Partition export, verified restore and old/new history passed",flush=True)


def replicas(root, env, common, peers, control, totp_key, credential, primary, start_primary):
    # Exercise the real control protocol and service restarts. LB and installer
    # are fixture callbacks, not commands on the developer's machine.
    other = root / "other.json"
    other.write_text(json.dumps(dict(instance_id="test-other")))
    port = free_ports(1)[0]
    alt = dict(common, **peers, **control, ACCOUNT_PORT=str(port), ACCOUNT_TOTP_KEY=totp_key)
    alt.pop("ACCOUNT_PROJECTION_CONFIG")
    alt["ACCOUNT_MAINTENANCE_CONFIG"]=str(other)
    starts = [start_primary, lambda:env.launch("account-service", **alt)]
    processes = [primary,starts[1]()]
    nodes = [dict(id=name, endpoint="http://"+addr, timeout=10, admin_env="TEST_CONTROL",
                  gateway_id=7,gateway_env="TEST_PEER") for name,addr in
             [("test-account",env.internal),("test-other",f"127.0.0.1:{port}")]]
    active = {0,1}

    def hook(node, key):
        i = nodes.index(node)
        assert 1-i in active and account_rollout.control(nodes[1-i])["mode"]=="RUNNING"
        if key=="drain":
            active.discard(i)
        elif key=="install":
            assert i not in active
            stop(processes[i])
            processes[i] = starts[i]()
        elif key=="join":
            assert account_rollout.control(node)["mode"]=="RUNNING"
            active.add(i)
        elif key=="check":
            assert active=={0,1}

    with patch.dict(os.environ,TEST_CONTROL=control["ACCOUNT_ADMIN_TOKEN"],TEST_PEER=credential),patch.object(account_rollout,"hook",hook):
        wait(lambda: account_rollout.control(nodes[1])["mode"]=="RUNNING")
        for node in nodes:
            node["sha256"]=account_rollout.control(node)["sha256"]
            assert len(node["sha256"])==64
            account_rollout.upgrade(node)
    stop(processes[1])
    print("Both account replicas restored maintenance after restart and resumed",flush=True)
    return processes[0]


def observe(env, secret, second, active, sql):
    def get(addr):
        req = Request("http://"+addr+"/internal/v1/authorization/metrics",
                      headers={"Authorization":"Bearer "+secret})
        with http.open(req,timeout=2) as result:
            return {k:float(v) for k,v in (row.split() for row in result.read().decode().splitlines())}
    for addr in (env.public,second):
        wait(lambda: get(addr)["gateway_auth_bus_total"]>0)
    valid=active.read_text()
    active.write_text("incomplete")
    try:
        docker("pause",env.rp)
        try:
            time.sleep(1.2)
            sql("INSERT INTO users(id,email,password_hash) VALUES (190002,'sync@test.invalid','fixture')")
            target=int(sql("SELECT revision FROM account_auth_head"))
            for addr in (env.public,second):
                wait(lambda: get(addr)["gateway_auth_revision"]==target and get(addr)["gateway_auth_age_seconds"]<0.5)
        finally:
            docker("unpause",env.rp)
    finally:
        active.write_text(valid)
    # Reject gRPC at gateway 7 but keep the signed broker stream continuously busy.
    active.write_text(secrets.token_hex(32))
    try:
        time.sleep(1.2)
        started=time.monotonic()
        while time.monotonic()-started<6:
            sql("UPDATE users SET admin_frozen=NOT admin_frozen WHERE id=190002")
            target+=1
            state=get(env.public)
            assert state["gateway_auth_age_seconds"]<2,state
            time.sleep(.08)
        wait(lambda: get(env.public)["gateway_auth_revision"]==target)
        print("Continuous broker stream stayed fresh without valid RPC credentials",flush=True)
    finally:
        active.write_text(valid)
        time.sleep(1.2)
    samples=[]
    for i in range(100):
        # End-to-end upper bound including docker exec, SQL commit and both HTTP reads.
        started=time.perf_counter()
        sql("UPDATE users SET admin_frozen=NOT admin_frozen WHERE id=190002")
        target+=1
        for addr in (env.public,second):
            while get(addr)["gateway_auth_revision"]<target:
                if time.perf_counter()-started>5:
                    raise TimeoutError("authorization propagation")
                time.sleep(.001)
        samples.append((time.perf_counter()-started)*1000)
    samples.sort()
    print("Two gateway freeze/unfreeze upper bound ms n=100 p50/p90/p99/max",
          *[round(samples[i],3) for i in (49,89,98,99)],flush=True)
    print("Both SDKs received broker traffic and caught up over gRPC with invalid token file",flush=True)
