//! Writers retain delisted symbols for replay. Only directory changes and
//! newly encountered IDs touch the merge lock.
use anyhow::{Context, Result, ensure};
use lightning_catalog::{CatalogClient, CatalogConfig, CatalogEvent, Snapshot};
use lightning_transport::wire::{
    instruments,
    persist_event::{PersistFrame, PersistKind},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

type Ids = BTreeMap<i32, String>;

fn extend(ids: &mut Ids, rows: impl IntoIterator<Item = (i32, String)>) -> Result<()> {
    let mut next = ids.clone();
    for (id, symbol) in rows {
        if let Some(previous) = next.insert(id, symbol.clone()) {
            ensure!(previous == symbol, "instrument {id} changed identity");
        }
    }
    if next.len() != ids.len() {
        instruments::install_rows(next.clone()).map_err(anyhow::Error::msg)?;
        *ids = next;
    }
    Ok(())
}

pub struct WriterCatalog {
    ids: Arc<Mutex<Ids>>,
    _client: Option<CatalogClient>,
}

impl WriterCatalog {
    pub async fn start(history: Vec<(i32, String)>, offline: bool) -> Result<Self> {
        let mut initial = Ids::new();
        extend(&mut initial, history)?;
        let ids = Arc::new(Mutex::new(initial));
        let path = std::env::var_os("CATALOG_CONFIG");
        if offline
            || (path.is_none() && std::env::var("TEST_WRITER_HISTORY_ONLY").as_deref() == Ok("1"))
        {
            return Ok(Self { ids, _client: None });
        }
        #[derive(serde::Deserialize)]
        struct Config {
            catalog: CatalogConfig,
        }
        let config: Config = serde_json::from_slice(&std::fs::read(
            path.context("writer requires CATALOG_CONFIG")?,
        )?)?;
        let updates = ids.clone();
        let apply = move |snapshot: &Snapshot| {
            let mut table = updates.lock().unwrap();
            extend(
                &mut table,
                snapshot
                    .instruments()
                    .iter()
                    .map(|i| (i.instrument_id as i32, i.symbol.clone())),
            )?;
            tracing::info!("writer catalog v{} installed, {} identities", snapshot.version(), table.len());
            Ok::<_, anyhow::Error>(())
        };
        let (client, ()) = CatalogClient::start_with(config.catalog, 0, move |snapshot| {
            apply(snapshot)?;
            Ok((
                move |next: &Snapshot, _: &CatalogEvent| {
                    apply(next)?;
                    Ok(true)
                },
                (),
            ))
        })
        .await?;
        Ok(Self {
            ids,
            _client: Some(client),
        })
    }

    #[cold]
    pub async fn resolve(&self, pg: &sqlx::PgPool, id: u16) -> Result<()> {
        let symbol =
            sqlx::query_scalar::<_, String>("SELECT symbol FROM symbols WHERE instrument_id=$1")
                .bind(i32::from(id))
                .fetch_optional(pg)
                .await?
                .with_context(|| format!("unknown persistence instrument {id}"))?;
        extend(&mut self.ids.lock().unwrap(), [(i32::from(id), symbol)])
    }
}

fn instrument_id(frame: &PersistFrame) -> Option<u16> {
    Some(match frame.kind()? {
        PersistKind::OrderUpsertV2 => frame.as_order_upsert_v2()?.instrument_id,
        PersistKind::PositionUpsert => frame.as_position_upsert()?.instrument_id,
        PersistKind::PositionDelete => frame.as_position_delete()?.instrument_id,
        PersistKind::TradeInsertV2 => frame.as_trade_insert_v2()?.instrument_id,
        PersistKind::FillInsert => frame.as_fill_insert()?.instrument_id,
        PersistKind::MatchingEvent => frame.as_matching_event()?.instrument_id,
        PersistKind::FundingSettled => frame.as_funding_settled()?.instrument_id,
        _ => return None,
    })
}

/// Check before consuming a sequence or crossing a funding boundary.
pub fn missing(frame: &PersistFrame) -> Result<Option<u16>> {
    let Some(id) = instrument_id(frame) else {
        return Ok(None);
    };
    ensure!(id != 0, "zero persistence instrument id");
    Ok(instruments::symbol_of(id).is_none().then_some(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::persist_event::{FundingSettledPayload, PositionDeletePayload};

    #[test]
    fn never_reassign_historical_ids() {
        let mut ids = BTreeMap::from([(7, "OLD".to_string())]);
        assert!(extend(&mut ids, [(7, "NEW".into())]).is_err());
        assert!(extend(&mut ids, [(8, "OLD".into())]).is_err());
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[&7], "OLD");
    }

    #[test]
    fn check_funding_and_delete_before_writer_checkpoints() {
        let funding = PersistFrame::funding_settled(FundingSettledPayload {
            instrument_id: 513,
            rate_e9: 1,
            mark_price_ticks: 1,
            notional_scale: 1,
            settled_at_ms: 1,
            next_settlement_at_ms: 2,
        });
        assert_eq!(instrument_id(&funding), Some(513));
        let delete = PersistFrame::position_delete(PositionDeletePayload {
            margin_mode: 1,
            instrument_id: 0,
            user_id: 1,
            trading_account_no: 0,
        });
        assert_eq!(instrument_id(&delete), Some(0));
        assert!(missing(&delete).is_err());
    }
}
