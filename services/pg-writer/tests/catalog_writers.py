"""Both writers consume new identities even when the event broker goes away."""
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from catalog_fixture import docker, isolated_env, request, setup, stop, wait


def run(stack, root):
    env = setup(stack, root)
    env.release(1, 250)
    redis = docker("run", "-d", "-p", "127.0.0.1::6379", "redis:7-alpine")
    stack.callback(docker, "rm", "-fv", redis)
    config = dict(isolated_env(), DATABASE_URL=env.database, AERON_DIR=env.ipc,
                  REDIS_URL="redis://" + docker("port", redis, "6379/tcp") + "/0",
                  CATALOG_CONFIG=str(env.config), PG_WRITER_QUEUE="16384", RUST_LOG="info")
    writers = {}
    for name in ("pg-writer", "redis-writer"):
        path = root / name
        log = stack.enter_context(path.open("w"))
        proc = subprocess.Popen([name], env=config, stdout=log, stderr=log)
        stack.callback(stop, proc)
        writers[path] = proc

    def installed(version, count):
        for path, proc in writers.items():
            assert proc.poll() is None, path.name
            if f"writer catalog v{version} installed, {count} identities" not in path.read_text():
                return False
        return True

    def sql(query):
        return docker("exec", env.pg, "psql", "-U", "postgres", "-Atc", query)

    count = int(sql("SELECT count(*) FROM symbols WHERE instrument_id IS NOT NULL"))
    wait(lambda: installed(1, count))
    item = json.loads(sql("SELECT definition FROM instruments ORDER BY instrument_id LIMIT 1"))
    draft = {k: item[k] for k in ("product_type", "payoff_type", "underlying_asset_id",
             "quote_asset_id", "settlement_asset_id", "margin_asset_id", "price_scale",
             "qty_scale", "qty_unit", "multiplier", "multiplier_asset_id")}
    for version in (2, 3):
        if version == 3:
            docker("stop", "-t", "1", env.rp)
        draft.update(symbol=f"NEW{version}_USDT", display_name="Draft")
        assert request(env.admin + "/instruments", draft, env.token, "POST")["version"] == version
        wait(lambda: installed(version, count + version - 1))
    print("PG and Redis writers installed new IDs, including gRPC fallback")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        run(stack, Path(tmp))
