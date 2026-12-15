"""Black-box test. Requires Docker, aeronmd, lightning-data and market-data-gateway on PATH."""
from contextlib import ExitStack
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from catalog_fixture import docker, request, setup, stop, wait


def run(stack, root):
    env = setup(stack, root)
    launch, release, config = env.launch, env.release, env.config
    data, public, internal, ipc = env.data, env.public, env.internal, env.ipc
    token, server, rp = env.token, env.server, env.rp
    base = "http://" + public
    api = base + "/api/pub/v1"
    admin = env.admin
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
