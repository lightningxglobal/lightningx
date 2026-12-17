"""Use only the temporary database and processes owned by run_case."""
import argparse
import asyncio
import base64
from decimal import Decimal
import hashlib
import hmac
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from run_gateway_oms_baseline import Case, free_ports, run_case, wait_for
from run_limit_validation import Scenario

ROOT = Path(__file__).resolve().parents[1]


def measured_reads(samples, end, duration):
    # The probe reports elapsed_s without warmup. Count only observed changes.
    stamps = [stamp for at, stamp in samples if end - duration <= at <= end]
    return dict(reads=len(stamps), refreshes=sum(a != b for a, b in zip(stamps, stamps[1:])))


class Admin(Scenario):
    def __init__(self, args, root):
        super().__init__(args, root, "on")
        self.endpoints = []
        self.samples = []

    async def pin_probe(self, pid):
        await super().pin_probe(pid)
        if sys.platform == "linux" and self.args.mode in ("load", "baseline"):
            # The trading probe has already inherited CPU 30. Keep the HTTP
            # client on an auxiliary CPU shared with pg-writer instead.
            assert os.sched_getaffinity(pid) == {30}
            os.sched_setaffinity(0, [1])
            assert os.sched_getaffinity(0) == {1}
            print("CPU probe 30 controller 1", flush=True)
        if self.args.mode == "load":
            # run_case uses asyncio.run for the client lifetime, including cancellation on exit.
            self.poller = asyncio.create_task(self.poll())

    async def poll(self):
        try:
            while True:
                await asyncio.to_thread(self.read, "/accounts/1000/live")
                data = await asyncio.to_thread(self.read, "/subsystems")
                oms = next(i for i in data["subsystems"] if i["id"] == "oms-0")
                assert oms["health"]["status"] in ("ok", "degraded")
                self.samples.append((time.monotonic(), oms["health"]["checked_at"]))
                await asyncio.sleep(0.1)
        finally:
            self.end = time.monotonic()

    def configure(self, name, env):
        super().configure(name, env)
        if self.args.mode == "halt":
            self.halt.configure(name, env)
        if name.startswith("oms-"):
            self.endpoints.append(dict(id=name, service="oms", addr=env["MGMT_ADDR"],
                                       shard=int(env["OMS_SHARD_ID"]), token_env="OMS_MGMT_TOKEN"))
        elif name.startswith("gateway-"):
            self.endpoints.append(dict(id=name, service="pri-gateway", addr=env["GATEWAY_ADDR"]))

    def setup(self, start, env, sql, children, ready, broker_id):
        self.start, self.env, self.ready = start, env, ready
        if self.args.mode == "halt":
            self.halt.start(start, env, children)

    def funded(self, ports, credentials, children, sql):
        if self.args.mode == "baseline":
            return super().funded(ports, credentials, children, sql)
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
        if self.args.mode == "check":
            public, private = free_ports(2)
            config.update(QUERY_ADMIN_ADDR=f"127.0.0.1:{private}", QUERY_ADMIN_TOKEN=secrets.token_hex(32))
            self.start("query-service", QUERY_PORT=str(public), QUERY_ADMIN_ADDR=config["QUERY_ADMIN_ADDR"],
                       QUERY_ADMIN_TOKEN=config["QUERY_ADMIN_TOKEN"])
            wait_for(lambda: self.ready(private), "Query reports", children)
        seed = secrets.token_bytes(20)
        login = dict(name="validation", password=secrets.token_hex(22),
                     code=base64.b32encode(seed).decode())
        subprocess.run([self.args.bin_dir / "admin", "bootstrap"], input=json.dumps(login).encode(),
                       env=dict(self.env, **config), check=True)
        self.start("admin", **config)
        wait_for(lambda: self.ready(api), "admin", children)
        url = origin + "/api/pri/v1/admin"
        def totp(offset):
            digest = hmac.digest(seed, (int(time.time() // 30) + offset).to_bytes(8, "big"), hashlib.sha1)
            i = digest[-1] & 15
            return f"{(int.from_bytes(digest[i:i+4], 'big') & 0x7fffffff) % 1000000:06d}"

        login["code"] = totp(-1)
        with urlopen(Request(url + "/session/login", json.dumps(login).encode(),
                             {"Content-Type": "application/json", "Origin": origin}), timeout=5) as r:
            cookies = [h.split(";")[0] for h in r.headers.get_all("Set-Cookie")]
            cookie = "; ".join(cookies)
            csrf = next(c.split("=", 1)[1] for c in cookies if c.startswith("__Host-admin-csrf="))

        def read(path):
            with urlopen(Request(url + path, headers={"Cookie": cookie}), timeout=5) as response:
                return json.load(response)

        if self.args.mode == "halt":
            return self.halt.exercise(ports, credentials, children, sql, url, cookie, csrf, origin, totp)

        def measured_read(path):
            if sys.platform == "linux":
                assert os.sched_getaffinity(0) == {1}
            return read(path)

        self.read = measured_read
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
            for report in ("adl", "insurance", "orders", "fills", "pnl"):
                result = read(f"/reports/{report}?account=1000&from=2020-01-01T00:00:00Z&to=2099-01-01T00:00:00Z")
                assert result["source"] == "query-service" and result["items"] == []
            assert sql("SELECT count(*) FROM admin_audit_events WHERE business='risk' AND action='read'") == "5"
            print("Verified five private Query reports and Admin audit")
            account = "/accounts/1001/live"
            def equity():
                return Decimal(read(account)["trading"]["equity"])

            def wallet():
                return int(sql("SELECT balance_atoms FROM accounts WHERE user_id=1001 AND asset='USDT'"))

            before = equity(), wallet()
            for step, direction in enumerate(("to_funding", "to_trading")):
                payload = dict(version=0, reason="isolated test", body=dict(account="1001", direction=direction, atoms="100000000"))
                headers = {"Cookie": cookie, "X-CSRF-Token": csrf, "Origin": origin, "Content-Type": "application/json",
                           "X-Admin-TOTP": totp(step), "Idempotency-Key": secrets.token_hex(16)}
                req = Request(url + "/funds/transfers", json.dumps(payload).encode(), headers)
                with urlopen(req, timeout=5) as reply:
                    ident = json.load(reply)["operation_id"]
                assert len(ident) == 64
                wait_for(lambda: read("/operations/"+ident)["result"] == "applied", "transfer receipt", children)
                with urlopen(req, timeout=5) as reply:
                    duplicate = json.load(reply)
                    assert duplicate["operation_id"] == ident and duplicate["replayed"]
                assert sql(f"SELECT count(*) FROM transfers WHERE client_transfer_id='{ident}'") == "1"
                assert (equity(), wallet()) == ((before[0]-1, before[1]+100000000) if step == 0 else before)
            # The previous step consumed the next allowed TOTP. Wait for a fresh window.
            time.sleep(30 - time.time() % 30 + 0.1)
            assert wallet() == 0
            headers.update({"X-Admin-TOTP": totp(1), "Idempotency-Key": secrets.token_hex(16)})
            denied = Request(url + "/funds/transfers", json.dumps(payload).encode(), headers)
            for repeated in (False, True):
                try:
                    with urlopen(denied, timeout=5):
                        raise AssertionError("empty wallet transfer accepted")
                except HTTPError as error:
                    assert error.code == 409
                    failed = json.load(error)
                    assert failed["result"] == "failed" and failed["replayed"] == repeated
                    if repeated:
                        assert failed["operation_id"] == refusal
                    else:
                        refusal = failed["operation_id"]
            assert sql(f"SELECT count(*) FROM transfers WHERE client_transfer_id='{refusal}' AND status=3") == "1"
            assert (equity(), wallet()) == before
            print("Verified internal transfers, wallet and trading equity, rejection, replay and exact receipts")
            for report in ("volume", "fill-gaps", "wallet", "fund-policy"):
                items = read(f"/reports/{report}?from=2020-01-01T00:00:00Z&to=2099-01-01T00:00:00Z")["items"]
                if report == "wallet":
                    assert len(items) >= 4 and all(row["result"] == "matched" for row in items)
                elif report == "fund-policy":
                    assert len(items) == 1
                else:
                    assert not items
            print("Verified wallet audit, insurance fund snapshot and platform activity reports")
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
    parser.add_argument("mode", choices=["halt", "check", "perf", "load", "baseline"])
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--aeronmd", type=Path, required=True)
    parser.add_argument("--interval", type=int, default=500)
    parser.set_defaults(client_timeout=90, ipc_term_length="64m")
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve()
    check = args.mode in ("check","halt")
    samples = 40000
    if args.mode in ("load", "baseline"):
        samples = 240000 if args.interval else 600000
    case = Case("admin", 2 if check else 1, 4 if check else 8, args.interval, samples,
                not check, 1, 2 if check else 1)
    with tempfile.TemporaryDirectory(prefix="admin-check-") as tmp:
        root = Path(tmp)
        scenario = Admin(args, root)
        if args.mode == "halt":
            from admin_halt import Halt
            os.environ["OMS_BENCH_MARKS"] = "liquidator"
            scenario.halt = Halt(root, args.bin_dir)
        stats = run_case(case, "split", args, root, root / "ipc", scenario=scenario)
        if args.mode == "load":
            if not scenario.poller.cancelled():
                scenario.poller.result()
            collection = measured_reads(scenario.samples, scenario.end, float(stats["wire"]["elapsed_s"]))
            stats["collection"] = collection
            stats["passed"] &= collection["refreshes"] >= 2
        print(json.dumps(stats))
        assert stats["passed"]


if __name__ == "__main__":
    main()
