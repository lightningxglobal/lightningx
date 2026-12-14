"""Run one paired case on Linux 88 with every busy-spin thread pinned to its own isolated CPU.

usage: run_88.py NAME SOCKETS INTERVAL_US SAMPLES LAYOUTS CLIENT_WORKERS -- <baseline script args>
"""
import json, os, subprocess, sys, time
sys.path.insert(0, os.environ["RUNNER_DIR"])  # each build uses its own tree's runner
import run_gateway_oms_baseline as b

name, sockets, interval, samples, layouts, workers = (
    sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5].split(","), int(sys.argv[6]))
sys.argv = [sys.argv[0]] + sys.argv[8:]
b.cases = lambda: iter([b.Case(name, int(os.environ.get("SH","1")), sockets, interval, samples, True, workers, int(os.environ.get("GW","1")))])
b.platform.system = lambda: "Darwin"  # the runner refuses other hosts; topology is identical

SHARED = os.environ.get("SHARED", "12-31")
# isolated CPUs 0-11 are six physical cores: (0,1) (2,3) (4,5) (6,7) (8,9) (10,11)
PINS = {
    "exchange-engine": {},  # ENGINE_MATCH_CORES=0 pins the match thread itself
    "gateway": {"gateway-aeron-s": 2, "gateway-aeron-r": 3, "tokio-rt-worker": json.loads(os.environ.get("IO_PINS", "[10, 11]"))},
    "oms": {"oms-0-order-rec": 4, "oms-0-order-0": 5, "o0-order-send": 6,
            "o0-return-recv": 7, "o0-return-0": 8, "oms-0-reply-sen": 9,
            "oms-0-order-1": 10, "o0-return-1": 11, "oms-0-order-2": 1, "o0-return-2": 12, "oms-0-order-3": 13, "o0-return-3": 14,
            "oms-1-order-rec": 12, "oms-1-order-0": 13, "o1-order-send": 14,
            "o1-return-recv": 15, "o1-return-0": 16, "oms-1-reply-sen": 17},
    "desk-server": {"d0-send": 6, "d0-recv": 7, "d1-send": 12, "d1-recv": 13, "tokio-rt-worker": json.loads(os.environ.get("IO_PINS", "[10, 11]"))},
}
PROCESS_MASK = {"beacon": os.environ.get("BEACON_CPU", "31"), "gateway": os.environ.get("IO_MASK", "10"), "desk-server": os.environ.get("IO_MASK", "10")}  # Tokio workers; isolcpus does not balance, so one CPU
CLIENT = {"ws-w0-pacer": int(os.environ.get("PACER_CPU", "1"))}  # pacer spins on the matcher sibling; client Tokio worker on 11
extra = {"ENGINE_MATCH_CORES": os.environ.get("MATCH_CORE", "0"), "PG_WRITER_RECV_IDLE_US": "50",
         "AERON_SHARED_IDLE_STRATEGY": "backoff", "AERON_DIR_DELETE_ON_START": "true"}
extra.update(json.loads(os.environ.get("EXTRA_ENV", "{}")))

_popen = b.sp.Popen
def popen(cmd, *a, **kw):
    exe = os.path.basename(cmd[0])
    if "env" in kw:
        kw["env"] = dict(kw["env"], **extra)
        cmd = ["taskset", "-c", PROCESS_MASK.get(exe, SHARED)] + list(cmd)
    return _popen(cmd, *a, **kw)
b.sp.Popen = popen

FINAL_SQL = [
 "select 'orders='||(select count(*) from orders)||' trades='||(select count(*) from trades)||' events='||(select count(*) from matching_events)",
 "select 'orders_filled_atoms='||(select coalesce(sum(filled_atoms),0) from orders)||' twice_trade_qty_atoms='||(select coalesce(2*sum(quantity_atoms),0) from trades)||' by_status='||(select string_agg(status||':'||n, ',') from (select status, count(*) n from orders group by 1) x)",
 "select 'dup_trades='||(select count(*) from (select buy_order_id,sell_order_id from trades group by 1,2 having count(*)>1) x)||' checkpoints='||(select string_agg(publisher_id||':'||last_seq, ',' order by publisher_id) from persist_checkpoints)",
 "select 'accounts sum_balance='||sum(balance_atoms)||' sum_frozen='||sum(frozen_atoms) from accounts",
 "select 'db_size_mb='||pg_database_size('matching')/1048576",
 "select 'trade_time_span_s='||coalesce(extract(epoch from max(created_at)-min(created_at)),0) from trades",
]
if os.environ.get("BUILD") == "head":
    FINAL_SQL.append("select 'fills='||(select count(*) from fills)||' fills_qty_atoms='||(select coalesce(sum(quantity_atoms),0) from fills)||' fills_maker='||(select count(*) from fills where liquidity=1)||' fills_taker='||(select count(*) from fills where liquidity=2)||' trades_without_2_fills='||(select count(*) from trades t where (select count(*) from fills f where f.symbol=t.symbol and f.trade_id=t.trade_id)<>2)")

