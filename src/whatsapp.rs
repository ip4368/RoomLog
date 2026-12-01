//! WhatsApp notifications through a self-hosted WAHA sidecar (unofficial).
//!
//! RoomLog itself never speaks the WhatsApp protocol. When `WAHA_URL` is set
//! (single-church deployments only), outbound texts are queued in
//! `whatsapp_outbox` in the same database transaction as the change that
//! caused them, then drained by a background thread to WAHA's
//! `POST /api/sendText`. Inbound replies arrive at
//! `POST /api/whatsapp/webhook` (WAHA `message` events) guarded by a shared
//! secret header. The only inbound action is answering an equipment
//! "manage with less" ask with YES or NO: YES records the same override a
//! staff click on "Agreed" would. Booking and loan decisions stay in the
//! console. See docs/whatsapp-waha.md.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDateTime;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, clean, load_refs, now};
use crate::auth::{Role, Staff, roles_from_db};
use crate::db::{self, fmt_dt, parse_dt};
use crate::engine::Id;
use crate::tenancy::{Church, ChurchDb, Store};

/// Header WAHA must send on every webhook (session `customHeaders`).
pub const WEBHOOK_SECRET_HEADER: &str = "X-RoomLog-WhatsApp-Secret";
/// Sends are retried this many times, then marked `failed`.
const MAX_ATTEMPTS: i64 = 5;

// --------------------------------------------------------------------- config

#[derive(Clone, Debug)]
pub struct WhatsappConfig {
    /// WAHA base URL, no trailing slash, e.g. `http://waha:3000`.
    pub base_url: String,
    /// Sent as `X-Api-Key` when non-empty.
    pub api_key: String,
    /// WAHA session name (one WhatsApp number).
    pub session: String,
    /// Required value of [`WEBHOOK_SECRET_HEADER`] on inbound webhooks.
    /// Empty refuses every webhook (fail closed).
    pub webhook_secret: String,
    /// Where WAHA should deliver webhooks, used when creating the session.
    pub webhook_url: Option<String>,
    /// Optional WAHA session proxy (`host:port`), for servers whose only
    /// way out is an HTTP proxy. Applied when creating the session.
    pub proxy: Option<String>,
    /// Public origin for console links in alerts; empty sends paths only.
    pub public_base_url: String,
}

impl WhatsappConfig {
    /// WhatsApp is on exactly when `WAHA_URL` is set.
    pub fn from_env() -> Option<WhatsappConfig> {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Some(WhatsappConfig {
            base_url: env("WAHA_URL")?.trim_end_matches('/').to_string(),
            api_key: env("WAHA_API_KEY").unwrap_or_default(),
            session: env("WAHA_SESSION").unwrap_or_else(|| "default".into()),
            webhook_secret: env("WHATSAPP_WEBHOOK_SECRET").unwrap_or_default(),
            webhook_url: env("WHATSAPP_WEBHOOK_URL"),
            proxy: env("WAHA_PROXY"),
            public_base_url: env("WHATSAPP_PUBLIC_BASE_URL").unwrap_or_default().trim_end_matches('/').to_string(),
        })
    }

    pub fn console_url(&self, path: &str) -> String {
        if self.public_base_url.is_empty() {
            path.to_string()
        } else {
            format!("{}{path}", self.public_base_url)
        }
    }
}

// ---------------------------------------------------------------------- phone

/// Normalises a phone for WhatsApp: international digits only, no `+`.
/// Local numbers (`07…`) are refused rather than guessed at.
pub fn normalize_phone(raw: &str) -> Result<String, String> {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s.strip_prefix('+') {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("00") {
        s = rest.to_string();
    }
    let digits: String = s.chars().filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '.')).collect();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Phone must be in international format, e.g. +447700900123".into());
    }
    if digits.starts_with('0') || !(7..=15).contains(&digits.len()) {
        return Err("Phone must be in international format, e.g. +447700900123".into());
    }
    Ok(digits)
}

