//! WhatsApp notifications and approvals.
//!
//! A church chooses how RoomLog talks to WhatsApp (Settings → WhatsApp):
//!
//! * **Unofficial helper** (`whatsapp/unofficial.rs`): the local helper in
//!   `whatsapp-helper/`, which links one number the way WhatsApp Web does.
//!   Free, and can send native polls at any time, but not an official
//!   integration: WhatsApp can ban the number (see its README). The server
//!   operator configures the one helper, so it is only offered when RoomLog
//!   hosts a single church (one banned number must not take out many
//!   churches, and church admins must not be able to point the server at
//!   arbitrary addresses).
//! * **WhatsApp Business Platform** (`whatsapp/business.rs`): Meta's official
//!   Cloud API. Each church brings its own Meta credentials, so it works in
//!   every hosting mode. Meta charges per template message, has no polls,
//!   and only allows free-form messages within 24 hours of the recipient's
//!   last message; the provider maps polls to reply buttons and approved
//!   templates so approvals work the same. See docs/whatsapp-business.md.
//!
//! Either way nothing here is essential: every decision can still be made in
//! the app. The choice lives behind the adapter in `whatsapp/provider.rs`:
//! this file (queueing, retries, vote handling, Settings) never knows which
//! provider a church picked, beyond resolving that choice per church.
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
//! change that caused them, and a background task hands them to the church's
//! provider, retrying while it's unreachable. Answers come back to
//! `POST /api/whatsapp/events` (unofficial helper, signed with the shared
//! webhook secret) or `/api/whatsapp/business/events` (Meta webhooks, signed
//! with the church's Meta app secret).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{Duration, NaiveDateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{self, ApiError, ApiResult, AppState, clean};
use crate::auth::{self, Role, Staff};
use crate::bookings;
use crate::db::{self, fmt_dt, parse_dt};
use crate::engine::Id;
use crate::recurrence::{Recurrence, Rule};
use crate::tenancy::{Church, ChurchDb, Store};

pub mod business;
pub mod provider;
pub mod unofficial;

pub use provider::{ProviderKind, Providers};
pub use unofficial::Helper;

use provider::{Outgoing as ProviderOutgoing, SendContext, SendError, WhatsAppProvider};

/// Set at startup when this server has a WhatsApp helper, i.e. the unofficial
/// provider is usable. Without one, a church that chose (or defaults to) the
/// unofficial provider queues nothing, even if its settings say WhatsApp is
/// on (e.g. a database moved from a self-hosted server to a shared one). The
/// Business provider needs no such flag: its credentials are per church.
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Wakes the sender when there's something new to send.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Churches (by [`ChurchDb::key_str`]) that still had messages waiting after
/// their last sending pass. The retry pass reopens only these, not every
/// church this process hosts.
static WAITING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// How often churches with messages waiting are retried, even if nothing
/// has opened them since.
const RETRY_EVERY: StdDuration = StdDuration::from_secs(300);
/// How often (and at startup) every church is checked anyway: for messages
/// left from before a restart, or a church that just moved to this node.
const SWEEP_EVERY: StdDuration = StdDuration::from_secs(3600);

pub const APPROVE: &str = "Approve";
pub const DECLINE: &str = "Decline";
pub const YES: &str = "Yes, that's fine";
pub const NO: &str = "No, sorry";

/// Give up on a message after this many tries, or this long. Tries back off
/// to one an hour, so it's the day that usually ends it (a helper that's down
/// for a few hours shouldn't lose anything).
const MAX_ATTEMPTS: i64 = 30;
const GIVE_UP_AFTER_HOURS: i64 = 24;
/// Sent and failed messages are kept this long (for the list in Settings, and
/// so late votes on old polls are still recognised).
const KEEP_DAYS: i64 = 90;

// ---------------------------------------------------------------- settings

/// A church's WhatsApp settings, as the Settings page sees them. Business
/// secrets are never in here: only whether each is set (see
/// [`BusinessSecrets`]). Newer fields default when absent, so older clients
/// (and older test payloads) keep working.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    /// Which connection to use: "unofficial" or "business". "" means the
    /// church hasn't chosen (databases from before the choice existed);
    /// [`effective_provider`] resolves it.
    #[serde(default)]
    pub provider: String,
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
    /// Business: the Meta phone number id (not the number itself).
    #[serde(default)]
    pub business_phone_number_id: String,
    /// Business: Graph API version, e.g. "v21.0".
    #[serde(default = "default_api_version")]
    pub business_api_version: String,
    /// Business: template language code, e.g. "en_GB".
    #[serde(default = "default_language")]
    pub business_language: String,
    #[serde(default = "default_template_notification")]
    pub business_template_notification: String,
    #[serde(default = "default_template_approval")]
    pub business_template_approval: String,
    #[serde(default = "default_template_ask")]
    pub business_template_ask: String,
    /// Whether each secret is stored (their values are never sent back).
    #[serde(default)]
    pub business_access_token_set: bool,
    #[serde(default)]
    pub business_app_secret_set: bool,
    #[serde(default)]
    pub business_verify_token_set: bool,
}

fn default_api_version() -> String {
    business::DEFAULT_API_VERSION.to_string()
}
fn default_language() -> String {
    business::DEFAULT_LANGUAGE.to_string()
}
fn default_template_notification() -> String {
    business::DEFAULT_TEMPLATE_NOTIFICATION.to_string()
}
fn default_template_approval() -> String {
    business::DEFAULT_TEMPLATE_APPROVAL.to_string()
}
fn default_template_ask() -> String {
    business::DEFAULT_TEMPLATE_ASK.to_string()
}

