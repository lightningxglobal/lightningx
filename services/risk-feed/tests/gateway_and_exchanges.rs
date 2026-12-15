use std::{collections::HashMap, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::{Path, Request, State},
    response::Response,
    routing::get,
};
use external_data::{
    Market,
    proto::{GetBbosRequest, bbo_feed_client::BboFeedClient},
    unix_ms,
};
use fastwebsockets::{Frame, upgrade};
use risk_feed::proto::{
    GetMarkPricesRequest, GetMarkPricesResponse, mark_feed_client::MarkFeedClient,
};
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::{sleep, timeout},
};
use tonic::transport::Channel;

struct Fixture {
    senders: HashMap<&'static str, watch::Sender<Option<String>>>,
    subscribed: mpsc::UnboundedReceiver<(String, Value)>,
    addr: String,
}

type StateData = (
    HashMap<&'static str, watch::Receiver<Option<String>>>,
    mpsc::UnboundedSender<(String, Value)>,
);

async fn start_fixture(tasks: &mut JoinSet<()>) -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (subscribed_tx, subscribed) = mpsc::unbounded_channel();
    let (senders, receivers) = ["spot", "usdm", "coinm", "okx", "internal"]
        .into_iter()
        .map(|name| {
            let (tx, rx) = watch::channel(Some(String::new()));
            ((name, tx), (name, rx))
        })
        .unzip::<_, _, HashMap<_, _>, HashMap<_, _>>();
    let app = Router::new()
        .route("/:route", get(fixture_ws))
        .with_state((receivers, subscribed_tx));
    tasks.spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Fixture {
        senders,
        subscribed,
        addr,
    }
}

