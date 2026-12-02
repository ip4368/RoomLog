//! Time-based one-time passwords (RFC 4226 HOTP / RFC 6238 TOTP, SHA-1 as
//! every authenticator app expects), base32 secrets, and recovery codes.
//! Verified against the RFC test vectors in the tests below.

use sha1::{Digest as Sha1Digest, Sha1};
use sha2::{Digest, Sha256};

/// HMAC-SHA1 (RFC 2104) over the `sha1` crate. The `hmac` crate in this
/// workspace targets a newer `digest` than `sha1` 0.10, so the (standard,
/// test-vector-covered) construction is spelled out here.
fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        key_block[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let inner: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).chain(msg.iter().copied()).collect();
    let inner_hash = Sha1::digest(&inner);
    let outer: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).chain(inner_hash.iter().copied()).collect();
    Sha1::digest(&outer).into()
}

const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in data {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for c in s.chars() {
        if c == '=' || c.is_whitespace() || c == '-' {
            continue;
        }
        let v = B32.iter().position(|&x| x == c.to_ascii_uppercase() as u8)? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// A fresh 160-bit secret as base32 (the usual authenticator size).
pub fn generate_secret() -> String {
    let mut bytes = [0u8; 20];
    rand::Rng::fill(&mut rand::thread_rng(), &mut bytes);
    base32_encode(&bytes)
}

pub fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    let hash = hmac_sha1(secret, &counter.to_be_bytes());
    let offset = (hash[19] & 0x0f) as usize;
    let binary = (u32::from(hash[offset] & 0x7f) << 24)
        | (u32::from(hash[offset + 1]) << 16)
        | (u32::from(hash[offset + 2]) << 8)
        | u32::from(hash[offset + 3]);
    let modulus = 10u32.pow(digits);
    format!("{:0>width$}", binary % modulus, width = digits as usize)
}

pub fn totp(secret: &[u8], unix_secs: i64) -> String {
    hotp(secret, (unix_secs.max(0) / 30) as u64, 6)
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Accepts the current 30-second code and its neighbours (clock drift).
pub fn verify(secret_b32: &str, code: &str, unix_secs: i64) -> bool {
    let code = code.trim();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(secret) = base32_decode(secret_b32) else { return false };
    (-1i64..=1).any(|step| same(&totp(&secret, unix_secs + step * 30), code))
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `otpauth://` URL for authenticator apps (shown as text; no QR library —
/// every app also accepts typing the secret itself).
pub fn otpauth_url(issuer: &str, account: &str, secret_b32: &str) -> String {
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&period=30&digits=6",
        percent_encode(issuer),
        percent_encode(account),
        secret_b32,
        percent_encode(issuer)
    )
}

/// One recovery code, e.g. `K7QX-4M2P`. Shown once; only its hash is stored.
pub fn generate_recovery_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let pick = |rng: &mut rand::rngs::ThreadRng| ALPHABET[rand::Rng::gen_range(rng, 0..ALPHABET.len())] as char;
    let a: String = (0..4).map(|_| pick(&mut rng)).collect();
    let b: String = (0..4).map(|_| pick(&mut rng)).collect();
    format!("{a}-{b}")
}

pub fn recovery_hash(code: &str) -> String {
    let norm: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(char::to_uppercase).collect();
    let digest = Sha256::digest(norm.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4226_hotp_vectors() {
        let secret = b"12345678901234567890";
        let expected = ["755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583", "399871", "520489"];
        for (counter, want) in expected.iter().enumerate() {
            assert_eq!(&hotp(secret, counter as u64, 6), want, "counter {counter}");
        }
    }

    #[test]
    fn rfc6238_totp_vectors() {
        // RFC 6238 SHA-1 vectors are 8-digit; ours are the low 6 digits.
        let secret = b"12345678901234567890";
        assert_eq!(totp(secret, 59), "287082");
        assert_eq!(totp(secret, 1_111_111_109), "081804");
        assert_eq!(totp(secret, 1_234_567_890), "005924");
        assert_eq!(totp(secret, 2_000_000_000), "279037");
    }

    #[test]
    fn base32_round_trip_and_verify_window() {
        let secret = generate_secret();
        let bytes = base32_decode(&secret).unwrap();
        assert_eq!(bytes.len(), 20);
        assert_eq!(base32_encode(&bytes), secret);
        let raw = base32_decode(&secret).unwrap();
        let now = 1_700_000_040; // on a step boundary
        assert!(verify(&secret, &totp(&raw, now), now));
        assert!(verify(&secret, &totp(&raw, now - 30), now), "previous step accepted");
        assert!(verify(&secret, &totp(&raw, now + 30), now), "next step accepted");
        assert!(!verify(&secret, &totp(&raw, now + 120), now), "far step rejected");
        assert!(!verify(&secret, "abcdef", now));
        assert!(!verify(&secret, "12345", now));
        // Spaces/grouping in a typed secret don't matter.
        assert_eq!(base32_decode("jbsw y3dp-ehpk3pxp"), base32_decode("JBSWY3DPEHPK3PXP"));
    }

    #[test]
    fn recovery_codes_hash_normalised() {
        let code = generate_recovery_code();
        assert_eq!(recovery_hash(&code), recovery_hash(&code.to_lowercase().replace('-', " ")));
        assert_ne!(recovery_hash(&code), recovery_hash("AAAA-AAAA"));
    }
}
