//! Profile, KYC and password operations on the `users` table. Shared by the
//! OMS REST handlers and the account service so the two cannot drift.

use crate::user::models::User;
use sqlx::PgPool;

pub async fn get_profile(pool: &PgPool, user_id: i64) -> Result<Option<User>, sqlx::Error> {
    sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
}

pub async fn update_profile(
    pool: &PgPool,
    user_id: i64,
    full_name: Option<&str>,
) -> Result<Option<User>, sqlx::Error> {
    sqlx::query_as::<_, User>(
        "UPDATE users SET full_name = COALESCE($1, full_name), updated_at = NOW()
         WHERE id = $2 RETURNING *",
    )
    .bind(full_name)
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

#[derive(Debug)]
pub enum KycError {
    NameRequired,
    AlreadySubmitted,
    Db(sqlx::Error),
}

impl KycError {
    /// HTTP status and error text of the REST contract.
    pub fn status_and_message(&self) -> (u16, String) {
        match self {
            Self::NameRequired => (400, "full_name required".to_string()),
            Self::AlreadySubmitted => (400, "KYC already submitted or user not found".to_string()),
            Self::Db(e) => (500, e.to_string()),
        }
    }
}

// TODO(compliance): real KYC/AML integration (vendor + jurisdiction +
// address screening) is deferred — this only flags kyc_status.
// See docs/plans/deferred-todos.md §1. Not needed at the current stage.
pub async fn submit_kyc(pool: &PgPool, user_id: i64, full_name: &str) -> Result<User, KycError> {
    if full_name.trim().is_empty() {
        return Err(KycError::NameRequired);
    }
    sqlx::query_as::<_, User>(
        "UPDATE users SET full_name = $1, kyc_status = 'PENDING', updated_at = NOW()
         WHERE id = $2 AND kyc_status = 'NONE' RETURNING *",
    )
    .bind(full_name.trim())
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(KycError::Db)?
    .ok_or(KycError::AlreadySubmitted)
}

#[derive(Debug)]
pub enum PasswordError {
    TooShort,
    UserNotFound,
    WrongCurrent,
    /// Hashing the new password failed.
    Hash(String),
    Db(sqlx::Error),
}

impl PasswordError {
    /// HTTP status and error text of the REST contract.
    pub fn status_and_message(&self) -> (u16, String) {
        match self {
            Self::TooShort => (
                400,
                "new_password must be at least 8 characters".to_string(),
            ),
            Self::UserNotFound => (404, "User not found".to_string()),
            Self::WrongCurrent => (401, "Current password is incorrect".to_string()),
            Self::Hash(e) => (500, e.clone()),
            Self::Db(e) => (500, e.to_string()),
        }
    }
}

pub async fn change_password(
    pool: &PgPool,
    user_id: i64,
    current: &str,
    new: &str,
) -> Result<(), PasswordError> {
    if new.len() < 8 {
        return Err(PasswordError::TooShort);
    }
    let user = get_profile(pool, user_id)
        .await
        .map_err(PasswordError::Db)?
        .ok_or(PasswordError::UserNotFound)?;
    // A verify error (malformed stored hash) is treated like a mismatch.
    match bcrypt::verify(current, &user.password_hash) {
        Ok(true) => {}
        _ => return Err(PasswordError::WrongCurrent),
    }
    let new_hash =
        bcrypt::hash(new, bcrypt::DEFAULT_COST).map_err(|e| PasswordError::Hash(e.to_string()))?;
    sqlx::query("UPDATE users SET password_hash = $1, updated_at = NOW() WHERE id = $2")
        .bind(&new_hash)
        .bind(user_id)
        .execute(pool)
        .await
        .map_err(PasswordError::Db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pool that fails on first use, to prove a code path does no IO.
    fn unreachable_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://nobody:nobody@127.0.0.1:1/none")
            .expect("lazy pool")
    }

    #[test]
    fn error_mapping_matches_the_rest_contract() {
        let m = |s: u16, t: &str| (s, t.to_string());
        assert_eq!(
            KycError::NameRequired.status_and_message(),
            m(400, "full_name required")
        );
        assert_eq!(
            KycError::AlreadySubmitted.status_and_message(),
            m(400, "KYC already submitted or user not found")
        );
        assert_eq!(
            PasswordError::TooShort.status_and_message(),
            m(400, "new_password must be at least 8 characters")
        );
        assert_eq!(
            PasswordError::UserNotFound.status_and_message(),
            m(404, "User not found")
        );
        assert_eq!(
            PasswordError::WrongCurrent.status_and_message(),
            m(401, "Current password is incorrect")
        );
        assert_eq!(
            PasswordError::Hash("boom".into()).status_and_message(),
            m(500, "boom")
        );
        assert_eq!(
            KycError::Db(sqlx::Error::RowNotFound)
                .status_and_message()
                .0,
            500
        );
        assert_eq!(
            PasswordError::Db(sqlx::Error::RowNotFound)
                .status_and_message()
                .0,
            500
        );
    }

    #[tokio::test]
    async fn kyc_rejects_blank_name_without_touching_db() {
        let r = submit_kyc(&unreachable_pool(), 1, "   ").await;
        assert!(matches!(r, Err(KycError::NameRequired)));
    }

    #[tokio::test]
    async fn password_too_short_is_checked_first() {
        let r = change_password(&unreachable_pool(), 1, "whatever", "1234567").await;
        assert!(matches!(r, Err(PasswordError::TooShort)));
        // Long enough: the next step is the user lookup, which needs the DB.
        let r = change_password(&unreachable_pool(), 1, "whatever", "12345678").await;
        assert!(matches!(r, Err(PasswordError::Db(_))));
    }
}
