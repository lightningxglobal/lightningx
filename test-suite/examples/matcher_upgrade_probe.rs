//! Two independent OMS publishers and a pausable observer for matcher_upgrade.py.
use aeron_wrapper::{AeronClient, NoopLifecycle};
use lightning_model::OrderUpdateKind;
use lightning_transport::aeron::aeron_transport::DeskOrderPublisher;
use lightning_transport::wire::sbe::{self, CancelOrderRequest, NewOrderRequest};
use std::cell::RefCell;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const IPC: &str = "aeron:ipc";
const BASE: u64 = 1_000_000_000;
const CROSS: u64 = 2 * BASE;
const LOTS: i64 = 100_000;
const SYMBOL: [u8; 16] = *b"BTC_USDT\0\0\0\0\0\0\0\0";

// On Linux Aeron uses CLOCK_MONOTONIC, the same clock as Python monotonic_ns.
fn timestamp() -> i64 { unsafe { aeron_wrapper::bindings::aeron::aeron_nano_clock() } }

fn sender(desk: usize, client: Arc<AeronClient>) {
    let mut publisher = DeskOrderPublisher::new(client, IPC, 10000).unwrap();
    let stream = 200 + desk as i32;
    let mut samples = std::env::var_os("MATCHER_TEST_PHASE_TIMING").map(|_| Vec::with_capacity(65536));
    let mut crossing_done = false;
    let offer_cross = |publisher: &mut DeskOrderPublisher, samples: &mut Option<Vec<_>>, order_id, cancel| {
        if let Some(rows) = samples { rows.push((order_id, cancel, timestamp())); }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            publisher.do_work();
            let result = if cancel {
                publisher.publish_cancel(&CancelOrderRequest { order_id, participant_id: 13,
                    response_stream_id: stream, _pad: [0;4] })
            } else {
                publisher.publish_new_order(&NewOrderRequest { client_order_id: order_id,
                    participant_id: if desk == 1 { 13 } else { 12 }, price_ticks: 5_000_100,
                    quantity_lots: if desk == 1 { 3*LOTS } else { LOTS }, side: desk as u8,
                    time_in_force: 0, reduce_only: 0, response_stream_id: stream, _pad:[0;9], symbol:SYMBOL })
            };
            if result.is_ok() { break; }
            assert!(Instant::now()<deadline, "cross-OMS publication stalled");
        }
    };
    if desk == 1 {
        offer_cross(&mut publisher, &mut samples, CROSS, false);
    } else {
        while !Path::new("maker-accepted").exists() { publisher.do_work(); std::thread::sleep(Duration::from_millis(1)); }
        offer_cross(&mut publisher, &mut samples, CROSS+1, false);
    }
    let mut pairs = 0u64;
    let mut due = Instant::now();
    while !Path::new("stop").exists() {
        if !crossing_done && ((desk == 0 && Path::new("finish-cross").exists())
            || (desk == 1 && Path::new("second-cross-filled").exists())) {
            offer_cross(&mut publisher, &mut samples, if desk == 0 { CROSS+2 } else { CROSS }, desk == 1);
            crossing_done = true;
        }
        let id = BASE * desk as u64 + 2 * pairs + 1;
        let deadline = Instant::now() + Duration::from_secs(15);
        for second in [false, true] {
            if let Some(rows) = &mut samples {
                let cancel = desk == 1 && second;
                rows.push((id + u64::from(second && !cancel), cancel, timestamp()));
            }
            loop {
                publisher.do_work();
                let result = if desk == 1 && second {
                    publisher.publish_cancel(&CancelOrderRequest {
                        order_id: id, participant_id: 13, response_stream_id: stream, _pad: [0; 4],
                    })
                } else {
                    publisher.publish_new_order(&NewOrderRequest {
                        client_order_id: id + u64::from(second),
                        participant_id: if desk == 1 { 13 } else if second { 12 } else { 11 },
                        price_ticks: 5_000_000 - desk as i64,
                        quantity_lots: 100_000, side: u8::from(desk == 0 && !second),
                        time_in_force: 0, reduce_only: 0, response_stream_id: stream,
                        _pad: [0; 9], symbol: SYMBOL,
                    })
                };
                if result.is_ok() { break; }
                assert!(Instant::now() < deadline, "OMS {desk} input stalled");
            }
        }
        pairs += 1;
        due += Duration::from_micros(200);
        if let Some(delay) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(delay);
        }
    }
    if let Some(rows) = samples {
        let mut out = BufWriter::new(fs::File::create(format!("sends-{desk}")).unwrap());
        for (id,cancel,t) in rows { writeln!(out, "{id} {} {t}", u8::from(cancel)).unwrap(); }
        out.flush().unwrap();
    }
    let tmp = format!("pairs-{desk}.tmp");
    fs::write(&tmp, pairs.to_string()).unwrap();
    fs::rename(tmp, format!("pairs-{desk}")).unwrap();
}