async fn fixture_ws(
    Path(route): Path<String>,
    State((receivers, subscribed)): State<StateData>,
    mut req: Request,
) -> Response {
    let (response, upgrade) = upgrade::upgrade(&mut req).unwrap();
    let mut rx = receivers[route.as_str()].clone();
    tokio::spawn(async move {
        let mut ws = upgrade.await.unwrap();
        let Ok(request) = ws.read_frame().await else {
            return;
        };
        let message: Value = serde_json::from_slice(&request.payload).unwrap();
        let _ = subscribed.send((route, message));
        loop {
            let update = rx.borrow_and_update().clone();
            match update {
                Some(message) if message.is_empty() => {}
                Some(message) => {
                    if ws
                        .write_frame(Frame::text(message.into_bytes().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                None => break,
            }
            tokio::select! {
                result = rx.changed() => if result.is_err() { break; },
                result = ws.read_frame() => if result.is_err() { break; },
            }
        }
    });
    response.map(|_| Body::empty())
}

fn binance(symbol: &str, bid: &str, ask: &str) -> String {
    json!({"u":1,"s":symbol,"b":bid,"B":"0.125","a":ask,"A":"10"}).to_string()
}

fn okx(symbol: &str, bid: Option<&str>, ask: &str) -> String {
    let bids: Vec<_> = bid.into_iter().map(|bid| [bid, "3", "0", "1"]).collect();
    json!({"arg":{"channel":"bbo-tbt","instId":symbol},"data":[{"bids":bids,"asks":[[ask,"4","0","2"]]}]}).to_string()
}

async fn marks(
    client: &mut MarkFeedClient<Channel>,
    cursor: u64,
    epoch: u64,
) -> GetMarkPricesResponse {
    client
        .get_mark_prices(GetMarkPricesRequest {
            after_sequence: cursor,
            instance_epoch: epoch,
        })
        .await
        .unwrap()
        .into_inner()
}

async fn wait_price(
    client: &mut MarkFeedClient<Channel>,
    expected: i64,
    cursor: u64,
    epoch: u64,
) -> GetMarkPricesResponse {
    timeout(Duration::from_secs(2), async {
        loop {
            let response = marks(client, cursor, epoch).await;
            if response
                .marks
                .iter()
                .any(|mark| mark.symbol == "BTC_USDT" && mark.price_atoms == expected)
            {
                return response;
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("did not observe mark price atoms {expected}"))
}

fn btc_directory() -> std::sync::Arc<risk_feed::Directory> {
    let data = serde_json::from_value(json!({
        "version":1,
        "assets":[
            {"asset_id":1,"code":"BTC","name":"Bitcoin","active":true,"scale":8},
            {"asset_id":2,"code":"USDT","name":"Tether","active":true,"scale":8}
        ],
        "instruments":[{
            "instrument_id":41,"symbol":"BTC_USDT","display_name":"BTC perpetual",
            "current_revision":1,"product_type":"PERPETUAL","payoff_type":"LINEAR",
            "qty_unit":"BASE_ASSET","price_scale":2,"qty_scale":3,
            "underlying_asset_id":1,"multiplier_asset_id":1,"multiplier":"1",
            "quote_asset_id":2,"settlement_asset_id":2,"margin_asset_id":2,
            "lifecycle":"LISTED","trading_mode":"OPEN",
            "rules":{"tick_size":"0.01","min_price":"0.01","limit_qty_step":"0.001",
                "limit_min_qty":"0.001","market_qty_step":"0.001","market_min_qty":"0.001"}
        }]
    }))
    .unwrap();
    risk_feed::Directory::build(&lightning_catalog::Snapshot::new(data).unwrap()).unwrap()
}

#[tokio::test]
async fn live_ws_inputs_and_grpc_renormalize_expire_and_resume() {
    let mut tasks = JoinSet::new();
    let mut fixture = start_fixture(&mut tasks).await;
    let external_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let external_url = format!("http://{}", external_listener.local_addr().unwrap());
    let addr = &fixture.addr;
    let spot = json!({"exchange":"binance","symbol":"BTCUSDT","instrument_type":"spot"});
    let usdm =
        json!({"exchange":"binance","symbol":"BTCUSDT","instrument_type":"linear_perpetual"});
    let coinm =
        json!({"exchange":"binance","symbol":"BTCUSD_PERP","instrument_type":"inverse_perpetual"});
    let okx_swap =
        json!({"exchange":"okx","symbol":"BTC-USDT-SWAP","instrument_type":"linear_perpetual"});
    let okx_spot = json!({"exchange":"okx","symbol":"BTC-USDT","instrument_type":"spot"});
    let external_config = serde_json::from_value(json!({
        "markets":[spot,usdm,coinm,okx_swap,okx_spot],
        "endpoints":{"binance_spot":format!("ws://{addr}/spot"),
            "binance_usdm":format!("ws://{addr}/usdm"),"binance_coinm":format!("ws://{addr}/coinm"),
            "okx":format!("ws://{addr}/okx")}
    }))
    .unwrap();
    let (external_stop, external_shutdown) = oneshot::channel();
    tasks.spawn(async move {
        external_data::serve(external_listener, external_config, async {
            let _ = external_shutdown.await;
        })
        .await
        .unwrap();
    });
    let risk_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let risk_url = format!("http://{}", risk_listener.local_addr().unwrap());
    let risk_config = serde_json::from_value(json!({
        "external_data_grpc_url":external_url,
        "pub_gateway_bbo_url":format!("ws://{addr}/internal"),
        "marks":[{"symbol":"BTC_USDT","min_weight_bps":10000,"max_source_deviation_bps":1500,"basis_samples":4,"basis_interval_ms":100,"sources":[
            {"source":"internal","max_age_ms":450},
            {"source":"external","base_asset":"BTC","quote_asset":"USDT","market":spot,"weight_bps":6000,"max_age_ms":1500},
            {"source":"external","base_asset":"BTC","quote_asset":"USDT","market":okx_spot,"weight_bps":4000,"max_age_ms":1500}
        ]}]
    })).unwrap();
    let (_catalog, directory) = watch::channel(btc_directory());
    let (risk_stop, risk_shutdown) = oneshot::channel();
    tasks.spawn(async move {
        risk_feed::serve(risk_listener, risk_config, directory, async {
            let _ = risk_shutdown.await;
        })
        .await
        .unwrap();
    });
    let mut client = MarkFeedClient::connect(risk_url).await.unwrap();
    assert!(marks(&mut client, 0, 0).await.marks.is_empty());
    let mut subscriptions = HashMap::new();
    for _ in 0..5 {
        let (route, message) = timeout(Duration::from_secs(2), fixture.subscribed.recv())
            .await
            .unwrap()
            .unwrap();
        subscriptions.insert(route, message);
    }
    assert_eq!(
        subscriptions["spot"]["params"],
        json!(["btcusdt@bookTicker"])
    );
    assert_eq!(
        subscriptions["usdm"]["params"],
        json!(["btcusdt@bookTicker"])
    );
    assert_eq!(
        subscriptions["coinm"]["params"],
        json!(["btcusd_perp@bookTicker"])
    );
    assert_eq!(
        subscriptions["okx"]["args"][0],
        json!({"channel":"bbo-tbt","instId":"BTC-USDT-SWAP"})
    );
    assert_eq!(
        subscriptions["okx"]["args"][1],
        json!({"channel":"bbo-tbt","instId":"BTC-USDT"})
    );
    assert_eq!(
        subscriptions["internal"]["channels"],
        json!(["bbo.BTC_USDT"])
    );

    fixture.senders["spot"]
        .send(Some(binance("BTCUSDT", "102", "104")))
        .unwrap();
    fixture.senders["usdm"]
        .send(Some(binance("BTCUSDT", "90", "92")))
        .unwrap();
    fixture.senders["coinm"]
        .send(Some(binance("BTCUSD_PERP", "80", "82")))
        .unwrap();
    fixture.senders["okx"]
        .send(Some(okx("BTC-USDT-SWAP", Some("113"), "115")))
        .unwrap();

    let mut external_client = BboFeedClient::connect(external_url).await.unwrap();
    let snapshot = timeout(Duration::from_secs(2), async {
        loop {
            let response = external_client
                .get_bbos(GetBbosRequest { markets: vec![] })
                .await
                .unwrap()
                .into_inner();
            if response.quotes.len() == 4 {
                return response.quotes;
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        snapshot
            .iter()
            .filter(|q| q.market.as_ref().unwrap().exchange == "binance")
            .count(),
        3
    );
    let coinm: Market = serde_json::from_value(coinm).unwrap();
    let selected = external_client
        .get_bbos(GetBbosRequest {
            markets: vec![coinm.to_proto()],
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(selected.quotes.len(), 1);
    assert_eq!(selected.quotes[0].bid_price_atoms, 8_000_000_000);
    assert_eq!(selected.quotes[0].bid_size, "0.125");

    fixture.senders["okx"]
        .send(Some(okx("BTC-USDT", Some("113"), "115")))
        .unwrap();
    let external_only = wait_price(&mut client, 10_850_000_000, 0, 0).await;
    assert!(external_only.snapshot);
    let unchanged = marks(
        &mut client,
        external_only.sequence,
        external_only.instance_epoch,
    )
    .await;
    assert!(unchanged.marks.is_empty());
    assert_eq!(unchanged.sequence, external_only.sequence);

    fixture.senders["internal"]
        .send(Some(
            json!([{"symbol":"BTC_USDT","bid":99.0,"ask":101.0,
        "observed_at_unix_us": (unix_ms() + 60_000) * 1000, "age_ms": 0}])
            .to_string(),
        ))
        .unwrap();
    let all = wait_price(
        &mut client,
        10_638_000_000,
        external_only.sequence,
        external_only.instance_epoch,
    )
    .await;
    assert!(!all.snapshot);
    let expired = wait_price(
        &mut client,
        10_850_000_000,
        all.sequence,
        all.instance_epoch,
    )
    .await;

    fixture.senders["okx"]
        .send(Some(okx("BTC-USDT", None, "115")))
        .unwrap();
    let missing = wait_price(&mut client, 0, expired.sequence, expired.instance_epoch).await;
    assert!(marks(&mut client, 0, 0).await.marks.is_empty());

    fixture.senders["okx"]
        .send(Some(okx("BTC-USDT", Some("110"), "112")))
        .unwrap();
    let resumed = wait_price(
        &mut client,
        10_700_000_000,
        missing.sequence,
        missing.instance_epoch,
    )
    .await;
    assert!(!resumed.snapshot);
    assert!(resumed.marks[0].as_of_unix_ms >= missing.marks[0].as_of_unix_ms);

    // Both upstream connections stay open while risk-feed repeatedly pulls old snapshots.
    wait_price(&mut client, 0, resumed.sequence, resumed.instance_epoch).await;

    drop(client);
    drop(external_client);
    risk_stop.send(()).unwrap();
    external_stop.send(()).unwrap();
    for _ in 0..2 {
        timeout(Duration::from_secs(1), tasks.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    tasks.shutdown().await;
}
