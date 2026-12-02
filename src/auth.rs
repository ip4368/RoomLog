//! Staff accounts, roles and login sessions.
//!
//! Every staff member has their own login. What they can change depends on
//! their roles; organiser contacts and private notes are only shown to the
//! team that manages them (see the redaction in `api`/`bookings`).

use std::sync::LazyLock;

use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{Duration, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, clean, now, random_token, required};
use crate::db::{fmt_dt, parse_dt};
use crate::engine::Id;
use crate::limits;
use crate::tenancy::Church;

const SESSION_COOKIE: &str = "roomlog_session";
const SESSION_DAYS: i64 = 30;
/// A session unused for this long ends early, however young it is.
const SESSION_IDLE_DAYS: i64 = 7;
const MIN_PASSWORD: usize = 8;

/// Whether session cookies get the `Secure` flag. `Auto` (the default)
/// decides per request: secure when the request arrived over HTTPS
/// (`X-Forwarded-Proto` from the TLS proxy, or a localhost host browsers
/// treat as trustworthy). A blanket default-on breaks plain-HTTP cluster
/// and LAN deployments, where clients never send the cookie back;
/// blanket-off would weaken real HTTPS deployments. `COOKIE_SECURE`
/// forces either way (`1/true/yes`, `0/false/no`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieSecure {
    Auto,
    Always,
    Never,
}

pub fn cookie_secure_mode(v: Option<&str>, tls_present: bool) -> CookieSecure {
    match v.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "false" | "no" | "never") => CookieSecure::Never,
        Some("1" | "true" | "yes" | "always") => CookieSecure::Always,
        _ if tls_present => CookieSecure::Always,
        _ => CookieSecure::Auto,
    }
}

pub fn cookie_secure_from_env() -> CookieSecure {
    let tls = crate::tls::tls_files_from_env().ok().flatten().is_some();
    cookie_secure_mode(std::env::var("COOKIE_SECURE").ok().as_deref(), tls)
}

/// The `Secure` decision for one response. In `Auto`, a client claiming
/// `X-Forwarded-Proto: https` to a plain-HTTP listener only hurts itself
/// (its cookie stops coming back); real proxies overwrite the header.
pub fn effective_cookie_secure(mode: CookieSecure, headers: &HeaderMap) -> bool {
    match mode {
        CookieSecure::Always => true,
        CookieSecure::Never => false,
        CookieSecure::Auto => {
            let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or("");
            if proto.split(',').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("https")) {
                return true;
            }
            let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
            let host = host.rsplit_once(':').map_or(host, |(h, _)| h).trim_matches(['[', ']']);
            matches!(host, "localhost" | "127.0.0.1" | "::1")
        }
    }
}

/// Sessions are stored hashed (SHA-256 hex), so a leaked database file does
/// not hand out live logins. The cookie carries the only copy of the secret.
fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// How long a step-up confirmation (password re-entry, plus TOTP when
/// enrolled) authorises sensitive actions: whole-DB export, staff-account
/// changes. A fresh MFA login counts as stepped up.
pub const STEP_UP_MINUTES: i64 = 10;
const MFA_CHALLENGE_MINUTES: i64 = 5;

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Creates a session and returns the cookie token (only its hash is stored).
fn create_session(conn: &Connection, user_id: Id, stepped_up: bool) -> Result<String, ApiError> {
    let token = random_token(48);
    let at = now(conn);
    conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [fmt_dt(at)])?;
    conn.execute(
        "INSERT INTO sessions(token, user_id, expires_at, created_at, last_seen_at, step_up_at) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![
            hash_token(&token),
            user_id,
            fmt_dt(at + Duration::days(SESSION_DAYS)),
            fmt_dt(at),
            if stepped_up { fmt_dt(at) } else { String::new() }
        ],
    )?;
    Ok(token)
}