/// The Business secrets, read only to send or to check a webhook. Kept apart
/// from [`Settings`] so they can't be serialised to a client by accident.
struct BusinessSecrets {
    access_token: String,
    app_secret: String,
    verify_token: String,
}

fn flag(conn: &Connection, key: &str, default: bool) -> rusqlite::Result<bool> {
    Ok(db::get_setting(conn, key)?.map_or(default, |v| v == "1"))
}

fn setting_or(conn: &Connection, key: &str, default: &str) -> rusqlite::Result<String> {
    Ok(db::get_setting(conn, key)?
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string()))
}

fn business_secrets(conn: &Connection) -> rusqlite::Result<BusinessSecrets> {
    Ok(BusinessSecrets {
        access_token: db::get_setting(conn, "whatsapp_business_access_token")?.unwrap_or_default(),
        app_secret: db::get_setting(conn, "whatsapp_business_app_secret")?.unwrap_or_default(),
        verify_token: db::get_setting(conn, "whatsapp_business_verify_token")?.unwrap_or_default(),
    })
}

pub fn settings(conn: &Connection) -> rusqlite::Result<Settings> {
    let secrets = business_secrets(conn)?;
    Ok(Settings {
        enabled: flag(conn, "whatsapp_enabled", false)?,
        provider: db::get_setting(conn, "whatsapp_provider")?.unwrap_or_default(),
        notify_bookings: flag(conn, "whatsapp_notify_bookings", true)?,
        notify_loans: flag(conn, "whatsapp_notify_loans", true)?,
        organiser_updates: flag(conn, "whatsapp_organiser_updates", true)?,
        country_code: db::get_setting(conn, "whatsapp_country_code")?.unwrap_or_default(),
        public_url: db::get_setting(conn, "public_url")?.unwrap_or_default(),
        business_phone_number_id: db::get_setting(conn, "whatsapp_business_phone_number_id")?
            .unwrap_or_default(),
        business_api_version: setting_or(
            conn,
            "whatsapp_business_api_version",
            business::DEFAULT_API_VERSION,
        )?,
        business_language: setting_or(
            conn,
            "whatsapp_business_language",
            business::DEFAULT_LANGUAGE,
        )?,
        business_template_notification: setting_or(
            conn,
            "whatsapp_business_template_notification",
            business::DEFAULT_TEMPLATE_NOTIFICATION,
        )?,
        business_template_approval: setting_or(
            conn,
            "whatsapp_business_template_approval",
            business::DEFAULT_TEMPLATE_APPROVAL,
        )?,
        business_template_ask: setting_or(
            conn,
            "whatsapp_business_template_ask",
            business::DEFAULT_TEMPLATE_ASK,
        )?,
        business_access_token_set: !secrets.access_token.is_empty(),
        business_app_secret_set: !secrets.app_secret.is_empty(),
        business_verify_token_set: !secrets.verify_token.is_empty(),
    })
}

/// The provider a church effectively uses. An explicit choice wins. Churches
/// from before the choice existed keep working: on a server with a helper
/// they mean "unofficial" (exactly what they always sent through); elsewhere
/// they mean "business" if credentials are stored, else none yet.
pub fn effective_provider(
    conn: &Connection,
    unofficial_available: bool,
) -> rusqlite::Result<Option<ProviderKind>> {
    let s = settings(conn)?;
    if let Some(kind) = ProviderKind::parse(s.provider.trim()) {
        return Ok(Some(kind));
    }
    if unofficial_available {
        return Ok(Some(ProviderKind::Unofficial));
    }
    if business_configured(&s) {
        return Ok(Some(ProviderKind::Business));
    }
    Ok(None)
}

/// Are the credentials needed to send through the Business Platform stored?
fn business_configured(s: &Settings) -> bool {
    !s.business_phone_number_id.trim().is_empty() && s.business_access_token_set
}

/// Builds the provider for one church, or says why it can't send right now.
/// Used by the sender and the Settings page, so both agree.
fn provider_for(
    conn: &Connection,
    providers: &Providers,
) -> Result<Box<dyn WhatsAppProvider>, String> {
    let s = settings(conn).map_err(|e| e.to_string())?;
    match effective_provider(conn, providers.unofficial.is_some()).map_err(|e| e.to_string())? {
        Some(ProviderKind::Unofficial) => match &providers.unofficial {
            Some(h) => Ok(Box::new(HelperRef(h.clone()))),
            None => Err("WhatsApp is set to the unofficial helper, but this server has none. \
                         It is only available when hosting a single church with WHATSAPP_HELPER_URL set; \
                         choose the WhatsApp Business Platform instead."
                .into()),
        },
        Some(ProviderKind::Business) => {
            let secrets = business_secrets(conn).map_err(|e| e.to_string())?;
            if s.business_phone_number_id.trim().is_empty() || secrets.access_token.is_empty() {
                return Err("WhatsApp is set to the Business Platform, but the phone number ID and access token \
                            aren't filled in under Settings → WhatsApp."
                    .into());
            }
            Ok(Box::new(business::BusinessProvider::new(
                &providers.business_base,
                business::BusinessConfig {
                    phone_number_id: s.business_phone_number_id.trim().to_string(),
                    access_token: secrets.access_token,
                    api_version: s.business_api_version,
                    language: s.business_language,
                    template_notification: s.business_template_notification,
                    template_approval: s.business_template_approval,
                    template_ask: s.business_template_ask,
                },
            )))
        }
        None => Err("No WhatsApp connection is chosen yet. Choose one under Settings → WhatsApp.".into()),
    }
}

