"""No OMS is running. A forwarded order gives 502, a local refusal gives 400."""
from contextlib import ExitStack
import json
from pathlib import Path
import secrets
import sys
import tempfile
from urllib.error import HTTPError
from urllib.request import Request

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from catalog_fixture import docker, http, request, setup, wait
from run_gateway_oms_smoke import token


def run(stack, root):
    env = setup(stack, root)
    env.release(1, 250)
    cfg = root / "gateway-trading.json"
    cfg.write_text(json.dumps(dict(catalog=json.loads(env.config.read_text())["catalog"],
                                   trading_catalog_version=1, catalog_worker_capacity=8)))
    secret = secrets.token_hex(32)
    gateway = env.launch("gateway", CATALOG_CONFIG=str(cfg), EXCHANGE_JWT_SECRET=secret,
                         GATEWAY_ADDR=env.public, GATEWAY_ID="7", OMS_SHARD_COUNT="1",
                         AERON_DIR=env.ipc, AERON_TRANSPORT="ipc", GATEWAY_AERON_SPIN="false",
                         DATABASE_URL=env.database, REDIS_URL="redis://127.0.0.1:1/0")
    base = "http://" + env.public
    wait(lambda: http.open(base + "/health", timeout=1).read() == b"ok")
    item = json.loads(docker("exec", env.pg, "psql", "-U", "postgres", "-Atc",
                             "SELECT definition FROM instruments ORDER BY instrument_id LIMIT 1"))
    url = env.admin + "/instruments/" + str(item["instrument_id"]) + "/"
    headers = {"Authorization": "Bearer " + token(secret, 5), "Content-Type": "application/json"}

    def order(**extra):
        assert gateway.poll() is None
        body = dict(symbol=item["symbol"], side="buy", margin_mode="cross", order_type="gtc", price="100", quantity="1", **extra)
        req = Request(base + "/api/pri/v1/orders", headers=headers, data=json.dumps(body).encode())
        try:
            http.open(req, timeout=2)
        except HTTPError as error:
            if error.code == 400:
                assert json.load(error)["reason"] == "instrument_not_trading"
            return error.code
        raise AssertionError("order accepted without OMS")

    assert order() == 502
    request(url + "halt", None, env.token, "POST")
    wait(lambda: order() == 400)
    request(base + "/api/pri/v1/orders", {}, None, "POST", expected=401)
    assert order(client_order_id="retry") == 400
    assert order(reduce_only=True) == 400
    docker("stop", "-t", "1", env.rp)
    request(url + "close-only", None, env.token, "POST")
    wait(lambda: order(reduce_only=True) == 502)
    assert order() == 400
    docker("start", env.rp)
    request(url + "resume", None, env.token, "POST")
    wait(lambda: order() == 502)
    rules = item["rules"]
    rules["maker_fee_bps"] = "0.25"
    request(url + "rules", rules, env.token, "PUT")
    wait(lambda: order() == 400)
    print("Gateway local admission, auth, retries, gRPC catch-up, resume and incompatible fees OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        run(stack, Path(tmp))
