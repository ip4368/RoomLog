//! Two-factor sign-in with an authenticator app (TOTP, RFC 6238), and
//! recovery codes for when the phone is lost (docs/gdpr-plan.md, C5).
//!
//! `users.totp_secret` is empty (off), `pending:<base32>` (being set up, not
//! yet confirmed with a code) or `<base32>` (on). `totp_recovery` holds the
//! SHA-256 hashes of the unused recovery codes, comma-separated (the codes are
//! random, so a fast hash is enough). `totp_last_step` stops a code being used
//! twice.

use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use rusqlite::{Connection, params};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::engine::Id;

const STEP_SECS: i64 = 30;
const DIGITS: u32 = 6;
const RECOVERY_CODES: usize = 10;
const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0);
    for &b in bytes {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn unbase32(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0);
    for c in s.chars().filter(|c| !c.is_whitespace() && *c != '=') {
        let v = ALPHABET.iter().position(|&a| a as char == c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            out.push((buf >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    Some(out)
}

/// The code for a time step (HOTP, RFC 4226).
fn code_at(secret: &[u8], step: i64) -> u32 {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(&step.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let offset = (h[h.len() - 1] & 0x0f) as usize;
    let bin = u32::from_be_bytes([h[offset] & 0x7f, h[offset + 1], h[offset + 2], h[offset + 3]]);
    bin % 10u32.pow(DIGITS)
}

/// The time step a 6-digit code matches, allowing one step either side for
/// clocks that are slightly out.
fn matching_step(secret_b32: &str, code: &str, now_secs: i64) -> Option<i64> {
    let secret = unbase32(secret_b32)?;
    let code: u32 = code.trim().replace(' ', "").parse().ok()?;
    let now = now_secs / STEP_SECS;
    (now - 1..=now + 1).find(|&s| code_at(&secret, s) == code)
}

pub fn new_secret() -> String {
    let bytes: [u8; 20] = rand::thread_rng().r#gen();
    base32(&bytes)
}

/// For authenticator apps: `otpauth://totp/...`.
pub fn uri(issuer: &str, account: &str, secret: &str) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect::<String>()
    };
    format!("otpauth://totp/{}:{}?secret={secret}&issuer={}&digits=6&period=30", enc(issuer), enc(account), enc(issuer))
}

/// The URI as a QR code, an SVG image.
pub fn qr_svg(data: &str) -> String {
    match qrcode::QrCode::new(data.as_bytes()) {
        Ok(code) => code.render::<qrcode::render::svg::Color>().min_dimensions(200, 200).build(),
        Err(_) => String::new(),
    }
}

fn hash_code(code: &str) -> String {
    let normal: String = code.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_uppercase();
    Sha256::digest(normal.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// New recovery codes ("ABCD-EFGH"), saved as hashes. Returns the codes.
pub fn new_recovery_codes(conn: &Connection, user_id: Id) -> rusqlite::Result<Vec<String>> {
    let mut rng = rand::thread_rng();
    let codes: Vec<String> = (0..RECOVERY_CODES)
        .map(|_| {
            let s: String = (0..8).map(|_| ALPHABET[rng.gen_range(0..32)] as char).collect();
            format!("{}-{}", &s[..4], &s[4..])
        })
        .collect();
    let hashes: Vec<String> = codes.iter().map(|c| hash_code(c)).collect();
    conn.execute("UPDATE users SET totp_recovery = ?1 WHERE id = ?2", params![hashes.join(","), user_id])?;
    Ok(codes)
}

/// Is two-factor sign-in on for this account?
pub fn is_on(conn: &Connection, user_id: Id) -> rusqlite::Result<bool> {
    let s: String = conn.query_row("SELECT totp_secret FROM users WHERE id = ?1", [user_id], |r| r.get(0))?;
    Ok(!s.is_empty() && !s.starts_with("pending:"))
}

/// Checks a code from the app, or a recovery code (which is then used up).
/// `pending`: check against a secret still being set up.
pub fn check(conn: &Connection, user_id: Id, code: &str, pending: bool) -> rusqlite::Result<Check> {
    let (secret, recovery, last): (String, String, i64) =
        conn.query_row("SELECT totp_secret, totp_recovery, totp_last_step FROM users WHERE id = ?1", [user_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let secret = match (secret.strip_prefix("pending:"), pending) {
        (Some(s), true) => s.to_string(),
        (None, false) if !secret.is_empty() => secret,
        _ => return Ok(Check::Wrong),
    };
    let now = chrono::Utc::now().timestamp();
    if let Some(step) = matching_step(&secret, code, now) {
        if step <= last {
            return Ok(Check::Reused);
        }
        conn.execute("UPDATE users SET totp_last_step = ?1 WHERE id = ?2", params![step, user_id])?;
        return Ok(Check::Ok);
    }
    if !pending {
        let h = hash_code(code);
        let mut left: Vec<&str> = recovery.split(',').filter(|c| !c.is_empty()).collect();
        if let Some(i) = left.iter().position(|c| *c == h) {
            left.remove(i);
            conn.execute("UPDATE users SET totp_recovery = ?1 WHERE id = ?2", params![left.join(","), user_id])?;
            return Ok(Check::Recovery { left: left.len() });
        }
    }
    Ok(Check::Wrong)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    Ok,
    /// A recovery code, now used up; `left` remain.
    Recovery {
        left: usize,
    },
    /// Already used for a sign-in.
    Reused,
    Wrong,
}

/// Turns two-factor sign-in off for an account (by its owner, an admin, or
/// the `reset-password` command).
pub fn turn_off(conn: &Connection, user_id: Id) -> rusqlite::Result<()> {
    conn.execute("UPDATE users SET totp_secret = '', totp_recovery = '', totp_last_step = 0 WHERE id = ?1", [user_id])?;
    Ok(())
}

/// The code an app shows now (tests).
#[cfg(test)]
pub fn current_code(secret_b32: &str, offset_steps: i64) -> String {
    let step = chrono::Utc::now().timestamp() / STEP_SECS + offset_steps;
    format!("{:06}", code_at(&unbase32(secret_b32).unwrap(), step))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_6238_test_vectors() {
        // RFC 6238 Appendix B, SHA-1, secret "12345678901234567890", 8 digits there; 6 here.
        let secret = b"12345678901234567890";
        for (t, expect) in [(59, 94287082u32), (1111111109, 7081804), (1111111111, 14050471), (1234567890, 89005924)] {
            assert_eq!(code_at(secret, t / 30), expect % 1_000_000, "t={t}");
        }
        let b32 = base32(secret);
        assert_eq!(b32, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(unbase32(&b32).unwrap(), secret);
        assert_eq!(matching_step(&b32, "287082", 59), Some(1));
        assert_eq!(matching_step(&b32, "287082", 59 + 30), Some(1), "one step late is fine");
        assert_eq!(matching_step(&b32, "287082", 59 + 90), None, "three is not");
    }

    #[test]
    fn otpauth_uri() {
        assert_eq!(
            uri("St Mary's", "olive", "ABC"),
            "otpauth://totp/St%20Mary%27s:olive?secret=ABC&issuer=St%20Mary%27s&digits=6&period=30"
        );
        assert!(qr_svg("otpauth://totp/x").starts_with("<?xml"));
    }
}
