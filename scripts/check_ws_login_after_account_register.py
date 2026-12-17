#!/usr/bin/env python3
"""Check that a user who registered on the account service can trade over
the desk WebSocket without ever logging in on the desk.

The desk keeps balances in memory. Register/login on the desk used to load
them; with login served by the account service the desk must load them when
the WebSocket authenticates. Run with the desk already up, so the user is
created after its startup load.

  check_ws_login_after_account_register.py http://127.0.0.1:4003 127.0.0.1:4003

Prints WS-LOGIN-WARM-OK and exits 0 when the order is accepted.
"""
import base64, json, os, socket, struct, sys, time, urllib.request, uuid
from decimal import Decimal

# The desk answers an accepted order with ORDER_SUBMITTED when inline acks
# are on, otherwise with the engine's ORDER_UPDATE.
AUTH_OK, ORDER_ACCEPTED, ORDER_REJECTED, ORDER_SUBMITTED, ORDER_UPDATE, ERROR_MSG = 1, 3, 4, 5, 6, 13


def post(url, body, token=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, json.dumps(body).encode(), headers)
    with urllib.request.urlopen(req, timeout=10) as r:
        return json.load(r)


def transfer_to_trading(base, token, amount_atoms):
    """Move USDT from the wallet into the trading account and wait until the
    transfer row is done (pending is the usual first answer)."""
    client_transfer_id = f"wswarm-{uuid.uuid4().hex}"
    reply = post(base + "/api/pri/v1/transfers", {"direction": "to_trading", "amount": format(Decimal(amount_atoms).scaleb(-8), "f"),
                                           "client_transfer_id": client_transfer_id}, token)
    if reply.get("status") not in ("pending", "done"):
        raise SystemExit(f"FAIL: transfer not accepted: {reply}")
    deadline = time.monotonic() + 10
    while True:
        req = urllib.request.Request(base + "/api/pri/v1/transfers", headers={"Authorization": f"Bearer {token}"})
        with urllib.request.urlopen(req, timeout=10) as r:
            listed = json.load(r)["transfers"]
        row = next((row for row in listed if row["client_transfer_id"] == client_transfer_id), None)
        if row is not None and row["status"] == "done":
            return
        if row is not None and row["status"] != "pending":
            raise SystemExit(f"FAIL: transfer {client_transfer_id} failed: {listed}")
        if time.monotonic() > deadline:
            raise SystemExit(f"FAIL: transfer {client_transfer_id} not done after 10 s: {listed}")
        time.sleep(0.1)


class Ws:
    def __init__(self, host, port):
        self.sock = socket.create_connection((host, port), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((
            f"GET /api/pri/v1/ws HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += self.read(1)
        assert b" 101 " in head.split(b"\r\n")[0], head

    def read(self, n):
        buf = b""
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            assert chunk, "connection closed"
            buf += chunk
        return buf

    def send_text(self, text):
        data, mask = text.encode(), os.urandom(4)
        head = bytes([0x81])
        head += bytes([0x80 | len(data)]) if len(data) < 126 else bytes([0x80 | 126]) + struct.pack(">H", len(data))
        self.sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def recv(self):
        """Next data frame payload (server frames are unmasked)."""
        while True:
            b0, b1 = self.read(2)
            n = b1 & 0x7F
            if n == 126:
                n = struct.unpack(">H", self.read(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self.read(8))[0]
            payload = self.read(n)
            if b0 & 0x0F in (1, 2):
                return payload

    def wait_for(self, kinds):
        seen = []
        try:
            for _ in range(50):
                frame = self.recv()
                if frame and frame[0] in kinds:
                    return frame
                seen.append(frame[0] if frame else None)
        except socket.timeout:
            pass
        raise SystemExit(f"FAIL: none of {sorted(kinds)} arrived; saw message types {seen}")


def main():
    account, desk = sys.argv[1].rstrip("/"), sys.argv[2]
    host, port = desk.rsplit(":", 1)
    email = f"wswarm_{uuid.uuid4().hex}@lightning.test"
    reg = post(account + "/api/pri/v1/auth/register", {"email": email, "password": "ws_warm_pw_123456"})
    print(f"registered user {reg['user']['id']} on the account service (shard {reg['counter_shard_id']})")

    ws = Ws(host, int(port))
    ws.send_text(json.dumps({"type": "auth", "token": reg["token"]}))
    frame = ws.wait_for({AUTH_OK, 2})
    if frame[0] != AUTH_OK:
        raise SystemExit(f"FAIL: WebSocket auth rejected: {frame[1:]!r}")
    # Only a transfer funds the trading account; do it after the WebSocket
    # login so that login is still what loads the user on the desk.
    transfer_to_trading(f"http://{desk}", reg["token"], 1_000_000_000_000)
    ws.send_text(json.dumps({
        "type": "place_order", "client_order_id": uuid.uuid4().hex[:16], "symbol": "BTC_USDT",
        "side": "buy", "margin_mode": "cross", "order_type": "limit", "price": "40000", "quantity": "0.001"}))
    frame = ws.wait_for({ORDER_ACCEPTED, ORDER_SUBMITTED, ORDER_UPDATE, ORDER_REJECTED, ERROR_MSG})
    if frame[0] in (ORDER_ACCEPTED, ORDER_SUBMITTED, ORDER_UPDATE):
        print("WS-LOGIN-WARM-OK")
        return
    raise SystemExit(f"FAIL: order rejected (message type {frame[0]}): {frame[1:120]!r}")


if __name__ == "__main__":
    main()
