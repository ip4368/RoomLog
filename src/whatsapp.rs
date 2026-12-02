//! WhatsApp notifications and approvals.
//!
//! RoomLog talks to the WhatsApp helper (`whatsapp-helper/`), a small service
//! that links one WhatsApp number the way WhatsApp Web does. That is not an
//! official integration: WhatsApp can ban the number (see its README). So
//! nothing here is essential: every decision can still be made in the app, and
//! the feature is only offered when RoomLog hosts a single church (one banned
//! number must not take out many churches, and church admins must not be able
//! to point the server at arbitrary addresses).
//!
//! What it does:
//! * New requests from the public forms go to staff who opted in: those with
//!   the bookings role for rooms, the AV role for loans. When the request can
//!   simply be approved, they get a poll ("Approve" / "Decline"); otherwise a
//!   message with a link. A vote runs exactly the same checks as the app.
//! * Organisers who ask for it hear when their request is decided.
//! * AV staff can ask a regular group's contact, with a Yes/No poll, to manage
//!   with less; "Yes" records the reductions.
//!
//! Messages are written to `whatsapp_outbox` in the same transaction as the
//! change that caused them, and a background task hands them to the helper,
//! retrying while it's down. Votes come back to `POST /api/whatsapp/events`,
//! signed with the shared webhook secret.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration as StdDuration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{Duration, NaiveDateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;

use crate::api::{self, ApiError, ApiResult, AppState, clean};
use crate::auth::{self, Role, Staff};
use crate::bookings;
use crate::db::{self, fmt_dt, parse_dt};
use crate::engine::Id;
use crate::recurrence::{Recurrence, Rule};
use crate::tenancy::{Church, ChurchDb};

/// Set at startup when this server has a WhatsApp helper. Without one, nothing
/// is queued, even if a church's settings say WhatsApp is on (e.g. a database
/// moved from a self-hosted server to a shared one).
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Wakes the sender when there's something new to send.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub const APPROVE: &str = "Approve";
pub const DECLINE: &str = "Decline";
pub const YES: &str = "Yes, that's fine";
pub const NO: &str = "No, sorry";

/// Give up on a message after this many tries, or this long. Tries back off
/// to one an hour, so it's the day that usually ends it (a helper that's down
/// for a few hours shouldn't lose anything).
const MAX_ATTEMPTS: i64 = 30;
const GIVE_UP_AFTER_HOURS: i64 = 24;
/// How far apart the helper's clock and ours may be for a signed event.
const MAX_CLOCK_SKEW_SECS: i64 = 300;
/// Sent and failed messages are kept this long (for the list in Settings, and
/// so late votes on old polls are still recognised).
const KEEP_DAYS: i64 = 90;

// ------------------------------------------------------------------ helper

/// How to reach the WhatsApp helper. From the environment:
/// `WHATSAPP_HELPER_URL`, `WHATSAPP_HELPER_TOKEN`, `WHATSAPP_WEBHOOK_SECRET`.
pub struct Helper {
    url: String,
    token: String,
    webhook_secret: String,
    /// For sending: generous, as the helper spaces messages a few seconds apart.
    agent: ureq::Agent,
    /// For status checks from the Settings page, which shouldn't hang.
    quick: ureq::Agent,
}

/// Why a message didn't go.
#[derive(Debug, PartialEq)]
pub enum SendError {
    /// Worth trying again (the helper is down, or not connected right now).
    Later(String),
    /// Will never work (e.g. the number isn't on WhatsApp).
    Never(String),
}

