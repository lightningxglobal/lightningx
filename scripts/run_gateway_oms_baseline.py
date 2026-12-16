#!/usr/bin/env python3
"""Reproduce paired desk-server and Gateway/OMS runs on the local Mac."""

from decimal import Decimal
import argparse
from contextlib import ExitStack
import asyncio
import errno
from dataclasses import asdict, dataclass, replace
import json
import os
from pathlib import Path
import platform
import re
import resource
import socket
import secrets
import subprocess as sp
import tempfile
import time
from urllib.request import Request, urlopen
from catalog_fixture import isolated_env

from run_gateway_oms_smoke import free_ports, prepare_catalog, start_trading_catalog, token, wait_for


@dataclass(frozen=True)
class Case:
    name: str
    shards: int
    sockets: int
    interval: int
    samples: int
    spin: bool = True
    client_workers: int = 1
    gateways: int | None = None
    idle: int = 0


def cases():
    for count in (1, 2, 4, 8):
        yield Case(f"closed-{count}-spin", 1, count, 0, 10_000)
    for count in (8, 4, 2, 1):
        yield Case(f"closed-{count}-reverse", 1, count, 0, 10_000)
    yield Case("closed-1-spin-20k", 1, 1, 0, 20_000)
    yield Case("closed-1-backoff", 1, 1, 0, 20_000, False)
    for delay in (100, 75, 50):
        for count in (1, 2, 4, 8, 12, 16, 32, 64):
            yield Case(f"w0-{delay}-{count}", 1, count, delay, 20_000)
    for delay in (75, 50):
        for spin in (True, False):
            yield Case(f"w0-12-{delay}-{'spin' if spin else 'backoff'}", 1, 12, delay, 144_000, spin, 4)
    for idle in (0, 1000, 5000, 10000, 15000):
        yield Case(f"online-{idle}-140", 1, 24, 140, 250_000, True, 4, idle=idle)
    for idle, delay in ((20_000, 140), (20_000, 170), (20_000, 185), (30_000, 140)):
        yield Case(f"online-{idle}-{delay}", 1, 32, delay, 600_000, True, 4, idle=idle)
    for shards in (2, 4):
        for delay in (0, 100, 75, 50, 20, 10, 5, 1):
            yield Case(f"direct-{shards}-{delay}", shards, shards, delay,
                       20_000 if delay >= 50 or delay == 0 else 60_000, True, 2)
        for idle in (30_000, 60_000, 80_000):
            yield Case(f"direct-{shards}-online-{idle}", shards, shards, 20, 60_000,
                       True, 2, idle=idle)
    for shards, count, delay, samples, workers in (
        (4, 24, 54, 144_000, 4), (4, 24, 54, 480_000, 4), (6, 24, 60, 480_000, 4),
        (6, 36, 54, 144_000, 4), (8, 48, 54, 144_000, 4), (8, 8, 35, 120_000, 4),
        (8, 96, 52, 192_000, 4), (8, 96, 52, 480_000, 8),
    ):
        yield Case(f"high-{shards}-{count}-{delay}-{samples}", shards, count, delay,
                   samples, False, workers)
    for gateways in (1, 2, 4, 8):
        yield Case(f"gateway-scale-{gateways}", 2, 24, 140, 250_000, False, 4, gateways)
    for shards in (2, 4):
        yield Case(f"diagnose-{shards}-closed-spin", shards, shards, 0, 20_000, True, 2)
        yield Case(f"diagnose-{shards}-closed-backoff", shards, shards, 0, 20_000, False, 2)
        yield Case(f"diagnose-{shards}-w0-500", shards, 24, 500, 60_000, False, 4)
    yield Case("pipeline-2-closed", 2, 2, 0, 20_000, True, 2)
    for delay in (500, 140, 75):
        yield Case(f"pipeline-2-w0-{delay}", 2, 24, delay, 60_000, True, 4)
    for shards, count, delay in ((6, 24, 200), (8, 48, 800), (8, 48, 400)):
        yield Case(f"matched-{shards}-{count}-{delay}", shards, count, delay, 144_000, False, 4)