/// Whether the current session confirmed "it's still me" recently.
pub fn check_step_up(conn: &Connection, headers: &HeaderMap) -> Result<(), ApiError> {
    let token = cookie_value(headers, SESSION_COOKIE).ok_or_else(ApiError::unauthorized)?;
    let step_up_at: Option<String> = conn
        .query_row("SELECT step_up_at FROM sessions WHERE token = ?1", [hash_token(&token)], |r| r.get(0))
        .optional()?;
    let fresh = step_up_at
        .as_deref()
        .and_then(parse_dt)
        .is_some_and(|t| now(conn) - t <= Duration::minutes(STEP_UP_MINUTES) && now(conn) >= t);
    if fresh {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "Step-up required: confirm it's you (Settings → Your account → Confirm it's you), then try again",
        ))
    }
}

/// Verifies a TOTP code for a user. When `allow_recovery`, an unused
/// recovery code also passes and is then spent.
fn verify_second_factor(conn: &Connection, user_id: Id, code: &str, allow_recovery: bool) -> Result<bool, ApiError> {
    let secret: Option<String> =
        conn.query_row("SELECT totp_secret FROM users WHERE id = ?1 AND totp_enabled = 1", [user_id], |r| r.get(0)).optional()?;
    if let Some(secret) = &secret
        && crate::totp::verify(secret, code, unix_now())
    {
        return Ok(true);
    }
    if allow_recovery && secret.is_some() {
        let n = conn.execute(
            "UPDATE recovery_codes SET used_at = ?1 WHERE user_id = ?2 AND code_hash = ?3 AND used_at IS NULL",
            params![fmt_dt(now(conn)), user_id, crate::totp::recovery_hash(code)],
        )?;
        if n > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Manage staff accounts and settings. Implies every other role.
    Admin,
    /// Church office: approve and manage room bookings.
    Bookings,
    /// AV leads: equipment, stock and equipment loans.
    Av,
}

impl Role {
    const ALL: [Role; 3] = [Role::Admin, Role::Bookings, Role::Av];

    fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Bookings => "bookings",
            Role::Av => "av",
        }
    }

    fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// Completes "Your account can't …".
    fn ability(self) -> &'static str {
        match self {
            Role::Admin => "manage staff accounts or settings",
            Role::Bookings => "manage room bookings",
            Role::Av => "manage AV equipment or loans",
        }
    }
}

fn roles_to_db(roles: &[Role]) -> String {
    Role::ALL.iter().filter(|r| roles.contains(r)).map(|r| r.as_str()).collect::<Vec<_>>().join(",")
}

fn roles_from_db(s: &str) -> Vec<Role> {
    s.split(',').filter_map(|r| Role::parse(r.trim())).collect()
}

/// Can an account with these roles (as stored) do `role`'s work?
pub(crate) fn roles_allow(roles: &str, role: Role) -> bool {
    let roles = roles_from_db(roles);
    roles.contains(&Role::Admin) || roles.contains(&role)
}

/// The logged-in staff member. Use as an extractor to require a login.
#[derive(Clone, Debug, Serialize)]
pub struct Staff {
    pub id: Id,
    pub username: String,
    pub display_name: String,
    pub roles: Vec<Role>,
}

impl Staff {
    pub fn has(&self, role: Role) -> bool {
        self.roles.contains(&Role::Admin) || self.roles.contains(&role)
    }

