#!/usr/bin/env python3
"""Linux integration drill. Build exchange-engine, pg-writer and the matcher_upgrade_probe
Cargo example in release mode. Supply the old and staged replacement engine paths
and the Aeron C driver. Docker must have postgres:16 locally.
"""
import argparse
import contextlib
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


def wait(check, label, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(.02)
    raise TimeoutError(label)


def terminate(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(4)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait()


def check_secondary(root, secondary, final):
    """Let the secondary on its own driver drain Redpanda, stop it gracefully, and compare its snapshot with the primary's log."""
    time.sleep(10)
    assert secondary.poll() is None, 'secondary exited early'
    secondary.terminate()
    secondary.wait(timeout=30)
    snapshots = sorted(int(p.stem) for p in (root/'dr-sec/BTC_USDT').glob('*.sbe'))
    resume = (root/'dr-sec/BTC_USDT/redpanda.offset').read_bytes()
    saved = int.from_bytes(resume[:8], 'little')
    print('secondary snapshots', snapshots[-3:], 'resume offset seq', saved, 'primary final', final, flush=True)
    assert snapshots and snapshots[-1] == final and saved == final, (snapshots, saved, final)


def crash_takeover(args, root, api, status, initial, senders, observer, secondary=None):
    """kill -9 the primary under load, promote the standby, check it takes new orders and the WAL verifies."""
    before = status()['b']['seq']
    old = status()['a']
    assert old['primary'] and old['accepting']
    os.kill(old['pid'], signal.SIGKILL)
    initial['a'].wait(timeout=10)
    started = time.monotonic()
    done = api('takeover', dict(id='crash-1', slot='b', epoch=1, old_isolated=True))
    took = time.monotonic() - started
    assert done['phase'] == 'done', done
    now = status()['b']
    assert now['primary'] and now['accepting'] and now['epoch'] == 2, now
    cut = done['cuts']['BTC_USDT']
    print(f'takeover: standby was at {before} at the crash, cut {cut}, took {took:.2f}s', flush=True)
    wait(lambda: status()['b']['seq'] > cut + 200, 'new primary sequences fresh input')
    # Stopping the probes: some replies from before the crash never come, so their exit status is not checked.
    (root/'stop').touch()
    for child in senders:
        try:
            child.wait(timeout=30)
        except sp.TimeoutExpired:
            child.kill()
    # Inputs the senders published before they stopped may still be queued; wait until the
    # assigned sequence stays put for three seconds and the matcher has applied all of it.
    quiet = [None, 0.0]
    def settled():
        now = status()['b']
        if now['assigned'] != quiet[0]:
            quiet[:] = [now['assigned'], time.monotonic()]
            return None
        return now['seq'] if now['seq'] == now['assigned'] and time.monotonic() - quiet[1] >= 3 else None
    final = wait(settled, 'new primary to apply every queued input', timeout=120)
    try:
        wait(lambda: status()['b']['durable'] == final, 'new primary WAL durable')
    except TimeoutError:
        print('stuck: final', final, 'status', status()['b'], flush=True)
        print('wal dir', sorted((p.name, p.stat().st_size) for p in (root/'wal').iterdir()), flush=True)
        raise
    report = sp.check_output([args.engine, 'verify-input-wal', root/'wal/10000.wal', 'BTC_USDT', '711'], text=True)
    if report.strip() != f'last_sequence={final}':
        print('mismatch: final', final, 'wal', report.strip(), 'status now', status()['b'], flush=True)
        print('wal dir', sorted((p.name, p.stat().st_size) for p in (root/'wal').iterdir()), flush=True)
    assert report.strip() == f'last_sequence={final}', (report, final)
    for line in (root/'b.log').read_text(errors='replace').splitlines():
        if 'takeover backfill' in line:
            print(line.split('INFO')[-1].split('WARN')[-1].strip(), flush=True)
    if secondary:
        check_secondary(root, secondary, final)
    print('crash takeover verified', report.strip(), 'segments:', sorted(p.name for p in (root/'wal').glob('10000.wal*') if not p.name.endswith('position')), flush=True)


def start_secondary(args, root, env, start, promote=False):
    """A secondary on its own Aeron driver, as if on another machine: it only sees Redpanda and the copied origin snapshot."""
    import shutil
    if not (root/'sec-wal').exists():
        (root/'sec-wal').mkdir()
        shutil.copytree(root/'wal/10000.origin', root/'sec-wal/10000.origin')
        (root/'dr-sec').mkdir()
        start('driver2', [args.driver], dict(AERON_DIR=str(root/'ipc2'), AERON_THREADING_MODE='SHARED',
            LD_LIBRARY_PATH=str(args.driver.parent.parent/'lib'), AERON_IPC_TERM_BUFFER_LENGTH='64m'))
        wait(lambda: (root/'ipc2/cnc.dat').exists(), 'second driver CnC')
    extra = dict(AERON_DIR=str(root/'ipc2'), MATCHER_ROLE='secondary', MATCHER_WAL_DIR=str(root/'sec-wal'),
        MATCHER_DR_DIR=str(root/'dr-sec'), MATCHER_SECONDARY_SNAPSHOT_EVERY='3000', MATCHER_VERSION='sec')
    if promote:
        extra['MATCHER_PROMOTE'] = '1'
    return start('promoted' if promote else 'secondary', [args.engine], extra)


def promote_secondary(args, root, env, start, initial, senders, observer, secondary):
    """Machine 1 is lost: kill its engines and OMS probes, promote the secondary, send fresh orders to it."""
    time.sleep(3)
    for child in (*initial.values(), *senders, observer):
        child.kill()
        child.wait(timeout=10)
    secondary.terminate()
    secondary.wait(timeout=30)
    promoted = start_secondary(args, root, env, start, promote=True)
    def announced():
        assert promoted.poll() is None, 'promoted engine exited'
        return 'PROMOTED to primary' in (root/'promoted.log').read_text(errors='replace')
    wait(announced, 'promotion', timeout=90)
    line = next(l for l in (root/'promoted.log').read_text(errors='replace').splitlines() if 'PROMOTED to primary' in l)
    print(line.split('WARN')[-1].strip(), flush=True)
    at = int(line.split('sequence ')[1].split(',')[0])
    # Fresh OMS processes on the secondary's own driver, in an empty working directory.
    phase = root/'phase2'
    phase.mkdir()
    extra = dict(AERON_DIR=str(root/'ipc2'))
    observer2 = start('observer2', [args.probe, 'observe'], extra, cwd=phase)
    wait(lambda: (phase/'observer-ready').exists(), 'observer on the promoted engine')
    (phase/'maker-accepted').touch()
    senders2 = [start(f'oms2-{i}', [args.probe, str(i)], extra, cwd=phase) for i in range(2)]
    time.sleep(8)
    (phase/'stop').touch()
    for child in senders2:
        child.wait(timeout=30)
    observer2.terminate()
    observer2.wait(timeout=30)
    promoted.terminate()
    promoted.wait(timeout=30)
    report = sp.check_output([args.engine, 'verify-input-wal', root/'sec-wal/10000.wal', 'BTC_USDT', '711'], text=True).strip()
    final = int(report.split('=')[1])
    published = int.from_bytes((root/'sec-wal/10000.wal.published').read_bytes(), 'little')
    print(f'promoted at {at}; new WAL {report}; copied to Redpanda through {published}', flush=True)
    assert final > at + 100, (at, final)
    assert published == final, (published, final)


def measure_lag(args, wal, rp, topic):
    """Start sampling; return a function that stops it and prints how long records waited between becoming durable in
    the primary's WAL and being readable in Redpanda. Durable time of a sequence is when the position file first showed it;
    arrival is when a tail consumer received the batch. Both clocks are this process's monotonic clock."""
    import bisect, threading
    stop = threading.Event()
    durable = [(0.0, 0)]
    def poll():
        last = 0
        while not stop.is_set():
            best = last
            for f in wal.glob('10000.wal*.position'):
                try:
                    with open(f, 'rb') as h:
                        h.seek(40)
                        raw = h.read(16)
                except OSError:
                    continue
                if len(raw) == 16:
                    seq = int.from_bytes(raw[:8], 'little')
                    if seq == (~int.from_bytes(raw[8:], 'little')) & (2**64 - 1):
                        best = max(best, seq)
            if best > last:
                durable.append((time.monotonic(), best))
                last = best
            time.sleep(.0005)
    arrivals = []
    tail = sp.Popen(['docker', 'exec', rp, 'rpk', 'topic', 'consume', topic, '-o', 'end', '-f', '%v{hex}\\n'],
                    stdout=sp.PIPE, stderr=sp.DEVNULL, text=True, bufsize=1<<20)
    def read():
        for line in tail.stdout:
            now = time.monotonic()
            if len(line) >= 56 and line.startswith('574c4231'):  # "WLB1"
                first = int.from_bytes(bytes.fromhex(line[24:40]), 'little')
                count = int.from_bytes(bytes.fromhex(line[40:48]), 'little')
                arrivals.append((now, first, first + count - 1))
    threads = [threading.Thread(target=poll, daemon=True), threading.Thread(target=read, daemon=True)]
    for t in threads:
        t.start()
    def finish():
        time.sleep(3)
        stop.set()
        tail.terminate()
        times = [t for t, _ in durable]
        seqs = [q for _, q in durable]
        def when(seq):
            i = bisect.bisect_left(seqs, seq)
            return times[i] if i < len(times) else None
        rows = []
        for t, first, last in arrivals:
            a, b = when(first), when(last)
            if a is not None and b is not None:
                rows.append(((t - a) * 1e3, (t - b) * 1e3, last - first + 1))
        def pct(values, q):
            values = sorted(values)
            return values[min(len(values) - 1, int(len(values) * q))]
        if not rows:
            print('lag: no samples', flush=True)
            return
        for name, i in (('oldest record in batch', 0), ('newest record in batch', 1)):
            v = [r[i] for r in rows]
            print(f'lag durable->redpanda, {name}: batches={len(v)} p50={pct(v,.5):.1f}ms p90={pct(v,.9):.1f}ms p99={pct(v,.99):.1f}ms max={max(v):.1f}ms', flush=True)
        sizes = [r[2] for r in rows]
        print(f'batch records p50={pct(sizes,.5)} max={max(sizes)}', flush=True)
    return finish


def drill(args, root, cleanup):
    ipc = root/'ipc'
    if args.ipc_in_shm:
        # Aeron term buffers on tmpfs, as in production; the WAL stays under the drill root. Everyone gets the
        # tmpfs path itself: the driver deletes and recreates its directory, which would replace a symlink
        # with a real directory on the disk (term pages then wait on the ext4 journal).
        import shutil
        ipc = Path(tempfile.mkdtemp(prefix='matcher-ipc-', dir='/dev/shm'))
        cleanup.callback(shutil.rmtree, ipc, True)
    config_root = root / 'ctl'
    config_root.mkdir(mode=0o700)
    password = secrets.token_hex(16)
    container = sp.check_output(['docker', 'run', '-d', '--pull', 'never', '--tmpfs',
        '/var/lib/postgresql/data:rw,size=671088640', '-p', '127.0.0.1::5432',
        '-e', 'POSTGRES_PASSWORD', 'postgres:16'], env=dict(os.environ, POSTGRES_PASSWORD=password), text=True).strip()
    cleanup.callback(sp.run, ['docker', 'rm', '-f', container], stdout=sp.DEVNULL, check=True)
    port = sp.check_output(['docker', 'port', container, '5432/tcp'], text=True).strip().split(':')[-1]
    pg = ['docker', 'exec', container]
    wait(lambda: sp.run(pg + ['pg_isready', '-qh', '127.0.0.1'], check=False).returncode == 0, 'PostgreSQL')
    env = dict(PATH=os.environ['PATH'], HOME=os.environ['HOME'],
        DATABASE_URL=f'postgres://postgres:{password}@127.0.0.1:{port}/postgres',
        AERON_DIR=str(ipc), AERON_TRANSPORT='ipc', AERON_IPC_ORDER_SESSIONS='separate',
        AERON_TERM_BUFFER_SPARSE_FILE='false', AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY='true',
        SYMBOLS='BTC_USDT', ORDER_UPDATE_STREAM_COUNT='2', PG_RECONCILE_SECS='0', RUST_LOG='info',
        MATCHER_CONTROL_DIR=str(config_root), MATCHER_WAL_DIR=str(root/'wal'), MATCHER_WAL_HISTORY='711',
        ENGINE_IDLE_SPINS='0')
    (root/'wal').mkdir()
    env.update(item.split('=', 1) for item in args.env)
    if args.redpanda:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            kafka = sock.getsockname()[1]
        rp = sp.check_output(['docker', 'run', '-d', '--pull', 'never', *(['--cpuset-cpus', args.redpanda_cpus] if args.redpanda_cpus else []),
            '-p', f'127.0.0.1:{kafka}:{kafka}', 'docker.redpanda.com/redpandadata/redpanda:v24.3.7', 'redpanda', 'start',
            '--mode', 'dev-container', '--smp', str(args.redpanda_smp), '--memory', f'{1024*args.redpanda_smp}M', '--reserve-memory', '0M', '--overprovisioned',
            '--kafka-addr', f'0.0.0.0:{kafka}', '--advertise-kafka-addr', f'127.0.0.1:{kafka}'], text=True).strip()
        cleanup.callback(sp.run, ['docker', 'rm', '-f', rp], stdout=sp.DEVNULL, check=True)
        wait(lambda: sp.run(['docker', 'exec', rp, 'rpk', 'topic', 'create', 'matcher-wal-711-BTC_USDT', '-p', '1',
            '-X', f'brokers=127.0.0.1:{kafka}'], capture_output=True).returncode == 0, 'Redpanda topic', timeout=60)
        env['MATCHER_REDPANDA_BROKERS'] = f'127.0.0.1:{kafka}'
        print('redpanda on', kafka, flush=True)
    if args.cores:
        cores = args.cores.split(',')
        if len(cores) != 2 or len(set(cores)) != 2:
            raise ValueError('--cores requires two distinct a,b core numbers')
    else:
        cores = [None]*2
    for option, variable in [(args.sequence_core, 'ENGINE_SEQUENCE_CORES'), (args.wal_core, 'ENGINE_WAL_CORES')]:
        if option is not None:
            env[variable] = str(option)
    pins = [int(c) for c in cores if c is not None] + [c for c in (args.sequence_core, args.wal_core) if c is not None]
    if len(set(pins)) != len(pins):
        raise ValueError('matcher, sequencer and WAL CPUs must be distinct')
    worker_env = {}
    for i, slot in enumerate(('a','b')):
        dr = root/f'dr-{slot}'
        dr.mkdir()
        worker_env[slot] = dict(MATCHER_DR_DIR=str(dr))
        if cores[i]:
            worker_env[slot]['ENGINE_MATCH_CORES'] = cores[i]

    def start(label, command, extra=None, cwd=None):
        with (root/f'{label}.log').open('wb') as log:
            child = sp.Popen(command, env=env | (extra or {}), cwd=cwd or root, stdout=log, stderr=log)
        cleanup.callback(terminate, child)
        return child

    start('driver', [args.driver], dict(AERON_THREADING_MODE='SHARED',
        LD_LIBRARY_PATH=str(args.driver.parent.parent/'lib'), AERON_IPC_TERM_BUFFER_LENGTH='64m'))
    wait(lambda: (ipc/'cnc.dat').exists(), 'driver CnC')
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
    from run_gateway_oms_smoke import free_ports, prepare_catalog
    http_port, grpc_port = free_ports(2)
    prepare_catalog(cleanup, root, env, grpc_port)
    start('lightning-data', [args.lightning_data or args.pg_writer.with_name('lightning-data')],
          dict(DATA_ADDR=f'127.0.0.1:{http_port}', DATA_CATALOG_GRPC_ADDR=f'127.0.0.1:{grpc_port}'))
    pg_writer = start('pg-writer', [args.pg_writer])
    # The PG writer opens its Aeron client after every migration has committed.
    def migrated():
        if pg_writer.poll() is not None:
            raise RuntimeError('PG writer exited before migration completion')
        return 'AeronClient started' in (root/'pg-writer.log').read_text()
    wait(migrated, 'PG schema')
    terminate(pg_writer)
    initial = {}
    for slot in ('a','b'):
        extra = dict(MATCHER_ROLE=slot, MATCHER_VERSION='v1') | worker_env[slot]
        if slot == 'a':
            extra['MATCHER_INIT_HISTORY'] = '1'
        initial[slot] = start(slot, [args.engine], extra)
        if slot == 'a':
            def initialized():
                if initial['a'].poll() is not None:
                    raise RuntimeError(f"initial writer exited {initial['a'].returncode}")
                return (root/'wal/10000.origin/0.sbe').exists()
            wait(initialized, 'snapshot origin from slot a')
    config = root/'config.json'
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0))
        admin_port = sock.getsockname()[1]
    config.write_text(json.dumps(dict(admin_port=admin_port, control_dir=str(config_root), symbols=['BTC_USDT'],
        versions={'v2':str(args.replacement)}, environment=env, workers=worker_env)))
    admin_cmd = [sys.executable, Path(__file__).resolve().parents[1]/'scripts/matcher_admin.py',
                 config, '--port', str(admin_port)]
    if args.phase_timing:
        admin_cmd[1] = Path(__file__).with_name('matcher_phase_timing.py').resolve()
        env['MATCHER_TEST_PHASE_TIMING'] = '1'
    token = secrets.token_hex(32) if args.admin_console else None
    admin = start('admin', admin_cmd, dict(MATCHER_CONSOLE_TOKEN=token) if token else {})

    def api(route, body=None):
        payload = None if body is None else json.dumps(body).encode()
        req = Request(f'http://127.0.0.1:{admin_port}/{route}', data=payload,
                      headers={'Content-Type':'application/json'})
        if token:
            req.add_unredirected_header('Authorization', 'Bearer '+token)
        try:
            with urlopen(req, timeout=90) as reply:
                return json.load(reply)
        except HTTPError as exc:
            raise RuntimeError(f'{route}: {exc.read().decode()}') from exc

    def booted():
        for child in initial.values():
            if child.poll() is not None:
                raise RuntimeError(f'engine {child.pid} exited {child.returncode}')
        try:
            return api('status')['BTC_USDT']
        except (URLError, RuntimeError):
            return False

    status = wait(booted, 'control plane')
    assert all(not status[s]['primary'] for s in initial)
    assert api('bootstrap', dict(id='init', slot='a', epoch=0))['phase'] == 'done'
    change_ids = {}
    if args.admin_console:
        from matcher_console_drill import setup
        submit_admin = setup(args.admin_console, env, container, start, wait, free_ports(1)[0], admin_port, token)
    if args.load:
        rate, count = args.load.split(',')
        wait(lambda: api('status')['BTC_USDT']['a']['accepting'], 'primary accepting')
        lag = None
        if args.measure_lag:
            lag = measure_lag(args, root/'wal', rp, 'matcher-wal-711-BTC_USDT')
        if args.redpanda_outage:
            import threading
            def outage():
                time.sleep(8)
                size = lambda: sum(p.stat().st_size for p in (root/'wal').glob('10000.wal*') if p.is_file())
                print(f'redpanda stopped; WAL {size()>>20} MiB', flush=True)
                sp.run(['docker', 'stop', '-t', '2', rp], stdout=sp.DEVNULL, check=True)
                time.sleep(args.redpanda_outage)
                print(f'redpanda down {args.redpanda_outage}s; WAL {size()>>20} MiB', flush=True)
                sp.run(['docker', 'start', rp], stdout=sp.DEVNULL, check=True)
            threading.Thread(target=outage, daemon=True).start()
        report = sp.check_output([args.probe, 'load', rate, count, '200000', *args.load_cpus.split(',')],
                                 cwd=root, env=env, text=True, timeout=900)
        print(report, end='', flush=True)
        if lag:
            lag()
        if args.redpanda_outage:
            # The probe's last command ends the WAL; wait for the publisher to catch up with it.
            wal = root/'wal'
            last = api('status')['BTC_USDT']['a']['seq']
            behind = lambda: int.from_bytes((wal/'10000.wal.published').read_bytes()[:8], 'little')
            began = time.monotonic()
            wait(lambda: behind() >= last, 'publisher catches up after the outage', timeout=300)
            print(f'publisher caught up to {last} {time.monotonic()-began:.1f}s after the load ended', flush=True)
        names = sorted(p.name for p in (root/'wal').glob('10000.wal*'))
        published = [p for p in names if p.endswith('.published')]
        time.sleep(2)
        names = sorted(p.name for p in (root/'wal').glob('10000.wal*'))
        published = [p for p in names if p.endswith('.published')]
        print('wal files', names, flush=True)
        print('wal segments', len([n for n in names if not n.endswith(('.position', '.published', '.lock'))]),
              'published through', int.from_bytes((root/'wal'/published[0]).read_bytes()[:8], 'little') if published else '-', flush=True)
        return
    if args.cancel_blocked_drain:
        (root/'defer-trades').touch()
    observer = start('observer', [args.probe, 'observe'])
    wait(lambda: (root/'observer-ready').exists(), 'output observer')
    senders = [start(f'oms-{i}', [args.probe, str(i)]) for i in range(2)]
    status = lambda: api('status')['BTC_USDT']
    secondary = start_secondary(args, root, env, start) if args.redpanda else None
    if args.cancel_blocked_drain:
        wait(lambda: (root/'filled-without-trade-subscriber').exists(), 'same-fill order update')
        assert not status()['a']['drained']
        body = dict(id='blocked', slot='b', role='master', epoch=1)
        with ThreadPoolExecutor(max_workers=1) as executor:
            role = executor.submit(api, 'role', body)
            def held():
                if status()['a']['accepting']:
                    return None
                operation = api('operations/blocked')
                return operation if operation['phase'] == 'drain' else None
            pending = wait(held, 'drain blocked on mandatory trade', timeout=5)
            assert not role.done()
            started = time.monotonic()
            for _ in range(2):
                assert api('cancel', {'id':'blocked'})['phase'] == 'cancelled'
            assert time.monotonic() - started < 5, 'cancel waited for operation timeout'
            try:
                role.result(timeout=5)
            except RuntimeError as exc:
                assert 'handoff wait cancelled' in str(exc), exc
            else:
                raise AssertionError('undrained handoff unexpectedly granted')
        resumed = status()
        assert resumed['a']['primary'] and resumed['a']['epoch'] == 1
        assert not resumed['b']['primary'] and resumed['a']['accepting']
        print('cancelled held primary at', pending['cuts']['BTC_USDT'], 'same-fill order update delivered', flush=True)
        (root/'defer-trades').unlink()
    wait(lambda: min(status()['a']['outputs']) > 100, 'output on both OMS streams')
    if args.promote:
        promote_secondary(args, root, env, start, initial, senders, observer, secondary)
        return
    if args.crash_takeover:
        crash_takeover(args, root, api, status, initial, senders, observer, secondary)
        return
    if not args.continuous_observer:
        (root/'pause').touch()
        wait(lambda: (root/'paused').exists(), 'observer paused')
        observed = [int(n) for n in (root/'paused').read_text().split()]
        wait(lambda: all(high-low > 100 for high,low in zip(status()['a']['outputs'], observed)), 'old primary backlog')
    def change(route, body):
        nonlocal admin
        restarted = False
        started = time.monotonic()
        transitions = []
        def submit_change():
            if args.admin_console:
                if body['id'] not in change_ids:
                    change_ids[body['id']] = submit_admin(route, body)
                return api('operations/'+change_ids[body['id']])
            if not args.operator_cli:
                return api(route, body)
            cli = Path(__file__).resolve().parents[1]/'scripts/matcher-ops'
            command = ['upgrade', body['version']] if route == 'upgrade' else ['switch']
            output = sp.check_output([cli, '--config', config, *command, '--id', body['id']], text=True)
            assert 'PASS 撮合验收通过' in output, output
            print(output.strip(), flush=True)
            return api('operations/'+body['id'])
        with ThreadPoolExecutor(max_workers=1) as executor:
            post = executor.submit(submit_change)
            while not post.done():
                # This drill owns the original workers. Reap exited children as
                # a supervisor would, retaining each returncode for verification.
                for child in initial.values():
                    child.poll()
                path = config_root/f"op-{body['id']}.json"
                if path.exists():
                    state = json.loads(path.read_text())
                    phase = (state['phase'], [(s,n['phase']) for s,n in state.get('workers',{}).items()])
                    if (args.restart_admin and route == 'upgrade' and not restarted and
                            state.get('workers', {}).get('b', {}).get('phase') == 'stop'):
                        # Terminate only the control service after it persists the standby stop.
                        admin.kill()
                        admin.wait(timeout=3)
                        durable = json.loads(path.read_text())
                        assert durable['phase'] == 'prepare'
                        def old():
                            with socket.socket(socket.AF_UNIX) as ctl:
                                ctl.settimeout(2)
                                ctl.connect(str(config_root/'a.BTC_USDT.sock'))
                                ctl.sendall(b'{"cmd":"status"}\n')
                                return json.loads(ctl.makefile('rb').readline())['ok']
                        before = old()
                        def serving():
                            after = old()
                            assert after['primary'] and after['epoch'] == before['epoch'] == 3
                            assert after['pid'] == before['pid'] == initial['a'].pid
                            return after if all(y > x+100 for x,y in zip(before['outputs'], after['outputs'])) else None
                        after = wait(serving, 'old primary continued both OMS streams with controller offline')
                        try:
                            post.result(timeout=3)
                        except (OSError, URLError):
                            pass
                        else:
                            raise AssertionError('initial HTTP request survived terminated controller')
                        admin = start('admin-restarted', admin_cmd)
                        def recovered_operation():
                            try:
                                return api('operations/'+body['id'])
                            except URLError:
                                return None
                        assert wait(recovered_operation, 'HTTP controller restarted') == durable
                        print('HTTP restart at', durable['phase'], durable['workers']['b']['phase'],
                              'old primary output counters', before['outputs'], after['outputs'], flush=True)
                        post = executor.submit(submit_change)
                        restarted = True
                    if not transitions or transitions[-1][1] != phase:
                        transitions.append((round(1000*(time.monotonic()-started), 1),phase))
                time.sleep(.002)
            result = post.result()
        if args.restart_admin and route == 'upgrade':
            assert restarted, 'missed the persisted standby stop phase'
        elapsed = time.monotonic()-started
        assert result['phase'] == 'done' and submit_change() == result
        print(body['id'], 'cut', result['cuts']['BTC_USDT'], 'elapsed_ms', round(elapsed*1000,1),
              'observed phases (ms)', transitions, flush=True)
        return result['cuts']['BTC_USDT']
    first = change('role',dict(id='promote-b', slot='b', role='master', epoch=1))
    assert status()['b']['primary'] and not status()['a']['primary']
    wait(lambda: status()['b']['seq'] > first+500, 'continued traffic on b')
    second = change('role',dict(id='demote-b', slot='b', role='slave', epoch=2))
    assert status()['a']['primary'] and not status()['b']['primary']
    wait(lambda: status()['a']['seq'] > second+500, 'continued traffic on a')
    last = change('upgrade',dict(id='upgrade-both', slot='b', epoch=3, version='v2'))
    current = status()
    for slot in ('a','b'):
        node = current[slot]
        assert initial[slot].wait(timeout=5) == 0 and node['pid'] != initial[slot].pid
        assert node['version'] == 'v2' and node['primary'] == (slot == 'b')
        assert Path(f"/proc/{node['pid']}/exe").resolve() == args.replacement
        assert list((root/f'dr-{slot}'/'BTC_USDT').glob('*.sbe'))
    wait(lambda: status()['b']['seq'] > last+500, 'continued traffic after full replacement')
    if not args.continuous_observer:
        # Both original processes have exited and cannot hold old publication handles.
        (root/'pause').unlink()
    (root/'finish-cross').touch()
    wait(lambda: (root/'maker-remainder-cancelled').exists(), 'cross-OMS residual cancellation after upgrade')
    (root/'stop').touch()
    for child in senders:
        assert child.wait(timeout=15) == 0
    assert observer.wait(timeout=15) == 0
    print((root/'observer.log').read_text().strip(), flush=True)
    pairs = [int((root/f'pairs-{i}').read_text()) for i in range(2)]
    final = 2*sum(pairs) + 4
    wait(lambda: all(status()[slot]['seq'] == final for slot in ('a','b')), 'both workers caught up')
    wait(lambda: status()['b']['durable'] == final, 'new primary WAL reached final input')
    for change_id in ('promote-b','demote-b','upgrade-both'):
        change_id = change_ids.get(change_id, change_id)
        def reconciled():
            result = api('operations/'+change_id+'/reconciliation')
            assert result['status'] != 'invalid_evidence', result
            return result if result['status'] == 'complete' else None
        report = wait(reconciled, 'prefetch audit '+change_id)
        assert report['counts']['missed'] == 0, report
        print(change_id, 'prefetch', report['counts'], flush=True)
    # Validate the same history with each deployed binary.
    if secondary:
        check_secondary(root, secondary, final)
    for binary in dict.fromkeys((args.engine, args.replacement)):
        report = sp.check_output([binary, 'verify-input-wal', root/'wal/10000.wal', 'BTC_USDT', '711'], text=True)
        assert report.strip() == f'last_sequence={final}'
        print(f'{binary.name} verified {report.strip()}', flush=True)
    if args.phase_timing:
        from matcher_phase_timing import summarize
        for desk in range(2):
            summarize(root, desk)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ['engine','replacement','pg-writer','driver','probe']:
        parser.add_argument('--'+option, type=lambda s: Path(s).resolve(strict=True), required=True)
    parser.add_argument('--lightning-data', type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--env', action='append', default=[], metavar='K=V', help='extra environment for every drill process')
    parser.add_argument('--redpanda-cpus', help='docker cpuset for the throwaway Redpanda')
    parser.add_argument('--redpanda-smp', type=int, default=1, help='Redpanda cores; each gets 1 GiB (it aborts on out-of-memory below that)')
    parser.add_argument('--redpanda', action='store_true', help='replicate the WAL to a throwaway Redpanda and follow it with a secondary')
    parser.add_argument('--promote', action='store_true', help='with --redpanda: lose machine 1 and promote the secondary')
    parser.add_argument('--load', metavar='RATE,COUNT', help='only measure: paced mixed load of COUNT commands at RATE per second against the primary')
    parser.add_argument('--ipc-in-shm', action='store_true', help='keep the Aeron directory in /dev/shm while the rest stays under TMPDIR')
    parser.add_argument('--redpanda-outage', type=int, metavar='SECONDS', help='with --redpanda --load: stop Redpanda for SECONDS during the load, then start it again')
    parser.add_argument('--measure-lag', action='store_true', help='with --redpanda --load: time from a record becoming durable in the WAL to its arrival in Redpanda')
    parser.add_argument('--load-cpus', default='6,10', help='sender,receiver CPUs of --load')
    parser.add_argument('--crash-takeover', action='store_true', help='kill -9 the primary under load, then promote the standby with /takeover')
    parser.add_argument('--cores', help='optional a,b worker CPU numbers')
    parser.add_argument('--sequence-core', type=int, help='CPU for the active sequencer')
    parser.add_argument('--wal-core', type=int, help='CPU for the WAL writer and sync thread')
    parser.add_argument('--phase-timing', action='store_true',
                        help='group command-to-response and receive gaps by observed admin operation')
    parser.add_argument('--restart-admin', action='store_true', help='terminate the HTTP controller and resume the upgrade with its original operation ID')
    parser.add_argument('--continuous-observer', action='store_true', help='read reports throughout the handoff')
    parser.add_argument('--cancel-blocked-drain', action='store_true',
                        help='withhold the trade subscription and cancel a held handoff; then resume the original primary')
    parser.add_argument('--admin-console', type=lambda s: Path(s).resolve(strict=True), help='exercise the Rust admin API and verified receipts')
    parser.add_argument('--operator-cli', action='store_true', help='perform both switches and the rolling upgrade with matcher-ops, including idempotent verification')
    args = parser.parse_args()
    if args.admin_console and (args.operator_cli or args.restart_admin or args.phase_timing or not args.continuous_observer):
        parser.error('console drill needs --continuous-observer and a single controller')
    if args.operator_cli and (args.restart_admin or args.phase_timing):
        parser.error('--operator-cli runs separately from controller restart and phase timing')
    if args.phase_timing and (not args.continuous_observer or args.restart_admin or args.cancel_blocked_drain):
        parser.error('--phase-timing requires --continuous-observer and an uninterrupted control run')
    for tag, path in [('v1', args.engine), ('v2', args.replacement)]:
        print(tag, 'sha256', hashlib.sha256(path.read_bytes()).hexdigest(), flush=True)
    if args.engine.samefile(args.replacement):
        parser.error('supply an independently staged replacement executable')
    with tempfile.TemporaryDirectory(prefix='matcher-roll-') as scratch:
        root = Path(scratch)
        try:
            with contextlib.ExitStack() as cleanup:
                drill(args, root, cleanup)
        except BaseException:
            for log in sorted([*root.glob('*.log'), *(root/'ctl').glob('*.log')]):
                lines = log.read_text(errors='replace').splitlines()
                print(log.name, '\n'.join(lines[-8:]), file=sys.stderr)
                if os.environ.get('DRILL_KEEP_LOGS'):
                    Path(os.environ['DRILL_KEEP_LOGS']).mkdir(exist_ok=True)
                    (Path(os.environ['DRILL_KEEP_LOGS'])/log.name).write_text('\n'.join(lines))
            raise
        finally:
            # A replacement launched by the controller is outside the test parent's child list.
            marker = f'MATCHER_CONTROL_DIR={root}/ctl'.encode()
            def owned():
                paths = []
                for env in Path('/proc').glob('[0-9]*/environ'):
                    try:
                        if marker in env.read_bytes().split(b'\0'):
                            paths.append(env)
                    except (PermissionError, FileNotFoundError, ProcessLookupError):
                        pass
                return paths
            for env in owned():
                try:
                    fd = os.pidfd_open(int(env.parent.name))
                    try:
                        if marker not in env.read_bytes().split(b'\0'):
                            continue
                        signal.pidfd_send_signal(fd, signal.SIGKILL)
                        exited = select.poll()
                        exited.register(fd, select.POLLIN)
                        assert exited.poll(3000), f'drill process did not exit: {env}'
                    finally:
                        os.close(fd)
                except (FileNotFoundError, ProcessLookupError):
                    pass
            assert not owned(), 'test-owned processes remain'


if __name__ == '__main__':
    main()