/// Validates a stored phone field (empty is fine); returns it trimmed.
pub fn clean_phone(raw: &str, field: &str) -> Result<String, ApiError> {
    let v = clean(raw, field)?;
    if !v.is_empty() {
        normalize_phone(&v).map_err(ApiError::bad)?;
    }
    Ok(v)
}

pub fn chat_id(normalized_phone: &str) -> String {
    format!("{normalized_phone}@c.us")
}

/// The phone behind a WAHA `from` value; groups and bare LIDs give `None`.
pub fn phone_from_chat(from: &str) -> Option<String> {
    let user = from.strip_suffix("@c.us").or_else(|| from.strip_suffix("@s.whatsapp.net"))?;
    let user = user.split(':').next().unwrap_or(user);
    normalize_phone(user).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
}

/// The first word decides: "Yes, fine" is yes; anything else is not an answer.
pub fn parse_answer(body: &str) -> Option<Answer> {
    let trimmed = body.trim();
    if trimmed.starts_with('👍') {
        return Some(Answer::Yes);
    }
    if trimmed.starts_with('👎') {
        return Some(Answer::No);
    }
    let first: String = trimmed
        .replace(['’', '\''], "")
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())?
        .to_ascii_uppercase();
    match first.as_str() {
        "YES" | "Y" | "AGREE" | "AGREED" => Some(Answer::Yes),
        "NO" | "N" | "CANT" | "CANNOT" | "DECLINE" | "DECLINED" => Some(Answer::No),
        _ => None,
    }
}

// ---------------------------------------------------------------- WAHA client

#[derive(Clone)]
pub struct WahaClient {
    cfg: WhatsappConfig,
    agent: ureq::Agent,
}