    pub fn require(&self, role: Role) -> Result<(), ApiError> {
        if self.has(role) {
            Ok(())
        } else {
            Err(ApiError::forbidden(format!("Your account can't {}", role.ability())))
        }
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

impl FromRequestParts<AppState> for Staff {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = cookie_value(&parts.headers, SESSION_COOKIE).ok_or_else(ApiError::unauthorized)?;
        let hashed = hash_token(&token);
        let church = Church::from_request_parts(parts, state).await?;
        let conn = church.conn();
        let at = now(&conn);
        let found = conn
            .query_row(
                "SELECT u.id, u.username, u.display_name, u.roles, s.last_seen_at \
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND s.expires_at > ?2 AND u.active = 1",
                params![hashed, fmt_dt(at)],
                |r| {
                    Ok((
                        Staff {
                            id: r.get(0)?,
                            username: r.get(1)?,
                            display_name: r.get(2)?,
                            roles: roles_from_db(&r.get::<_, String>(3)?),
                        },
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let (staff, last_seen) = found.ok_or_else(ApiError::unauthorized)?;
        // Idle timeout: a stolen-but-unused cookie dies within the week.
        // `last_seen` refreshes at most hourly so reads stay reads.
        match parse_dt(&last_seen) {
            Some(seen) if at - seen > Duration::days(SESSION_IDLE_DAYS) => {
                conn.execute("DELETE FROM sessions WHERE token = ?1", [&hashed])?;
                Err(ApiError::unauthorized_msg("Please log in again (session timed out)"))
            }
            Some(seen) if at - seen < Duration::hours(1) => Ok(staff),
            _ => {
                conn.execute("UPDATE sessions SET last_seen_at = ?1 WHERE token = ?2", params![fmt_dt(at), hashed])?;
                Ok(staff)
            }
        }
    }
}

// --------------------------------------------------------------- passwords

pub fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(password.as_bytes(), &salt).expect("argon2 hashing cannot fail with default params").to_string()
}

fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// Hashing is CPU-heavy: keep it off the async worker threads.
async fn hash_async(password: String) -> String {
    tokio::task::spawn_blocking(move || hash_password(&password)).await.expect("hash task panicked")
}

async fn verify_async(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password(&password, &hash)).await.unwrap_or(false)
}

/// Verified against when the username doesn't exist, so response time
/// doesn't reveal which usernames are real.
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| hash_password("not-a-real-password"));

fn check_password_strength(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(ApiError::bad(format!("Password must be at least {MIN_PASSWORD} characters")));
    }
    if password.len() > 1000 {
        return Err(ApiError::bad("Password is too long"));
    }
    Ok(())
}

fn check_username(username: &str) -> Result<String, ApiError> {
    let u = username.trim();
    let ok_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@');
    if u.is_empty() || u.len() > 60 || !u.chars().all(ok_char) {
        return Err(ApiError::bad("Username must be 1–60 letters, digits or . _ - @"));
    }
    Ok(u.to_string())
}

fn check_roles(roles: &[Role]) -> Result<(), ApiError> {
    if roles.is_empty() {
        return Err(ApiError::bad("Give the account at least one role"));
    }
    Ok(())
}

// ---------------------------------------------------------- account admin

pub fn user_count(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
}

/// Create an account directly (first-run bootstrap, tests).
pub fn create_user(
    conn: &Connection,
    username: &str,
    display_name: &str,
    password: &str,
    roles: &[Role],
) -> Result<Id, ApiError> {
    check_new_account(username, password)?;
    insert_user(conn, username, display_name, "", &hash_password(password), roles)
}

/// Would this username and password be accepted for a new account?
pub fn check_new_account(username: &str, password: &str) -> Result<(), ApiError> {
    check_username(username)?;
    check_password_strength(password)
}

/// Adds an account whose password is already hashed (hashing is slow, so
/// callers may want to do it first).
pub fn insert_user(
    conn: &Connection,
    username: &str,
    display_name: &str,
    email: &str,
    password_hash: &str,
    roles: &[Role],
) -> Result<Id, ApiError> {
    let username = check_username(username)?;
    check_roles(roles)?;
    conn.execute(
        "INSERT INTO users(username, display_name, email, password_hash, roles, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![username, required(display_name, "Name")?, email, password_hash, roles_to_db(roles), fmt_dt(now(conn))],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Reset a password from the command line and re-enable the account.
/// Returns false if there is no such user.
pub fn reset_password(conn: &Connection, username: &str, password: &str) -> Result<bool, ApiError> {
    check_password_strength(password)?;
    let n = conn.execute(
        "UPDATE users SET password_hash = ?1, active = 1 WHERE username = ?2",
        params![hash_password(password), username.trim()],
    )?;
    conn.execute("DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE username = ?1)", [username.trim()])?;
    Ok(n > 0)
}

fn ensure_an_admin_remains(conn: &Connection) -> Result<(), ApiError> {
    let mut stmt = conn.prepare("SELECT roles FROM users WHERE active = 1")?;
    let any_admin = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .filter_map(Result::ok)
        .any(|roles| roles_from_db(&roles).contains(&Role::Admin));
    if any_admin {
        Ok(())
    } else {
        Err(ApiError::conflict("There must always be at least one active admin account", None))
    }
}

// ---------------------------------------------------------------- handlers

#[derive(Deserialize)]
struct LoginIn {
    username: String,
    password: String,
}

fn session_cookie(token: &str, max_age: i64, secure: bool) -> HeaderValue {
    let cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    );
    HeaderValue::from_str(&cookie).expect("ascii cookie")
}

async fn login(State(st): State<AppState>, church: Church, headers: HeaderMap, Json(body): Json<LoginIn>) -> Result<Response, ApiError> {
    // Failed attempts per username, wherever they come from (per-address limits
    // are in `limits::limit`). Checked before the password, so a guesser who has
    // used up the budget learns nothing even when they guess right.
    let failures_key = format!("login-failures:{}:{}", church.key(), body.username.trim().to_lowercase());
    if let Err(wait) = st.limiter.peek(&failures_key, limits::LOGIN_FAILURES) {
        return Ok(limits::too_many(wait));
    }
    let found: Option<(Id, String, bool, bool)> = church
        .conn()
        .query_row(
            "SELECT id, password_hash, active, totp_enabled FROM users WHERE username = ?1",
            [body.username.trim()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let hash = found.as_ref().map_or_else(|| DUMMY_HASH.clone(), |f| f.1.clone());
    let password_ok = verify_async(body.password, hash).await;
    let (user_id, totp_enabled) = match found {
        Some((id, _, true, totp)) if password_ok => (id, totp),
        _ => {
            st.limiter.hit(&failures_key, limits::LOGIN_FAILURES);
            crate::privacy::audit_best_effort(
                &church.conn(), None, body.username.trim(), "auth.login.failed", "user", None, "",
            );
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            return Err(ApiError::unauthorized_msg("Wrong username or password"));
        }
    };
    if totp_enabled {
        // Second factor first: no session yet, just a short-lived challenge.
        let challenge = random_token(32);
        let conn = church.conn();
        let at = now(&conn);
        conn.execute("DELETE FROM mfa_challenges WHERE expires_at <= ?1", [fmt_dt(at)])?;
        conn.execute(
            "INSERT INTO mfa_challenges(token_hash, user_id, expires_at, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![hash_token(&challenge), user_id, fmt_dt(at + Duration::minutes(MFA_CHALLENGE_MINUTES)), fmt_dt(at)],
        )?;
        crate::privacy::audit_best_effort(&conn, None, body.username.trim(), "auth.login.mfa_challenge", "user", Some(user_id), "");
        return Ok(Json(json!({ "mfa_required": true, "mfa_token": challenge })).into_response());
    }
    let token = create_session(&church.conn(), user_id, false)?;
    crate::privacy::audit_best_effort(&church.conn(), None, body.username.trim(), "auth.login", "user", Some(user_id), "");
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, session_cookie(&token, SESSION_DAYS * 86400, effective_cookie_secure(st.cookie_secure, &headers)));
    Ok(resp)
}

#[derive(Deserialize)]
struct MfaIn {
    mfa_token: String,
    code: String,
}

/// Second step of login for accounts with two-factor authentication.
/// A fresh MFA login also counts as stepped up (export/user changes).
async fn login_mfa(State(st): State<AppState>, church: Church, headers: HeaderMap, Json(body): Json<MfaIn>) -> Result<Response, ApiError> {
    enum Outcome {
        Expired,
        Wrong,
        Ok(String),
    }
    // All database work in one scope, so no lock guard is held over the
    // failure delay below (handlers must stay Send).
    let outcome = {
        let conn = church.conn();
        let hashed = hash_token(body.mfa_token.trim());
        let user_id: Option<Id> = conn
            .query_row(
                "SELECT user_id FROM mfa_challenges WHERE token_hash = ?1 AND expires_at > ?2",
                params![hashed, fmt_dt(now(&conn))],
                |r| r.get(0),
            )
            .optional()?;
        match user_id {
            None => Outcome::Expired,
            Some(user_id) if !verify_second_factor(&conn, user_id, &body.code, true)? => {
                crate::privacy::audit_best_effort(&conn, None, "", "auth.login.mfa_failed", "user", Some(user_id), "");
                Outcome::Wrong
            }
            Some(user_id) => {
                conn.execute("DELETE FROM mfa_challenges WHERE token_hash = ?1", [&hashed])?;
                let token = create_session(&conn, user_id, true)?;
                crate::privacy::audit_best_effort(&conn, None, "", "auth.login", "user", Some(user_id), "mfa");
                Outcome::Ok(token)
            }
        }
    };
    match outcome {
        Outcome::Expired => Err(ApiError::unauthorized_msg("That login attempt has expired. Please log in again.")),
        Outcome::Wrong => {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            Err(ApiError::unauthorized_msg("Wrong code"))
        }
        Outcome::Ok(token) => {
            let mut resp = Json(json!({ "ok": true })).into_response();
            resp.headers_mut()
                .insert(header::SET_COOKIE, session_cookie(&token, SESSION_DAYS * 86400, effective_cookie_secure(st.cookie_secure, &headers)));
            Ok(resp)
        }
    }
}

#[derive(Deserialize)]
struct StepUpIn {
    password: String,
    #[serde(default)]
    code: String,
}

/// "Confirm it's you": password again (plus TOTP code when enrolled).
/// Authorises sensitive actions for `STEP_UP_MINUTES`.
async fn step_up(staff: Staff, church: Church, headers: HeaderMap, Json(b): Json<StepUpIn>) -> ApiResult<Value> {
    let (hash, totp_enabled): (String, bool) = church
        .conn()
        .query_row("SELECT password_hash, totp_enabled FROM users WHERE id = ?1", [staff.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if !verify_async(b.password, hash).await {
        crate::privacy::audit_best_effort(&church.conn(), Some(&staff), "", "auth.step_up.failed", "user", Some(staff.id), "");
        return Err(ApiError::unauthorized_msg("Wrong password"));
    }
    if totp_enabled && !verify_second_factor(&church.conn(), staff.id, &b.code, false)? {
        crate::privacy::audit_best_effort(&church.conn(), Some(&staff), "", "auth.step_up.failed", "user", Some(staff.id), "code");
        return Err(ApiError::unauthorized_msg("Wrong code"));
    }
    let token = cookie_value(&headers, SESSION_COOKIE).ok_or_else(ApiError::unauthorized)?;
    let conn = church.conn();
    conn.execute("UPDATE sessions SET step_up_at = ?1 WHERE token = ?2", params![fmt_dt(now(&conn)), hash_token(&token)])?;
    crate::privacy::audit_best_effort(&conn, Some(&staff), "", "auth.step_up", "user", Some(staff.id), "");
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------- TOTP

/// Starts enrolment: stores a pending secret and returns it for the
/// authenticator app. Nothing is required until confirmed with a code.
async fn totp_setup(staff: Staff, church: Church) -> ApiResult<Value> {
    let conn = church.conn();
    let enabled: bool = conn.query_row("SELECT totp_enabled FROM users WHERE id = ?1", [staff.id], |r| r.get(0))?;
    if enabled {
        return Err(ApiError::conflict("Two-factor authentication is already on. Turn it off first to set it up again.", None));
    }
    let secret = crate::totp::generate_secret();
    conn.execute("UPDATE users SET totp_secret = ?1 WHERE id = ?2", params![secret, staff.id])?;
    let issuer = crate::db::get_settings(&conn)?.church_name;
    Ok(Json(json!({
        "secret": secret,
        "otpauth_url": crate::totp::otpauth_url(&issuer, &staff.username, &secret),
    })))
}

#[derive(Deserialize)]
struct CodeIn {
    code: String,
    #[serde(default)]
    password: String,
}

/// Confirms enrolment with a code from the app; recovery codes are shown once.
async fn totp_confirm(staff: Staff, church: Church, Json(b): Json<CodeIn>) -> ApiResult<Value> {
    let mut conn = church.conn();
    let secret: Option<Option<String>> = conn
        .query_row("SELECT totp_secret FROM users WHERE id = ?1 AND totp_enabled = 0", [staff.id], |r| r.get(0))
        .optional()?;
    let Some(secret) = secret.flatten() else {
        return Err(ApiError::bad("Start two-factor setup first"));
    };
    if !crate::totp::verify(&secret, &b.code, unix_now()) {
        return Err(ApiError::bad("That code doesn't match. Check the app and try again."));
    }
    let codes: Vec<String> = (0..8).map(|_| crate::totp::generate_recovery_code()).collect();
    let tx = conn.transaction()?;
    tx.execute("UPDATE users SET totp_enabled = 1 WHERE id = ?1", [staff.id])?;
    tx.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [staff.id])?;
    for code in &codes {
        tx.execute("INSERT INTO recovery_codes(user_id, code_hash) VALUES (?1, ?2)", params![staff.id, crate::totp::recovery_hash(code)])?;
    }
    crate::privacy::audit_best_effort(&tx, Some(&staff), "", "auth.totp.enable", "user", Some(staff.id), "");
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "recovery_codes": codes })))
}

/// Turns two-factor off. Needs the password and a current code (recovery
/// codes count: losing the app must not lock the account forever).
async fn totp_disable(staff: Staff, church: Church, Json(b): Json<CodeIn>) -> ApiResult<Value> {
    let hash: String = church.conn().query_row("SELECT password_hash FROM users WHERE id = ?1", [staff.id], |r| r.get(0))?;
    if !verify_async(b.password, hash).await {
        return Err(ApiError::unauthorized_msg("Wrong password"));
    }
    let mut conn = church.conn();
    if !verify_second_factor(&conn, staff.id, &b.code, true)? {
        return Err(ApiError::unauthorized_msg("Wrong code"));
    }
    let tx = conn.transaction()?;
    tx.execute("UPDATE users SET totp_enabled = 0, totp_secret = NULL WHERE id = ?1", [staff.id])?;
    tx.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [staff.id])?;
    crate::privacy::audit_best_effort(&tx, Some(&staff), "", "auth.totp.disable", "user", Some(staff.id), "");
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

async fn logout(State(st): State<AppState>, church: Church, headers: HeaderMap) -> Result<Response, ApiError> {
    if let Some(t) = cookie_value(&headers, SESSION_COOKIE) {
        let hashed = hash_token(&t);
        let conn = church.conn();
        let user_id: Option<Id> =
            conn.query_row("SELECT user_id FROM sessions WHERE token = ?1", [&hashed], |r| r.get(0)).optional()?;
        conn.execute("DELETE FROM sessions WHERE token = ?1", [&hashed])?;
        if let Some(id) = user_id {
            crate::privacy::audit_best_effort(&conn, None, "", "auth.logout", "user", Some(id), "");
        }
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0, effective_cookie_secure(st.cookie_secure, &headers)));
    Ok(resp)
}

