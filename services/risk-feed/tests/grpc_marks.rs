use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use risk_feed::proto::{
    GetMarkPricesRequest, GetMarkPricesResponse, mark_feed_client::MarkFeedClient,
};
use risk_feed::serve_fixture;
use tokio::{net::TcpListener, sync::oneshot};
use tonic::{Code, transport::Channel};

fn replace_fixture(path: &Path, contents: &str) {
    let writing = path.with_extension("new");
    fs::write(&writing, contents).unwrap();
    fs::rename(&writing, path).unwrap();
}

async fn pull(client: &mut MarkFeedClient<Channel>, after: u64) -> GetMarkPricesResponse {
    client
        .get_mark_prices(GetMarkPricesRequest {
            after_sequence: after,
            instance_epoch: 0,
        })
        .await
        .unwrap()
        .into_inner()
}

#[tokio::test]
async fn readers_bootstrap_and_pull_independently_over_grpc() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("marks.json");
    replace_fixture(&fixture, "[]");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopping) = oneshot::channel();
    let server = tokio::spawn(serve_fixture(listener, fixture.clone(), async move {
        let _ = stopping.await;
    }));
    let mut oms = MarkFeedClient::connect(endpoint.clone()).await.unwrap();
    let mut liquidator = MarkFeedClient::connect(endpoint.clone()).await.unwrap();

    let empty = pull(&mut oms, 0).await;
    assert!(empty.snapshot && empty.marks.is_empty());
    assert_eq!(empty.sequence, 0);
    replace_fixture(
        &fixture,
        r#"[
        {"symbol":"BTC_USDT","price_atoms":10000000000},
        {"symbol":"ETH_USDT","price_atoms":20000000000}
    ]"#,
    );
    let initial = pull(&mut oms, 0).await;
    assert!(initial.snapshot);
    assert_eq!((initial.sequence, initial.marks.len()), (2, 2));
    assert_eq!(initial, pull(&mut liquidator, 0).await);

    replace_fixture(
        &fixture,
        r#"[
        {"symbol":"BTC_USDT","price_atoms":10000000000},
        {"symbol":"ETH_USDT","price_atoms":20000000000},
        {"symbol":"BTC_USDT","price_atoms":0},
        {"symbol":"BTC_USDT","price_atoms":8500000000},
        {"symbol":"BTC_USDT","price_atoms":10000000000}
    ]"#,
    );
    let delta = pull(&mut oms, initial.sequence).await;
    assert!(!delta.snapshot);
    assert_eq!(delta.sequence, 5);
    assert_eq!(
        delta
            .marks
            .iter()
            .map(|m| (m.sequence, m.price_atoms))
            .collect::<Vec<_>>(),
        [(3, 0), (4, 8_500_000_000), (5, 10_000_000_000)]
    );
    assert_eq!(delta, pull(&mut liquidator, initial.sequence).await);
    let unchanged = pull(&mut liquidator, delta.sequence).await;
    assert!(!unchanged.snapshot && unchanged.marks.is_empty());
    assert_eq!(unchanged.sequence, delta.sequence);
    let fresh = pull(&mut liquidator, 0).await;
    assert_eq!(
        fresh.marks.iter().map(|m| m.sequence).collect::<Vec<_>>(),
        [2, 5]
    );

    // A consumer that aged out its existing view can request the full set
    // even while the remote fixture remains completely unchanged.
    let need_snapshot = Arc::new(AtomicBool::new(false));
    let poller_flag = need_snapshot.clone();
    let (updates, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let poller = tokio::spawn(async move {
        risk_feed::poll_prices(
            risk_feed::Endpoint::from_shared(endpoint).unwrap(),
            &poller_flag,
            |_, response| updates.send(response).is_ok(),
        )
        .await;
    });
    async fn next_read(
        reads: &mut tokio::sync::mpsc::UnboundedReceiver<Option<GetMarkPricesResponse>>,
    ) -> GetMarkPricesResponse {
        tokio::time::timeout(Duration::from_secs(1), reads.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }
    assert_eq!(next_read(&mut reads).await, fresh);
    assert!(!next_read(&mut reads).await.snapshot);
    need_snapshot.store(true, Ordering::Release);
    let resumed = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let reply = next_read(&mut reads).await;
            if reply.snapshot {
                break reply;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(resumed, fresh);
    drop(reads);
    poller.await.unwrap();

    replace_fixture(&fixture, "invalid JSON");
    let unavailable = oms
        .get_mark_prices(GetMarkPricesRequest {
            after_sequence: 5,
            instance_epoch: fresh.instance_epoch,
        })
        .await;
    assert_eq!(unavailable.unwrap_err().code(), Code::Unavailable);
    replace_fixture(&fixture, "[]");
    let reset = pull(&mut oms, 5).await;
    assert!(reset.snapshot && reset.marks.is_empty());
    assert_eq!(reset.sequence, 0);
    assert_ne!(reset.instance_epoch, fresh.instance_epoch);

    drop((oms, liquidator));
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}
