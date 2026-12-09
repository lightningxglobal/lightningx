use super::*;

#[test]
#[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
fn persist_subscriber_drains_burst_without_dropping() {
    let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
    let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
    let mut subscriber = PersistSubscriber::new(client.clone(), "aeron:ipc", 703201).unwrap();
    let mut publisher = PersistPublisher::new(client.clone(), "aeron:ipc", 703201).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !subscriber.is_connected() {
        assert!(
            std::time::Instant::now() < deadline,
            "subscription never connected"
        );
        client.do_work();
    }

    // Fill the IPC image before polling so several batches are ready at once.
    let count = 2 * 10_000;
    for seq in 1..=count {
        let mut frame = PersistFrame::zero();
        frame.seq = seq;
        while publisher.publish(&frame).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "publish stalled at {seq}"
            );
            client.do_work();
        }
    }

    for expected in 1..=count {
        loop {
            let frame = subscriber.poll();
            assert_eq!(
                subscriber.dropped_frames(),
                0,
                "persist callback ring overflowed"
            );
            if let Some(frame) = frame {
                let seq = frame.seq;
                assert_eq!(seq, expected);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing persist frame {expected}"
            );
            client.do_work();
        }
    }
    assert!(subscriber.poll().is_none());
}

#[test]
#[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
fn desk_updates_drain_buffered_messages_before_polling_again() {
    let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
    let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
    let channel = "aeron:ipc";
    let stream = 703202;
    let mut subscriber = DeskOrderUpdateSubscriber::new(client.clone(), channel, stream).unwrap();
    let mut publisher = AeronOrderUpdatePublisher::new(client.clone(), channel, stream).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut publish = |id| {
        while publisher
            .publish(&OrderUpdateMsg::accepted(id, id, 1, 0))
            .is_err()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "order update publish timed out"
            );
            client.do_work();
        }
    };

    publish(1);
    publish(2);
    while subscriber.rx.slots() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "initial order updates did not arrive"
        );
        client.do_work();
        subscriber.subscriber.lock().poll();
    }

    publish(3);
    let first = subscriber.poll().expect("buffered update");
    let order_id = first.order_id;
    assert_eq!(order_id, 1);
    assert_eq!(
        subscriber.rx.slots(),
        1,
        "new Aeron traffic was polled before the buffer drained"
    );
    let second = subscriber.poll().expect("second buffered update");
    let order_id = second.order_id;
    assert_eq!(order_id, 2);
    assert_eq!(subscriber.rx.slots(), 0);

    loop {
        if let Some(third) = subscriber.poll() {
            let order_id = third.order_id;
            assert_eq!(order_id, 3);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "third update did not arrive"
        );
        client.do_work();
    }
}

#[test]
#[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
fn live_order_poll_limits_backlog_without_reordering() {
    let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
    let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
    let channel = "aeron:ipc";
    let stream = 703203;
    let mut subscriber = AeronOrderSubscriber::new(client.clone(), channel, stream).unwrap();
    let mut publisher = DeskOrderPublisher::new(client.clone(), channel, stream).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

    let count = 600;
    for order_id in 1..=count {
        let request = NewOrderRequest {
            client_order_id: order_id,
            participant_id: 1,
            price_ticks: 100,
            quantity_lots: 1,
            side: 0,
            time_in_force: 0,
            response_stream_id: 200,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: crate::pack_str16("BTC_USDT"),
        };
        while publisher.publish_new_order(&request).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "order publication timed out"
            );
            client.do_work();
        }
    }

    for expected in 1..=count {
        let request = loop {
            match subscriber.poll() {
                Some(InboundMsg::NewOrder(request)) => break request,
                Some(other) => panic!("unexpected command: {other:?}"),
                None => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "order {expected} missing"
                    );
                    client.do_work();
                }
            }
        };
        let order_id = request.client_order_id;
        assert_eq!(order_id, expected);
        assert!(
            subscriber.rx.slots() < 256,
            "polled past the live batch limit"
        );
    }
    assert_eq!(subscriber.dropped_messages(), 0);
    assert!(subscriber.poll().is_none());
}