async fn me(staff: Staff, church: Church) -> ApiResult<Value> {
    let conn = church.conn();
    let count = |sql: &str| -> rusqlite::Result<i64> { conn.query_row(sql, [], |r| r.get(0)) };
    let (phone, whatsapp, totp_enabled): (String, bool, bool) = conn.query_row(
        "SELECT phone, whatsapp, totp_enabled FROM users WHERE id = ?1",
        [staff.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(Json(json!({
        "phone": phone,
        "whatsapp": whatsapp,
        "totp_enabled": totp_enabled,
        "whatsapp_on": crate::whatsapp::is_on(&conn)?,
        "id": staff.id,
        "username": staff.username,
        "display_name": staff.display_name,
        "roles": staff.roles,
        "pending_loans": count("SELECT COUNT(*) FROM loans WHERE status = 'pending'")?,
        "pending_bookings": count("SELECT COUNT(*) FROM bookings WHERE status = 'pending'")?,
    })))
}

#[derive(Deserialize)]
struct PasswordIn {
    current_password: String,
    new_password: String,
}

async fn change_own_password(
    staff: Staff,
    church: Church,
    headers: HeaderMap,
    Json(b): Json<PasswordIn>,
) -> ApiResult<Value> {
    check_password_strength(&b.new_password)?;
    let hash: String = church.conn().query_row("SELECT password_hash FROM users WHERE id = ?1", [staff.id], |r| r.get(0))?;
    if !verify_async(b.current_password, hash).await {
        return Err(ApiError::bad("Current password is wrong"));
    }
    let new_hash = hash_async(b.new_password).await;
    let current = hash_token(&cookie_value(&headers, SESSION_COOKIE).unwrap_or_default());
    let conn = church.conn();
    conn.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![new_hash, staff.id])?;
    // Log out other devices, keep this one.
    conn.execute("DELETE FROM sessions WHERE user_id = ?1 AND token != ?2", params![staff.id, current])?;
    crate::privacy::audit_best_effort(&conn, Some(&staff), "", "auth.password.change", "user", Some(staff.id), "");
    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
struct UserDto {
    id: Id,
    username: String,
    display_name: String,
    email: String,
    phone: String,
    /// Gets WhatsApp messages about requests they can decide.
    whatsapp: bool,
    totp_enabled: bool,
    roles: Vec<Role>,
    active: bool,
    created_at: NaiveDateTime,
}

#[derive(Deserialize)]
struct UserIn {
    username: String,
    display_name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    phone: String,
    #[serde(default)]
    whatsapp: bool,
    roles: Vec<Role>,
    #[serde(default = "yes")]
    active: bool,
    /// Required for new accounts; leave empty to keep the current password.
    #[serde(default)]
    password: String,
    /// Admin support reset: turns two-factor off for this account (audited).
    #[serde(default)]
    reset_totp: bool,
}

fn yes() -> bool {
    true
}

async fn list_users(staff: Staff, church: Church) -> ApiResult<Vec<UserDto>> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let mut stmt = conn.prepare(
        "SELECT id, username, display_name, email, roles, active, created_at, phone, whatsapp, totp_enabled \
         FROM users ORDER BY display_name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(UserDto {
            id: r.get(0)?,
            username: r.get(1)?,
            display_name: r.get(2)?,
            email: r.get(3)?,
            roles: roles_from_db(&r.get::<_, String>(4)?),
            active: r.get(5)?,
            created_at: parse_dt(&r.get::<_, String>(6)?).unwrap_or_default(),
            phone: r.get(7)?,
            whatsapp: r.get(8)?,
            totp_enabled: r.get(9)?,
        })
    })?;
    Ok(Json(rows.collect::<Result<_, _>>()?))
}

