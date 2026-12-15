#[path = "../../catalog.rs"]
mod catalog;
mod protocol;

use anyhow::{Result, ensure};
use external_data::websocket::{connect, send_text};
use fastwebsockets::OpCode;
use lightning_domain::money::AmountAtoms;
use lightning_transport::wire::ws_sbe;
use serde::Deserialize;
use serde_json::json;
use std::{
    env, fs,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    pub auth_mode: market_maker_bot::AuthMode,
    public_port: u16,
    private_port: u16,
    symbol: String,
    quantity: String,
    interval_ms: u64,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let cfg: Config = serde_json::from_str(&fs::read_to_string(env::var("IOC_BOT_CONFIG")?)?)?;
    ensure!(
        AmountAtoms::from_decimal_str(&cfg.quantity)?.atoms() > 0 && !cfg.symbol.trim().is_empty(),
        "invalid IOC target"
    );
    let mut gate = protocol::Gate::default();
    crate::catalog::subscribe(
        &format!("http://127.0.0.1:{}", cfg.public_port),
        vec![(cfg.symbol.clone(), gate.market.clone())],
    )?;
    let credentials = cfg.auth_mode.from_env("IOC_BOT")?;
    let mut private = connect(&format!(
        "ws://127.0.0.1:{}/api/pri/v1/ws",
        cfg.private_port
    ))
    .await?;
    send_text(&mut private, &credentials.ws()?.to_string()).await?;
    let auth = private.read_frame().await?;
    ensure!(
        auth.payload.first() == Some(&ws_sbe::AUTH_OK),
        "authentication failed"
    );
    let mut public = connect(&format!("ws://127.0.0.1:{}/api/pub/v1/ws", cfg.public_port)).await?;
    send_text(
        &mut public,
        &json!({"type":"subscribe","channels":[format!("depth.{}",cfg.symbol)]}).to_string(),
    )
    .await?;
    let mut seq = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    let mut next = Instant::now();
    loop {
        tokio::select! {
            _=tokio::signal::ctrl_c()=>return Ok(()),
            frame=private.read_frame()=>{
                let frame=frame?;
                ensure!(frame.opcode!=OpCode::Close,"private connection closed");
                if frame.opcode==OpCode::Binary {gate.receive(&frame.payload)?;}
            }
            frame=public.read_frame()=>{
                let frame=frame?;
                ensure!(frame.opcode!=OpCode::Close,"public connection closed");
                if frame.opcode==OpCode::Binary && Instant::now()>=next {
                    let id=format!("{seq:016x}");
                    if let Some(order)=gate.place(&frame.payload,&id,&cfg.symbol,&cfg.quantity){
                        send_text(&mut private,&order.to_string()).await?;
                        tracing::info!(id,"IOC sent");
                        seq+=1;
                        next=Instant::now()+Duration::from_millis(cfg.interval_ms);
                    }
                }
            }
        }
    }
}