impl Helper {
    pub fn new(url: &str, token: &str, webhook_secret: &str) -> Helper {
        // The helper runs next to RoomLog: never go through an HTTP proxy from
        // the environment (Docker often sets one), which couldn't reach it.
        let agent = |secs| {
            ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(StdDuration::from_secs(secs)))
                    .http_status_as_error(false)
                    .proxy(None)
                    .build(),
            )
        };
        Helper {
            url: url.trim().trim_end_matches('/').to_string(),
            token: token.to_string(),
            webhook_secret: webhook_secret.to_string(),
            // Longer than the helper can take (a number lookup plus whatsmeow's own ~75s
            // timeout), so RoomLog doesn't give up on a message that is about to go out.
            agent: agent(180),
            quick: agent(5),
        }
    }

    /// `None` if `WHATSAPP_HELPER_URL` isn't set.
    pub fn from_env() -> Result<Option<Helper>, String> {
        let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let Some(url) = var("WHATSAPP_HELPER_URL") else { return Ok(None) };
        let token = var("WHATSAPP_HELPER_TOKEN").ok_or("Set WHATSAPP_HELPER_TOKEN to the helper's WA_TOKEN")?;
        let secret = var("WHATSAPP_WEBHOOK_SECRET").ok_or("Set WHATSAPP_WEBHOOK_SECRET to the helper's WA_WEBHOOK_SECRET")?;
        if secret.len() < 16 {
            return Err("WHATSAPP_WEBHOOK_SECRET must be at least 16 characters".into());
        }
        Ok(Some(Helper::new(&url, &token, &secret)))
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Vec<u8>), String> {
        let url = format!("{}{path}", self.url);
        let auth = format!("Bearer {}", self.token);
        let agent = if path.starts_with("/send/") { &self.agent } else { &self.quick };
        let resp = match body {
            None if method == "GET" => agent.get(&url).header(header::AUTHORIZATION.as_str(), &auth).call(),
            body => agent
                .post(&url)
                .header(header::AUTHORIZATION.as_str(), &auth)
                .header(header::CONTENT_TYPE.as_str(), "application/json")
                .send(body.cloned().unwrap_or(json!({})).to_string()),
        }
        .map_err(|e| format!("Can't reach the WhatsApp helper at {}: {e}", self.url))?;
        let status = resp.status().as_u16();
        let bytes = resp.into_body().read_to_vec().map_err(|e| e.to_string())?;
        Ok((status, bytes))
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, SendError> {
        let (status, bytes) = self.request(method, path, body).map_err(SendError::Later)?;
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let msg = || v["error"].as_str().map_or_else(|| format!("the helper answered {status}"), String::from);
        match status {
            200..=299 => Ok(v),
            400 => Err(SendError::Never(msg())),
            401 => Err(SendError::Later("the helper refused RoomLog's token: check WHATSAPP_HELPER_TOKEN".into())),
            _ => Err(SendError::Later(msg())),
        }
    }

    /// Sends one message. Returns WhatsApp's message id and the chat it went to.
    pub fn send(&self, to_phone: &str, body: &str, options: Option<&[String]>, reference: &str) -> Result<(String, String), SendError> {
        let reply = match options {
            Some(options) => self.call(
                "POST",
                "/send/poll",
                Some(&json!({ "to": to_phone, "question": body, "options": options, "ref": reference })),
            )?,
            None => self.call("POST", "/send/text", Some(&json!({ "to": to_phone, "text": body })))?,
        };
        let id = reply["id"].as_str().unwrap_or_default().to_string();
        if id.is_empty() {
            return Err(SendError::Later("the helper didn't say what it sent".into()));
        }
        Ok((id, reply["to"].as_str().unwrap_or_default().to_string()))
    }

    pub fn status(&self) -> Result<Value, String> {
        self.call("GET", "/status", None).map_err(|e| match e {
            SendError::Later(m) | SendError::Never(m) => m,
        })
    }

    fn qr_png(&self) -> Result<Vec<u8>, String> {
        match self.request("GET", "/qr.png", None)? {
            (200, bytes) => Ok(bytes),
            (404, _) => Err("There's no code to scan: the number is already linked, or the helper is still starting".into()),
            (status, _) => Err(format!("the helper answered {status}")),
        }
    }

    fn unlink(&self) -> Result<(), String> {
        self.call("POST", "/logout", None).map(|_| ()).map_err(|e| match e {
            SendError::Later(m) | SendError::Never(m) => m,
        })
    }

    /// Checks a webhook call really came from the helper: `X-RoomLog-Signature`
    /// is `sha256=` + hex HMAC-SHA256 of `<X-RoomLog-Timestamp>.<body>`.
    pub fn verify(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> bool {
        let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
        let Ok(ts) = get("x-roomlog-timestamp").parse::<i64>() else { return false };
        if (now_unix - ts).abs() > MAX_CLOCK_SKEW_SECS {
            return false;
        }
        let Some(sig) = get("x-roomlog-signature").strip_prefix("sha256=").and_then(from_hex) else { return false };
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(self.webhook_secret.as_bytes()) else { return false };
        mac.update(ts.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        mac.verify_slice(&sig).is_ok()
    }
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

// ---------------------------------------------------------------- settings

/// A church's WhatsApp settings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    /// Tell staff with the bookings role about new room booking requests.
    pub notify_bookings: bool,
    /// Tell staff with the AV role about new loan requests.
    pub notify_loans: bool,
    /// Offer organisers updates on WhatsApp.
    pub organiser_updates: bool,
    /// Country calling code for numbers written without one, e.g. "44".
    pub country_code: String,
    /// Where RoomLog is, for links in messages, e.g. "https://rooms.example.org".
    pub public_url: String,
}

fn flag(conn: &Connection, key: &str, default: bool) -> rusqlite::Result<bool> {
    Ok(db::get_setting(conn, key)?.map_or(default, |v| v == "1"))
}

pub fn settings(conn: &Connection) -> rusqlite::Result<Settings> {
    Ok(Settings {
        enabled: flag(conn, "whatsapp_enabled", false)?,
        notify_bookings: flag(conn, "whatsapp_notify_bookings", true)?,
        notify_loans: flag(conn, "whatsapp_notify_loans", true)?,
        organiser_updates: flag(conn, "whatsapp_organiser_updates", true)?,
        country_code: db::get_setting(conn, "whatsapp_country_code")?.unwrap_or_default(),
        public_url: db::get_setting(conn, "public_url")?.unwrap_or_default(),
    })
}

/// Is WhatsApp on for this church (and possible on this server)?
pub fn is_on(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(ACTIVE.load(Ordering::Relaxed) && flag(conn, "whatsapp_enabled", false)?)
}

/// Should the public forms offer updates on WhatsApp?
pub fn organiser_updates_on(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(is_on(conn)? && flag(conn, "whatsapp_organiser_updates", true)?)
}

fn link(s: &Settings, path: &str) -> String {
    if s.public_url.is_empty() { String::new() } else { format!("{}{path}", s.public_url) }
}

// ----------------------------------------------------------- phone numbers

/// Turns a phone number as people write it into international form
/// ("+447700900123"). Numbers starting with a single 0 are local: they get
/// `country_code` instead of the 0 (right for most of the world, though not,
/// e.g., Italy: there, write numbers with +39).
pub fn normalize_phone(raw: &str, country_code: &str) -> Result<String, String> {
    let mut digits = String::new();
    let mut plus = false;
    // "+44 (0)7700 900123": the (0) is only dialled from inside the country.
    let trimmed = raw.trim();
    let written = if trimmed.starts_with('+') || trimmed.starts_with("00") { trimmed.replacen("(0)", "", 1) } else { trimmed.to_string() };
    for c in written.chars() {
        match c {
            '0'..='9' => digits.push(c),
            '+' if digits.is_empty() && !plus => plus = true,
            ' ' | '-' | '.' | '(' | ')' => {}
            _ => return Err(format!("\"{raw}\" isn't a phone number")),
        }
    }
    let international = if plus {
        digits
    } else if let Some(rest) = digits.strip_prefix("00") {
        rest.to_string()
    } else if let Some(rest) = digits.strip_prefix('0') {
        if country_code.is_empty() {
            return Err(format!(
                "Write \"{raw}\" with its country code (e.g. +44 7700 900123), or set the country code in Settings → WhatsApp"
            ));
        }
        format!("{country_code}{rest}")
    } else {
        return Err(format!("Write \"{raw}\" with its country code, e.g. +44 7700 900123"));
    };
    if !(7..=15).contains(&international.len()) || international.starts_with('0') {
        return Err(format!("\"{raw}\" isn't a valid phone number"));
    }
    Ok(format!("+{international}"))
}

/// For storing a staff member's number: "" stays "", anything else must be a
/// usable number.
pub fn clean_phone(conn: &Connection, raw: &str) -> Result<String, ApiError> {
    let raw = clean(raw, "Phone")?;
    if raw.is_empty() {
        return Ok(raw);
    }
    normalize_phone(&raw, &settings(conn)?.country_code).map_err(ApiError::bad)
}

// ------------------------------------------------------------------ outbox

#[derive(Default)]
struct Msg<'a> {
    to: &'a str,
    body: String,
    /// Makes it a poll.
    options: Option<&'a [&'a str]>,
    /// What a poll decides: "booking", "loan" or "ask".
    purpose: &'a str,
    target_id: Option<Id>,
    user_id: Option<Id>,
    group_id: Option<Id>,
    payload: String,
    /// For polls: the version of the request they were about, see [`request_version`].
    target_version: String,
}

