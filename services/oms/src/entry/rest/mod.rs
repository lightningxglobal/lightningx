/// REST API layer: auth, accounts, orders, user profile, KYC
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_domain::money::{AccountBalance, AmountAtoms};
use lightning_matching_core::engine::MatchingEngine;
use lightning_model::{OrderStatus, OrderUpdateKind};
use lightning_domain::user::models::DbOrder;
use lightning_matching_core::order::{Order, Side, TimeInForce};
use lightning_storage::order_state::{
    db_status_from_engine, db_status_from_update_kind, ws_status_from_engine,
};
use lightning_transport::tracer::ExchangeTracer;
use lightning_transport::{pack_str16, AeronCmd, OrderMeta, OrderUpdateMsg};
use lightning_domain::user::user_service::{self, LoginRequest, RegisterRequest};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, patch, post},
    Json, Router,
};
use dashmap::DashMap;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

mod state;
mod router;
mod admin;
mod market;
mod trading;
mod user;

pub use state::*;
pub use router::*;
use admin::*;
use market::*;
use trading::*;
use user::*;
pub(crate) use user::{trading_account_json, transfer_json};
