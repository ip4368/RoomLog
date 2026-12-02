//! "Download your info": a file of everything RoomLog holds about a person,
//! for them to keep (the rights of access and portability, Art. 15 and 20 of
//! UK and EU GDPR).
//!
//! * Organisers download the details of a request from its private status link
//!   (`bookings::public_data`, `api::public_loan_data`). The link is the proof
//!   that it's theirs, as it is for seeing and cancelling the request.
//! * Staff download their own account from Settings (`GET /api/me/data`).
//!
//! Each file starts with `about`: who holds the data, why, who sees it, where it
//! came from, how long it's kept and what the person can do about it. Keep
//! those texts true when what RoomLog does changes.
//!
//! Decisions are recorded by the decider's name at the time, so a staff
//! member who has since been renamed won't see decisions made under the old name.
//!
//! Left out, on purpose: staff's private notes on a request and who decided it
//! (staff's own words and names; a church can still give them out on request),
//! status-link and session tokens, and anyone else's details.

use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::api::{ApiError, AppState, now};
use crate::auth::Staff;
use crate::db::{self, fmt_dt, parse_dt};
use crate::tenancy::Church;

/// Where a person's data came from and what it's used for, in their words.
pub struct About<'a> {
    pub what: &'a str,
    pub why: &'a str,
    pub who_sees_it: String,
    pub source: &'a str,
    pub kept: String,
}

/// The `about` section of a download.
fn about(conn: &Connection, a: About) -> rusqlite::Result<Value> {
    let church = db::get_settings(conn)?.church_name;
    Ok(json!({
        "what_this_is": format!("Everything {church} holds about you in RoomLog for {}, as it was on {}.",
            a.what, now(conn).format("%-d %B %Y at %H:%M")),
        "held_by": church,
        "why": a.why,
        "who_sees_it": a.who_sees_it,
        "where_it_came_from": a.source,
        "how_long_it_is_kept": a.kept,
        "your_rights": format!(
            "You can ask {church} for a copy of your details (this file is one), to correct them, to delete them, \
             or to stop using them while something is sorted out. If you're unhappy with how they're handled, \
             you can complain to your data protection authority: in the UK the Information Commissioner's Office \
             (ico.org.uk), in the EU the authority in your country."),
    }))
}

/// How long an organiser's details are kept.
pub fn organiser_retention(conn: &Connection) -> rusqlite::Result<String> {
    let church = db::get_settings(conn)?.church_name;
    let months = crate::privacy::policy(conn)?.retention_months;
    Ok(format!(
        "{months} months after the request ends, or sooner if you delete them (Delete my details, on the page \
         this came from). To have {church} stop using them for a while instead, ask {church}."
    ))
}

/// A download as a JSON file: `roomlog-<stem>-<date>.json`.
pub fn file(conn: &Connection, stem: &str, about_: About, data: Value) -> Result<Response, ApiError> {
    let mut body = json!({ "about": about(conn, about_)? });
    if let (Some(out), Value::Object(fields)) = (body.as_object_mut(), data) {
        out.extend(fields);
    }
    let name = format!("roomlog-{stem}-{}.json", now(conn).format("%Y-%m-%d"));
    let text = serde_json::to_string_pretty(&body).unwrap_or_default();
    Ok((
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        text,
    )
        .into_response())
}

/// WhatsApp messages sent about a request: they carry its status link
/// (`/booking/<token>` or `/status/<token>`). Tokens are letters and digits, so
/// they're safe inside LIKE.
pub fn messages_with_link(conn: &Connection, path: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT to_phone, body, status, created_at, sent_at FROM whatsapp_outbox
         WHERE body LIKE '%' || ?1 || '%' ORDER BY id",
    )?;
    let rows = stmt.query_map([path], |r| {
        Ok(json!({
            "to": r.get::<_, String>(0)?,
            "text": r.get::<_, String>(1)?,
            "status": r.get::<_, String>(2)?,
            "queued_at": parse_dt(&r.get::<_, String>(3)?),
            "sent_at": r.get::<_, Option<String>>(4)?.and_then(|s| parse_dt(&s)),
        }))
    })?;
    rows.collect()
}

