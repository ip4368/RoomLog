//! Staff accounts, roles and login sessions.
//!
//! Every staff member has their own login. What they can change depends on
//! their roles; anyone logged in can see everything in the console.

use std::sync::LazyLock;

use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use chrono::{Duration, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::{ApiError, ApiResult, AppState, clean, now, random_token, required};
use crate::db::{fmt_dt, parse_dt};
use crate::engine::Id;
use crate::tenancy::Church;
use crate::{audit, limits, totp};

const SESSION_COOKIE: &str = "roomlog_session";
/// A session lasts at most this long…
const SESSION_DAYS: i64 = 30;
/// …and ends sooner if it isn't used for this long (docs/gdpr-plan.md, C4).
const IDLE_DAYS: i64 = 7;
const MIN_PASSWORD: usize = 8;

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
        if self.has(role) { Ok(()) } else { Err(ApiError::forbidden(format!("Your account can't {}", role.ability()))) }
    }
}

/// What the database keeps for a session: a hash of the cookie's token, so a
/// copy of the database (a backup, a replica, a stolen file) can't be used to
/// log in as anyone. The token is random and long, so a plain SHA-256 is enough.
fn session_key(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// This device's session, as kept in the database (see `session_key`).
fn current_session(headers: &HeaderMap) -> String {
    cookie_value(headers, SESSION_COOKIE).map(|t| session_key(&t)).unwrap_or_default()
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
        let token = session_key(&cookie_value(&parts.headers, SESSION_COOKIE).ok_or_else(ApiError::unauthorized)?);
        let church = Church::from_request_parts(parts, state).await?;
        let conn = church.conn();
        let t = now(&conn);
        let (staff, last_seen, two_factor) = conn
            .query_row(
                "SELECT u.id, u.username, u.display_name, u.roles, s.last_seen_at,
                        u.totp_secret <> '' AND u.totp_secret NOT LIKE 'pending:%'
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND s.expires_at > ?2 AND u.active = 1 AND COALESCE(s.last_seen_at, ?3) > ?3",
                params![token, fmt_dt(t), fmt_dt(t - Duration::days(IDLE_DAYS))],
                |r| {
                    let staff = Staff {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        display_name: r.get(2)?,
                        roles: roles_from_db(&r.get::<_, String>(3)?),
                    };
                    Ok((staff, r.get::<_, Option<String>>(4)?, r.get::<_, bool>(5)?))
                },
            )
            .optional()?
            .ok_or_else(ApiError::unauthorized)?;
        // Noted at most hourly, so using RoomLog doesn't write on every request.
        if last_seen.as_deref().and_then(parse_dt).is_none_or(|seen| seen < t - Duration::hours(1)) {
            conn.execute("UPDATE sessions SET last_seen_at = ?1 WHERE token = ?2", params![fmt_dt(t), token])?;
        }
        if state.require_admin_2fa && staff.roles.contains(&Role::Admin) && !two_factor {
            let path = parts.uri.path();
            let allowed = path == "/api/me" || path.starts_with("/api/me/2fa") || path == "/api/logout";
            if !allowed {
                return Err(ApiError::forbidden("Admins here must use two-factor sign-in. Set it up under Settings → Your account first."));
            }
        }
        Ok(staff)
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
pub fn create_user(conn: &Connection, username: &str, display_name: &str, password: &str, roles: &[Role]) -> Result<Id, ApiError> {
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
    // Whoever is locked out may have lost their phone too: two-factor sign-in goes off.
    let n = conn.execute(
        "UPDATE users SET password_hash = ?1, active = 1, totp_secret = '', totp_recovery = '', totp_last_step = 0
         WHERE username = ?2",
        params![hash_password(password), username.trim()],
    )?;
    conn.execute("DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE username = ?1)", [username.trim()])?;
    Ok(n > 0)
}

fn ensure_an_admin_remains(conn: &Connection) -> Result<(), ApiError> {
    let mut stmt = conn.prepare("SELECT roles FROM users WHERE active = 1")?;
    let any_admin =
        stmt.query_map([], |r| r.get::<_, String>(0))?.filter_map(Result::ok).any(|roles| roles_from_db(&roles).contains(&Role::Admin));
    if any_admin { Ok(()) } else { Err(ApiError::conflict("There must always be at least one active admin account", None)) }
}

// ---------------------------------------------------------------- handlers

#[derive(Deserialize)]
struct LoginIn {
    username: String,
    password: String,
    /// From the authenticator app, or a recovery code, if two-factor sign-in is on.
    #[serde(default)]
    code: String,
}

/// "Firefox on Windows", from the User-Agent, for the list of devices.
fn device_name(headers: &HeaderMap) -> String {
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
    let browser = [("Edg/", "Edge"), ("OPR/", "Opera"), ("Firefox/", "Firefox"), ("Chrome/", "Chrome"), ("Safari/", "Safari")]
        .into_iter()
        .find(|(k, _)| ua.contains(k))
        .map_or("A browser", |(_, n)| n);
    let os = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Windows", "Windows"),
        ("Mac OS", "Mac"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ]
    .into_iter()
    .find(|(k, _)| ua.contains(k))
    .map(|(_, n)| n);
    match os {
        Some(os) => format!("{browser} on {os}"),
        None => browser.to_string(),
    }
}

fn session_cookie(token: &str, max_age: i64, secure: bool) -> HeaderValue {
    let cookie =
        format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}", if secure { "; Secure" } else { "" });
    HeaderValue::from_str(&cookie).expect("ascii cookie")
}

async fn login(
    State(st): State<AppState>,
    church: Church,
    Extension(client): Extension<limits::Client>,
    headers: HeaderMap,
    Json(body): Json<LoginIn>,
) -> Result<Response, ApiError> {
    // Failed attempts per username, wherever they come from (per-address limits
    // are in `limits::limit`). Checked before the password, so a guesser who has
    // used up the budget learns nothing even when they guess right.
    let failures_key = failures_key(&church, &body.username);
    if let Err(wait) = st.limiter.peek(&failures_key, limits::LOGIN_FAILURES) {
        return Ok(limits::too_many(wait));
    }
    let found: Option<(Id, String, bool)> = church
        .conn()
        .query_row("SELECT id, password_hash, active FROM users WHERE username = ?1", [body.username.trim()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let hash = found.as_ref().map_or_else(|| DUMMY_HASH.clone(), |f| f.1.clone());
    let password_ok = verify_async(body.password, hash).await;
    let user_id = match found {
        Some((id, _, true)) if password_ok => id,
        _ => {
            // By account if there is one; a mistyped username isn't recorded (it may be a password).
            if let Some((id, _, active)) = &found {
                let who = audit::Actor { user_id: Some(*id), name: body.username.trim().to_string(), client: audit::coarse(&client.0) };
                audit::record(
                    &church.conn(),
                    &who,
                    "login failed",
                    &format!("user {id}"),
                    if *active { "wrong password" } else { "account paused or disabled" },
                );
            }
            st.limiter.hit(&failures_key, limits::LOGIN_FAILURES);
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            return Err(ApiError::unauthorized_msg("Wrong username or password"));
        }
    };
    let who = audit::Actor { user_id: Some(user_id), name: body.username.trim().to_string(), client: audit::coarse(&client.0) };
    let mut how = "";
    let mut recovery_left = None;
    if totp::is_on(&church.conn(), user_id)? {
        let need = |msg: &str| ApiError::unauthorized_detail(msg, json!({ "needs_code": true }));
        if body.code.trim().is_empty() {
            return Err(need("Enter the code from your authenticator app"));
        }
        let checked = totp::check(&church.conn(), user_id, &body.code, false)?;
        match checked {
            totp::Check::Ok => how = "with an authenticator code",
            totp::Check::Recovery { left } => {
                how = "with a recovery code";
                recovery_left = Some(left);
            }
            totp::Check::Reused | totp::Check::Wrong => {
                audit::record(&church.conn(), &who, "login failed", &format!("user {user_id}"), "wrong two-factor code");
                st.limiter.hit(&failures_key, limits::LOGIN_FAILURES);
                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                return Err(need(if checked == totp::Check::Reused {
                    "That code has just been used. Wait for the next one."
                } else {
                    "That code isn't right"
                }));
            }
        }
    }
    let token = random_token(48);
    {
        let conn = church.conn();
        let t = fmt_dt(now(&conn));
        conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [&t])?;
        conn.execute(
            "INSERT INTO sessions(token, user_id, expires_at, created_at, last_seen_at, device) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            params![session_key(&token), user_id, fmt_dt(now(&conn) + Duration::days(SESSION_DAYS)), t, device_name(&headers)],
        )?;
        audit::record(&conn, &who, "login", &format!("user {user_id}"), how);
    }
    if let Some(left) = recovery_left {
        let mut resp = Json(json!({ "ok": true, "recovery_codes_left": left })).into_response();
        resp.headers_mut().insert(header::SET_COOKIE, session_cookie(&token, SESSION_DAYS * 86400, st.cookie_secure));
        return Ok(resp);
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie(&token, SESSION_DAYS * 86400, st.cookie_secure));
    Ok(resp)
}

async fn logout(
    State(st): State<AppState>,
    church: Church,
    Extension(client): Extension<limits::Client>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(t) = cookie_value(&headers, SESSION_COOKIE).map(|t| session_key(&t)) {
        let conn = church.conn();
        let who: Option<(Id, String)> = conn
            .query_row("SELECT u.id, u.username FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token = ?1", [&t], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        conn.execute("DELETE FROM sessions WHERE token = ?1", [t])?;
        if let Some((id, name)) = who {
            audit::record(
                &conn,
                &audit::Actor { user_id: Some(id), name, client: audit::coarse(&client.0) },
                "logout",
                &format!("user {id}"),
                "",
            );
        }
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0, st.cookie_secure));
    Ok(resp)
}

async fn me(State(st): State<AppState>, staff: Staff, church: Church) -> ApiResult<Value> {
    let conn = church.conn();
    let hosted = crate::privacy::hosted(&st);
    let dp = crate::privacy::policy(&conn)?;
    let count = |sql: &str| -> rusqlite::Result<i64> { conn.query_row(sql, [], |r| r.get(0)) };
    let (phone, whatsapp, email): (String, bool, String) =
        conn.query_row("SELECT phone, whatsapp, email FROM users WHERE id = ?1", [staff.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let two_factor = totp::is_on(&conn, staff.id)?;
    Ok(Json(json!({
        "two_factor": two_factor,
        "must_set_up_2fa": st.require_admin_2fa && staff.has(Role::Admin) && !two_factor,
        "hosted": hosted,
        // Hosted churches must say where people write about their data (docs/gdpr-plan.md, A1).
        "needs_dp_contact": hosted && staff.has(Role::Admin) && dp.contact_email.is_empty(),
        // New terms of service / DPA for the church to accept (docs/gdpr-plan.md, A3).
        "terms_to_accept": if hosted && staff.has(Role::Admin) { crate::privacy::terms_to_accept(&conn)? } else { None },
        "email": email,
        "phone": phone,
        "whatsapp": whatsapp,
        "whatsapp_on": crate::whatsapp::is_on(&conn)?,
        "id": staff.id,
        "username": staff.username,
        "display_name": staff.display_name,
        "roles": staff.roles,
        "pending_loans": count("SELECT COUNT(*) FROM loans WHERE status = 'pending'")?,
        "pending_bookings": count("SELECT COUNT(*) FROM bookings WHERE status = 'pending'")?,
        "pending_waitlist": count("SELECT COUNT(*) FROM booking_waitlist WHERE status IN ('waiting','offered')")?,
    })))
}

#[derive(Deserialize)]
struct PasswordIn {
    current_password: String,
    new_password: String,
}

async fn change_own_password(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    headers: HeaderMap,
    Json(b): Json<PasswordIn>,
) -> ApiResult<Value> {
    check_password_strength(&b.new_password)?;
    check_own_password(&st, &church, &staff, &client, b.current_password, "Current password is wrong").await?;
    let new_hash = hash_async(b.new_password).await;
    let current = current_session(&headers);
    let conn = church.conn();
    conn.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![new_hash, staff.id])?;
    // Log out other devices, keep this one.
    conn.execute("DELETE FROM sessions WHERE user_id = ?1 AND token != ?2", params![staff.id, current])?;
    audit::record(
        &conn,
        &audit::Actor::staff(&staff, &client.0),
        "password changed",
        &format!("user {}", staff.id),
        "other devices logged out",
    );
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
    roles: Vec<Role>,
    active: bool,
    created_at: NaiveDateTime,
    two_factor: bool,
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
    /// Turn off two-factor sign-in (they lost their phone and recovery codes).
    #[serde(default)]
    reset_2fa: bool,
}

fn yes() -> bool {
    true
}

async fn list_users(staff: Staff, church: Church) -> ApiResult<Vec<UserDto>> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let mut stmt = conn.prepare(
        "SELECT id, username, display_name, email, roles, active, created_at, phone, whatsapp,
                         totp_secret <> '' AND totp_secret NOT LIKE 'pending:%' FROM users ORDER BY display_name",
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
            two_factor: r.get(9)?,
        })
    })?;
    Ok(Json(rows.collect::<Result<_, _>>()?))
}

