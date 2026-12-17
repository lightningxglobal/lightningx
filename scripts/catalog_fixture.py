"""Isolated PostgreSQL, Redpanda, Aeron and lightning-data for Catalog tests."""
import json
import os
from contextlib import ExitStack
import secrets
import socket
import sys
import subprocess
from types import SimpleNamespace
import time
from urllib.error import HTTPError, URLError
from urllib.request import build_opener, ProxyHandler, Request


http = build_opener(ProxyHandler({}))


def isolated_env():
    env = os.environ.copy()
    for name in ("DATABASE_URL_FILE", "DATABASE_URL", "GATEWAY_AUTH_DATABASE_URL",
                 "PERSIST_CONFIG", "FUNDING_CONFIG", "CATALOG_CONFIG", "RISK_FEED_GRPC_URL",
                 "LIQUIDATOR_DB_URL", "LIQUIDATOR_COMMAND_CHANNEL", "GATEWAY_OMS_MGMT_TARGETS",
                 "DATA_MGMT_ADDR", "DATA_CATALOG_GRPC_ADDR", "MATCHER_EXECUTION_DIR",
                 "ACCOUNT_MAIL_CONFIG", "ACCOUNT_MAIL_FROM", "ACCOUNT_SMTP_PASSWORD", "RESEND_API_KEY",
                 "EXCHANGE_ARCHIVE_CONTROL"):
        env.pop(name, None)
    env["REDIS_URL"] = "redis://127.0.0.1:1/0"
    return env


def request(url, body=None, token=None, method="GET", expected=200):
    req = Request(url, method=method)
    if token:
        req.add_header("Authorization", "Bearer " + token)
    if body is not None:
        req.add_header("Content-Type", "application/json")
        req.data = json.dumps(body).encode()
    try:
        with http.open(req, timeout=2) as response:
            assert response.status == expected, (url, response.status)
            return json.load(response)
    except HTTPError as error:
        assert error.code == expected, (url, error.code, error.read())


def wait(check):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (URLError, subprocess.CalledProcessError):
            pass
        time.sleep(0.1)
    raise TimeoutError(check)


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


def stop(process):
    if process.poll() is None:
        process.kill()
    process.wait()


def start_broker(stack, broker):
    port = broker.split(":")[1]
    rp = docker("run", "-d", "-p", broker + ":" + port, "docker.redpanda.com/redpandadata/redpanda:v24.3.7",
                   "redpanda", "start", "--mode", "dev-container", "--smp", "1",
                   "--memory", "512M", "--reserve-memory", "0M", "--kafka-addr", "0.0.0.0:" + port,
                   "--advertise-kafka-addr", broker, "--set", "redpanda.auto_create_topics_enabled=false")
    stack.callback(docker, "rm", "-fv", rp)
    wait(lambda: docker("exec", rp, "rpk", "cluster", "info", "-X", "brokers=" + broker))
    docker("exec", rp, "rpk", "topic", "create", "catalog.events", "-p", "1", "-r", "1",
           "-X", "brokers=" + broker)
    return rp


def setup(stack, root):
    def container(*args):
        cid = docker("run", "-d", *args)
        stack.callback(docker, "rm", "-fv", cid)
        return cid

    def launch(binary, **env):
        process = subprocess.Popen([binary], env={**isolated_env(), **env}, stdin=subprocess.DEVNULL, stdout=sys.stderr)
        stack.callback(stop, process)
        return process

    with ExitStack() as sockets:
        addresses = []
        for _ in range(6):
            sock = sockets.enter_context(socket.socket())
            sock.bind(("127.0.0.1", 0))
            addresses.append("127.0.0.1:" + str(sock.getsockname()[1]))
        data, mgmt, grpc, public, internal, broker = addresses

    password = secrets.token_hex(16)
    pg = container("-p", "127.0.0.1::5432", "-e", "POSTGRES_PASSWORD=" + password,
                   "--tmpfs", "/var/lib/postgresql/data", "postgres:16")
    pg_addr = docker("port", pg, "5432/tcp")
    rp = start_broker(stack, broker)
    wait(lambda: docker("exec", pg, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"))
    config = root / "gateway.json"

    def release(version, interval=60000):
        tmp = root / "next"
        tmp.write_text(json.dumps({"public_catalog_version": version, "catalog": {
            "grpc_endpoints": ["http://" + grpc], "version_check_interval_ms": interval,
            "redpanda": {"topic": "catalog.events", "brokers": [broker]}}}))
        tmp.replace(config)

    release(1)
    token = secrets.token_hex(16)
    database = f"postgres://postgres:{password}@{pg_addr}/postgres"
    server = launch("lightning-data", DATA_ADDR=data, DATA_MGMT_ADDR=mgmt,
                    DATA_MGMT_TOKEN=token, DATA_CATALOG_GRPC_ADDR=grpc, CATALOG_CONFIG=str(config),
                    DATABASE_URL=database)
    ipc = str(root / "aeron")
    launch("aeronmd", AERON_DIR=ipc, AERON_THREADING_MODE="SHARED")
    wait(lambda: (root / "aeron/cnc.dat").exists())
    wait(lambda: isinstance(request("http://" + data + "/api/tickers"), list))
    return SimpleNamespace(
        launch=launch, config=config, release=release, database=database, token=token,
        data=data, public=public, internal=internal, ipc=ipc, server=server, rp=rp, pg=pg,
        admin="http://" + mgmt + "/api/pri/v1/admin",
    )


if __name__ == "__main__":
    # Rust integration tests own the child stdin. EOF releases every service.
    from pathlib import Path
    import tempfile

    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        root = Path(tmp)
        env = setup(stack, root)
        cfg = root / "trading.json"
        cfg.write_text(json.dumps(dict(catalog=json.loads(env.config.read_text())["catalog"],
                                       trading_catalog_version=1, catalog_worker_capacity=8)))
        print(json.dumps(dict(DATABASE_URL=env.database, AERON_DIR=env.ipc,
                              CATALOG_CONFIG=str(cfg), TMPDIR=tmp)), flush=True)
        sys.stdin.read()