#[test]
#[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
fn ingress_batch_ring_drains_two_backlogged_oms_sessions() {
    let dir = std::env::var("AERON_DIR").unwrap();
    let client = Arc::new(AeronClient::new(&dir).unwrap());
    let stream = 703205;
    let mut sub = AeronOrderSubscriber::<PositionedOrder<InboundMsg>>::for_frames(client.clone(), "aeron:ipc", stream).unwrap();
    assert_eq!(sub.rx.buffer().capacity(), 256);
    let mut desks = [0, 1].map(|_| DeskOrderPublisher::new(client.clone(), "aeron:ipc", stream).unwrap());
    let sessions = desks.each_ref().map(|desk| match &desk.publisher {
        DeskOrderPublication::Separate(publication) => publication.session_id(),
        _ => panic!("test requires separate OMS sessions"),
    });
    assert_ne!(sessions[0], sessions[1]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for id in 1..=600 {
        for (desk, publisher) in desks.iter_mut().enumerate() {
            let req = CancelOrderRequest { order_id: id, participant_id: desk as u64,
                response_stream_id: 200 + desk as i32, _pad: [0; 4] };
            while publisher.publish_cancel(&req).is_err() {
                assert!(std::time::Instant::now() < deadline);
                client.do_work();
            }
        }
    }
    let mut last = [0; 2];
    let mut positions = [0; 2];
    while last != [600, 600] {
        assert!(std::time::Instant::now() < deadline);
        client.do_work();
        if let Some(frame) = sub.poll_frame() {
            let InboundMsg::CancelOrder(order) = frame.body else { panic!("expected cancellation") };
            let desk = order.participant_id as usize;
            let id = order.order_id;
            assert_eq!(frame.session_id, sessions[desk]);
            assert!(frame.end_position > positions[desk]);
            positions[desk] = frame.end_position;
            assert_eq!(id, last[desk] + 1);
            last[desk] = id;
        }
    }
    assert_eq!(sub.dropped_messages(), 0);
    assert!(sub.poll_frame().is_none());
}

#[test]
#[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
fn separate_ipc_order_sessions_isolate_an_uncommitted_claim() {
    assert_eq!(
        std::env::var("AERON_IPC_ORDER_SESSIONS").as_deref(),
        Ok("separate"),
        "run with AERON_IPC_ORDER_SESSIONS=separate"
    );
    let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
    let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
    let channel = "aeron:ipc";
    let stream = 703204;
    let mut subscriber = AeronOrderSubscriber::new(client, channel, stream).unwrap();
    let first_client = Arc::new(AeronClient::new(&dir).expect("first desk client"));
    let second_client = Arc::new(AeronClient::new(&dir).expect("second desk client"));
    let first = DeskOrderPublisher::new(first_client.clone(), channel, stream).unwrap();
    let mut second = DeskOrderPublisher::new(second_client.clone(), channel, stream).unwrap();
    let DeskOrderPublication::Separate(first_session) = &first.publisher else {
        panic!("first desk did not register a separate session");
    };
    let DeskOrderPublication::Separate(second_session) = &second.publisher else {
        panic!("second desk did not register a separate session");
    };
    assert_ne!(first_session.session_id(), second_session.session_id());
    let connection_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !first_session.is_connected() || !second_session.is_connected() {
        assert!(
            std::time::Instant::now() < connection_deadline,
            "publishers failed to connect"
        );
        first_client.do_work();
        second_client.do_work();
        subscriber.do_work();
    }

    let request = NewOrderRequest {
        client_order_id: 42,
        participant_id: 2,
        price_ticks: 100,
        quantity_lots: 1,
        side: 0,
        time_in_force: 0,
        response_stream_id: 201,
        reduce_only: 0,
        _pad: [0; 9],
        symbol: crate::pack_str16("BTC_USDT"),
    };
    let mut pending = first_session
        .try_claim(72)
        .expect("hold first desk's claim");
    let first_order = NewOrderRequest {
        client_order_id: 41,
        participant_id: 1,
        response_stream_id: 200,
        ..request
    };
    sbe::encode_new_order(&first_order, pending.as_mut_slice()).unwrap();
    second.publish_new_order(&request).unwrap();
    second
        .publish_cancel(&CancelOrderRequest {
            order_id: 42,
            participant_id: 2,
            response_stream_id: 201,
            _pad: [0; 4],
        })
        .unwrap();

    let mut receive = || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            subscriber.do_work();
            if let Some(command) = subscriber.poll() {
                return Some(command);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
        }
    };
    let Some(InboundMsg::NewOrder(order)) = receive() else {
        pending.abort().expect("release first desk's claim");
        panic!("the first desk's uncommitted claim blocked the second desk");
    };
    let order_id = order.client_order_id;
    let response_stream = order.response_stream_id;
    assert_eq!((order_id, response_stream), (42, 201));

    let Some(InboundMsg::CancelOrder(cancel)) = receive() else {
        pending.abort().expect("release first desk's claim");
        panic!("the second desk's cancel did not follow its order");
    };
    let cancel_id = cancel.order_id;
    assert_eq!(cancel_id, 42);

    pending.commit().unwrap();
    let Some(InboundMsg::NewOrder(order)) = receive() else {
        panic!("the first desk's committed order did not arrive");
    };
    let order_id = order.client_order_id;
    assert_eq!(order_id, 41);
    assert_eq!(subscriber.dropped_messages(), 0);
}

