use super::metrics;
use super::state::{Failure, Result};
use data_encoding::HEXLOWER;
use ring::{
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use std::{num::NonZeroU32, time::Duration};

pub fn email(raw: &str) -> Result<String> {
    let raw = raw.trim_ascii();
    let (name, domain) = raw.split_once('@').ok_or(Failure::Input)?;
    let valid = raw.len() <= 254
        && (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_%+.-".contains(&c))
        && domain.split('.').all(|v| {
            (1..=63).contains(&v.len())
                && !v.starts_with('-')
                && !v.ends_with('-')
                && v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        && domain
            .rsplit_once('.')
            .is_some_and(|(_, t)| t.len() >= 2 && t.bytes().all(|c| c.is_ascii_alphabetic()));
    valid
        .then(|| raw.to_ascii_lowercase())
        .ok_or(Failure::Input)
}

pub fn phone(raw: &str) -> Result<String> {
    let value = raw.replace([' ', '-', '(', ')', '.'], "");
    let digits = value.strip_prefix('+').ok_or(Failure::Input)?;
    if raw.len() > 64
        || !(8..=15).contains(&digits.len())
        || digits.starts_with('0')
        || !digits.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(Failure::Input);
    }
    Ok(value)
}

pub fn login(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    if !(3..=64).contains(&name.len())
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._@-".contains(&c))
    {
        return Err(Failure::Input);
    }
    Ok(name)
}

// Match the entire normalized stem, never a substring of a longer passphrase.
fn common_password(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let stem = lower.trim_matches(|c: char| c.is_ascii_digit() || c.is_ascii_punctuation() || c == ' ');
    let normalized = stem.replace('@', "a").replace('0', "o").replace('$', "s");
    matches!(normalized.as_str(), "password" | "passwd" | "passcode" | "changeme" |
        "qwerty" | "qwertyuiop" | "qweasd" | "asdfgh" | "zxcvbn" | "qazwsx" | "qwe" |
        "abc" | "abc123xyz" | "admin" | "administrator" | "letmein" | "welcome" | "iloveyou" |
        "monkey" | "dragon" | "master" | "sunshine" | "football" | "baseball" | "superman" |
        "princess" | "trustno" | "default" | "secret" | "login" | "test" | "guest" | "root" |
        "bitcoin" | "ethereum" | "binance" | "lightningx" | "lightning" | "exchange")
}

pub fn acceptable(value: &str) -> bool {
    value.len() <= 128 && value.chars().count() >= 8
        && value.bytes().any(|c| c.is_ascii_uppercase())
        && value.bytes().any(|c| c.is_ascii_lowercase())
        && value.bytes().any(|c| c.is_ascii_digit())
        && value.bytes().any(|c| c.is_ascii_punctuation())
        && !common_password(value)
}

async fn bounded<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    static HASH: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    let policy = crate::hashing::policy();
    let gate = HASH.get_or_init(|| tokio::sync::Semaphore::new(policy.slots));
    use std::sync::atomic::Ordering::Relaxed;
    let start=std::time::Instant::now();
    let permit = tokio::time::timeout(Duration::from_millis(policy.wait_ms), gate.acquire())
        .await
        .map_err(|_| {metrics::HASH_BUSY.fetch_add(1,Relaxed);Failure::Busy})?
        .map_err(|_| Failure::Busy)?;
    metrics::HASH_WAIT_US.fetch_add(start.elapsed().as_micros() as u64,Relaxed);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let start=std::time::Instant::now();
        let result=work();
        metrics::HASH_RUN_US.fetch_add(start.elapsed().as_micros() as u64,Relaxed);
        metrics::HASH_COUNT.fetch_add(1,Relaxed);
        result
    })
    .await
    .map_err(|_| Failure::Busy)?
}

const COST: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

pub async fn hash(value: String) -> Result<String> {
    if !acceptable(&value) {
        return Err(Failure::Input);
    }
    derive(value).await
}

