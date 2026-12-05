//! Process plumbing shared by every service: database pool, leader lease, metrics, ids, idle strategy.

pub mod db;
pub mod extract;
pub mod idle;
pub mod leader;
pub mod metrics;
pub mod snowflake;
pub mod util;