fn queue(conn: &Connection, m: Msg) -> rusqlite::Result<()> {
    let options = m.options.map(|o| serde_json::to_string(o).unwrap_or_default());
    let body = match m.options {
        // WhatsApp allows 255 characters in a poll question.
        Some(_) => truncate(&m.body, 250),
        None => truncate(&m.body, 4000),
    };
    let ts = fmt_dt(utc_now());
    conn.execute(
        "INSERT INTO whatsapp_outbox(to_phone, body, options, purpose, target_id, user_id, group_id, payload,
                                     target_version, next_attempt_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
        params![m.to, body, options, m.purpose, m.target_id, m.user_id, m.group_id, m.payload, m.target_version, ts],
    )?;
    WAKE.notify_one();
    Ok(())
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn utc_now() -> NaiveDateTime {
    Utc::now().naive_utc()
}

struct Recipient {
    user_id: Id,
    phone: String,
}

/// Staff who opted in to WhatsApp and can decide `role` requests.
fn staff_for(conn: &Connection, role: Role) -> rusqlite::Result<Vec<Recipient>> {
    let mut stmt =
        conn.prepare("SELECT id, phone, roles FROM users WHERE active = 1 AND whatsapp = 1 AND phone <> '' ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (user_id, phone, roles) = row?;
        if auth::roles_allow(&roles, role) {
            out.push(Recipient { user_id, phone });
        }
    }
    Ok(out)
}

fn church_name(conn: &Connection) -> rusqlite::Result<String> {
    Ok(db::get_settings(conn)?.church_name)
}

/// "Sat 14 Dec 2026, 10:00–12:00", or "Every Sunday 10:00–12:00, from Sun 14 Dec 2026".
pub fn describe_rule(rule: &Rule) -> String {
    let start = rule.start_date.and_time(rule.start_time);
    let end = start + Duration::minutes(rule.duration_minutes);
    // Ending at midnight still reads as one day: "Sat 14 Dec 2026, 20:00–00:00".
    let same_day = end.date() == start.date() || (end - start < Duration::days(1) && end.time() == chrono::NaiveTime::MIN);
    match rule.recurrence {
        Recurrence::None if same_day => format!("{}–{}", start.format("%a %-d %b %Y, %H:%M"), end.format("%H:%M")),
        Recurrence::None => format!("{} to {}", start.format("%a %-d %b %Y %H:%M"), end.format("%a %-d %b %H:%M")),
        _ => format!("{}, from {}", rule.describe(), start.format("%a %-d %b %Y")),
    }
}

fn when(dt: NaiveDateTime) -> String {
    dt.format("%a %-d %b %H:%M").to_string()
}

fn with_link(text: String, url: &str) -> String {
    if url.is_empty() { text } else { format!("{text}\n{url}") }
}

/// Identifies one version of a booking or loan: its token (unique for ever, unlike the id,
/// which SQLite can hand to a new request after the newest one is deleted) and when it last
/// changed (any edit, decision or move back to pending). `None` if it no longer exists.
fn request_version(conn: &Connection, purpose: &str, id: Id) -> rusqlite::Result<Option<(String, String)>> {
    let table = if purpose == "booking" { "bookings" } else { "loans" };
    conn.query_row(&format!("SELECT token, updated_at FROM {table} WHERE id = ?1"), [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
}

fn version_string(conn: &Connection, purpose: &str, id: Id) -> rusqlite::Result<String> {
    Ok(request_version(conn, purpose, id)?.map(|(token, at)| format!("{token}|{at}")).unwrap_or_default())
}

/// A new room booking request came in from the public form.
pub fn booking_requested(conn: &Connection, id: Id, clashes: usize) -> Result<(), ApiError> {
    if !is_on(conn)? {
        return Ok(());
    }
    let s = settings(conn)?;
    if !s.notify_bookings {
        return Ok(());
    }
    let b = bookings::brief(conn, id)?;
    let mut text = format!("📅 New room booking request #{id}\n{}, {}\n{}: {}", b.title, b.organiser, b.room, b.when);
    if clashes > 0 {
        let dates = if clashes == 1 { "1 date clashes".to_string() } else { format!("{clashes} dates clash") };
        text.push_str(&format!("\n⚠️ {dates} with something already in the room. Please decide in RoomLog."));
    }
    let text = with_link(text, &link(&s, &format!("/admin/bookings/{id}")));
    let question = format!("Approve booking #{id}: {} ({}, {})?", b.title, b.room, b.when);
    let version = version_string(conn, "booking", id)?;
    for r in staff_for(conn, Role::Bookings)? {
        queue(conn, Msg { to: &r.phone, body: text.clone(), user_id: Some(r.user_id), ..Msg::default() })?;
        if clashes == 0 {
            queue(conn, Msg {
                to: &r.phone,
                body: question.clone(),
                options: Some(&[APPROVE, DECLINE]),
                purpose: "booking",
                target_id: Some(id),
                user_id: Some(r.user_id),
                target_version: version.clone(),
                ..Msg::default()
            })?;
        }
    }
    Ok(())
}

/// A new loan request came in from the public form. `available`: everything
/// can be lent as asked, so it can be approved from WhatsApp.
pub fn loan_requested(conn: &Connection, id: Id, available: bool) -> Result<(), ApiError> {
    if !is_on(conn)? {
        return Ok(());
    }
    let s = settings(conn)?;
    if !s.notify_loans {
        return Ok(());
    }
    let l = api::loan_brief(conn, id)?;
    let mut text = format!(
        "🎤 New equipment loan request #{id}\n{}\n{} → {}\n{}",
        l.name,
        when(l.pickup_at),
        when(l.return_at),
        l.items
    );
    text.push_str(if available {
        "\n✅ Everything can be lent without affecting church events."
    } else {
        "\n⚠️ Not everything is available. Please decide in RoomLog, which shows who to ask."
    });
    let text = with_link(text, &link(&s, &format!("/admin/loans/{id}")));
    let question = format!("Approve loan #{id}: {} ({} → {})?", l.name, when(l.pickup_at), when(l.return_at));
    let version = version_string(conn, "loan", id)?;
    for r in staff_for(conn, Role::Av)? {
        queue(conn, Msg { to: &r.phone, body: text.clone(), user_id: Some(r.user_id), ..Msg::default() })?;
        if available {
            queue(conn, Msg {
                to: &r.phone,
                body: question.clone(),
                options: Some(&[APPROVE, DECLINE]),
                purpose: "loan",
                target_id: Some(id),
                user_id: Some(r.user_id),
                target_version: version.clone(),
                ..Msg::default()
            })?;
        }
    }
    Ok(())
}

/// Organiser's number, if they asked for updates and it's usable.
fn organiser_phone(s: &Settings, wanted: bool, phone: &str) -> Option<String> {
    if !wanted || !s.organiser_updates {
        return None;
    }
    match normalize_phone(phone, &s.country_code) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::info!("not sending a WhatsApp update: {e}");
            None
        }
    }
}

fn with_message(text: String, message: &str) -> String {
    if message.is_empty() { text } else { format!("{text}\n\nMessage from us: {message}") }
}

/// A booking was approved, declined or cancelled by staff: tell the organiser
/// if they asked.
pub fn booking_update(conn: &Connection, id: Id) -> Result<(), ApiError> {
    if !is_on(conn)? {
        return Ok(());
    }
    let s = settings(conn)?;
    let b = bookings::brief(conn, id)?;
    if b.restricted {
        return Ok(());
    }
    let Some(to) = organiser_phone(&s, b.whatsapp_updates, &b.phone) else { return Ok(()) };
    let what = format!("your room booking \"{}\" ({}, {})", b.title, b.room, b.when);
    let text = match b.status.as_str() {
        "approved" => format!("✅ {}: {what} is approved.", church_name(conn)?),
        "declined" => format!("{}: sorry, {what} couldn't be approved.", church_name(conn)?),
        "cancelled" => format!("{}: {what} has been cancelled.", church_name(conn)?),
        _ => return Ok(()),
    };
    let text = with_link(with_message(text, &b.message), &link(&s, &format!("/booking/{}", b.token)));
    queue(conn, Msg { to: &to, body: text, ..Msg::default() })?;
    Ok(())
}

/// A loan was approved, declined or cancelled by staff: tell the organiser if
/// they asked.
pub fn loan_update(conn: &Connection, id: Id) -> Result<(), ApiError> {
    if !is_on(conn)? {
        return Ok(());
    }
    let s = settings(conn)?;
    let l = api::loan_brief(conn, id)?;
    if l.restricted {
        return Ok(());
    }
    let Some(to) = organiser_phone(&s, l.whatsapp_updates, &l.phone) else { return Ok(()) };
    let what = format!("your request to borrow equipment ({} → {})", when(l.pickup_at), when(l.return_at));
    let text = match l.status.as_str() {
        "approved" => format!("✅ {}: {what} is approved. The link shows where to collect everything.", church_name(conn)?),
        "declined" => format!("{}: sorry, {what} couldn't be approved.", church_name(conn)?),
        "cancelled" => format!("{}: {what} has been cancelled.", church_name(conn)?),
        _ => return Ok(()),
    };
    let text = with_link(with_message(text, &l.message), &link(&s, &format!("/status/{}", l.token)));
    queue(conn, Msg { to: &to, body: text, ..Msg::default() })?;
    Ok(())
}

// ------------------------------------------------------------------ sender

/// Starts the background task that hands queued messages to the helper.
pub fn start(db: Arc<ChurchDb>, helper: Arc<Helper>) {
    ACTIVE.store(true, Ordering::Relaxed);
    tokio::spawn(async move {
        loop {
            let (db2, helper2) = (db.clone(), helper.clone());
            if let Err(e) = tokio::task::spawn_blocking(move || send_due(&db2, &helper2)).await {
                tracing::error!("WhatsApp sender failed: {e}");
            }
            // New messages wake us; failed ones are retried on a timer.
            let _ = tokio::time::timeout(StdDuration::from_secs(30), WAKE.notified()).await;
        }
    });
}

struct Outgoing {
    id: Id,
    to: String,
    body: String,
    options: Option<Vec<String>>,
    attempts: i64,
    created_at: NaiveDateTime,
}

/// Sends everything that's due. Blocking: the database lock is only held
/// between sends, never while waiting for the helper.
pub fn send_due(db: &ChurchDb, helper: &Helper) {
    loop {
        let batch = {
            let conn = db.conn();
            match due(&conn) {
                Ok(b) => b,
                Err(e) => {
                    tracing::error!("reading the WhatsApp outbox: {e}");
                    return;
                }
            }
        };
        if batch.is_empty() {
            break;
        }
        for m in batch {
            let reference = format!("outbox:{}", m.id);
            let result = helper.send(&m.to, &m.body, m.options.as_deref(), &reference);
            let conn = db.conn();
            if let Err(e) = record(&conn, &m, result) {
                tracing::error!("recording a WhatsApp message: {e}");
                return;
            }
        }
    }
    let conn = db.conn();
    let cutoff = fmt_dt(utc_now() - Duration::days(KEEP_DAYS));
    if let Err(e) = conn.execute("DELETE FROM whatsapp_outbox WHERE status <> 'pending' AND created_at < ?1", [cutoff]) {
        tracing::warn!("tidying the WhatsApp outbox: {e}");
    }
}

fn due(conn: &Connection) -> rusqlite::Result<Vec<Outgoing>> {
    if !flag(conn, "whatsapp_enabled", false)? {
        return Ok(vec![]);
    }
    let mut stmt = conn.prepare(
        "SELECT id, to_phone, body, options, attempts, created_at FROM whatsapp_outbox
         WHERE status = 'pending' AND next_attempt_at <= ?1 ORDER BY id LIMIT 20",
    )?;
    let rows = stmt.query_map([fmt_dt(utc_now())], |r| {
        Ok(Outgoing {
            id: r.get(0)?,
            to: r.get(1)?,
            body: r.get(2)?,
            options: r.get::<_, Option<String>>(3)?.and_then(|o| serde_json::from_str(&o).ok()),
            attempts: r.get(4)?,
            created_at: parse_dt(&r.get::<_, String>(5)?).unwrap_or_default(),
        })
    })?;
    rows.collect()
}

fn record(conn: &Connection, m: &Outgoing, result: Result<(String, String), SendError>) -> rusqlite::Result<()> {
    let now = utc_now();
    let attempts = m.attempts + 1;
    match result {
        Ok((message_id, chat)) => {
            conn.execute(
                "UPDATE whatsapp_outbox SET status = 'sent', attempts = ?1, message_id = ?2, chat = ?3, sent_at = ?4,
                 last_error = '' WHERE id = ?5",
                params![attempts, message_id, chat, fmt_dt(now), m.id],
            )?;
        }
        Err(e) => {
            let (error, retry) = match e {
                SendError::Later(e) => (e, true),
                SendError::Never(e) => (e, false),
            };
            let too_old = now - m.created_at > Duration::hours(GIVE_UP_AFTER_HOURS);
            if retry && attempts < MAX_ATTEMPTS && !too_old {
                // 1, 2, 4, … minutes, at most an hour.
                let wait = Duration::minutes((1_i64 << (attempts - 1).min(6)).min(60));
                tracing::warn!("WhatsApp message {} not sent, trying again in {wait}: {error}", m.id);
                conn.execute(
                    "UPDATE whatsapp_outbox SET attempts = ?1, next_attempt_at = ?2, last_error = ?3 WHERE id = ?4",
                    params![attempts, fmt_dt(now + wait), error, m.id],
                )?;
            } else {
                tracing::warn!("WhatsApp message {} not sent, giving up: {error}", m.id);
                conn.execute(
                    "UPDATE whatsapp_outbox SET status = 'failed', attempts = ?1, last_error = ?2 WHERE id = ?3",
                    params![attempts, error, m.id],
                )?;
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ events

/// `POST /api/whatsapp/events`: what the helper heard back.
async fn events(State(st): State<AppState>, church: Church, headers: HeaderMap, body: Bytes) -> Response {
    let Some(helper) = &st.whatsapp else {
        return ApiError::not_found().into_response();
    };
    if !helper.verify(&headers, &body, Utc::now().timestamp()) {
        tracing::warn!("ignored a WhatsApp event with a missing or wrong signature");
        return ApiError::unauthorized_msg("Bad signature").into_response();
    }
    let Ok(ev) = serde_json::from_slice::<Value>(&body) else {
        return ApiError::bad("Not JSON").into_response();
    };
    let mut conn = church.conn();
    match handle_event(&mut conn, &ev) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        // Only our own failures: the helper will try again.
        Err(e) => {
            tracing::error!("handling a WhatsApp event: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response()
        }
    }
}

pub fn handle_event(conn: &mut Connection, ev: &Value) -> Result<(), ApiError> {
    let at = fmt_dt(utc_now());
    match ev["type"].as_str().unwrap_or("") {
        "poll_vote" => handle_vote(conn, ev),
        "connected" => {
            conn.execute("DELETE FROM settings WHERE key = 'whatsapp_problem'", [])?;
            Ok(())
        }
        "logged_out" => {
            let problem = format!("{at}|The number was unlinked from RoomLog (or banned). Link it again under Settings → WhatsApp.");
            db::set_setting(conn, "whatsapp_problem", &problem)?;
            Ok(())
        }
        "temporary_ban" => {
            let mins = ev["expires_in_seconds"].as_i64().unwrap_or(0) / 60;
            let problem = format!(
                "{at}|WhatsApp temporarily blocked the number{}. Messages will wait until then; consider sending fewer.",
                if mins > 0 { format!(" for about {mins} minutes") } else { String::new() }
            );
            db::set_setting(conn, "whatsapp_problem", &problem)?;
            Ok(())
        }
        // Text replies and reactions: nothing to act on yet.
        _ => Ok(()),
    }
}

struct Poll {
    id: Id,
    to: String,
    purpose: String,
    target_id: Id,
    user_id: Option<Id>,
    group_id: Option<Id>,
    payload: String,
    answer: String,
    target_version: String,
}

impl Poll {
    /// The token of the request this poll was about.
    fn token(&self) -> &str {
        self.target_version.split_once('|').map_or("", |(token, _)| token)
    }
}

fn reply(conn: &Connection, to: &str, text: String) -> rusqlite::Result<()> {
    queue(conn, Msg { to, body: text, ..Msg::default() })
}

/// Records the first answer to a poll; later votes that changed nothing don't replace it.
/// If RoomLog was still going to resend the poll (it never heard back that the first one
/// went out), the vote shows it did: don't send it again.
fn mark_answered(conn: &Connection, poll: &Poll, answer: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE whatsapp_outbox SET answer = ?1, answered_at = ?2,
                status = CASE status WHEN 'pending' THEN 'sent' ELSE status END
         WHERE id = ?3 AND answer = ''",
        params![answer, fmt_dt(utc_now()), poll.id],
    )?;
    Ok(())
}

fn handle_vote(conn: &mut Connection, ev: &Value) -> Result<(), ApiError> {
    // We only send polls to people, never into group chats.
    if ev["is_group"].as_bool().unwrap_or(false) {
        return Ok(());
    }
    let poll_id = ev["poll_id"].as_str().unwrap_or("");
    // Our own reference to the outbox row, handed back by the helper. It finds the poll
    // even if RoomLog never heard the message id back (e.g. it gave up waiting just as the
    // poll went out, and sent another).
    let row: Id = ev["ref"].as_str().and_then(|r| r.strip_prefix("outbox:")).and_then(|r| r.parse().ok()).unwrap_or(0);
    // An empty choice means they took their vote back: nothing to undo.
    let Some(choice) = ev["options"].as_array().and_then(|o| o.first()).and_then(Value::as_str) else { return Ok(()) };
    let poll = conn
        .query_row(
            "SELECT id, to_phone, purpose, target_id, user_id, group_id, payload, answer, target_version FROM whatsapp_outbox
             WHERE (message_id = ?1 OR id = ?2) AND options IS NOT NULL
             ORDER BY message_id = ?1 DESC LIMIT 1",
            params![poll_id, row],
            |r| {
                Ok(Poll {
                    id: r.get(0)?,
                    to: r.get(1)?,
                    purpose: r.get(2)?,
                    target_id: r.get::<_, Option<Id>>(3)?.unwrap_or(0),
                    user_id: r.get(4)?,
                    group_id: r.get(5)?,
                    payload: r.get(6)?,
                    answer: r.get(7)?,
                    target_version: r.get(8)?,
                })
            },
        )
        .optional()?;
    let Some(poll) = poll else { return Ok(()) };
    match poll.purpose.as_str() {
        "booking" | "loan" => staff_vote(conn, &poll, choice),
        "ask" => group_answer(conn, &poll, choice, ev["sender_name"].as_str().unwrap_or("")),
        _ => Ok(()),
    }
}

/// A poll goes to one person in a private chat, so only they can vote on it.
/// Their account must still be active and able to decide.
fn staff_vote(conn: &mut Connection, poll: &Poll, choice: &str) -> Result<(), ApiError> {
    // The helper delivers each vote at least once: if RoomLog handled it but the answer
    // didn't reach the helper, the same vote comes again. Already dealt with.
    if poll.answer == choice {
        return Ok(());
    }
    let role = if poll.purpose == "booking" { Role::Bookings } else { Role::Av };
    let user: Option<(String, String, bool)> = match poll.user_id {
        Some(u) => conn
            .query_row("SELECT display_name, roles, active FROM users WHERE id = ?1", [u], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?,
        None => None,
    };
    let s = settings(conn)?;
    let Some((name, _, _)) = user.filter(|(_, roles, active)| *active && auth::roles_allow(roles, role)) else {
        reply(conn, &poll.to, "Sorry, your RoomLog account can't decide this. Please ask the church office.".into())?;
        return Ok(());
    };
    let by = format!("{name} (WhatsApp)");
    let (noun, path) = if poll.purpose == "booking" { ("Booking", "bookings") } else { ("Loan", "loans") };
    let id = poll.target_id;
    let url = link(&s, &format!("/admin/{path}/{id}"));
    let (status, decided_by, label) = if poll.purpose == "booking" {
        let b = bookings::brief(conn, id);
        match b {
            Ok(b) => (b.status, b.decided_by, b.title),
            Err(_) => ("deleted".into(), String::new(), String::new()),
        }
    } else {
        match api::loan_brief(conn, id) {
            Ok(l) => (l.status, l.decided_by, l.name),
            Err(_) => ("deleted".into(), String::new(), String::new()),
        }
    };
    // The id may now belong to a different request (the one asked about was deleted).
    let current = request_version(conn, &poll.purpose, id)?;
    if current.as_ref().is_none_or(|(token, _)| token != poll.token()) {
        reply(conn, &poll.to, format!("{noun} #{id} from this poll has been deleted, so nothing was changed."))?;
        mark_answered(conn, poll, choice)?;
        return Ok(());
    }
    if status != "pending" {
        let who = if decided_by.is_empty() { String::new() } else { format!(" by {decided_by}") };
        reply(conn, &poll.to, format!("{noun} #{id} was already {status}{who}, so nothing was changed."))?;
        mark_answered(conn, poll, choice)?;
        return Ok(());
    }
    // Edited, or decided and moved back to pending, since the poll went out: the poll may
    // describe something else now, so it can't decide it.
    if current.is_some_and(|(token, at)| format!("{token}|{at}") != poll.target_version) {
        reply(
            conn,
            &poll.to,
            with_link(format!("{noun} #{id} has changed since this poll was sent, so nothing was changed. Please decide in RoomLog."), &url),
        )?;
        mark_answered(conn, poll, choice)?;
        return Ok(());
    }
    let result = match (poll.purpose.as_str(), choice) {
        ("booking", APPROVE) => bookings::approve_booking(conn, id, &bookings::ApproveIn::default(), &by).map(|_| ()),
        ("booking", DECLINE) => bookings::decline(conn, id, &by),
        ("loan", APPROVE) => api::approve_loan_as(conn, id, &api::ApproveIn::default(), &by),
        ("loan", DECLINE) => api::decline_loan(conn, id, &by),
        _ => return Ok(()),
    };
    match result {
        Ok(()) => {
            mark_answered(conn, poll, choice)?;
            let text = if choice == APPROVE {
                format!("✅ Approved {} #{id} ({label}). Thank you!", noun.to_lowercase())
            } else {
                format!(
                    "Declined {} #{id} ({label}). If you'd like to tell the organiser why, add a message in RoomLog.",
                    noun.to_lowercase()
                )
            };
            reply(conn, &poll.to, with_link(text, &url))?;
        }
        Err(e) if e.is_server_error() => return Err(e),
        Err(e) => {
            let verb = if choice == APPROVE { "approve" } else { "decline" };
            reply(conn, &poll.to, with_link(format!("Couldn't {verb} {} #{id} here: {e}. Please decide in RoomLog.", noun.to_lowercase()), &url))?;
        }
    }
    Ok(())
}

/// One date a group is asked to manage with less on.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AskLine {
    pub event_id: Id,
    pub occurrence_start: String,
    pub kind_id: Option<Id>,
    pub type_id: Option<Id>,
    pub reduce_to: i64,
}

fn group_answer(conn: &mut Connection, poll: &Poll, choice: &str, sender_name: &str) -> Result<(), ApiError> {
    if !poll.answer.is_empty() {
        if poll.answer != choice {
            reply(conn, &poll.to, "Thanks! We already have your earlier answer. If something has changed, please contact the AV team.".into())?;
        }
        return Ok(());
    }
    let s = settings(conn)?;
    let loan_id = poll.target_id;
    let group: String = match poll.group_id {
        Some(g) => conn.query_row("SELECT name FROM groups WHERE id = ?1", [g], |r| r.get(0)).optional()?.unwrap_or_default(),
        None => String::new(),
    };
    let group = if group.is_empty() { "The group".to_string() } else { group };
    // A different token: the loan asked about was deleted and its id reused.
    let same_loan = request_version(conn, "loan", loan_id)?.is_some_and(|(token, _)| token == poll.token());
    let Some(loan) = api::loan_brief(conn, loan_id)
        .ok()
        .filter(|l| same_loan && matches!(l.status.as_str(), "pending" | "approved"))
    else {
        mark_answered(conn, poll, choice)?;
        reply(conn, &poll.to, "Thank you! That request has since been closed, so nothing more is needed.".into())?;
        return Ok(());
    };
    let url = link(&s, &format!("/admin/loans/{loan_id}"));
    let staff_text = match choice {
        YES => {
            let asks: Vec<AskLine> = serde_json::from_str(&poll.payload).unwrap_or_default();
            let who = if sender_name.is_empty() { group.clone() } else { format!("{sender_name}, {group}") };
            let note = format!("Agreed on WhatsApp ({who}) for loan #{loan_id}");
            let tx = conn.transaction()?;
            let mut recorded = 0;
            for a in &asks {
                let Some(start) = parse_dt(&a.occurrence_start) else { continue };
                match api::insert_override(&tx, a.event_id, start, a.kind_id, a.type_id, a.reduce_to, &note, Some(loan_id)) {
                    Ok(_) => recorded += 1,
                    Err(e) if e.is_server_error() => return Err(e),
                    // The event changed since we asked; staff will see what's left.
                    Err(e) => tracing::info!("not recording an agreed reduction: {e}"),
                }
            }
            // With the reductions, so a retried event can't record them twice.
            mark_answered(&tx, poll, choice)?;
            tx.commit()?;
            reply(conn, &poll.to, "Thank you! We've noted that.".into())?;
            let missed = asks.len() - recorded;
            let extra = if missed > 0 { format!(" ({missed} date(s) had changed and weren't recorded)") } else { String::new() };
            format!("👍 {group} agreed to manage with less for loan #{loan_id} ({}){extra}.", loan.name)
        }
        NO => {
            mark_answered(conn, poll, choice)?;
            reply(conn, &poll.to, "No problem, thanks for letting us know.".into())?;
            format!("👎 {group} can't manage with less for loan #{loan_id} ({}).", loan.name)
        }
        _ => return Ok(()),
    };
    if s.notify_loans {
        for r in staff_for(conn, Role::Av)? {
            queue(conn, Msg { to: &r.phone, body: with_link(staff_text.clone(), &url), user_id: Some(r.user_id), ..Msg::default() })?;
        }
    }
    Ok(())
}

// ----------------------------------------------------------- admin and staff

fn helper_or_404(st: &AppState) -> Result<&Arc<Helper>, ApiError> {
    st.whatsapp.as_ref().ok_or_else(|| ApiError::not_found_msg("WhatsApp isn't set up on this server"))
}

#[derive(Serialize)]
struct OutboxRow {
    id: Id,
    to_phone: String,
    body: String,
    poll: bool,
    status: String,
    attempts: i64,
    last_error: String,
    answer: String,
    created_at: String,
    sent_at: Option<String>,
}

/// `GET /api/whatsapp`: whether WhatsApp is available and on; for admins also
/// the settings, the helper's state and recent messages.
async fn overview(State(st): State<AppState>, staff: Staff, church: Church) -> ApiResult<Value> {
    let available = st.whatsapp.is_some();
    let (s, problem, counts, recent) = {
        let conn = church.conn();
        let s = settings(&conn)?;
        let problem = db::get_setting(&conn, "whatsapp_problem")?.unwrap_or_default();
        let counts: (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(status = 'pending'), 0), COALESCE(SUM(status = 'failed'), 0) FROM whatsapp_outbox",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, to_phone, body, options IS NOT NULL, status, attempts, last_error, answer, created_at, sent_at
             FROM whatsapp_outbox ORDER BY id DESC LIMIT 30",
        )?;
        let recent: Vec<OutboxRow> = stmt
            .query_map([], |r| {
                Ok(OutboxRow {
                    id: r.get(0)?,
                    to_phone: r.get(1)?,
                    body: r.get(2)?,
                    poll: r.get(3)?,
                    status: r.get(4)?,
                    attempts: r.get(5)?,
                    last_error: r.get(6)?,
                    answer: r.get(7)?,
                    created_at: r.get(8)?,
                    sent_at: r.get(9)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        (s, problem, counts, recent)
    };
    let on = available && s.enabled;
    if !staff.has(Role::Admin) {
        return Ok(Json(json!({ "available": available, "enabled": on })));
    }
    // Asking the helper may take a moment; the database isn't locked meanwhile.
    let helper = match &st.whatsapp {
        Some(h) => {
            let h = h.clone();
            match tokio::task::spawn_blocking(move || h.status()).await {
                Ok(Ok(v)) => json!({ "ok": true, "linked": v["linked"], "connected": v["connected"], "logged_in": v["logged_in"],
                                     "phone": v["phone"], "waiting_for_scan": v["qr"].is_string() }),
                Ok(Err(e)) => json!({ "ok": false, "error": e }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            }
        }
        None => Value::Null,
    };
    let (problem_at, problem) = problem.split_once('|').map_or((String::new(), problem.clone()), |(a, b)| (a.into(), b.into()));
    Ok(Json(json!({
        "available": available,
        "enabled": on,
        "settings": s,
        "helper": helper,
        "problem": problem,
        "problem_at": problem_at,
        "pending": counts.0,
        "failed": counts.1,
        "recent": recent,
    })))
}

async fn put_settings(State(st): State<AppState>, staff: Staff, church: Church, Json(b): Json<Settings>) -> ApiResult<Settings> {
    staff.require(Role::Admin)?;
    if b.enabled {
        helper_or_404(&st)?;
    }
    let country_code = b.country_code.trim().trim_start_matches('+').to_string();
    if !country_code.is_empty() && (country_code.len() > 4 || !country_code.bytes().all(|c| c.is_ascii_digit()) || country_code.starts_with('0')) {
        return Err(ApiError::bad("The country code is digits only, e.g. 44 for the UK or 1 for the US"));
    }
    let public_url = b.public_url.trim().trim_end_matches('/').to_string();
    if !public_url.is_empty() && !(public_url.starts_with("https://") || public_url.starts_with("http://")) {
        return Err(ApiError::bad("RoomLog's address should start with https://"));
    }
    let conn = church.conn();
    let bit = |v: bool| if v { "1" } else { "0" };
    db::set_setting(&conn, "whatsapp_enabled", bit(b.enabled))?;
    db::set_setting(&conn, "whatsapp_notify_bookings", bit(b.notify_bookings))?;
    db::set_setting(&conn, "whatsapp_notify_loans", bit(b.notify_loans))?;
    db::set_setting(&conn, "whatsapp_organiser_updates", bit(b.organiser_updates))?;
    db::set_setting(&conn, "whatsapp_country_code", &country_code)?;
    db::set_setting(&conn, "public_url", &clean(&public_url, "Address")?)?;
    if b.enabled {
        WAKE.notify_one();
    }
    Ok(Json(settings(&conn)?))
}

/// The code to scan to link the number, as a PNG.
async fn qr(State(st): State<AppState>, staff: Staff) -> Result<Response, ApiError> {
    staff.require(Role::Admin)?;
    let helper = helper_or_404(&st)?.clone();
    let png = tokio::task::spawn_blocking(move || helper.qr_png())
        .await
        .map_err(|e| ApiError::unavailable(e.to_string()))?
        .map_err(ApiError::unavailable)?;
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-store")], png).into_response())
}

async fn unlink(State(st): State<AppState>, staff: Staff) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let helper = helper_or_404(&st)?.clone();
    tokio::task::spawn_blocking(move || helper.unlink())
        .await
        .map_err(|e| ApiError::unavailable(e.to_string()))?
        .map_err(ApiError::unavailable)?;
    Ok(Json(json!({ "ok": true })))
}

/// Sends a test message to the admin's own number.
async fn test_message(State(st): State<AppState>, staff: Staff, church: Church) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    helper_or_404(&st)?;
    let conn = church.conn();
    if !is_on(&conn)? {
        return Err(ApiError::conflict("Turn WhatsApp on first", None));
    }
    let phone: String = conn.query_row("SELECT phone FROM users WHERE id = ?1", [staff.id], |r| r.get(0))?;
    if phone.is_empty() {
        return Err(ApiError::bad("Add your WhatsApp number under \"Your account\" first"));
    }
    let text = format!("👋 Test message from {} RoomLog. WhatsApp messages are working.", church_name(&conn)?);
    queue(&conn, Msg { to: &phone, body: text, user_id: Some(staff.id), ..Msg::default() })?;
    Ok(Json(json!({ "ok": true, "to": phone })))
}

#[derive(Deserialize)]
struct RetryIn {
    #[serde(default)]
    id: Option<Id>,
}

/// Tries failed messages again (one, or all).
async fn retry(staff: Staff, church: Church, Json(b): Json<RetryIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let ts = fmt_dt(utc_now());
    let n = conn.execute(
        "UPDATE whatsapp_outbox SET status = 'pending', attempts = 0, next_attempt_at = ?1, created_at = ?1
         WHERE status = 'failed' AND (?2 IS NULL OR id = ?2)",
        params![ts, b.id],
    )?;
    WAKE.notify_one();
    Ok(Json(json!({ "ok": true, "retrying": n })))
}

#[derive(Deserialize)]
struct MyWhatsAppIn {
    phone: String,
    whatsapp: bool,
}

/// Staff add their own number and opt in (or out).
async fn put_mine(staff: Staff, church: Church, Json(b): Json<MyWhatsAppIn>) -> ApiResult<Value> {
    let conn = church.conn();
    let phone = clean_phone(&conn, &b.phone)?;
    if b.whatsapp && phone.is_empty() {
        return Err(ApiError::bad("Add your WhatsApp number to get messages"));
    }
    conn.execute("UPDATE users SET phone = ?1, whatsapp = ?2 WHERE id = ?3", params![phone, b.whatsapp, staff.id])?;
    Ok(Json(json!({ "phone": phone, "whatsapp": b.whatsapp })))
}

#[derive(Deserialize)]
struct AskIn {
    group_id: Id,
    /// The drafted message, as staff left it.
    message: String,
    asks: Vec<AskLine>,
}

/// Asks a regular group's contact on WhatsApp to manage with less: the drafted
/// message, then a Yes/No poll. "Yes" records the reductions for this loan.
async fn ask_group(staff: Staff, church: Church, Path(loan_id): Path<Id>, Json(b): Json<AskIn>) -> ApiResult<Value> {
    staff.require(Role::Av)?;
    let conn = church.conn();
    if !is_on(&conn)? {
        return Err(ApiError::conflict("WhatsApp isn't turned on", None));
    }
    let loan = api::loan_brief(&conn, loan_id)?;
    if !matches!(loan.status.as_str(), "pending" | "approved") {
        return Err(ApiError::conflict("This request is closed", None));
    }
    if b.asks.is_empty() || b.asks.len() > 100 {
        return Err(ApiError::bad("Nothing to ask"));
    }
    for a in &b.asks {
        if parse_dt(&a.occurrence_start).is_none() || a.reduce_to < 0 || a.kind_id.is_some() == a.type_id.is_some() {
            return Err(ApiError::bad("Invalid request line"));
        }
    }
    let (group, phone, whatsapp_ok): (String, String, bool) = conn
        .query_row("SELECT name, contact_phone, whatsapp_ok FROM groups WHERE id = ?1", [b.group_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?
        .ok_or_else(ApiError::not_found)?;
    if phone.trim().is_empty() {
        return Err(ApiError::bad(format!("{group} has no contact phone number")));
    }
    // Group contacts are third parties staff typed in: never WhatsApp them
    // without recorded permission (Groups → "OK to WhatsApp this contact").
    if !whatsapp_ok {
        return Err(ApiError::bad(format!(
            "No recorded permission to WhatsApp {group}'s contact. Ask them first, then tick \
             “OK to WhatsApp this contact” under Groups — or use call/text/email instead."
        )));
    }
    let to = normalize_phone(&phone, &settings(&conn)?.country_code).map_err(ApiError::bad)?;
    let message = clean(&b.message, "Message")?;
    if message.is_empty() {
        return Err(ApiError::bad("The message is empty"));
    }
    queue(&conn, Msg { to: &to, body: message, group_id: Some(b.group_id), ..Msg::default() })?;
    queue(&conn, Msg {
        to: &to,
        body: format!("Could {group} manage with less on those dates?"),
        options: Some(&[YES, NO]),
        purpose: "ask",
        target_id: Some(loan_id),
        group_id: Some(b.group_id),
        payload: serde_json::to_string(&b.asks).unwrap_or_default(),
        target_version: version_string(&conn, "loan", loan_id)?,
        ..Msg::default()
    })?;
    Ok(Json(json!({ "ok": true, "to": to })))
}

/// What's been asked on WhatsApp for a loan, and the answers.
async fn asks_for_loan(_: Staff, church: Church, Path(loan_id): Path<Id>) -> ApiResult<Value> {
    let conn = church.conn();
    let mut stmt = conn.prepare(
        "SELECT group_id, status, answer, created_at, last_error FROM whatsapp_outbox
         WHERE purpose = 'ask' AND target_id = ?1 ORDER BY id",
    )?;
    let rows: Vec<Value> = stmt
        .query_map([loan_id], |r| {
            Ok(json!({ "group_id": r.get::<_, Option<Id>>(0)?, "status": r.get::<_, String>(1)?,
                       "answer": r.get::<_, String>(2)?, "created_at": r.get::<_, String>(3)?,
                       "last_error": r.get::<_, String>(4)? }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!(rows)))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/whatsapp", get(overview))
        .route("/api/whatsapp/settings", put(put_settings))
        .route("/api/whatsapp/qr", get(qr))
        .route("/api/whatsapp/unlink", post(unlink))
        .route("/api/whatsapp/test", post(test_message))
        .route("/api/whatsapp/retry", post(retry))
        .route("/api/whatsapp/events", post(events))
        .route("/api/me/whatsapp", put(put_mine))
        .route("/api/loans/{id}/whatsapp-ask", get(asks_for_loan).post(ask_group))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_numbers() {
        let ok = |raw: &str, cc: &str| normalize_phone(raw, cc).unwrap();
        assert_eq!(ok("+44 7700 900123", ""), "+447700900123");
        assert_eq!(ok("0044-7700-900123", ""), "+447700900123");
        assert_eq!(ok("07700 900123", "44"), "+447700900123");
        assert_eq!(ok("(+1) 555.010.9999", ""), "+15550109999");
        assert_eq!(ok("+44 (0)7700 900123", ""), "+447700900123");
        assert_eq!(ok("0044 (0)7700 900123", ""), "+447700900123");
        for (raw, cc) in [("07700 900123", ""), ("7700900123", "44"), ("+44 7700 abc", ""), ("+12", ""), ("++44770090012", ""), ("+0 1234567", "")] {
            assert!(normalize_phone(raw, cc).is_err(), "{raw}");
        }
    }

    #[test]
    fn signatures() {
        let h = Helper::new("http://127.0.0.1:1", "t", "a-long-enough-secret");
        let body = br#"{"type":"connected"}"#;
        let sign = |ts: i64, secret: &str| {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(format!("{ts}.").as_bytes());
            mac.update(body);
            let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let mut headers = HeaderMap::new();
            headers.insert("x-roomlog-timestamp", ts.to_string().parse().unwrap());
            headers.insert("x-roomlog-signature", format!("sha256={sig}").parse().unwrap());
            headers
        };
        let now = 1_800_000_000;
        assert!(h.verify(&sign(now, "a-long-enough-secret"), body, now));
        assert!(!h.verify(&sign(now, "another-secret-entirely"), body, now), "wrong secret");
        assert!(!h.verify(&sign(now - 3600, "a-long-enough-secret"), body, now), "replayed later");
        assert!(!h.verify(&sign(now, "a-long-enough-secret"), b"{}", now), "body changed");
        assert!(!h.verify(&HeaderMap::new(), body, now), "unsigned");
    }

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        assert_eq!(truncate("héllo", 10), "héllo");
        assert_eq!(truncate("héllo wörld", 5), "héll…");
    }
}
