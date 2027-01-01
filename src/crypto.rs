use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce, aead::Aead};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the system gives random bytes");
    b
}

pub fn b64(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}
pub fn unb64(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).ok()
}
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 256 random bits with a readable prefix. Only the hash is stored.
pub fn token(prefix: &str) -> String {
    format!("{prefix}_{}", b64(&random::<32>()))
}

pub fn sha(s: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(s.as_ref()))
}

pub fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any length works");
    m.update(data);
    m.finalize().into_bytes().into()
}

pub fn derive(secret: &[u8], what: &str) -> [u8; 32] {
    hmac(secret, what.as_bytes())
}
pub fn derive_hex(secret: &[u8], what: &str) -> String {
    hex(&derive(secret, what))
}

pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

pub fn seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let nonce = random::<24>();
    let c = XChaCha20Poly1305::new(&Key::from(*key));
    let mut out = nonce.to_vec();
    out.extend(c.encrypt(&XNonce::from(nonce), plain).expect("memory is enough"));
    out
}

pub fn open(key: &[u8; 32], sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, body) = sealed.split_at_checked(24)?;
    let nonce: [u8; 24] = nonce.try_into().ok()?;
    XChaCha20Poly1305::new(&Key::from(*key)).decrypt(&XNonce::from(nonce), body).ok()
}

pub async fn hash_password(p: String) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || {
        argon2::Argon2::default()
            .hash_password(p.as_bytes())
            .map(|h: argon2::password_hash::phc::PasswordHash| h.to_string())
            .map_err(|e| anyhow::anyhow!("cannot hash the password: {e}"))
    })
    .await?
}

/// A hash of PocketBase or Supabase, kept until its person signs in.
pub fn is_bcrypt(hash: &str) -> bool {
    hash.len() == 60 && ["$2a$", "$2b$", "$2y$"].iter().any(|p| hash.starts_with(p))
}

/// Takes the same time for an unknown person, so an address cannot be guessed by the clock.
pub async fn check_password(p: String, hash: Option<String>) -> bool {
    // A hash of another system takes its own time, so every "no" waits until the same moment.
    let answer = tokio::time::Instant::now() + std::time::Duration::from_millis(400);
    const NOBODY: &str =
        "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$G7Qn2nCvXlZ1c7o6Jt0v1fQ5yq5o6sQ0b6c3JkQmZ2E";
    let ok = tokio::task::spawn_blocking(move || {
        let known = hash.is_some();
        let hash = hash.unwrap_or_else(|| NOBODY.into());
        let ok = if is_bcrypt(&hash) {
            bcrypt::verify(p.as_bytes(), &hash).unwrap_or(false)
        } else {
            PasswordHash::new(&hash).is_ok_and(|h| argon2::Argon2::default().verify_password(p.as_bytes(), &h).is_ok())
        };
        ok && known
    })
    .await
    .unwrap_or(false);
    if !ok {
        tokio::time::sleep_until(answer).await;
    }
    ok
}

/// RFC 6238, 6 digits, 30 seconds. Gives the time step that matched, so a code works once.
pub fn totp(secret: &[u8], code: &str, now_ms: i64) -> Option<i64> {
    let step = now_ms / 30_000;
    (step - 1..=step + 1).find(|s| same(totp_at(secret, *s).as_bytes(), code.as_bytes()))
}

pub fn totp_at(secret: &[u8], step: i64) -> String {
    use sha1::Sha1;
    let mut m = <Hmac<Sha1> as KeyInit>::new_from_slice(secret).expect("any length works");
    m.update(&step.to_be_bytes());
    let h = m.finalize().into_bytes();
    let at = (h[19] & 15) as usize;
    let n = u32::from_be_bytes([h[at] & 0x7f, h[at + 1], h[at + 2], h[at + 3]]);
    format!("{:06}", n % 1_000_000)
}

pub fn base32(b: &[u8]) -> String {
    const ABC: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits: String = b.iter().map(|x| format!("{x:08b}")).collect();
    bits.as_bytes()
        .chunks(5)
        .map(|c| {
            let s = format!("{:0<5}", std::str::from_utf8(c).expect("digits"));
            ABC[usize::from_str_radix(&s, 2).expect("binary")] as char
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totp_matches_the_rfc() {
        let key = b"12345678901234567890";
        assert_eq!(totp_at(key, 1), "287082");
        assert_eq!(totp_at(key, 1_111_111_109 / 30), "081804");
        assert_eq!(totp(key, "287082", 59_000), Some(1));
        assert_eq!(totp(key, "287082", 300_000), None);
    }

    #[test]
    fn a_sealed_text_opens_only_whole_and_with_its_key() {
        let key = random();
        let mut s = seal(&key, b"hello");
        assert_eq!(open(&key, &s).unwrap(), b"hello");
        assert!(open(&random(), &s).is_none());
        s[30] ^= 1;
        assert!(open(&key, &s).is_none());
        assert!(open(&key, b"short").is_none());
    }

    #[test]
    fn base32_matches_the_rfc() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
    }
}
