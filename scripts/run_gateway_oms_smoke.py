#!/usr/bin/env python3
"""Run the two-gateway/two-OMS order route against isolated test services."""

from contextlib import ExitStack
import asyncio
import base64
from decimal import Decimal
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from catalog_fixture import isolated_env


def free_ports(count):
    sockets = [socket.socket() for _ in range(count)]
    try:
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in sockets]
    finally:
        for sock in sockets:
            sock.close()


def prepare_catalog(stack, directory, env, grpc_port):
    addr = f"127.0.0.1:{grpc_port}"
    from catalog_fixture import start_broker
    broker = f"127.0.0.1:{free_ports(1)[0]}"
    broker_id = start_broker(stack, broker)
    path = directory / "trading-catalog.json"
    path.write_text(json.dumps(dict(trading_catalog_version=1, catalog_worker_capacity=64,
        catalog=dict(grpc_endpoints=["http://" + addr],
                     redpanda=dict(brokers=[broker], topic="catalog.events")))))
    env["CATALOG_CONFIG"] = str(path.resolve())
    return broker_id


def start_trading_catalog(start, binary, http_port, grpc_port, children, **overrides):
    addr = f"127.0.0.1:{grpc_port}"
    start("lightning-data", binary, DATA_ADDR=f"127.0.0.1:{http_port}", DATA_CATALOG_GRPC_ADDR=addr, **overrides)

    def ready():
        with socket.create_connection(("127.0.0.1", grpc_port), .2):
            return True

    wait_for(ready, "catalog gRPC", children)