fn receiver(client: Arc<AeronClient>) {
    let updates = [Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new()))];
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
    let qty = rules.lots_to_quantity(LOTS);
    let private_trades = Rc::new(RefCell::new(Vec::new()));
    let timing = std::env::var_os("MATCHER_TEST_PHASE_TIMING").is_some();
    let received_at = [Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new()))];
    let mut subscriptions = Vec::new();
    for (desk, history) in updates.iter().enumerate() {
        let history = history.clone();
        let private = private_trades.clone();
        let times = received_at[desk].clone();
        subscriptions.push(client.add_subscription(IPC, 200 + desk as i32, 256, move |frame: &[u8]| {
            if timing { times.borrow_mut().push(timestamp()); }
            let m = sbe::decode_order_update(frame).unwrap();
            let (id, kind) = (m.order_id, m.kind);
            if id >= CROSS {
                let expected_owner = if desk == 0 { 12 } else { 13 };
                assert_eq!({m.participant_id}, expected_owner);
                let marker = match (id, kind) {
                    (CROSS, 1) => Some("maker-accepted"),
                    (CROSS, 4) => { assert_eq!({m.fill_qty}, qty); Some("maker-remainder-cancelled") }
                    (_, 2) if id == CROSS+2 => Some("second-cross-filled"),
                    (_, 2) if id == CROSS+1 => Some("first-cross-filled"),
                    (_, 6) => { assert_eq!({m.client_order_id}, CROSS); None }
                    _ => panic!("unexpected cross-OMS order update"),
                };
                if desk == 0 { assert_eq!({m.fill_qty}, qty); }
                if let Some(name) = marker { fs::write(name, "").unwrap(); }
            }
            if kind == OrderUpdateKind::TakerExecution.code() {
                private.borrow_mut().push((m.taker_trade_id().unwrap(), id, m.client_order_id,
                                           m.fill_price.to_bits(), m.fill_qty.to_bits()));
            }
            history.borrow_mut().push((m.sequence, id, kind, Instant::now()));
        }, NoopLifecycle).unwrap());
    }
    let trades = Rc::new(RefCell::new(Vec::new()));
    let public_trades = Rc::new(RefCell::new(Vec::new()));
    let subscribe_trades = || {
        let received = trades.clone();
        let public = public_trades.clone();
        client.add_subscription(IPC, 3, 256, move |frame: &[u8]| {
            assert_eq!(u16::from_le_bytes(frame[2..4].try_into().unwrap()), sbe::TEMPLATE_TRADE_NOTIFICATION);
            let field = |pos| u64::from_le_bytes(frame[pos..pos + 8].try_into().unwrap());
            let taker = field(16);
            assert_eq!(frame[48], 0, "taker buys");
            assert_eq!(frame[56..72], SYMBOL);
            let ticks = if taker >= CROSS { 5_000_100 } else { 5_000_000 };
            assert_eq!(f64::from_bits(field(32)), rules.ticks_to_price(ticks));
            assert_eq!(f64::from_bits(field(40)), qty);
            public.borrow_mut().push((field(8), taker, field(24), field(32), field(40)));
            received.borrow_mut().push((field(8), taker, field(24)));
        }, NoopLifecycle).unwrap()
    };
    let defer = Path::new("defer-trades").exists();
    let mut fills = if defer { None } else { Some(subscribe_trades()) };
    let mut ready = false;
    let mut quiet_since = None;
    loop {
        client.do_work();
        if fills.is_none() && !Path::new("defer-trades").exists() { fills = Some(subscribe_trades()); }
        if !ready && subscriptions.iter().all(|s| s.is_connected()) && (defer || fills.as_ref().unwrap().is_connected()) {
            fs::write("observer-ready", "").unwrap();
            ready = true;
        }
        if Path::new("pause").exists() {
            if !Path::new("paused").exists() {
                fs::write("paused.tmp", format!("{} {}", updates[0].borrow().len(), updates[1].borrow().len())).unwrap();
                fs::rename("paused.tmp", "paused").unwrap();
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        for sub in &mut subscriptions { sub.poll(); }
        if let Some(sub) = &mut fills {
            sub.poll();
        } else if Path::new("first-cross-filled").exists()
            && !Path::new("filled-without-trade-subscriber").exists() {
            fs::write("filled-without-trade-subscriber", "").unwrap();
        }
        if let (Ok(a), Ok(b)) = (fs::read_to_string("pairs-0"), fs::read_to_string("pairs-1")) {
            let a: usize = a.parse().unwrap();
            let b: usize = b.parse().unwrap();
            if updates[0].borrow().len() >= 3*a+4 && updates[1].borrow().len() >= 2*b+2 && trades.borrow().len() >= a+2 {
                if quiet_since.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(200) { continue; }
                for (desk, pairs) in [a, b].into_iter().enumerate() {
                    let actual = updates[desk].borrow();
                    if timing {
                        let times = received_at[desk].borrow();
                        assert_eq!(times.len(), actual.len());
                        let mut out = BufWriter::new(fs::File::create(format!("receives-{desk}")).unwrap());
                        for (row,t) in actual.iter().zip(times.iter()) {
                            writeln!(out, "{} {} {t}", row.1, row.2).unwrap();
                        }
                        out.flush().unwrap();
                    }
                    let kinds = if desk == 0 { vec![OrderUpdateKind::Accepted, OrderUpdateKind::TakerExecution, OrderUpdateKind::Filled] }
                                else { vec![OrderUpdateKind::Accepted, OrderUpdateKind::Canceled] };
                    for (i, &(seq, _, _, _)) in actual.iter().enumerate() { assert_eq!(seq, i as u64+1); }
                    let max_gap = actual.windows(2).map(|w| w[1].3-w[0].3).max().unwrap();
                    println!("OMS {desk} maximum observed inter-report gap {max_gap:?}");
                    let special: Vec<_> = actual.iter().filter(|u| u.1 >= CROSS).map(|u|(u.1,u.2)).collect();
                    if desk == 0 { assert_eq!(special, [(CROSS+1,6),(CROSS+1,2),(CROSS+2,6),(CROSS+2,2)]); }
                    else { assert_eq!(special, [(CROSS,1),(CROSS,4)]); }
                    let normal: Vec<_> = actual.iter().filter(|u| u.1 < CROSS).collect();
                    assert_eq!(normal.len(), pairs*kinds.len());
                    for (idx, &&(_, id, kind, _)) in normal.iter().enumerate() {
                        let phase = idx % kinds.len();
                        let expected_id = BASE * desk as u64 + 2*(idx/kinds.len()) as u64 + 1 + u64::from(desk == 0 && phase != 0);
                        assert_eq!((id,kind), (expected_id,kinds[phase].code() as u8));
                    }
                }
                let trades = trades.borrow();
                assert_eq!(trades.len(), a+2);
                for (i, &(seq, _, _)) in trades.iter().enumerate() { assert_eq!(seq, i as u64+1); }
                let special: Vec<_> = trades.iter().filter(|t| t.1 >= CROSS).map(|t|(t.1,t.2)).collect();
                assert_eq!(special, [(CROSS+1,CROSS),(CROSS+2,CROSS)]);
                assert_eq!(*private_trades.borrow(), *public_trades.borrow());
                for (i, &(_,taker,maker)) in trades.iter().filter(|t| t.1 < CROSS).enumerate() {
                    let i = i as u64;
                    assert_eq!((taker,maker), (2*i+2, 2*i+1));
                }
                println!("cross-OMS maker {CROSS}: {} lots entered, two fills of {LOTS} lots, {LOTS} lots canceled", 3*LOTS);
                println!("OMS pairs {a} {b}, contiguous updates {} {}, trades {}", 3*a+4, 2*b+2, a+2);
                return;
            }
        }
    }
}


/// `probe load RATE COUNT WARMUP SEND_CPU RECV_CPU`: paced mixed load for the WAL cost comparison.
/// Each 20 commands are 10 resting buys, one sell that fills the best of them, and 9 cancels.
fn load(client: Arc<AeronClient>, args: &[String]) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let num = |i: usize| args[i].parse::<u64>().unwrap();
    let (rate, count, warmup) = (num(0), num(1) as usize, num(2) as usize);
    let (send_cpu, recv_cpu) = (num(3) as usize, num(4) as usize);
    let cycles = (count + warmup).div_ceil(20);
    let warm_cycles = warmup.div_ceil(20);
    #[cfg(target_os = "linux")]
    let pin = |cpu: usize| unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        assert_eq!(libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set), 0, "pin to CPU {cpu}");
    };
    #[cfg(not(target_os = "linux"))]
    let pin = |_cpu: usize| {};
    use std::sync::atomic::AtomicI64;
    let sending_done = Arc::new(AtomicBool::new(false));
    let retries = Arc::new(AtomicU64::new(0));
    let table = || Arc::new((0..cycles * 10).map(|_| AtomicI64::new(0)).collect::<Vec<_>>());
    let (accept, cancel) = (table(), table());
    let seen = Arc::new(AtomicU64::new(0));
    // Commands the engine refused under overload (rejected orders, rejected cancels).
    let refused = Arc::new(AtomicU64::new(0));
    // Only this thread drives the Aeron client; the receiver thread merely polls the subscriptions.
    let (a, c, n, r) = (accept.clone(), cancel.clone(), seen.clone(), refused.clone());
    let updates = client.add_subscription(IPC, 200, 256, move |frame: &[u8]| {
        let now = timestamp();
        let m = sbe::decode_order_update(frame).unwrap();
        if m.kind == 5 || m.kind == 7 {
            r.fetch_add(1, Ordering::Relaxed);
            n.fetch_add(1, Ordering::Release);
            return;
        }
        let slot = (m.order_id.wrapping_sub(BASE)) as usize;
        if slot >= a.len() { return; }
        match m.kind {
            1 => { a[slot].store(now, Ordering::Relaxed); n.fetch_add(1, Ordering::Release); }
            4 => { c[slot].store(now, Ordering::Relaxed); n.fetch_add(1, Ordering::Release); }
            _ => {}
        }
    }, NoopLifecycle).unwrap();
    // The engine requires a trade subscriber; this load discards what it reads.
    let trades = client.add_subscription(IPC, 3, 256, |_: &[u8]| {}, NoopLifecycle).unwrap();
    let mut publisher = DeskOrderPublisher::new(client.clone(), IPC, 10000).unwrap();
    let connected = Instant::now() + Duration::from_secs(60);
    while !(updates.is_connected() && trades.is_connected()) {
        publisher.do_work();
        assert!(Instant::now() < connected, "subscriptions never connected");
        std::thread::sleep(Duration::from_millis(1));
    }
    let receiver = {
        let (done, seen) = (sending_done.clone(), seen.clone());
        std::thread::spawn(move || {
            pin(recv_cpu);
            let (mut updates, mut trades) = (updates, trades);
            let expected = (cycles * 19) as u64;
            let mut last = (0u64, Instant::now());
            loop {
                updates.poll();
                trades.poll();
                let got = seen.load(Ordering::Acquire);
                if got >= expected { break; }
                if got != last.0 { last = (got, Instant::now()); }
                if done.load(Ordering::Acquire) && last.1.elapsed() > Duration::from_secs(20) { break; }
            }
        })
    };
    pin(send_cpu);
    let mut send_accept = vec![0i64; cycles * 10];
    let mut send_cancel = vec![0i64; cycles * 10];
    let period_ns = 1_000_000_000.0 / rate as f64;
    let mut begin = timestamp();
    let mut sent = 0u64;
    let mut base = 0u64;
    let slices = (cycles * 20).div_ceil(50_000) + 1;
    let (mut lag_max, mut offer_max) = (vec![0i64; slices], vec![0i64; slices]);
    let mut offer = |publisher: &mut DeskOrderPublisher, cancel: Option<u64>, order: Option<(u64, u8, i64)>| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            publisher.do_work();
            let result = match (cancel, order) {
                (Some(order_id), _) => publisher.publish_cancel(&CancelOrderRequest {
                    order_id, participant_id: 13, response_stream_id: 200, _pad: [0; 4] }),
                (_, Some((id, side, price))) => publisher.publish_new_order(&NewOrderRequest {
                    client_order_id: id, participant_id: 13, price_ticks: price, quantity_lots: LOTS, side,
                    time_in_force: 0, reduce_only: 0, response_stream_id: 200, _pad: [0; 9], symbol: SYMBOL }),
                _ => unreachable!(),
            };
            if result.is_ok() { return; }
            retries.fetch_add(1, Ordering::Relaxed);
            assert!(Instant::now() < deadline, "input stalled");
        }
    };
    for cycle in 0..cycles {
        if cycle == warm_cycles {
            // Warm-up is a closed phase: wait for every reply, let the engine settle, then start the clock.
            let until = Instant::now() + Duration::from_secs(60);
            while seen.load(Ordering::Acquire) < (warm_cycles * 19) as u64 {
                publisher.do_work();
                if refused.load(Ordering::Relaxed) > 0 && Instant::now() >= until { break; }
                assert!(Instant::now() < until + Duration::from_secs(5) || refused.load(Ordering::Relaxed) > 0, "warm-up replies never completed");
            }
            let settle = Instant::now() + Duration::from_millis(500);
            while Instant::now() < settle { publisher.do_work(); }
            begin = timestamp();
            base = sent;
        }
        for step in 0..20 {
            let due = begin + ((sent - base) as f64 * period_ns) as i64;
            while timestamp() < due { publisher.do_work(); }
            let now = timestamp();
            let slice = (sent - base) as usize / 50_000;
            lag_max[slice] = lag_max[slice].max(now - due);
            match step {
                0..=9 => {
                    send_accept[cycle * 10 + step] = now;
                    offer(&mut publisher, None, Some((BASE + (cycle * 10 + step) as u64, 0, 4_999_000 + step as i64)));
                }
                10 => offer(&mut publisher, None, Some((3 * BASE + cycle as u64, 1, 4_999_009))),
                _ => {
                    let k = step - 11;
                    send_cancel[cycle * 10 + k] = now;
                    offer(&mut publisher, Some(BASE + (cycle * 10 + k) as u64), None);
                }
            }
            offer_max[slice] = offer_max[slice].max(timestamp() - now);
            sent += 1;
        }
    }
    let sent_at = timestamp();
    sending_done.store(true, Ordering::Release);
    receiver.join().unwrap();
    let load = |t: &Vec<AtomicI64>| t.iter().map(|x| x.load(Ordering::Relaxed)).collect::<Vec<_>>();
    let (accept, cancel) = (load(&accept), load(&cancel));
    let mut errors = 0u64;
    let mut lat = |sent: &[i64], got: &[i64], ks: &[usize]| {
        let mut v = Vec::new();
        for cycle in warm_cycles..cycles {
            for &k in ks {
                let i = cycle * 10 + k;
                if got[i] == 0 { errors += 1; continue; }
                v.push((got[i] - sent[i]) as f64 / 1000.0);
            }
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v
    };
    if std::env::var_os("LOAD_TIMELINE").is_some() {
        // Per 50,000-command slice of the run: where do the slow replies sit in time?
        for slice in 0..cycles.div_ceil(2500) {
            let mut v: Vec<f64> = (slice * 2500..((slice + 1) * 2500).min(cycles))
                .flat_map(|c| (0..10).map(move |k| c * 10 + k))
                .filter(|&i| accept[i] != 0)
                .map(|i| (accept[i] - send_accept[i]) as f64 / 1000.0).collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let at_ms = (send_accept[slice * 25000] - begin) as f64 / 1e6;
            // Wall-clock second of this slice's first command, so it can be lined up with system samples.
            let wall = {
                let mut real = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut real) };
                let real_ns = real.tv_sec as i64 * 1_000_000_000 + real.tv_nsec as i64;
                (real_ns - timestamp() + send_accept[slice * 25000]) as f64 / 1e9
            };
            println!("slice {slice:3} at {at_ms:8.1} ms wall {wall:.3}: n={} p50={:.2} p99={:.2} max={:.1} us | sender lag max {:.1} us, one offer max {:.1} us",
                v.len(), v[v.len() / 2], v[(v.len() as f64 * 0.99) as usize], v[v.len() - 1],
                lag_max[slice] as f64 / 1000.0, offer_max[slice] as f64 / 1000.0);
        }
    }
    let accepts = lat(&send_accept, &accept, &(0..10).collect::<Vec<_>>());
    let cancels = lat(&send_cancel, &cancel, &(0..9).collect::<Vec<_>>());
    let q = |v: &[f64], p: f64| v[((v.len() as f64 * p) as usize).min(v.len() - 1)];
    let drained = cancel.iter().chain(accept.iter()).copied().max().unwrap_or(sent_at);
    println!("refused={}", refused.load(Ordering::Relaxed));
    println!("load rate={rate} commands={} errors={errors} publish_retries={} sent_per_s={:.0} completed_per_s={:.0} drain_us={:.1}",
        (cycles - warm_cycles) * 20, retries.load(Ordering::Relaxed), (sent - base) as f64 * 1e9 / (sent_at - begin) as f64,
        (sent - base) as f64 * 1e9 / (drained - begin) as f64, (drained - sent_at) as f64 / 1000.0);
    for (name, v) in [("accepted", &accepts), ("cancelled", &cancels)] {
        println!("{name}: n={} p50={:.3} p90={:.3} p99={:.3} p99.9={:.3} max={:.3} us",
            v.len(), q(v, 0.5), q(v, 0.9), q(v, 0.99), q(v, 0.999), v[v.len() - 1]);
    }
}

fn main() {
    let client = Arc::new(AeronClient::new(&std::env::var("AERON_DIR").unwrap()).unwrap());
    match std::env::args().nth(1).as_deref() {
        Some("observe") => receiver(client),
        Some("load") => load(client, &std::env::args().skip(2).collect::<Vec<_>>()),
        Some("0") => sender(0, client),
        Some("1") => sender(1, client),
        _ => panic!("expected observe, 0, or 1"),
    }
}