impl WahaClient {
    pub fn new(cfg: WhatsappConfig) -> WahaClient {
        // WAHA is a local sidecar: never route it through a host HTTP proxy
        // from the environment (the WAHA session proxy above is separate).
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .http_status_as_error(false)
                .proxy(None)
                .build(),
        );
        WahaClient { cfg, agent }
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<(u16, Value), String> {
        let url = format!("{}{path}", self.cfg.base_url);
        let key = self.cfg.api_key.as_str();
        let resp = match (method, body) {
            ("GET", _) => self.agent.get(&url).header("X-Api-Key", key).call(),
            (_, body) => self
                .agent
                .post(&url)
                .header("X-Api-Key", key)
                .header(header::CONTENT_TYPE.as_str(), "application/json")
                .send(body.unwrap_or_else(|| json!({})).to_string()),
        }
        .map_err(|e| format!("Can't reach WAHA at {}: {e}", self.cfg.base_url))?;
        let status = resp.status().as_u16();
        let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    /// Sends one text; returns WAHA's message id.
    pub fn send_text(&self, normalized_phone: &str, text: &str) -> Result<String, String> {
        let (status, v) = self.call(
            "POST",
            "/api/sendText",
            Some(json!({"session": self.cfg.session, "chatId": chat_id(normalized_phone), "text": text})),
        )?;
        if !(200..300).contains(&status) {
            return Err(format!("WAHA sendText failed ({status}): {v}"));
        }
        v["id"].as_str().map(String::from).ok_or_else(|| "WAHA sendText reply had no message id".into())
    }

    pub fn session_status(&self) -> Result<Value, String> {
        let (status, v) = self.call("GET", &format!("/api/sessions/{}", self.cfg.session), None)?;
        if !(200..300).contains(&status) {
            return Err(format!("WAHA session lookup failed ({status})"));
        }
        Ok(v)
    }

    /// Best effort: create the session (with our webhook) if missing, start
    /// it if stopped. Pairing itself stays a human step in WAHA's dashboard.
    pub fn ensure_session(&self) -> Result<(), String> {
        let path = format!("/api/sessions/{}", self.cfg.session);
        let (status, mut v) = self.call("GET", &path, None)?;
        if status == 404 {
            let webhooks = match &self.cfg.webhook_url {
                Some(url) => json!([{
                    "url": url,
                    "events": ["message", "session.status"],
                    "customHeaders": [{"name": WEBHOOK_SECRET_HEADER, "value": self.cfg.webhook_secret}],
                }]),
                None => json!([]),
            };
            let mut config = json!({"webhooks": webhooks});
            if let Some(proxy) = &self.cfg.proxy {
                config["proxy"] = json!({"server": proxy});
            }
            let (s, created) =
                self.call("POST", "/api/sessions", Some(json!({"name": self.cfg.session, "config": config})))?;
            if !(200..300).contains(&s) {
                return Err(format!("Creating the WAHA session failed ({s}): {created}"));
            }
            // Creating does not start the session; fall through and start it.
            v = created;
        } else if !(200..300).contains(&status) {
            return Err(format!("WAHA session lookup failed ({status})"));
        }
        if matches!(v["status"].as_str(), Some("STOPPED" | "FAILED") | None) {
            let (s, _) = self.call("POST", &format!("{path}/start"), Some(json!({})))?;
            if !(200..300).contains(&s) {
                return Err(format!("Starting the WAHA session failed ({s})"));
            }
        }
        Ok(())
    }

    /// Resolves a `@lid` sender to a phone via WAHA, when it knows one.
    fn resolve_lid(&self, from: &str) -> Option<String> {
        let lid = from.strip_suffix("@lid")?;
        let (_, v) = self.call("GET", &format!("/api/{}/lids/{}", self.cfg.session, format!("{lid}@lid")), None).ok()?;
        for field in ["pn", "phoneNumber", "phone", "id"] {
            if let Some(s) = v[field].as_str()
                && let Some(p) = phone_from_chat(s).or_else(|| normalize_phone(s).ok())
            {
                return Some(p);
            }
        }
        None
    }
}

// --------------------------------------------------------------------- outbox

pub fn enqueue(conn: &Connection, kind: &str, to_phone: &str, text: &str, ask_id: Option<Id>) -> rusqlite::Result<Id> {
    let ts = fmt_dt(now(conn));
    conn.execute(
        "INSERT INTO whatsapp_outbox(kind, to_phone, text, ask_id, status, available_at, created_at)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?5)",
        params![kind, to_phone, text, ask_id, ts],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Queues `text` for every active staff member with a usable phone and the
/// role (admins included). Bad numbers are skipped, never fatal.
pub fn notify_staff(conn: &Connection, role: Role, text: &str) {
    let rows = (|| -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare("SELECT phone, roles FROM users WHERE active = 1 AND phone <> ''")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect()
    })();
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("WhatsApp staff alert skipped: {e}");
            return;
        }
    };
    let mut seen: HashSet<String> = HashSet::new();
    for (phone, roles) in rows {
        let roles = roles_from_db(&roles);
        if !(roles.contains(&Role::Admin) || roles.contains(&role)) {
            continue;
        }
        match normalize_phone(&phone) {
            Ok(p) if seen.insert(p.clone()) => {
                if let Err(e) = enqueue(conn, "staff_alert", &p, text, None) {
                    tracing::warn!("WhatsApp staff alert not queued: {e}");
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("WhatsApp staff alert skipped for a stored phone: {e}"),
        }
    }
}

#[derive(Serialize)]
pub struct OutboxDto {
    id: Id,
    kind: String,
    to_phone: String,
    text: String,
    ask_id: Option<Id>,
    status: String,
    attempts: i64,
    last_error: String,
    wa_message_id: Option<String>,
    created_at: NaiveDateTime,
    sent_at: Option<NaiveDateTime>,
}

fn list_outbox(conn: &Connection, limit: i64) -> rusqlite::Result<Vec<OutboxDto>> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, to_phone, text, ask_id, status, attempts, last_error, wa_message_id, created_at, sent_at
         FROM whatsapp_outbox ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit], |r| {
        let dt = |i: usize| r.get::<_, Option<String>>(i).map(|s| s.and_then(|s| parse_dt(&s)));
        Ok(OutboxDto {
            id: r.get(0)?,
            kind: r.get(1)?,
            to_phone: r.get(2)?,
            text: r.get(3)?,
            ask_id: r.get(4)?,
            status: r.get(5)?,
            attempts: r.get(6)?,
            last_error: r.get(7)?,
            wa_message_id: r.get(8)?,
            created_at: dt(9)?.unwrap_or_default(),
            sent_at: dt(10)?,
        })
    })?;
    rows.collect()
}