async fn create_user_handler(
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Json(b): Json<UserIn>,
) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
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
        params![
            username,
            display_name,
            email,
            hash,
            roles_to_db(&b.roles),
            b.active,
            fmt_dt(now(&conn)),
            phone,
            b.whatsapp && !phone.is_empty()
        ],
    )?;
    let id = conn.last_insert_rowid();
    audit::record(
        &conn,
        &audit::Actor::staff(&staff, &client.0),
        "account created",
        &format!("user {id}"),
        &format!("roles: {}", roles_to_db(&b.roles)),
    );
    Ok(Json(json!({ "id": id })))
}

async fn update_user(
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Path(id): Path<Id>,
    Json(b): Json<UserIn>,
) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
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
    let before: Option<(String, bool)> =
        conn.query_row("SELECT roles, active FROM users WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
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
    if !b.active || (new_hash.is_some() && id != staff.id) {
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
    }
    ensure_an_admin_remains(&tx)?;
    // What changed that matters for security, without anyone's details.
    let mut changes = vec![];
    if let Some((roles, active)) = &before {
        if *roles != roles_to_db(&b.roles) {
            changes.push(format!("roles: {roles} → {}", roles_to_db(&b.roles)));
        }
        if *active != b.active {
            changes.push(if b.active { "turned on".into() } else { "turned off".to_string() });
        }
    }
    if new_hash.is_some() {
        changes.push("password set".into());
    }
    if b.reset_2fa {
        totp::turn_off(&tx, id)?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
        changes.push("two-factor sign-in turned off".into());
    }
    let detail = if changes.is_empty() { "details".to_string() } else { changes.join("; ") };
    audit::record(&tx, &audit::Actor::staff(&staff, &client.0), "account changed", &format!("user {id}"), &detail);
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_user(staff: Staff, church: Church, Extension(client): Extension<limits::Client>, Path(id): Path<Id>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    if id == staff.id {
        return Err(ApiError::bad("You can't delete your own account here. Use Settings → Your account."));
    }
    let mut conn = church.conn();
    let tx = conn.transaction()?;
    remove_user(&tx, id)?;
    ensure_an_admin_remains(&tx)?;
    audit::record(&tx, &audit::Actor::staff(&staff, &client.0), "account deleted", &format!("user {id}"), "");
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

/// Deletes an account (a data request, `privacy::erase_found`).
pub fn remove_account(conn: &Connection, id: Id) -> Result<(), ApiError> {
    remove_user(conn, id)
}

/// Fails if no active admin would be left.
pub fn check_an_admin_remains(conn: &Connection) -> Result<(), ApiError> {
    ensure_an_admin_remains(conn)
}

/// Shown on requests a deleted account decided.
pub const FORMER_STAFF: &str = "Former staff member";

/// Deletes an account and what's kept only because of it: the WhatsApp
/// messages sent to it, and its name on the requests it decided (which
/// becomes "Former staff member", unless someone else has the same name,
/// since names are all that's recorded there).
fn remove_user(conn: &Connection, id: Id) -> Result<(), ApiError> {
    let name: String =
        conn.query_row("SELECT display_name FROM users WHERE id = ?1", [id], |r| r.get(0)).optional()?.ok_or_else(ApiError::not_found)?;
    let shared: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM users WHERE display_name = ?1 AND id <> ?2)", params![name, id], |r| r.get(0))?;
    if !shared {
        let by_whatsapp = format!("{name} (WhatsApp)");
        for table in ["bookings", "loans"] {
            conn.execute(
                &format!("UPDATE {table} SET decided_by = ?1 WHERE decided_by IN (?2, ?3)"),
                params![FORMER_STAFF, name, by_whatsapp],
            )?;
        }
    }
    crate::privacy::note_erasure(conn, "delete-user", id)?;
    if let Some(phone) = conn.query_row("SELECT phone FROM users WHERE id = ?1", [id], |r| r.get::<_, String>(0)).optional()? {
        crate::whatsapp::forget_window(conn, &phone);
    }
    conn.execute("DELETE FROM whatsapp_outbox WHERE user_id = ?1", [id])?;
    conn.execute("DELETE FROM users WHERE id = ?1", [id])?;
    Ok(())
}

// ------------------------------------------------- your own account (B3)

#[derive(Deserialize)]
struct MyDetailsIn {
    display_name: String,
    #[serde(default)]
    email: String,
}

/// Staff correct their own name and email.
async fn put_me(
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Json(b): Json<MyDetailsIn>,
) -> ApiResult<Value> {
    let display_name = required(&b.display_name, "Name")?;
    let email = clean(&b.email, "Email")?;
    let conn = church.conn();
    conn.execute("UPDATE users SET display_name = ?1, email = ?2 WHERE id = ?3", params![display_name, email, staff.id])?;
    audit::record(&conn, &audit::Actor::staff(&staff, &client.0), "own details corrected", &format!("user {}", staff.id), "");
    Ok(Json(json!({ "display_name": display_name, "email": email })))
}

#[derive(Deserialize)]
struct ConfirmIn {
    password: String,
}

/// The budget of wrong passwords (and two-factor codes) for one account,
/// wherever they come from: at login, and when a logged-in person is asked
/// for their password again. Shared, so someone holding a stolen session
/// can't use the confirmation forms to guess the password faster.
fn failures_key(church: &Church, username: &str) -> String {
    format!("login-failures:{}:{}", church.key(), username.trim().to_lowercase())
}

/// A wrong password or code from someone already logged in: counted against
/// the account's budget, logged, and slowed down like a failed login.
async fn own_check_failed(st: &AppState, church: &Church, staff: &Staff, client: &limits::Client, what: &str) {
    st.limiter.hit(&failures_key(church, &staff.username), limits::LOGIN_FAILURES);
    audit::record(&church.conn(), &audit::Actor::staff(staff, &client.0), "confirmation failed", &format!("user {}", staff.id), what);
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
}

async fn check_own_password(
    st: &AppState,
    church: &Church,
    staff: &Staff,
    client: &limits::Client,
    password: String,
    wrong: &str,
) -> Result<(), ApiError> {
    if let Err(wait) = st.limiter.peek(&failures_key(church, &staff.username), limits::LOGIN_FAILURES) {
        return Err(ApiError::too_many(limits::wait_message(wait)));
    }
    let hash: String = church.conn().query_row("SELECT password_hash FROM users WHERE id = ?1", [staff.id], |r| r.get(0))?;
    if !verify_async(password, hash).await {
        own_check_failed(st, church, staff, client, "wrong password").await;
        return Err(ApiError::bad(wrong));
    }
    Ok(())
}

/// Asks a logged-in staff member for their password again, before something
/// sensitive (a download of everything, deleting an account, closing a church,
/// changing two-factor sign-in).
pub async fn confirm_password(
    st: &AppState,
    church: &Church,
    staff: &Staff,
    client: &limits::Client,
    password: String,
) -> Result<(), ApiError> {
    check_own_password(st, church, staff, client, password, "Your password is wrong").await
}

/// Asks for a code from the authenticator app (or a recovery code) as well as
/// the password, before two-factor sign-in is changed: the password alone
/// mustn't be enough to remove the second factor.
async fn confirm_code(st: &AppState, church: &Church, staff: &Staff, client: &limits::Client, code: &str) -> Result<(), ApiError> {
    if code.trim().is_empty() {
        return Err(ApiError::bad("Enter the code from your authenticator app, or a recovery code"));
    }
    let checked = totp::check(&church.conn(), staff.id, code, false)?;
    match checked {
        totp::Check::Ok | totp::Check::Recovery { .. } => Ok(()),
        totp::Check::Reused => Err(ApiError::bad("That code has just been used. Wait for the next one.")),
        totp::Check::Wrong => {
            own_check_failed(st, church, staff, client, "wrong two-factor code").await;
            Err(ApiError::bad("That code isn't right"))
        }
    }
}

/// A response that also logs this device out.
fn logged_out(st: &AppState) -> Response {
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0, st.cookie_secure));
    resp
}

