// Same TOTP algorithm as account-service, with an independent key and operator namespace.
use anyhow::{Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use data_encoding::HEXLOWER;
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce},
    hmac,
    rand::{SecureRandom, SystemRandom},
};

pub fn token() -> Result<String> {
    Ok(HEXLOWER.encode(&random::<32>()?))
}
pub fn digest(value: &str) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, value.as_bytes())
        .as_ref()
        .to_vec()
}
pub fn hash(password: &str) -> Result<String> {
    let salt = SaltString::encode_b64(&random::<16>()?).map_err(|_| anyhow!("invalid salt"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| anyhow!("password hashing failed"))
}
pub fn verify(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}
fn cipher(key: &[u8]) -> Result<LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| anyhow!("invalid factor"))
}
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut raw = [0; N];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| anyhow!("entropy unavailable"))?;
    Ok(raw)
}
pub(super) fn seal(key: &[u8], name: &str, seed: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<12>()?;
    let mut buf = seed.to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(name.as_bytes()),
            &mut buf,
        )
        .map_err(|_| anyhow!("entropy unavailable"))?;
    Ok([nonce.as_slice(), &buf].concat())
}
pub(super) fn open(key: &[u8], name: &str, data: &[u8]) -> Result<Vec<u8>> {
    let (nonce, encrypted) = data.split_at_checked(12).ok_or(anyhow!("invalid factor"))?;
    let mut buf = encrypted.to_vec();
    cipher(key)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| anyhow!("invalid factor"))?,
            Aad::from(name.as_bytes()),
            &mut buf,
        )
        .map(|v| v.to_vec())
        .map_err(|_| anyhow!("invalid factor"))
}
pub fn matching_step(seed: &[u8], code: &str, step: i64, last: i64) -> Option<i64> {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, seed);
    (step - 1..=step + 1).rev().find(|&n| {
        if n <= last {
            return false;
        }
        let tag = hmac::sign(&key, &n.to_be_bytes());
        let bytes = tag.as_ref();
        let i = (bytes[19] & 15) as usize;
        let pin =
            (u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) & 0x7fff_ffff) % 1_000_000;
        format!("{pin:06}") == code
    })
}
