//! Only the forced-order loop requests permits. Never hold an account lock across SQL.
use lightning_storage::pg::insurance::{self, Policy};
use sqlx::PgPool;
use tokio::sync::oneshot;

// Forced IOC takers pay no fee. Long exits can lose a fraction of an atom
// per fill. Short partial closes can round down the released cost basis.
pub(super) fn rounding_buffer(long: bool, price: i64, qty: i64, scale: i64, cost: i64) -> i64 {
    if long {
        let value = lightning_domain::risk::calc::calc_notional_atoms;
        value(price, qty, scale) - qty * value(price, 1, scale)
    } else if cost % qty != 0 {
        qty - 1
    } else { 0 }
}

#[test]
fn split_fill_rounding() {
    assert_eq!(rounding_buffer(true, 3, 4, 2_000_000, 8), 2);
    assert_eq!(rounding_buffer(true, 3, 4, 1_000_000, 8), 0);
    assert_eq!(rounding_buffer(false, 3, 4, 1_000_000, 9), 3);
}

pub(super) struct Permit {
    pub order: u64,
    pub worst: i64,
    pub approved: bool,
    pool: PgPool,
}

impl Permit {
    pub fn request(pool: PgPool, policy: Policy, order: u64, user: i64, instrument: u16, worst: i64)
        -> oneshot::Receiver<Self> {
        let (send, recv) = oneshot::channel();
        tokio::spawn(async move {
            match insurance::reserve(&pool, policy, order, user, instrument, worst).await {
                Ok(approved) => { let _ = send.send(Self { pool, order, worst, approved }); }
                Err(error) => tracing::error!(user, order, %error, "insurance reservation unavailable"),
            }
        });
        recv
    }

    pub fn issued(mut self) {
        self.approved = false;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        // A stale recheck or cancelled request never entered the matcher.
        if !self.approved { return; }
        let pool = self.pool.clone();
        let order = self.order;
        tokio::spawn(async move {
            let result: anyhow::Result<()> = async {
                let mut tx = pool.begin().await?;
                insurance::settle(&mut tx, order, 0).await?;
                tx.commit().await?;
                Ok(())
            }.await;
            if let Err(error) = result {
                tracing::error!(order, %error, "unused insurance reservation remains held");
            }
        });
    }
}
