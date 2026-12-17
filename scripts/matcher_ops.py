#!/usr/bin/env python3
"""Submit and verify one planned handoff or rolling upgrade on the local matcher host."""
import argparse
import json
import os
from pathlib import Path
import re
import socket
import struct
import sys
import time
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener

from matcher_admin import other, pair_settings, release_identity, require


def number(value):
    return type(value) is int and value >= 0


def inspect_pair(nodes, symbols, history):
    require(bool(symbols) and set(nodes) == set(symbols), "品种集合不一致或为空")
    owners = set()
    for symbol, state in nodes.items():
        require(set(state) == {"a", "b"}, f"{symbol} 需要两个撮合进程")
        primaries = [n for n in state if state[n].get("primary") is True]
        require(len(primaries) == 1, f"{symbol} 主机数量异常")
        active = primaries[0]
        epoch = state[active].get("epoch")
        require(number(epoch) and state[active].get("accepting") is True
                and state[other(active)].get("primary") is False and state[other(active)].get("accepting") is False,
                f"{symbol} 主备角色或接单状态不一致")
        require(all(number(n.get("history")) and n["history"] == history for n in state.values()),
                f"{symbol} WAL 历史不一致")
        require(bool(state["a"].get("publications")) and state["a"]["publications"] == state["b"].get("publications"),
                f"{symbol} 两槽输出 publication 不一致")
        owners.add((active, epoch))
    require(len(owners) == 1, "品种之间的主机或 epoch 不一致")
    return owners.pop()


def verify(op, nodes, symbols, history):
    active, epoch = inspect_pair(nodes, symbols, history)
    req = op["request"]
    require(set(op["symbols"]) == set(symbols) == set(op["cuts"])
            and active == op["target"] == req["slot"] and op["old"] == other(active)
            and epoch == req["epoch"] + 1, "交接记录与当前发布权不一致，可能已有后续变更")
    ready = True
    for symbol in symbols:
        state, cut = nodes[symbol], op["cuts"][symbol]
        require(number(cut) and all(number(state[n].get("seq")) and state[n]["seq"] >= cut
                                    for n in ("a", "b")), f"{symbol} 处理位置未覆盖交接点")
        require(number(state[active].get("pid")) and state[active]["pid"] == op["new_pids"][symbol],
                f"{symbol} 新主进程身份已变化")
        if req["action"] == "upgrade":
            for slot in ("a", "b"):
                node = state[slot]
                require(op["workers"][slot].get("stop_verified") is True,
                        f"{symbol} 槽 {slot} 缺少正常停机记录，无法验收该次升级")
                require(number(node.get("pid")) and node.get("version") == req["version"]
                        and op["workers"][slot]["phase"] == "ready"
                        and release_identity(Path(f"/proc/{node['pid']}/exe")) == op["release_file"],
                        f"{symbol} 槽 {slot} 的版本或实际运行文件未通过核对")
            print(f"{symbol} 两槽运行文件已核对：A={state['a']['version']} B={state['b']['version']}")
        durable = state[active].get("durable")
        require(number(durable), f"{symbol} 缺少 WAL 耐久位置")
        ready &= durable >= cut
        print(f"{symbol} 主={active} epoch={epoch} cut={cut} A={state['a']['seq']} B={state['b']['seq']} WAL={durable}")
    return ready


def execute(call, ident, version, symbols, history, preflight, timeout):
    action = "upgrade" if version is not None else "role"
    op = call(f"/operations/{ident}")
    if op is None:
        nodes = call("/status")
        active, epoch = inspect_pair(nodes, symbols, history)
        if preflight:
            preflight(nodes)
        req = dict(id=ident, action=action, slot=other(active), epoch=epoch)
        req.update({"version": version} if version is not None else {"role": "master"})
    else:
        req = op["request"]
        require(req["id"] == ident and req["action"] == action and req.get("version") == version
                and (action == "upgrade" or req.get("role") == "master"), "编号已用于另一项请求")
    if op is not None and op["phase"] == "failed_stop":
        raise ValueError(f"升级停机失败：{op['stop_error']}")
    if op is None or op["phase"] not in ("done", "cancelled"):
        print(f"执行 {ident}：目标={req['slot']} 原 epoch={req['epoch']} 版本={version or '沿用当前版本'}", flush=True)
        op = call("/" + action, req)
    require(op["phase"] == "done" and op["request"] == req, f"操作未完成：{op['phase']}")
    print("控制操作已完成，正在核对当前撮合状态。")
    end = time.monotonic() + timeout
    while not verify(op, call("/status"), symbols, history):
        require(time.monotonic() < end, "已交权，WAL 耐久位置尚未达到交接点")
        time.sleep(.25)
    print(f"PASS 撮合验收通过，操作编号={ident}；外部 OMS 客户回报：未验证")
    try:
        result = call(f"/operations/{ident}/reconciliation")
        counts = result["counts"]
        summary = (f"{result['status']}，已接单={counts['admitted']}，"
                   f"待核查={counts['pending']}，已错失={counts['missed']}")
    except (OSError, ValueError, KeyError, TypeError):
        summary = "核查中，暂未取得报告"
    print(f"旧主预读委托：{summary}。查询命令 matcher-ops report --id {ident}")