async fn create_user_handler(staff: Staff, church: Church, headers: HeaderMap, Json(b): Json<UserIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    check_step_up(&church.conn(), &headers)?;
    let username = check_username(&b.username)?;
    let display_name = required(&b.display_name, "Name")?;
    let email = clean(&b.email, "Email")?;
    check_roles(&b.roles)?;
    check_password_strength(&b.password)?;
    let phone = crate::whatsapp::clean_phone(&church.conn(), &b.phone)?;
    let hash = hash_async(b.password).await;
    let conn = church.conn();
    conn.execute(
        "INSERT INTO users(username, display_name, email, password_hash, roles, active, created_at, phone, whatsapp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![username, display_name, email, hash, roles_to_db(&b.roles), b.active, fmt_dt(now(&conn)), phone, b.whatsapp && !phone.is_empty()],
    )?;
    let id = conn.last_insert_rowid();
    // An admin ticking WhatsApp for someone else must have that person's
    // agreement (UI says so); the audit log shows who recorded it.
    crate::privacy::audit_best_effort(
        &conn, Some(&staff), "", "user.create", "user", Some(id),
        &format!("roles={} whatsapp={}", roles_to_db(&b.roles), b.whatsapp && !phone.is_empty()),
    );
    Ok(Json(json!({ "id": id })))
}

