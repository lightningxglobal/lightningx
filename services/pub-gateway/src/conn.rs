use super::*;

pub(super) struct PublicConnInfo {
    pub(super) personal_tx: mpsc::Sender<(Vec<u8>, u64)>,
    pub(super) subscriptions: Arc<RwLock<HashSet<String>>>,
}

pub(super) struct PublicReadConn {
    pub(super) access: Option<lightning_limits::Access>,
    pub(super) conn_id: u64,
    pub(super) ws_read: fastwebsockets::WebSocketRead<tio::ReadHalf<TokioIo<Upgraded>>>,
    pub(super) state: AppState,
    pub(super) personal_tx: mpsc::Sender<(Vec<u8>, u64)>,
    pub(super) ctrl_tx: mpsc::Sender<WsCtrl>,
    pub(super) subscriptions: Arc<RwLock<HashSet<String>>>,
}

pub struct PublicReadActorPool {
    pub(super) senders: Vec<mpsc::Sender<PublicReadConn>>,
    pub(super) next: AtomicUsize,
    pub(super) market_txs: Vec<mpsc::Sender<Arc<[u8]>>>,
}

impl PublicReadActorPool {
    pub(super) fn new() -> Self {
        let n = read_actor_count();
        let mut senders = Vec::with_capacity(n);
        let mut market_txs = Vec::with_capacity(n);
        for _ in 0..n {
            let (tx, rx) = mpsc::channel::<PublicReadConn>(1024);
            let (mtx, mrx) = mpsc::channel::<Arc<[u8]>>(128);
            tokio::spawn(public_read_actor_loop(rx, mrx));
            senders.push(tx);
            market_txs.push(mtx);
        }
        Self {
            senders,
            next: AtomicUsize::new(0),
            market_txs,
        }
    }

    pub(super) fn market_senders(&self) -> Vec<mpsc::Sender<Arc<[u8]>>> {
        self.market_txs.clone()
    }

    pub(super) fn register(&self, conn: PublicReadConn) {
        let n = self.next.fetch_add(1, Ordering::Relaxed) % self.senders.len();
        let _ = self.senders[n].try_send(conn);
    }
}

pub(super) fn read_actor_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("MARKET_READ_ACTORS")
            .or_else(|_| std::env::var("READ_ACTORS"))
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8)
    })
}

pub(super) async fn public_read_actor_loop(
    mut conn_rx: mpsc::Receiver<PublicReadConn>,
    mut market_rx: mpsc::Receiver<Arc<[u8]>>,
) {
    let actor_conns: Arc<DashMap<u64, PublicConnInfo>> = Arc::new(DashMap::new());
    let actor_sub_count = Arc::new(AtomicUsize::new(0));
    let mut pending: FuturesUnordered<BoxFuture<'static, ()>> = FuturesUnordered::new();

    loop {
        tokio::select! {
            msg = conn_rx.recv() => {
                match msg {
                    Some(c) => {
                        actor_conns.insert(c.conn_id, PublicConnInfo {
                            personal_tx: c.personal_tx.clone(),
                            subscriptions: c.subscriptions.clone(),
                        });
                        pending.push(Box::pin(public_read_conn_loop(
                            c,
                            actor_conns.clone(),
                            actor_sub_count.clone(),
                        )));
                    }
                    None => break,
                }
            }
            Some(_) = pending.next(), if !pending.is_empty() => {}
            Some(msg) = market_rx.recv() => {
                if actor_sub_count.load(Ordering::Relaxed) > 0 {
                    if let Some(channel) = market_channel(&msg) {
                        for entry in actor_conns.iter() {
                            let info = entry.value();
                            let should_send = info
                                .subscriptions
                                .read()
                                .map(|subs| subs.contains(&channel))
                                .unwrap_or(false);
                            if should_send {
                                let _ = info.personal_tx.try_send((msg.as_ref().to_owned(), 0));
                            }
                        }
                    }
                }
            }
        }
    }
    while pending.next().await.is_some() {}
}

pub(super) async fn public_read_conn_loop(
    conn: PublicReadConn,
    actor_conns: Arc<DashMap<u64, PublicConnInfo>>,
    actor_sub_count: Arc<AtomicUsize>,
) {
    let PublicReadConn {
        mut access,
        conn_id,
        mut ws_read,
        state,
        personal_tx,
        ctrl_tx,
        subscriptions,
    } = conn;
    let mut noop_send =
        |_frame: Frame<'static>| std::future::ready(Ok::<(), fastwebsockets::WebSocketError>(()));
    let mut market_registered = false;
    let mut budget = lightning_limits::ConnectionBudget::default();

    let identity = lightning_limits::Identity::new();
    let revoked = lightning_limits::Access::revoked(access.clone(), &identity);
    let read = async {
        loop {
            let incoming = ws_read.read_frame(&mut noop_send).await;
            if access.as_mut().is_some_and(|guard| !guard.valid(&identity)) {
                break;
            }
            match incoming {
                Ok(frame) => match frame.opcode {
                    OpCode::Text => {
                        if access.as_ref().is_some_and(|a| !budget.change(a, true)) {
                            let _ = personal_tx.try_send((ws_sbe::encode_error("market control rate limited"), 0));
                            continue;
                        }
                        let text = match std::str::from_utf8(&frame.payload) {
                            Ok(t) => t,
                            Err(_) => continue,
                        };
                        let msg = match PublicClientMsg::parse(text) {
                            Some(v) => v,
                            None => {
                                let _ = personal_tx.try_send((
                                    ws_sbe::encode_error("Invalid market-data message format"),
                                    0,
                                ));
                                continue;
                            }
                        };
                        handle_public_msg(
                            msg,
                            &state,
                            &personal_tx,
                            &subscriptions,
                            &actor_sub_count,
                            &mut market_registered,
                        );
                    }
                    OpCode::Ping => {
                        let _ = ctrl_tx.try_send(WsCtrl::Pong(frame.payload.to_vec()));
                    }
                    OpCode::Close => break,
                    _ => {}
                },
                Err(_) => break,
            }
        }
    };
    tokio::select! {
        biased;
        _ = revoked => {}
        _ = read => {}
    }

    if market_registered {
        actor_sub_count.fetch_sub(1, Ordering::Relaxed);
        state.market_fanout.decrement_subscriber();
    }
    actor_conns.remove(&conn_id);
}
