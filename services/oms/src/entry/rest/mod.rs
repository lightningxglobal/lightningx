use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, patch, post},
};
use dashmap::DashMap;
use lightning_domain::money::{AccountBalance, AmountAtoms};
use lightning_domain::user::models::DbOrder;
use lightning_domain::user::user_service::{self, LoginRequest, RegisterRequest};
use lightning_matching_core::order::{Side, TimeInForce};
use lightning_model::OrderStatus;
/// REST API layer: auth, accounts, orders, user profile, KYC
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_transport::tracer::ExchangeTracer;
use lightning_transport::{AeronCmd, OrderMeta, OrderUpdateMsg, pack_str16};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::HashSet;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

mod admin;
pub(crate) mod controls;
mod market;
mod router;
mod state;
mod trading;
mod user;

use admin::*;
use market::*;
pub use router::*;
pub use state::*;
use trading::*;
#[cfg(test)]
pub(crate) use trading::{PlaceOrderRequest, handle_place_order};
pub(crate) use trading::position_views;
use user::*;
pub(crate) use user::{trading_account_json, transfer_json};

pub(crate) use lightning_infra::extract::{JsonBody, QueryParams};