async fn update_user(staff: Staff, church: Church, Path(id): Path<Id>, headers: HeaderMap, Json(b): Json<UserIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    check_step_up(&church.conn(), &headers)?;
    let username = check_username(&b.username)?;
    let display_name = required(&b.display_name, "Name")?;
    let email = clean(&b.email, "Email")?;
    check_roles(&b.roles)?;
    if id == staff.id && !b.active {
        return Err(ApiError::bad("You can't disable your own account"));
    }
    let phone = crate::whatsapp::clean_phone(&church.conn(), &b.phone)?;
    let new_hash = if b.password.is_empty() {
        None
    } else {
        check_password_strength(&b.password)?;
        Some(hash_async(b.password).await)
    };
    let mut conn = church.conn();
    let tx = conn.transaction()?;
    let n = tx.execute(
        "UPDATE users SET username = ?1, display_name = ?2, email = ?3, roles = ?4, active = ?5, phone = ?6, whatsapp = ?7
         WHERE id = ?8",
        params![username, display_name, email, roles_to_db(&b.roles), b.active, phone, b.whatsapp && !phone.is_empty(), id],
    )?;
    if n == 0 {
        return Err(ApiError::not_found());
    }
    if let Some(h) = &new_hash {
        tx.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![h, id])?;
    }
    if b.reset_totp {
        tx.execute("UPDATE users SET totp_enabled = 0, totp_secret = NULL WHERE id = ?1", [id])?;
        tx.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [id])?;
    }
    if !b.active || (new_hash.is_some() && id != staff.id) {
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
    }
    ensure_an_admin_remains(&tx)?;
    tx.commit()?;
    crate::privacy::audit_best_effort(
        &conn, Some(&staff), "", "user.update", "user", Some(id),
        &format!("roles={} active={} password_changed={} totp_reset={}", roles_to_db(&b.roles), b.active, new_hash.is_some(), b.reset_totp),
    );
    Ok(Json(json!({ "ok": true })))
}