def fund_trading_account(port, jwt, client_transfer_id, amount_atoms, prefix):
    """Move USDT from the wallet into the trading account through the client
    port and wait until the transfer row is done."""
    auth = {"Authorization": f"Bearer {jwt}", "Content-Type": "application/json"}
    req = Request(f"http://127.0.0.1:{port}{prefix}/transfers", headers=auth, data=json.dumps({
        "direction": "to_trading", "amount": format(Decimal(amount_atoms).scaleb(-8), "f"),
        "client_transfer_id": client_transfer_id,
    }).encode())
    with urlopen(req, timeout=10) as response:
        transfer = json.load(response)
    # pending is the usual answer; the row turns done once pg-writer stores it.
    assert transfer["status"] in ("pending", "done"), transfer
    deadline = time.monotonic() + 10
    while True:
        with urlopen(Request(f"http://127.0.0.1:{port}{prefix}/transfers", headers=auth),
                     timeout=5) as response:
            listed = json.load(response)["transfers"]
        row = next((row for row in listed if row["client_transfer_id"] == client_transfer_id), None)
        if row is not None and row["status"] == "done":
            return
        assert row is None or row["status"] == "pending", listed
        if time.monotonic() > deadline:
            raise AssertionError(f"transfer {client_transfer_id} not done after 10 s: {listed}")
        time.sleep(0.1)


def pairs(path):
    with path.open() as data:
        for line in data:
            nonce, order = line.rstrip().split("|")
            yield int(nonce), int(order)


def summarize(output, case):
    result = {}
    quantiles = {}
    for line in output.splitlines():
        fields = dict(re.findall(r"([a-z0-9_.]+)=([0-9.]+)", line))
        name = line.split(" ", 1)[0]
        if name in ("send_to_ack", "send_to_first_order_update", "send_to_cancelled", "place_cancel_cycle"):
            quantiles[name] = {f: float(fields[f]) for f in ("p50", "p90", "p99", "p99.9")}
            quantiles[name]["samples"] = int(fields["n"])
        else:
            result.update(fields)
    if case.interval:
        complete = all(int(result.get(key, "-1")) == case.samples for key in ("sent", "ack", "open", "paired"))
        complete &= all(int(result.get(key, "-1")) == 0 for key in ("rejected", "orphan_open", "lane_errors", "bad_timestamps"))
    else:
        complete = int(result.get("measured_place_cancel_cycles", "-1")) == case.samples
    for name in ("send_to_ack", "send_to_first_order_update"):
        complete &= quantiles.get(name, {}).get("samples") == case.samples
    return {
        "send_per_second": float(result.get("place_per_s", "0")),
        "open_per_second": float(result.get("open_completed_per_s", "0")) if case.interval else None,
        "commands_per_second": 2 * float(result.get("place_per_s", "0")) if not case.interval else None,
        "quantiles_us": quantiles,
        "wire": result,
        "complete": complete,
    }