struct Due {
    id: Id,
    to_phone: String,
    text: String,
    ask_id: Option<Id>,
    attempts: i64,
}

/// Sends everything currently due; returns `(sent, failed_this_round)`.
/// The database lock is never held across a WAHA call.
pub fn drain_outbox(db: &ChurchDb, client: &WahaClient) -> (usize, usize) {
    let (mut sent, mut failed) = (0, 0);
    loop {
        let due = {
            let conn = db.conn();
            let now_s = fmt_dt(now(&conn));
            let found: rusqlite::Result<Option<Due>> = conn
                .query_row(
                    "SELECT id, to_phone, text, ask_id, attempts FROM whatsapp_outbox
                     WHERE (status = 'pending' OR status = 'sending') AND available_at <= ?1 ORDER BY id LIMIT 1",
                    [&now_s],
                    |r| {
                        Ok(Due {
                            id: r.get(0)?,
                            to_phone: r.get(1)?,
                            text: r.get(2)?,
                            ask_id: r.get(3)?,
                            attempts: r.get(4)?,
                        })
                    },
                )
                .optional();
            match found {
                Ok(Some(d)) => {
                    // Claim it: a concurrent flush skips it for five minutes.
                    let until = fmt_dt(now(&conn) + chrono::Duration::minutes(5));
                    if conn
                        .execute("UPDATE whatsapp_outbox SET status = 'sending', available_at = ?1 WHERE id = ?2", params![until, d.id])
                        .is_err()
                    {
                        break;
                    }
                    d
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!("WhatsApp outbox read failed: {e}");
                    break;
                }
            }
        };
        match client.send_text(&due.to_phone, &due.text) {
            Ok(wa_id) => {
                sent += 1;
                let conn = db.conn();
                let ts = fmt_dt(now(&conn));
                let _ = conn.execute(
                    "UPDATE whatsapp_outbox SET status = 'sent', wa_message_id = ?1, sent_at = ?2, last_error = '' WHERE id = ?3",
                    params![wa_id, ts, due.id],
                );
                if let Some(ask) = due.ask_id {
                    let _ = conn.execute("UPDATE whatsapp_asks SET wa_message_id = ?1 WHERE id = ?2", params![wa_id, ask]);
                }
            }
            Err(e) => {
                failed += 1;
                let attempts = due.attempts + 1;
                let conn = db.conn();
                let status = if attempts >= MAX_ATTEMPTS { "failed" } else { "pending" };
                let until = fmt_dt(now(&conn) + chrono::Duration::seconds(30 * attempts));
                let err: String = e.chars().take(500).collect();
                let _ = conn.execute(
                    "UPDATE whatsapp_outbox SET status = ?1, attempts = ?2, last_error = ?3, available_at = ?4 WHERE id = ?5",
                    params![status, attempts, err, until, due.id],
                );
                if status == "pending" {
                    break; // WAHA is likely down; the rest waits for the next round.
                }
            }
        }
    }
    (sent, failed)
}

/// Starts the sending thread for single-church deployments. In multi and
/// cluster modes WhatsApp stays off (one shared number cannot serve many
/// churches); the caller logs that once.
pub fn is_single(store: &Store) -> bool {
    matches!(store, Store::Single(_))
}