/// "Delete my account".
async fn delete_me(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Json(b): Json<ConfirmIn>,
) -> Result<Response, ApiError> {
    confirm_password(&st, &church, &staff, &client, b.password).await?;
    let mut conn = church.conn();
    let tx = conn.transaction()?;
    remove_user(&tx, staff.id)?;
    ensure_an_admin_remains(&tx).map_err(|_| ApiError::conflict("You're the only admin. Make someone else an admin first.", None))?;
    audit::record(&tx, &audit::Actor::staff(&staff, &client.0), "own account deleted", &format!("user {}", staff.id), "");
    tx.commit()?;
    Ok(logged_out(&st))
}

// ------------------------------------------- two-factor sign-in (C5)

/// Starts setting up two-factor sign-in: a new secret, as a QR code for the
/// app, confirmed by `confirm_2fa`.
async fn setup_2fa(staff: Staff, church: Church) -> ApiResult<Value> {
    let conn = church.conn();
    if totp::is_on(&conn, staff.id)? {
        return Err(ApiError::conflict("Two-factor sign-in is already on", None));
    }
    let secret = totp::new_secret();
    conn.execute("UPDATE users SET totp_secret = ?1 WHERE id = ?2", params![format!("pending:{secret}"), staff.id])?;
    let issuer = format!("RoomLog {}", crate::db::get_settings(&conn)?.church_name);
    let uri = totp::uri(&issuer, &staff.username, &secret);
    Ok(Json(json!({ "secret": secret, "uri": uri, "qr_svg": totp::qr_svg(&uri) })))
}