def check_paths(settings, nodes, version):
    root = Path(settings["control_dir"])
    wal = Path(settings["wal_dir"])
    snaps = {k: Path(v) for k, v in settings["snapshots"].items()}
    paths = [root, wal, *snaps.values()]
    require(all(p.is_absolute() and p.is_dir() for p in paths)
            and len({p.resolve() for p in paths}) == len(paths), "控制、WAL、快照目录须为独立的绝对目录")
    if version is not None:
        exe = Path(settings["versions"][version])
        require(exe.is_absolute() and exe.is_file() and os.access(exe, os.X_OK), "升级文件须是可执行的绝对路径")
    for slot in ("a", "b"):
        # The Unix socket peer binds these paths to this live deployment, using the kernel peer identity.
        symbol = next(iter(nodes))
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(3)
            sock.connect(str(root / f"{slot}.{symbol}.sock"))
            pid = struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
            # The server waits for a command; complete the exchange before disconnecting.
            sock.sendall(b'{"cmd":"status"}\n')
            with sock.makefile("rb") as inp:
                reply = json.loads(inp.readline(1024*1024))["ok"]
        require(all(st[slot]["pid"] == pid for st in nodes.values()) and reply["pid"] == pid,
                f"槽 {slot} 的控制端口与 HTTP 状态不匹配")
        env = dict(x.split(b"=", 1) for x in Path(f"/proc/{pid}/environ").read_bytes().split(b"\0") if b"=" in x)
        expected = {"MATCHER_CONTROL_DIR": root, "MATCHER_WAL_DIR": wal}
        if slot in snaps:
            expected["MATCHER_DR_DIR"] = snaps[slot]
        for key, path in expected.items():
            require(os.fsencode(key) in env and Path(os.fsdecode(env[os.fsencode(key)])).samefile(path),
                    f"{slot} 运行中的 {key} 与配置不符")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=Path("/etc/matcher/pair.json"))
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("switch", "upgrade"):
        command = commands.add_parser(name)
        command.add_argument("--id", required=True)
        if name == "upgrade":
            command.add_argument("version")
    report_cmd = commands.add_parser("report")
    report_cmd.add_argument("--id", required=True)
    report_cmd.add_argument("--order-id", type=int)
    cancel_cmd = commands.add_parser("cancel")
    cancel_cmd.add_argument("--id", required=True)
    args = parser.parse_args()
    call = None
    verified_endpoint = False
    try:
        require(re.fullmatch(r"[A-Za-z0-9_-]{1,64}", args.id), "操作编号无效")
        cfg = json.loads(args.config.read_text())
        settings = pair_settings(cfg)
        url = f"http://127.0.0.1:{int(cfg.get('admin_port', 9061))}"
        opener = build_opener(ProxyHandler({}))
        def call(route, body=None):
            request = Request(url + route, data=None if body is None else json.dumps(body).encode(),
                              headers={"Content-Type": "application/json"})
            if token := os.environ.get("MATCHER_CONSOLE_TOKEN"):
                request.add_unredirected_header("Authorization", "Bearer " + token)
            try:
                with opener.open(request, timeout=cfg.get("operation_timeout_seconds", 60) + 30) as response:
                    return json.load(response)
            except HTTPError as exc:
                msg = json.load(exc).get("error", str(exc))
                if exc.code == 404 and route.startswith("/operations/") and msg == "operation not found":
                    return None
                raise ValueError(f"{route}: {msg}") from exc
        require(call("/pair") == settings, "正在运行的管理服务配置不匹配")
        verified_endpoint = True
        if args.command == "report":
            require(args.order_id is None or 0 <= args.order_id < 2**64, "委托编号无效")
            route = f"/operations/{args.id}/reconciliation"
            if args.order_id is not None:
                route += f"?order_id={args.order_id}"
            result = call(route)
            require(result is not None, "操作不存在")
            print(json.dumps(result, ensure_ascii=False, indent=2))
            return 0
        if args.command == "cancel":
            print(json.dumps(call("/cancel", {"id": args.id}), ensure_ascii=False, indent=2))
            return 0
        version = getattr(args, "version", None)
        execute(call, args.id, version, settings["symbols"], settings["history"],
                lambda nodes: check_paths(settings, nodes, version), cfg.get("operation_timeout_seconds", 60))
        return 0
    except (OSError, ValueError, KeyError, TypeError) as exc:
        print(f"未通过：{exc}。操作编号={args.id}", file=sys.stderr)
        saved = None
        if verified_endpoint:
            try:
                saved = call("/operations/" + args.id)
                print(f"管理阶段：{saved['phase'] if saved else '未创建'}", file=sys.stderr)
            except (OSError, ValueError, KeyError, TypeError):
                print("管理阶段：未知", file=sys.stderr)
        if saved and saved.get("phase") == "failed_stop":
            print(f"故障槽 {saved['failed_slot']}；核查 {saved['stop_error']}，恢复静默备机后用新编号操作。", file=sys.stderr)
        else:
            print("核对原因后用原命令和原编号续办或复核。外部 OMS 客户回报：未验证", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