pub fn start_worker(db: Arc<ChurchDb>, cfg: WhatsappConfig) {
    std::thread::spawn(move || {
        let client = WahaClient::new(cfg);
        match client.ensure_session() {
            Ok(()) => tracing::info!("WhatsApp via WAHA is on (session {})", client.cfg.session),
            Err(e) => tracing::warn!("WhatsApp session not ready: {e}. Alerts will retry from the outbox."),
        }
        loop {
            let (sent, failed) = drain_outbox(&db, &client);
            if sent > 0 || failed > 0 {
                tracing::info!("WhatsApp outbox drained: {sent} sent, {failed} failed");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

// ----------------------------------------------------------------------- asks

#[derive(Clone, Serialize)]
pub struct AskDto {
    pub id: Id,
    pub loan_id: Id,
    pub group_id: Option<Id>,
    pub event_id: Id,
    pub occurrence_start: NaiveDateTime,
    pub kind_id: Option<Id>,
    pub type_id: Option<Id>,
    pub normally: i64,
    pub reduce_to: i64,
    pub status: String,
    pub to_phone: String,
    pub wa_message_id: Option<String>,
    pub created_at: NaiveDateTime,
    pub decided_at: Option<NaiveDateTime>,
}

const ASK_COLS: &str = "id, loan_id, group_id, event_id, occurrence_start, kind_id, type_id,
    normally, reduce_to, status, to_phone, wa_message_id, created_at, decided_at";

fn row_to_ask(r: &rusqlite::Row) -> rusqlite::Result<AskDto> {
    let dt = |i: usize| r.get::<_, Option<String>>(i).map(|s| s.and_then(|s| parse_dt(&s)));
    Ok(AskDto {
        id: r.get(0)?,
        loan_id: r.get(1)?,
        group_id: r.get(2)?,
        event_id: r.get(3)?,
        occurrence_start: dt(4)?.unwrap_or_default(),
        kind_id: r.get(5)?,
        type_id: r.get(6)?,
        normally: r.get(7)?,
        reduce_to: r.get(8)?,
        status: r.get(9)?,
        to_phone: r.get(10)?,
        wa_message_id: r.get::<_, Option<String>>(11)?.filter(|s| !s.is_empty()),
        created_at: dt(12)?.unwrap_or_default(),
        decided_at: dt(13)?,
    })
}

pub fn list_asks(conn: &Connection, loan_id: Id) -> rusqlite::Result<Vec<AskDto>> {
    let mut stmt = conn.prepare(&format!("SELECT {ASK_COLS} FROM whatsapp_asks WHERE loan_id = ?1 ORDER BY id"))?;
    let rows = stmt.query_map([loan_id], row_to_ask)?;
    rows.collect()
}

fn pending_asks_for(conn: &Connection, phone: &str) -> rusqlite::Result<Vec<AskDto>> {
    let mut stmt =
        conn.prepare(&format!("SELECT {ASK_COLS} FROM whatsapp_asks WHERE to_phone = ?1 AND status = 'pending' ORDER BY id"))?;
    let rows = stmt.query_map([phone], row_to_ask)?;
    rows.collect()
}

fn msg_tail(s: &str) -> &str {
    s.rsplit('_').next().unwrap_or(s)
}

fn same_message(a: &str, b: &str) -> bool {
    a == b || msg_tail(a) == msg_tail(b)
}

/// Applies one inbound WAHA `message` payload. Returns what happened, for
/// logs and tests. Never approve bookings or loans here.
fn handle_message(conn: &mut Connection, cfg: &WhatsappConfig, payload: &Value) -> Result<&'static str, ApiError> {
    let msg_id = payload["id"].as_str().unwrap_or_default();
    if msg_id.is_empty() || payload["fromMe"].as_bool() == Some(true) {
        return Ok("ignored");
    }
    // WAHA retries webhooks: second delivery of a message is a no-op.
    let seen = conn.execute(
        "INSERT OR IGNORE INTO whatsapp_seen(wa_message_id, created_at) VALUES (?1, ?2)",
        params![msg_id, fmt_dt(now(conn))],
    )?;
    if seen == 0 {
        return Ok("duplicate");
    }
    let from = payload["from"].as_str().unwrap_or_default();
    if from.ends_with("@g.us") {
        return Ok("ignored-group");
    }
    let Some(answer) = parse_answer(payload["body"].as_str().unwrap_or_default()) else {
        return Ok("ignored-not-an-answer");
    };
    let phone = phone_from_chat(from).or_else(|| WahaClient::new(cfg.clone()).resolve_lid(from));
    let Some(phone) = phone else {
        return Ok("ignored-unknown-sender");
    };
    let pending = pending_asks_for(conn, &phone)?;
    if pending.is_empty() {
        return Ok("ignored-no-pending-ask");
    }
    let reply_id = payload["replyTo"]["id"].as_str();
    let ask = match reply_id {
        Some(r) => pending.iter().find(|a| a.wa_message_id.as_deref().is_some_and(|w| same_message(w, r))).cloned(),
        None if pending.len() == 1 => Some(pending[0].clone()),
        None => None,
    };
    let Some(ask) = ask else {
        enqueue(
            conn,
            "reply",
            &phone,
            "Thanks. Please reply YES or NO quoting the message it answers, so RoomLog knows which date you mean.",
            None,
        )?;
        return Ok("needs-quote");
    };

    let tx = conn.transaction()?;
    // Re-check under the lock: another delivery or a staff click may have won.
    let status: Option<String> =
        tx.query_row("SELECT status FROM whatsapp_asks WHERE id = ?1", [ask.id], |r| r.get(0)).optional()?;
    if status.as_deref() != Some("pending") {
        return Ok("already-decided");
    }
    let loan_status: Option<String> =
        tx.query_row("SELECT status FROM loans WHERE id = ?1", [ask.loan_id], |r| r.get(0)).optional()?;
    let ts = fmt_dt(now(&tx));
    if loan_status.as_deref() != Some("pending") {
        tx.execute("UPDATE whatsapp_asks SET status = 'expired', decided_at = ?1 WHERE id = ?2", params![ts, ask.id])?;
        enqueue(&tx, "reply", &phone, "Thanks for replying. That request is no longer pending, so nothing has changed.", None)?;
        tx.commit()?;
        return Ok("expired");
    }
    let (new_status, action, confirmation) = match answer {
        Answer::Yes => {
            crate::api::record_override(
                &tx,
                ask.event_id,
                ask.occurrence_start,
                ask.kind_id,
                ask.type_id,
                ask.reduce_to,
                &format!("Agreed on WhatsApp for loan #{}", ask.loan_id),
                Some(ask.loan_id),
            )?;
            ("agreed", "agreed", "Thank you! RoomLog has recorded that you can manage with less for that date.")
        }
        Answer::No => (
            "declined",
            "declined",
            "No problem, thanks for letting us know. RoomLog has recorded that you need your usual equipment.",
        ),
    };
    tx.execute("UPDATE whatsapp_asks SET status = ?1, decided_at = ?2 WHERE id = ?3", params![new_status, ts, ask.id])?;
    enqueue(&tx, "reply", &phone, confirmation, Some(ask.id))?;
    tx.commit()?;
    Ok(action)
}

// -------------------------------------------------------------------- handlers

fn require_cfg(st: &AppState) -> Result<WhatsappConfig, ApiError> {
    st.whatsapp
        .clone()
        .filter(|_| is_single(&st.store))
        .ok_or_else(|| ApiError::bad("WhatsApp is not configured on this server"))
}

async fn status(staff: Staff, State(st): State<AppState>, church: Church) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let Some(cfg) = st.whatsapp.clone().filter(|_| is_single(&st.store)) else {
        return Ok(Json(json!({"enabled": false})));
    };
    let (pending, failed) = {
        let conn = church.conn();
        let count = |s: &str| {
            conn.query_row("SELECT COUNT(*) FROM whatsapp_outbox WHERE status = ?1", [s], |r| r.get::<_, i64>(0))
        };
        (count("pending")? + count("sending")?, count("failed")?)
    };
    let (reachable, session, error) = match WahaClient::new(cfg.clone()).session_status() {
        Ok(v) => (true, v, Value::Null),
        Err(e) => (false, Value::Null, json!(e)),
    };
    Ok(Json(json!({
        "enabled": true, "reachable": reachable, "session": session, "error": error,
        "waha_url": cfg.base_url, "session_name": cfg.session,
        "outbox_pending": pending, "outbox_failed": failed,
    })))
}

#[derive(Deserialize)]
struct OutboxQuery {
    limit: Option<i64>,
}

async fn outbox(staff: Staff, church: Church, Query(q): Query<OutboxQuery>) -> ApiResult<Vec<OutboxDto>> {
    staff.require(Role::Admin)?;
    Ok(Json(list_outbox(&church.conn(), q.limit.unwrap_or(100).clamp(1, 500))?))
}

async fn flush(staff: Staff, State(st): State<AppState>, church: Church) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let Some(cfg) = st.whatsapp.clone().filter(|_| is_single(&st.store)) else {
        return Ok(Json(json!({"enabled": false, "sent": 0, "failed": 0})));
    };
    let (sent, failed) = drain_outbox(&church.db(), &WahaClient::new(cfg));
    Ok(Json(json!({"enabled": true, "sent": sent, "failed": failed})))
}

#[derive(Deserialize)]
struct AskIn {
    loan_id: Id,
    #[serde(default)]
    group_id: Option<Id>,
    event_id: Id,
    occurrence_start: String,
    #[serde(default)]
    kind_id: Option<Id>,
    #[serde(default)]
    type_id: Option<Id>,
    normally: i64,
    reduce_to: i64,
}

async fn create_ask(staff: Staff, State(st): State<AppState>, church: Church, Json(b): Json<AskIn>) -> ApiResult<AskDto> {
    staff.require(Role::Av)?;
    let cfg = require_cfg(&st)?;
    if b.kind_id.is_some() == b.type_id.is_some() {
        return Err(ApiError::bad("An ask reduces either a kind or a model"));
    }
    if b.reduce_to < 0 || b.reduce_to >= b.normally {
        return Err(ApiError::bad("The reduced quantity must be below the usual quantity"));
    }
    let start = parse_dt(&b.occurrence_start).ok_or_else(|| ApiError::bad("Invalid occurrence start"))?;
    let mut conn = church.conn();

    let loan: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT status, organiser_name, organisation, event_name, pickup_at FROM loans WHERE id = ?1",
            [b.loan_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((loan_status, organiser, organisation, event_name, pickup)) = loan else {
        return Err(ApiError::not_found());
    };
    if loan_status != "pending" {
        return Err(ApiError::conflict("Equipment asks only apply while the loan is pending", None));
    }
    let events = db::load_events(&conn)?;
    let ev = events.iter().find(|e| e.id == b.event_id).ok_or_else(ApiError::not_found)?;
    let group_id = b.group_id.or(ev.group_id).ok_or_else(|| ApiError::bad("That event has no regular group to ask"))?;
    let group: Option<(String, String, String)> = conn
        .query_row("SELECT name, contact_name, contact_phone FROM groups WHERE id = ?1", [group_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((group_name, contact_name, contact_phone)) = group else {
        return Err(ApiError::not_found());
    };
    let phone = normalize_phone(&contact_phone)
        .map_err(|_| ApiError::bad(format!("{group_name}'s contact phone must be in international format, e.g. +447700900123")))?;
    // The event must really occur then (same check as recording the override).
    let probe = crate::recurrence::Span::new(start, start + chrono::Duration::minutes(1));
    if !ev.rule.occurrences_in(&probe).iter().any(|s| s.start == start) {
        return Err(ApiError::bad("That event does not occur at that time"));
    }
    let dup: i64 = conn.query_row(
        "SELECT COUNT(*) FROM whatsapp_asks WHERE loan_id = ?1 AND event_id = ?2 AND occurrence_start = ?3
         AND kind_id IS ?4 AND type_id IS ?5 AND status = 'pending'",
        params![b.loan_id, b.event_id, fmt_dt(start), b.kind_id, b.type_id],
        |r| r.get(0),
    )?;
    if dup > 0 {
        return Err(ApiError::conflict("That ask has already been sent and is still pending", None));
    }

    let refs = load_refs(&conn)?;
    let want = db::want_from_db(b.kind_id, b.type_id).expect("checked above");
    let church_name = db::get_settings(&conn)?.church_name;
    let hi = contact_name.split_whitespace().next().map(|n| format!("Hi {n},")).unwrap_or_else(|| "Hi,".into());
    let who = if organisation.is_empty() { organiser } else { organisation };
    let text = format!(
        "{hi} {church_name} AV team here. {who}{} has asked to borrow AV equipment (pickup {}). \
         Could {group_name} manage with {} x {} instead of the usual {} at {} on {}?\n\n\
         Please reply YES or NO quoting this message. Thanks!",
        if event_name.is_empty() { String::new() } else { format!(" ({event_name})") },
        pickup.replace('T', " "),
        b.reduce_to,
        refs.want_name(want),
        b.normally,
        ev.title,
        fmt_dt(start).replace('T', " "),
    );
    let tx = conn.transaction()?;
    let ts = fmt_dt(now(&tx));
    tx.execute(
        "INSERT INTO whatsapp_asks(loan_id, group_id, event_id, occurrence_start, kind_id, type_id,
         normally, reduce_to, status, to_phone, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, ?10)",
        params![b.loan_id, group_id, b.event_id, fmt_dt(start), b.kind_id, b.type_id, b.normally, b.reduce_to, phone, ts],
    )?;
    let ask_id = tx.last_insert_rowid();
    let outbox_id = enqueue(&tx, "equipment_ask", &phone, &text, Some(ask_id))?;
    tx.execute("UPDATE whatsapp_asks SET outbox_id = ?1 WHERE id = ?2", params![outbox_id, ask_id])?;
    tx.commit()?;
    let _ = cfg;
    Ok(Json(conn.query_row(&format!("SELECT {ASK_COLS} FROM whatsapp_asks WHERE id = ?1"), [ask_id], row_to_ask)?))
}

async fn webhook(State(st): State<AppState>, church: Church, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let Some(cfg) = st.whatsapp.clone().filter(|_| is_single(&st.store)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let given = headers.get(WEBHOOK_SECRET_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if cfg.webhook_secret.is_empty() || given != cfg.webhook_secret {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "Bad webhook secret"}))).into_response();
    }
    if body["event"].as_str() != Some("message") {
        return Json(json!({"ok": true, "action": "ignored-event"})).into_response();
    }
    let mut conn = church.conn();
    match handle_message(&mut conn, &cfg, &body["payload"]) {
        Ok(action) => Json(json!({"ok": true, "action": action})).into_response(),
        Err(e) => {
            tracing::warn!("WhatsApp webhook not applied: {e}");
            // Acknowledge anyway: retrying a bad payload will not fix it, and
            // the seen-row (when written) must not be replayed either.
            Json(json!({"ok": true, "action": "error"})).into_response()
        }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/whatsapp/status", get(status))
        .route("/api/whatsapp/outbox", get(outbox))
        .route("/api/whatsapp/flush", post(flush))
        .route("/api/whatsapp/asks", post(create_ask))
        .route("/api/whatsapp/webhook", post(webhook))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn phones_normalise_or_refuse() {
        assert_eq!(normalize_phone("+44 7700 900123").unwrap(), "447700900123");
        assert_eq!(normalize_phone("0044-7700-900123").unwrap(), "447700900123");
        assert_eq!(normalize_phone("+1 (415) 555-0123").unwrap(), "14155550123");
        assert!(normalize_phone("07700 900123").is_err());
        assert!(normalize_phone("0400").is_err());
        assert!(normalize_phone("+44 call me").is_err());
        assert_eq!(phone_from_chat("447700900123@c.us").unwrap(), "447700900123");
        assert_eq!(phone_from_chat("12025551234@g.us"), None);
        assert_eq!(phone_from_chat("123456@lid"), None);
    }

    #[test]
    fn answers_take_first_word() {
        assert_eq!(parse_answer("YES"), Some(Answer::Yes));
        assert_eq!(parse_answer("Yes, fine"), Some(Answer::Yes));
        assert_eq!(parse_answer("no"), Some(Answer::No));
        assert_eq!(parse_answer("Can't do that date"), Some(Answer::No));
        assert_eq!(parse_answer("👍"), Some(Answer::Yes));
        assert_eq!(parse_answer("Maybe"), None);
        assert_eq!(parse_answer(""), None);
    }
}
