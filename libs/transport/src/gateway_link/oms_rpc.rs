use axum::body::{Body, Bytes, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use super::oms_link::MAX_REST_PAYLOAD;

#[derive(Clone, Serialize, Deserialize)]
pub enum Principal {
    Public,
    User(lightning_domain::user::user_service::Claims),
    DepositWatcher,
    Admin,
}

tokio::task_local! {
    static PRINCIPAL: Principal;
}

pub fn current_principal() -> Option<Principal> {
    PRINCIPAL.try_with(Clone::clone).ok()
}

pub async fn with_principal<T>(
    principal: Principal,
    operation: impl Future<Output = T>,
) -> T {
    PRINCIPAL.scope(principal, operation).await
}

#[derive(Serialize, Deserialize)]
struct RequestMeta {
    method: String,
    target: String,
    principal: Principal,
    headers: Vec<(String, Vec<u8>)>,
}

#[derive(Serialize, Deserialize)]
struct ResponseMeta {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
}

pub async fn request_into_packet(
    mut request: Request,
    target: &str,
    principal: Principal,
) -> Option<Vec<u8>> {
    request
        .headers_mut()
        .remove(axum::http::header::AUTHORIZATION);
    strip_connection_headers(request.headers_mut());
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, MAX_REST_PAYLOAD).await.ok()?;
    pack(
        &RequestMeta {
            method: parts.method.to_string(),
            target: target.to_owned(),
            principal,
            headers: encode_headers(&parts.headers),
        },
        body,
    )
}

pub fn packet_into_request(packet: &[u8]) -> Option<(Request, Principal)> {
    let (meta, body): (RequestMeta, _) = unpack(packet)?;
    if !meta.target.starts_with("/api/") && !meta.target.starts_with("/internal/withdrawal-owner/")
    {
        return None;
    }
    let uri = meta.target.parse::<Uri>().ok()?;
    if uri.scheme().is_some() || uri.authority().is_some() {
        return None;
    }
    let mut request = Request::new(Body::from(body.to_vec()));
    *request.method_mut() = Method::from_bytes(meta.method.as_bytes()).ok()?;
    *request.uri_mut() = uri;
    *request.headers_mut() = decode_headers(meta.headers)?;
    Some((request, meta.principal))
}

pub async fn response_into_packet(mut response: Response) -> Option<Vec<u8>> {
    strip_connection_headers(response.headers_mut());
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, MAX_REST_PAYLOAD).await.ok()?;
    pack(
        &ResponseMeta {
            status: parts.status.as_u16(),
            headers: encode_headers(&parts.headers),
        },
        body,
    )
}

pub fn status_packet(status: StatusCode) -> Vec<u8> {
    pack(
        &ResponseMeta {
            status: status.as_u16(),
            headers: Vec::new(),
        },
        Bytes::new(),
    )
    .expect("the status-only reply fits the wire frame")
}

pub fn packet_into_response(packet: &[u8]) -> Option<Response> {
    let (meta, body): (ResponseMeta, _) = unpack(packet)?;
    let mut response = Response::new(Body::from(body.to_vec()));
    *response.status_mut() = StatusCode::from_u16(meta.status).ok()?;
    *response.headers_mut() = decode_headers(meta.headers)?;
    Some(response)
}

fn encode_headers(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.as_bytes().to_vec()))
        .collect()
}

fn decode_headers(encoded: Vec<(String, Vec<u8>)>) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in encoded {
        headers.append(
            HeaderName::from_bytes(name.as_bytes()).ok()?,
            HeaderValue::from_bytes(&value).ok()?,
        );
    }
    Some(headers)
}

fn pack(meta: &impl Serialize, body: Bytes) -> Option<Vec<u8>> {
    let meta = serde_json::to_vec(meta).ok()?;
    let capacity = 4 + meta.len() + body.len();
    if capacity > MAX_REST_PAYLOAD {
        return None;
    }
    let mut output = Vec::with_capacity(capacity);
    output.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    output.extend_from_slice(&meta);
    output.extend_from_slice(&body);
    Some(output)
}

fn unpack<'a, T: Deserialize<'a>>(input: &'a [u8]) -> Option<(T, &'a [u8])> {
    let (prefix, data) = input.split_first_chunk::<4>()?;
    let header_len = u32::from_le_bytes(*prefix) as usize;
    if header_len > data.len() || input.len() > MAX_REST_PAYLOAD {
        return None;
    }
    let (header, body) = data.split_at(header_len);
    Some((serde_json::from_slice(header).ok()?, body))
}

fn strip_connection_headers(headers: &mut HeaderMap) {
    use axum::http::header;
    let connected: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in connected {
        if name != header::AUTHORIZATION {
            headers.remove(name);
        }
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "host",
    ] {
        headers.remove(name);
    }
}
