use axum::http::Method;
pub fn permission(method: &Method, path: &str) -> Option<&'static str> {
    let parts: Vec<_> = path.split('/').collect();
    let valid = |id: &str| {
        id.parse::<u16>()
            .is_ok_and(|n| n != 0 && n.to_string() == id)
    };
    Some(match (method, parts.as_slice()) {
        (&Method::POST, ["assets"]) => "instrument.asset.register",
        (&Method::PUT, ["assets", id]) if valid(id) => "instrument.asset.register",
        (&Method::POST, ["instruments"]) => "instrument.register",
        (
            &Method::PUT,
            ["instruments", id] | ["instruments", id, "rules" | "risk-tiers" | "funding"],
        ) if valid(id) => "instrument.update",
        (&Method::POST, ["instruments", id, op]) if valid(id) => match *op {
            "list" => "instrument.list",
            "halt" => "trading.halt",
            "resume" => "trading.resume",
            "close-only" => "trading.close_only",
            "delist" => "instrument.delist",
            _ => return None,
        },
        _ => return None,
    })
}
