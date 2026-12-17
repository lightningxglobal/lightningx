"""Use only the temporary database and processes owned by run_case."""
import argparse
import base64
import hashlib
import hmac
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from run_gateway_oms_baseline import Case, free_ports, run_case, wait_for
from run_limit_validation import Scenario

ROOT = Path(__file__).resolve().parents[1]


class Admin(Scenario):
    def __init__(self, args, root):
        super().__init__(args, root, "on")
        self.endpoints = []

    def configure(self, name, env):
        super().configure(name, env)
        if name.startswith("oms-"):
            self.endpoints.append(dict(id=name, service="oms", addr=env["MGMT_ADDR"],
                                       shard=int(env["OMS_SHARD_ID"]), token_env="OMS_MGMT_TOKEN"))
        elif name.startswith("gateway-"):
            self.endpoints.append(dict(id=name, service="pri-gateway", addr=env["GATEWAY_ADDR"]))

    def setup(self, start, env, sql, children, ready, broker_id):
        self.start, self.env, self.ready = start, env, ready

    def funded(self, ports, credentials, children, sql):
        for file in sorted((ROOT / "services/admin/migrations").glob("*.sql")):
            sql(file.read_text())
        account, api = free_ports(2)
        token = secrets.token_hex(32)
        peer = secrets.token_hex(32)
        trust = self.root / "trust.json"
        trust.write_text(json.dumps({"7": "ACCOUNT_ADMIN_PEER_KEY"}))
        self.start("account-service", ACCOUNT_PORT=str(account), ACCOUNT_HOST="127.0.0.1",
                   ACCOUNT_GATEWAY_CONFIG=str(trust), ACCOUNT_ADMIN_PEER_KEY=peer,
                   ACCOUNT_ADMIN_TOKEN=token, ACCOUNT_ADMIN_ACTOR="1", EXCHANGE_ENV="test")
        wait_for(lambda: self.ready(account), "Account", children)
        address = f"127.0.0.1:{account}"
        self.endpoints.append(dict(id="account", service="account", addr=address))
        inventory = self.root / "inventory.json"
        inventory.write_text(json.dumps(self.endpoints))
        origin = f"http://127.0.0.1:{api}"
        config = dict(ADMIN_DATABASE_URL=self.env["DATABASE_URL"], ADMIN_ORIGIN=origin,
                      ADMIN_FACTOR_KEY=secrets.token_hex(32), ADMIN_ADDR=f"127.0.0.1:{api}",
                      ADMIN_INSTANCES=str(inventory), ACCOUNT_ADMIN_ADDR=address,
                      ACCOUNT_ADMIN_TOKEN=token, ACCOUNT_ADMIN_PEER_ID="7", ACCOUNT_ADMIN_PEER_KEY=peer)
        seed = secrets.token_bytes(20)
        login = dict(name="validation", password=secrets.token_hex(22),
                     code=base64.b32encode(seed).decode())
        subprocess.run([self.args.bin_dir / "admin", "bootstrap"], input=json.dumps(login).encode(),
                       env=dict(self.env, **config), check=True)
        self.start("admin", **config)
        wait_for(lambda: self.ready(api), "admin", children)
        url = origin + "/api/pri/v1/admin"
        digest = hmac.digest(seed, int(time.time() // 30).to_bytes(8, "big"), hashlib.sha1)
        i = digest[-1] & 15
        login["code"] = f"{(int.from_bytes(digest[i:i+4], 'big') & 0x7fffffff) % 1000000:06d}"
        with urlopen(Request(url + "/session/login", json.dumps(login).encode(),
                             {"Content-Type": "application/json", "Origin": origin}), timeout=5) as r:
            cookie = next(h.split(";")[0] for h in r.headers.get_all("Set-Cookie")
                          if h.startswith("__Host-admin="))

        def read(path):
            with urlopen(Request(url + path, headers={"Cookie": cookie}), timeout=5) as response:
                return json.load(response)

        shards = int(self.env["OMS_SHARD_COUNT"])
        for uid in range(1000, 1000 + shards):
            path = f"/accounts/{uid}"
            result = read(path + "/positions")
            assert result["account"] == str(uid) and result["group"] == str(uid % shards)
            assert result["positions"] == [] and result["trading"]["equity"] != "0"
            assert read(path + "/transfers")["items"][0]["client_transfer_id"] == f"bench-{uid}"
            try:
                read(path + "/positions?group=9")
            except HTTPError as error:
                assert error.code == 400
            else:
                raise AssertionError("foreign shard accepted")
        wait_for(lambda: all(i.get("health", {}).get("status") in ("ok", "degraded")
                             for i in read("/subsystems")["subsystems"]), "instance cache", children)
        assert len(read("/subsystems")["subsystems"]) == len(self.endpoints)
        print("Verified live balances, transfers, shard binding and health:", shards, "OMS")
        if self.args.mode == "check":
            timings = []
            for _ in range(200):
                start = time.monotonic_ns()
                read("/accounts/1000/live")
                timings.append((time.monotonic_ns() - start) / 1000)
            timings.sort()
            return dict(passed=True, serial_live_read_us=dict(p50=timings[99], p99=timings[197]))
        return super().funded(ports, credentials, children, sql)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["check", "perf"])
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--aeronmd", type=Path, required=True)
    parser.add_argument("--interval", type=int, default=500)
    parser.set_defaults(client_timeout=90, ipc_term_length="64m")
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve()
    check = args.mode == "check"
    case = Case("admin", 2 if check else 1, 4 if check else 8, args.interval, 40000,
                not check, 1, 2 if check else 1)
    with tempfile.TemporaryDirectory(prefix="admin-check-") as tmp:
        root = Path(tmp)
        stats = run_case(case, "split", args, root, root / "ipc", scenario=Admin(args, root))
        print(json.dumps(stats))
        assert stats["passed"]


if __name__ == "__main__":
    main()