// Legacy passwords may predate the current policy.
pub async fn derive(value: String) -> Result<String> {
    bounded(move || {
        let mut salt = [0; 16];
        SystemRandom::new()
            .fill(&mut salt)
            .map_err(|_| Failure::Busy)?;
        use argon2::{PasswordHasher, password_hash::SaltString};
        let salt = SaltString::encode_b64(&salt).map_err(|_| Failure::Internal)?;
        crate::hashing::hasher().hash_password(value.as_bytes(), &salt)
            .map(|v| v.to_string()).map_err(|_| Failure::Internal)
    })
    .await
}

pub async fn verify(value: String, stored: String) -> Result<bool> {
    if value.len() > 128 {
        return Ok(false);
    }
    bounded(move || {
        if stored.starts_with("$argon2id$") {
            use argon2::{Argon2, PasswordHash, PasswordVerifier};
            let hash = PasswordHash::new(&stored).map_err(|_| Failure::Internal)?;
            return Ok(Argon2::default().verify_password(value.as_bytes(), &hash).is_ok());
        }
        if stored.starts_with("$2") {
            return Ok(bcrypt::verify(value, &stored).unwrap_or(false));
        }
        let hash = stored
            .strip_prefix("pbkdf2-sha256:600000:")
            .and_then(|x| x.split_once(':'))
            .and_then(|(s, h)| {
                Some((
                    HEXLOWER.decode(s.as_bytes()).ok()?,
                    HEXLOWER.decode(h.as_bytes()).ok()?,
                ))
            })
            .filter(|(s, h)| s.len() == 16 && h.len() == 32);
        let Some((salt, expected)) = hash else {
            let mut dummy = [0; 32];
            crate::hashing::hasher().hash_password_into(value.as_bytes(), &[0; 16], &mut dummy)
                .map_err(|_| Failure::Internal)?;
            return Ok(false);
        };
        Ok(pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            COST,
            &salt,
            value.as_bytes(),
            &expected,
        )
        .is_ok())
    })
    .await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contacts_and_usernames_follow_account_rules() {
        assert_eq!(
            email("  Alice+foo@Example.ORG ").unwrap(),
            "alice+foo@example.org"
        );
        for bad in [
            "u@a",
            "a..b@foo.io",
            "x@.a.org",
            "x@a.1a",
            "x@-a.org",
            "K@a.io",
        ] {
            assert!(email(bad).is_err(), "{bad}");
        }
        assert_eq!(phone("+1 (212) 555-0123").unwrap(), "+12125550123");
        assert!(phone("12125550123").is_err());
        assert!(phone("+0123456789").is_err());
        assert_eq!(login(" ALIce-01 ").unwrap(), "alice-01");
        assert!(login("a/1").is_err());
    }

    #[test]
    fn password_rules_reject_common_secrets_and_length_overflow() {
        assert!(!acceptable("Password123"));
        assert!(!acceptable("onlylower1"));
        assert!(!acceptable("OnlyLetters"));
        assert!(!acceptable(&"Aa1".repeat(43)));
        for weak in ["12345678", "NoSymbol12", "NoDigits!", "lowercase1!", "UPPERCASE1!", "Aa1!中", "Aa1     "] {
            assert!(!acceptable(weak), "{weak}");
        }
        assert!(acceptable("Abcdef1!"));
        for weak in ["Password123!", "P@ssw0rd!", "Qwerty1!", "LightningX2026!", "Welcome#2025"] {
            assert!(!acceptable(weak));
        }
    }

    #[tokio::test]
    async fn password_tail_is_significant_after_bcrypt_limit() {
        let value = "A1b!".repeat(25);
        let stored = hash(value.clone()).await.unwrap();
        assert!(stored.starts_with("$argon2id$"));
        assert!(verify(value.clone(), stored.clone()).await.unwrap());
        assert!(!verify(value + "x", stored).await.unwrap());
    }
}
