#[path = "../common/mod.rs"]
mod common;
#[path = "../service_bin/mod.rs"]
mod service_bin;

use lightning_transport::gateway_link::oms_link::{
    Frame, FrameKind, MAX_PAYLOAD, MAX_REST_PAYLOAD, OmsShardMap, RequestRoute, gateway_reply_stream, oms_command_stream,
    oms_matching_reply_stream,
};

#[test]
fn gateway_id_is_independent_of_shard() {
    let shards = OmsShardMap::new(2).unwrap();
    for gateway_id in [7, 8, 65535] {
        let first = RequestRoute::new(gateway_id, 417, 9, 51, 5).unwrap();
        let second = RequestRoute::new(gateway_id, 417, 9, 52, 6).unwrap();
        assert_eq!(shards.owner(first.user_id()).unwrap(), 1);
        assert_eq!(shards.owner(second.user_id()).unwrap(), 0);
        assert_ne!(oms_command_stream(1), gateway_reply_stream(gateway_id));
        assert_eq!(oms_matching_reply_stream(1), 201);
    }
    assert!(shards.owner(0).is_err());
    assert!(shards.owner(-1).is_err());
    assert!(OmsShardMap::new(0).is_err());
    assert!(OmsShardMap::new(101).is_err());
}

#[test]
fn stale_connection_cannot_accept_a_reply() {
    let original = RequestRoute::new(7, 123, 8, 51, 5).unwrap();
    for route in [
        RequestRoute::new(8, 123, 8, 51, 5).unwrap(),
        RequestRoute::new(7, 124, 8, 51, 5).unwrap(),
        RequestRoute::new(7, 123, 9, 51, 5).unwrap(),
        RequestRoute::new(7, 123, 8, 52, 5).unwrap(),
        RequestRoute::new(7, 123, 8, 51, 6).unwrap(),
    ] {
        assert!(!original.accepts_reply(route));
    }
    assert!(original.accepts_reply(original));
    assert_ne!(gateway_reply_stream(7), gateway_reply_stream(8));
}

#[test]
fn versioned_command_keeps_the_exact_request_route() {
    let route = RequestRoute::new(7, 123, 8, 0xdeadbeef, 5).unwrap();
    let frame = Frame::new(FrameKind::OrderCommand, route, b"\xff\x00\x01").unwrap();
    let packet = frame.encode();
    let decoded = Frame::decode(&packet).unwrap();
    assert_eq!(decoded.kind(), FrameKind::OrderCommand);
    assert_eq!(decoded.route(), route);
    assert_eq!(decoded.payload(), &[255, 0, 1]);

    let mut invalid_version = packet.clone();
    invalid_version[0] = 255;
    assert!(Frame::decode(&invalid_version).is_err());

    let mut invalid_kind = packet.clone();
    invalid_kind[1] = 255;
    assert!(Frame::decode(&invalid_kind).is_err());
    assert!(Frame::decode(&packet[..packet.len() - 1]).is_err());
    let mut trailing = packet;
    trailing.push(0);
    assert!(Frame::decode(&trailing).is_err());
}

#[test]
fn frame_carries_the_trace_id_and_defaults_to_none() {
    let route = RequestRoute::new(7, 123, 8, 9, 5).unwrap();
    let plain = Frame::new(FrameKind::OrderCommand, route, b"x").unwrap();
    assert_eq!(plain.trace_id(), 0);
    assert_eq!(Frame::decode(&plain.encode()).unwrap().trace_id(), 0);

    let traced = Frame::new(FrameKind::OrderCommand, route, b"x").unwrap().with_trace_id(1_765_000_000_123_456_789);
    let packet = traced.encode();
    let decoded = Frame::decode(&packet).unwrap();
    assert_eq!(decoded.trace_id(), 1_765_000_000_123_456_789);
    assert_eq!(decoded.route(), route);
    assert_eq!(decoded.payload(), b"x");
    // The trace id sits in the header: payload length is unchanged.
    assert_eq!(packet.len(), traced.encoded_len());
    // A version-2 frame (no trace id) is refused rather than misread.
    let mut old = packet;
    old[0] = 2;
    assert!(Frame::decode(&old).is_err());
}

