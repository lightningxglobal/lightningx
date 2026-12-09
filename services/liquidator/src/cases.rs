//! Persist an ADL proposal before any owner can prepare the settlement.
use liquidator::adl::Pair;
use sqlx::{Connection, PgConnection};
use std::sync::mpsc::{SyncSender, sync_channel};

pub type PositionKey = (i64, [u8; 16]);

/// A full queue defers this pair and all following pairs to the next sweep.
pub fn enqueue(
    sender: &SyncSender<Pair>,
    mut pairs: Vec<Pair>,
    last_sent: &mut Option<PositionKey>,
) {
    let key = |pair: &Pair| (pair.bankrupt.user_id, pair.symbol);
    pairs.sort_unstable_by_key(key);
    if let Some(last) = *last_sent {
        let start = pairs.partition_point(|pair| key(pair) <= last);
        pairs.rotate_left(start);
    }
    for pair in pairs {
        let next = key(&pair);
        if sender.try_send(pair).is_err() {
            break;
        }
        *last_sent = Some(next);
    }
}

pub fn start(decision_epoch: u64) -> anyhow::Result<SyncSender<Pair>> {
    let url = lightning_infra::db::database_url_from_env()
        .ok_or_else(|| anyhow::anyhow!("DATABASE_URL is required for ADL recording"))?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut connection = runtime.block_on(async {
        let mut connection = PgConnection::connect(&url).await?;
        sqlx::query("SELECT settlement_plan FROM adl_cases LIMIT 0").execute(&mut connection).await?;
        Ok::<_, sqlx::Error>(connection)
    })?;
    let (send, recv) = sync_channel::<Pair>(32);
    std::thread::Builder::new().name("liquidator-adl-db".into()).spawn(move || {
        let epoch = decision_epoch.to_string();
        let mut reported = false;
        for pair in recv {
            let result = runtime.block_on(async {
                if connection.ping().await.is_err() {
                    connection = PgConnection::connect(&url).await?;
                }
                insert(&mut connection, &pair, &epoch).await
            });
            match result {
                Ok(inserted) if !reported => {
                    reported = true;
                    eprintln!("liquidator ADL case ready user={} inserted={inserted}", pair.bankrupt.user_id);
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("liquidator could not record ADL case for IOC {}: {error}", pair.ioc_order_id);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
    })?;
    Ok(send)
}

async fn insert(connection: &mut PgConnection, pair: &Pair, decision_epoch: &str) -> anyhow::Result<bool> {
    let symbol = lightning_transport::unpack_str16(&pair.symbol)
        .ok_or_else(|| anyhow::anyhow!("invalid ADL symbol"))?;
    let result = sqlx::query(
        "INSERT INTO adl_cases (symbol, ioc_order_id, bankrupt_user_id, bankrupt_owner,
           bankrupt_epoch, bankrupt_version, counterparty_user_id, counterparty_owner,
           counterparty_epoch, counterparty_version, decision_epoch, qty_lots, bankrupt_side,
           settlement_price_ticks, settlement_plan)
         VALUES ($1, $2::text::numeric, $3, $4, $5::text::numeric, $6::text::numeric,
                 $7, $8, $9::text::numeric, $10::text::numeric, $11::text::numeric, $12, $13, $14, $15)
         ON CONFLICT DO NOTHING",
    )
    .bind(symbol)
    .bind(pair.ioc_order_id.to_string())
    .bind(pair.bankrupt.user_id)
    .bind(i16::try_from(pair.bankrupt.owner)?)
    .bind(pair.bankrupt_epoch.to_string())
    .bind(pair.bankrupt.version.to_string())
    .bind(pair.counterparty.user_id)
    .bind(i16::try_from(pair.counterparty.owner)?)
    .bind(pair.counterparty_epoch.to_string())
    .bind(pair.counterparty.version.to_string())
    .bind(decision_epoch)
    .bind(pair.counterparty.qty_lots)
    .bind(i16::from(pair.bankrupt_side.to_u8()))
    .bind(pair.settlement.map(|plan| plan.price_ticks))
    .bind(pair.settlement.map(sqlx::types::Json))
    .execute(connection)
    .await?;
    Ok(result.rows_affected() != 0)
}


#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::risk::PositionSide;
    use liquidator::adl::Leg;

    #[test]
    fn saturated_queue_rotates_across_positions() {
        let (send, receive) = sync_channel(1);
        let mut cursor = None;
        for expected in [1, 2, 3, 1] {
            let pairs = (1..=3).map(|user_id| Pair {
                ioc_order_id: 1, symbol: [1; 16], bankrupt_side: PositionSide::Long,
                bankrupt: Leg { owner: 0, user_id, version: 1, qty_lots: 1 },
                counterparty: Leg { owner: 1, user_id: 4, version: 1, qty_lots: 1 },
                bankrupt_epoch: 1, counterparty_epoch: 1, settlement: None,
            }).collect();
            enqueue(&send, pairs, &mut cursor);
            assert_eq!(receive.try_recv().unwrap().bankrupt.user_id, expected);
        }
    }
}
