use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub email: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub full_name: Option<String>,
    pub kyc_status: String,
    pub registration_ip: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct DbAccount {
    pub id: i64,
    pub user_id: i64,
    pub asset: String,
    pub balance_atoms: i64,
    pub frozen_atoms: i64,
    pub updated_at: DateTime<Utc>,
}

/// One `orders` row (migration 040). Enum columns are `lightning_model`
/// codes: side, order_type, time_in_force, source, status, reason,
/// trigger_direction; `flags` holds `OrderFlags` bits. Amounts in atoms.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct DbOrder {
    pub id: i64,
    pub user_id: i64,
    pub trading_account_no: i16,
    pub symbol: String,
    pub side: i16,
    pub order_type: i16,
    pub time_in_force: i16,
    pub flags: i16,
    pub source: i16,
    pub price_atoms: Option<i64>,
    pub quantity_atoms: i64,
    pub filled_atoms: i64,
    pub trigger_price_atoms: Option<i64>,
    pub trigger_direction: Option<i16>,
    pub parent_order_id: Option<i64>,
    pub status: i16,
    pub reason: Option<i16>,
    pub client_order_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct DbTrade {
    pub id: i64,
    pub symbol: String,
    pub buy_order_id: i64,
    pub sell_order_id: i64,
    pub price: f64,
    pub quantity: f64,
    pub buy_fee: f64,
    pub sell_fee: f64,
    pub created_at: DateTime<Utc>,
}