def token(secret, uid):
    def encode(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=")

    header = encode(b'{"alg":"HS256","typ":"JWT"}')
    body = encode(json.dumps({
        "sub": uid, "email": f"oms-{uid}@test.invalid", "exp": int(time.time()) + 900,
    }).encode())
    payload = header + b"." + body
    return (payload + b"." + encode(hmac.digest(secret.encode(), payload, hashlib.sha256))).decode()


def wait_for(check, description, children):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        for name, process in children:
            if process.poll() is not None:
                raise RuntimeError(f"{name} exited with {process.returncode}")
        try:
            if check():
                return
        except (OSError, subprocess.CalledProcessError):
            pass
        time.sleep(0.1)
    raise RuntimeError(f"timeout waiting for {description}")



async def check_partial_ws_frame(observer_port, order_port, jwt):
    import websockets

    async def receive_type(socket, kind):
        async with asyncio.timeout(3):
            while True:
                message = await socket.recv()
                if isinstance(message, bytes) and message[:1] == bytes([kind]):
                    return

    async with (
        websockets.connect(f"ws://127.0.0.1:{observer_port}/api/pri/v1/ws") as observer,
        websockets.connect(f"ws://127.0.0.1:{order_port}/api/pri/v1/ws") as trader,
    ):
        for session in (observer, trader):
            await session.send(json.dumps({"type": "auth", "token": jwt}))
            await receive_type(session, 1)  # AUTH_OK

        # Send a masked binary frame header, then hold the TCP payload until
        # the gateway has written an unrelated order update to this socket.
        payload = bytes([52]) + bytes(12)  # CLIENT_PING
        observer.transport.write(bytes([0x82, 0x80 | len(payload)]) + bytes(4))
        await trader.send(json.dumps({
            "type": "place_order",
            "symbol": "BTC_USDT",
            "side": "buy",
            "margin_mode": "cross", "order_type": "gtc",
            "price": "100",
            "quantity": "1",
            "client_order_id": "partial-frame-test",
        }))
        await receive_type(observer, 6)  # ORDER_UPDATE
        observer.transport.write(payload)
        await receive_type(observer, 12)  # PONG_MSG
        await asyncio.wait_for(await observer.ping(), timeout=3)


async def check_adl_ws_notifications(ports, tokens, post):
    import websockets

    async def receive(socket, user, side, equity, reason=False):
        pending = {16, 17}
        try:
            async with asyncio.timeout(3):
                while pending:
                    frame = await socket.recv()
                    assert frame[0] != 18, "ADL produced a private trade"
                    if not isinstance(frame, bytes) or not frame or frame[0] not in pending:
                        continue
                    if frame[0] == 16:
                        _, actual_equity, _, used, order_margin, upnl, _, _ = struct.unpack("<B6qB", frame)
                        assert (actual_equity, used, order_margin, upnl) == (equity, 0, 0, 0)
                    else:
                        assert frame[50:] == (bytes([1, 1]) if reason else bytes([1]))
                        _, symbol, actual_side, lots, entry, margin, version = struct.unpack("<B16sB3qQ", frame[:50])
                        assert (symbol.rstrip(b"\0"), actual_side, lots, entry, margin) == (b"BTC_USDT", side, 0, 0, 0)
                        assert version > 0
                    pending.remove(frame[0])
        except TimeoutError as error:
            raise AssertionError(f"ADL WebSocket user {user} missed frame types {sorted(pending)}") from error

    async with (
        websockets.connect(f"ws://127.0.0.1:{ports[0]}/api/pri/v1/ws") as bankrupt,
        websockets.connect(f"ws://127.0.0.1:{ports[1]}/api/pri/v1/ws") as counterparty,
        websockets.connect(f"ws://127.0.0.1:{ports[0]}/api/pri/v1/ws") as explicit,
    ):
        for socket, user in ((bankrupt, 5), (counterparty, 6), (explicit, 5)):
            login = {"type": "auth", "token": tokens[user]}
            if socket is not bankrupt:
                login["channels"] = ["trading_account", "positions", "trades"]
            await socket.send(json.dumps(login))
            auth = await asyncio.wait_for(socket.recv(), timeout=3)
            assert auth == struct.pack("<Bq", 1, user), auth
        await asyncio.to_thread(post)
        await asyncio.gather(
            receive(bankrupt, 5, 0, 0),
            receive(counterparty, 6, 1, 100_800_000_000, True),
            receive(explicit, 5, 0, 0, True),
        )
        for socket in (explicit, counterparty):
            try:
                extra = await asyncio.wait_for(socket.recv(), 0.1)
            except TimeoutError:
                continue
            raise AssertionError(f"unexpected ADL frame type {extra[0]}")


def main():
    binaries = Path(os.environ["OMS_SMOKE_BIN_DIR"]).resolve()
    driver = Path(os.environ["OMS_SMOKE_AERONMD"]).resolve()
    output = Path(tempfile.mkdtemp(prefix="gateway-oms-smoke-",
                                  dir=os.environ.get("OMS_SMOKE_OUTPUT_ROOT")))
    print(f"logs: {output}", flush=True)
    lifecycle = os.environ.get('OMS_SMOKE_LIFECYCLE')
    legacy = os.environ.get('OMS_SMOKE_LEGACY') == '1'
    live_funding = os.environ.get('OMS_SMOKE_LIVE_FUNDING') == '1'
    liquidator_scenario = os.environ.get("OMS_SMOKE_LIQUIDATOR")
    burst = liquidator_scenario == "burst"
    cancel_first = liquidator_scenario == "cancel-first"
    liquidator_case = liquidator_scenario in ("1", "isolated", "no-liquidity", "partial", "adl-stale-owner", "adl-price", "adl-loss", "adl-prepare", "burst", "cancel-first")
    compact_liquidation = os.environ.get("OMS_SMOKE_COMPACT_LIQUIDATOR") == "1"
    stale_adl_owner = liquidator_scenario == "adl-stale-owner"
    adl_loss = liquidator_scenario == "adl-loss"
    adl_prepare = liquidator_scenario == "adl-prepare"
    planned_adl = os.environ.get("OMS_SMOKE_PLAN_ADL") == "1"
    adl_commit_test = os.environ.get("OMS_SMOKE_ADL_COMMIT_TEST")
    if adl_commit_test:
        assert adl_prepare and planned_adl and not live_funding
    adl_price = liquidator_scenario in ("adl-price", "adl-loss", "adl-prepare")
    no_liquidity = liquidator_scenario == "no-liquidity"
    partial_liquidation = liquidator_scenario == "partial"
    isolated_case = liquidator_scenario == "isolated"
    matcher_restart = os.environ.get('OMS_SMOKE_MATCHER_RESTART') == '1'
    owner_restart = os.environ.get('OMS_SMOKE_OWNER_RESTART') == '1'
    secret = secrets.token_hex(32)
    deposit_secret = secrets.token_hex(32)
    mgmt_token = secrets.token_hex(32)
    password = secrets.token_hex(20)
    db_port, admin0, admin1, gateway7, gateway8, mgmt0, mgmt1, data_port, feed_port, grpc_port = free_ports(10)
    feed_file = output / "marks.json"
    history = []
    container = f"oms-smoke-{secrets.token_hex(5)}"
    catalog_stack = ExitStack()
    child_processes = []
    env = dict(isolated_env(),
        DATABASE_URL=f"postgres://oms:{password}@127.0.0.1:{db_port}/matching",
        AERON_DIR=str(output / "ipc"),
        AERON_DIR_DELETE_ON_START="false", AERON_DIR_DELETE_ON_SHUTDOWN="false",
        AERON_TRANSPORT="ipc", AERON_THREADING_MODE="SHARED", AERON_IPC_TERM_BUFFER_LENGTH="16m",
        PERSIST_QUEUE_CAP="16384", PG_WRITER_QUEUE="65536", PG_RECONCILE_SECS="0",
        DESK_SPIN="false", ENGINE_IDLE_SPINS="0", SYMBOLS="BTC_USDT",
        REDIS_URL="redis://127.0.0.1:1/0", EXCHANGE_JWT_SECRET=secret,
        ORDER_UPDATE_STREAM_COUNT="2", OMS_SHARD_COUNT="2", OMS_GATEWAY_IDS="7,8",
        WS_INLINE_ORDER_SUBMITTED="1", TEST_ENDPOINTS="1",
        EXCHANGE_DEPOSIT_TOKEN=deposit_secret, OMS_MGMT_TOKEN=mgmt_token,
        MARK_STALE_MS="3600000",
    )

    multi = os.environ.get("OMS_SMOKE_MULTI") == "1"
    if multi:
        gateway9 = free_ports(1)[0]
        env.update(OMS_GATEWAY_IDS="7,8,9", OMS_AUDIT_PRIVATE_DELIVERY="1",
                   RUST_LOG="info", SYMBOLS="BTC_USDT,ETH_USDT")
    if not legacy:
        env.update(RISK_FEED_GRPC_ADDR=f"127.0.0.1:{feed_port}",
                   RISK_FEED_GRPC_URL=f"http://127.0.0.1:{feed_port}",
                   RISK_FEED_TEST_MARKS_FILE=str(feed_file))

    def publish_mark(price):
        price_atoms = price * 100_000_000
        history.append({"symbol": "BTC_USDT", "price_atoms": price_atoms,
                        "as_of_unix_ms": time.time_ns() // 1_000_000})
        writing = feed_file.with_suffix(".new")
        writing.write_text(json.dumps(history))
        writing.replace(feed_file)
        return price_atoms

    def mark_applied(port, price_atoms):
        req = Request(f"http://127.0.0.1:{port}/mgmt/v1/mark-prices",
                      headers={"Authorization": f"Bearer {mgmt_token}"})
        with urlopen(req, timeout=0.5) as response:
            return any(mark["symbol"] == "BTC_USDT" and mark["fresh"] and mark["price_atoms"] == price_atoms
                       for mark in json.load(response)["marks"])

    if legacy:
        env["TEST_STATIC_TRADING_RULES"] = "1"
        env["OMS_SHARD_COUNT"] = "1"
        env["ORDER_UPDATE_STREAM_COUNT"] = "1"

    if liquidator_case or multi:
        env.update(LIQUIDATOR_COMMAND_CHANNEL="aeron:ipc",
                   LIQUIDATOR_OWNER_EPOCH="1", LIQUIDATOR_EPOCH="1",
                   LIQUIDATOR_DB_URL=env["DATABASE_URL"])
    if cancel_first:
        env["SYMBOLS"] = "BTC_USDT,ETH_USDT"

    if burst:
        assert compact_liquidation and not legacy
        env.update(LIQUIDATOR_COMMAND_CHANNEL="aeron:ipc?term-length=128m",
                   AERON_IPC_PUBLICATION_TERM_WINDOW_LENGTH="64k")

    # The smoke commits ADL cases by hand; production refuses these switches (adl_guard).
    env["LIQUIDATOR_ADL_INCOMPLETE_OK"] = "1"
    if multi or isolated_case:
        env.update(LIQUIDATOR_VALIDATE_ADL="1", LIQUIDATOR_PREPARE_ADL="1",
                   LIQUIDATOR_PLAN_ADL="1", LIQUIDATOR_RECORD_ADL="1")
    if adl_prepare:
        env["LIQUIDATOR_PREPARE_ADL"] = "1"
    if planned_adl:
        assert adl_prepare or no_liquidity
        env["LIQUIDATOR_PLAN_ADL"] = "1"
    if stale_adl_owner or adl_price:
        env["LIQUIDATOR_VALIDATE_ADL"] = "1"
    if stale_adl_owner:
        env["LIQUIDATOR_OWNER_EPOCH"] = "2"

    if partial_liquidation:
        env["LIQ_TRANCHE_BPS"] = "5000"

    if live_funding:
        env.update(FUNDING_PERIOD_SECS="2", FUNDING_INTEREST_E9="1000000")

    if matcher_restart:
        env["MATCHER_EXECUTION_DIR"] = str(output / "executions")

    def start(name, path, **overrides):
        with (output / f"{name}.log").open("w") as log:
            process = subprocess.Popen(
                [str(path)], cwd=output, env={key: val for key, val in dict(env, **overrides).items() if val is not None},
                stdout=log, stderr=subprocess.STDOUT,
            )
        child_processes.append((name, process))

    def sql(statement):
        return subprocess.check_output([
            "docker", "exec", container, "psql", "-v", "ON_ERROR_STOP=1",
            "-qAt", "-U", "oms", "-d", "matching", "-c", statement,
        ], text=True, stderr=subprocess.DEVNULL).strip()

    def ready(port, path):
        with urlopen(f"http://127.0.0.1:{port}{path}", timeout=0.3) as response:
            return response.status == 200

    def assert_adl_plan(case_filter):
        plan = json.loads(sql("SELECT settlement_plan::text " + case_filter))
        assert plan == {
            "price_ticks": 10200,
            "bankrupt": {
                "cost_reduction_atoms": 11_000_000_000, "margin_release_atoms": 1_100_000_000,
                "realized_pnl_atoms": -800_000_000, "cash_delta_atoms": -800_000_000,
                "insurance_delta_atoms": 0,
            },
            "counterparty": {
                "cost_reduction_atoms": 11_000_000_000, "margin_release_atoms": 1_100_000_000,
                "realized_pnl_atoms": 800_000_000, "cash_delta_atoms": 800_000_000,
                "insurance_delta_atoms": 0,
            },
        }, plan
        return plan

    subprocess.run([
        "docker", "run", "--rm", "-d", "--pull", "never", "--name", container,
        "-p", f"127.0.0.1:{db_port}:5432", "-e", "POSTGRES_USER=oms",
        "-e", "POSTGRES_DB=matching", "-e", f"POSTGRES_PASSWORD={password}",
        "--tmpfs", "/var/lib/postgresql/data:rw,size=4g", "postgres:16",
    ], check=True, stdout=subprocess.DEVNULL)
    try:
        wait_for(lambda: sql("SELECT 1") == "1", "PostgreSQL", child_processes)
        start("aeronmd", driver)
        wait_for(lambda: (output / "ipc/cnc.dat").exists(), "Aeron", child_processes)
        if legacy:
            start("pg-writer", binaries / "pg-writer", TEST_WRITER_HISTORY_ONLY="1")
        else:
            prepare_catalog(catalog_stack, output, env, grpc_port)
            start("pg-writer", binaries / "pg-writer")
        wait_for(
            lambda: sql("SELECT to_regclass('public.matching_events') IS NOT NULL") == "t",
            "migrations", child_processes,
        )
        if planned_adl:
            wait_for(lambda: sql("SELECT EXISTS (SELECT 1 FROM _schema_migrations WHERE version='051_adl_settlement_plan')") == "t",
                     "ADL settlement plan migration", child_processes)
        if compact_liquidation:
            assert liquidator_case and not legacy
            wait_for(lambda: sql("SELECT EXISTS (SELECT 1 FROM _schema_migrations WHERE version='057_instrument_id_batch1')") == "t",
                     "instrument migration", child_processes)
            sql("""
                -- Migration 057 gave BTC/ETH/SOL the ids 1..3 (the only symbols with trading rules).
                UPDATE symbols SET active = FALSE WHERE symbol='ETH_USDT';
            """)
            for invalid in (
                "UPDATE symbols SET instrument_id=2 WHERE symbol='BTC_USDT'",
                "UPDATE symbols SET symbol='BTC_ALIAS' WHERE symbol='BTC_USDT'",
                "DELETE FROM symbols WHERE symbol='ETH_USDT'",
                "UPDATE symbols SET instrument_id=65536 WHERE symbol='SOL_USDT'",
                "UPDATE symbols SET instrument_id=65535 WHERE symbol='SOL_USDT'",
            ):
                try:
                    sql(invalid)
                except subprocess.CalledProcessError:
                    continue
                raise AssertionError(f"instrument catalog accepted {invalid}")
            if cancel_first:
                sql("UPDATE symbols SET active = TRUE WHERE symbol='ETH_USDT'")
        if legacy:
            # The OMS names instruments by id in its persist frames: every configured symbol needs one.
            wait_for(lambda: sql("SELECT EXISTS (SELECT 1 FROM _schema_migrations WHERE version='057_instrument_id_batch1')") == "t",
                     "instrument migration", child_processes)
            sql("""
                INSERT INTO symbols(symbol, base_asset, quote_asset, active, instrument_id)
                VALUES ('BTC_USDT', 'BTC', 'USDT', TRUE, 1), ('ETH_USDT', 'ETH', 'USDT', TRUE, 2)
                ON CONFLICT (symbol) DO UPDATE SET active=TRUE, instrument_id=EXCLUDED.instrument_id
            """)
        if not legacy:
            if not compact_liquidation:
                wait_for(lambda: sql("SELECT EXISTS (SELECT 1 FROM _schema_migrations WHERE version='057_instrument_id_batch1')") == "t",
                         "instrument migration", child_processes)
                sql("""
                    INSERT INTO symbols(symbol, base_asset, quote_asset, active, instrument_id)
                    VALUES ('BTC_USDT', 'BTC', 'USDT', TRUE, 1),
                           ('ETH_USDT', 'ETH', 'USDT', TRUE, 2)
                    ON CONFLICT (symbol) DO UPDATE SET active=TRUE, instrument_id=EXCLUDED.instrument_id
                """)
        if os.environ.get("OMS_SMOKE_FUNDING_TEST") == "1":
            subprocess.run(
                ["cargo", "test", "--offline", "--test", "pg_store_flush",
                 "repeated_funding_boundary_is_applied_once", "--", "--ignored", "--nocapture"],
                check=True, env=env,
            )
            return
        if lifecycle:
            sql(f"""
                CREATE EXTENSION IF NOT EXISTS pgcrypto;
                INSERT INTO users (id, email, password_hash) VALUES
                (5, 'oms-5@test.invalid', crypt('{password}', gen_salt('bf', 4))),
                (6, 'oms-6@test.invalid', crypt('{password}', gen_salt('bf', 4)));
                INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
                VALUES (5, 'USDT', 100000000000, 0), (5, 'BTC', 0, 0),
                       (6, 'USDT', 0, 0), (6, 'BTC', 1000000000, 0);
                INSERT INTO exchange_config(instrument_id, maker_fee_bps, taker_fee_bps)
                VALUES (instrument_id_of('BTC_USDT'), 0, 0);
            """)
        else:
            sql("""
                INSERT INTO users (id, email, password_hash)
                VALUES (5, 'oms-5@test.invalid', 'fixture'), (6, 'oms-6@test.invalid', 'fixture');
                INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
                VALUES (5, 'USDT', 1000000000000, 0), (6, 'USDT', 1000000000000, 0);
            """)
        if adl_commit_test:
            sql(f"""
                CREATE EXTENSION IF NOT EXISTS pgcrypto;
                UPDATE users SET password_hash = crypt('{password}', gen_salt('bf', 4))
                WHERE id IN (5, 6);
            """)
        if burst:
            sql("""
                INSERT INTO users (id, email, password_hash)
                SELECT uid, 'burst-' || uid || '@test.invalid', 'fixture'
                FROM generate_series(10001, 12099, 2) AS uid;
                INSERT INTO risk_accounts (user_id, equity_atoms, cash_atoms, used_margin_atoms, order_margin_atoms)
                SELECT uid, 8000000, 8000000, 11000000, 0 FROM generate_series(10001, 12099, 2) AS uid;
                INSERT INTO positions(user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
                SELECT uid, instrument_id_of('BTC_USDT'), 'long', 10000, 11000, 10, 11000000, 110000000
                FROM generate_series(10001, 12099, 2) AS uid;
                INSERT INTO risk_accounts (user_id, equity_atoms, cash_atoms, used_margin_atoms, order_margin_atoms)
                VALUES (6,100000000000,100000000000,0,0);
                INSERT INTO exchange_config(instrument_id, maker_fee_bps, taker_fee_bps) VALUES (instrument_id_of('BTC_USDT'),0,0);
            """)
        elif liquidator_case:
            # One BTC long and short at 110. The long has 8 USDT of cash left.
            sql("""
                INSERT INTO risk_accounts (user_id, equity_atoms, cash_atoms, used_margin_atoms, order_margin_atoms)
                VALUES (5,800000000,800000000,1100000000,0), (6,100000000000,100000000000,1100000000,0);
                INSERT INTO positions(user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
                VALUES (5,instrument_id_of('BTC_USDT'),'long',1000000,11000,10,1100000000,11000000000),
                       (6,instrument_id_of('BTC_USDT'),'short',1000000,11000,10,1100000000,11000000000);
                INSERT INTO exchange_config(instrument_id,maker_fee_bps,taker_fee_bps) VALUES (instrument_id_of('BTC_USDT'),0,0);
            """)
            if adl_loss:
                sql("UPDATE positions SET entry_price_ticks=9500, cost_atoms=9500000000 WHERE user_id=6")
            if cancel_first:
                sql("UPDATE risk_accounts SET equity_atoms=1500000000, cash_atoms=1500000000 WHERE user_id=5")
            if isolated_case:
                sql("""
                    INSERT INTO isolated_margin_markets (user_id, instrument_id) VALUES (5, instrument_id_of('BTC_USDT'));
                    UPDATE positions SET margin_mode=2, used_margin_atoms=800000000 WHERE user_id=5;
                    UPDATE risk_accounts SET equity_atoms=50000000000, cash_atoms=50000000000,
                        used_margin_atoms=800000000 WHERE user_id=5;
                """)
            if planned_adl and adl_prepare:
                sql("""
                    INSERT INTO adl_cases (bankrupt_mode, counterparty_mode, instrument_id, ioc_order_id, bankrupt_user_id, bankrupt_owner,
                        bankrupt_epoch, bankrupt_version, bankrupt_side, counterparty_user_id, counterparty_owner,
                        counterparty_epoch, counterparty_version, decision_epoch, qty_lots,
                        settlement_price_ticks, settlement_plan)
                    VALUES (1, 1, instrument_id_of('BTC_USDT'), 11, 7, 1, 1, 0, 0, 8, 0, 1, 0, 1, 1000000, 9900,
                        '{"price_ticks":9900,"bankrupt":{},"counterparty":{}}');
                """)
        if not legacy:
            # Seed the scenario's fees before lightning-data freezes the first catalog version.
            adl = adl_price or no_liquidity or stale_adl_owner
            admin = f"127.0.0.1:{free_ports(1)[0]}"
            overrides = dict(DATA_MGMT_ADDR=admin, DATA_MGMT_TOKEN=mgmt_token) if adl else {}
            start_trading_catalog(start, binaries / "lightning-data",
                                  data_port, grpc_port, child_processes, **overrides)
            if adl:
                item = json.loads(sql("SELECT definition FROM instruments WHERE instrument_id=instrument_id_of('BTC_USDT')"))
                rules = item["rules"]
                rules["adl_enabled"] = True
                req = Request(f"http://{admin}/api/pri/v1/admin/instruments/{item['instrument_id']}/rules", method="PUT",
                              data=json.dumps(rules).encode(), headers={"Authorization": f"Bearer {mgmt_token}",
                                                                      "Content-Type": "application/json"})
                with urlopen(req, timeout=2) as response:
                    version = json.load(response)["version"]
                path = Path(env["CATALOG_CONFIG"])
                config = json.loads(path.read_text())
                config["trading_catalog_version"] = version
                path.write_text(json.dumps(config))
            wait_for(lambda: ready(data_port, "/api/instruments"), "instrument catalog", child_processes)
            catalog_url = f"http://127.0.0.1:{data_port}/api/instruments"
            if compact_liquidation:
                with urlopen(catalog_url, timeout=2) as response:
                    assert json.load(response) == [
                        {"instrument_id": 1, "symbol": "BTC_USDT"},
                        {"instrument_id": 2, "symbol": "ETH_USDT"},
                        {"instrument_id": 3, "symbol": "SOL_USDT"},
                    ]
        start("engine", binaries / "exchange-engine")
        if legacy:
            start("desk-server", binaries / "desk-server", DESK_ID="0", DESK_PORT=str(gateway7))
            wait_for(lambda: ready(gateway7, "/metrics"), "legacy desk", child_processes)
        else:
            initial_mark = publish_mark(110 if burst or cancel_first else 90 if adl_loss else 100)
            start("risk-feed", binaries / "risk-feed")
            # Subscribe the other owner before shard zero starts broadcasting funding.
            for shard, port, mgmt in ((1, admin1, mgmt1), (0, admin0, mgmt0)):
                start(f"oms-{shard}", binaries / "oms", OMS_SHARD_ID=str(shard), OMS_ADMIN_PORT=str(port),
                      MGMT_ADDR=f"127.0.0.1:{mgmt}")
                wait_for(
                    lambda: "OMS ready on Aeron" in (output / f"oms-{shard}.log").read_text(),
                    f"OMS {shard}", child_processes,
                )
                wait_for(lambda: mark_applied(mgmt, initial_mark), f"risk-feed mark on OMS {shard}", child_processes)
            gateways = [(7, gateway7), (8, gateway8)]
            if multi:
                gateways.append((9, gateway9))
            for instance, port in gateways:
                start(f"gateway-{instance}", binaries / "gateway", GATEWAY_ID=str(instance),
                      GATEWAY_ADDR=f"127.0.0.1:{port}",
                      GATEWAY_OMS_MGMT_TARGETS=f"127.0.0.1:{mgmt0},127.0.0.1:{mgmt1}")
                wait_for(lambda: ready(port, "/health"), f"gateway {instance}", child_processes)

        lsof = shutil.which("lsof")
        if not legacy and lsof:
            for name, process in child_processes:
                if name.startswith("oms-"):
                    mgmt = (mgmt0, mgmt1)[int(name[len("oms-"):])]
                    listeners = subprocess.run(
                        [lsof, "-nP", "-a", "-p", str(process.pid), "-iTCP", "-sTCP:LISTEN", "-Fn"],
                        capture_output=True, text=True, check=False,
                    )
                    ports = [line for line in listeners.stdout.splitlines() if line.startswith("n")]
                    assert ports == [f"n127.0.0.1:{mgmt}"], listeners.stdout
            print("Both OMS processes listen only on their management port", flush=True)

        if not legacy:
            request = Request(f"http://127.0.0.1:{admin1}/api/balances",
                              headers={"Authorization": f"Bearer {token(secret, 5)}"})
            try:
                with urlopen(request, timeout=2) as response:
                    raise AssertionError(f"OMS accepted a direct client request: {response.status}")
            except OSError as error:
                assert not isinstance(error, HTTPError), "OMS unexpectedly has an HTTP listener"

        if stale_adl_owner:
            sql("""
                INSERT INTO adl_cases (bankrupt_mode, counterparty_mode, instrument_id, ioc_order_id, bankrupt_user_id, bankrupt_owner,
                    bankrupt_epoch, bankrupt_version, bankrupt_side, counterparty_user_id, counterparty_owner,
                    counterparty_epoch, counterparty_version, decision_epoch, qty_lots)
                VALUES (1, 1, instrument_id_of('BTC_USDT'), 12, 5, 1, 1, 0, 0, 6, 0, 2, 0, 1, 1000000)
            """)
            wait_for(lambda: sql("SELECT status FROM adl_cases WHERE ioc_order_id = 12") == "aborted",
                     "OMS rejected a case from the previous owner epoch", child_processes)
            sql("""
                INSERT INTO adl_cases (bankrupt_mode, counterparty_mode, instrument_id, ioc_order_id, bankrupt_user_id, bankrupt_owner,
                    bankrupt_epoch, bankrupt_version, bankrupt_side, counterparty_user_id, counterparty_owner,
                    counterparty_epoch, counterparty_version, decision_epoch, qty_lots)
                VALUES (1, 1, instrument_id_of('BTC_USDT'), 13, 5, 1, 3, 0, 0, 6, 0, 2, 0, 2, 1000000),
                       (1, 1, instrument_id_of('BTC_USDT'), 14, 6, 0, 1, 0, 1, 5, 1, 1, 0, 1, 1000000)
            """)
            wait_for(lambda: sql("SELECT status FROM adl_cases WHERE ioc_order_id = 14") == "aborted",
                     "OMS advanced past the newer case without changing it", child_processes)
            assert sql("SELECT status FROM adl_cases WHERE ioc_order_id = 13") == "pending"
            assert sql("SELECT count(*) FROM positions WHERE qty_lots = 1000000") == "2"
            assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
            print("OMS aborted an ADL case from a previous owner epoch")
            return

        if adl_price:
            tokens = {}
            if adl_commit_test:
                for user, port in ((5, gateway7), (6, gateway8)):
                    request = Request(f"http://127.0.0.1:{port}/api/pri/v1/auth/login",
                                      headers={"Content-Type": "application/json"},
                                      data=json.dumps({"email": f"oms-{user}@test.invalid", "password": password}).encode())
                    with urlopen(request, timeout=2) as response:
                        tokens[user] = json.load(response)["token"]
            env["LIQUIDATOR_RECORD_ADL"] = "1"
            start("liquidator", binaries / "liquidator")
            expected_status = "aborted" if adl_loss else "pending"
            wait_for(lambda: sql(f"""
                SELECT EXISTS (
                    SELECT 1 FROM adl_cases WHERE bankrupt_user_id = 5
                      AND counterparty_user_id = 6 AND settlement_price_ticks = 10200 AND status = '{expected_status}'
                )
            """) == "t", "both owners checked the common ADL settlement price", child_processes)
            if adl_prepare:
                wait_for(lambda: sql("""
                    SELECT EXISTS (SELECT 1 FROM adl_cases WHERE status = 'pending'
                        AND bankrupt_prepared_until > now() AND counterparty_prepared_until > now())
                """) == "t", "both OMSes reserved their ADL accounts", child_processes)
                if planned_adl:
                    assert_adl_plan("FROM adl_cases WHERE status='pending'")
                    assert sql("SELECT status FROM adl_cases WHERE ioc_order_id=11") == "aborted"
                    wait_for(lambda: sql("""
                        SELECT EXISTS (SELECT 1 FROM adl_cases WHERE status='pending'
                            AND bankrupt_commit_safe AND counterparty_commit_safe
                            AND bankrupt_prepared_book->>'cash_atoms'='800000000'
                            AND counterparty_prepared_book->>'cash_atoms'='100000000000'
                            AND bankrupt_projection='{"equity_atoms":0,"status":"normal"}'::jsonb
                            AND counterparty_projection='{"equity_atoms":100800000000,"status":"normal"}'::jsonb
                            AND bankrupt_prepared_book->>'qty_lots'='1000000'
                            AND counterparty_prepared_book->>'qty_lots'='1000000')
                    """) == "t", "pg-writer durably prepared both ADL legs", child_processes)
                    print("Both OMSes held their ADL legs and pg-writer recorded the two unchanged ledger books")
                if adl_commit_test:
                    def post_adl():
                        subprocess.run(
                            [str(Path(adl_commit_test).resolve()), "post_prepared_smoke_case", "--ignored", "--exact"],
                            env=dict(env, ADL_STORAGE_TEST_DATABASE_URL=env["DATABASE_URL"]),
                            check=True, timeout=5,
                        )

                    if os.environ.get("OMS_SMOKE_ADL_OFFLINE") == "1":
                        post_adl()
                        print("ADL committed without opening private WebSockets")
                    else:
                        asyncio.run(check_adl_ws_notifications((gateway7, gateway8), tokens, post_adl))
                        print("Both ADL parties received their balance and position updates on private WebSockets")

                    def live_account(uid, expected_equity):
                        request = Request(f"http://127.0.0.1:{gateway7}/api/pri/v1/trading-account",
                                          headers={"Authorization": f"Bearer {token(secret, uid)}"})
                        with urlopen(request, timeout=0.5) as response:
                            account = json.load(response)
                        return (Decimal(account["equity"]) == expected_equity
                                and Decimal(account["used_margin"]) == 0
                                and Decimal(account["unrealized_pnl"]) == 0)

                    wait_for(lambda: live_account(5, 0) and live_account(6, 1008),
                             "both live OMSes to adopt their durable ADL legs", child_processes)
                    assert sql("SELECT count(*) FROM positions WHERE user_id IN (5,6)") == "0"
                    assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
                    _, previous = next(child for child in child_processes if child[0] == "oms-1")
                    previous.terminate()
                    previous.wait(timeout=5)
                    child_processes.remove(("oms-1", previous))
                    start("oms-1-after-adl", binaries / "oms", OMS_SHARD_ID="1", OMS_ADMIN_PORT=str(admin1),
                          MGMT_ADDR=f"127.0.0.1:{mgmt1}", LIQUIDATOR_OWNER_EPOCH="2")
                    wait_for(lambda: "OMS ready on Aeron" in (output / "oms-1-after-adl.log").read_text(),
                             "OMS restarted after completed ADL", child_processes)
                    wait_for(lambda: live_account(5, 0) and live_account(6, 1008),
                             "recovered OMS to use the completed ADL balances", child_processes)
                    assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
                    print("Both live OMSes applied committed ADL once and reloaded the same ledger at restart")
                    return
                _, active = next(child for child in child_processes if child[0] == "liquidator")
                active.terminate()
                active.wait(timeout=5)
                child_processes.remove(("liquidator", active))
                wait_for(lambda: sql("SELECT count(*) FROM adl_cases WHERE status = 'pending'") == "0",
                         "uncommitted ADL preparations expired", child_processes)
                assert sql("SELECT count(*) FROM positions WHERE qty_lots = 1000000") == "2"
                assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
                # A future recorded lease must be canceled at restart before serving.
                sql("""
                    UPDATE adl_cases SET status='pending',
                        bankrupt_prepared_until = now() + interval '5 minutes',
                        counterparty_prepared_until = now() + interval '5 minutes'
                    WHERE ioc_order_id = (SELECT max(ioc_order_id) FROM adl_cases)
                """)
                _, previous = next(child for child in child_processes if child[0] == "oms-1")
                previous.terminate()
                previous.wait(timeout=5)
                child_processes.remove(("oms-1", previous))
                start("oms-1-restart", binaries / "oms", OMS_SHARD_ID="1", OMS_ADMIN_PORT=str(admin1),
                      MGMT_ADDR=f"127.0.0.1:{mgmt1}", LIQUIDATOR_OWNER_EPOCH="2")
                wait_for(lambda: "OMS ready on Aeron" in (output / "oms-1-restart.log").read_text(),
                         "restarted OMS", child_processes)
                assert sql("SELECT count(*) FROM adl_cases WHERE status = 'pending'") == "0"
                _, previous = next(child for child in child_processes if child[0] == "oms-1-restart")
                previous.terminate()
                previous.wait(timeout=5)
                child_processes.remove(("oms-1-restart", previous))
                sql("""
                    UPDATE adl_cases SET status='pending', decision_epoch=2, bankrupt_epoch=3,
                        bankrupt_prepared_until = clock_timestamp() + interval '8 seconds',
                        counterparty_prepared_until = NULL, bankrupt_commit_safe=FALSE, counterparty_commit_safe=FALSE,
                        bankrupt_prepared_book=NULL, counterparty_prepared_book=NULL,
                        bankrupt_projection=NULL, counterparty_projection=NULL
                    WHERE ioc_order_id = (SELECT max(ioc_order_id) FROM adl_cases)
                """)
                start("oms-1-older-config", binaries / "oms", OMS_SHARD_ID="1", OMS_ADMIN_PORT=str(admin1),
                      MGMT_ADDR=f"127.0.0.1:{mgmt1}", LIQUIDATOR_OWNER_EPOCH="2")
                wait_for(lambda: "Connecting to database" in (output / "oms-1-older-config.log").read_text(),
                         "old-config OMS began startup", child_processes)
                assert "OMS ready on Aeron" not in (output / "oms-1-older-config.log").read_text()
                wait_for(lambda: "OMS ready on Aeron" in (output / "oms-1-older-config.log").read_text(),
                         "old-config OMS waited out the newer preparation", child_processes)
                assert sql("""
                    SELECT count(*) FROM adl_cases
                    WHERE status='pending' AND bankrupt_prepared_until > clock_timestamp()
                """) == "0"
                print("Both OMSes prepared, expired and fenced uncommitted ADL cases across an OMS restart")
                if planned_adl:
                    _, previous = next(child for child in child_processes if child[0] == "oms-1-older-config")
                    previous.terminate()
                    previous.wait(timeout=5)
                    child_processes.remove(("oms-1-older-config", previous))
                    sql("""
                        UPDATE adl_cases SET status='committed', committed_at=now(),
                            bankrupt_prepared_until=now(), counterparty_prepared_until=now(),
                            bankrupt_commit_safe=TRUE, counterparty_commit_safe=TRUE
                        WHERE ioc_order_id = (SELECT max(ioc_order_id) FROM adl_cases)
                    """)
                    start("oms-1-local-adl", binaries / "oms", OMS_SHARD_ID="1", OMS_ADMIN_PORT=str(admin1),
                          MGMT_ADDR=f"127.0.0.1:{mgmt1}", LIQUIDATOR_PREPARE_ADL=None,
                          LIQUIDATOR_COMMAND_CHANNEL=None)
                    _, legacy_owner = child_processes[-1]
                    assert legacy_owner.wait(timeout=5) != 0
                    log = (output / "oms-1-local-adl.log").read_text()
                    assert "unposted committed ADL legs require external ADL" in log, log
                    assert "OMS ready on Aeron" not in log
                    assert sql("SELECT count(*) FROM positions WHERE qty_lots = 1000000") == "2"
                    assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
                    print("OMS refused to start local ADL with a committed, unposted leg")
                return
            if adl_loss:
                bid = Request(f"http://127.0.0.1:{gateway7}/api/pri/v1/orders",
                    headers={"Authorization": f"Bearer {token(secret, 6)}", "Content-Type": "application/json"},
                    data=json.dumps({"symbol": "BTC_USDT", "side": "buy", "margin_mode": "cross", "order_type": "gtc",
                                     "price": "101", "quantity": "1", "client_order_id": "adl-fallback"}).encode())
                with urlopen(bid, timeout=5) as response:
                    assert "order_id" in json.load(response)
                wait_for(lambda: sql("SELECT count(*) FROM positions WHERE user_id=5") == "0",
                         "ordinary IOC completed after ADL abort", child_processes)
                print("Ordinary IOC recovered after the counterparty rejected the ADL price")
                return
            assert sql("SELECT count(*) FROM positions WHERE qty_lots = 1000000") == "2"
            assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
            print("Bankrupt owner recorded the 10200-tick ADL settlement price")
            return

        if burst:
            auth = {"Authorization": f"Bearer {token(secret, 6)}", "Content-Type": "application/json"}
            bid = Request(f"http://127.0.0.1:{gateway7}/api/pri/v1/orders", headers=auth, data=json.dumps({
                "symbol": "BTC_USDT", "side": "buy", "margin_mode": "cross", "order_type": "gtc", "price": "101",
                "quantity": "10.5", "client_order_id": "liq-burst-bid",
            }).encode())
            with urlopen(bid, timeout=5) as response:
                bid_id = int(json.load(response)["order_id"])
            wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={bid_id}") == "2",
                     "resting liquidation burst counterparty", child_processes)
            start("liquidator", binaries / "liquidator")
            engine = next(process for name, process in child_processes if name == "engine")
            engine.send_signal(signal.SIGSTOP)
            try:
                stressed_mark = publish_mark(100)
                wait_for(lambda: all(mark_applied(port, stressed_mark) for port in (mgmt0, mgmt1)),
                         "both OMSes pulled the stressed mark", child_processes)
                wait_for(lambda: "OMS priority publication backpressured" in (output / "oms-1.log").read_text(),
                         "priority claim hit actual backpressure", child_processes)
                line = next(line for line in (output / "oms-1.log").read_text().splitlines()
                            if "OMS priority publication backpressured" in line)
                blocked_order = int(re.search(r"\border_id=(\d+)", re.sub(r"\x1b\[[0-9;]*m", "", line))[1])
            finally:
                engine.send_signal(signal.SIGCONT)
            owner_events = "FROM matching_events WHERE participant_id BETWEEN 10001 AND 12099 AND response_stream_id=201"
            wait_for(lambda: sql("SELECT count(DISTINCT participant_id) " + owner_events + " AND event_kind=2") == "1050",
                     "each of the 1,050 IOCs filled on matching", child_processes)
            assert sql("SELECT count(DISTINCT order_id) " + owner_events) == "1050"
            assert sql(f"SELECT count(*) {owner_events} AND event_kind=2 AND order_id={blocked_order}") == "1"
            wait_for(lambda: sql("SELECT count(*) FROM positions WHERE user_id BETWEEN 10001 AND 12099") == "0",
                     "all burst positions closed", child_processes)
            print("1,050 compact liquidation IOCs crossed a backpressured matcher with one order ID per account")
            return

        if no_liquidity:
            env["LIQUIDATOR_RECORD_ADL"] = "1"
            start("liquidator-shadow", binaries / "liquidator", LIQUIDATOR_COMMAND_CHANNEL=None)
            start("liquidator", binaries / "liquidator")
            wait_for(lambda: any("user=5 " in line and "status: Bankruptcy" in line
                                 and "ioc_remainder=Some(" in line and "qty_lots: 1000000" in line
                                 for line in (output / "liquidator-shadow.log").read_text().splitlines()),
                     "terminal IOC remainder received by liquidator", child_processes)
            wait_for(lambda: any("shadow ADL pair" in line and
                                 "bankrupt: Leg { owner: 1, user_id: 5," in line and
                                 "counterparty: Leg { owner: 0, user_id: 6," in line
                                 for line in (output / "liquidator-shadow.log").read_text().splitlines()),
                     "cross-owner ADL pair selected by liquidator", child_processes)
            case_filter = ("FROM adl_cases WHERE instrument_id = instrument_id_of('BTC_USDT') AND bankrupt_user_id = 5 "
                           "AND counterparty_user_id = 6 AND bankrupt_side = 0 AND qty_lots = 1000000 AND status = 'pending'")
            wait_for(lambda: sql("SELECT count(*) " + case_filter) == "1",
                     "durable ADL case", child_processes)
            case_ioc = sql("SELECT ioc_order_id " + case_filter)
            plan = assert_adl_plan(case_filter) if planned_adl else None
            _, active = next(child for child in child_processes if child[0] == "liquidator")
            active.terminate()
            active.wait(timeout=5)
            child_processes.remove(("liquidator", active))
            start("liquidator-replay", binaries / "liquidator")
            wait_for(lambda: "Liquidator ADL batch confirmed attempted=1 inserted=0"
                     in (output / "liquidator-replay.log").read_text(),
                     "ADL recorder recognized the existing case after restart", child_processes)
            assert sql("SELECT ioc_order_id " + case_filter) == case_ioc
            if planned_adl:
                assert assert_adl_plan(case_filter) == plan
            assert sql("SELECT count(*) FROM adl_cases") == "1"
            assert sql("SELECT qty_lots FROM positions WHERE user_id=5") == "1000000"
            assert sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "0"
            print("Liquidator recorded one cross-owner ADL case across restart and repeated IOC results")
            return

        if cancel_first:
            def place_order(user, symbol, side, price, quantity):
                request = Request(f"http://127.0.0.1:{gateway7}/api/pri/v1/orders",
                                  headers={"Authorization": f"Bearer {token(secret, user)}", "Content-Type": "application/json"},
                                  data=json.dumps({"symbol": symbol, "side": side, "margin_mode": "cross", "order_type": "gtc",
                                                   "price": price, "quantity": quantity,
                                                   "client_order_id": f"cancel-first-{user}-{symbol}"}).encode())
                with urlopen(request, timeout=2) as response:
                    return int(json.load(response)["order_id"])

            btc_bid = place_order(5, "BTC_USDT", "buy", "80", "0.1")
            eth_bid = place_order(5, "ETH_USDT", "buy", "20", "0.3")
            maker = place_order(6, "BTC_USDT", "buy", "101", "1")
            wait_for(lambda: sql(f"SELECT count(*) FROM orders WHERE id IN ({btc_bid},{eth_bid},{maker}) AND status=2") == "3",
                     "both user orders and the opposing bid to rest", child_processes)
            # Walk the guard's normal band before publishing the final low.
            publish_mark(100)
            stressed_mark = publish_mark(90)
            wait_for(lambda: all(mark_applied(port, stressed_mark) for port in (mgmt0, mgmt1)),
                     "both OMSes pulled the stressed mark", child_processes)
            start("liquidator", binaries / "liquidator")
            wait_for(lambda: sql("SELECT count(*) FROM positions WHERE user_id=5") == "0",
                     "forced IOC closed the insolvent position", child_processes)
            assert sql(f"SELECT count(*) FROM orders WHERE id IN ({btc_bid},{eth_bid}) AND status=5 AND reason=6") == "2"
            assert sql("SELECT order_margin_atoms FROM risk_accounts WHERE user_id=5") == "0"
            order_events = f"""
                SELECT min(sequence) FILTER (WHERE event_kind=4 AND order_id={btc_bid}) <
                       min(sequence) FILTER (WHERE event_kind=2 AND order_id<>{btc_bid})
                FROM matching_events_readable
                WHERE participant_id=5 AND symbol='BTC_USDT' AND response_stream_id=201
            """
            wait_for(lambda: sql(order_events) == "t", "BTC cancel ahead of the IOC on the OMS order stream", child_processes)
            print("Both symbols drained before liquidation and the user's order margin was released")
            return

        if liquidator_case:
            # The sole decision service starts after the opposing bid is resting.
            auth = {"Authorization": f"Bearer {token(secret, 6)}", "Content-Type": "application/json"}
            bid = Request(f"http://127.0.0.1:{gateway7}/api/pri/v1/orders", headers=auth, data=json.dumps({
                "symbol": "BTC_USDT", "side": "buy", "margin_mode": "cross", "order_type": "gtc", "price": "101",
                "quantity": "0.25" if partial_liquidation else "1", "client_order_id": "liq-bid",
            }).encode())
            with urlopen(bid, timeout=5) as response:
                bid_id = int(json.load(response)["order_id"])
            wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={bid_id}") == "2",
                     "resting liquidation counterparty", child_processes)
            assert sql("SELECT count(*) FROM orders WHERE user_id=5") == "0"
            if partial_liquidation:
                start("liquidator-shadow", binaries / "liquidator", LIQUIDATOR_COMMAND_CHANNEL=None)
            start("liquidator", binaries / "liquidator")
            if partial_liquidation:
                wait_for(lambda: any("user=5 " in line and "ioc_remainder=Some(" in line
                                     and "qty_lots: 250000" in line
                                     for line in (output / "liquidator-shadow.log").read_text().splitlines()),
                         "partial IOC remainder received by liquidator", child_processes)
                wait_for(lambda: sql("SELECT qty_lots FROM positions WHERE user_id=5") == "750000",
                         "remaining bankruptcy position persisted", child_processes)
                print("Half-position tranche filled 250000 lots and reported its 250000 unfilled lots")
                return
            wait_for(lambda: sql("SELECT count(*) FROM positions WHERE user_id IN (5,6)") == "0",
                     "both liquidation positions flat", child_processes)
            wait_for(lambda: sql("SELECT balance_atoms FROM insurance_fund WHERE id=1") == "-100000000",
                     "insurance payout posted", child_processes)
            assert sql("SELECT cash_atoms FROM risk_accounts WHERE user_id=5") == ("49200000000" if isolated_case else "0")
            assert sql("SELECT cash_atoms FROM risk_accounts WHERE user_id=6") == "100900000000"
            assert sql("SELECT count(*) FROM fills WHERE user_id IN (5,6)") == "2"
            print("liquidator triggered the IOC, both owners settled, insurance paid 1 USDT")
            return

        if lifecycle:
            scripts = Path(__file__).resolve().parent
            run = [sys.executable]
            if lifecycle == "spot":
                run.append(str(scripts / "m1_spot_baseline.py"))
            else:
                run.append(str(scripts / "m1_margin_lifecycle.py"))
                if lifecycle == "multi-fill":
                    run.append("--multi-fill")
                elif lifecycle in ("resting", "partial"):
                    run.extend(["--cancel-scenario", lifecycle])
            path = output / f"{lifecycle}.log"
            with path.open("w") as log:
                result = subprocess.run(
                    run, stdout=log, stderr=subprocess.STDOUT, timeout=120, env=dict(
                        env, M1_DESK_PORT=str(gateway7), M1_SPLIT="0" if legacy else "1", M1_BUYER_EMAIL="oms-5@test.invalid",
                        M1_SELLER_EMAIL="oms-6@test.invalid", M1_TEST_PASSWORD=password,
                        M1_PSQL_COMMAND=json.dumps(["docker", "exec", "-i", container, "psql",
                                                   "-U", "oms", "-d", "matching"]),
                    ),
                )
            for line in path.read_text().splitlines():
                if '"passed": false' in line or '"event": "result"' in line or "Error:" in line:
                    print(line)
            print(f"{'legacy' if legacy else 'split'} {lifecycle}: exit {result.returncode}")
            result.check_returncode()
            return

        for port in (gateway7, gateway8):
            for uid in (5, 6):
                req = Request(f"http://127.0.0.1:{port}/api/pri/v1/balances",
                              headers={"Authorization": f"Bearer {token(secret, uid)}"})
                with urlopen(req, timeout=3) as response:
                    balances = json.load(response)
                usdt = next(account for account in balances if account["asset"] == "USDT")
                assert float(usdt["balance_str"]) == 10_000, balances

        # Fund each trading account through the gateway, which forwards the
        # transfer to the owning OMS shard's management port over HTTP.
        transfer_atoms = 5_000 * 100_000_000
        for uid, port in ((5, gateway7), (6, gateway8)):
            auth = {"Authorization": f"Bearer {token(secret, uid)}", "Content-Type": "application/json"}
            req = Request(f"http://127.0.0.1:{port}/api/pri/v1/transfers", headers=auth, data=json.dumps({
                "direction": "to_trading", "amount": str(transfer_atoms // 100_000_000),
                "client_transfer_id": f"smoke-{uid}",
                "user_id": 11 - uid,  # the other user; ignored, the token decides
            }).encode())
            with urlopen(req, timeout=10) as response:
                transfer = json.load(response)
            # The reply comes from the PG row, which turns done only once
            # pg-writer has stored the frame; pending is the usual answer.
            assert transfer["status"] in ("pending", "done"), transfer
            deadline = time.monotonic() + 10
            while True:
                with urlopen(Request(f"http://127.0.0.1:{port}/api/pri/v1/transfers", headers=auth),
                             timeout=5) as response:
                    listed = json.load(response)["transfers"]
                row = next((row for row in listed if row["client_transfer_id"] == f"smoke-{uid}"), None)
                if row is not None and row["status"] == "done":
                    break
                assert row is None or row["status"] == "pending", listed
                if time.monotonic() > deadline:
                    raise AssertionError(f"transfer smoke-{uid} not done after 10 s: {listed}")
                time.sleep(0.1)
            assert [row["transfer_id"] for row in listed] == [transfer["transfer_id"]], listed
            with urlopen(Request(f"http://127.0.0.1:{port}/api/pri/v1/trading-account", headers=auth), timeout=5) as response:
                account = json.load(response)
            assert Decimal(account["equity"]) * 100_000_000 >= transfer_atoms, account
        print("Both users funded their trading accounts through the gateway", flush=True)

        if multi:
            start("liquidator", binaries / "liquidator")
            def restart_owner(shard):
                name = f"oms-{shard}"
                proc = dict(child_processes)[name]
                proc.kill()
                proc.wait(timeout=5)
                child_processes.remove((name, proc))
                label = f"{name}-restarted"
                start(label, binaries / "oms", OMS_SHARD_ID=str(shard),
                      OMS_ADMIN_PORT=str((admin0, admin1)[shard]),
                      MGMT_ADDR=f"127.0.0.1:{(mgmt0, mgmt1)[shard]}")
                wait_for(lambda: "OMS ready on Aeron" in (output / f"{label}.log").read_text(),
                         "restarted owner", child_processes)
                wait_for(lambda: mark_applied((mgmt0, mgmt1)[shard], initial_mark),
                         "marks after owner restart", child_processes)

            import multi_gateway_scenario
            asyncio.run(multi_gateway_scenario.run(dict(gateways), {u: token(secret, u) for u in (5, 6)},
                                                   output, child_processes, sql, wait_for, restart_owner))
            return
        if matcher_restart or owner_restart:
            def order_request(method, path, body=None):
                headers = {"Authorization": f"Bearer {token(secret, 5)}",
                           "Content-Type": "application/json"}
                req = Request(f"http://127.0.0.1:{gateway7}{path}",
                              data=json.dumps(body).encode() if body is not None else None,
                              headers=headers, method=method)
                with urlopen(req, timeout=5) as response:
                    return json.load(response)

            order = order_request("POST", "/api/pri/v1/orders", dict(
                symbol="BTC_USDT", side="buy", margin_mode="cross", order_type="gtc",
                price="100", quantity="2", client_order_id="restart-11",
            ))
            order_id = int(order["order_id"])
            if matcher_restart:
                journal = output / "executions" / "BTC_USDT.log"
                assert journal.is_file(), "matcher did not commit its execution to the local journal"
            wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={order_id}") == "2",
                     "resting order in PostgreSQL", child_processes)
            wait_for(lambda: int(sql(
                "SELECT order_margin_atoms FROM risk_accounts WHERE user_id=5"
            ) or 0) > 0, "persisted order margin", child_processes)
            assert sql("SELECT frozen_atoms FROM accounts WHERE user_id=5 AND asset='USDT'") == "0"
            # Customer order reads: query parameters only, names and decimal strings.
            rows = order_request("GET", f"/api/pri/v1/orders?order_id={order_id}")
            assert [(r["order_id"], r["status"], r["side"], r["price"], r["quantity"]) for r in rows] == [
                (str(order_id), "open", "buy", "100", "2")], rows
            assert "user_id" not in rows[0], rows
            # Malformed targets, an order_id with a symbol and any body are
            # refused; none of them may fall through to cancel-all.
            for bad, body in (("?order_id=abc", None), ("?order_id=0", None),
                              (f"?order_id={order_id}&symbol=BTC_USDT", None),
                              ("", {"order_id": str(order_id)})):
                try:
                    order_request("DELETE", f"/api/pri/v1/orders{bad}", body)
                    raise AssertionError(f"DELETE /api/pri/v1/orders{bad} body={body} was accepted")
                except HTTPError as error:
                    assert error.code == 400, error.code
                    assert "error" in json.load(error), bad
            assert sql(f"SELECT status FROM orders WHERE id={order_id}") == "2", "a refused cancel canceled"
            if matcher_restart:
                name = "engine"
                new_name = "engine-replay"
                target = binaries / "exchange-engine"
                expected_ready = "local execution replay complete"
                overrides = {}
            else:
                name = "oms-1"
                new_name = "oms-replay"
                target = binaries / "oms"
                expected_ready = "OMS ready on Aeron"
                overrides = {"OMS_SHARD_ID": "1"}
                probe = subprocess.run(
                    [str(target)], cwd=output, env={key: val for key, val in dict(env, **overrides).items() if val is not None},
                    capture_output=True, text=True, timeout=5,
                )
                assert probe.returncode != 0 and "already has an owner" in probe.stderr, probe.stderr
            _, process = next(child for child in child_processes if child[0] == name)
            process.kill()
            process.wait(timeout=5)
            child_processes.remove((name, process))
            start(new_name, target, **overrides)
            wait_for(
                lambda: expected_ready in (output / f"{new_name}.log").read_text(),
                f"{name} replay", child_processes,
            )
            reply = order_request("DELETE", f"/api/pri/v1/orders?order_id={order_id}")
            assert reply == {"order_id": str(order_id), "status": "cancel_submitted"}, reply
            wait_for(lambda: sql(f"SELECT status FROM orders WHERE id={order_id}") == "5",
                     "cancel after matcher restart", child_processes)
            assert sql(f"SELECT count(*) FROM matching_events WHERE order_id={order_id}") == "2"
            assert sql(f"SELECT COUNT(*) FROM matching_events WHERE order_id={order_id} AND response_stream_id <> 201") == "0"
            wait_for(lambda: sql("SELECT order_margin_atoms FROM risk_accounts WHERE user_id=5") == "0",
                     "recovered order margin released", child_processes)
            assert sql("SELECT frozen_atoms FROM accounts WHERE user_id=5 AND asset='USDT'") == "0"
            print(f"{name} restart restored the active order and released collateral through OMS shard 1")
            return

        if live_funding:
            def call(path, data, uid=None):
                headers = {"Content-Type": "application/json"}
                if uid is not None:
                    headers["Authorization"] = f"Bearer {token(secret, uid)}"
                req = Request(f"http://127.0.0.1:{gateway7}{path}",
                              data=json.dumps(data).encode(), headers=headers)
                with urlopen(req, timeout=5) as response:
                    return json.load(response)

            call("/api/pri/v1/orders", dict(symbol="BTC_USDT", side="buy", margin_mode="cross", order_type="gtc",
                                     price="100", quantity="2", client_order_id="fund-buy"), 5)
            call("/api/pri/v1/orders", dict(symbol="BTC_USDT", side="sell", margin_mode="cross", order_type="gtc",
                                     price="100", quantity="2", client_order_id="fund-sell"), 6)
            wait_for(lambda: sql("SELECT count(*) FROM positions WHERE user_id IN (5,6)") == "2",
                     "two persisted positions", child_processes)
            call("/internal/v1/debug/mark-price", {"symbol": "BTC_USDT", "price": 100})
            wait_for(lambda: sql("""
                SELECT count(*) > 0 FROM funding_history_readable
                WHERE symbol='BTC_USDT' AND long_paid_atoms > 0 AND short_received_atoms > 0
            """) == "t", "nonzero funding on both OMS shards", child_processes)
            assert sql("""
                SELECT count(*) FROM (
                    SELECT settled_at FROM funding_history_readable WHERE symbol='BTC_USDT'
                    GROUP BY settled_at HAVING count(*) > 1
                ) duplicate_boundaries
            """) == "0"
            assert sql("""
                SELECT count(*) FROM funding_history_readable WHERE symbol='BTC_USDT'
                AND long_paid_atoms <> short_received_atoms + fund_residue_atoms
            """) == "0"
            print("cross-shard funding posted one conserved settlement per symbol boundary")
            return

        if os.environ.get("OMS_SMOKE_PARTIAL_FRAME_TEST") == "1":
            asyncio.run(check_partial_ws_frame(gateway7, gateway8, token(secret, 5)))
            wait_for(lambda: sql("SELECT count(*) FROM matching_events") == "1",
                     "one order during partial-frame regression", child_processes)
            print("WebSocket reader retained the partial frame across an order update")
            return

        if os.environ.get("OMS_SMOKE_SESSION_TEST") == "1":
            subprocess.run(
                ["cargo", "test", "--offline", "--test", "oms_lifecycle",
                 "--", "--ignored", "--nocapture"], check=True, env=dict(
                    env, OMS_TEST_GATEWAY_PORTS=json.dumps([gateway7, gateway8]),
                    OMS_TEST_SESSION_TOKEN=token(secret, 5),
                    OMS_TEST_OTHER_TOKEN=token(secret, 6),
                ),
            )
            wait_for(lambda: sql("SELECT count(*) FROM matching_events") == "2",
                     "one order and cancellation", child_processes)
            wait_for(lambda: sql("SELECT order_margin_atoms FROM risk_accounts WHERE user_id=5") == "0",
                     "order margin released", child_processes)
            assert sql("SELECT frozen_atoms FROM accounts WHERE user_id=5 AND asset='USDT'") == "0"
            return

        ws = binaries / "examples" / "ws_ack_latency"
        if os.environ.get("WS_PROBE_TRADES") == "1":
            warm = int(env.get("WS_PROBE_WARMUP", "500"))
            count = int(env.get("WS_PROBE_SAMPLES", "10000"))
            total = warm + count
            assert total % 2 == 0, "use an even total to finish flat"
            subprocess.run([str(ws)], check=True, env=dict(
                env, WS_PROBE_PORT=str(gateway7), WS_PROBE_PORTS=json.dumps([gateway7, gateway8]),
                WS_PROBE_TOKENS=json.dumps([token(secret, uid) for uid in (5, 6)]),
                WS_PROBE_WARMUP=str(warm), WS_PROBE_SAMPLES=str(count),
            ))
            wait_for(lambda: sql(f"""
                SELECT (SELECT count(*) FROM orders WHERE status = 4) = {2*total}
                   AND (SELECT count(*) FROM trades) = {total}
                   AND (SELECT count(*) FROM fills) = {2*total}
                   AND NOT EXISTS (SELECT 1 FROM positions WHERE user_id IN (5,6))
                   AND (SELECT count(*) FROM risk_accounts WHERE user_id IN (5,6)
                       AND used_margin_atoms = 0 AND order_margin_atoms = 0) = 2
            """) == "t", "filled orders, trades, both legs and released margins", child_processes)
            # Tiered tables: every finished order moved to the recent tier, none left active.
            assert sql(f"""
                SELECT (SELECT count(*) FROM orders_recent WHERE status = 4) = {2*total}
                   AND NOT EXISTS (SELECT 1 FROM orders_active WHERE status IN (4, 5, 6))
            """) == "t", "finished orders moved from the active tier to the recent tier"
            assert sql(f"""
                SELECT count(*) = {total} FROM trades t
                JOIN fills b ON b.instrument_id=t.instrument_id AND b.trade_id=t.trade_id AND b.order_id=t.buy_order_id
                JOIN fills s ON s.instrument_id=t.instrument_id AND s.trade_id=t.trade_id AND s.order_id=t.sell_order_id
                WHERE b.user_id <> s.user_id AND b.quantity_atoms=t.quantity_atoms AND s.quantity_atoms=t.quantity_atoms
                      AND b.price_atoms=t.price_atoms AND s.price_atoms=t.price_atoms
            """) == "t"
            assert sql(f"""
                SELECT count(*) = 2 FROM risk_accounts a WHERE user_id IN (5,6)
                  AND cash_atoms = {transfer_atoms} + (SELECT sum(realized_pnl_atoms - fee_atoms)
                      FROM fills f WHERE f.user_id=a.user_id)
            """) == "t"
            print(f"verified {total} trades, {total*2} filled orders, both legs, cash and flat positions")
            return

        for round_number, ports in enumerate(((gateway7, gateway8), (gateway8, gateway7)), 1):
            log = output / f"probe-{round_number}.log"
            with log.open("w") as file:
                result = subprocess.run(
                    [str(ws)], env=dict(
                        env, WS_PROBE_PORT=str(ports[0]), WS_PROBE_PORTS=json.dumps(ports),
                        WS_PROBE_TOKENS=json.dumps([token(secret, uid) for uid in (5, 6)]),
                        WS_PROBE_WARMUP="4", WS_PROBE_SAMPLES="8",
                        WS_PROBE_NONCE_OFFSET=str((round_number - 1) * 1000),
                    ), stdout=file, stderr=subprocess.STDOUT, timeout=30,
                )
            print(log.read_text(), end="")
            result.check_returncode()
        wait_for(lambda: sql("SELECT count(*) FROM matching_events") == "48",
                 "persisted matching events", child_processes)
        assert sql("""
            SELECT count(*) FROM matching_events
            WHERE response_stream_id <> 200 + (participant_id % 2)
        """) == "0"
        assert sql("SELECT count(*) FROM orders WHERE status = 5") == "24"
        wait_for(lambda: sql(
            "SELECT COALESCE(sum(order_margin_atoms), 0) FROM risk_accounts WHERE user_id IN (5, 6)"
        ) == "0", "order margin released", child_processes)
        assert sql("SELECT COALESCE(sum(frozen_atoms), 0) FROM accounts WHERE user_id IN (5, 6)") == "0"
        print("24 orders canceled, 48 matching events correctly routed, no order margin or frozen balance left")
    finally:
        for _, process in reversed(child_processes):
            if process.poll() is None:
                process.terminate()
        for _, process in reversed(child_processes):
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        catalog_stack.close()
        subprocess.run(["docker", "stop", container], stdout=subprocess.DEVNULL, check=False)


if __name__ == "__main__":
    main()