#[test]
#[ignore = "requires a native Aeron driver with an isolated directory"]
fn split_transport_crosses_process_boundaries() {
    use aeron_wrapper::AeronClient;
    use lightning_transport::gateway_link::oms_aeron::{OmsPublication, subscribe};
    use std::{process::Command, sync::{Arc, Mutex}};

    let dir = common::workspace_root().join(std::env::var("OMS_TEST_AERON_DIR").unwrap());
    let dir = dir.to_string_lossy();
    let client = AeronClient::new(&dir).unwrap();
    let inboxes = [Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new()))];
    let mut subscriptions = [7, 8].map(|gateway| {
        let inbox = Arc::clone(&inboxes[(gateway - 7) as usize]);
        subscribe(&client, gateway_reply_stream(gateway), move |packet| {
            let frame = Frame::decode(packet).unwrap();
            let (kind, length) = response_shape(gateway);
            assert_eq!(frame.kind(), kind);
            assert_eq!(frame.route().gateway_id(), gateway);
            assert_eq!(frame.payload().len(), length);
            let shard = frame.payload()[0];
            assert!(frame.payload().iter().all(|&byte| byte == shard));
            inbox.lock().unwrap().push((frame.route(), shard));
        })
        .unwrap()
    });
    let publications = [7, 8].map(|_| {
        [0, 1].map(|shard| OmsPublication::new(&client, oms_command_stream(shard)).unwrap())
    });
    let mut workers = [0, 1].map(|shard| {
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "run_oms_transport_child"])
            .env("OMS_TEST_CHILD_SHARD", shard.to_string())
            .spawn()
            .unwrap()
    });

    let requests = [7, 8].map(|gateway| {
        [5, 6].map(|uid| RequestRoute::new(gateway, 3, uid as u64, 9, uid).unwrap())
    });
    let run = (|| {
        until(|| {
            client.do_work();
            publications.iter().flatten().all(OmsPublication::is_connected)
        })?;
        let shards = OmsShardMap::new(2).unwrap();
        for (index, routes) in requests.into_iter().enumerate() {
            for route in routes {
                let shard = shards.owner(route.user_id()).unwrap();
                let (kind, length) = command_shape(route.gateway_id());
                let payload = vec![route.gateway_id() as u8; length];
                let frame = Frame::new(kind, route, &payload).unwrap();
                until(|| {
                    client.do_work();
                    publications[index][usize::from(shard)].publish(&frame).is_ok()
                })?;
            }
        }
        until(|| {
            client.do_work();
            for sub in &mut subscriptions {
                sub.poll();
            }
            inboxes.iter().all(|inbox| inbox.lock().unwrap().len() == 2)
        })?;
        Ok::<_, &'static str>(())
    })();

    if run.is_err() {
        for worker in &mut workers {
            let _ = worker.kill();
        }
    }
    for worker in &mut workers {
        assert!(worker.wait().unwrap().success(), "{run:?}");
    }
    run.unwrap();
    drop(subscriptions);
    for (expected, inbox) in requests.into_iter().zip(inboxes) {
        let mut replies = inbox.lock().unwrap();
        replies.sort_by_key(|(route, _)| route.user_id());
        assert_eq!(*replies, vec![(expected[0], 1), (expected[1], 0)]);
    }
}

#[test]
#[ignore = "launched by split_transport_crosses_process_boundaries"]
fn run_oms_transport_child() {
    use aeron_wrapper::AeronClient;
    use lightning_transport::gateway_link::oms_aeron::{OmsPublication, subscribe};
    use std::sync::{Arc, Mutex};

    let Ok(shard) = std::env::var("OMS_TEST_CHILD_SHARD") else {
        return;
    };
    let shard: u16 = shard.parse().unwrap();
    let dir = common::workspace_root().join(std::env::var("OMS_TEST_AERON_DIR").unwrap());
    let dir = dir.to_string_lossy();
    let client = AeronClient::new(&dir).unwrap();
    let replies =
        [7, 8].map(|gateway| OmsPublication::new(&client, gateway_reply_stream(gateway)).unwrap());
    let inbox = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::clone(&inbox);
    let mut requests = subscribe(&client, oms_command_stream(shard), move |packet| {
        let frame = Frame::decode(packet).unwrap();
        let gateway = frame.route().gateway_id();
        let (kind, length) = command_shape(gateway);
        assert_eq!(frame.kind(), kind);
        assert_eq!(frame.payload().len(), length);
        assert!(frame.payload().iter().all(|&byte| byte == gateway as u8));
        received.lock().unwrap().push(frame.route());
    })
    .unwrap();
    let shards = OmsShardMap::new(2).unwrap();
    until(|| {
        client.do_work();
        requests.poll();
        inbox.lock().unwrap().len() == 2 && replies.iter().all(OmsPublication::is_connected)
    })
    .unwrap();
    for route in inbox.lock().unwrap().iter().copied() {
        assert_eq!(shards.owner(route.user_id()).unwrap(), shard);
        let (kind, length) = response_shape(route.gateway_id());
        let payload = vec![shard as u8; length];
        let response = Frame::new(kind, route, &payload).unwrap();
        until(|| {
            client.do_work();
            replies[usize::from(route.gateway_id() - 7)]
                .publish(&response)
                .is_ok()
        })
        .unwrap();
    }
    // Let the parent consume the published frames before these sessions close.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
    while std::time::Instant::now() < deadline {
        client.do_work();
        std::thread::yield_now();
    }
}

