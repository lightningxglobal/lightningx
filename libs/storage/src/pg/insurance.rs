#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fund_limits_include_holds_and_round_up() {
        let p = Policy { reserve_floor_atoms: 50, max_drawdown_bps: 2000,
            drawdown_window_secs: 3600, recovery_buffer_bps: 500 };
        assert_eq!(p.available(100, 101, 0, 9), 10);
        assert_eq!(p.available(55, 55, 0, 3), 2);
        assert_eq!(p.available(84, 84, 100, 0), 0);
        assert_eq!(p.available(85, 85, 100, 0), 17);
    }
}

use anyhow::{Result, ensure};
use sqlx::{PgPool, PgConnection};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub reserve_floor_atoms: i64,
    pub max_drawdown_bps: i64,
    pub drawdown_window_secs: i32,
    pub recovery_buffer_bps: i64,
}

impl Policy {
    pub fn load() -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("INSURANCE_FUND_CONFIG") else { return Ok(None) };
        let p: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        ensure!(p.reserve_floor_atoms >= 0 && (1..=10000).contains(&p.max_drawdown_bps)
            && (0..p.max_drawdown_bps).contains(&p.recovery_buffer_bps)
            && p.drawdown_window_secs > 0, "invalid insurance policy");
        Ok(Some(p))
    }

    fn available(self, balance: i64, peak: i64, paused: i64, held: i64) -> i64 {
        let ceil = |v: i64, bps: i64| (i128::from(v) * i128::from(bps) + 9999) / 10000;
        let floor = |v| ceil(v, 10000 - self.max_drawdown_bps).max(self.reserve_floor_atoms.into());
        if paused > 0 && i128::from(balance) < floor(paused) + ceil(paused, self.recovery_buffer_bps) {
            return 0;
        }
        (i128::from(balance) - floor(peak) - i128::from(held)).max(0) as i64
    }
}

pub async fn configure(pool: &PgPool, policy: Option<Policy>) -> Result<()> {
    if let Some(p) = policy {
        sqlx::query("INSERT INTO insurance_policy(id,policy) VALUES(1,$1) ON CONFLICT DO NOTHING")
            .bind(sqlx::types::Json(p)).execute(pool).await?;
    }
    let stored: Option<serde_json::Value> = sqlx::query_scalar("SELECT policy FROM insurance_policy WHERE id=1")
        .fetch_optional(pool).await?;
    ensure!(stored == policy.map(serde_json::to_value).transpose()?, "insurance policy mismatch");
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reservation { Busy, Approved, Diverted }

pub async fn reserve(pool: &PgPool, p: Policy, order: u64, user: i64, instrument: u16, worst: i64) -> Result<Reservation> {
    let mut tx = pool.begin().await?;
    let balance: i64 = sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id=1 FOR UPDATE")
        .fetch_one(&mut *tx).await?;
    let (peak, paused, held, busy): (i64,i64,i64,bool) = sqlx::query_as(
        "SELECT insurance_peak($1),paused_peak,
         (SELECT coalesce(sum(reserved_atoms),0)::bigint FROM insurance_iocs WHERE state='held'),
         EXISTS(SELECT FROM insurance_iocs WHERE state='held' AND user_id=$2)
         FROM insurance_policy WHERE id=1 AND policy=$3")
        .bind(p.drawdown_window_secs).bind(user).bind(sqlx::types::Json(p)).fetch_one(&mut *tx).await?;
    if busy { return Ok(Reservation::Busy); }
    let ok = worst <= p.available(balance, peak.max(balance), paused, held);
    sqlx::query("INSERT INTO insurance_iocs(order_id,user_id,instrument_id,reserved_atoms,state) VALUES($1,$2,$3,$4,$5)")
        .bind(i64::try_from(order)?).bind(user).bind(i32::from(instrument)).bind(worst)
        .bind(if ok { "held" } else { "diverted" }).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(if ok { Reservation::Approved } else { Reservation::Diverted })
}

/// Caller owns the transaction. A replay must agree with the original terminal delta.
pub async fn settle(conn: &mut PgConnection, order: u64, delta: i64) -> Result<()> {
    sqlx::query("SELECT id FROM insurance_fund WHERE id=1 FOR UPDATE").fetch_one(&mut *conn).await?;
    let (state, reserved, actual): (String,i64,Option<i64>) = sqlx::query_as(
        "SELECT state,reserved_atoms,actual_atoms FROM insurance_iocs WHERE order_id=$1 FOR UPDATE")
        .bind(order as i64).fetch_one(&mut *conn).await?;
    if state == "settled" {
        ensure!(actual == Some(delta), "conflicting insurance settlement");
        return Ok(());
    }
    ensure!(state == "held" && delta >= -reserved, "uncovered insurance settlement");
    sqlx::query("UPDATE insurance_iocs SET state='settled',actual_atoms=$2 WHERE order_id=$1")
        .bind(order as i64).bind(delta).execute(&mut *conn).await?;
    if delta != 0 {
        sqlx::query("UPDATE insurance_fund SET balance_atoms=balance_atoms+$1,updated_at=NOW() WHERE id=1")
            .bind(delta).execute(conn).await?;
    }
    Ok(())
}