async def run_with_idle(probe, env, sensors, log, client_timeout, scenario=None):
    async def measure():
        proc = await asyncio.create_subprocess_exec(str(probe), stdout=log, stderr=sp.STDOUT, env=env)
        try:
            if scenario:
                await scenario.pin_probe(proc.pid)
            return await asyncio.wait_for(proc.wait(), timeout=client_timeout)
        except (Exception, asyncio.CancelledError):
            if proc.returncode is None:
                proc.kill()
            await proc.wait()
            raise

    if not sensors:
        return await measure(), 0
    import websockets

    sockets = []
    opening = asyncio.Semaphore(96)
    sources = tuple(env.get("OMS_BENCH_SOURCE_ADDRESSES", "127.0.0.1").split(","))
    source_ports = {source: iter(range(12000, 58000)) for source in sources}

    async def open_connection(index, port):
        tcp = socket.socket()
        try:
            tcp.setblocking(False)
            if len(sensors) >= 15_000:
                tcp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                source = sources[index % len(sources)]
                for local_port in source_ports[source]:
                    if source == "127.0.0.1" and local_port == port:
                        continue
                    try:
                        tcp.bind((source, local_port))
                    except OSError as error:
                        if error.errno != errno.EADDRINUSE:
                            raise
                    else:
                        break
                else:
                    raise RuntimeError("local WebSocket source port range exhausted")
            await asyncio.wait_for(asyncio.get_running_loop().sock_connect(tcp, ("127.0.0.1", port)), 8)
            return await websockets.connect(f"ws://127.0.0.1:{port}{env['WS_PROBE_PATH']}", sock=tcp, ping_interval=None,
                                            compression=None, max_queue=1, open_timeout=8)
        except BaseException:
            tcp.close()
            raise

    async def connect(index, port, key):
        async with opening:
            for attempt in range(3):
                try:
                    conn = await open_connection(index, port)
                except ConnectionResetError:
                    if attempt == 2:
                        raise
                    await asyncio.sleep(.02 * (attempt + 1))
                else:
                    break
            sockets.append(conn)
            await conn.send(json.dumps({"type": "auth", "token": key}))
            response = await asyncio.wait_for(conn.recv(), timeout=8)
            if not isinstance(response, bytes) or response[:1] != bytes((1,)):
                raise RuntimeError("idle session did not authenticate")

    async def ping(conn):
        async with opening:
            pong = await conn.ping()
            await asyncio.wait_for(pong, timeout=8)
            return 1

    try:
        if len(sensors) > 46_000 * len(sources):
            raise RuntimeError("configure the existing secondary Mac source address in OMS_BENCH_SOURCE_ADDRESSES")
        for start in range(0, len(sensors), 1024):
            await asyncio.gather(*(connect(index, port, key)
                                   for index, (port, key) in enumerate(sensors[start:start+1024], start)))
        code = await measure()
        alive = 0
        for start in range(0, len(sockets), 1024):
            results = await asyncio.gather(*(ping(s) for s in sockets[start:start+1024]),
                                           return_exceptions=True)
            alive += sum(value for value in results if isinstance(value, int))
        return code, alive
    finally:
        for start in range(0, len(sockets), 1024):
            await asyncio.gather(*(s.close() for s in sockets[start:start+1024]), return_exceptions=True)


