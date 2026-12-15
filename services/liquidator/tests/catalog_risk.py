"""Isolated OMS and liquidator catalog test. Requires release binaries, Docker and aeronmd."""
from contextlib import ExitStack
import json
import os
import subprocess
from pathlib import Path
import secrets
import socket
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from catalog_fixture import docker, request, setup, wait


def run(stack, root):
    env = setup(stack, root)
    env.release(1, 250)
    config = root / "trading.json"
    config.write_text(json.dumps(dict(catalog=json.loads(env.config.read_text())["catalog"],
                                      trading_catalog_version=1, catalog_worker_capacity=8)))
    tests = {"--indexed-trigger": ("liquidator", "indexed_trigger"),
             "--oms-marks": ("lightning-test-suite", "oms_mark_prices")}
    if sys.argv[1:]:
        package, target = tests[sys.argv[1]]
        subprocess.run(["cargo", "test", "--locked", "-p", package, "--test", target,
                        "--", "--ignored", "--nocapture"], check=True,
                       env=dict(os.environ, DATABASE_URL=env.database, AERON_DIR=env.ipc,
                                CATALOG_CONFIG=str(config), CATALOG_TEST_CONFIG=str(config),
                                REDIS_URL="redis://127.0.0.1:1/0", AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY="true"))
        return
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        grpc = "127.0.0.1:" + str(sock.getsockname()[1])
    marks = root / "marks.json"
    marks.write_text(json.dumps([dict(symbol="BTC_USDT", price_atoms=5_000_000_000_000)]))
    feed = env.launch("risk-feed", RISK_FEED_GRPC_ADDR=grpc, RISK_FEED_TEST_MARKS_FILE=str(marks))
    common = dict(AERON_DIR=env.ipc, AERON_TRANSPORT="ipc", BACKOFF_IDLE="1,1,10,100",
                  OMS_SHARD_COUNT="1", ORDER_UPDATE_STREAM_COUNT="1")
    writer = env.launch("pg-writer", **common, DATABASE_URL=env.database, PG_WRITER_QUEUE="16384",
                        PG_RECONCILE_SECS="0")
    common.update(CATALOG_CONFIG=str(config), LIQUIDATOR_OWNER_EPOCH="1", LIQUIDATOR_EPOCH="1",
                  LIQUIDATOR_COMMAND_CHANNEL="aeron:ipc", RISK_FEED_GRPC_URL="http://" + grpc)
    oms = env.launch("oms", **common, DATABASE_URL=env.database, REDIS_URL="redis://127.0.0.1:1/0",
                     EXCHANGE_JWT_SECRET=secrets.token_hex(32), OMS_SHARD_ID="0", OMS_GATEWAY_IDS="7",
                     OMS_WORKER_COUNT="2", MGMT_ADDR=env.internal, OMS_MGMT_TOKEN=env.token,
                     PERSIST_QUEUE_CAP="16384", PERSIST_SPIN="false", DESK_SPIN="false", OMS_AERON_SPIN="false")
    url = "http://{}/mgmt/v1/catalog/status"
    wait(lambda: request(url.format(env.internal), token=env.token))
    risk = env.launch("liquidator", **common, LIQUIDATOR_DB_URL=env.database,
                      LIQUIDATOR_MGMT_ADDR=env.public, LIQUIDATOR_MGMT_TOKEN=env.token)

    def applied(version, connected):
        for process in (feed, writer, oms, risk):
            assert process.poll() is None, process.args
        for address in (env.internal, env.public):
            status = request(url.format(address), token=env.token)
            assert status["trading_version"] == 1
            sdk = status["sdk"]
            if sdk["applied_version"] != version or sdk["redpanda_connected"] != connected:
                return False
        return True

    wait(lambda: applied(1, True))
    request(url.format(env.public), expected=401)
    item = json.loads(docker("exec", env.pg, "psql", "-U", "postgres", "-Atc",
                             "SELECT definition FROM instruments ORDER BY instrument_id LIMIT 1"))
    instrument = env.admin + "/instruments/" + str(item["instrument_id"]) + "/"
    assert request(instrument + "halt", None, env.token, "POST")["version"] == 2
    wait(lambda: applied(2, True))
    docker("stop", "-t", "1", env.rp)
    wait(lambda: applied(2, False))
    assert request(instrument + "resume", None, env.token, "POST")["version"] == 3
    wait(lambda: applied(3, False))
    docker("start", env.rp)
    wait(lambda: applied(3, True))
    rules = item["rules"]
    rules["maker_fee_bps"] = "0.25"
    assert request(instrument + "rules", rules, env.token, "PUT")["version"] == 4
    wait(lambda: applied(4, True))
    assert request(url.format(env.internal), token=env.token)["pending_instruments"] == [item["symbol"]]
    print("OMS + liquidator workers applied v2-v4, including gRPC recovery, pinned at v1")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        run(stack, Path(tmp))
