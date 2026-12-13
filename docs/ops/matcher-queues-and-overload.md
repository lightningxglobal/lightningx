# Matcher queues and overload: what to set and why

Policy: **the matching hot path never waits for I/O. During overload it refuses ordinary commands
and retains an OMS forced-liquidation IOC at the input head until it can be admitted.** Queue sizes
remain configurable.

## Path of a command

```
OMS --Aeron--> sequencer thread --rtrb (LOCAL)--> matching thread --Aeron--> OMS
                    |
                    +--rtrb (WAL ring)--> collector -> writer -> sync   (disk, off the hot path)
                    +--Aeron IPC--> standby
```

The matching thread replies without waiting for the disk, so the WAL queues do not add latency to
a command. They decide how much acknowledged-but-not-yet-durable data can exist.

## What happens when a queue is full

| Full queue | Meaning | Result |
|---|---|---|
| LOCAL ring | matching thread is behind (or stuck on a slow OMS reader) | ordinary new order `Rejected(system_busy)`, cancel `CancelRejected(system_busy)`; output sequence 0 and no WAL or replication. An OMS forced-liquidation IOC stays at the input head |
| WAL ring | disk is behind and the backlog hit its cap | same policy |
| Standby shadow buffer | a preparing standby is behind | the standby reports `shadow OMS buffer full` and fails preparation |

A refused order never reached the book. A refused cancel leaves the order live; the user may retry.
The OMS logs `cancel of order .. refused by the engine` and changes no state. If Aeron cannot take
the refusal itself it is dropped and counted (`refusals not delivered` in the log line below).

Only the OMS risk engine sets the forced-liquidation marker. A retained IOC keeps its existing
order ID, takes its sequence when capacity returns, and uses the normal WAL and matching path.
The sequencer continues servicing its driver and controls. Intake behind the retained head waits
to preserve stream order. A planned handoff includes the retained IOC in the source horizon, and
graceful shutdown sequences it before taking the final cut. Upgrade the matcher before the OMS
when rolling out the marker.

### Exception: forced liquidation IOC waits

When the matcher input is full, ordinary commands are refused at once (`system_busy`). A forced
liquidation IOC is not: it keeps its place at the head of the matcher input and waits. This is
deliberate (product decision): a forced order that is refused and re-enters late is worse than
one that waits. Do not add a timeout that abandons it. Covered by the ignored test
`overloaded_forced_ioc_keeps_its_place_across_handoff` (needs an Aeron media driver).

## The settings

All are environment variables of the engine, read once at start. A value that is not a positive
integer aborts start-up. The effective value is logged at start.

| Variable | Default | Unit / size | What it bounds |
|---|---|---|---|
| `MATCHER_LOCAL_QUEUE` | 262,144 | frames of 89 B (22 MiB) | commands waiting for the matching thread; **this is the latency knob** |
| `MATCHER_WAL_QUEUE` | 1,048,576 | frames of 89 B (89 MiB) | commands waiting for the WAL collector |
| `MATCHER_WAL_BACKLOG_MB` | 512 | MiB | WAL bytes accepted but not yet durable |
| `MATCHER_SHADOW_QUEUE` | 262,144 | commands | what a preparing standby may buffer |

### Choosing `MATCHER_LOCAL_QUEUE` (latency vs refusals)

A command can wait in this ring for at most `capacity / processing rate`:

| Target worst queueing delay | at 200k/s | at 1M/s |
|---|---|---|
| 10 ms | 2,000 | 10,000 |
| 50 ms | 10,000 | 50,000 |
| 260 ms (default) | 52,000 | 262,144 |

Pick the delay you are willing to impose on a user, multiply by the sustained rate you expect, and
round up. A smaller ring refuses earlier and keeps latency low; a larger one accepts more through
bursts and stalls and lets the tail grow. Raising it later is safe and needs only a restart.

### Choosing `MATCHER_WAL_BACKLOG_MB` (how much may be non-durable)

This is a durability window, not a latency setting. At about 94 B per command, the default 512 MiB is about 5 s
at 1M/s. If the machine dies, acknowledged commands inside that window are what the disk lost
(the standby and the Redpanda WAL topic cover part of it). Lower it to shrink the window, raise it to ride out longer disk stalls (4096 MiB is about 43 s at
1M/s). When the cap is reached the collector stops draining, the WAL ring
fills and commands are refused.

### Choosing `MATCHER_WAL_QUEUE`

It only has to ride out the moment a stall starts, before the backlog cap is the limiting factor. The
default is fine; raise it only if refusals appear while the log shows the backlog far below its cap.

### Sizing for the disk

On the consumer NVMe test machine `fdatasync` took 100 ms to 2.7 s occasionally, even at 60 MB/s.
Those stalls now cost nothing on the hot path; they only grow the backlog. Size the backlog cap
for the longest stall you expect times the write rate.

## CPU placement: the sequencer must be on an isolated core

The queues above absorb a stall; they do not make a stall harmless. The sequencer thread
(`seq-<symbol>`) is the one thread every command passes through, so if the scheduler takes its CPU
away, every command behind it waits.

- Pin it with `ENGINE_SEQUENCE_CORES` (one core per pair, comma separated), and the matching
  threads with `ENGINE_MATCH_CORES`. Put the sequencer on a core that is isolated from the
  scheduler (`isolcpus` / `nohz_full`), like the matching threads, not on a general-purpose core.
- `ENGINE_WAL_CORES` (WAL writer and sync threads) may sit on a general-purpose core: it is off the
  hot path and only grows the backlog when delayed.
- Do not share a core with the Aeron media driver or with the process that reads replies; on the
  Linux test machine the driver is on core 4 and the probe's reply reader on core 10, and putting the
  sequencer on either made latency far worse.
- Keep the SMT sibling of a pinned core idle (siblings are adjacent there: 8 and 9, 4 and 5).

Why: on the test machine the sequencer was on a general-purpose core (12) alongside desktop
background tasks. In 2–3 of 30–40 one-second runs it was kept off the CPU for 3.0 ms (the scheduler
time slice) and the WAL thread on core 14 waited as long at the same moment. Commands queued for
those 3 ms and drained afterwards, so the maximum latency was 3.0 ms; nothing was refused, because
about 3,000 queued commands is far below the local ring. The task that took the CPU was not
identified, and the same run on an isolated core was not completed, so treat the isolated-core
placement as the required setting and the cause as probable, not proven.

## What to watch

- `matcher is overloaded: N commands refused so far, M refusals not delivered` (warns on the first
  refusal and every 65,536). Any occurrence means a queue filled; check which one below.
- `matcher WAL is N MiB behind the disk` and `matcher WAL caught up with the disk after ..`: the
  backlog is growing / drained. Frequent occurrences mean a slow disk.
- OMS `cancel of order .. refused by the engine`: users are retrying cancels during overload.
- Which queue filled: backlog near its cap means the disk; a normal backlog with refusals means the
  matching thread (or the OMS reply reader) is behind.

## Not yet covered

- The Aeron IPC term window of the reply streams is still the Aeron default; a smaller window would
  make an unread OMS push back sooner.
- Overload behaviour has unit tests and one measured run on the Linux test machine (see docs/perf/2026-12-12-stalls-wal-decoupling-and-overload.md); per-command accounting against engine counters is not done.