/// Lets the shared `Arc<Helper>` be used through the provider trait.
struct HelperRef(Arc<Helper>);

impl WhatsAppProvider for HelperRef {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Unofficial
    }

    fn send(
        &self,
        msg: &ProviderOutgoing,
        reference: &str,
        ctx: SendContext,
    ) -> Result<provider::Sent, SendError> {
        self.0.send(msg, reference, ctx)
    }
}

/// Is WhatsApp on for this church (and usable on this server)?
pub fn is_on(conn: &Connection) -> rusqlite::Result<bool> {
    if !flag(conn, "whatsapp_enabled", false)? {
        return Ok(false);
    }
    let s = settings(conn)?;
    Ok(
        match effective_provider(conn, ACTIVE.load(Ordering::Relaxed))? {
            Some(ProviderKind::Unofficial) => ACTIVE.load(Ordering::Relaxed),
            Some(ProviderKind::Business) => business_configured(&s),
            None => false,
        },
    )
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

/// Starts the background task that hands queued messages to each church's
/// provider. It serves every church this process hosts: quickly for churches
/// whose databases are already open (anything queued was queued by a
/// request, which opened its church); every [`RETRY_EVERY`] also for
/// churches that still had messages waiting, reopening them if they were
/// closed; and every [`SWEEP_EVERY`] (and at startup) for every church. In a
/// cluster, only churches this node currently serves are included, and none
/// while it holds no lease.
pub fn start(store: Arc<Store>, providers: Arc<Providers>) {
    if providers.unofficial.is_some() {
        ACTIVE.store(true, Ordering::Relaxed);
    }
    tokio::spawn(async move {
        let mut last_sweep: Option<std::time::Instant> = None;
        let mut last_retry = std::time::Instant::now();
        loop {
            let sweep = last_sweep.is_none_or(|t| t.elapsed() >= SWEEP_EVERY);
            let retry = !sweep && last_retry.elapsed() >= RETRY_EVERY;
            if sweep {
                last_sweep = Some(std::time::Instant::now());
            }
            if sweep || retry {
                last_retry = std::time::Instant::now();
            }
            let (store2, providers2) = (store.clone(), providers.clone());
            if let Err(e) = tokio::task::spawn_blocking(move || {
                for db in churches_to_serve(&store2, sweep, retry) {
                    send_due(&db, &providers2);
                }
            })
            .await
            {
                tracing::error!("WhatsApp sender failed: {e}");
            }
            // New messages wake us; failed ones are retried on a timer.
            let _ = tokio::time::timeout(StdDuration::from_secs(30), WAKE.notified()).await;
        }
    });
}

/// The churches one sender pass visits (see [`start`]).
fn churches_to_serve(store: &Store, sweep: bool, retry: bool) -> Vec<Arc<ChurchDb>> {
    if sweep {
        return store.all_churches();
    }
    let mut churches = store.open_churches();
    if retry {
        let waiting: Vec<String> = {
            let waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            waiting.iter().filter(|k| !churches.iter().any(|db| db.key_str() == k.as_str())).cloned().collect()
        };
        churches.extend(store.churches_by_key(&waiting));
    }
    churches
}

/// Remembers whether a church still has messages waiting after a pass.
fn note_waiting(db: &ChurchDb, conn: &Connection) {
    let waiting = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM whatsapp_outbox WHERE status = 'pending')", [], |r| r.get::<_, bool>(0))
        .unwrap_or(true);
    let mut set = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    if waiting {
        set.insert(db.key_str().to_string());
    } else {
        set.remove(db.key_str());
    }
}

/// Sends everything that's due for one church, through its chosen provider.
/// Blocking: the database lock is only held between sends, never while
/// waiting for a provider.
pub fn send_due(db: &ChurchDb, providers: &Providers) {
    // Resolve the provider once per pass: if the church's choice can't send
    // (no helper on this server, credentials missing), say so in Settings
    // via the problem banner instead of hammering every message.
    let provider = {
        let conn = db.conn();
        if !matches!(flag(&conn, "whatsapp_enabled", false), Ok(true)) {
            // Nothing goes until WhatsApp is turned on again, which is a
            // request: that opens the church, so the quick pass picks it up.
            WAITING.lock().unwrap_or_else(|e| e.into_inner()).remove(db.key_str());
            return;
        }
        match provider_for(&conn, providers) {
            Ok(p) => p,
            Err(why) => {
                set_problem(&conn, &why);
                note_waiting(db, &conn);
                return;
            }
        }
    };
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
            let in_window = {
                let conn = db.conn();
                window_open(&conn, &m.to)
            };
            let outgoing = ProviderOutgoing {
                id: m.id,
                to: m.to.clone(),
                body: m.body.clone(),
                options: m.options.clone(),
                purpose: m.purpose.clone(),
            };
            let result = provider
                .send(&outgoing, &reference, SendContext { in_window })
                .map(|s| (s.message_id, s.chat));
            // Meta told us the window we believed in is closed: forget it so
            // the retry (a moment from now) sends a template instead.
            let result = match result {
                Err(SendError::WindowClosed(e)) => {
                    let conn = db.conn();
                    let _ = conn.execute(
                        "DELETE FROM whatsapp_windows WHERE phone = ?1",
                        [business::to_wa_id(&m.to)],
                    );
                    Err(SendError::Later(e))
                }
                other => other,
            };
            let conn = db.conn();
            if let Err(e) = record(&conn, &m, provider.kind(), result) {
                tracing::error!("recording a WhatsApp message: {e}");
                return;
            }
        }
    }
    let conn = db.conn();
    let cutoff = fmt_dt(utc_now() - Duration::days(KEEP_DAYS));
    if let Err(e) = conn.execute(
        "DELETE FROM whatsapp_outbox WHERE status <> 'pending' AND created_at < ?1",
        [cutoff],
    ) {
        tracing::warn!("tidying the WhatsApp outbox: {e}");
    }
    // Windows older than a day are closed by definition; keep a little slack.
    let stale = fmt_dt(utc_now() - Duration::days(2));
    if let Err(e) = conn.execute(
        "DELETE FROM whatsapp_windows WHERE last_inbound_at < ?1",
        [stale],
    ) {
        tracing::warn!("tidying WhatsApp windows: {e}");
    }
    note_waiting(db, &conn);
}

