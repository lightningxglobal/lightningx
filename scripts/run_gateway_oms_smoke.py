#!/usr/bin/env python3
"""Run the two-gateway/two-OMS order route against isolated test services."""

import base64
import hashlib
import hmac
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
from urllib.request import urlopen


def free_ports(count):
    sockets = [socket.socket() for _ in range(count)]
    try:
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in sockets]
    finally:
        for sock in sockets:
            sock.close()


def token(secret, uid):
    def encode(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=")

    header = encode(b'{"alg":"HS256","typ":"JWT"}')
    body = encode(json.dumps({
        "sub": uid, "email": f"oms-{uid}@test.invalid", "exp": int(time.time()) + 900,
    }).encode())
    payload = header + b"." + body
    return (payload + b"." + encode(hmac.digest(secret.encode(), payload, hashlib.sha256))).decode()


def wait_for(check, description, children):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        for name, process in children:
            if process.poll() is not None:
                raise RuntimeError(f"{name} exited with {process.returncode}")
        try:
            if check():
                return
        except (OSError, subprocess.CalledProcessError):
            pass
        time.sleep(0.1)
    raise RuntimeError(f"timeout waiting for {description}")


def main():
    binaries = Path(os.environ["OMS_SMOKE_BIN_DIR"]).resolve()
    driver = Path(os.environ["OMS_SMOKE_AERONMD"]).resolve()
    output = Path(tempfile.mkdtemp(prefix="gateway-oms-smoke-"))
    print(f"logs: {output}", flush=True)
    secret = secrets.token_hex(32)
    password = secrets.token_hex(20)
    db_port, admin0, admin1, gateway7, gateway8 = free_ports(5)
    container = f"oms-smoke-{secrets.token_hex(5)}"
    child_processes = []
    env = dict(os.environ,
        DATABASE_URL=f"postgres://oms:{password}@127.0.0.1:{db_port}/matching",
        AERON_DIR=str(output / "ipc"),
        AERON_DIR_DELETE_ON_START="false", AERON_DIR_DELETE_ON_SHUTDOWN="false",
        AERON_TRANSPORT="ipc", AERON_THREADING_MODE="SHARED", AERON_IPC_TERM_BUFFER_LENGTH="16m",
        PERSIST_QUEUE_CAP="16384", PG_WRITER_QUEUE="65536", PG_RECONCILE_SECS="0",
        DESK_SPIN="false", ENGINE_IDLE_SPINS="0", SYMBOLS="BTC_USDT",
        REDIS_URL="redis://127.0.0.1:1/0", EXCHANGE_JWT_SECRET=secret,
        ORDER_UPDATE_STREAM_COUNT="2", OMS_SHARD_COUNT="2", OMS_GATEWAY_IDS="7,8",
        WS_INLINE_ORDER_SUBMITTED="1",
    )

    def start(name, path, **overrides):
        with (output / f"{name}.log").open("w") as log:
            process = subprocess.Popen(
                [str(path)], cwd=output, env=dict(env, **overrides),
                stdout=log, stderr=subprocess.STDOUT,
            )
        child_processes.append((name, process))

    def sql(statement):
        return subprocess.check_output([
            "docker", "exec", container, "psql", "-v", "ON_ERROR_STOP=1",
            "-qAt", "-U", "oms", "-d", "matching", "-c", statement,
        ], text=True, stderr=subprocess.DEVNULL).strip()

    def ready(port, path):
        with urlopen(f"http://127.0.0.1:{port}{path}", timeout=0.3) as response:
            return response.status == 200

    subprocess.run([
        "docker", "run", "-d", "--pull", "never", "--name", container,
        "-p", f"127.0.0.1:{db_port}:5432", "-e", "POSTGRES_USER=oms",
        "-e", "POSTGRES_DB=matching", "-e", f"POSTGRES_PASSWORD={password}", "postgres:16",
    ], check=True, stdout=subprocess.DEVNULL)
    try:
        wait_for(lambda: sql("SELECT 1") == "1", "PostgreSQL", child_processes)
        start("aeronmd", driver)
        wait_for(lambda: (output / "ipc/cnc.dat").exists(), "Aeron", child_processes)
        start("pg-writer", binaries / "pg-writer")
        wait_for(
            lambda: sql("SELECT to_regclass('public.matching_events') IS NOT NULL") == "t",
            "migrations", child_processes,
        )
        sql("""
            INSERT INTO users (id, email, password_hash)
            VALUES (5, 'oms-5@test.invalid', 'fixture'), (6, 'oms-6@test.invalid', 'fixture');
            INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
            VALUES (5, 'USDT', 1000000000000, 0), (6, 'USDT', 1000000000000, 0);
        """)
        start("engine", binaries / "exchange-engine")
        for shard, port in enumerate((admin0, admin1)):
            start(f"oms-{shard}", binaries / "oms", OMS_SHARD_ID=str(shard), OMS_ADMIN_PORT=str(port))
            wait_for(lambda: ready(port, "/metrics"), f"OMS {shard}", child_processes)
        for instance, port in [(7, gateway7), (8, gateway8)]:
            start(f"gateway-{instance}", binaries / "gateway", GATEWAY_ID=str(instance),
                  GATEWAY_ADDR=f"127.0.0.1:{port}")
            wait_for(lambda: ready(port, "/health"), f"gateway {instance}", child_processes)

        ws = binaries / "examples" / "ws_ack_latency"
        for round_number, ports in enumerate(((gateway7, gateway8), (gateway8, gateway7)), 1):
            log = output / f"probe-{round_number}.log"
            with log.open("w") as file:
                result = subprocess.run(
                    [str(ws)], env=dict(
                        env, WS_PROBE_PORT=str(ports[0]), WS_PROBE_PORTS=json.dumps(ports),
                        WS_PROBE_TOKENS=json.dumps([token(secret, uid) for uid in (5, 6)]),
                        WS_PROBE_WARMUP="4", WS_PROBE_SAMPLES="8",
                        WS_PROBE_NONCE_OFFSET=str((round_number - 1) * 1000),
                    ), stdout=file, stderr=subprocess.STDOUT, timeout=30,
                )
            print(log.read_text(), end="")
            result.check_returncode()
        wait_for(lambda: sql("SELECT count(*) FROM matching_events") == "48",
                 "persisted matching events", child_processes)
        assert sql("""
            SELECT count(*) FROM matching_events
            WHERE response_stream_id <> 200 + (participant_id % 2)
        """) == "0"
        assert sql("SELECT count(*) FROM orders WHERE status = 'CANCELED'") == "24"
        assert sql("SELECT COALESCE(sum(frozen_atoms), 0) FROM accounts WHERE user_id IN (5, 6)") == "0"
        print("24 orders canceled, 48 matching events correctly routed, no remaining frozen balance")
    finally:
        for _, process in reversed(child_processes):
            if process.poll() is None:
                process.terminate()
        for _, process in reversed(child_processes):
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        subprocess.run(["docker", "stop", container], stdout=subprocess.DEVNULL, check=False)


if __name__ == "__main__":
    main()
