"""Query real positions before and after catalog changes in an isolated stack."""
from contextlib import ExitStack
from decimal import Decimal
import json
from pathlib import Path
import secrets
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from catalog_fixture import docker, request, setup, wait
from run_gateway_oms_smoke import token


def run(stack, root):
    env = setup(stack, root)
    env.release(1, 250)
    cfg = root / "query.json"
    cfg.write_text(json.dumps(dict(catalog=json.loads(env.config.read_text())["catalog"],
                                   trading_catalog_version=1, catalog_worker_capacity=8)))

    def sql(statement):
        return docker("exec", env.pg, "psql", "-U", "postgres", "-qAtc", statement)

    item = json.loads(sql("SELECT definition FROM instruments ORDER BY instrument_id LIMIT 1"))
    ident = int(item["instrument_id"])
    uid = int(sql("INSERT INTO users(email,password_hash) VALUES ('query@test.invalid','x') RETURNING id"))
    sql(f"INSERT INTO positions(user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms) "
        f"VALUES ({uid},{ident},'long',7,55,2,12345678)")
    secret = secrets.token_hex(32)
    env.launch("query-service", DATABASE_URL=env.database, CATALOG_CONFIG=str(cfg), REDIS_URL="",
               EXCHANGE_JWT_SECRET=secret, QUERY_PORT=env.public.split(":")[1])
    base = "http://" + env.public
    wait(lambda: request(base + "/health")["status"] == "ok")
    url = base + "/api/positions"
    request(url, expected=401)
    auth = token(secret, uid)
    rules = item["rules"]

    def check(version):
        page = request(url, token=auth)
        row, = page["items"]
        assert row["symbol"] == item["symbol"] and row["used_margin"] == "0.12345678"
        assert Decimal(row["quantity"]) == 7 * Decimal(rules["limit_qty_step"])
        assert Decimal(row["entry_price"]) == 55 * Decimal(rules["tick_size"])
        return page["catalog_version"] == version

    assert check(1)
    admin = env.admin + "/instruments/" + str(ident) + "/"
    request(admin + "halt", None, env.token, "POST")
    wait(lambda: check(2))
    docker("stop", "-t", "1", env.rp)
    request(admin + "resume", None, env.token, "POST")
    wait(lambda: check(3))
    print("Query positions, auth, halt and gRPC catch-up OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        run(stack, Path(tmp))
