"""Exercise OMS account publication and the liquidator binary on an isolated Media Driver."""
import argparse
import json
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time


def stop(process):
    if process.poll() is None:
        process.terminate()
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()


def run(driver, oms_test, liquidator, risk_feed):
    with tempfile.TemporaryDirectory(prefix="liquidator-ipc-") as tmp, ExitStack() as resources:
        root = Path(tmp)
        env = dict(os.environ, AERON_DIR=str(root / "aeron"), AERON_THREADING_MODE="SHARED",
                   AERON_TIMER_INTERVAL="100ms", AERON_CLIENT_LIVENESS_TIMEOUT="1500ms",
                   LIQUIDATOR_STATE_CHANNEL="aeron:ipc", LIQUIDATOR_OWNER_EPOCH="2", OMS_SHARD_COUNT="2")
        children = {}
        fixture = root / "marks.json"
        history = []

        class Catalog(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'[{"instrument_id":65535,"symbol":"BTC_USDT"},'
                                 b'{"instrument_id":40000,"symbol":"ETH_USDT"}]')

            def log_message(self, *_):
                pass

        catalog = resources.enter_context(HTTPServer(("127.0.0.1", 0), Catalog))
        catalog_thread = threading.Thread(target=catalog.serve_forever, kwargs={"poll_interval": 0.02})
        catalog_thread.start()
        resources.callback(catalog_thread.join)
        resources.callback(catalog.shutdown)
        env["MARK_INSTRUMENT_CATALOG_URL"] = f"http://127.0.0.1:{catalog.server_port}/api/instruments"

        def publish_marks(*updates):
            now_ms = time.time_ns() // 1_000_000
            history.extend({"symbol": symbol, "price_atoms": ticks * 1_000_000, "as_of_unix_ms": now_ms}
                           for symbol, ticks in updates)
            writing = fixture.with_suffix(".new")
            writing.write_text(json.dumps(history))
            writing.replace(fixture)

        def start(name, *args):
            log = resources.enter_context((root / name).open("w"))
            proc = subprocess.Popen(args, env=env, stdin=subprocess.PIPE, stdout=log,
                                    stderr=subprocess.STDOUT)
            resources.callback(stop, proc)
            children[name] = proc
            return proc

        def until(predicate):
            end = time.monotonic() + 10
            while not predicate():
                if any(p.poll() is not None for p in children.values()) or time.monotonic() >= end:
                    raise RuntimeError({name: (root / name).read_text()[-1500:] for name in children})
                time.sleep(0.02)

        start("driver", driver)
        until(lambda: (root / "aeron/cnc.dat").exists())
        publish_marks(("BTC_USDT", 98_000), ("ETH_USDT", 1_000))
        env.update(RISK_FEED_GRPC_ADDR="127.0.0.1:0", RISK_FEED_TEST_MARKS_FILE=str(fixture))
        start("risk-feed", risk_feed)
        until(lambda: "test risk-feed gRPC listening on " in (root / "risk-feed").read_text())
        endpoint = (root / "risk-feed").read_text().splitlines()[0].split()[-1]
        env["RISK_FEED_GRPC_URL"] = "http://" + endpoint
        start("shadow", liquidator)
        owner = start("owner", oms_test, "--ignored", "--exact",
                      "runtime::liquidator_link::tests::publish_insolvent_owner_over_ipc")
        until(lambda: any("owner=1 epoch=2" in line and "user=7 account=0" in line
                          and "status: Bankruptcy" in line for line in (root / "shadow").read_text().splitlines()))
        until(lambda: any("shadow isolated mark owner=1 epoch=2" in line
                          and "price=Some(98000) accounts=[7]" in line
                          for line in (root / "shadow").read_text().splitlines()))
        publish_marks(("BTC_USDT", 102_000))
        time.sleep(0.05)  # Let the fixture poll expose the recovery before crossing again.
        publish_marks(("BTC_USDT", 97_000))
        owner.stdin.write(b"test a short-lived price move\n")
        owner.stdin.flush()
        until(lambda: any("shadow isolated mark owner=1 epoch=2" in line
                          and "price=Some(97000) accounts=[7]" in line
                          for line in (root / "shadow").read_text().splitlines()))
        publish_marks(("BTC_USDT", 102_000))
        # The second leg stays unchanged across the subscriber's freshness window.
        time.sleep(0.6)
        publish_marks(("BTC_USDT", 98_000), ("ETH_USDT", 980))
        owner.stdin.write(b"test combined cross margin moves\n")
        owner.stdin.flush()
        until(lambda: any("shadow cross mark owner=1 epoch=2" in line
                          and "accounts=[(9, LiquidationPending)]" in line
                          for line in (root / "shadow").read_text().splitlines()))
        # Let the driver reap the stopped subscriber while the producer remains live.
        stop(children.pop("shadow"))
        time.sleep(1.8)
        start("shadow-restart", liquidator)
        until(lambda: any("shadow cross mark owner=1 epoch=2" in line
                          and "accounts=[(9, LiquidationPending)]" in line
                          for line in (root / "shadow-restart").read_text().splitlines()))
        owner.stdin.close()
        if owner.wait(timeout=3) != 0:
            raise RuntimeError((root / "owner").read_text())
        print("OMS shard 1 published user 7 and liquidator detected an isolated crossing and cross-account liquidation over IPC")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", required=True)
    parser.add_argument("--oms-test", required=True, help="lightning-oms libtest executable")
    parser.add_argument("--liquidator", required=True)
    parser.add_argument("--risk-feed", required=True)
    run(**vars(parser.parse_args()))
