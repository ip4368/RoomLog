//! People's control over their own details (docs/gdpr-plan.md, B2 and B3):
//! organisers correct, pause and delete theirs from a request's status link.
//! Staff do the same for their account in `auth`.
//!
//! **Pausing** a request (the right to restriction) hides the organiser's
//! details from staff everywhere: `bookings::get_booking`/`load_bookings` and
//! `api::get_loan`/`loan_summaries` mask them, and only the status-link paths
//! read the real values. A paused request can't be decided or edited by staff,
//! and nothing is sent to the organiser, until they resume it.
//!
//! **Deleting** depersonalises a request: the contact details, notes, messages,
//! title and who decided are removed, and the status link stops working. The
//! room and equipment record stays (room, dates, equipment, status, linked
//! group), so availability, history and counts stay right. The 12-month
//! clean-up (B1) will use the same functions.
//!
//! What an organiser can do depends on where the request is:
//!
//! | Request | Pause | Delete |
//! |---|---|---|
//! | Pending | yes (on hold) | yes: it's cancelled too |
//! | Approved, still to happen (or equipment not yet collected) | no | "cancel and delete" |
//! | Equipment collected, not back | no | no: return it first |
//! | Declined, cancelled, returned, or over | yes | yes |
//!
//! The church needs the organiser's details while it's holding a room or
//! equipment for them, so those can't be paused or deleted without cancelling.

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, clean, now, random_token, required};
use crate::auth::{Role, Staff};
use crate::db::fmt_dt;
use crate::engine::Id;
use crate::tenancy::Church;

/// Shown to staff instead of a deleted organiser's name.
pub const REMOVED: &str = "Removed";
/// Shown to staff instead of the details of a request its organiser paused.
pub const PAUSED: &str = "Paused by the organiser";
/// Shown to staff instead of a paused booking's title.
pub const PAUSED_TITLE: &str = "Paused request";

/// What an organiser can do with their request now. `finished`: declined,
/// cancelled, returned, or (bookings) its last date is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delete {
    /// Delete straight away (a pending request is cancelled first).
    Now,
    /// Only by cancelling it too.
    Cancel,
    /// Not online (equipment is out).
    No,
}

pub fn can_pause(status: &str, finished: bool) -> bool {
    status == "pending" || finished
}

pub fn can_delete(status: &str, finished: bool) -> Delete {
    if status == "pending" || finished {
        Delete::Now
    } else if status == "approved" {
        Delete::Cancel
    } else {
        Delete::No
    }
}

/// The `rights` part of a status-link response, for the page's buttons.
pub fn rights_json(status: &str, finished: bool, paused: bool) -> Value {
    json!({
        "paused": paused,
        "can_pause": paused || can_pause(status, finished),
        "delete": match can_delete(status, finished) {
            Delete::Now => "now",
            Delete::Cancel => "cancel",
            Delete::No => "no",
        },
    })
}

/// Refuses a staff action on a paused request.
pub fn refuse_if_paused(paused: bool) -> Result<(), ApiError> {
    if paused {
        return Err(ApiError::conflict("The organiser has paused this request. It can't be changed until they resume it.", None));
    }
    Ok(())
}

// ------------------------------------------------------------------ correct

#[derive(Deserialize)]
pub struct ContactIn {
    #[serde(default)]
    pub organiser_name: String,
    #[serde(default)]
    pub organisation: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub phone: String,
}

pub struct Contact {
    pub name: String,
    pub organisation: String,
    pub email: String,
    pub phone: String,
}

/// Checks corrected contact details as the public forms do.
pub fn clean_contact(b: &ContactIn) -> Result<Contact, ApiError> {
    let c = Contact {
        name: required(&b.organiser_name, "Your name")?,
        organisation: clean(&b.organisation, "Organisation")?,
        email: clean(&b.email, "Email")?,
        phone: clean(&b.phone, "Phone")?,
    };
    if c.email.is_empty() && c.phone.is_empty() {
        return Err(ApiError::bad("Please give an email or phone number so we can reach you"));
    }
    Ok(c)
}

/// Saves corrected contact details on a booking or loan. Without a phone
/// number there are no WhatsApp updates.
pub fn correct(conn: &Connection, table: Table, id: Id, c: &Contact) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "UPDATE {} SET organiser_name = ?1, organisation = ?2, email = ?3, phone = ?4,
                 whatsapp_updates = whatsapp_updates AND ?4 <> '', updated_at = ?5 WHERE id = ?6",
            table.name()
        ),
        params![c.name, c.organisation, c.email, c.phone, fmt_dt(now(conn)), id],
    )?;
    Ok(())
}

