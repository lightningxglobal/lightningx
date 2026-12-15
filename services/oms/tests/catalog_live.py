"""Run with oms, lightning-data and aeronmd on PATH, plus Docker."""
from contextlib import ExitStack
import json
from pathlib import Path
import secrets
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from catalog_fixture import docker, request, setup, stop, wait


def run(stack, root):
    env = setup(stack, root)
    env.release(1, 250)
    config = root / "oms.json"
    config.write_text(json.dumps(dict(catalog=json.loads(env.config.read_text())["catalog"],
                                      trading_catalog_version=1, catalog_worker_capacity=8)))
    base = "http://" + env.internal + "/mgmt/v1/"

    def status():
        return request(base + "catalog/status", token=env.token)

    def start(expect_failure=False):
        process = env.launch(
            "oms", CATALOG_CONFIG=str(config), DATABASE_URL=env.database,
            REDIS_URL="redis://127.0.0.1:1/0", EXCHANGE_JWT_SECRET=secrets.token_hex(32),
            OMS_SHARD_ID="0", OMS_SHARD_COUNT="1", OMS_GATEWAY_IDS="7", OMS_WORKER_COUNT="2",
            MGMT_ADDR=env.internal, OMS_MGMT_TOKEN=env.token, SYMBOLS="NOT_REAL",
            AERON_DIR=env.ipc, AERON_TRANSPORT="ipc", BACKOFF_IDLE="1,1,10,100",
            PERSIST_QUEUE_CAP="16384", ORDER_UPDATE_STREAM_COUNT="1", PERSIST_SPIN="false",
            DESK_SPIN="false", OMS_AERON_SPIN="false",
        )

        if expect_failure:
            assert process.wait(timeout=10) != 0
            return

        def ready():
            assert process.poll() is None, "OMS exited during startup"
            return status()["sdk"]["redpanda_connected"]

        wait(ready)
        return process

    oms = start()
    request(base + "catalog/status", expected=401)
    assert status()["trading_version"] == status()["admission_version"] == 1
    item = json.loads(docker("exec", env.pg, "psql", "-U", "postgres", "-Atc",
                             "SELECT definition FROM instruments ORDER BY instrument_id LIMIT 1"))
    instrument = env.admin + "/instruments/" + str(item["instrument_id"]) + "/"

    def transition(action, version):
        assert request(instrument + action, None, env.token, "POST")["version"] == version
        wait(lambda: status()["sdk"]["applied_version"] == version)
        assert status()["admission_version"] == version and status()["trading_version"] == 1

    transition("halt", 2)
    docker("stop", "-t", "1", env.rp)
    wait(lambda: not status()["sdk"]["redpanda_connected"])
    transition("close-only", 3)
    docker("start", env.rp)
    wait(lambda: status()["sdk"]["redpanda_connected"])
    transition("resume", 4)
    stop(oms)
    oms = start()
    assert status()["sdk"]["applied_version"] == 4 and status()["trading_version"] == 1
    rules = item["rules"]
    rules["limit_max_qty"] = "1"
    assert request(instrument + "rules", rules, env.token, "PUT")["version"] == 5
    wait(lambda: status()["sdk"]["applied_version"] == 5)
    assert status()["pending_instruments"] == []
    rules["maker_fee_bps"] = "0.25"
    assert request(instrument + "rules", rules, env.token, "PUT")["version"] == 6
    wait(lambda: status()["sdk"]["applied_version"] == 6)
    assert status()["pending_instruments"] == [item["symbol"]]
    print("OMS catalog workers, gRPC gap recovery, pinned restart and pending fees OK")

    tiers = [dict(tier=1, max_notional="1000", max_leverage=10, initial_margin_rate="0.1",
                  maintenance_margin_rate="0.005", maintenance_margin_deduction="0")]
    assert request(instrument + "risk-tiers", tiers, env.token, "PUT")["version"] == 7
    wait(lambda: status()["sdk"]["applied_version"] == 7)
    stop(oms)
    approved = json.loads(config.read_text())
    approved["trading_catalog_version"] = 7
    config.write_text(json.dumps(approved))
    oms = start()
    assert status()["trading_version"] == 7 and status()["pending_instruments"] == []
    tiers[0]["maintenance_margin_rate"] = "0.01"
    assert request(instrument + "risk-tiers", tiers, env.token, "PUT")["version"] == 8
    wait(lambda: status()["sdk"]["applied_version"] == 8)
    assert status()["pending_instruments"] == [item["symbol"]]
    stop(oms)
    approved["trading_catalog_version"] = 8
    config.write_text(json.dumps(approved))
    start(expect_failure=True)
    print("OMS tier approval and unsupported maintenance rejection OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory, ExitStack() as cleanup:
        run(cleanup, Path(directory))