async fn delete_user(staff: Staff, church: Church, Path(id): Path<Id>, headers: HeaderMap) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    check_step_up(&church.conn(), &headers)?;
    if id == staff.id {
        return Err(ApiError::bad("You can't delete your own account"));
    }
    let mut conn = church.conn();
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
    ensure_an_admin_remains(&tx)?;
    tx.commit()?;
    crate::privacy::audit_best_effort(&conn, Some(&staff), "", "user.delete", "user", Some(id), "");
    Ok(Json(json!({ "ok": true })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/login", post(login))
        .route("/api/login/mfa", post(login_mfa))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/me/password", post(change_own_password))
        .route("/api/me/step-up", post(step_up))
        .route("/api/me/totp/setup", post(totp_setup))
        .route("/api/me/totp/confirm", post(totp_confirm))
        .route("/api/me/totp/disable", post(totp_disable))
        .route("/api/users", get(list_users).post(create_user_handler))
        .route("/api/users/{id}", put(update_user).delete(delete_user))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_tokens_are_hashed_at_rest() {
        let h = hash_token("a-secret-token");
        assert_eq!(h.len(), 64);
        assert_ne!(h, "a-secret-token");
        assert_eq!(h, hash_token("a-secret-token"), "stable for lookup");
        assert_ne!(h, hash_token("another-token"));
    }

    #[test]
    fn cookie_secure_defaults_on() {
        assert_eq!(cookie_secure_mode(None, false), CookieSecure::Auto);
        assert_eq!(cookie_secure_mode(None, true), CookieSecure::Always);
        assert_eq!(cookie_secure_mode(Some("1"), false), CookieSecure::Always);
        assert_eq!(cookie_secure_mode(Some("0"), true), CookieSecure::Never);
        assert_eq!(cookie_secure_mode(Some(" NO "), false), CookieSecure::Never);
        let mut https = HeaderMap::new();
        https.insert("x-forwarded-proto", "https".parse().unwrap());
        https.insert(header::HOST, "grace.example.org".parse().unwrap());
        assert!(effective_cookie_secure(CookieSecure::Auto, &https));
        let mut http = HeaderMap::new();
        http.insert(header::HOST, "grace.example.org".parse().unwrap());
        assert!(!effective_cookie_secure(CookieSecure::Auto, &http), "plain HTTP hostnames stay usable");
        let mut local = HeaderMap::new();
        local.insert(header::HOST, "localhost:8080".parse().unwrap());
        assert!(effective_cookie_secure(CookieSecure::Auto, &local));
    }
}
