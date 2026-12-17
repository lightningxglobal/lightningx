"""Run against isolated instances only. Uses the gateway/OMS baseline fixture."""
import argparse
import sys
import base64
from datetime import datetime, timezone
import asyncio
from contextlib import AsyncExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from run_gateway_oms_baseline import Case, run_case, free_ports, wait_for


def policy(limit):
    return dict(order_rate_limit=rates(limit), cancel_rate_limit=rates(limit),
                cancel_all_rate_limit=rates(limit),
                connections=dict(login_timeout_secs=5, login_attempts=2,
                                 public_changes_10s=50, private_changes_10s=5))


def rates(limit):
    return {"enabled": True, "default": {"orders_10s": limit, "orders_60s": limit}}


class Scenario:
    def __init__(self, args, root, mode):
        self.args, self.root, self.mode = args, root, mode
        self.file = root / "limits.json"
        self.file.write_text(json.dumps({"version": 1, "deny": ["192.0.2.0/24"],
                                         **policy(1000000)}))
        self.remote = {}

    def configure(self, name, env):
        if name == "admin":
            return
        for key in list(env):
            if key.startswith(("LIMIT_", "WS_RL_")):
                del env[key]
        # The macOS Aeron fallback writes zero to page starts even on existing logs.
        env.update(AERON_TERM_BUFFER_SPARSE_FILE="false",
                   AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY="false" if sys.platform == "darwin" else "true")
        if name.startswith(("gateway-", "oms-", "market-data-gateway")):
            if self.mode == "on":
                env["LIMIT_POLICY_FILE"] = str(self.file)
            elif self.mode == "check":
                env.update(self.remote, LIMIT_INSTANCE=name, LIMIT_REQUIRED="true", OMS_WORKER_COUNT="2")
                if name.startswith("oms-"):
                    env["LIMIT_SAVE"] = str(self.root / f"{name}-usage.json")
                    if name != "oms-1":
                        return
                    # Seed one prior submission in the current minute, on Worker 1.
                    if time.time() % 60 > 30:
                        time.sleep(60.1 - time.time() % 60)
                    now = int(time.time())
                    restore = self.root / "restore.json"
                    restore.write_text(json.dumps({"1001": dict(short=now//10, long=now//60, a=1, b=1)}))
                    env["LIMIT_RESTORE"] = str(restore)

    def setup(self, start, env, sql, children, ready, broker_id):
        if self.mode != "check":
            return
        broker = json.loads(Path(env["CATALOG_CONFIG"]).read_text())["catalog"]["redpanda"]["brokers"][0]
        # Use a separate topic in this fixture's broker.
        self.broker_id = broker_id
        subprocess.run(["docker", "exec", broker_id, "rpk", "topic", "create", "limits", "-p", "2",
                        "-r", "1", "-X", "brokers=" + broker], check=True)
        grpc = free_ports(1)[0]
        addr = f"127.0.0.1:{grpc}"
        common = dict(LIMIT_BROKERS=broker, LIMIT_TOPIC="limits", LIMIT_TOKEN=secrets.token_hex(32))
        self.remote = dict(common, LIMIT_POLICY_GRPC="http://" + addr)
        self.env = env
        limits = rates(3)
        limits["overrides"] = [dict(user_id=1001, orders_10s=67, orders_60s=67)]
        initial = policy(1)
        initial.update(order_rate_limit=limits, cancel_rate_limit=rates(2))
        self.write("admin", initial)
        self.keys = [secrets.token_hex(12) for _ in range(2)]
        for key in self.keys:
            path = self.root / key
            subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", path], check=True)
            public = subprocess.check_output(["openssl", "pkey", "-in", path, "-pubout", "-outform", "DER"])[-32:]
            sql(f"""INSERT INTO account_public_keys(key_id,user_id,trading_id,public_key,scope,ip_allowlist,label)
                  VALUES('{key}',1000,1000,decode('{public.hex()}','hex'),ARRAY['read','trade'],'{{}}','fixture')""")
        self.write("account-service", {"users": {"1000": ["127.0.0.0/8"]}})
        start("admin", LIMIT_LISTEN=addr, **common)
        wait_for(lambda: ready(grpc), "limits gRPC", children)
        self.public = free_ports(1)[0]
        public_config = self.root / "public.json"
        public_config.write_text(json.dumps(dict(public_catalog_version=1,
            catalog=json.loads(Path(env["CATALOG_CONFIG"]).read_text())["catalog"])))
        start("market-data-gateway", MARKET_DATA_ADDR=f"127.0.0.1:{self.public}",
              CATALOG_CONFIG=str(public_config))
        wait_for(lambda: ready(self.public), "public gateway", children)

    def write(self, owner, data):
        self.file.write_text(json.dumps(data))
        subprocess.run([self.args.bin_dir / owner], env=dict(self.env, LIMIT_IMPORT=str(self.file)), check=True)

    def nginx(self, ports, credentials, children):
        # Docker Desktop exposes host loopback listeners through host.docker.internal.
        conf = (Path(__file__).resolve().parents[1] / "docs/ops/admission/nginx.conf").read_text()
        for source, target in zip((4101,4102,4103,4010), [*ports,self.public]):
            conf = conf.replace(f"127.0.0.1:{source}", f"host.docker.internal:{target}")
        conf = conf.replace("listen 8080;", "listen 8080; add_header X-Upstream $upstream_addr always;")
        config = self.root / "nginx.conf"
        config.write_text(conf)
        cid = subprocess.check_output(["docker","run","--pull=never","-d","--rm","-p","127.0.0.1::8080",
            "-v",f"{config}:/etc/nginx/nginx.conf:ro","nginx:alpine"], text=True).strip()
        try:
            addr = subprocess.check_output(["docker","port",cid,"8080/tcp"],text=True).strip()
            def request(path, i=0):
                req = Request(f"http://{addr}/api/{path}", headers={
                    "Authorization":"Bearer " + credentials[i][1], "X-Real-IP":"192.0.2.1"})
                with urlopen(req, timeout=3) as r:
                    assert r.status == 200
                    return r.headers["X-Upstream"]
            wait_for(lambda: request("pub/v1/assets"), "Nginx public API", children)
            backends = {request("pri/v1/positions", i%2).rsplit(":",1)[1] for i in range(6)}
            assert backends == set(map(str,ports)), backends
            print("Verified Nginx public route and all three private upstreams")
        finally:
            subprocess.run(["docker","rm","-f",cid],check=True,stdout=subprocess.DEVNULL)

    def funded(self, ports, credentials, children, sql):
        if self.mode == "check":
            # TCP liveness and funding (management HTTP) do not exercise the Aeron reply stream.
            def ready(port):
                request = Request(f"http://127.0.0.1:{port}/api/pri/v1/positions",
                                  headers={"Authorization": "Bearer " + credentials[0][1]})
                with urlopen(request, timeout=.5) as reply:
                    return reply.status == 200
            for port in ports:
                wait_for(lambda: ready(port), f"gateway {port} OMS roundtrip", children)
            wait_for(lambda: sql("SELECT count(*) FROM admission_instances WHERE version > 0") == "6",
                     "three private gateways, public gateway and both OMS reporting policies", children)
            if self.args.nginx:
                self.nginx(ports, credentials, children)
            asyncio.run(self.check(ports, credentials, sql, children))
            wait_for(lambda: sql("SELECT count(*) FROM admission_policies WHERE NOT sent") == "0",
                     "outbox catch-up after broker resume", children)
            wait_for(lambda: sql("SELECT count(*) FROM orders WHERE user_id=1000 AND status=5") == "3",
                     "three cancels persisted", children)
            usage = {}
            for name in ("oms-0", "oms-1"):
                oms = dict(children)[name]
                oms.send_signal(2)
                assert oms.wait(timeout=5) == 0
                usage.update(json.loads((self.root / f"{name}-usage.json").read_text()))
            assert usage["1000"]["cancel"]["b"] == 2 and usage["1000"]["cancel_all"]["b"] == 1
            assert usage["1002"]["b"] == 2 and usage["1002"]["cancel"]["b"] == 2
            assert usage["1000"]["b"] == 3 and usage["1001"]["b"] == 67, usage
            assert sql("SELECT count(*) FROM orders WHERE user_id=1001") == "66"
            assert sql("SELECT count(*) FROM orders WHERE user_id=1000") == "3"
            return {"passed": True}
        if sys.platform == "darwin":
            return
        # Linux 88 has 16 physical cores with adjacent SMT siblings.
        groups = {"gateway-0": [2, 4, 6, 8], "oms-0": [10, 12, 14, 16, 18, 20, 22],
                  "exchange-engine": [24], "aeronmd": [26], "pg-writer": [0, 1]}
        threads = {"gateway-aeron-s": 2, "gateway-aeron-r": 4, "oms-0-order-0": 10,
                   "oms-0-order-rec": 12, "oms-0-reply-sen": 14, "o0-order-send": 16,
                   "o0-return-0": 18, "d0-persist": 20, "o0-return-recv": 22}
        for name, process in children:
            cpus = groups.get(name, [0, 1])
            gateway_cpus = iter([6, 8])
            for task in sorted(Path(f"/proc/{process.pid}/task").iterdir(), key=lambda t: int(t.name)):
                try:
                    label = (task / "comm").read_text().strip()
                    if label in threads:
                        affinity = [threads[label]]
                    elif name == "gateway-0" and label == "tokio-rt-worker":
                        affinity = [next(gateway_cpus, 7)]
                    elif name == "gateway-0":
                        affinity = [7, 9]
                    elif name == "oms-0":
                        affinity = [21, 23]
                    else:
                        affinity = cpus
                    os.sched_setaffinity(int(task.name), affinity)
                    assert os.sched_getaffinity(int(task.name)) == set(affinity)
                    if label in threads or label.startswith("match-") or name == "aeronmd":
                        print("CPU", name, label, affinity, flush=True)
                except (ProcessLookupError, FileNotFoundError):
                    pass
        os.sched_setaffinity(0, [30])

    async def pin_probe(self, pid):
        # The pipeline probe has a dedicated busy pacer and a Tokio IO thread.
        if not self.args.interval or sys.platform == "darwin":
            return
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            for task in Path(f"/proc/{pid}/task").iterdir():
                if (task / "comm").read_text().strip() == "ws-w0-pacer":
                    os.sched_setaffinity(int(task.name), [28])
                    assert os.sched_getaffinity(pid) == {30}
                    assert os.sched_getaffinity(int(task.name)) == {28}
                    return
            await asyncio.sleep(.001)
        raise RuntimeError("pacer thread missing")

    def sign(self, key, target):
        stamp = datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
        message = self.root / "message"
        message.write_bytes(f"{stamp}\nGET\n{target}\n".encode())
        sig = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-inkey", self.root / key,
                                       "-rawin", "-in", message])
        return dict(op="login", api_key=key, timestamp=stamp, sign=base64.b64encode(sig).decode())

    async def check(self, ports, credentials, sql, children):
        import websockets
        jwt = credentials[0][1]
        order = dict(symbol="BTC_USDT", side="buy", price="100", quantity="1", margin_mode="cross", order_type="gtc")
        def rest(port, method="POST", suffix="", token=jwt):
            req = Request(f"http://127.0.0.1:{port}/api/pri/v1/orders{suffix}", method=method,
                          headers={"Authorization": "Bearer " + token, "Content-Type": "application/json",
                                   "X-Real-IP": "192.0.2.1"},
                          data=json.dumps(order).encode() if method == "POST" else None)
            try:
                with urlopen(req, timeout=4) as response:
                    return response.status, json.load(response)
            except HTTPError as error:
                return error.code, error.read()
        async with AsyncExitStack() as stack:
            async def connect(i, key=None, token=jwt):
                ws = await stack.enter_async_context(websockets.connect(
                    f"ws://127.0.0.1:{ports[i]}/api/pri/v1/ws", proxy=None))
                auth = self.sign(key, "/api/pri/v1/ws") if key else dict(type="auth", token=token)
                await ws.send(json.dumps(dict(auth, channels=[])))
                msg = await asyncio.wait_for(ws.recv(), 3)
                assert msg[0] == 1, msg
                return ws
            public = await stack.enter_async_context(websockets.connect(
                f"ws://127.0.0.1:{self.public}/api/pub/v1/ws", proxy=None))
            a = await connect(0, self.keys[0])
            b = await connect(1, self.keys[1])
            c = await connect(2)
            if time.time() % 60 > 45:
                await asyncio.sleep(60.1 - time.time() % 60)
            async def place(ws):
                await ws.send(json.dumps(dict(order, type="place_order")))
                return await asyncio.wait_for(ws.recv(), 3)
            await c.send(json.dumps(dict(type="place_orders", batch_id="too-many", orders=[order]*64)))
            refused = await asyncio.wait_for(c.recv(), 3)
            assert refused[0] == 14 and len(refused) == 25 + 64*24, refused[:26]
            assert all(refused[25+i*24+17] == 38 for i in range(64))
            ack, other, response = await asyncio.gather(place(a), place(b), asyncio.to_thread(rest, ports[2]))
            assert ack[0] == other[0] == 5 and response[0] == 200, (ack, other, response)
            assert (await place(c))[:2] == bytes([4, 38])
            code, body = rest(ports[0])
            assert code == 429 and b"rate_limited" in body, (code, body)
            assert rest(ports[1], token=credentials[1][1])[0] == 200
            trigger = Request(f"http://127.0.0.1:{ports[1]}/api/pri/v1/trigger-orders",
                              headers={"Authorization": "Bearer " + jwt, "Content-Type": "application/json"},
                              data=json.dumps(dict(order, order_type="limit", trigger_price="99")).encode())
            try:
                urlopen(trigger, timeout=3).close()
            except HTTPError as error:
                assert error.code == 429, error.read()
            else:
                raise AssertionError("trigger bypassed order quota")
            # User 1001 has 67 slots, including one restored and one REST order.
            second = credentials[1][1]
            trigger.add_header("Authorization", "Bearer " + second)
            with urlopen(trigger, timeout=3) as response:
                assert json.load(response)["status"] == "untriggered"
            batch_ws = await connect(1, token=second)
            await batch_ws.send(json.dumps(dict(type="place_orders", batch_id="full", orders=[order]*64)))
            batch = await asyncio.wait_for(batch_ws.recv(), 3)
            assert batch[0] == 14 and len(batch) == 25 + 64*24
            ids = {int.from_bytes(batch[i+8:i+16], "little") for i in range(25, len(batch), 24)}
            assert len(ids) == 64 and 0 not in ids
            assert (await place(batch_ws))[:2] == bytes([4, 38])
            oid = int.from_bytes(ack[1:9], "little")
            result = rest(ports[2], "DELETE", f"?order_id={oid}")
            assert result[0] == 202, result
            second_id = int.from_bytes(other[1:9], "little")
            for index in range(12):
                await b.send(json.dumps(dict(type="subscribe", request_id=str(index), channels=[])))
                sub = await asyncio.wait_for(b.recv(), 3)
                if sub[0] == 13 and b"subscription rate limited" in sub:
                    break
                assert sub[0] == 19, sub
            else:
                raise AssertionError("subscription budget not applied")
            # Two IDs cannot spend the remaining one. A single cancel still fits.
            await c.send(json.dumps(dict(type="batch_cancel", order_ids=[oid, second_id])))
            refused = await asyncio.wait_for(c.recv(), 3)
            assert refused[0] == 13 and b"rate_limited" in refused, refused
            await b.send(json.dumps(dict(type="cancel_order", order_id=second_id)))
            assert (await asyncio.wait_for(b.recv(), 3))[0] == 7
            assert rest(ports[0], "DELETE", f"?order_id={oid}")[0] == 429
            code, result = rest(ports[1], "DELETE", "?symbol=BTC_USDT")
            assert code == 202 and result["submitted_count"] >= 1, (code, result)
            await c.send(json.dumps(dict(type="cancel_all")))
            refused = await asyncio.wait_for(c.recv(), 3)
            assert refused[0] == 13 and b"rate_limited" in refused, refused
            print("Verified independent cancel quotas and atomic batch rejection")
            # Both submitted IDs consume quota even when the first order already filled.
            maker = await connect(0, token=credentials[2][1])
            taker = await connect(1, token=credentials[3][1])

            async def limit(ws, side, price):
                await ws.send(json.dumps(dict(order, type="place_order", side=side, price=price)))
                reply = await asyncio.wait_for(ws.recv(), 3)
                assert reply[0] == 5, reply
                return int.from_bytes(reply[1:9], "little")

            async def persisted(oid, status):
                await asyncio.to_thread(wait_for,
                    lambda: sql(f"SELECT status FROM orders WHERE id={oid}") == str(status),
                    f"order {oid} status {status}", children)

            filled = await limit(maker, "sell", "101")
            live = await limit(maker, "sell", "102")
            await persisted(filled, 2)
            await persisted(live, 2)
            await limit(taker, "buy", "101")
            await persisted(filled, 4)
            await maker.send(json.dumps(dict(type="batch_cancel", order_ids=[filled, live])))
            result = await asyncio.wait_for(maker.recv(), 3)
            assert result == bytes([11, 1, 0, 0, 0, 0, 0]), result
            await persisted(live, 5)
            assert rest(ports[2], "DELETE", f"?order_id={live}", token=credentials[2][1])[0] == 429
            print("Verified mixed batch cancel charged two IDs and canceled the live order")
            target = "/api/pri/v1/orders?status=open"
            signed = self.sign(self.keys[0], target)
            headers = {"X-Access-Key": signed["api_key"], "X-Access-Sign": signed["sign"],
                       "X-Access-Timestamp": signed["timestamp"]}
            def signed_get(port):
                try:
                    with urlopen(Request(f"http://127.0.0.1:{port}{target}", headers=headers), timeout=4) as res:
                        return res.status
                except HTTPError as error:
                    return error.code
            statuses = await asyncio.gather(*(asyncio.to_thread(signed_get, port) for port in ports[:2]))
            assert sorted(statuses) == [200, 401], statuses
            async with websockets.connect(f"ws://127.0.0.1:{ports[0]}/api/pri/v1/ws", proxy=None) as retired:
                for _ in range(2):
                    await retired.send(json.dumps(dict(type="auth_key", api_key=self.keys[0])))
                    assert (await asyncio.wait_for(retired.recv(), 3))[0] == 2
                await retired.send(json.dumps(dict(type="auth", token=jwt)))
                assert b"login rate limited" in await asyncio.wait_for(retired.recv(), 3)
                await asyncio.wait_for(retired.wait_closed(), 3)
            print("Verified retired login refusal and socket authentication budget")
            # A lost notification must not keep a banned session alive.
            subprocess.run(["docker", "pause", self.broker_id], check=True)
            try:
                self.write("admin", {"order_rate_limit": rates(3)})
                self.write("account-service", {"keys": {hashlib.sha256(self.keys[0].encode()).hexdigest(): []}})
                await asyncio.wait_for(a.wait_closed(), 10)
            finally:
                subprocess.run(["docker", "unpause", self.broker_id], check=True)
            assert (await place(b))[:2] == bytes([4, 38])
            # The first key was disconnected earlier. Keep a live witness
            # on each gateway so the HTTP assertions follow local publication.
            remaining = await connect(0)
            self.write("admin", {"deny": ["127.0.0.1"]})
            await asyncio.wait_for(asyncio.gather(*(ws.wait_closed() for ws in (remaining, b, c, batch_ws, public))), 10)
            assert all(rest(port, "GET")[0] == 403 for port in ports)
            try:
                urlopen(f"http://127.0.0.1:{self.public}/api/pub/v1/assets", timeout=2).close()
            except HTTPError as error:
                assert error.code == 403
            else:
                raise AssertionError("public gateway did not apply the deny list")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["check", "base", "off", "on"])
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--aeronmd", type=Path, required=True)
    parser.add_argument("--nginx", action="store_true", help="check local Docker Desktop Nginx routing")
    parser.add_argument("--interval", type=int, default=500)
    parser.set_defaults(client_timeout=90, ipc_term_length="64m")
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve()
    for key in list(os.environ):
        if key.startswith(("LIMIT_", "WS_RL_")):
            del os.environ[key]
    check = args.mode == "check"
    case = Case("limits", 2 if check else 1, 4 if check else 8, args.interval, 40000, not check, 1, 3 if check else 1)
    with tempfile.TemporaryDirectory(prefix="limit-check-") as tmp:
        root = Path(tmp)
        try:
            stats = run_case(case, "split", args, root, root / "ipc", scenario=Scenario(args, root, args.mode))
            print(json.dumps(stats))
            assert stats["passed"], stats
        except Exception:
            for log in root.glob("*.log"):
                print(log.name, log.read_text(errors="replace")[-500:])
            raise


if __name__ == "__main__":
    main()
