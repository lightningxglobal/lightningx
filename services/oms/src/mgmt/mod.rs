//! OMS management port (split mode): HTTP on its own `oms-mgmt` thread,
//! transfers handed to the owning order worker through a lock-free queue.

mod marks;
mod queue;
mod server;

pub(crate) use marks::{Marks, mark_stale_ms, start_mark_feed};
pub(crate) use queue::drain_one_mgmt;
pub use queue::{MgmtCommand, MgmtQueues, MgmtResult};
pub(crate) use server::{Delivery, Dispatch};

use crate::entry::rest::AppState;
use crate::gateway_link::Config;

/// Starts the `oms-mgmt` thread: a `current_thread` runtime with its own
/// two-connection PG pool that drains worker results, runs the periodic
/// transfer sweep and, when `MGMT_ADDR` is set, serves the management
/// routes.
pub(crate) fn start(
    config: Config,
    state: AppState,
    queues: MgmtQueues,
    database_url: String,
    marks: std::sync::Arc<Marks>,
) -> anyhow::Result<()> {
    std::thread::Builder::new()
        .name("oms-mgmt".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("oms-mgmt runtime");
            runtime.block_on(server::run(config, state, queues, database_url, marks));
        })?;
    Ok(())
}