#[derive(Deserialize)]
struct CodeIn {
    code: String,
}

/// Finishes setting up: the first code from the app turns it on. Returns
/// recovery codes, shown once.
async fn confirm_2fa(
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Json(b): Json<CodeIn>,
) -> ApiResult<Value> {
    let conn = church.conn();
    if totp::check(&conn, staff.id, &b.code, true)? != totp::Check::Ok {
        return Err(ApiError::bad("That code isn't right. Check the time on your phone, and try the next code."));
    }
    conn.execute("UPDATE users SET totp_secret = substr(totp_secret, 9) WHERE id = ?1 AND totp_secret LIKE 'pending:%'", [staff.id])?;
    let codes = totp::new_recovery_codes(&conn, staff.id)?;
    audit::record(&conn, &audit::Actor::staff(&staff, &client.0), "two-factor sign-in on", &format!("user {}", staff.id), "");
    Ok(Json(json!({ "recovery_codes": codes })))
}

#[derive(Deserialize)]
struct ConfirmWithCodeIn {
    password: String,
    /// From the authenticator app, or a recovery code.
    #[serde(default)]
    code: String,
}

/// Turns it off (password and a code needed), unless admins must use it.
async fn off_2fa(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Json(b): Json<ConfirmWithCodeIn>,
) -> ApiResult<Value> {
    if st.require_admin_2fa && staff.has(Role::Admin) {
        return Err(ApiError::conflict("Admins here must use two-factor sign-in", None));
    }
    confirm_password(&st, &church, &staff, &client, b.password).await?;
    confirm_code(&st, &church, &staff, &client, &b.code).await?;
    let conn = church.conn();
    totp::turn_off(&conn, staff.id)?;
    audit::record(&conn, &audit::Actor::staff(&staff, &client.0), "two-factor sign-in off", &format!("user {}", staff.id), "");
    Ok(Json(json!({ "ok": true })))
}

