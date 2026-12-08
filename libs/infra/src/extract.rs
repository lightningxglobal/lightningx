//! Axum extractors whose refusal is a JSON `{"error": ...}` body (same
//! status as axum's own), so every 400 of a customer route is JSON.

use axum::{
    Json,
    extract::{
        FromRequest, FromRequestParts, Query, Request,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{StatusCode, request::Parts},
};
use serde_json::{Value, json};

/// `Json<T>` with a JSON refusal.
pub struct JsonBody<T>(pub T);

#[axum::async_trait]
impl<S, T> FromRequest<S> for JsonBody<T>
where
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(r) => Err((r.status(), Json(json!({"error": r.body_text()})))),
        }
    }
}

/// `Query<T>` with a JSON refusal.
pub struct QueryParams<T>(pub T);

#[axum::async_trait]
impl<S, T> FromRequestParts<S> for QueryParams<T>
where
    Query<T>: FromRequestParts<S, Rejection = QueryRejection>,
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(v)) => Ok(Self(v)),
            Err(r) => Err((r.status(), Json(json!({"error": r.body_text()})))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[tokio::test]
    async fn refused_json_and_query_are_json_errors() {
        let request = Request::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from("{"))
            .unwrap();
        let Err((status, Json(body))) = JsonBody::<Value>::from_request(request, &()).await else {
            panic!("a broken body must be refused");
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());

        #[derive(Deserialize)]
        struct Q {
            #[allow(dead_code)]
            a: String,
        }
        let (mut parts, _) = Request::builder()
            .uri("/x?a=1&a=2")
            .body(())
            .unwrap()
            .into_parts();
        let Err((status, Json(body))) = QueryParams::<Q>::from_request_parts(&mut parts, &()).await
        else {
            panic!("a repeated key must be refused");
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());
    }
}