FINAL_SQL += [q for q in os.environ.get("EXTRA_FINAL_SQL", "").split(";;") if q.strip()]
_sprun = b.sp.run
def sprun(cmd, *a, **kw):
    if list(cmd[:2]) == ["docker", "run"] and os.environ.get("PG_ARGS"):
        cmd = list(cmd) + os.environ["PG_ARGS"].split()
    if list(cmd[:2]) == ["docker", "stop"] and os.environ.get("FINAL_SQL"):
        time.sleep(float(os.environ["FINAL_SQL"]))
        for q in FINAL_SQL:
            r = _sprun(["docker", "exec", "-i", cmd[2], "psql", "-XqAt", "-U", "bench", "-d", "matching", "-c", q], capture_output=True, text=True)
            print("FINAL", (r.stdout or r.stderr).strip(), flush=True)
    return _sprun(cmd, *a, **kw)
b.sp.run = sprun

def pin(log_dir):
    if os.environ.get("NO_PIN") == "1":
        return
    import copy
    global PINS
    lines = []
    pins = copy.deepcopy(PINS)
    for exe, threads in pins.items():
        for pid in subprocess.run(["pgrep", "-x", exe], capture_output=True, text=True).stdout.split():
            for tid in os.listdir(f"/proc/{pid}/task"):
                comm = open(f"/proc/{pid}/task/{tid}/comm").read().strip()
                if comm in threads:
                    cpu = threads[comm]
                    if isinstance(cpu, list):
                        if not cpu:
                            continue
                        cpu = cpu.pop(0)
                    os.sched_setaffinity(int(tid), {cpu})
                lines.append(f"{exe} {comm} {sorted(os.sched_getaffinity(int(tid)))}")
    open(os.path.join(log_dir, "affinity.txt"), "w").write("\n".join(lines) + "\n")

def thread_cpu(log_dir):
    time.sleep(0.5)
    for pid in subprocess.run(["pgrep", "-x", "ws_ack_latency"], capture_output=True, text=True).stdout.split():
        for tid in os.listdir(f"/proc/{pid}/task"):
            comm = open(f"/proc/{pid}/task/{tid}/comm").read().strip()
            if comm in CLIENT:
                os.sched_setaffinity(int(tid), {CLIENT[comm]})
    time.sleep(float(os.environ.get("TOP_DELAY", "6")))
    subprocess.run(["/tmp/threadtop.sh", log_dir])
    out = subprocess.run("ps -eLo comm,psr,pcpu,args --sort=-pcpu | grep -E 'oms|gateway|desk-server|exchange-engine|aeronmd|pg-writer|ws_ack' | grep -v 'grep\|/trial\|admin-console' | cut -c1-60 | head -24",
                         shell=True, capture_output=True, text=True).stdout
    open(os.path.join(log_dir, "threads.txt"), "w").write(out)


# Crossing runs: the runner's own "PG matching events" wait expects one event per
# order and then stops the stack, cutting pg-writer off mid-backlog. With
# CROSS_DRAIN=<expected events> wait until PG has them all (or stops growing for 15 s).
_wait = b.wait_for
def wait_for(check, description, children):
    if description == "PG matching events" and os.environ.get("CROSS_DRAIN"):
        name = subprocess.run(["docker", "ps", "--filter", "name=oms-bench-", "--format", "{{.Names}}"],
                              capture_output=True, text=True).stdout.split()[0]
        target = int(os.environ["CROSS_DRAIN"])
        t0 = time.monotonic(); last = -1; since = t0; n = 0
        while time.monotonic() - t0 < 600:
            out = subprocess.run(["docker", "exec", "-i", name, "psql", "-XqAt", "-U", "bench", "-d", "matching",
                                  "-c", "select count(*) from matching_events"], capture_output=True, text=True).stdout.strip()
            n = int(out or 0)
            if n >= target:
                break
            if n != last:
                last, since = n, time.monotonic()
            elif time.monotonic() - since > 15:
                break
            time.sleep(1)
        print(f"DRAIN events={n} target={target} drain_s={time.monotonic() - t0:.1f}", flush=True)
        return
    return _wait(check, description, children)
b.wait_for = wait_for

_run = b.run_with_idle
async def run_with_idle(probe, env, sensors, log, client_timeout):
    log_dir = os.path.dirname(log.name)
    pin(log_dir)
    wrapper = os.path.join(log_dir, "client.sh")
    open(wrapper, "w").write(f"#!/bin/sh\nexec taskset -c {os.environ.get('CLIENT_CPUS', '11')} {probe}\n")
    os.chmod(wrapper, 0o755)
    import threading
    threading.Thread(target=thread_cpu, args=(log_dir,), daemon=True).start()
    return await _run(wrapper, env, sensors, log, client_timeout)
b.run_with_idle = run_with_idle

_case = b.run_case
def run_case(case, layout, args, directory, aeron_dir):
    if layout not in layouts:
        raise RuntimeError("skipped")
    return _case(case, layout, args, directory, aeron_dir)
b.run_case = run_case
b.main()
