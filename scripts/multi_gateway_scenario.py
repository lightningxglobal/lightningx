"""Private event delivery checks for the isolated gateway/OMS smoke stack."""
import asyncio
from collections import Counter
from contextlib import AsyncExitStack
import json
import re
import signal
import struct
from urllib.error import HTTPError
from urllib.request import Request, urlopen


async def run(ports, tokens, output, children, sql, wait_for, restart_owner):
    import websockets

    def http(gateway, uid, method, suffix="", body=None):
        path = f"http://127.0.0.1:{ports[gateway]}/api/pri/v1/orders{suffix}"
        request = Request(path, data=json.dumps(body).encode() if body else None,
                          headers={"Authorization": "Bearer " + tokens[uid],
                                   "Content-Type": "application/json"}, method=method)
        with urlopen(request, timeout=3) as response:
            return json.load(response)

    def order(cid, side="buy", qty="1"):
        return dict(symbol="BTC_USDT", side=side, price="100", quantity=qty,
                    order_type="gtc", client_order_id=cid, margin_mode="cross")

    def counts():
        log = re.sub(r"\x1b\[[0-9;]*m", "", (output / "oms-1.log").read_text())
        return Counter(int(g) for g in re.findall(r"private_delivery.*?gateway=(\d+) user=5 channel=1\b", log))

    async def expect(ws, kind):
        msg = await asyncio.wait_for(ws.recv(), 3)
        assert isinstance(msg, bytes) and msg[0] == kind, (kind, msg[:80])
        return msg

    async def quiet(ws):
        try:
            msg = await asyncio.wait_for(ws.recv(), 0.08)
        except TimeoutError:
            return
        raise AssertionError(f"unexpected message {msg[:50]!r}")

    async def subscribe(ws, action, channels):
        await ws.send(json.dumps(dict(type=action, channels=channels, request_id="s1")))
        assert json.loads((await expect(ws, 19))[1:])["request_id"] == "s1"

    async with AsyncExitStack() as stack:
        async def connect(gateway, uid, channels):
            url = f"ws://127.0.0.1:{ports[gateway]}/api/pri/v1/ws"
            ws = await stack.enter_async_context(websockets.connect(url, proxy=None))
            await ws.send(json.dumps(dict(type="auth", token=tokens[uid], channels=channels)))
            await expect(ws, 1)
            return ws

        wallet = await connect(9, 5, ["balances", "trading_account"])
        for direction, balance, equity in (("to_trading", 4999, 5001), ("to_funding", 5000, 5000)):
            req = Request(f"http://127.0.0.1:{ports[8]}/api/pri/v1/transfers",
                          headers={"Authorization": "Bearer " + tokens[5], "Content-Type": "application/json"},
                          data=json.dumps(dict(direction=direction, amount="1",
                                               client_transfer_id=f"multi-{direction}")).encode())
            with urlopen(req, timeout=3) as response:
                assert json.load(response)["status"] in ("pending", "done")
            frames = sorted([await asyncio.wait_for(wallet.recv(), 3) for _ in range(2)])
            assert frames[0][0] == 8 and frames[1][0] == 16, frames
            assert struct.unpack_from("<ddd", frames[0], 9) == (balance, balance, 0)
            assert struct.unpack_from("<q", frames[1], 1)[0] == equity * 100_000_000
        await wallet.close()
        print("Verified wallet and trading account updates for both transfer directions", flush=True)

        a = await connect(7, 5, ["orders"])
        b = await connect(7, 5, ["orders"])
        c = await connect(9, 5, ["orders"])
        other = await connect(8, 6, ["orders"])
        await a.send(json.dumps(dict(type="place_order", **order("subscribe-1"))))
        submitted, opened = sorted([await asyncio.wait_for(a.recv(), 3) for _ in range(2)])
        assert submitted[0] == 5 and opened[0] == 6 and opened[9] == 2, (submitted, opened)
        oid = int.from_bytes(opened[1:9], "little")
        assert await expect(b, 6) == opened and await expect(c, 6) == opened
        await asyncio.gather(*(quiet(ws) for ws in (a, b, c, other)))
        wait_for(lambda: counts() == {7: 1, 9: 1}, "one OMS publication per gateway", children)
        suffix = f"?order_id={oid}"
        wait_for(lambda: http(8, 5, "GET", suffix), "cross-gateway order query", children)
        try:
            assert not http(8, 6, "GET", suffix)
        except HTTPError as error:
            assert error.code in (403, 404)
        await a.close()
        await subscribe(b, "unsubscribe", ["orders"])
        http(8, 5, "DELETE", suffix)
        assert (await expect(c, 6))[9] == 5
        await quiet(b)
        wait_for(lambda: counts() == {7: 1, 9: 2}, "last order unsubscribe", children)
        print("Verified WS to HTTP and OMS publication counts", counts(), flush=True)

        writer = dict(children)["pg-writer"]
        writer.send_signal(signal.SIGSTOP)
        try:
            issued = http(8, 5, "POST", body=order("multi-2"))
            oid = int(issued["order_id"])
            assert (await expect(c, 6))[9] == 2
            assert not http(7, 5, "GET", f"?order_id={oid}")
            await b.send(struct.pack("<Bq", 51, oid))
            assert (await expect(c, 6))[9] == 5
            await expect(b, 7)

            issued = http(8, 5, "POST", body=order("multi-http"))
            http_oid = int(issued["order_id"])
            assert (await expect(c, 6))[9] == 2
            try:
                http(9, 6, "DELETE", f"?order_id={http_oid}")
                raise AssertionError("another user canceled a pending order")
            except HTTPError as error:
                assert error.code in (403, 404)
            assert http(7, 5, "DELETE", "?symbol=BTC_USDT")["submitted_count"] == 1
            print("Verified cross-gateway bulk cancel while pg-writer stopped")
            assert (await expect(c, 6))[9] == 5
        finally:
            writer.send_signal(signal.SIGCONT)
        wait_for(lambda: sql(f"SELECT count(*) FROM orders WHERE id IN ({oid}, {http_oid}) AND status=5") == "2",
                 "cancellation projected after writer resumed", children)

        await subscribe(b, "subscribe", ["trades", "positions"])
        await subscribe(other, "unsubscribe", ["orders"])
        await subscribe(other, "subscribe", ["trades", "positions"])
        async def trade_legs(side, maker_mode, taker_mode, closing=False):
            opposite = "sell" if side == "buy" else "buy"
            for uid, gateway, direction, mode in [(5, 8, side, maker_mode), (6, 9, opposite, taker_mode)]:
                body = dict(order(f"dual-{uid}-{mode}-{direction}", direction), margin_mode=mode, reduce_only=closing)
                if uid == 5 and mode == "isolated":
                    if closing:
                        await b.send(struct.pack("<BQ8sBBBBqq", 53, 71, b"BTC_USDT", 1, 1, 2, 1, 10000, 1000000))
                    else:
                        await b.send(json.dumps(dict(type="place_order", **body)))
                    await expect(b, 5)
                else:
                    placed = http(gateway, uid, "POST", body=body)
                    assert placed["margin_mode"] == mode
                update = await expect(c, 6)
                assert update[9] == (2 if uid == 5 else 4)
                # c subscribes to user 5 on a separate gateway, including the maker fill.
                assert update[12:14] == bytes([1 if maker_mode == "cross" else 2, 1])
            for ws, mode in [(b, maker_mode), (other, taker_mode)]:
                code = 1 if mode == "cross" else 2
                assert (await expect(ws, 18))[69:] == bytes([code])
                pos = await expect(ws, 17)
                assert pos[50:] == bytes([code])
                assert int.from_bytes(pos[18:26], "little") == (0 if closing else 1_000_000)

        def check_legs(expected):
            wait_for(lambda: sql("SELECT user_id,margin_mode,side,qty_lots FROM positions "
                                 "WHERE user_id IN (5,6) ORDER BY user_id,margin_mode") == expected,
                     "same instrument independent margin legs", children)

        await trade_legs("buy", "cross", "isolated")
        await trade_legs("sell", "isolated", "cross")
        check_legs("5|1|long|1000000\n5|2|short|1000000\n6|1|long|1000000\n6|2|short|1000000")
        try:
            http(7, 5, "POST", body=dict(order("wrong-leg", "sell"), margin_mode="isolated", reduce_only=True))
            raise AssertionError("wrong-direction isolated close was accepted")
        except HTTPError as error:
            assert error.code == 400 and json.load(error)["reason"] == "reduce_only_would_increase"
        await trade_legs("sell", "cross", "isolated", True)
        check_legs("5|2|short|1000000\n6|1|long|1000000")
        await trade_legs("buy", "isolated", "cross", True)
        check_legs("")
        print("Verified opposite same-symbol positions, wrong-mode rejection and independent reduce-only closes")
        await b.send(json.dumps(dict(type="place_orders", batch_id="mixed", orders=[
            order("101"), dict(order("102"), margin_mode="portfolio"),
            dict(order("103"), margin_mode="isolated")])))
        batch = await expect(b, 14)
        assert len(batch) == 25 + 3 * 24
        rows = [struct.unpack_from("<QQBB", batch, 25 + i * 24) for i in range(3)]
        assert rows[1] == (102, 0, 6, 45)
        for i, mode in [(0, "cross"), (2, "isolated")]:
            oid = rows[i][1]
            assert oid and (await expect(c, 6))[9] == 2
            wait_for(lambda: any(row["margin_mode"] == mode for row in http(8, 5, "GET", f"?order_id={oid}")),
                     f"mixed batch {mode}", children)
        for i in (0, 2):
            http(9, 5, "DELETE", f"?order_id={rows[i][1]}")
            assert (await expect(c, 6))[9] == 5
        print("Verified WS JSON open, binary isolated close and mixed batch with independent rejection")
        for index, side in enumerate(("buy", "sell")):
            http(8, 5, "POST", body=order(f"maker-{index}", side))
            assert (await expect(c, 6))[9] == 2
            http(9, 6, "POST", body=order(f"taker-{index}", "sell" if side == "buy" else "buy"))
            assert (await expect(c, 6))[9] == 4
            maker, taker = await expect(b, 18), await expect(other, 18)
            assert len(maker) == len(taker) == 70 and maker[69] == taker[69] == 1 and maker[1:11] == taker[1:11]
            assert maker[11:19] != taker[11:19] and maker[19] != taker[19]
            assert maker[61:69].rstrip(b"\0") == taker[61:69].rstrip(b"\0") == b"USDT"
            for ws in (b, other):
                position = await expect(ws, 17)
                assert len(position) == 51 and position[50] == 1
                assert (int.from_bytes(position[18:26], "little") == 0) == (index == 1)
        await asyncio.gather(*(quiet(ws) for ws in (b, c, other)))
        # One taker sweeps two resting orders, leaving one unit on the second.
        http(8, 5, "POST", body=order("sweep-a"))
        assert (await expect(c, 6))[9] == 2
        second = http(8, 5, "POST", body=order("sweep-b", qty="2"))
        assert (await expect(c, 6))[9] == 2
        http(9, 6, "POST", body=order("sweep-taker", "sell", "2"))
        assert [(await expect(c, 6))[9] for _ in range(2)] == [4, 3]
        trades = set()
        for lots in (1_000_000, 2_000_000):
            maker, taker = await expect(b, 18), await expect(other, 18)
            assert maker[1:11] == taker[1:11]
            trades.add(maker[1:11])
            for ws in (b, other):
                assert int.from_bytes((await expect(ws, 17))[18:26], "little") == lots
        assert len(trades) == 2
        http(7, 5, "DELETE", f"?order_id={second['order_id']}")
        assert (await expect(c, 6))[9] == 5
        http(8, 5, "POST", body=order("flatten", "sell", "2"))
        assert (await expect(c, 6))[9] == 2
        http(9, 6, "POST", body=order("flatten-taker", qty="2"))
        assert (await expect(c, 6))[9] == 4
        for ws in (b, other):
            await expect(ws, 18)
            assert (await expect(ws, 17))[18:26] == bytes(8)
        print("Verified two distinct fills per taker and a partial fill followed by cancel", flush=True)
        offline_id = int(http(8, 5, "POST", body=order("offline"))["order_id"])
        opened = await expect(c, 6)
        assert opened[9] == 2 and int.from_bytes(opened[1:9], "little") == offline_id
        await c.close()
        await b.close()
        await asyncio.sleep(0.3)
        before = counts()
        http(9, 6, "POST", body=order("offline-fill", "sell"))
        await expect(other, 18)
        position = await expect(other, 17)
        assert int.from_bytes(position[18:26], "little") == 1_000_000
        wait_for(lambda: sql("SELECT count(*) FROM fills") == "20", "ten persisted trades", children)
        wait_for(lambda: sql(f"SELECT count(*) FROM fills WHERE user_id=5 AND order_id={offline_id}") == "1"
                 and sql("SELECT qty_lots FROM positions WHERE user_id=5") == "1000000",
                 "maker settlement after its last WebSocket closed", children)
        wait_for(lambda: sql("""
            SELECT count(*) = 2 FROM risk_accounts a WHERE user_id IN (5,6)
              AND order_margin_atoms = 0
              AND cash_atoms = 5000::bigint * 100000000 +
                  (SELECT sum(realized_pnl_atoms - fee_atoms) FROM fills f WHERE f.user_id=a.user_id)
        """) == "t", "both cash balances after offline fill", children)
        assert before == counts(), (before, counts())
        assert sql("SELECT count(*), count(*) FILTER (WHERE f.margin_mode=2) FROM fills f "
                   "JOIN orders o ON o.id=f.order_id AND o.user_id=f.user_id "
                   "WHERE f.margin_mode=((o.flags >> 1) & 3)") == "20|4"
        print("Verified HTTP to WS with writer stopped, fills for both sides, flat positions and offline settlement")

        healthy = await connect(9, 5, ["orders"])
        lost = await connect(7, 5, ["orders"])
        proc = dict(children)["gateway-7"]
        proc.kill()
        proc.wait(timeout=5)
        children.remove(("gateway-7", proc))
        await asyncio.wait_for(lost.wait_closed(), 3)
        wait_for(lambda: "expired gateway subscriptions" in (output / "oms-1.log").read_text(),
                 "gateway expiry without traffic", children)
        issued = http(8, 5, "POST", body=order("after-gateway-loss"))
        assert (await expect(healthy, 6))[9] == 2
        oid = int(issued["order_id"])
        wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={oid}") == "2",
                 "order persisted before owner restart", children)
        assert oid >> 56 == 1
        high = int(sql("SELECT reserved_through FROM oms_order_ids WHERE oms_id=1"))
        restart_owner(1)
        await asyncio.wait_for(healthy.wait_closed(), 7)
        recovered = await connect(9, 5, ["orders"])
        http(8, 5, "DELETE", f"?order_id={oid}")
        assert (await expect(recovered, 6))[9] == 5
        # Reuse a pre-restart label over HTTP and WS. Cancel one order at a time.
        repeat = order("after-gateway-loss")
        rest_id = int(http(8, 5, "POST", body=repeat)["order_id"])
        opened = await expect(recovered, 6)
        assert opened[9] == 2 and int.from_bytes(opened[1:9], "little") == rest_id
        await recovered.send(json.dumps(dict(type="place_order", **repeat)))
        ack, opened = sorted([await asyncio.wait_for(recovered.recv(), 3) for _ in range(2)])
        assert ack[0] == 5 and opened[0] == 6 and opened[9] == 2
        ws_id = int.from_bytes(opened[1:9], "little")
        assert rest_id == (1 << 56) + high + 1 and ws_id == rest_id + 1
        for target in (rest_id, ws_id):
            def exact_id():
                rows = http(8, 5, "GET", f"?order_id={target}")
                return [row["order_id"] for row in rows] == [str(target)]
            wait_for(exact_id, "adjacent large order IDs round-trip", children)
        for target in (rest_id, ws_id):
            http(8, 5, "DELETE", f"?order_id={target}")
            canceled = await expect(recovered, 6)
            assert canceled[9] == 5 and int.from_bytes(canceled[1:9], "little") == target
        wait_for(lambda: sql("SELECT count(*) FROM orders_recent WHERE user_id=5 AND status=5 "
                             "AND client_order_id='after-gateway-loss'") == "3",
                 "three independent orders with the same client label", children)
        print("Verified repeated client IDs across HTTP, WS and owner restart")
        await subscribe(other, "subscribe", ["orders"])
        issued = http(9, 6, "POST", body=order("second-shard"))
        assert (await expect(other, 6))[9] == 2
        http(8, 6, "DELETE", f"?order_id={issued['order_id']}")
        assert (await expect(other, 6))[9] == 5
        print("Verified gateway expiry, OMS restart and reconnect, unaffected second shard")

        # The former global MAX(id)+1 allocator collided with shard 1 here.
        high = int(sql("SELECT reserved_through FROM oms_order_ids WHERE oms_id=0"))
        restart_owner(0)
        await asyncio.wait_for(other.wait_closed(), 7)
        zero = await connect(8, 6, ["orders"])
        for uid, ws, expected in ((6, zero, high + 1), (5, recovered, ws_id + 1)):
            issued = http(9, uid, "POST", body=order(f"post-restart-{uid}"))
            assert issued["order_id"] == str(expected)
            opened = await expect(ws, 6)
            assert opened[9] == 2 and int.from_bytes(opened[1:9], "little") == expected
            http(8, uid, "DELETE", f"?order_id={expected}")
            canceled = await expect(ws, 6)
            assert canceled[9] == 5 and int.from_bytes(canceled[1:9], "little") == expected
            wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={expected}") == "5",
                     "post-restart order persisted", children)
        print("Verified both shard restarts, durable reservations and exact IDs above 2^53")

        # Terminate only this disposable database's shard-zero lock session.
        owner = dict(children)["oms-0-restarted"]
        pid = sql("SELECT pid FROM pg_locks WHERE locktype='advisory' AND granted "
                  "AND classid=5197139 AND objid=0 AND objsubid=2 "
                  "AND database=(SELECT oid FROM pg_database WHERE datname=current_database())")
        assert pid.isdecimal(), pid
        assert sql(f"SELECT pg_terminate_backend({pid})") == "t"
        assert owner.wait(timeout=10) == 1
        children.remove(("oms-0-restarted", owner))
        assert dict(children)["oms-1-restarted"].poll() is None
        print("Verified loss of the OMS 0 ownership session stops only OMS 0")
