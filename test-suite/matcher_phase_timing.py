"""Test-only timing for the two-slot Linux drill using CLOCK_MONOTONIC."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import sys
from time import monotonic_ns


def timed_admin(config, port):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
    from matcher_admin import Pair, serve

    class TimedPair(Pair):
        def __init__(self, settings):
            super().__init__(settings)
            self.windows = []
            self.held_at = {}

        def call(self, slot, symbol, /, cmd='status', **params):
            start = monotonic_ns()
            result = super().call(slot, symbol, cmd, **params)
            if cmd == 'snapshot':
                self.windows.append(('snapshot', start, monotonic_ns()))
            elif cmd == 'hold':
                self.held_at.setdefault(symbol, start)
            elif cmd == 'release' and symbol in self.held_at:
                self.windows.append(('handoff', self.held_at.pop(symbol), monotonic_ns()))
            elif cmd == 'resume':
                self.held_at.pop(symbol, None)
            return result

        def until(self, test, detail):
            start = monotonic_ns()
            super().until(test, detail)
            if detail == 'replacement worker startup' or detail.startswith('replacement catching up '):
                self.windows.append(('startup+catchup', start, monotonic_ns()))

        def do(self, request):
            start = monotonic_ns()
            result = super().do(request)
            self.windows.append(('other-admin', start, monotonic_ns()))
            # The probe reads this after the last HTTP request finishes.
            Path('phase-windows.json').write_text(json.dumps(self.windows))
            return result

    serve(TimedPair(json.loads(config.read_text())), port)


def summarize(root, desk):
    windows = json.loads((root/'phase-windows.json').read_text())
    def phase(t):
        # The overall administrative request contains the narrower operation windows.
        for name, start, end in windows:
            if start <= t < end:
                return name
        return 'normal'

    def rows(name):
        for line in (root/f'{name}-{desk}').read_text().splitlines():
            yield tuple(map(int, line.split()))

    sent = {(order, cancel): at for order, cancel, at in rows('sends')}
    delays, gaps = defaultdict(list), defaultdict(list)
    previous = None
    for order, kind, received in rows('receives'):
        if previous is not None:
            assert received >= previous
            gaps[phase(received)].append(received-previous)
        previous = received
        if kind == 6:  # The same taker request also produces its terminal FILLED.
            continue
        started = sent.pop((order, int(kind == 4)))
        assert received >= started, 'sender and observer clocks differ'
        delays[phase(started)].append(received-started)
    assert not sent, 'command without a matching response'

    def quantiles(values):
        if not values:
            return 'n=0'
        values.sort()
        percentiles = [values[(len(values)*n+99)//100-1] for n in (50, 99, 100)]
        return f'n={len(values)} ' + '/'.join(f'{n/1000:.3f}' for n in percentiles)

    # Each command contributes one sample; inter-report gaps include all private frames.
    for group in ('normal', 'snapshot', 'startup+catchup', 'handoff', 'other-admin'):
        print(f'OMS {desk} {group}: send-to-response {quantiles(delays[group])}; '
              f'inter-report {quantiles(gaps[group])} (p50/p99/max us)')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('config', type=Path)
    parser.add_argument('--port', type=int, required=True)
    args = parser.parse_args()
    timed_admin(args.config, args.port)
