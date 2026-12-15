//! Compile the catalog off the mark calculation loop. Only LISTED instruments
//! need valuation, including HALTED and CLOSE_ONLY instruments.
use super::{Marks, Service, proto};
use anyhow::{Context, Result};
use lightning_catalog::{CatalogClient, CatalogConfig, CatalogEvent, Snapshot};
use lightning_domain::money::AmountAtoms;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::watch;
use tonic::{Request, Response, Status};

pub(super) struct Listing {
    pub id: u32,
    pub pair: (String, String),
    pub tick_atoms: i64,
    pub funding: Option<super::funding::Policy>,
}

#[derive(Default)]
pub struct Directory {
    pub(super) version: u64,
    pub(super) listed: HashMap<String, Listing>,
}

impl Directory {
    pub fn build(snapshot: &Snapshot) -> Result<Arc<Self>> {
        let asset = |id| {
            snapshot
                .asset(id)
                .context("missing catalog asset")
                .map(|a| a.code.clone())
        };
        let mut listed = HashMap::new();
        for i in snapshot.listed_instruments() {
            let rules = i.rules.as_ref().context("missing listed rules")?;
            // Snapshot validation checks that the tick fits price_scale.
            let tick_atoms = AmountAtoms::from_decimal_str(&rules.tick_size)?.atoms();
            listed.insert(
                i.symbol.clone(),
                Listing {
                    id: i.instrument_id,
                    pair: (
                        asset(i.underlying_asset_id as u16)?,
                        asset(i.quote_asset_id as u16)?,
                    ),
                    tick_atoms,
                    funding: i
                        .funding
                        .as_ref()
                        .filter(|f| f.enabled)
                        .map(|f| super::funding::Policy::parse(f).with_context(|| {
                            format!("{} needs whole-minute funding intervals and rates representable at scale 9", i.symbol)
                        }))
                        .transpose()?,
                },
            );
        }
        Ok(Arc::new(Self {
            version: snapshot.version(),
            listed,
        }))
    }

    pub async fn subscribe(
        config: CatalogConfig,
    ) -> Result<(CatalogClient, watch::Receiver<Arc<Self>>)> {
        CatalogClient::start_with(config, 0, |snapshot| {
            let (tx, rx) = watch::channel(Self::build(snapshot)?);
            let deliver = move |next: &Snapshot, _: &CatalogEvent| {
                tx.send_replace(Self::build(next)?);
                Ok(true)
            };
            Ok((deliver, rx))
        })
        .await
    }
}

impl Marks {
    pub(super) fn install(&mut self, directory: Arc<Directory>, now_ms: u64) {
        for target in &mut self.targets {
            let tick = directory
                .listed
                .get(&target.symbol)
                .filter(|listing| listing.pair == target.pair)
                .map_or(0, |listing| listing.tick_atoms);
            if target.tick_atoms == tick {
                continue;
            }
            target.tick_atoms = tick;
            target.index = 0;
            target.basis.clear();
            if tick == 0 {
                for source in &mut target.sources {
                    source.applied = None;
                }
            }
            // Keep the zero in the delta stream for clients with older cursors.
            if tick == 0 && target.mark.as_ref().is_some_and(|m| m.price_atoms > 0) {
                self.sequence += 1;
                target.record(self.sequence, 0, now_ms);
            }
        }
        self.funding.clear();
        self.directory = directory;
    }

    pub(super) fn status(&self) -> proto::GetStatusResponse {
        let targets: HashMap<_, _> = self.targets.iter().map(|t| (&t.symbol, t)).collect();
        let mut instruments = Vec::with_capacity(self.directory.listed.len());
        for (symbol, listing) in &self.directory.listed {
            let reason = match targets.get(symbol) {
                None => "MISSING_MAPPING",
                Some(t) if t.tick_atoms == 0 => "ASSET_MISMATCH",
                Some(t) if t.mark.as_ref().is_none_or(|m| m.price_atoms == 0) => "NO_VALID_PRICE",
                _ => "",
            };
            instruments.push(proto::InstrumentStatus {
                instrument_id: listing.id,
                symbol: symbol.clone(),
                ready: reason.is_empty(),
                reason: reason.into(),
            });
        }
        instruments.sort_unstable_by_key(|i| i.instrument_id);
        proto::GetStatusResponse {
            catalog_version: self.directory.version,
            instruments,
        }
    }
}

#[tonic::async_trait]
impl proto::mark_status_server::MarkStatus for Service {
    async fn get_status(
        &self,
        _: Request<proto::GetStatusRequest>,
    ) -> Result<Response<proto::GetStatusResponse>, Status> {
        Ok(Response::new(self.0.lock().unwrap().status()))
    }
}