/// Shows `text` in Settings → WhatsApp until sending works again. The stored
/// form is "<when>|<text>" (see `overview`). Writing the same problem again
/// is skipped, so a church that can't send isn't rewritten (and replicated)
/// on every pass.
fn set_problem(conn: &Connection, text: &str) {
    let current = db::get_setting(conn, "whatsapp_problem")
        .ok()
        .flatten()
        .unwrap_or_default();
    if current.split_once('|').map_or(current.as_str(), |(_, t)| t) == text {
        return;
    }
    if let Err(e) = db::set_setting(
        conn,
        "whatsapp_problem",
        &format!("{}|{text}", fmt_dt(utc_now())),
    ) {
        tracing::warn!("recording a WhatsApp problem: {e}");
    }
}

/// Business: did this number message us within the last 24 hours? Windows
/// are keyed by digits only, as Meta reports senders.
fn window_open(conn: &Connection, phone: &str) -> bool {
    let since = fmt_dt(utc_now() - Duration::hours(24));
    conn.query_row(
        "SELECT last_inbound_at FROM whatsapp_windows WHERE phone = ?1",
        [business::to_wa_id(phone)],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some_and(|at| at >= since)
}

/// Forgets a person's 24-hour window (their phone number is personal data):
/// called when their details are erased (`privacy`, staff account deletion).
/// `raw` is the number as stored, which may be in local form.
pub(crate) fn forget_window(conn: &Connection, raw: &str) {
    let mut keys = vec![business::to_wa_id(raw)];
    if let Ok(s) = settings(conn)
        && let Ok(p) = normalize_phone(raw, &s.country_code)
    {
        keys.push(business::to_wa_id(&p));
    }
    for key in keys {
        if !key.is_empty() {
            let _ = conn.execute("DELETE FROM whatsapp_windows WHERE phone = ?1", [key]);
        }
    }
}

/// Business: remember an inbound message (opens the 24-hour window).
fn note_inbound(conn: &Connection, wa_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO whatsapp_windows(phone, last_inbound_at) VALUES (?1, ?2)
         ON CONFLICT(phone) DO UPDATE SET last_inbound_at = excluded.last_inbound_at",
        params![business::to_wa_id(wa_id), fmt_dt(utc_now())],
    )?;
    Ok(())
}

struct Outgoing {
    id: Id,
    to: String,
    body: String,
    options: Option<Vec<String>>,
    purpose: String,
    attempts: i64,
    created_at: NaiveDateTime,
}

fn due(conn: &Connection) -> rusqlite::Result<Vec<Outgoing>> {
    if !flag(conn, "whatsapp_enabled", false)? {
        return Ok(vec![]);
    }
    let mut stmt = conn.prepare(
        "SELECT id, to_phone, body, options, purpose, attempts, created_at FROM whatsapp_outbox
         WHERE status = 'pending' AND next_attempt_at <= ?1 ORDER BY id LIMIT 20",
    )?;
    let rows = stmt.query_map([fmt_dt(utc_now())], |r| {
        Ok(Outgoing {
            id: r.get(0)?,
            to: r.get(1)?,
            body: r.get(2)?,
            options: r.get::<_, Option<String>>(3)?.and_then(|o| serde_json::from_str(&o).ok()),
            purpose: r.get(4)?,
            attempts: r.get(5)?,
            created_at: parse_dt(&r.get::<_, String>(6)?).unwrap_or_default(),
        })
    })?;
    rows.collect()
}

