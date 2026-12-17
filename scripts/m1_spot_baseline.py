#!/usr/bin/env python3
"""M1 spot contract probe against a running local desk and two fresh test accounts."""
import json
import os
import sys
import time
from decimal import Decimal
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4


def main():
    port = int(os.environ["M1_DESK_PORT"])
    base = f"http://127.0.0.1:{port}"
    failures = []
    run = uuid4().hex[:12]

    def emit(event, **data):
        print(json.dumps(dict(event=event, **data), sort_keys=True), flush=True)

    def call(method, path, data=None, token=None):
        if os.environ.get("M1_SPLIT") == "1":
            prefix = "/internal/v1/" if path.startswith(("/api/debug/", "/api/deposit/")) else "/api/pri/v1/"
            path = path.replace("/api/", prefix, 1)
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        request = Request(base + path, method=method, headers=headers,
                          data=json.dumps(data).encode() if data is not None else None)
        start = time.monotonic_ns()
        try:
            response = urlopen(request, timeout=12)
        except HTTPError as error:
            response = error
        with response:
            return response.status, json.load(response), (time.monotonic_ns() - start) // 1000

    def balances(token):
        status, rows, _ = call("GET", "/api/balances", token=token)
        if status != 200:
            raise RuntimeError(f"balance read failed: {status} {rows}")
        return {r["asset"]: [str(Decimal(r["balance_str"]).normalize()),
                             str(Decimal(r["frozen_str"]).normalize())] for r in rows}

    def check(label, actual, expected):
        if actual != expected:
            failures.append(label)
            emit("mismatch", field=label, observed=actual, expected=expected)

    def assert_balances(stage, token, expected):
        rows = balances(token)
        emit("balances", stage=stage, rows=rows)
        for asset, (balance, frozen) in expected.items():
            values = rows.get(asset, ["0", "0"])
            for i, (field, want) in enumerate((("balance", balance), ("frozen", frozen))):
                if Decimal(values[i]) != Decimal(want):
                    check(f"{stage}.{asset}.{field}", values[i], str(want))

    tokens = {}
    for role in ("BUYER", "SELLER"):
        status, body, _ = call("POST", "/api/auth/login",
                               {"email": os.environ[f"M1_{role}_EMAIL"],
                                "password": os.environ["M1_TEST_PASSWORD"]})
        if status != 200:
            raise RuntimeError(f"{role} login failed: HTTP {status}")
        tokens[role] = body["token"]
        emit("login", role=role, uid=body["user"]["id"])
    buyer, seller = tokens["BUYER"], tokens["SELLER"]
    assert_balances("initial_buyer", buyer, {"USDT": (1000, 0), "BTC": (0, 0)})
    assert_balances("initial_seller", seller, {"USDT": (0, 0), "BTC": (10, 0)})
    if failures:
        raise RuntimeError("initial fixture does not match the scenario")

    def order(side, qty, token):
        key = f"m1-{run}-{side}"
        status, body, elapsed = call("POST", "/api/orders",
                                     {"symbol": "BTC_USDT", "side": side, "margin_mode": "cross", "order_type": "gtc",
                                      "price": "100", "quantity": str(qty), "client_order_id": key}, token)
        emit("place", side=side, key=key, http=status, response=body, elapsed_us=elapsed)
        check(f"{side}.status", status, 200)
        return body.get("order_id")

    buy_id = order("buy", 5, buyer)
    if buy_id is None:
        raise RuntimeError("no buy order to cancel")
    assert_balances("buy_resting", buyer, {"USDT": (1000, 500)})
    sell_id = order("sell", 2, seller)
    # Wait for the order row used by REST cancel, and for the fill when accepted.
    deadline = time.monotonic() + 6
    while True:
        status, rows, _ = call("GET", f"/api/orders?order_id={buy_id}", token=buyer)
        row = rows[0] if status == 200 and isinstance(rows, list) and rows else {}
        if row and (sell_id is None or row.get("filled_quantity") == "2"):
            break
        if time.monotonic() >= deadline:
            break
        time.sleep(.05)
    emit("before_cancel", http=status, order=row)
    check("buy.filled_before_cancel", row.get("filled_quantity"), "2")
    status, body, elapsed = call("DELETE", f"/api/orders?order_id={buy_id}", token=buyer)
    emit("cancel", id=buy_id, http=status, response=body, elapsed_us=elapsed)
    check("cancel.submitted", status, 202)
    deadline = time.monotonic() + 6
    while Decimal(balances(buyer).get("USDT", ["0", "0"])[1]) and time.monotonic() < deadline:
        time.sleep(.05)
    assert_balances("final_buyer", buyer, {"USDT": (800, 0), "BTC": (2, 0)})
    assert_balances("final_seller", seller, {"USDT": (200, 0), "BTC": (8, 0)})
    sides = []
    for role, token in tokens.items():
        status, rows, _ = call("GET", "/api/trades?symbol=BTC_USDT", token=token)
        emit("trade_history", role=role, http=status, rows=rows)
        check(role + ".history_status", status, 200)
        rows = rows if isinstance(rows, list) else []
        side = "buy" if role == "BUYER" else "sell"
        matches = [r for r in rows if sell_id is not None and r.get("client_order_id") == f"m1-{run}-{side}"
                   and Decimal(r.get("quantity", "0")) == 2
                   and Decimal(r.get("price", "0")) == 100]
        check(role + ".linked_trades", len(matches), 1)
        if matches:
            sides.append(matches[0]["trade_id"])
    if len(sides) == 2:
        check("shared_trade_id", sides[0], sides[1])
    emit("result", passed=not failures, failed_checks=failures)
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