def run_case(case, layout, args, directory, aeron_dir, *, scenario=None):
    gateways = case.gateways or case.shards
    ports = free_ports(1 + max(gateways, case.shards) + case.shards + 3)
    pg_port, client_ports = ports[0], ports[1:1 + max(gateways, case.shards)]
    mgmt_ports = ports[1 + max(gateways, case.shards):-3]
    data_port, feed_port, grpc_port = ports[-3:]
    secret, password = secrets.token_hex(32), secrets.token_hex(20)
    db = f"oms-bench-{secrets.token_hex(5)}"
    catalog_stack = ExitStack()
    children = []
    spin = "true" if case.spin else "false"
    env = dict(isolated_env(),
        DATABASE_URL=f"postgres://bench:{password}@127.0.0.1:{pg_port}/matching",
        EXCHANGE_JWT_SECRET=secret, SYMBOLS="BTC_USDT", ORDER_UPDATE_STREAM_COUNT=str(case.shards),
        OMS_SHARD_COUNT=str(case.shards), OMS_GATEWAY_IDS=",".join(map(str, range(gateways))),
        AERON_DIR=str(aeron_dir), AERON_TRANSPORT="ipc", AERON_THREADING_MODE="SHARED",
        AERON_COUNTERS_BUFFER_LENGTH="1m",
        AERON_DIR_DELETE_ON_START="false", AERON_DIR_DELETE_ON_SHUTDOWN="false",
        AERON_SHARED_IDLE_STRATEGY="spin" if case.spin else "backoff",
        AERON_IPC_TERM_BUFFER_LENGTH=args.ipc_term_length, OMS_IPC_TERM_LENGTH="8m", ENGINE_IDLE_SPINS="0",
        DESK_SPIN=spin, GATEWAY_AERON_SPIN=spin, OMS_AERON_SPIN=spin,
        DESK_TCP_NODELAY="true", GATEWAY_TCP_NODELAY="true", WS_PROBE_TCP_NODELAY="true",
        TOKIO_WORKER_THREADS="2", TOKIO_EVENT_INTERVAL="7", WS_WRITE_BATCH="1",
        WS_INLINE_ORDER_SUBMITTED="1", WS_PERSONAL_QUEUE_CAP="4096",
        REDIS_URL="", PG_WRITER_QUEUE="4194304", PG_RECONCILE_SECS="0",
        OMS_MGMT_TOKEN=secrets.token_hex(32),
        RUST_LOG=os.environ.get("OMS_BENCH_RUST_LOG",
                                "warn,lightning_exchange::gateway=info,lightning_exchange::oms=info"),
    )
    # OMS_BENCH_MARKS=feed: OMS with a risk-feed, no liquidator (eager valuation); =liquidator: feed plus the
    # liquidator process (lazy valuation). OMS_BENCH_HOLDERS=N seeds N extra accounts holding a position.
    marks_mode = os.environ.get("OMS_BENCH_MARKS", "")
    holders = int(os.environ.get("OMS_BENCH_HOLDERS", "0"))
    # =seed: only the holder rows, no feed, no liquidator, no mark moves (isolates the cost of the data size).
    seed_only = marks_mode == "seed"
    if seed_only:
        marks_mode = ""
    feed_file = directory / "marks.json"
    if marks_mode:
        env.update(RISK_FEED_GRPC_ADDR=f"127.0.0.1:{feed_port}", RISK_FEED_GRPC_URL=f"http://127.0.0.1:{feed_port}",
                   RISK_FEED_TEST_MARKS_FILE=str(feed_file), MARK_STALE_MS="3600000")
    if marks_mode == "liquidator":
        env.update(LIQUIDATOR_DB_URL=env["DATABASE_URL"], LIQUIDATOR_COMMAND_CHANNEL="aeron:ipc",
                   LIQUIDATOR_OWNER_EPOCH="1", LIQUIDATOR_EPOCH="1")
    if case.name.startswith("pipeline-"):
        env["OMS_WORKER_COUNT"] = "1"
    # All measured runs use the same asynchronous acceptance boundary.
    env.pop("EXCHANGE_ARCHIVE_CONTROL", None)
    env.pop("MATCHER_EXECUTION_DIR", None)
    env.pop("WS_PROBE_PAIR_FILE", None)
    if case.interval:
        env["WS_PROBE_INTERVAL_US"] = str(case.interval)
        env["WS_PROBE_PAIR_FILE"] = str(directory / "pairs.tsv")
    else:
        env.pop("WS_PROBE_INTERVAL_US", None)

    def start(name, executable=None, argv=(), **kwargs):
        with (directory / f"{name}.log").open("w") as log:
            command = [str(executable or args.bin_dir / name), *argv]
            pin = os.environ.get("OMS_BENCH_FEED_CPU")
            if pin and name in ("risk-feed", "liquidator"):
                command = ["taskset", "-c", pin] + command
            child_env = dict(env, **kwargs)
            if scenario:
                scenario.configure(name, child_env)
            process = sp.Popen(command, cwd=directory,
                               env=child_env, stdout=log, stderr=sp.STDOUT)
        children.append((name, process))

    def sql(query, copy_input=None):
        run = sp.run(["docker", "exec", "-i", db, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
                      "-U", "bench", "-d", "matching", "-c", query], input=copy_input,
                     text=True, capture_output=True, check=True)
        return run.stdout.strip()

    def ready(port):
        import socket
        with socket.create_connection(("127.0.0.1", port), .2):
            return True

    sp.run(["docker", "run", "--rm", "-d", "--pull", "never", "--name", db,
            "-p", f"127.0.0.1:{pg_port}:5432", "-e", "POSTGRES_USER=bench", "-e", "POSTGRES_DB=matching",
            "-e", f"POSTGRES_PASSWORD={password}", "--shm-size", "512m",
            "--tmpfs", "/var/lib/postgresql/data:rw,size=4g", "postgres:16"],
           check=True, stdout=sp.DEVNULL)
    warm = 10_000
    first_uid = 1000
    trade_uids = range(first_uid, first_uid + case.sockets)
    available = 100_000_000_000_000
    try:
        wait_for(lambda: sql("SELECT 1") == "1", "PG ready", children)
        start("aeronmd", args.aeronmd)
        wait_for(lambda: (aeron_dir / "cnc.dat").exists(), "Aeron ready", children)
        # OMS_BENCH_BEACON=<beacon binary>: per-order path tracing (13 checkpoints, gateway to gateway).
        # Segment percentiles and max per window land in beacon.log (window = OMS_BENCH_BEACON_FLUSH_SECS).
        if os.environ.get("OMS_BENCH_BEACON"):
            beacon = Path(os.environ["OMS_BENCH_BEACON"]).resolve()
            template = Path(os.environ.get("OMS_BENCH_BEACON_CONFIG", beacon.parents[2] / "config/config.yaml"))
            config = template.read_text()
            for pattern, value in (
                (r'(?m)^(\s*media_driver_dir:).*$', f'\\1 "{aeron_dir}"'),
                (r'(?m)^(\s*flush_interval_secs:).*$', f'\\1 {os.environ.get("OMS_BENCH_BEACON_FLUSH_SECS", "1")}'),
                (r'(?m)^(\s*bind_address:).*$', f'\\1 "127.0.0.1:{free_ports(1)[0]}"'),
                (r'(?m)^(\s*level:).*$', '\\1 "info"'),
                (r'(?m)^(\s*format:).*$', '\\1 "text"'),
            ):
                config = re.sub(pattern, value, config)
            (directory / "beacon.yaml").write_text(config)
            env["TRACER_ENABLED"] = "1"
            start("beacon", beacon, ["run", "--config", str(directory / "beacon.yaml")], RUST_LOG="info,beacon=debug")
        if layout == "split" or marks_mode:
            broker_id = prepare_catalog(catalog_stack, directory, env, grpc_port)
            start("pg-writer")
        else:
            env["TEST_STATIC_TRADING_RULES"] = "1"
            start("pg-writer", TEST_WRITER_HISTORY_ONLY="1")
        wait_for(lambda: sql("SELECT to_regclass('public.matching_events') IS NOT NULL") == "t",
                 "PG schema", children)
        sql(f"""
            INSERT INTO users (id, email, password_hash)
            SELECT id, 'oms-' || id || '@test.invalid', 'bench'
              FROM generate_series({first_uid}, {first_uid + case.sockets + case.idle - 1}) id;
            INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
            SELECT id, 'USDT', {available}, 0 FROM users WHERE id >= {first_uid};
        """)
        mark_history = []

        def publish_mark(ticks):
            # BTC_USDT: one tick = 1_000_000 price atoms (SymbolRules)
            mark_history.append({"symbol": "BTC_USDT", "price_atoms": ticks * 1_000_000,
                                 "as_of_unix_ms": time.time_ns() // 1_000_000})
            writing = feed_file.with_suffix(".new")
            writing.write_text(json.dumps(mark_history))
            writing.replace(feed_file)

        # The OMS names instruments by id in its persist frames, so every run needs one.
        wait_for(lambda: sql("SELECT EXISTS (SELECT 1 FROM _schema_migrations WHERE version='057_instrument_id_batch1')") == "t",
                 "instrument migration", children)
        sql("INSERT INTO symbols(symbol, base_asset, quote_asset, active, instrument_id) "
            "VALUES ('BTC_USDT','BTC','USDT',TRUE,1) "
            "ON CONFLICT (symbol) DO UPDATE SET active=TRUE")
        if marks_mode or seed_only:
            if holders:
                # Every holder owns a healthy long: 0.1 BTC at 10000 ticks (100.00), margin 10x, cash 1000 USDT.
                # The bench's own trading users hold one too, so every order of the run passes admission.
                first_holder = 10_000_000
                bench_users = "" if seed_only else f"UNION ALL SELECT generate_series({first_uid}, {first_uid + case.sockets - 1})"
                only_holders = f"WHERE user_id >= {first_holder}" if seed_only else ""
                sql(f"""
                    INSERT INTO users (id, email, password_hash)
                    SELECT id, 'holder-' || id || '@test.invalid', 'bench'
                      FROM generate_series({first_holder}, {first_holder + holders - 1}) id;
                    INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status, cash_atoms, version)
                    SELECT id, 100000000000, 100000000, 0, 'normal', 100000000000, 1
                      FROM (SELECT generate_series({first_holder}, {first_holder + holders - 1}) id
                            {bench_users}) u;
                    INSERT INTO positions (user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage, used_margin_atoms, cost_atoms)
                    SELECT user_id, instrument_id_of('BTC_USDT'), 'long', 100000, 10000, 10, 100000000, 1000000000 FROM risk_accounts {only_holders};
                """)
        if layout == "split" or marks_mode:
            start_trading_catalog(start, args.bin_dir / "lightning-data", data_port, grpc_port, children)
            wait_for(lambda: ready(data_port), "instrument catalog", children)
        if marks_mode:
            publish_mark(10000)
            start("risk-feed", args.bin_dir / "risk-feed")
            wait_for(lambda: ready(feed_port), "risk-feed", children)
        if scenario:
            scenario.setup(start, env, sql, children, ready, broker_id)
        start("exchange-engine")
        if layout == "split":
            # Start the funding broadcaster last, after every subscriber is ready.
            for shard in reversed(range(case.shards)):
                name = f"oms-{shard}"
                start(name, args.bin_dir / "oms", OMS_SHARD_ID=str(shard),
                      MGMT_ADDR=f"127.0.0.1:{mgmt_ports[shard]}")
                wait_for(lambda: "OMS ready on Aeron" in (directory / f"{name}.log").read_text(),
                         name, children)
            if marks_mode:
                # The OMS must have the feed's mark before the run, or every holder is guarded.
                def mark_fresh(port=mgmt_ports[0]):
                    request = Request(f"http://127.0.0.1:{port}/mgmt/v1/mark-prices",
                                      headers={"Authorization": f"Bearer {env['OMS_MGMT_TOKEN']}"})
                    with urlopen(request, timeout=0.5) as response:
                        return any(m["symbol"] == "BTC_USDT" and m["fresh"] for m in json.load(response)["marks"])
                wait_for(mark_fresh, "risk-feed mark on the OMS", children)
            if marks_mode == "liquidator":
                start("liquidator", args.bin_dir / "liquidator")
                # It reads every holder from the database first; measure only once that is done.
                wait_for(lambda: "liquidator loaded" in (directory / "liquidator.log").read_text(),
                         "liquidator start-up", children)
            for index in range(gateways):
                start(f"gateway-{index}", args.bin_dir / "gateway", GATEWAY_ID=str(index),
                      GATEWAY_ADDR=f"127.0.0.1:{client_ports[index]}",
                      GATEWAY_OMS_MGMT_TARGETS=",".join(f"127.0.0.1:{port}" for port in mgmt_ports))
                wait_for(lambda: ready(client_ports[index]), f"gateway {index}", children)
        else:
            for shard in range(case.shards):
                port = client_ports[shard]
                start(f"desk-{shard}", args.bin_dir / "desk-server", DESK_ID=str(shard), DESK_PORT=str(port))
                wait_for(lambda: ready(port), f"desk {shard}", children)

        def select_port(uid):
            if layout == "legacy":
                return client_ports[uid % case.shards]
            return client_ports[(uid + 1) % gateways]

        credentials = [(select_port(uid), token(secret, uid)) for uid in trade_uids]
        # Trading accounts are funded only by transfers: move each trading
        # user's whole wallet in before the probe places orders.
        for uid, (port, key) in zip(trade_uids, credentials):
            fund_trading_account(port, key, f"bench-{uid}", available, "/api" if layout == "legacy" else "/api/pri/v1")
        if scenario:
            result = scenario.funded(client_ports, credentials, children, sql)
            if result is not None:
                return result
        idle_sessions = [(select_port(uid), token(secret, uid))
                         for uid in range(first_uid+case.sockets, first_uid+case.sockets+case.idle)]
        actual_env = dict(env, WS_PROBE_PATH="/ws" if layout == "legacy" else "/api/pri/v1/ws", WS_PROBE_PORT=str(client_ports[0]), WS_PROBE_WARMUP=str(warm),
                          WS_PROBE_SAMPLES=str(case.samples), WS_PROBE_WORKERS=str(case.client_workers),
                          WS_PROBE_PORTS=json.dumps([port for port, _ in credentials]),
                          WS_PROBE_TOKENS=json.dumps([key for _, key in credentials]))
        path = directory / "client.log"
        import threading
        stop_marks = threading.Event()

        def move_marks():
            # The mark moves a few ticks every 50 ms for the whole run, as a live feed does.
            tick = 0
            while not stop_marks.wait(0.05):
                tick += 1
                publish_mark(10000 + (tick % 4))

        mover = threading.Thread(target=move_marks, daemon=True)
        if marks_mode and os.environ.get("OMS_BENCH_MARK_MOVE", "1") != "0":
            mover.start()
        with path.open("w") as log:
            code, alive = asyncio.run(run_with_idle(args.bin_dir / "examples/ws_ack_latency", actual_env, idle_sessions, log, args.client_timeout, scenario))
        stop_marks.set()
        stats = summarize(path.read_text(), case)
        stats["marks_mode"], stats["holders"] = marks_mode, holders
        for name, process in children:
            if name in ("risk-feed", "liquidator"):
                fields = Path(f"/proc/{process.pid}/stat").read_text().rsplit(")", 1)[1].split()
                stats[f"{name}_cpu_s"] = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        stats["exit_code"], stats["extra_pongs"] = code, alive
        expected_orders = warm + case.samples
        expected_events = expected_orders * (1 if case.interval else 2)
        started = time.monotonic()
        try:
            wait_for(lambda: int(sql("SELECT count(*) FROM matching_events")) >= expected_events,
                     "PG matching events", children)
        except RuntimeError as error:
            stats["pg_wait_error"] = str(error)
        status = 2 if case.interval else 5  # open / canceled
        row_counts = sql(f"""
            SELECT count(*), count(*) FILTER (WHERE status={status} AND filled_atoms=0)
              FROM orders;
            SELECT count(*), count(*) FILTER (WHERE response_stream_id<>200+mod(participant_id,{case.shards}))
              FROM matching_events;
            SELECT count(*) FROM trades;
            SELECT COALESCE(sum(frozen_atoms),0) FROM accounts;
            SELECT COALESCE(sum(order_margin_atoms),0) FROM risk_accounts;
        """).splitlines()
        # Resting orders hold margin in the trading accounts; the wallets
        # (accounts) are never frozen by orders.
        expected_order_margin = expected_orders * 100_000_000 if case.interval else 0
        stats["pg"] = {"orders": row_counts[0], "events": row_counts[1],
                       "trades": row_counts[2], "frozen_atoms": row_counts[3],
                       "order_margin_atoms": row_counts[4],
                       "seconds_to_catchup": time.monotonic()-started}
        stats["pg"]["passed"] = row_counts == [
            f"{expected_orders}|{expected_orders}", f"{expected_events}|0", "0", "0",
            str(expected_order_margin),
        ]
        if case.interval and (directory / "pairs.tsv").exists():
            # Verify each returned OPEN/ACK belongs to the exact request nonce.
            wire_rows = list(pairs(directory / "pairs.tsv"))
            stats["pg"]["pair_count"] = len(wire_rows)
            try:
                db_pairs = sql("""
                    COPY (SELECT client_order_id, id FROM orders WHERE client_order_id IS NOT NULL)
                    TO STDOUT WITH (DELIMITER '|')
                """)
                db_rows = {tuple(map(int, row.split("|"))) for row in db_pairs.splitlines()}
            except (sp.CalledProcessError, ValueError) as error:
                stats["pg"]["passed"] = False
                stats["pg"]["pair_audit_error"] = (getattr(error, "stderr", None) or str(error)).strip()
            else:
                stats["pg"]["passed"] &= len(wire_rows) == expected_orders and set(wire_rows) == db_rows
        stats["passed"] = code == 0 and stats["complete"] and stats["pg"]["passed"] and alive == case.idle
        return stats
    finally:
        for _, process in reversed(children):
            if process.poll() is None:
                process.terminate()
        for _, process in reversed(children):
            try:
                process.wait(timeout=4)
            except sp.TimeoutExpired:
                process.kill()
                process.wait()
        catalog_stack.close()
        sp.run(["docker", "stop", db], stdout=sp.DEVNULL, check=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--aeronmd", required=True, type=Path)
    parser.add_argument("--case", action="append", help="case name or prefix; omit to run all")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--all-spin", action="store_true", help="also use busy spinning in normally backoff cases")
    parser.add_argument("--resume", action="store_true", help="skip already recorded case/layout rows")
    parser.add_argument("--retry-failed", action="store_true", help="rerun failed rows when resuming")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--client-timeout", type=float, default=90, help="whole client timeout in seconds")
    parser.add_argument("--ipc-term-length", default="64m", help="Media Driver default IPC term length")
    parser.add_argument("--aeron-runtime-dir", type=Path, help="parent directory for per-case Media Driver files")
    parser.add_argument("--binary-sha", help="git SHA used for split release binaries; defaults to HEAD")
    parser.add_argument("--legacy-binary-sha", help="git SHA of a separately built legacy desk; defaults to --binary-sha")
    args = parser.parse_args()
    selected = [
        case for case in cases()
        if (any(case.name.startswith(key) for key in args.case) if args.case
            else not case.name.startswith(("diagnose-", "pipeline-")))
    ]
    if args.all_spin:
        selected = [case if case.spin else replace(case, name=f"{case.name}-all-spin", spin=True)
                    for case in selected]
    if args.list:
        for case in selected:
            print(case.name)
        return
    if platform.system() != "Darwin":
        raise SystemExit("use the Mac baseline host")
    args.bin_dir = args.bin_dir.resolve()
    args.aeronmd = args.aeronmd.resolve()
    if not selected:
        raise SystemExit("no matching scenario")
    output = args.output or Path(tempfile.mkdtemp(prefix="oms-bench-", dir="/private/tmp"))
    output = output.resolve()
    output.mkdir(exist_ok=True)
    current, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    target_limit = 120_000 if hard == resource.RLIM_INFINITY else min(120_000, hard)
    if target_limit > current:
        resource.setrlimit(resource.RLIMIT_NOFILE, (target_limit, hard))
    git = args.binary_sha or sp.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    revisions = {"legacy": args.legacy_binary_sha or git, "split": git}
    version = sp.check_output([str(args.aeronmd), "-v"], text=True, stderr=sp.STDOUT).strip()
    print(f"output={output} git={revisions} aeron={version}", flush=True)
    results_path = output / "results.jsonl"
    recorded = {}
    if args.resume and results_path.exists():
        with results_path.open() as results:
            for row in map(json.loads, results):
                if row["git"] == revisions[row["layout"]]:
                    recorded[row["case"]["name"], row["layout"]] = row
    for case in selected:
        for layout in ("legacy", "split"):
            previous = recorded.get((case.name, layout))
            if previous and (previous["passed"] or not args.retry_failed):
                continue
            name = f"{case.name}-{layout}"
            directory = output / name
            if directory.exists():
                directory = Path(tempfile.mkdtemp(prefix=f"{name}-", dir=output))
            else:
                directory.mkdir()
            aeron_root = args.aeron_runtime_dir
            if layout == "split" and (case.name, "legacy") in recorded:
                prior = recorded[case.name, "legacy"]
                aeron_root = prior.get("aeron_runtime_root")
            aeron_dir = directory / "ipc"
            if aeron_root is not None:
                aeron_dir = Path(tempfile.mkdtemp(prefix=f"{name}-", dir=aeron_root)) / "ipc"
            try:
                result = run_case(case, layout, args, directory, aeron_dir)
            except (OSError, RuntimeError, sp.SubprocessError, AssertionError) as error:
                result = {"passed": False, "error": str(error)}
            record = {
                "case": asdict(case), "layout": layout, "git": revisions[layout], "machine": platform.platform(),
                "aeron": version, "counter_buffer_requested": "1m", "logs": str(directory),
                "ipc_term_length": args.ipc_term_length,
                "aeron_dir": str(aeron_dir), "aeron_runtime_root": str(aeron_root) if aeron_root else None,
                "cnc_bytes": (aeron_dir / "cnc.dat").stat().st_size if (aeron_dir / "cnc.dat").exists() else None,
                **result,
            }
            with results_path.open("a") as report:
                print(json.dumps(record, ensure_ascii=False), file=report)
            print(f"{name} {result.get('passed')} sent={result.get('send_per_second')}", flush=True)


if __name__ == "__main__":
    main()
