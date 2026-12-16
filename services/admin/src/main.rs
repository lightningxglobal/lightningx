//! Internal admin-web adapter. Never proxy arbitrary paths or client credentials.
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use lightning_catalog::internal_addr;
use std::{env, sync::Arc, time::Duration};

#[cfg(test)]
mod tests;

struct Backend {
    client: reqwest::Client,
    address: std::net::SocketAddr,
    incoming: String,
    outgoing: String,
}

fn allowed(method: &Method, path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    let id_ok = |id: &str| id.parse::<u16>().is_ok_and(|n| n != 0);
    match (method, parts.as_slice()) {
        (&Method::POST, ["assets" | "instruments"]) => true,
        (&Method::PUT, ["assets" | "instruments", id])
        | (&Method::PUT, ["instruments", id, "rules" | "risk-tiers" | "funding"])
        | (
            &Method::POST,
            [
                "instruments",
                id,
                "list" | "halt" | "resume" | "close-only" | "delist",
            ],
        ) => id_ok(id),
        _ => false,
    }
}

async fn forward(
    State(b): State<Arc<Backend>>,
    Path(path): Path<String>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, StatusCode> {
    if !headers
        .get(header::AUTHORIZATION)
        .is_some_and(|v| v.as_bytes() == b.incoming.as_bytes())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !allowed(&method, &path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let response = b
        .client
        .request(method, format!("http://{}/api/pri/v1/admin/{path}", b.address))
        .bearer_auth(&b.outgoing)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let status = response.status();
    let content = response.headers().get(header::CONTENT_TYPE).cloned();
    let mut out = (
        status,
        response
            .bytes()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?,
    )
        .into_response();
    if let Some(content) = content {
        out.headers_mut().insert(header::CONTENT_TYPE, content);
    }
    Ok(out)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if lightning_limits::control::start(lightning_limits::control::Owner::Admin).await? { return Ok(()); }
    let addr = internal_addr(&env::var("ADMIN_ADDR")?)?;
    let token = env::var("ADMIN_TOKEN")?;
    let outgoing = env::var("DATA_MGMT_TOKEN")?;
    anyhow::ensure!(
        !token.trim().is_empty() && !outgoing.trim().is_empty() && token != outgoing,
        "two distinct admin credentials required"
    );
    let backend = Backend {
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?,
        address: internal_addr(&env::var("DATA_MGMT_ADDR")?)?,
        incoming: format!("Bearer {token}"),
        outgoing,
    };
    let app = Router::new()
        .route("/api/pri/v1/admin/*path", any(forward))
        .with_state(Arc::new(backend));
    axum::serve(tokio::net::TcpListener::bind(addr).await?, app).await?;
    Ok(())
}
