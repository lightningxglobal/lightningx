use super::*;
use lightning_domain::money::AmountAtoms;
use lightning_domain::symbol_rules::SymbolRules;

const MARK_BASED_FIELDS: &str = "mark_price, unrealized_pnl and liquidation_price need a live \
    mark price and are not stored; read them from the OMS GET /api/positions";

/// Rules of a listed symbol; `None` for a symbol the build does not know,
/// with at most one warning per symbol per minute.
fn rules(symbol: &str) -> Option<SymbolRules> {
    let rules = SymbolRules::try_for_symbol(symbol);
    if rules.is_none() && should_warn(symbol, std::time::Instant::now()) {
        tracing::warn!("position in unknown symbol {symbol:?}: price fields left null");
    }
    rules
}

/// True at most once per symbol per minute.
pub(super) fn should_warn(symbol: &str, now: std::time::Instant) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static LAST: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
    let mut last = LAST.get_or_init(Default::default).lock().unwrap();
    match last.get(symbol) {
        Some(at) if now.saturating_duration_since(*at) < std::time::Duration::from_secs(60) => {
            false
        }
        _ => {
            last.insert(symbol.to_string(), now);
            true
        }
    }
}

#[derive(sqlx::FromRow)]
struct PositionRow {
    symbol: String,
    side: String,
    qty_lots: i64,
    entry_price_ticks: i64,
    leverage: i16,
    used_margin_atoms: i64,
    updated_at: chrono::DateTime<chrono::Utc>,
}

/// GET /api/positions — the stored perpetual positions, one per symbol,
/// ordered by symbol. Raw lots/ticks/atoms plus the display fields the
/// OMS positions endpoint uses (`quantity`, `entry_price`, `used_margin`).
pub(super) async fn handle_positions(
    State(s): State<AppState>,
    headers: HeaderMap,
    p: Result<Query<PageParams>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let Query(p) = match p {
        Ok(p) => p,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    let paging = match Paging::parse(&p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&capped_count_sql(
            "SELECT 1 FROM positions WHERE user_id = $1",
        ))
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        let rows = sqlx::query_as::<_, PositionRow>(
            "SELECT symbol, side, qty_lots, entry_price_ticks, leverage, used_margin_atoms, updated_at
             FROM positions_readable WHERE user_id = $1 ORDER BY symbol LIMIT $2 OFFSET $3",
        )
        .bind(user_id)
        .bind(paging.read_limit())
        .bind(paging.offset())
        .fetch_all(&mut *tx)
        .await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };
    match read.await {
        Ok((counted, rows)) => {
            let items = rows
                .iter()
                .map(|p| {
                    let rules = rules(&p.symbol);
                    json!({
                        "symbol": p.symbol,
                        "side": p.side,
                        "qty_lots": p.qty_lots,
                        "entry_price_ticks": p.entry_price_ticks,
                        "leverage": p.leverage,
                        // Decimal strings (D2); null for an unlisted symbol.
                        "quantity": rules.and_then(|r| r.lots_to_quantity_atoms(p.qty_lots).ok()).map(AmountAtoms::to_decimal_string),
                        "entry_price": rules.and_then(|r| r.ticks_to_price_atoms(p.entry_price_ticks).ok()).map(AmountAtoms::to_decimal_string),
                        "used_margin": AmountAtoms::from_atoms(p.used_margin_atoms).to_decimal_string(),
                        "updated_at": p.updated_at,
                    })
                })
                .collect();
            let mut body = page_body(items, paging, counted);
            body["margin_asset"] = json!(MARGIN_ASSET);
            body["mark_based_fields"] = json!(MARK_BASED_FIELDS);
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => db_error(e),
    }
}