fn record(
    conn: &Connection,
    m: &Outgoing,
    kind: ProviderKind,
    result: Result<(String, String), SendError>,
) -> rusqlite::Result<()> {
    let now = utc_now();
    let attempts = m.attempts + 1;
    match result {
        Ok((message_id, chat)) => {
            conn.execute(
                "UPDATE whatsapp_outbox SET status = 'sent', attempts = ?1, message_id = ?2, chat = ?3, sent_at = ?4,
                 provider = ?5, last_error = '' WHERE id = ?6",
                params![attempts, message_id, chat, fmt_dt(now), kind.as_str(), m.id],
            )?;
            conn.execute("DELETE FROM settings WHERE key = 'whatsapp_problem'", [])?;
        }
        Err(e) => {
            let (error, retry) = match e {
                SendError::Later(e) => (e, true),
                SendError::Never(e) => (e, false),
                // Resolved before recording; treat as retryable if it slips through.
                SendError::WindowClosed(e) => (e, true),
            };
            let too_old = now - m.created_at > Duration::hours(GIVE_UP_AFTER_HOURS);
            if retry && attempts < MAX_ATTEMPTS && !too_old {
                // 1, 2, 4, … minutes, at most an hour. A just-closed window
                // should not wait that long to fall back to a template.
                let wait = if error.contains("131047") {
                    Duration::seconds(5)
                } else {
                    Duration::minutes((1_i64 << (attempts - 1).min(6)).min(60))
                };
                tracing::warn!("WhatsApp message {} not sent, trying again in {wait}: {error}", m.id);
                conn.execute(
                    "UPDATE whatsapp_outbox SET attempts = ?1, next_attempt_at = ?2, last_error = ?3, provider = ?4 WHERE id = ?5",
                    params![attempts, fmt_dt(now + wait), error, kind.as_str(), m.id],
                )?;
            } else {
                tracing::warn!("WhatsApp message {} not sent, giving up: {error}", m.id);
                conn.execute(
                    "UPDATE whatsapp_outbox SET status = 'failed', attempts = ?1, last_error = ?2, provider = ?3 WHERE id = ?4",
                    params![attempts, error, kind.as_str(), m.id],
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
    dispatch_choice(
        conn,
        &poll,
        choice,
        ev["sender_name"].as_str().unwrap_or(""),
    )
}

/// Acts on an answer, however it arrived (unofficial poll vote, Business
/// reply button or template quick reply). All checks are shared.
fn dispatch_choice(
    conn: &mut Connection,
    poll: &Poll,
    choice: &str,
    sender_name: &str,
) -> Result<(), ApiError> {
    match poll.purpose.as_str() {
        "booking" | "loan" => staff_vote(conn, poll, choice),
        "ask" => group_answer(conn, poll, choice, sender_name),
        _ => Ok(()),
    }
}

// ------------------------------------------------------- Business webhooks

/// A church's Business webhook details, when it uses that provider.
fn business_webhook(conn: &Connection) -> rusqlite::Result<Option<(Settings, BusinessSecrets)>> {
    let s = settings(conn)?;
    if s.business_phone_number_id.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some((s, business_secrets(conn)?)))
}

/// `GET /api/whatsapp/business/events`: Meta's webhook verification. Echoes
/// the challenge when the verify token matches the church's.
async fn business_verify(
    church: Church,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let conn = church.conn();
    let ok = business_webhook(&conn)
        .ok()
        .flatten()
        .is_some_and(|(_, secrets)| {
            !secrets.verify_token.is_empty()
                && q.get("hub.mode").map(String::as_str) == Some("subscribe")
                && q.get("hub.verify_token")
                    .is_some_and(|t| constant_time_eq(t, &secrets.verify_token))
        });
    match (ok, q.get("hub.challenge")) {
        (true, Some(challenge)) => (StatusCode::OK, challenge.clone()).into_response(),
        _ => ApiError::unauthorized_msg("Bad verify token").into_response(),
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `POST /api/whatsapp/business/events`: what Meta heard back (button taps,
/// messages that open the 24-hour window, delivery failures).
async fn business_events(church: Church, headers: HeaderMap, body: Bytes) -> Response {
    let mut conn = church.conn();
    let Some((s, secrets)) = (match business_webhook(&conn) {
        Ok(w) => w,
        Err(e) => {
            tracing::error!("reading Business webhook settings: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    }) else {
        return ApiError::not_found().into_response();
    };
    if !business::verify_signature(&secrets.app_secret, &headers, &body) {
        tracing::warn!("ignored a Business webhook event with a missing or wrong signature");
        return ApiError::unauthorized_msg("Bad signature").into_response();
    }
    let Ok(ev) = serde_json::from_slice::<Value>(&body) else {
        return ApiError::bad("Not JSON").into_response();
    };
    match handle_business_event(&mut conn, &s, &ev) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        // Only our own failures: Meta will try again.
        Err(e) => {
            tracing::error!("handling a Business webhook event: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    }
}

pub fn handle_business_event(
    conn: &mut Connection,
    s: &Settings,
    ev: &Value,
) -> Result<(), ApiError> {
    for inbound in business::parse_events(ev) {
        match inbound {
            business::Inbound::InboundMessage {
                from,
                phone_number_id,
                ..
            } => {
                if phone_number_id == s.business_phone_number_id.trim() {
                    note_inbound(conn, &from)?;
                }
            }
            business::Inbound::Choice {
                payload,
                from,
                sender_name,
                phone_number_id,
            } => {
                if phone_number_id != s.business_phone_number_id.trim() {
                    tracing::warn!("ignored a Business choice for another number");
                    continue;
                }
                handle_business_choice(conn, &payload, &from, &sender_name)?;
            }
            business::Inbound::DeliveryFailed { message_id, error } => {
                if !message_id.is_empty() {
                    conn.execute(
                        "UPDATE whatsapp_outbox SET last_error = ?1 WHERE message_id = ?2",
                        params![error, message_id],
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// A Business button tap. The payload names the outbox row and the option
/// index; unlike the unofficial helper, Meta reliably reports the sender,
/// so the tap is only honoured from the number the buttons were sent to.
fn handle_business_choice(
    conn: &mut Connection,
    payload: &str,
    from: &str,
    sender_name: &str,
) -> Result<(), ApiError> {
    let Some((row, index)) = business::parse_button_id(payload) else {
        return Ok(());
    };
    let found = conn
        .query_row(
            "SELECT id, to_phone, purpose, target_id, user_id, group_id, payload, answer, target_version, options \
             FROM whatsapp_outbox WHERE id = ?1 AND options IS NOT NULL",
            [row],
            |r| {
                Ok((
                    Poll {
                        id: r.get(0)?,
                        to: r.get(1)?,
                        purpose: r.get(2)?,
                        target_id: r.get::<_, Option<Id>>(3)?.unwrap_or(0),
                        user_id: r.get(4)?,
                        group_id: r.get(5)?,
                        payload: r.get(6)?,
                        answer: r.get(7)?,
                        target_version: r.get(8)?,
                    },
                    r.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((poll, options)) = found else {
        return Ok(());
    };
    if business::to_wa_id(&poll.to) != business::to_wa_id(from) {
        tracing::warn!("ignored a Business choice from a number the buttons weren't sent to");
        return Ok(());
    }
    let options: Vec<String> = options
        .and_then(|o| serde_json::from_str(&o).ok())
        .unwrap_or_default();
    let Some(choice) = options.get(index) else {
        return Ok(());
    };
    let choice = choice.clone();
    dispatch_choice(conn, &poll, &choice, sender_name)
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
    st.whatsapp.as_ref().ok_or_else(|| {
        ApiError::not_found_msg("The unofficial WhatsApp helper isn't set up on this server")
    })
}

#[derive(Serialize)]
struct OutboxRow {
    id: Id,
    to_phone: String,
    body: String,
    poll: bool,
    status: String,
    provider: String,
    attempts: i64,
    last_error: String,
    answer: String,
    created_at: String,
    sent_at: Option<String>,
}

/// `GET /api/whatsapp`: whether WhatsApp is available and on; for admins also
/// the settings, each provider's state and recent messages.
async fn overview(State(st): State<AppState>, staff: Staff, church: Church) -> ApiResult<Value> {
    let unofficial_available = st.whatsapp.is_some();
    // The Business Platform needs no server-side setup (credentials are the
    // church's), so WhatsApp can always be set up somehow.
    let available = true;
    let (s, problem, counts, recent, effective, on, business_check) = {
        let conn = church.conn();
        let s = settings(&conn)?;
        let problem = db::get_setting(&conn, "whatsapp_problem")?.unwrap_or_default();
        let counts: (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(status = 'pending'), 0), COALESCE(SUM(status = 'failed'), 0) FROM whatsapp_outbox",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, to_phone, body, options IS NOT NULL, status, provider, attempts, last_error, answer, created_at, sent_at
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
                    provider: r.get(5)?,
                    attempts: r.get(6)?,
                    last_error: r.get(7)?,
                    answer: r.get(8)?,
                    created_at: r.get(9)?,
                    sent_at: r.get(10)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let effective = effective_provider(&conn, unofficial_available)?;
        let on = is_on(&conn)?;
        // Credentials for a live check, read before letting go of the lock.
        let business_check = if business_configured(&s) {
            let secrets = business_secrets(&conn)?;
            Some(business::BusinessConfig {
                phone_number_id: s.business_phone_number_id.trim().to_string(),
                access_token: secrets.access_token,
                api_version: s.business_api_version.clone(),
                language: s.business_language.clone(),
                template_notification: s.business_template_notification.clone(),
                template_approval: s.business_template_approval.clone(),
                template_ask: s.business_template_ask.clone(),
            })
        } else {
            None
        };
        (s, problem, counts, recent, effective, on, business_check)
    };
    if !staff.has(Role::Admin) {
        return Ok(Json(
            json!({ "available": available, "enabled": on, "provider": effective.map(|k| k.as_str()) }),
        ));
    }
    // Asking a provider may take a moment; the database isn't locked meanwhile.
    let helper = match &st.whatsapp {
        Some(h) => {
            let h = h.clone();
            match tokio::task::spawn_blocking(move || h.status()).await {
                Ok(Ok(v)) => {
                    json!({ "ok": true, "linked": v["linked"], "connected": v["connected"], "logged_in": v["logged_in"],
                                     "phone": v["phone"], "waiting_for_scan": v["qr"].is_string() })
                }
                Ok(Err(e)) => json!({ "ok": false, "error": e }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            }
        }
        None => Value::Null,
    };
    let business = match business_check {
        Some(cfg) => {
            let base = st.whatsapp_providers.business_base.clone();
            match tokio::task::spawn_blocking(move || {
                business::BusinessProvider::new(&base, cfg).status()
            })
            .await
            {
                Ok(Ok(v)) => json!({ "ok": true, "display_phone_number": v["display_phone_number"],
                                     "verified_name": v["verified_name"], "quality_rating": v["quality_rating"],
                                     "name_status": v["name_status"] }),
                Ok(Err(e)) => json!({ "ok": false, "error": e }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            }
        }
        None => Value::Null,
    };
    let (problem_at, problem) = problem
        .split_once('|')
        .map_or((String::new(), problem.clone()), |(a, b)| {
            (a.into(), b.into())
        });
    Ok(Json(json!({
        "available": available,
        "unofficial_available": unofficial_available,
        "enabled": on,
        "provider": effective.map(|k| k.as_str()),
        "settings": s,
        "helper": helper,
        "business": business,
        "problem": problem,
        "problem_at": problem_at,
        "pending": counts.0,
        "failed": counts.1,
        "recent": recent,
    })))
}

/// What `PUT /api/whatsapp/settings` accepts: the settings, plus any secrets
/// being (re)entered. An absent or empty secret keeps the stored one, so the
/// Settings page never has to hold them; `business_clear_secrets` removes
/// them (e.g. before handing the database to someone else).
#[derive(Deserialize)]
struct PutSettingsIn {
    #[serde(flatten)]
    settings: Settings,
    #[serde(default)]
    business_access_token: Option<String>,
    #[serde(default)]
    business_app_secret: Option<String>,
    #[serde(default)]
    business_verify_token: Option<String>,
    #[serde(default)]
    business_clear_secrets: bool,
}

fn valid_template_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

async fn put_settings(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Json(input): Json<PutSettingsIn>,
) -> ApiResult<Settings> {
    staff.require(Role::Admin)?;
    let b = input.settings;
    let conn = church.conn();
    let current = settings(&conn)?;
    let secrets = business_secrets(&conn)?;

    // Keep the stored choice when the client didn't send one (older clients).
    let provider_text = if b.provider.trim().is_empty() {
        current.provider.clone()
    } else {
        b.provider.trim().to_string()
    };
    let provider = if provider_text.is_empty() {
        None
    } else {
        Some(ProviderKind::parse(&provider_text).ok_or_else(|| {
            ApiError::bad("Choose the unofficial helper or the WhatsApp Business Platform")
        })?)
    };

    let country_code = b.country_code.trim().trim_start_matches('+').to_string();
    if !country_code.is_empty() && (country_code.len() > 4 || !country_code.bytes().all(|c| c.is_ascii_digit()) || country_code.starts_with('0')) {
        return Err(ApiError::bad(
            "The country code is digits only, e.g. 44 for the UK or 1 for the US",
        ));
    }
    let public_url = b.public_url.trim().trim_end_matches('/').to_string();
    if !public_url.is_empty() && !(public_url.starts_with("https://") || public_url.starts_with("http://")) {
        return Err(ApiError::bad(
            "RoomLog's address should start with https://",
        ));
    }

    let secret_after = |new: &Option<String>, old: &str| -> String {
        if input.business_clear_secrets {
            String::new()
        } else {
            new.as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or(old)
                .to_string()
        }
    };
    let access_token = secret_after(&input.business_access_token, &secrets.access_token);
    let app_secret = secret_after(&input.business_app_secret, &secrets.app_secret);
    let verify_token = secret_after(&input.business_verify_token, &secrets.verify_token);

    let phone_number_id = b.business_phone_number_id.trim().to_string();
    if !phone_number_id.is_empty()
        && (!(5..=20).contains(&phone_number_id.len())
            || !phone_number_id.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err(ApiError::bad(
            "The phone number ID is the long number Meta gives the sender number (digits only), not the phone number itself",
        ));
    }
    let api_version = b.business_api_version.trim().to_string();
    let version_ok = api_version
        .strip_prefix('v')
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(a, rest)| {
            !a.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && !rest.is_empty()
                && rest.bytes().all(|c| c.is_ascii_digit())
        });
    if !version_ok {
        return Err(ApiError::bad("The API version looks like v21.0"));
    }
    let language = b.business_language.trim().to_string();
    if language.is_empty()
        || language.len() > 20
        || !language
            .bytes()
            .all(|c| c.is_ascii_alphabetic() || c == b'_')
    {
        return Err(ApiError::bad(
            "The template language is a code like en_GB, exactly as the templates were created",
        ));
    }
    for (what, name) in [
        ("notification", &b.business_template_notification),
        ("approval", &b.business_template_approval),
        ("manage-with-less", &b.business_template_ask),
    ] {
        if !valid_template_name(name.trim()) {
            return Err(ApiError::bad(format!(
                "The {what} template name is lowercase letters, digits and underscores, as in Meta's WhatsApp Manager"
            )));
        }
    }

    if b.enabled {
        // What would this church send through after saving?
        let chosen = provider.or(
            match (
                st.whatsapp.is_some(),
                !phone_number_id.is_empty() && !access_token.is_empty(),
            ) {
                (true, _) => Some(ProviderKind::Unofficial),
                (false, true) => Some(ProviderKind::Business),
                (false, false) => None,
            },
        );
        match chosen {
            Some(ProviderKind::Unofficial) => {
                helper_or_404(&st)?;
            }
            Some(ProviderKind::Business) => {
                if phone_number_id.is_empty() || access_token.is_empty() {
                    return Err(ApiError::bad(
                        "Add the Meta phone number ID and access token to use the WhatsApp Business Platform",
                    ));
                }
                if app_secret.is_empty() || verify_token.is_empty() {
                    return Err(ApiError::bad(
                        "Add the Meta app secret and a webhook verify token too: without them RoomLog can't trust the button taps Meta sends back",
                    ));
                }
                if verify_token.len() < 8 {
                    return Err(ApiError::bad(
                        "The webhook verify token should be at least 8 characters (any secret you make up, entered in Meta too)",
                    ));
                }
            }
            None => {
                // Nothing usable: until now this meant "no helper".
                helper_or_404(&st)?;
                return Err(ApiError::bad("Choose a WhatsApp connection first"));
            }
        }
    }

    let bit = |v: bool| if v { "1" } else { "0" };
    db::set_setting(&conn, "whatsapp_enabled", bit(b.enabled))?;
    db::set_setting(&conn, "whatsapp_provider", &provider_text)?;
    db::set_setting(&conn, "whatsapp_notify_bookings", bit(b.notify_bookings))?;
    db::set_setting(&conn, "whatsapp_notify_loans", bit(b.notify_loans))?;
    db::set_setting(
        &conn,
        "whatsapp_organiser_updates",
        bit(b.organiser_updates),
    )?;
    db::set_setting(&conn, "whatsapp_country_code", &country_code)?;
    db::set_setting(&conn, "public_url", &clean(&public_url, "Address")?)?;
    db::set_setting(
        &conn,
        "whatsapp_business_phone_number_id",
        &clean(&phone_number_id, "Phone number ID")?,
    )?;
    db::set_setting(&conn, "whatsapp_business_api_version", &api_version)?;
    db::set_setting(&conn, "whatsapp_business_language", &language)?;
    db::set_setting(
        &conn,
        "whatsapp_business_template_notification",
        b.business_template_notification.trim(),
    )?;
    db::set_setting(
        &conn,
        "whatsapp_business_template_approval",
        b.business_template_approval.trim(),
    )?;
    db::set_setting(
        &conn,
        "whatsapp_business_template_ask",
        b.business_template_ask.trim(),
    )?;
    db::set_setting(&conn, "whatsapp_business_access_token", &access_token)?;
    db::set_setting(&conn, "whatsapp_business_app_secret", &app_secret)?;
    db::set_setting(&conn, "whatsapp_business_verify_token", &verify_token)?;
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
async fn test_message(State(_st): State<AppState>, staff: Staff, church: Church) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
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
    let paused: bool = conn.query_row("SELECT paused_at IS NOT NULL FROM loans WHERE id = ?1", [loan_id], |r| r.get(0))?;
    crate::privacy::refuse_if_paused(paused)?;
    if b.asks.is_empty() || b.asks.len() > 100 {
        return Err(ApiError::bad("Nothing to ask"));
    }
    for a in &b.asks {
        if parse_dt(&a.occurrence_start).is_none() || a.reduce_to < 0 || a.kind_id.is_some() == a.type_id.is_some() {
            return Err(ApiError::bad("Invalid request line"));
        }
    }
    let (group, phone): (String, String) = conn
        .query_row("SELECT name, contact_phone FROM groups WHERE id = ?1", [b.group_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(ApiError::not_found)?;
    if phone.trim().is_empty() {
        return Err(ApiError::bad(format!("{group} has no contact phone number")));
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
        .route("/api/whatsapp/business/events", get(business_verify).post(business_events))
        .route("/api/me/whatsapp", put(put_mine))
        .route("/api/loans/{id}/whatsapp-ask", get(asks_for_loan).post(ask_group))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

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
    fn provider_choice_defaults_keep_existing_churches_working() {
        let conn = crate::db::open(":memory:").unwrap();
        // No choice stored: a server with a helper means unofficial, as before.
        assert_eq!(effective_provider(&conn, true).unwrap(), Some(ProviderKind::Unofficial));
        assert_eq!(effective_provider(&conn, false).unwrap(), None);
        // An explicit choice wins either way.
        db::set_setting(&conn, "whatsapp_provider", "business").unwrap();
        assert_eq!(effective_provider(&conn, true).unwrap(), Some(ProviderKind::Business));
        db::set_setting(&conn, "whatsapp_provider", "unofficial").unwrap();
        assert_eq!(effective_provider(&conn, false).unwrap(), Some(ProviderKind::Unofficial));
        // No choice, but Business credentials stored and no helper: business.
        db::set_setting(&conn, "whatsapp_provider", "").unwrap();
        db::set_setting(&conn, "whatsapp_business_phone_number_id", "123456789").unwrap();
        db::set_setting(&conn, "whatsapp_business_access_token", "token").unwrap();
        assert_eq!(effective_provider(&conn, false).unwrap(), Some(ProviderKind::Business));
    }

    #[test]
    fn churches_with_messages_waiting_are_remembered() {
        let db = ChurchDb::new("waiting-test", crate::db::open(":memory:").unwrap());
        let conn = db.conn();
        let waiting = || WAITING.lock().unwrap().contains("waiting-test");
        note_waiting(&db, &conn);
        assert!(!waiting());
        conn.execute(
            "INSERT INTO whatsapp_outbox(to_phone, body, next_attempt_at, created_at)
             VALUES ('+447700900111', 'Hello', '2999-01-01T00:00:00', '2026-01-01T00:00:00')",
            [],
        )
        .unwrap();
        note_waiting(&db, &conn);
        assert!(waiting(), "a message still to retry");
        conn.execute("UPDATE whatsapp_outbox SET status = 'sent'", []).unwrap();
        note_waiting(&db, &conn);
        assert!(!waiting());
    }

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        assert_eq!(truncate("héllo", 10), "héllo");
        assert_eq!(truncate("héllo wörld", 5), "héll…");
    }
}
