/// REST API layer: auth, accounts, orders, user profile, KYC
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_domain::money::{AccountBalance, AmountAtoms};
use lightning_matching_core::engine::MatchingEngine;
use lightning_model::OrderStatus;
use lightning_domain::user::models::DbOrder;
use lightning_matching_core::order::{Order, Side, TimeInForce};
use lightning_transport::tracer::ExchangeTracer;
use lightning_transport::{pack_str16, AeronCmd, OrderMeta, OrderUpdateMsg};
use lightning_domain::user::user_service::{self, LoginRequest, RegisterRequest};
use axum::{
    extract::{Query, State},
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
#[cfg(test)]
pub(crate) use trading::{handle_place_order, PlaceOrderRequest};
use user::*;
pub(crate) use user::{trading_account_json, transfer_json};

/// `Json<T>` whose refusal is a JSON `{"error": ...}` body (same status).
pub(crate) struct JsonBody<T>(pub T);

#[axum::async_trait]
impl<S, T> axum::extract::FromRequest<S> for JsonBody<T>
where
    Json<T>: axum::extract::FromRequest<S, Rejection = axum::extract::rejection::JsonRejection>,
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(r) => Err((r.status(), Json(json!({"error": r.body_text()})))),
        }
    }
}

/// `Query<T>` whose refusal is a JSON `{"error": ...}` body (same status).
pub(crate) struct QueryParams<T>(pub T);

#[axum::async_trait]
impl<S, T> axum::extract::FromRequestParts<S> for QueryParams<T>
where
    Query<T>: axum::extract::FromRequestParts<S, Rejection = axum::extract::rejection::QueryRejection>,
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(v)) => Ok(Self(v)),
            Err(r) => Err((r.status(), Json(json!({"error": r.body_text()})))),
        }
    }
}

#[cfg(test)]
mod extractor_tests {
    use super::*;
    use axum::extract::{FromRequest, FromRequestParts};

    #[tokio::test]
    async fn refused_json_and_query_are_json_errors() {
        let request = axum::extract::Request::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from("{"))
            .unwrap();
        let Err((status, Json(body))) = JsonBody::<Value>::from_request(request, &()).await else {
            panic!("a broken body must be refused");
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());

        let (mut parts, _) = axum::extract::Request::builder().uri("/x?a=1&a=2").body(()).unwrap().into_parts();
        #[derive(Deserialize)]
        struct Q {
            #[allow(dead_code)]
            a: String,
        }
        let Err((status, Json(body))) = QueryParams::<Q>::from_request_parts(&mut parts, &()).await else {
            panic!("a repeated key must be refused");
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());
    }
}