#[test]
fn order_inbound_callback_pushes_to_ring() {
    let (tx, mut rx) = RingBuffer::<InboundMsg>::new(4);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut callback = OrderInboundCallback {
        tx,
        dropped: dropped.clone(),
        marks: Arc::default(),
    };

    let req = NewOrderRequest {
        client_order_id: 42,
        participant_id: 7,
        price_ticks: 10_125,      // 101.25 at tick=0.01
        quantity_lots: 3_500_000, // 3.5 at step=1e-6
        side: 0,
        time_in_force: 0,
        response_stream_id: 200,
        reduce_only: 0,
        _pad: [0; 9],
        symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
    };
    let mut data = [0u8; 72];
    sbe::encode_new_order(&req, &mut data).unwrap();

    callback.on_data(&data);

    match rx.pop().unwrap() {
        InboundMsg::NewOrder(msg) => {
            let client_order_id = msg.client_order_id;
            let participant_id = msg.participant_id;
            assert_eq!(client_order_id, 42);
            assert_eq!(participant_id, 7);
        }
        InboundMsg::CancelOrder(_) => panic!("expected new order"),
    }
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn order_inbound_callback_counts_full_ring() {
    let (tx, mut rx) = RingBuffer::<InboundMsg>::new(1);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut callback = OrderInboundCallback {
        tx,
        dropped: dropped.clone(),
        marks: Arc::default(),
    };

    let req = CancelOrderRequest {
        order_id: 9,
        participant_id: 42,
        response_stream_id: 200,
        _pad: [0; 4],
    };
    let mut data = [0u8; 32];
    sbe::encode_cancel_order(&req, &mut data).unwrap();

    callback.on_data(&data);
    callback.on_data(&data);

    assert!(matches!(rx.pop().unwrap(), InboundMsg::CancelOrder(_)));
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
}

#[test]
fn order_update_callback_pushes_to_ring() {
    let (tx, mut rx) = RingBuffer::<crate::OrderUpdateMsg>::new(4);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut callback = OrderUpdateCallback {
        tx,
        dropped: dropped.clone(),
    };

    let msg = crate::OrderUpdateMsg::accepted(11, 22, 33, 44);
    let mut data = [0u8; 80];
    sbe::encode_order_update(&msg, &mut data).unwrap();

    callback.on_data(&data);

    let got = rx.pop().unwrap();
    let order_id = got.order_id;
    let client_order_id = got.client_order_id;
    assert_eq!(order_id, 11);
    assert_eq!(client_order_id, 22);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn trade_callback_pushes_to_ring() {
    let (tx, mut rx) = RingBuffer::<TradeNotification>::new(4);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut callback = TradeNotificationCallback {
        tx,
        dropped: dropped.clone(),
    };

    let msg = TradeNotification {
        sequence: 1,
        taker_order_id: 2,
        maker_order_id: 3,
        price: 100.0,
        quantity: 0.5,
        side: 0,
        _pad: [0; 7],
        symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
    };
    let mut data = [0u8; 72];
    sbe::encode_trade_notification(&msg, &mut data).unwrap();

    callback.on_data(&data);

    let got = rx.pop().unwrap();
    let sequence = got.sequence;
    let maker_order_id = got.maker_order_id;
    assert_eq!(sequence, 1);
    assert_eq!(maker_order_id, 3);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
}

/// A cancel frame for `order_id`, as the desk publishes it.
fn cancel_frame(order_id: u64) -> [u8; 32] {
    let mut buf = [0u8; 32];
    let req = CancelOrderRequest {
        order_id,
        participant_id: 1,
        response_stream_id: 0,
        _pad: [0; 4],
    };
    let _ = crate::wire::sbe::encode_cancel_order(&req, &mut buf);
    buf
}

fn order_callback() -> (OrderInboundCallback, Consumer<InboundMsg>, Arc<FrameMarks>) {
    let (tx, rx) = RingBuffer::<InboundMsg>::new(16);
    let marks = Arc::new(FrameMarks::default());
    let callback = OrderInboundCallback {
        tx,
        dropped: Arc::new(AtomicU64::new(0)),
        marks: marks.clone(),
    };
    (callback, rx, marks)
}

fn cancel_ids(rx: &mut Consumer<InboundMsg>) -> Vec<u64> {
    let mut ids = Vec::new();
    while let Ok(msg) = rx.pop() {
        if let InboundMsg::CancelOrder(c) = msg {
            ids.push(c.order_id);
        }
    }
    ids
}

/// The order callback records the session and end position of the last
/// frame it handed to the engine: what a snapshot taken once the engine
/// has drained the ring holds.
#[test]
fn order_callback_marks_the_last_frame_it_delivered() {
    assert!(
        <OrderInboundCallback as PollCallback>::FRAME_POSITION,
        "the subscription must hand the order callback each frame's position"
    );
    let (mut callback, mut rx, marks) = order_callback();
    assert_eq!(marks.delivered_through(), None, "nothing delivered yet");
    callback.on_frame(&cancel_frame(1), 7, 64);
    callback.on_frame(&cancel_frame(2), 7, 128);
    assert_eq!(marks.delivered_through(), Some((7, 128)));
    assert_eq!(cancel_ids(&mut rx), [1, 2]);
}

#[test]
fn prefetched_commands_keep_their_own_session_and_end_position() {
    let (tx, mut rx) = RingBuffer::<PositionedOrder<InboundMsg>>::new(3);
    let mut callback = OrderInboundCallback {
        tx, dropped: Arc::default(), marks: Arc::default(),
    };
    for (id, session, end) in [(101, 7, 64), (201, 9, 384), (102, 7, 128)] {
        callback.on_frame(&cancel_frame(id), session, end);
    }
    for (id, session, end) in [(101, 7, 64), (201, 9, 384), (102, 7, 128)] {
        let order = rx.pop().unwrap();
        let InboundMsg::CancelOrder(cancel) = order.body else { panic!("expected cancellation") };
        let order_id = cancel.order_id;
        assert_eq!((order_id, order.session_id, order.end_position), (id, session, end));
    }
}

/// After a restart from a snapshot at (session 7, position 128), live
/// frames of session 7 ending at or before 128 are already in the
/// restored book and are dropped; later frames and other sessions pass.
#[test]
fn order_callback_drops_frames_a_snapshot_already_holds() {
    let (mut callback, mut rx, marks) = order_callback();
    marks.skip_through(7, 128);
    callback.on_frame(&cancel_frame(1), 7, 64);
    callback.on_frame(&cancel_frame(2), 7, 128);
    assert_eq!(
        marks.delivered_through(),
        None,
        "dropped frames are not deliveries"
    );
    callback.on_frame(&cancel_frame(3), 8, 96);
    callback.on_frame(&cancel_frame(4), 7, 192);
    assert_eq!(cancel_ids(&mut rx), [3, 4]);
    assert_eq!(marks.delivered_through(), Some((7, 192)));
}

/// The applied position is reported only once the ring is drained: a
/// frame still in the ring is delivered but not yet applied.
#[test]
fn applied_position_waits_for_an_empty_ring() {
    let (mut callback, mut rx, marks) = order_callback();
    callback.on_frame(&cancel_frame(1), 7, 64);
    callback.on_frame(&cancel_frame(2), 7, 128);
    assert_eq!(
        applied_through(!rx.is_empty(), &marks),
        None,
        "two frames waiting"
    );
    let _ = rx.pop();
    assert_eq!(
        applied_through(!rx.is_empty(), &marks),
        None,
        "one frame waiting"
    );
    let _ = rx.pop();
    assert_eq!(applied_through(!rx.is_empty(), &marks), Some((7, 128)));
}

/// A restart from snapshot S with the live image of the same session
/// joining at J, for J before, at and after S: the snapshot, the replay
/// range and the live frames left after `skip_through` together apply
/// every frame exactly once. J < S is the path where nothing is replayed
/// and the live frames in (J, S] must be dropped.
#[test]
fn restart_applies_each_frame_once_wherever_the_live_join_lands() {
    use crate::aeron::journal::replay_range;
    const FRAME: i64 = 32; // frame k (1-based) ends at k * FRAME
    const N: u64 = 12; // frames recorded in the session
    const SNAP: u64 = 6; // frames 1..=SNAP are in the snapshot
    let snap_pos = SNAP as i64 * FRAME;
    for join_frame in [2u64, 5, 6, 7, 10] {
        let join = join_frame as i64 * FRAME;
        let mut applied: Vec<u64> = (1..=SNAP).collect();
        // Replay: frames ending in (position, position + length].
        if let Some((position, length)) =
            replay_range(snap_pos, N as i64 * FRAME, Some(join)).expect("range")
        {
            applied.extend((1..=N).filter(|k| {
                let end = *k as i64 * FRAME;
                end > position && end <= position + length
            }));
        }
        // Live: the image delivers every frame after the join.
        let (mut callback, mut rx, marks) = order_callback();
        marks.skip_through(7, snap_pos);
        for k in join_frame + 1..=N {
            callback.on_frame(&cancel_frame(k), 7, k as i64 * FRAME);
        }
        applied.extend(cancel_ids(&mut rx));
        applied.sort_unstable();
        assert_eq!(
            applied,
            (1..=N).collect::<Vec<_>>(),
            "live join at frame {join_frame}"
        );
        assert_eq!(marks.delivered_through(), Some((7, N as i64 * FRAME)));
    }
}

#[test]
fn raw_subscription_lifecycle_distinguishes_reused_oms_session() {
    let mut images = OrderImages::default();
    images.available(7, 101, 64);
    let original = images.clone();
    images.unavailable(101);
    images.available(7, 102, 64);
    assert_ne!(images, original);
    assert_eq!(images.live, [(7, (102, 64))].into_iter().collect());
    images.unavailable(101);
    assert_eq!(images.live, [(7, (102, 64))].into_iter().collect());
}
