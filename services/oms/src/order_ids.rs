//! Positive BIGINT: 7 issuer bits and a nonzero 56-bit sequence.
//! The ownership session stays independent of background reservation writes.
use anyhow::{Result, ensure};
use sqlx::{Connection, PgConnection};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

const BITS: u32 = 56;
const MASK: u64 = (1 << BITS) - 1;
const BLOCK: u64 = 1 << 24;

pub struct OrderIds {
    next: AtomicU64,
    through: AtomicU64,
}

impl OrderIds {
    fn range(first: u64, last: u64) -> Self {
        Self {
            next: AtomicU64::new(first),
            through: AtomicU64::new(last),
        }
    }

    #[inline]
    pub(crate) fn take(&self) -> Option<u64> {
        let mut id = self.next.load(Ordering::Relaxed);
        loop {
            if id > self.through.load(Ordering::Acquire) {
                return None;
            }
            match self
                .next
                .compare_exchange_weak(id, id + 1, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return Some(id),
                Err(current) => id = current,
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::range(1, MASK)
    }

    #[cfg(test)]
    pub(crate) fn exhaust_for_test(&self) {
        self.through.store(0, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn load(&self, order: Ordering) -> u64 {
        self.next.load(order)
    }
}

pub(crate) async fn lock(url: &str, issuer: u64) -> Result<PgConnection> {
    ensure!(issuer < 128, "OMS ID outside 0..=127: {issuer}");
    let mut conn = PgConnection::connect(url).await?;
    let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1, $2)")
        .bind(0x4f4d53_i32)
        .bind(issuer as i32)
        .fetch_one(&mut conn)
        .await?;
    ensure!(acquired, "OMS shard {issuer} already has an owner");
    sqlx::query("SET synchronous_commit = on")
        .execute(&mut conn)
        .await?;
    Ok(conn)
}

async fn reserve(conn: &mut PgConnection, issuer: u64) -> Result<OrderIds> {
    let prefix = issuer << BITS;
    // Old IDs have no issuer field. Only numbers in this prefix can overlap.
    let history: Option<i64> =
        sqlx::query_scalar("SELECT MAX(id) FROM orders WHERE id BETWEEN $1 AND $2")
            .bind((prefix + 1) as i64)
            .bind((prefix | MASK) as i64)
            .fetch_one(&mut *conn)
            .await?;
    let saved: Option<i64> =
        sqlx::query_scalar("SELECT reserved_through FROM oms_order_ids WHERE oms_id=$1")
            .bind(issuer as i16)
            .fetch_optional(&mut *conn)
            .await?;
    let high = (history.unwrap_or(0) as u64 & MASK).max(saved.unwrap_or(0) as u64);
    ensure!(high < MASK, "OMS {issuer} exhausted 56-bit order IDs");
    let last = (high + BLOCK).min(MASK);
    let result = sqlx::query(
        "INSERT INTO oms_order_ids (oms_id,reserved_through) VALUES ($1,$2)
                 ON CONFLICT (oms_id) DO UPDATE SET reserved_through=EXCLUDED.reserved_through
                 WHERE oms_order_ids.reserved_through=$3",
    )
    .bind(issuer as i16)
    .bind(last as i64)
    .bind(saved)
    .execute(&mut *conn)
    .await?;
    ensure!(
        result.rows_affected() == 1,
        "OMS {issuer} reservation changed"
    );
    let first = prefix | (high + 1);
    tracing::info!(
        issuer,
        initial_id = first,
        reserved_through = prefix | last,
        "OMS order IDs reserved"
    );
    Ok(OrderIds::range(first, prefix | last))
}

async fn extend(conn: &mut PgConnection, ids: &OrderIds, issuer: u64) -> Result<()> {
    let end = ids.through.load(Ordering::Relaxed);
    let last = ((end & MASK) + BLOCK).min(MASK);
    // One autocommitted statement. Never publish a range on uncertain commit.
    let result = sqlx::query(
        "UPDATE oms_order_ids SET reserved_through=$1
                 WHERE oms_id=$2 AND reserved_through=$3",
    )
    .bind(last as i64)
    .bind(issuer as i16)
    .bind((end & MASK) as i64)
    .execute(conn)
    .await?;
    ensure!(
        result.rows_affected() == 1,
        "OMS {issuer} reservation changed"
    );
    ids.through
        .store((issuer << BITS) | last, Ordering::Release);
    Ok(())
}

pub(crate) async fn start(
    mut owner: PgConnection,
    issuer: u64,
    pool: sqlx::PgPool,
) -> Result<Arc<OrderIds>> {
    let ids = Arc::new(reserve(&mut owner, issuer).await?);
    // This session holds the shard lock. A failed reservation on a different
    // connection must never drop the lock or stop processing existing fills.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Err(error) = owner.ping().await {
                tracing::error!(issuer, %error, "OMS ownership session lost");
                std::process::exit(1);
            }
        }
    });
    let weak = Arc::downgrade(&ids);
    tokio::spawn(async move {
        let mut failed = false;
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let Some(ids) = weak.upgrade() else { return };
            let end = ids.through.load(Ordering::Relaxed);
            if end & MASK == MASK {
                tracing::warn!(issuer, "last order ID range in use");
                return;
            }
            if end + 1 - ids.next.load(Ordering::Relaxed) > BLOCK / 2 {
                continue;
            }
            let result = async {
                let mut conn = pool.acquire().await?;
                extend(&mut conn, &ids, issuer).await
            }
            .await;
            if let Err(error) = result {
                if !failed {
                    tracing::error!(issuer, %error, "order ID renewal failed, retaining committed range");
                }
                failed = true;
                tokio::time::sleep(Duration::from_secs(1)).await;
            } else if failed {
                tracing::info!(issuer, "order ID renewal recovered");
                failed = false;
            }
        }
    });
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_bigint_is_issued_once_without_crossing_the_sign_bit() {
        let end = i64::MAX as u64;
        let ids = OrderIds::range(end - 1, end);
        assert_eq!(ids.take(), Some(end - 1));
        assert_eq!(ids.take(), Some(end));
        assert_eq!(ids.take(), None);
    }

    #[test]
    fn concurrent_workers_cannot_cross_a_reservation() {
        let first = (99 << BITS) + 1;
        let ids = OrderIds::range(first, first + 4095);
        let mut issued = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| s.spawn(|| std::iter::from_fn(|| ids.take()).collect::<Vec<_>>()))
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        issued.sort_unstable();
        assert_eq!(issued, (first..first + 4096).collect::<Vec<_>>());
        ids.through.store(first + 4096, Ordering::Release);
        assert_eq!(ids.take(), Some(first + 4096));
        assert_eq!(ids.take(), None);
    }

    #[tokio::test]
    #[ignore = "requires isolated ORDER_ID_TEST_DATABASE_URL"]
    async fn postgres_reserves_above_legacy_ids_and_skips_unused_tails() -> Result<()> {
        let url = std::env::var("ORDER_ID_TEST_DATABASE_URL")?;
        let mut conn = lock(&url, 0).await?;
        assert!(lock(&url, 0).await.is_err());
        assert!(lock(&url, 128).await.is_err());
        sqlx::raw_sql(
            "CREATE TEMP TABLE orders(id bigint PRIMARY KEY);
            INSERT INTO orders VALUES (81), (72057594037927940), (9223372036854775806)",
        )
        .execute(&mut conn)
        .await?;
        let ddl = include_str!("../../../migrations/066_oms_order_ids.sql");
        sqlx::raw_sql(&ddl.replace("CREATE TABLE", "CREATE TEMP TABLE"))
            .execute(&mut conn)
            .await?;
        let zero = reserve(&mut conn, 0).await?;
        assert_eq!(zero.take(), Some(82));
        let one = reserve(&mut conn, 1).await?;
        assert_eq!(one.take(), Some((1 << BITS) + 5));
        let old = zero.through.load(Ordering::Relaxed);
        // A failed renewal leaves the already committed range usable.
        sqlx::query("ALTER TABLE oms_order_ids ADD CONSTRAINT pause CHECK (oms_id<>0) NOT VALID")
            .execute(&mut conn)
            .await?;
        assert!(extend(&mut conn, &zero, 0).await.is_err());
        assert_eq!(zero.take(), Some(83));
        assert_eq!(zero.through.load(Ordering::Relaxed), old);
        sqlx::query("ALTER TABLE oms_order_ids DROP CONSTRAINT pause")
            .execute(&mut conn)
            .await?;
        extend(&mut conn, &zero, 0).await?;
        assert_eq!(zero.through.load(Ordering::Relaxed), old + BLOCK);
        let restarted = reserve(&mut conn, 0).await?;
        assert_eq!(restarted.take(), Some(old + BLOCK + 1));
        assert!(extend(&mut conn, &zero, 0).await.is_err());
        assert_eq!(zero.through.load(Ordering::Relaxed), old + BLOCK);
        let last = reserve(&mut conn, 127).await?;
        assert_eq!(last.take(), Some(i64::MAX as u64));
        assert_eq!(last.take(), None);
        assert!(reserve(&mut conn, 127).await.is_err());
        conn.close().await?;
        Ok(())
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn compare_atomic_allocation() {
        use std::hint::black_box;
        const N: u64 = 5_000_000;
        let plain = AtomicU64::new(1);
        let ids = OrderIds::fixture();
        for _ in 0..5 {
            let start = std::time::Instant::now();
            for _ in 0..N {
                black_box(plain.fetch_add(1, Ordering::Relaxed));
            }
            let baseline = start.elapsed().as_nanos();
            let start = std::time::Instant::now();
            for _ in 0..N {
                black_box(ids.take().unwrap());
            }
            println!(
                "ns/id fetch_add={:.2} reserved={:.2}",
                baseline as f64 / N as f64,
                start.elapsed().as_nanos() as f64 / N as f64
            );
        }
    }
}