/// New recovery codes (the old ones stop working). Password and a code needed.
async fn recovery_2fa(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Json(b): Json<ConfirmWithCodeIn>,
) -> ApiResult<Value> {
    if !totp::is_on(&church.conn(), staff.id)? {
        return Err(ApiError::conflict("Two-factor sign-in isn't on", None));
    }
    confirm_password(&st, &church, &staff, &client, b.password).await?;
    confirm_code(&st, &church, &staff, &client, &b.code).await?;
    let conn = church.conn();
    let codes = totp::new_recovery_codes(&conn, staff.id)?;
    audit::record(&conn, &audit::Actor::staff(&staff, &client.0), "new recovery codes", &format!("user {}", staff.id), "");
    Ok(Json(json!({ "recovery_codes": codes })))
}

// ------------------------------------------------------ your devices (C4)

/// The devices you're logged in on.
async fn my_sessions(staff: Staff, church: Church, headers: HeaderMap) -> ApiResult<Value> {
    let current = current_session(&headers);
    let conn = church.conn();
    let mut stmt = conn.prepare(
        "SELECT rowid, device, created_at, last_seen_at, token = ?2 FROM sessions WHERE user_id = ?1 AND expires_at > ?3
         ORDER BY COALESCE(last_seen_at, created_at) DESC",
    )?;
    let rows: Vec<Value> = stmt
        .query_map(params![staff.id, current, fmt_dt(now(&conn))], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "device": r.get::<_, String>(1)?,
                "since": r.get::<_, Option<String>>(2)?.and_then(|s| parse_dt(&s)),
                "last_used": r.get::<_, Option<String>>(3)?.and_then(|s| parse_dt(&s)),
                "this_device": r.get::<_, bool>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!(rows)))
}