// -------------------------------------------------------------------- pause

#[derive(Clone, Copy)]
pub enum Table {
    Bookings,
    Loans,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Bookings => "bookings",
            Table::Loans => "loans",
        }
    }
}

/// Pauses or resumes a request. A booking that became an event (approved,
/// and over by now) has the event's title hidden too, and put back.
pub fn set_paused(conn: &Connection, table: Table, id: Id, paused: bool) -> rusqlite::Result<()> {
    let at = paused.then(|| fmt_dt(now(conn)));
    conn.execute(&format!("UPDATE {} SET paused_at = ?1 WHERE id = ?2", table.name()), params![at, id])?;
    if let Table::Bookings = table {
        const EVENT: &str = "WHERE id = (SELECT event_id FROM bookings WHERE id = ?1)";
        if paused {
            conn.execute(&format!("UPDATE events SET title = ?2 {EVENT}"), params![id, PAUSED_TITLE])?;
        } else {
            conn.execute(&format!("UPDATE events SET title = (SELECT title FROM bookings WHERE id = ?1) {EVENT}"), [id])?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------- delete

/// Removes everything personal from a booking, keeping the room record. The
/// status link stops working.
pub fn depersonalise_booking(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    let token: String = conn.query_row("SELECT token FROM bookings WHERE id = ?1", [id], |r| r.get(0))?;
    let title = format!("Booking #{id}");
    // Messages about it: updates to the organiser carry its link; polls to staff name them.
    conn.execute("DELETE FROM whatsapp_outbox WHERE body LIKE '%/booking/' || ?1 || '%'", [&token])?;
    forget_polls(conn, "purpose = 'booking'", id)?;
    conn.execute(
        "UPDATE occurrence_overrides SET note = '' WHERE event_id = (SELECT event_id FROM bookings WHERE id = ?1)",
        [id],
    )?;
    conn.execute("UPDATE events SET title = ?1 WHERE id = (SELECT event_id FROM bookings WHERE id = ?2)", params![title, id])?;
    conn.execute(
        "UPDATE bookings SET title = ?1, organiser_name = ?2, organisation = '', email = '', phone = '', notes = '',
             admin_notes = '', message_to_organiser = '', decided_by = '', whatsapp_updates = 0, public_title = 0,
             token = ?3, paused_at = NULL, anonymised_at = ?4
         WHERE id = ?5",
        params![title, REMOVED, gone_token(), fmt_dt(now(conn)), id],
    )?;
    Ok(())
}

/// Removes everything personal from a loan request, keeping the equipment
/// record. The status link stops working.
pub fn depersonalise_loan(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    let token: String = conn.query_row("SELECT token FROM loans WHERE id = ?1", [id], |r| r.get(0))?;
    // Updates to the organiser carry its link; polls to staff and asks to groups name them.
    conn.execute("DELETE FROM whatsapp_outbox WHERE body LIKE '%/status/' || ?1 || '%'", [&token])?;
    forget_polls(conn, "purpose IN ('loan', 'ask')", id)?;
    conn.execute("UPDATE occurrence_overrides SET note = '' WHERE loan_id = ?1", [id])?;
    conn.execute(
        "UPDATE loans SET organiser_name = ?1, organisation = '', email = '', phone = '', event_name = '',
             event_location = '', notes = '', admin_notes = '', message_to_organiser = '', decided_by = '',
             whatsapp_updates = 0, token = ?2, paused_at = NULL, anonymised_at = ?3
         WHERE id = ?4",
        params![REMOVED, gone_token(), fmt_dt(now(conn)), id],
    )?;
    Ok(())
}

/// Polls about a request: unsent ones are dropped; sent ones lose their text
/// (which names the organiser) but stay, so a late vote is still recognised
/// and the voter told the request is gone.
fn forget_polls(conn: &Connection, which: &str, id: Id) -> rusqlite::Result<()> {
    conn.execute(&format!("DELETE FROM whatsapp_outbox WHERE {which} AND target_id = ?1 AND status = 'pending'"), [id])?;
    conn.execute(&format!("UPDATE whatsapp_outbox SET body = '(removed)' WHERE {which} AND target_id = ?1"), [id])?;
    Ok(())
}

/// A token nobody has, so the old status link stops working.
fn gone_token() -> String {
    format!("gone-{}", random_token(32))
}

// ------------------------------------------------- data-protection settings

/// A church's data-protection settings (Settings → Data protection), kept in
/// `settings`. See docs/gdpr-plan.md, A1.
#[derive(Clone, Debug, serde::Serialize, Deserialize)]
pub struct Policy {
    /// Who the controller is: the church's legal name. Empty: the church name.
    #[serde(default)]
    pub controller: String,
    /// Where people (and the operator, about a breach) reach the church about
    /// their data. Required when hosting many churches.
    #[serde(default)]
    pub contact_email: String,
    /// A data protection officer, if the church has one.
    #[serde(default)]
    pub officer: String,
    /// The church's own privacy notice, instead of the one RoomLog writes.
    #[serde(default)]
    pub notice_url: String,
    /// Extra text added to RoomLog's notice (e.g. the church's charity number).
    #[serde(default)]
    pub notice_text: String,
    /// Months after a request ends before the organiser's details are removed.
    #[serde(default = "default_retention")]
    pub retention_months: i64,
    /// Months the activity log is kept.
    #[serde(default = "default_retention")]
    pub audit_months: i64,
}

fn default_retention() -> i64 {
    12
}

pub const RETENTION_RANGE: std::ops::RangeInclusive<i64> = 1..=72;
pub const AUDIT_RANGE: std::ops::RangeInclusive<i64> = 6..=36;

const POLICY_KEYS: [&str; 7] =
    ["dp_controller", "dp_contact_email", "dp_officer", "dp_notice_url", "dp_notice_text", "retention_months", "audit_months"];

pub fn policy(conn: &Connection) -> rusqlite::Result<Policy> {
    let get = |k: &str| crate::db::get_setting(conn, k).map(Option::unwrap_or_default);
    let months = |k: &str, range: std::ops::RangeInclusive<i64>| -> rusqlite::Result<i64> {
        Ok(get(k)?.parse().ok().filter(|m| range.contains(m)).unwrap_or(12))
    };
    Ok(Policy {
        controller: get(POLICY_KEYS[0])?,
        contact_email: get(POLICY_KEYS[1])?,
        officer: get(POLICY_KEYS[2])?,
        notice_url: get(POLICY_KEYS[3])?,
        notice_text: get(POLICY_KEYS[4])?,
        retention_months: months(POLICY_KEYS[5], RETENTION_RANGE)?,
        audit_months: months(POLICY_KEYS[6], AUDIT_RANGE)?,
    })
}

/// Checks and saves the settings. `hosted`: a contact email is required.
pub fn save_policy(conn: &Connection, p: &Policy, hosted: bool) -> Result<Policy, ApiError> {
    let email = clean(&p.contact_email, "Contact email")?;
    if hosted && email.is_empty() {
        return Err(ApiError::bad("Give an email address people can write to about their data"));
    }
    if !email.is_empty() && !email.contains('@') {
        return Err(ApiError::bad("The contact email doesn't look right"));
    }
    let url = clean(&p.notice_url, "Privacy notice address")?;
    if !url.is_empty() && !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(ApiError::bad("The privacy notice address must start with https://"));
    }
    if !RETENTION_RANGE.contains(&p.retention_months) {
        return Err(ApiError::bad("Keep organisers' details for 1 to 72 months"));
    }
    if !AUDIT_RANGE.contains(&p.audit_months) {
        return Err(ApiError::bad("Keep the activity log for 6 to 36 months"));
    }
    let values = [
        clean(&p.controller, "Organisation name")?,
        email,
        clean(&p.officer, "Data protection officer")?,
        url,
        clean(&p.notice_text, "Extra text")?,
        p.retention_months.to_string(),
        p.audit_months.to_string(),
    ];
    for (k, v) in POLICY_KEYS.iter().zip(values) {
        crate::db::set_setting(conn, k, &v)?;
    }
    Ok(policy(conn)?)
}

/// The privacy notice RoomLog writes for a church (`/privacy`), as sections of
/// paragraphs. Keep it true to what RoomLog does (docs/gdpr-plan.md, A2).
pub fn notice(conn: &Connection, hosted: bool) -> rusqlite::Result<Value> {
    let p = policy(conn)?;
    let church = crate::db::get_settings(conn)?.church_name;
    let who = if p.controller.is_empty() { church.clone() } else { p.controller.clone() };
    let months = p.retention_months;
    let contact = if p.contact_email.is_empty() {
        format!("Ask {church}'s office.")
    } else {
        format!("Email {}.", p.contact_email)
    };
    let mut sections = vec![
        json!({ "heading": "Who we are", "paragraphs": [
            format!("{who} decides how the details on this site are used (we are the \"controller\"). {contact}"),
            if p.officer.is_empty() { String::new() } else { format!("Our data protection officer: {}.", p.officer) },
        ]}),
        json!({ "heading": "What we collect, and why", "paragraphs": [
            "When you ask to book a room or borrow equipment: your name, organisation, email or phone number, the \
             event, the dates, what you need and any notes. We use them to decide your request, keep the room or \
             equipment for you, and get in touch about it. That's a step towards an agreement with you, which is our \
             lawful basis.",
            "For the church's regular groups: the name, phone and email of each group's contact, so we can arrange \
             rooms and equipment with them. That rests on our legitimate interest in running the church's rooms.",
            "For staff: name, username, email, phone, role and login sessions, so they can use this site, and a log \
             of what accounts do (logins, changes to settings and accounts, downloads), to keep the site secure.",
            "Please don't put health or other sensitive details in notes. We don't need them.",
        ]}),
        json!({ "heading": "Who sees it", "paragraphs": [
            "Staff who handle room bookings see the details of room requests; staff who handle equipment see the \
             details of loan requests and the regular groups' contacts; our administrators see everything. We don't \
             sell your details or share them for marketing.",
            "The public calendar shows a booked room as \"Booked\" unless you chose to show your event's name. If we \
             need to ask a regular group to manage with less equipment for your event, we tell them your \
             organisation's name and the dates, not your contact details.",
        ]}),
        json!({ "heading": "How long we keep it", "paragraphs": [
            format!("Your name, contact details and notes are removed {months} months after your request ends \
                     (whether it went ahead, was declined or was cancelled). We keep a record that the room or \
                     equipment was used, without anything about you."),
            "Backup copies are kept for up to 30 days, and anything deleted is deleted again if a backup is ever \
             restored.".to_string(),
        ]}),
        json!({ "heading": "Your rights, and how to use them", "paragraphs": [
            "Every request has a private link (shown when you send it). There you can see the details we hold, \
             correct them, download them, pause the request so we can't see your details for now, or delete them.",
            format!("If you've lost the link, or you're a group contact or member of staff, {}", if p.contact_email.is_empty() {
                format!("ask {church}'s office.")
            } else {
                format!("email {}. We reply within a month.", p.contact_email)
            }),
            "You can complain to your data protection authority: in the UK the Information Commissioner's Office \
             (ico.org.uk), in the EU the authority in your country.".to_string(),
        ]}),
        json!({ "heading": "Cookies and storage", "paragraphs": [
            "Staff get one cookie that keeps them logged in. Your browser remembers the links to requests you sent \
             from it, and calendar preferences, on your device only; the home page has a button to forget them. \
             There are no analytics, adverts or trackers.",
        ]}),
    ];
    let operator = std::env::var("OPERATOR_NAME").ok().filter(|v| !v.trim().is_empty());
    if hosted {
        let text = match (&operator, std::env::var("OPERATOR_PRIVACY_URL").ok().filter(|v| !v.trim().is_empty())) {
            (Some(o), Some(u)) => format!("This site is run for us by {o}, who stores the details on our behalf and only as we instruct ({u})."),
            (Some(o), None) => format!("This site is run for us by {o}, who stores the details on our behalf and only as we instruct."),
            _ => "This site is run for us by a hosting provider, who stores the details on our behalf and only as we instruct.".into(),
        };
        sections.push(json!({ "heading": "Where it's kept", "paragraphs": [text,
            "The details are kept in the UK or the European Union."] }));
    }
    if !p.notice_text.is_empty() {
        sections.push(json!({ "heading": "More from us", "paragraphs": [p.notice_text] }));
    }
    for s in &mut sections {
        if let Some(ps) = s["paragraphs"].as_array_mut() {
            ps.retain(|v| v.as_str().is_some_and(|t| !t.is_empty()));
        }
    }
    Ok(json!({ "church_name": church, "controller": who, "url": p.notice_url, "sections": sections }))
}

// ---------------------------------------------------------------- handlers

/// Hosting many churches (multi or cluster): the operator is a processor.
pub fn hosted(st: &AppState) -> bool {
    st.store.platform().is_some()
}

async fn get_policy(_: Staff, church: Church) -> ApiResult<Policy> {
    Ok(Json(policy(&church.conn())?))
}

async fn put_policy(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Extension(client): Extension<crate::limits::Client>,
    Json(b): Json<Policy>,
) -> ApiResult<Policy> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let saved = save_policy(&conn, &b, hosted(&st))?;
    let detail = format!("keep organisers' details {} months, activity {} months", saved.retention_months, saved.audit_months);
    crate::audit::record(&conn, &crate::audit::Actor::staff(&staff, &client.0), "data protection settings changed", "church", &detail);
    Ok(Json(saved))
}

async fn public_notice(State(st): State<AppState>, church: Church) -> ApiResult<Value> {
    Ok(Json(notice(&church.conn(), hosted(&st))?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/settings/data-protection", get(get_policy).put(put_policy))
        .route("/api/public/privacy", get(public_notice))
        .route("/api/terms/accept", axum::routing::post(post_accept_terms))
}

// -------------------------------------------------------- terms and the DPA

/// The version of the operator's terms of service and data processing
/// agreement (docs/legal/terms.md, dpa.md). Raise it when they change: every
/// hosted church's admins are then asked to accept the new version.
pub const TERMS_VERSION: &str = "2026-12";

/// Where the operator publishes its documents, for links (`OPERATOR_*_URL`).
pub fn operator_links() -> Value {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    json!({
        "name": env("OPERATOR_NAME"),
        "terms_url": env("OPERATOR_TERMS_URL"),
        "dpa_url": env("OPERATOR_DPA_URL"),
        "privacy_url": env("OPERATOR_PRIVACY_URL"),
    })
}

/// Records that `by` accepted the current terms and DPA for the church.
pub fn accept_terms(conn: &Connection, by: &str) -> rusqlite::Result<()> {
    crate::db::set_setting(conn, "terms_version", TERMS_VERSION)?;
    crate::db::set_setting(conn, "terms_accepted_by", by)?;
    crate::db::set_setting(conn, "terms_accepted_at", &fmt_dt(chrono::Utc::now().naive_utc()))
}

/// The terms an admin of a hosted church still has to accept, if any.
pub fn terms_to_accept(conn: &Connection) -> rusqlite::Result<Option<Value>> {
    let accepted = crate::db::get_setting(conn, "terms_version")?.unwrap_or_default();
    Ok((accepted != TERMS_VERSION).then(|| json!({ "version": TERMS_VERSION, "links": operator_links() })))
}

async fn post_accept_terms(
    State(st): State<AppState>,
    staff: Staff,
    church: Church,
    Extension(client): Extension<crate::limits::Client>,
) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    if !hosted(&st) {
        return Err(ApiError::not_found());
    }
    let conn = church.conn();
    accept_terms(&conn, &format!("{} ({})", staff.display_name, staff.username))?;
    crate::audit::record(&conn, &crate::audit::Actor::staff(&staff, &client.0), "terms accepted", "church", &format!("version {TERMS_VERSION}"));
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------- erasure journal (B5)
//
// Every erasure someone asked for is written to `erasures`, so that restoring
// a copy made before it doesn't bring the data back: after a restore, the
// journal of the live database (or the newest copy) is applied to the
// restored one (`apply_journal`). Ids can be reused once the newest row is
// deleted, so each entry also carries the row's `created_at` (a group's name),
// and is only applied to a row that still matches.

/// What can be erased, and how to identify the row.
const ERASABLE: &[(&str, &str, &str)] = &[
    // (what, table, fingerprint column)
    ("depersonalise-booking", "bookings", "created_at"),
    ("delete-booking", "bookings", "created_at"),
    ("depersonalise-loan", "loans", "created_at"),
    ("delete-loan", "loans", "created_at"),
    ("delete-user", "users", "created_at"),
    ("clear-group-contact", "groups", "name"),
    ("delete-group", "groups", "name"),
];

fn erasable(what: &str) -> Option<(&'static str, &'static str)> {
    ERASABLE.iter().find(|(w, _, _)| *w == what).map(|(_, t, f)| (*t, *f))
}

/// Notes an erasure, before it's made (the fingerprint is read from the row).
pub fn note_erasure(conn: &Connection, what: &str, row_id: Id) -> rusqlite::Result<()> {
    let Some((table, col)) = erasable(what) else { return Ok(()) };
    let fingerprint: String = conn
        .query_row(&format!("SELECT COALESCE({col}, '') FROM {table} WHERE id = ?1"), [row_id], |r| r.get(0))
        .optional()?
        .unwrap_or_default();
    conn.execute(
        "INSERT INTO erasures(at, what, row_id, fingerprint) VALUES (?1, ?2, ?3, ?4)",
        params![fmt_dt(chrono::Utc::now().naive_utc()), what, row_id, fingerprint],
    )?;
    Ok(())
}

/// For depersonalised requests: `table` is "bookings" or "loans".
pub fn journal(conn: &Connection, table: &str, id: Id) -> rusqlite::Result<()> {
    note_erasure(conn, if table == "bookings" { "depersonalise-booking" } else { "depersonalise-loan" }, id)
}

/// Staff delete a booking request: the row, and messages about it, go.
pub fn forget_booking(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    note_erasure(conn, "delete-booking", id)?;
    depersonalise_booking(conn, id)?;
    conn.execute("DELETE FROM bookings WHERE id = ?1", [id])?;
    Ok(())
}

/// Staff delete a loan request.
pub fn forget_loan(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    note_erasure(conn, "delete-loan", id)?;
    depersonalise_loan(conn, id)?;
    conn.execute("DELETE FROM loans WHERE id = ?1", [id])?;
    Ok(())
}

/// Removes a group contact's details (keeping the group).
pub fn clear_group_contact(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE groups SET contact_name = '', contact_phone = '', contact_email = '', contact_informed_at = NULL WHERE id = ?1",
        [id],
    )?;
    conn.execute("DELETE FROM whatsapp_outbox WHERE group_id = ?1", [id])?;
    Ok(())
}

/// Applies `source`'s erasure journal to `target` (a restored copy), and
/// copies the entries across. Returns how many rows were erased again.
pub fn apply_journal(target: &Connection, source: &Connection) -> rusqlite::Result<usize> {
    let mut stmt = source.prepare("SELECT at, what, row_id, fingerprint FROM erasures ORDER BY id")?;
    let entries: Vec<(String, String, Id, String)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
    let mut redone = 0;
    for (at, what, id, fingerprint) in entries {
        let already: bool = target.query_row(
            "SELECT EXISTS (SELECT 1 FROM erasures WHERE at = ?1 AND what = ?2 AND row_id = ?3)",
            params![at, what, id],
            |r| r.get(0),
        )?;
        if !already {
            target.execute(
                "INSERT INTO erasures(at, what, row_id, fingerprint) VALUES (?1, ?2, ?3, ?4)",
                params![at, what, id, fingerprint],
            )?;
        }
        let Some((table, col)) = erasable(&what) else { continue };
        let matches: bool = target.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?1 AND COALESCE({col}, '') = ?2)"),
            params![id, fingerprint],
            |r| r.get(0),
        )?;
        if !matches {
            continue;
        }
        match what.as_str() {
            "depersonalise-booking" => {
                let done: bool = target.query_row("SELECT anonymised_at IS NOT NULL FROM bookings WHERE id = ?1", [id], |r| r.get(0))?;
                if done {
                    continue;
                }
                depersonalise_booking(target, id)?;
            }
            "depersonalise-loan" => {
                let done: bool = target.query_row("SELECT anonymised_at IS NOT NULL FROM loans WHERE id = ?1", [id], |r| r.get(0))?;
                if done {
                    continue;
                }
                depersonalise_loan(target, id)?;
            }
            "delete-booking" => {
                depersonalise_booking(target, id)?;
                target.execute("DELETE FROM bookings WHERE id = ?1", [id])?;
            }
            "delete-loan" => {
                depersonalise_loan(target, id)?;
                target.execute("DELETE FROM loans WHERE id = ?1", [id])?;
            }
            "delete-user" => {
                target.execute("DELETE FROM whatsapp_outbox WHERE user_id = ?1", [id])?;
                target.execute("DELETE FROM users WHERE id = ?1", [id])?;
            }
            "clear-group-contact" => {
                let empty: bool = target.query_row(
                    "SELECT contact_name = '' AND contact_phone = '' AND contact_email = '' FROM groups WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )?;
                if empty {
                    continue;
                }
                clear_group_contact(target, id)?;
            }
            "delete-group" => {
                target.execute("DELETE FROM groups WHERE id = ?1", [id])?;
            }
            _ => continue,
        }
        redone += 1;
    }
    Ok(redone)
}