/// `GET /api/me/data`: a staff member's own account, the requests they
/// decided (as references; organisers' details are theirs, not this person's),
/// their signed-in devices, the activity log's entries about them and the
/// WhatsApp messages sent to them.
async fn my_data(staff: Staff, church: Church) -> Result<Response, ApiError> {
    let conn = church.conn();
    let account = conn.query_row(
        "SELECT username, display_name, email, phone, whatsapp, roles, active, created_at FROM users WHERE id = ?1",
        [staff.id],
        |r| {
            Ok(json!({
                "username": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "email": r.get::<_, String>(2)?,
                "phone": r.get::<_, String>(3)?,
                "whatsapp_messages": r.get::<_, bool>(4)?,
                "roles": staff.roles,
                "active": r.get::<_, bool>(6)?,
                "created_at": parse_dt(&r.get::<_, String>(7)?),
            }))
        },
    )?;

    let mut stmt = conn.prepare(
        "SELECT device, created_at, last_seen_at, expires_at FROM sessions WHERE user_id = ?1 AND expires_at > ?2 ORDER BY expires_at",
    )?;
    let opt_dt = |v: Option<String>| v.and_then(|s| parse_dt(&s));
    let signed_in: Vec<Value> = stmt
        .query_map(params![staff.id, fmt_dt(now(&conn))], |r| {
            Ok(json!({
                "device": r.get::<_, String>(0)?,
                "since": opt_dt(r.get(1)?),
                "last_used": opt_dt(r.get(2)?),
                "signed_in_until": parse_dt(&r.get::<_, String>(3)?),
            }))
        })?
        .collect::<Result<_, _>>()?;

    // Decisions are recorded by name ("Olive Office", or "Olive Office (WhatsApp)" for a vote).
    let by_whatsapp = format!("{} (WhatsApp)", staff.display_name);
    let decided = |sql: &str, kind: &str| -> rusqlite::Result<Vec<Value>> {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![staff.display_name, by_whatsapp], |r| {
            Ok(json!({
                "request": format!("{kind} #{}", r.get::<_, i64>(0)?),
                "status": r.get::<_, String>(1)?,
                "at": r.get::<_, Option<String>>(2)?.and_then(|s| parse_dt(&s)),
                "via_whatsapp": r.get::<_, String>(3)? != staff.display_name,
            }))
        })?;
        rows.collect()
    };
    let mut decisions = decided(
        "SELECT id, status, decided_at, decided_by FROM bookings WHERE decided_by IN (?1, ?2) ORDER BY id",
        "Room booking",
    )?;
    decisions.extend(decided(
        "SELECT id, status, updated_at, decided_by FROM loans WHERE decided_by IN (?1, ?2) ORDER BY id",
        "Equipment loan",
    )?);

    let mut stmt = conn.prepare(
        "SELECT to_phone, body, status, answer, created_at, sent_at FROM whatsapp_outbox WHERE user_id = ?1 ORDER BY id",
    )?;
    let messages: Vec<Value> = stmt
        .query_map([staff.id], |r| {
            Ok(json!({
                "to": r.get::<_, String>(0)?,
                "text": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "your_answer": r.get::<_, String>(3)?,
                "queued_at": parse_dt(&r.get::<_, String>(4)?),
                "sent_at": r.get::<_, Option<String>>(5)?.and_then(|s| parse_dt(&s)),
            }))
        })?
        .collect::<Result<_, _>>()?;

    let church_name = db::get_settings(&conn)?.church_name;
    file(
        &conn,
        "my-account",
        About {
            what: "your staff account",
            why: "To let you log in to RoomLog, decide what you can change, and record which requests you approved or declined.",
            who_sees_it: format!(
                "{church_name}'s RoomLog administrators see your account. Everyone with a login sees your name on the requests you decided."
            ),
            source: "An administrator set up your account, or you did when you signed your church up. What you do in RoomLog adds to it.",
            kept: "Until an administrator deletes your account. Your name stays on the requests you decided, as a record of who \
                   decided them."
                .to_string(),
        },
        json!({
            "account": account,
            "signed_in_devices": signed_in,
            "requests_you_decided": decisions,
            "activity": crate::audit::for_user(&conn, staff.id)?,
            "whatsapp_messages_to_you": messages,
        }),
    )
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/me/data", get(my_data))
}
