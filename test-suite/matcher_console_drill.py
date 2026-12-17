"""Browser-equivalent admin calls for the isolated matcher_upgrade fixture."""
import base64
import hashlib
import hmac
import json
from pathlib import Path
import secrets
import subprocess
import time
from urllib.error import URLError
from urllib.request import Request, urlopen


def setup(binary, env, container, start, wait, port, controller, token):
    def sql(query):
        subprocess.run(["docker", "exec", "-i", container, "psql", "-Xq", "-v", "ON_ERROR_STOP=1",
                        "-U", "postgres"], input=query.encode(), check=True)

    for file in sorted((Path(__file__).resolve().parents[1]/"services/admin/migrations").glob("*.sql")):
        sql(file.read_text())
    origin = f"http://127.0.0.1:{port}"
    url = origin + "/api/pri/v1/admin"
    config = dict(ADMIN_ORIGIN=origin, ADMIN_ADDR=f"127.0.0.1:{port}", ADMIN_FACTOR_KEY=secrets.token_hex(32),
                  ADMIN_DATABASE_URL=env["DATABASE_URL"], ADMIN_MATCHERS='{"btc":"MATCHER_TEST"}',
                  MATCHER_TEST_ADDR=f"127.0.0.1:{controller}", MATCHER_TEST_TOKEN=token)
    password = secrets.token_hex(20)
    seed = secrets.token_bytes(20)
    factor = base64.b32encode(seed).decode()

    def provision(command, **data):
        subprocess.run([binary, command], input=json.dumps(data).encode(), env=env | config, check=True)

    provision("bootstrap", name="drill1", password=password, code=factor)
    for name in ("drill2", "drill3"):
        provision("enroll", name=name, seed=factor)
        sql(f"""WITH e AS (DELETE FROM admin_enrollments WHERE name='{name}' RETURNING factor)
            INSERT INTO admin_operators(name,password_hash,factor)
            SELECT '{name}',password_hash,e.factor FROM admin_operators,e WHERE name='drill1';
            INSERT INTO admin_memberships VALUES ('{name}','super-admin');""")
    start("console", [binary], config)

    def ready():
        try:
            with urlopen(url + "/healthz", timeout=1) as response:
                return response.status == 200
        except URLError:
            return False

    wait(ready, "Rust admin")
    headers = dict(Origin=origin)
    headers["Content-Type"] = "application/json"

    def code(offset):
        digest = hmac.digest(seed, (int(time.time()//30)+offset).to_bytes(8, "big"), hashlib.sha1)
        i = digest[-1] & 15
        return f"{(int.from_bytes(digest[i:i+4], 'big') & 0x7fffffff) % 1000000:06d}"

    sessions = {}
    for epoch in (1, 2, 3):
        data = dict(name=f"drill{epoch}", password=password, code=code(-1))
        with urlopen(Request(url+"/session/login", json.dumps(data).encode(), headers), timeout=5) as reply:
            cookies = [c.split(";")[0] for c in reply.headers.get_all("Set-Cookie")]
            csrf = next(c.split("=", 1)[1] for c in cookies if c.startswith("__Host-admin-csrf="))
            sessions[epoch] = headers | {"Cookie": "; ".join(cookies), "X-CSRF-Token": csrf}

    def submit(route, body):
        epoch = body["epoch"]
        auth = sessions[epoch] | {"X-Admin-TOTP": code(0), "Idempotency-Key": body["id"]}
        slot = "a" if body.get("role") == "slave" else body["slot"]
        payload = dict(version=str(epoch), reason="isolated upgrade drill", body=dict(slot=slot, version=body.get("version", "")))
        req = Request(f"{url}/matchers/btc/{route}", json.dumps(payload).encode(), auth)
        with urlopen(req, timeout=15) as reply:
            ident = json.load(reply)["operation_id"]

        def applied():
            with urlopen(Request(url+"/operations/"+ident, headers=sessions[epoch]), timeout=10) as reply:
                op = json.load(reply)
                assert op["result"] != "failed", op
                return op["result"] == "applied"

        wait(applied, "verified handoff receipt "+ident, timeout=60)
        with urlopen(req, timeout=10) as reply:
            replay = json.load(reply)
            assert replay["operation_id"] == ident and replay["replayed"] and replay["result"] == "applied"
        return ident
    return submit
