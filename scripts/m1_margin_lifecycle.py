#!/usr/bin/env python3
"""Check the local BTC_USDT margin lifecycle using REST and read-only PostgreSQL.

Flow: log in (the harness registers both users with a wallet balance),
transfer the wallets into the trading accounts, then trade. Orders reserve
margin only in the trading account, so wallet frozen amounts stay 0 for the
whole order lifecycle; trading-account checks use deltas from the funded
state and the order margin, never absolute equity.
"""
import json
import os
import subprocess
import sys
import time
from decimal import Decimal
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4

ATOMS = 100_000_000
SYMBOL = "BTC_USDT"


def request(base, method, path, body=None, token=None):
    if os.environ.get("M1_SPLIT") == "1":
        prefix = "/internal/v1/" if path.startswith(("/api/debug/", "/api/deposit/")) else "/api/pri/v1/"
        path = path.replace("/api/", prefix, 1)
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    data = json.dumps(body).encode() if body is not None else None
    try:
        response = urlopen(Request(base + path, data, headers, method=method), timeout=8)
    except HTTPError as error:
        response = error
    with response:
        return response.status, json.load(response)


def main(multi_fill=False, cancel_scenario=None):
    base = f'http://127.0.0.1:{int(os.environ["M1_DESK_PORT"])}'
    psql = json.loads(os.environ["M1_PSQL_COMMAND"])
    run = uuid4().hex[:12]
    checks = []
    users = {}

    def emit(event, **fields):
        print(json.dumps({"event": event, **fields}, sort_keys=True, default=str), flush=True)

    def check(name, actual, expected):
        passed = actual == expected
        checks.append(passed)
        emit("check", name=name, actual=actual, expected=expected, passed=passed)

    def get(role, path):
        code, body = request(base, "GET", path, token=users[role]["token"])
        if code != 200:
            raise RuntimeError(f"{role} {path} returned HTTP {code}")
        return body

    def database():
        buyer_id, seller_id = (users[role]["uid"] for role in users)
        uids = f"{buyer_id},{seller_id}"
        query = f"""
BEGIN READ ONLY;
SELECT json_build_object(
  'wallet', (SELECT COALESCE(json_agg(a ORDER BY user_id,asset), '[]')
    FROM (SELECT user_id,asset,balance_atoms,frozen_atoms FROM accounts
          WHERE user_id IN ({uids})) a),
  'positions', (SELECT COALESCE(json_agg(p ORDER BY user_id), '[]')
    FROM (SELECT user_id,side,qty_lots,entry_price_ticks,used_margin_atoms FROM positions_readable
          WHERE user_id IN ({uids}) AND symbol='{SYMBOL}') p),
  'orders', (SELECT COALESCE(json_agg(o ORDER BY id), '[]')
    FROM (SELECT id,user_id,status,quantity_atoms,filled_atoms FROM orders_readable
          WHERE user_id IN ({uids}) AND symbol='{SYMBOL}') o),
  'risk', (SELECT COALESCE(json_agg(r ORDER BY user_id), '[]')
    FROM (SELECT user_id,equity_atoms,used_margin_atoms,order_margin_atoms,status FROM risk_accounts
          WHERE user_id IN ({uids})) r),
  'trades', (SELECT count(*) FROM trades_readable WHERE symbol='{SYMBOL}'),
  'deposits', (SELECT count(*) FROM chain_deposits WHERE user_id={seller_id}));
COMMIT;
"""
        return json.loads(subprocess.check_output(
            [*psql, "-XqAt", "-v", "ON_ERROR_STOP=1"], input=query, text=True, timeout=8
        ))

    def await_state(predicate):
        deadline = time.monotonic() + 6
        while True:
            state = database()
            if predicate(state) or time.monotonic() >= deadline:
                return state
            time.sleep(.05)

    def order_margins(pg):
        margins = {r["user_id"]: r["order_margin_atoms"] for r in pg["risk"]}
        return tuple(margins.get(users[role]["uid"], 0) for role in users)

    def snapshot(stage, open_counts, futures_positions, expected_margin, expected_cash=(0, 0)):
        """expected_margin: each role's trading-account order margin in USDT;
        expected_cash: each role's wallet USDT balance in PostgreSQL."""
        margin_atoms = tuple(int(Decimal(m) * ATOMS) for m in expected_margin)
        state = await_state(lambda pg: len(pg["positions"]) == futures_positions
                            and order_margins(pg) == margin_atoms)
        check(f"{stage}.pg.position_count", len(state["positions"]), futures_positions)
        check(f"{stage}.pg.net_lots",
              sum(p["qty_lots"] * (1 if p["side"] == "long" else -1) for p in state["positions"]), 0)
        check(f"{stage}.pg.order_margin", order_margins(state), margin_atoms)
        emit("pg", stage=stage, **state)
        for index, role in enumerate(users):
            wallet = get(role, "/api/balances")
            trading = get(role, "/api/trading-account")
            positions = get(role, "/api/positions")
            active = get(role, f"/api/orders?symbol={SYMBOL}&status=open")
            history = get(role, f"/api/orders?symbol={SYMBOL}&status=history")
            trades = get(role, f"/api/trades?symbol={SYMBOL}")
            emit("account", stage=stage, role=role, wallet=wallet, trading=trading,
                 positions=positions, active=active, history=history, trades=trades)
            check(f"{stage}.{role}.active_count", len(active), open_counts[index])
            check(f"{stage}.{role}.order_margin", int(Decimal(trading["order_margin"]) * ATOMS), margin_atoms[index])
            pg_wallet = [r for r in state["wallet"] if r["user_id"] == users[role]["uid"]]
            pg_cash = next((r["balance_atoms"] for r in pg_wallet if r["asset"] == "USDT"), None)
            check(f"{stage}.{role}.cash_balance", pg_cash, expected_cash[index] * ATOMS)
            check(f"{stage}.{role}.pg_frozen", [r["frozen_atoms"] for r in pg_wallet],
                  [0] * len(pg_wallet))
            for row in wallet:
                asset = row["asset"]
                balance, frozen, available = (int(Decimal(row[f"{field}_str"]) * ATOMS)
                                               for field in ("balance", "frozen", "available"))
                check(f"{stage}.{role}.{asset}.available", available, balance - frozen)
                check(f"{stage}.{role}.{asset}.frozen", frozen, 0)
            users[role].update(active=active, history=history, trades=trades, positions=positions)
        return state

    def transfer_to_trading(role, amount):
        token = users[role]["token"]
        client_id = f"{run}-{role}"
        code, body = request(base, "POST", "/api/transfers", {
            "direction": "to_trading", "amount": str(amount), "client_transfer_id": client_id,
        }, token)
        check(f"transfer.{role}.accepted", (code, body.get("status") in ("pending", "done")), (200, True))
        deadline = time.monotonic() + 10
        while True:
            listed = get(role, "/api/transfers")["transfers"]
            row = next((r for r in listed if r["client_transfer_id"] == client_id), {})
            if row.get("status") != "pending" or time.monotonic() >= deadline:
                break
            time.sleep(.05)
        check(f"transfer.{role}.done", row.get("status"), "done")

    def place(role, side, quantity, price, name, reduce_only=False, token=None):
        return request(base, "POST", "/api/orders", {
            # Customer amounts are decimal strings only.
            "symbol": SYMBOL, "side": side, "quantity": str(quantity), "price": str(price),
            "margin_mode": "cross", "order_type": "gtc", "client_order_id": f"{run}-{name}", "reduce_only": reduce_only,
        }, token or users[role]["token"])

    def finish():
        emit("summary", passed=sum(checks), failed=len(checks) - sum(checks))
        return 0 if all(checks) else 1

    def api_order(rows, order_id):
        """The /api/orders item with this id (order ids are decimal strings)."""
        return next((r for r in rows if r["order_id"] == str(order_id)), {})

    def qty(row, field):
        """A decimal-string amount of an /api/orders item, None when absent."""
        return Decimal(row[field]) if row.get(field) is not None else None

    def check_resting_order(state, order_id, filled):
        row = api_order(users["buyer"]["active"], order_id)
        check("cancel_case.active_status", row.get("status"), "partially_filled" if filled else "open")
        check("cancel_case.active_quantities", (qty(row, "quantity"), qty(row, "filled_quantity")), (5, filled))
        pg = next((r for r in state["orders"] if r["id"] == order_id), {})
        check("cancel_case.active_pg_qty", (pg.get("quantity_atoms"), pg.get("filled_atoms")),
              (5 * ATOMS, filled * ATOMS))
        check("cancel_case.before_terminal_history",
              bool(api_order(users["buyer"]["history"], order_id)), False)
        check("cancel_case.trade_count_before", state["trades"], int(filled > 0))
        risk_margins = {r["user_id"]: r["order_margin_atoms"] for r in state["risk"]}
        check("cancel_case.risk_reservation_before", risk_margins.get(users["buyer"]["uid"]),
              (5 - filled) * 10 * ATOMS)

    def check_position_views(stage, filled):
        for role, side, liquidation in (("buyer", "long", 90.05), ("seller", "short", 109.95)):
            positions = [r for r in users[role]["positions"] if r.get("side") == side]
            actual = [(r["quantity"], r["entry_price"], r["mark_price"],
                       r["unrealized_pnl"], r["liquidation_price"]) for r in positions]
            expected = [(filled, 100, 100, 0, liquidation)] if filled else []
            check(f"cancel_case.{stage}.{role}.position_view", actual, expected)

    def check_cancel_case(order_id, filled, before):
        check_position_views("before", filled)
        path = f"/api/orders?order_id={order_id}"
        buyer = users["buyer"]["token"]
        code, _ = request(base, "DELETE", path, token=buyer)
        check("cancel_case.ack", code, 202)
        positions = 2 if filled else 0
        after = snapshot("cancel_case_done", (0, 0), positions, (0, 0))
        check("cancel_case.terminal_history",
              [(r["status"], qty(r, "quantity"), qty(r, "filled_quantity")) for r in users["buyer"]["history"]
               if r["order_id"] == str(order_id)], [("canceled", 5, filled)])
        pg = next((r for r in after["orders"] if r["id"] == order_id), {})
        check("cancel_case.terminal_pg",
              (pg.get("status"), pg.get("quantity_atoms"), pg.get("filled_atoms")),
              (5, 5 * ATOMS, filled * ATOMS))  # 5 = canceled
        check("cancel_case.risk_reservations_after",
              [r["order_margin_atoms"] for r in after["risk"]], [0, 0])
        check("cancel_case.same_position", after["positions"], before["positions"])
        check("cancel_case.trade_count_unchanged", after["trades"], before["trades"])
        check("cancel_case.risk_equity_unchanged",
              [r["equity_atoms"] for r in after["risk"]],
              [r["equity_atoms"] for r in before["risk"]])
        check_position_views("after", filled)
        for role in users:
            rows = users[role]["trades"]
            check(f"cancel_case.{role}.trades", [(Decimal(r["quantity"]), Decimal(r["realized_pnl"])) for r in rows],
                  [(filled, 0)] if filled else [])
        code, _ = request(base, "DELETE", path, token=buyer)
        check("cancel_case.duplicate_rejected", code, 404)
        repeated = snapshot("cancel_case_duplicate", (0, 0), positions, (0, 0))
        check("cancel_case.duplicate_pg_unchanged", repeated, after)
        return finish()

    for role in ("buyer", "seller"):
        code, data = request(base, "POST", "/api/auth/login", {
            "email": os.environ[f"M1_{role.upper()}_EMAIL"], "password": os.environ["M1_TEST_PASSWORD"],
        })
        if code != 200:
            raise RuntimeError(f"{role} login failed: HTTP {code}")
        users[role] = {"uid": int(data["user"]["id"]), "token": data["token"]}

    snapshot("before_funding", (0, 0), 0, (0, 0), expected_cash=(1000, 0))
    code, _ = place("seller", "sell", 2, 100, "open-short")
    check("reject_zero_margin", code, 400)
    deposit = {"chain": "m1-local", "tx_hash": run, "user_id": users["seller"]["uid"],
               "asset": "USDT", "amount_atoms": 100 * ATOMS}
    for expected in (True, False):
        code, data = request(base, "POST", "/api/deposit/credit", deposit,
                             os.environ["EXCHANGE_DEPOSIT_TOKEN"])
        check(f"deposit.{expected}", (code, data.get("credited")), (200, expected))
    snapshot("deposited", (0, 0), 0, (0, 0), expected_cash=(1000, 100))

    # Trading money comes only from transfers: move both wallets in.
    transfer_to_trading("buyer", 1000)
    transfer_to_trading("seller", 100)
    funded = snapshot("funded", (0, 0), 0, (0, 0))
    funded_equity = {r["user_id"]: r["equity_atoms"] for r in funded["risk"]}

    code, bid = place("buyer", "buy", 5, 100, "open-long")
    if code != 200 or bid.get("status") not in ("pending", "open"):
        raise RuntimeError(f"buyer placement failed: {code} {bid}")
    buy_id = int(bid["order_id"])
    resting = snapshot("resting", (1, 0), 0, (50, 0))
    check("resting.deposits", resting["deposits"], 1)
    check("resting.no_trade", resting["trades"], 0)
    check("resting.risk_order_margin", next(
        (r["order_margin_atoms"] for r in resting["risk"] if r["user_id"] == users["buyer"]["uid"]), None),
        50 * ATOMS)
    check("resting.cumulative", qty(users["buyer"]["active"][0], "filled_quantity") if users["buyer"]["active"] else None, 0)
    code, duplicate = place("buyer", "buy", 5, 100, "open-long")
    check("resting.same_key", (code, duplicate.get("order_id")), (200, str(buy_id)))
    snapshot("resting_after_retry", (1, 0), 0, (50, 0))
    check("seller.cannot_read_buyer_order",
          request(base, "GET", f"/api/orders?order_id={buy_id}", token=users["seller"]["token"])[1], [])

    if cancel_scenario == "resting":
        current = snapshot("cancel_case_resting", (1, 0), 0, (50, 0))
        check_resting_order(current, buy_id, 0)
        return check_cancel_case(buy_id, 0, current)

    code, ask = place("seller", "sell", 2, 100, "open-short")
    if code != 200 or Decimal(ask.get("filled_quantity") or "0") != 2:
        raise RuntimeError(f"online retry did not fill: {code} {ask}")
    opening = snapshot("partial_fill", (1, 0), 2, (30, 0))
    active = users["buyer"]["active"]
    check("partial_fill.maker_cumulative_and_remaining",
          (qty(active[0], "filled_quantity"), qty(active[0], "quantity") - qty(active[0], "filled_quantity"))
          if active else None, (2, 3))
    check("partial_fill.positions", [(p["side"], p["qty_lots"], p["entry_price_ticks"], p["used_margin_atoms"])
                                      for p in opening["positions"]],
          [("long", 2_000_000, 10_000, 20 * ATOMS), ("short", 2_000_000, 10_000, 20 * ATOMS)])
    check("partial_fill.shared_trade",
          [r["trade_id"] for r in users["buyer"]["trades"]], [r["trade_id"] for r in users["seller"]["trades"]])
    check("partial_fill.pg_trade_count", opening["trades"], 1)
    check("partial_fill.taker_history", [r["status"] for r in users["seller"]["history"]
                                         if r["order_id"] == ask["order_id"]], ["filled"])
    for role, side in (("buyer", "buy"), ("seller", "sell")):
        check(f"partial_fill.{role}.trade_details",
              [(r["side"], Decimal(r["quantity"]), Decimal(r["price"])) for r in users[role]["trades"]],
              [(side, 2, 100)])

    if cancel_scenario == "partial":
        check_resting_order(opening, buy_id, 2)
        return check_cancel_case(buy_id, 2, opening)

    code, _ = request(base, "DELETE", f"/api/orders?order_id={buy_id}", token=users["buyer"]["token"])
    check("cancel.request", code, 202)
    cancelled = snapshot("cancel_remainder", (0, 0), 2, (0, 0))
    check("cancel.risk_order_margin", [r["order_margin_atoms"] for r in cancelled["risk"]], [0, 0])
    check("cancel.history", [r["status"] for r in users["buyer"]["history"] if r["order_id"] == str(buy_id)],
          ["canceled"])

    code, body = request(base, "POST", "/api/debug/mark-price", {"symbol": SYMBOL, "price": 103})
    check("mark.test_update", code, 200)
    check("mark.no_unexpected_liquidation", body.get("liquidations_triggered"), 0)
    emit("mark", price=103, response=body, expected_unrealized={"buyer": 6, "seller": -6})
    close_levels = [(95, 1), (96, 1)] if multi_fill else [(95, 2)]
    for index, (price, qty) in enumerate(close_levels):
        code, close = place("buyer", "sell", qty, price, f"close-long-{index}", reduce_only=True)
        if code != 200 or close.get("status") not in ("pending", "open"):
            raise RuntimeError(f"close rest failed: {code} {close}")
    close_margin = sum(Decimal(price * qty) / 10 for price, qty in close_levels)
    snapshot("close_resting", (len(close_levels), 0), 2, (close_margin, 0))
    for role, expected in (("buyer", 6), ("seller", -6)):
        pos = next((row for row in users[role]["positions"] if row["symbol"] == SYMBOL and "side" in row), {})
        check(f"mark.{role}.unrealized_pnl", pos.get("unrealized_pnl"), expected)
        liq = pos.get("liquidation_price")
        check(f"mark.{role}.liquidation_price",
              isinstance(liq, (int, float)) and liq > 0 and (liq < 103 if role == "buyer" else liq > 103), True)

    code, cover = place("seller", "buy", 2, close_levels[-1][0], "close-short", reduce_only=True)
    if code != 200 or Decimal(cover.get("filled_quantity") or "0") != 2:
        raise RuntimeError(f"close did not fill: {code} {cover}")
    closing = snapshot("closed", (0, 0), 0, (0, 0))
    expected_count = 1 + len(close_levels)
    realized_loss = sum((100 - price) * qty for price, qty in close_levels)
    check("closed.pg_trade_count", closing["trades"], expected_count)
    check("closed.risk_equity_change_is_realized_pnl",
          [(r["equity_atoms"] - funded_equity[r["user_id"]], r["used_margin_atoms"], r["order_margin_atoms"])
           for r in closing["risk"]],
          [(-realized_loss * ATOMS, 0, 0), (realized_loss * ATOMS, 0, 0)])
    for role, sign in (("buyer", 1), ("seller", -1)):
        rows = users[role]["trades"]
        check(f"closed.{role}.trade_count", len(rows), expected_count)
        for price, qty in close_levels:
            report = next((r for r in rows if Decimal(r["price"]) == price and Decimal(r["quantity"]) == qty), {})
            check(f"closed.{role}.reported_realized_pnl.{price}",
                  Decimal(report["realized_pnl"]) if report else None, sign * (price - 100) * qty)
    return finish()


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--multi-fill", action="store_true", help="close across two maker prices")
    group.add_argument("--cancel-scenario", choices=("resting", "partial"),
                       help="cancel a resting order or the remainder after a partial fill")
    args = parser.parse_args()
    sys.exit(main(args.multi_fill, args.cancel_scenario))