/// Logs one of your devices out.
async fn end_session(staff: Staff, church: Church, Extension(client): Extension<limits::Client>, Path(id): Path<i64>) -> ApiResult<Value> {
    let conn = church.conn();
    if conn.execute("DELETE FROM sessions WHERE rowid = ?1 AND user_id = ?2", params![id, staff.id])? == 0 {
        return Err(ApiError::not_found());
    }
    audit::record(&conn, &audit::Actor::staff(&staff, &client.0), "logged a device out", &format!("user {}", staff.id), "");
    Ok(Json(json!({ "ok": true })))
}

/// Logs out everywhere except this device.
async fn end_other_sessions(
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let current = current_session(&headers);
    let conn = church.conn();
    let n = conn.execute("DELETE FROM sessions WHERE user_id = ?1 AND token <> ?2", params![staff.id, current])?;
    audit::record(
        &conn,
        &audit::Actor::staff(&staff, &client.0),
        "logged out other devices",
        &format!("user {}", staff.id),
        &format!("{n} devices"),
    );
    Ok(Json(json!({ "ended": n })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/me/2fa/setup", post(setup_2fa))
        .route("/api/me/2fa/confirm", post(confirm_2fa))
        .route("/api/me/2fa/off", post(off_2fa))
        .route("/api/me/2fa/recovery", post(recovery_2fa))
        .route("/api/me/sessions", get(my_sessions))
        .route("/api/me/sessions/{id}", axum::routing::delete(end_session))
        .route("/api/me/sessions/others", post(end_other_sessions))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me).put(put_me))
        .route("/api/me/delete", post(delete_me))
        .route("/api/me/password", post(change_own_password))
        .route("/api/users", get(list_users).post(create_user_handler))
        .route("/api/users/{id}", put(update_user).delete(delete_user))
}
