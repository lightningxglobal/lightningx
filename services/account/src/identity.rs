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

pub fn acceptable(value: &str, strong: bool) -> bool {
    (8..=128).contains(&value.len())
        && (!strong
            || (value.bytes().any(|c| c.is_ascii_uppercase())
                && value.bytes().any(|c| c.is_ascii_digit())
                && !matches!(
                    value.to_ascii_lowercase().as_str(),
                    "password"
                        | "password1"
                        | "password123"
                        | "passw0rd"
                        | "p@ssw0rd"
                        | "12345678"
                        | "123456789"
                        | "qwerty123"
                        | "qwerty1234"
                        | "letmein1"
                        | "welcome1"
                        | "admin123"
                        | "iloveyou1"
                        | "abc12345"
                        | "1q2w3e4r"
                )))
}

async fn bounded<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    static HASH: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = tokio::time::timeout(Duration::from_secs(2), HASH.acquire())
        .await
        .map_err(|_| Failure::Busy)?
        .map_err(|_| Failure::Busy)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| Failure::Busy)?
}

const COST: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

pub async fn hash(value: String) -> Result<String> {
    if !acceptable(
        &value,
        std::env::var("EXCHANGE_ENV").as_deref() == Ok("production"),
    ) {
        return Err(Failure::Input);
    }
    bounded(move || {
        let mut salt = [0; 16];
        SystemRandom::new()
            .fill(&mut salt)
            .map_err(|_| Failure::Busy)?;
        let mut out = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            COST,
            &salt,
            value.as_bytes(),
            &mut out,
        );
        Ok(format!(
            "pbkdf2-sha256:600000:{}:{}",
            HEXLOWER.encode(&salt),
            HEXLOWER.encode(&out)
        ))
    })
    .await
}

pub async fn verify(value: String, stored: String) -> Result<bool> {
    if value.len() > 128 {
        return Ok(false);
    }
    bounded(move || {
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
        let known = hash.is_some();
        let (salt, expected) = hash.unwrap_or_else(|| (vec![0; 16], vec![0; 32]));
        Ok(pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            COST,
            &salt,
            value.as_bytes(),
            &expected,
        )
        .is_ok()
            && known)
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
        assert!(!acceptable("Password123", true));
        assert!(!acceptable("onlylower1", true));
        assert!(!acceptable("OnlyLetters", true));
        assert!(!acceptable(&"Aa1".repeat(43), true));
        assert!(acceptable("ValueNotOnList9", true));
    }

    #[tokio::test]
    async fn password_tail_is_significant_after_bcrypt_limit() {
        let value = "A1b".repeat(32);
        let stored = hash(value.clone()).await.unwrap();
        assert!(verify(value.clone(), stored.clone()).await.unwrap());
        assert!(!verify(value + "x", stored).await.unwrap());
    }
}