fn command_shape(gateway: u16) -> (FrameKind, usize) {
    match gateway {
        7 => (FrameKind::RestRequest, MAX_REST_PAYLOAD),
        _ => (FrameKind::OrderCommand, MAX_PAYLOAD),
    }
}

fn response_shape(gateway: u16) -> (FrameKind, usize) {
    match gateway {
        7 => (FrameKind::RestReply, MAX_REST_PAYLOAD),
        _ => (FrameKind::RequestReply, MAX_PAYLOAD),
    }
}

fn until(mut ready: impl FnMut() -> bool) -> Result<(), &'static str> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if ready() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("timed out waiting for Aeron");
        }
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "requires two running gateways, two OMS shards and the matching stack"]
fn split_order_crosses_process_boundaries() {
    let probe = std::env::var("OMS_TEST_WS_PROBE").unwrap();
    let probe = std::path::Path::new(&probe);
    let probe = if probe.components().count() > 1 {
        common::workspace_root().join(probe)
    } else {
        probe.to_path_buf()
    };
    let tokens = std::env::var("OMS_TEST_TOKENS").unwrap();
    let ports = std::env::var("OMS_TEST_GATEWAY_PORTS").unwrap();
    let output = std::process::Command::new(probe)
        .current_dir(common::workspace_root())
        .env("WS_PROBE_PORT", "4003")
        .env("WS_PROBE_PORTS", ports)
        .env("WS_PROBE_TOKENS", tokens)
        .env("WS_PROBE_WARMUP", "4")
        .env("WS_PROBE_SAMPLES", "8")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("n=8"), "{stdout}");
}

#[test]
fn split_process_targets_build() {
    let gateway = service_bin::path("gateway");
    let oms = service_bin::path("oms");
    assert_ne!(gateway, oms);
    assert!(gateway.is_file() && oms.is_file());
}

#[tokio::test]
async fn rest_rpc_preserves_request_and_large_binary_body() {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use lightning_transport::gateway_link::oms_rpc::{
        Principal, packet_into_request, packet_into_response, request_into_packet,
        response_into_packet,
    };

    let body = vec![255; 20_000];
    let request = Request::builder()
        .method("POST")
        .header("authorization", "Bearer fixture")
        .header("content-type", "application/octet-stream")
        .body(Body::from(body.clone()))
        .unwrap();
    let bytes = request_into_packet(
        request,
        "/api/orders?symbol=BTC_USDT",
        Principal::User(lightning_domain::user::user_service::Claims {
            sub: 6,
            email: "fixture@test.invalid".into(),
            exp: 1000,
        }),
    )
    .await
    .unwrap();
    let route = RequestRoute::new(7, 8, 123, 1, 6).unwrap();
    let packet = Frame::new(FrameKind::RestRequest, route, &bytes)
        .unwrap()
        .encode();
    let frame = Frame::decode(&packet).unwrap();
    let (decoded, identity) = packet_into_request(frame.payload()).unwrap();
    assert!(matches!(identity, Principal::User(claims) if claims.sub == 6));
    assert_eq!(decoded.method(), "POST");
    assert_eq!(decoded.uri().to_string(), "/api/orders?symbol=BTC_USDT");
    assert!(!decoded.headers().contains_key("authorization"));
    assert_eq!(to_bytes(decoded.into_body(), 20_000).await.unwrap(), body);

    let mut response = Response::new(Body::from("empty snapshot"));
    *response.status_mut() = StatusCode::ACCEPTED;
    let bytes = response_into_packet(response).await.unwrap();
    let decoded = packet_into_response(&bytes).unwrap();
    assert_eq!(decoded.status(), StatusCode::ACCEPTED);
    assert_eq!(
        to_bytes(decoded.into_body(), 64).await.unwrap(),
        "empty snapshot"
    );
}
