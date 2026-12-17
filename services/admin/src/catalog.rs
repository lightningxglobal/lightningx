use axum::http::Method;
pub fn allowed(method: &Method, path: &str) -> bool {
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
