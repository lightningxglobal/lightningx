"""Roll account replicas through dedicated internal management endpoints."""
import json
import os
import subprocess
import sys
import time
from urllib.parse import urlsplit
from urllib.request import Request, build_opener, ProxyHandler, HTTPRedirectHandler


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def validate(node, result):
    if result.get("instance_id") != node["id"]:
        raise ValueError("wrong account instance")
    return result


def control(node, mode=None):
    url = node["endpoint"]
    parsed = urlsplit(url)
    if (parsed.scheme != "https" and not (parsed.scheme == "http" and parsed.hostname in ("127.0.0.1", "::1"))) or parsed.username or parsed.query or parsed.fragment:
        raise ValueError("use direct loopback or internal HTTPS endpoint")
    headers = {"Authorization":"Bearer "+os.environ[node["admin_env"]],
               "Content-Type":"application/json"}
    if "gateway_env" in node:
        headers.update({"X-LX-Gateway":str(node["gateway_id"]),
                        "X-LX-Credential":os.environ[node["gateway_env"]]})
    data = None if mode is None else json.dumps(dict(mode=mode, instance_id=node["id"],
                                                    reason="rolling upgrade")).encode()
    req = Request(url.rstrip("/")+"/internal/v1/account/maintenance", headers=headers, data=data)
    with build_opener(ProxyHandler({}), NoRedirect()).open(req, timeout=5) as res:
        return validate(node, json.load(res))


def hook(node, key):
    # Operators provide argv arrays, never shell snippets or inline credentials.
    args = node[key]
    if not isinstance(args, list) or not args:
        raise ValueError("missing hook "+key)
    subprocess.run(args, check=True, timeout=node["timeout"], stdout=subprocess.DEVNULL)


def upgrade(node):
    started = time.monotonic()
    before = control(node)
    if before["mode"] != "RUNNING":
        raise RuntimeError("target already under maintenance")
    hook(node, "drain")
    stage = "drain"
    try:
        state = control(node,"DRAINING")
        deadline = time.monotonic()+node["timeout"]
        while state["in_flight"]:
            if time.monotonic()>deadline:
                raise TimeoutError("requests still in flight")
            time.sleep(.2)
            state = control(node)
        if control(node,"MAINTENANCE")["mode"] != "MAINTENANCE":
            raise RuntimeError("maintenance failed")
        stage = "install"
        hook(node,"install")
        deadline = time.monotonic()+node["timeout"]
        while True:
            try:
                state = control(node)
                if state.get("boot") and state["boot"] != before["boot"] and state["mode"] == "MAINTENANCE":
                    break
            except OSError:
                pass
            if time.monotonic()>deadline:
                raise TimeoutError("replacement not ready")
            time.sleep(.25)
        stage = "verify"
        if state.get("sha256") != node["sha256"]:
            raise RuntimeError("unexpected account binary")
        hook(node,"verify")
        if control(node,"RUNNING")["mode"] != "RUNNING":
            raise RuntimeError("resume failed")
        stage = "smoke"
        hook(node,"smoke")
        stage = "join"
        hook(node,"join")
        stage = "check"
        hook(node,"check")
    except Exception:
        print(json.dumps(dict(instance=node["id"],failed=stage)), flush=True)
        hook(node,"drain")
        raise
    print(json.dumps(dict(instance=node["id"],status="ok",seconds=round(time.monotonic()-started,3))), flush=True)


def main(path):
    with open(path) as src:
        nodes = json.load(src)["instances"]
    if len(nodes)<2 or len({n["id"] for n in nodes})!=len(nodes):
        raise ValueError("need distinct account instances")
    for node in nodes:
        for name in ("capacity","drain","install","verify","smoke","join","check"):
            if not isinstance(node[name],list) or not node[name]:
                raise ValueError("invalid hook "+name)
        if len(node["sha256"])!=64 or not all(x in "0123456789abcdef" for x in node["sha256"]):
            raise ValueError("expected target SHA-256")
        if control(node)["mode"]!="RUNNING":
            raise RuntimeError("replica unavailable")
    for node in nodes:
        if any(control(other)["mode"]!="RUNNING" for other in nodes if other!=node):
            raise RuntimeError("insufficient available replicas")
        hook(node,"capacity")
        upgrade(node)


if __name__=="__main__":
    main(sys.argv[1])
