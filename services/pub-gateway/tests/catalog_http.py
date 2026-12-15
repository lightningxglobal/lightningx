"""Black-box test. Requires Docker, aeronmd, lightning-data and market-data-gateway on PATH."""
import json
import os
from contextlib import ExitStack
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import build_opener, ProxyHandler, Request


http = build_opener(ProxyHandler({}))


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


def run(stack, root):
    def container(*args):
        cid = docker("run", "-d", *args)
        stack.callback(docker, "rm", "-fv", cid)
        return cid

    def launch(binary, **env):
        process = subprocess.Popen([binary], env={**os.environ, **env})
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
    port = broker.split(":")[1]
    rp = container("-p", broker + ":" + port, "docker.redpanda.com/redpandadata/redpanda:v24.3.7",
                   "redpanda", "start", "--mode", "dev-container", "--smp", "1",
                   "--memory", "512M", "--reserve-memory", "0M", "--kafka-addr", "0.0.0.0:" + port,
                   "--advertise-kafka-addr", broker, "--set", "redpanda.auto_create_topics_enabled=false")
    wait(lambda: docker("exec", pg, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"))
    wait(lambda: docker("exec", rp, "rpk", "cluster", "info", "-X", "brokers=" + broker))
    docker("exec", rp, "rpk", "topic", "create", "catalog.events", "-p", "1", "-r", "1",
           "-X", "brokers=" + broker)
    config = root / "gateway.json"

    def release(version, interval=60000):
        tmp = root / "next"
        tmp.write_text(json.dumps({"public_catalog_version": version, "catalog": {
            "grpc_endpoints": ["http://" + grpc], "version_check_interval_ms": interval,
            "redpanda": {"topic": "catalog.events", "brokers": [broker]}}}))
        tmp.replace(config)

    release(1)
    os.environ.pop("DATABASE_URL_FILE", None)
    token = secrets.token_hex(16)
    server = launch("lightning-data", DATA_ADDR=data, DATA_MGMT_ADDR=mgmt,
                    DATA_MGMT_TOKEN=token, DATA_CATALOG_GRPC_ADDR=grpc, CATALOG_CONFIG=str(config),
                    DATABASE_URL=f"postgres://postgres:{password}@{pg_addr}/postgres")
    ipc = str(root / "aeron")
    launch("aeronmd", AERON_DIR=ipc, AERON_THREADING_MODE="SHARED")
    wait(lambda: (root / "aeron/cnc.dat").exists())
    wait(lambda: isinstance(request("http://" + data + "/api/tickers"), list))
    base = "http://" + public
    api = base + "/api/pub/v1"
    admin = "http://" + mgmt + "/api/pri/v1/admin"
    status_path = "/internal/v1/catalog/status"

    def status():
        return request("http://" + internal + status_path)

    def gateway():
        process = launch("market-data-gateway", MARKET_DATA_ADDR=public, MARKET_BBO_ADDR=internal,
                         MARKET_DATA_FALLBACK_URL="http://" + data, CATALOG_CONFIG=str(config),
                         AERON_DIR=ipc, AERON_TRANSPORT="ipc")
        wait(lambda: status()["sdk"]["redpanda_connected"])
        return process

    gw = gateway()
    assets = request(api + "/assets")
    contracts = request(api + "/instruments")
    assert assets["version"] == contracts["version"] == 1
    assert len(contracts["instruments"]) == 3
    assert all(set(a) == {"asset_id", "code", "name", "scale", "display_scale"} for a in assets["assets"])
    for item in contracts["instruments"]:
        assert request(api + "/instruments/" + item["symbol"]) == {"version": 1, "instrument": item}
        assert not {"matcher_instance_id", "risk_tiers", "funding"} & item.keys()
        assert "maker_fee_bps" not in item["rules"] and item["rules"]["tick_size"]
    for path in ["/api/assets", "/api/instruments", "/api/pub/instruments", status_path,
                 "/api/pri/v1/admin/assets", "/api/pub/v1/instruments/UNKNOWN"]:
        request(base + path, expected=404)
    request(api + "/assets", method="POST", expected=405)
    print("v1 HTTP OK", len(assets["assets"]), "assets,", len(contracts["instruments"]), "instruments")

    instrument = admin + "/instruments/" + str(item["instrument_id"])
    assert request(instrument + "/halt", None, token, "POST")["version"] == 2
    created = request(admin + "/assets", dict(code="ZZ", name="Example", scale=8,
                      display_scale=4, active=True), token, "POST")["asset"]
    wait(lambda: status()["sdk"]["applied_version"] == 3)
    assert request(api + "/instruments") == contracts and request(api + "/assets") == assets
    release(2)
    wait(lambda: status()["public_version"] == 2)
    detail = api + "/instruments/" + item["symbol"]
    assert request(detail)["instrument"]["trading_mode"] == "HALTED"
    assert request(api + "/assets") == dict(assets, version=2)
    print("Redpanda v3 received, exact historical v2 published")
    stop(gw)
    release(2, 250)
    gateway()
    assert status()["public_version"] == 2
    release(3, 250)
    wait(lambda: status()["public_version"] == 3)
    assert any(a["code"] == "ZZ" for a in request(api + "/assets")["assets"])
    docker("stop", "-t", "3", rp)
    request(admin + "/assets/" + str(created["asset_id"]),
            dict(name="Example", display_scale=4, active=False), token, "PUT")
    wait(lambda: status()["sdk"]["applied_version"] == 4)
    release(4, 250)
    wait(lambda: status()["public_version"] == 4)
    assert request(api + "/assets") == dict(assets, version=4)
    docker("start", rp)
    wait(lambda: status()["sdk"]["redpanda_connected"])
    draft = {k: item[k] for k in ("product_type", "payoff_type", "underlying_asset_id",
             "quote_asset_id", "settlement_asset_id", "margin_asset_id", "price_scale",
             "qty_scale", "qty_unit", "multiplier", "multiplier_asset_id")}
    draft.update(symbol="DRAFT_USDT", display_name="Draft")
    assert request(admin + "/instruments", draft, token, "POST")["version"] == 5
    wait(lambda: status()["sdk"]["applied_version"] == 5)
    release(5, 250)
    wait(lambda: status()["public_version"] == 5)
    request(api + "/instruments/DRAFT_USDT", expected=404)
    assert len(request(api + "/instruments")["instruments"]) == 3
    stop(server)
    wait(lambda: not status()["sdk"]["grpc_connected"])
    assert request(api + "/assets") == dict(assets, version=5)
    assert request(detail)["version"] == 5
    print("restart, live release, gRPC gap recovery and cached HTTP reads OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory, ExitStack() as cleanup:
        run(cleanup, Path(directory))
