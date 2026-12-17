"""Exercise Admin halt and resume only inside run_admin_validation's disposable stack."""
import asyncio
from contextlib import AsyncExitStack
import json
from pathlib import Path
import secrets
import time
from urllib.request import Request, urlopen

from matcher_admin import Pair
from run_gateway_oms_smoke import free_ports, wait_for


def rejected_batch(msg):
    return (len(msg) == 73 and msg[0] == 14 and msg[17:19] == bytes([2, 0])
            and all(msg[i+8:i+18] == bytes(8) + bytes([6, 21]) for i in (25, 49)))


def read(addr, path, token=None):
    headers = {"Authorization": "Bearer " + token} if token else {}
    with urlopen(Request("http://" + addr + path, headers=headers), timeout=3) as response:
        return json.load(response)


class Halt:
    def __init__(self, root, binaries):
        self.root, self.binaries = root, binaries
        self.data, self.public, self.internal, self.risk = [f"127.0.0.1:{p}" for p in free_ports(4)]
        self.token = secrets.token_hex(32)
        self.oms = []
        for name in ("ctl", "wal", "a", "b"):
            (root / name).mkdir(mode=0o700)

    def configure(self, name, env):
        env["AERON_IPC_ORDER_SESSIONS"] = "separate"
        if name == "lightning-data":
            self.grpc = env["DATA_CATALOG_GRPC_ADDR"]
            env.update(DATA_MGMT_ADDR=self.data, DATA_MGMT_TOKEN=self.token)
        elif name == "admin":
            env.update(DATA_MGMT_ADDR=self.data, DATA_MGMT_TOKEN=self.token, DATA_CATALOG_GRPC_ADDR=self.grpc)
        elif name == "liquidator":
            env.update(LIQUIDATOR_MGMT_ADDR=self.risk, LIQUIDATOR_MGMT_TOKEN=self.token)
        elif name.startswith("oms-"):
            self.oms.append((env["MGMT_ADDR"], env["OMS_MGMT_TOKEN"]))
        elif name in ("primary", "exchange-engine"):
            slot = "a" if name == "primary" else "b"
            env.update(MATCHER_ROLE=slot, MATCHER_VERSION="test", MATCHER_CONTROL_DIR=str(self.root/"ctl"),
                       MATCHER_WAL_DIR=str(self.root/"wal"), MATCHER_WAL_HISTORY="711",
                       MATCHER_DR_DIR=str(self.root/slot))
            if slot == "a":
                env["MATCHER_INIT_HISTORY"] = "1"

    def start(self, start, env, children):
        config = self.root/"public.json"
        config.write_text(json.dumps(dict(public_catalog_version=1,
            catalog=json.loads(Path(env["CATALOG_CONFIG"]).read_text())["catalog"])))
        start("market-data-gateway", MARKET_DATA_ADDR=self.public, MARKET_BBO_ADDR=self.internal,
              CATALOG_CONFIG=str(config))
        start("kline-service")
        start("primary", self.binaries/"exchange-engine")
        wait_for(lambda: (self.root/"wal/10000.origin/0.sbe").exists(), "primary origin", children)

    def matcher(self, slot):
        return self.pair.call(slot, "BTC_USDT")

    def observe(self, version, children):
        def reached():
            states = [read(addr, "/mgmt/v1/catalog/status", token)
                      for addr, token in [*self.oms, (self.risk, self.token)]]
            public = read(self.internal, "/internal/v1/catalog/status")
            nodes = [self.matcher(slot) for slot in "ab"]
            if not all(s["sdk"]["applied_version"] == version for s in states + [public]):
                return False
            if not all(n["catalog"] == version for n in nodes):
                return False
            if not (nodes[0]["primary"] and nodes[0]["accepting"] and nodes[1]["ready"] and not nodes[1]["primary"]):
                return False
            assert all(s["trading_version"] == 1 for s in states)
            assert public["public_version"] == max(1,version-1)
            print("catalog", version, "OMS admission", [s["admission_version"] for s in states[:-1]],
                  "Liquidator SDK/trading", states[-1]["sdk"]["applied_version"], states[-1]["trading_version"],
                  "matcher A/B", [n["catalog"] for n in nodes], "public SDK/published",
                  public["sdk"]["applied_version"], public["public_version"], flush=True)
            return all(s["admission_version"] == version for s in states[:-1])
        wait_for(reached, f"observed catalog {version}", children)
        item = read(self.public, "/api/pub/v1/instruments/BTC_USDT")["instrument"]
        assert item["trading_mode"] == ("HALTED" if version == 3 else "OPEN")
        print("public BTC_USDT before release", item["trading_mode"], flush=True)
        if version > 1:
            path = self.root/"public.json"
            cfg = json.loads(path.read_text())
            cfg["public_catalog_version"] = version
            tmp = path.with_suffix(".new")
            tmp.write_text(json.dumps(cfg))
            tmp.replace(path)
            wait_for(lambda: read(self.internal, "/internal/v1/catalog/status")["public_version"] == version,
                     "public catalog release", children)
            item = read(self.public, "/api/pub/v1/instruments/BTC_USDT")["instrument"]
            print("public BTC_USDT after release", item["trading_mode"], flush=True)
            assert item["trading_mode"] == ("HALTED" if version == 2 else "OPEN")
        return item

    def exercise(self, ports, credentials, children, sql, url, cookie, csrf, origin, totp):
        self.pair = Pair(dict(control_dir=self.root/"ctl", symbols=["BTC_USDT"], versions={},
                              environment=dict(MATCHER_WAL_DIR=str(self.root/"wal"), MATCHER_WAL_HISTORY="711"),
                              workers={s:dict(MATCHER_DR_DIR=str(self.root/s)) for s in "ab"}))
        with self.pair.guard:
            wait_for(lambda: all(not self.matcher(slot)["primary"] for slot in "ab"), "empty pair",children)
            assert self.pair.do(dict(id="init", action="bootstrap", slot="a", epoch=0))["phase"] == "done"
            return self.check(ports, credentials, children, sql, url, cookie, csrf, origin, totp)

    def check(self, ports, credentials, children, sql, url, cookie, csrf, origin, totp):
        instrument = self.observe(1, children)["instrument_id"]

        def transition(action, version):
            headers = {"Cookie": cookie, "X-CSRF-Token": csrf, "Origin": origin, "Content-Type": "application/json",
                       "X-Admin-TOTP": totp(version-1), "Idempotency-Key": secrets.token_hex(16)}
            body = dict(version=version, reason="isolated halt test", body={})
            request = Request(f"{url}/instruments/{instrument}/{action}", json.dumps(body).encode(), headers)
            start = time.monotonic()
            with urlopen(request, timeout=5) as reply:
                result = json.load(reply)
            assert result["result"] == "applied" and result["receipt"]["version"] == version+1
            actual = result["receipt"]["instrument"]
            assert actual["instrument_id"] == instrument and actual["symbol"] == "BTC_USDT"
            assert actual["trading_mode"] == ("HALTED" if action == "halt" else "OPEN")
            print(action, "Admin receipt ms", round((time.monotonic()-start)*1000, 1), flush=True)
            self.observe(version+1, children)
        asyncio.run(self.trade(ports, credentials, children, sql, transition))
        return dict(passed=True, scope="order admission, cancellation and recovery")

    async def trade(self, ports, credentials, children, sql, transition):
        import websockets
        async with AsyncExitStack() as stack:
            async def exchange(ws, **data):
                await ws.send(json.dumps(data))
                return await asyncio.wait_for(ws.recv(), 4)

            sockets = []
            for port, (_, jwt) in zip(ports, credentials):
                ws = await stack.enter_async_context(websockets.connect(
                    f"ws://127.0.0.1:{port}/api/pri/v1/ws", proxy=None))
                assert (await exchange(ws, type="auth", token=jwt, channels=[]))[0] == 1
                sockets.append(ws)
            maker, taker = sockets
            order = dict(symbol="BTC_USDT", side="sell", price="100", quantity="1", margin_mode="cross", order_type="gtc")

            async def place(ws, side):
                reply = await exchange(ws, type="place_order", **dict(order, side=side))
                assert reply[0] == 5, reply[:3]
                return int.from_bytes(reply[1:9], "little")

            def persisted(oid, state):
                wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={oid}") == str(state),
                         f"order {oid} status {state}", children)

            keep, cancel = await place(maker,"sell"), await place(maker,"sell")
            persisted(keep,2)
            persisted(cancel,2)
            transition("halt",1)
            for ws in sockets:
                for reduce in (False, True):
                    msg = await exchange(ws, type="place_order", reduce_only=reduce, **order)
                    assert msg[:2] == bytes([4,21]), msg[:3]
                batch = await exchange(ws, type="place_orders", batch_id="halt", orders=[order, order])
                assert rejected_batch(batch), batch
            assert sql("SELECT count(*) FROM orders WHERE status=2") == "2"
            reply = await exchange(maker, type="batch_cancel", order_ids=[cancel])
            assert reply == bytes([11, 1, 0, 0, 0]), reply
            persisted(cancel,5)
            persisted(keep,2)
            assert sql("SELECT count(*) FROM fills") == "0"
            print("Both gateways rejected normal/reduce-only, both OMS rejected batch, resting preserved, cancel OK", flush=True)
            transition("resume",2)
            buy = await place(taker,"buy")
            persisted(buy,4)
            persisted(keep,4)
            assert sql("SELECT count(DISTINCT trade_id),count(*) FROM fills") == "1|2"
            wait_for(lambda: self.matcher("b")["seq"] == self.matcher("a")["seq"], "standby caught up", children)
            def ticker():
                return any(t["symbol"]=="BTC_USDT" and t["last"]==100 for t in read(self.public,"/api/pub/v1/tickers"))
            wait_for(ticker, "public post-resume trade", children)
            print("Resume crossed prior order across OMS, one trade, two fills, ticker OK", flush=True)
            # The next trade in another minute closes the current 1m candle.
            await asyncio.sleep(61-time.time()%60)
            sell = await place(maker,"sell")
            persisted(sell,2)
            persisted(await place(taker,"buy"),4)
            persisted(sell,4)
            wait_for(lambda: sql("SELECT count(*) FROM klines k JOIN symbols USING(instrument_id) WHERE symbol='BTC_USDT' AND interval='1m' AND trade_count=1")=="1",
                     "closed BTC_USDT candle",children)
            assert sql("SELECT count(DISTINCT trade_id),count(*) FROM fills") == "2|4"
            wait_for(lambda: self.matcher("b")["seq"] == self.matcher("a")["seq"], "final catchup",children)
            print("Second trade closed one minute candle, four fill rows, standby caught up")
