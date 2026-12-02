//! Privacy/GDPR tooling: audit log, per-person search/export/erasure,
//! restriction, retention, and rights-request tracking. See docs/privacy/.
//!
//! Erasure safety rule: a name alone never erases. Search by name to find
//! records, then erase by email/phone or by the explicit record ids search
//! returned — two people called Pat must never be erased as one.

use axum::extract::{Path, Query};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Months, NaiveDateTime};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, clean, now, random_token, required};
use crate::auth::{Role, Staff};
use crate::db::{self, fmt_dt};
use crate::engine::Id;
use crate::tenancy::Church;

/// How long an organiser status link stays usable after the request closes.
/// Open requests never expire; the link is how the organiser follows them.
const CLOSED_LINK_DAYS: i64 = 365;

/// True when an organiser status/cancel link should no longer work.
pub fn organiser_link_expired(closed: bool, updated_at: NaiveDateTime, at: NaiveDateTime) -> bool {
    closed && at - updated_at > Duration::days(CLOSED_LINK_DAYS)
}

// ------------------------------------------------------------------- audit

/// Records who did what to personal data. `detail` carries ids and counts
/// only — never email addresses, phone numbers, names, or message bodies.
pub fn audit(
    conn: &Connection,
    actor: Option<&Staff>,
    actor_label: &str,
    action: &str,
    object_type: &str,
    object_id: Option<Id>,
    detail: &str,
) -> rusqlite::Result<()> {
    let (user_id, label) = match actor {
        Some(s) => (Some(s.id), s.display_name.clone()),
        None => (None, actor_label.to_string()),
    };
    let detail: String = detail.chars().take(500).collect();
    conn.execute(
        "INSERT INTO audit_log(at, actor_user_id, actor_label, action, object_type, object_id, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![fmt_dt(now(conn)), user_id, label, action, object_type, object_id, detail],
    )?;
    Ok(())
}

/// Audit, ignoring failure (for login paths where the audit table may be the
/// least of the problems). Failures are logged, never silent.
pub fn audit_best_effort(
    conn: &Connection,
    actor: Option<&Staff>,
    actor_label: &str,
    action: &str,
    object_type: &str,
    object_id: Option<Id>,
    detail: &str,
) {
    if let Err(e) = audit(conn, actor, actor_label, action, object_type, object_id, detail) {
        tracing::error!(action, "audit log write failed: {e}");
    }
}

// --------------------------------------------------------------- matching

pub fn norm_email(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

/// Digits only, with a leading international "00" dropped.
pub fn norm_phone(s: &str) -> String {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.strip_prefix("00").map_or(digits.clone(), str::to_string)
}

/// Same number written with or without a country code (07700… vs +447700…):
/// equal when the last 9 digits agree. Short numbers must match exactly.
pub fn same_phone(a: &str, b: &str) -> bool {
    let (a, b) = (norm_phone(a), norm_phone(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    a.len() >= 9 && b.len() >= 9 && a[a.len() - 9..] == b[b.len() - 9..]
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Selector {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub loan_ids: Vec<Id>,
    #[serde(default)]
    pub booking_ids: Vec<Id>,
    #[serde(default)]
    pub group_ids: Vec<Id>,
    #[serde(default)]
    pub user_ids: Vec<Id>,
}

impl Selector {
    fn has_key(&self) -> bool {
        !norm_email(&self.email).is_empty()
            || !norm_phone(&self.phone).is_empty()
            || !self.loan_ids.is_empty()
            || !self.booking_ids.is_empty()
            || !self.group_ids.is_empty()
            || !self.user_ids.is_empty()
    }
    fn email_hit(&self, email: &str) -> bool {
        let want = norm_email(&self.email);
        !want.is_empty() && norm_email(email) == want
    }
    fn phone_hit(&self, phone: &str) -> bool {
        !norm_phone(&self.phone).is_empty() && same_phone(phone, &self.phone)
    }
}

#[derive(Default)]
struct Targets {
    loans: Vec<Id>,
    bookings: Vec<Id>,
    groups: Vec<Id>,
    users: Vec<Id>,
    /// Raw phone values found, for outbox cleanup.
    phones: Vec<String>,
    /// Staff display names being erased, for `decided_by` scrubbing.
    display_names: Vec<String>,
}

fn collect_targets(conn: &Connection, sel: &Selector) -> Result<Targets, ApiError> {
    if !sel.has_key() {
        return Err(ApiError::bad(
            "Give an email, a phone number, or record ids from a person search. A name alone is not enough to act on.",
        ));
    }
    let mut t = Targets::default();
    let add_phone = |phones: &mut Vec<String>, p: &str| {
        if !p.trim().is_empty() && !phones.iter().any(|x| same_phone(x, p)) {
            phones.push(p.to_string());
        }
    };
    // Loans / bookings: match in memory so phone formats compare fairly.
    for (table, explicit, out) in [
        ("loans", &sel.loan_ids, 0usize),
        ("bookings", &sel.booking_ids, 1usize),
    ] {
        let mut stmt = conn.prepare(&format!("SELECT id, email, phone FROM {table}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, email, phone) in rows {
            if explicit.contains(&id) || sel.email_hit(&email) || sel.phone_hit(&phone) {
                add_phone(&mut t.phones, &phone);
                if out == 0 { t.loans.push(id) } else { t.bookings.push(id) }
            }
        }
    }
    {
        let mut stmt = conn.prepare("SELECT id, contact_email, contact_phone FROM groups")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, email, phone) in rows {
            if sel.group_ids.contains(&id) || sel.email_hit(&email) || sel.phone_hit(&phone) {
                add_phone(&mut t.phones, &phone);
                t.groups.push(id);
            }
        }
    }
    {
        let mut stmt = conn.prepare("SELECT id, email, phone, display_name FROM users")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, email, phone, name) in rows {
            if sel.user_ids.contains(&id) || sel.email_hit(&email) || sel.phone_hit(&phone) {
                add_phone(&mut t.phones, &phone);
                t.users.push(id);
                if name.trim().len() >= 3 {
                    t.display_names.push(name);
                }
            }
        }
    }
    if !norm_phone(&sel.phone).is_empty() {
        add_phone(&mut t.phones, &sel.phone);
    }
    Ok(t)
}

fn in_list(ids: &[Id]) -> String {
    ids.iter().map(Id::to_string).collect::<Vec<_>>().join(",")
}

// ------------------------------------------------------------ export/erase

/// Per-person copy for access/portability. Password hashes and bearer tokens
/// are deliberately left out; say so in the covering letter.
pub fn export_person(conn: &Connection, sel: &Selector) -> Result<Value, ApiError> {
    let t = collect_targets(conn, sel)?;
    let rows_json = |table: &str, cols: &[&str], ids: &[Id]| -> Result<Vec<Value>, ApiError> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let sql = format!("SELECT {} FROM {table} WHERE id IN ({}) ORDER BY id", cols.join(", "), in_list(ids));
        let mut stmt = conn.prepare(&sql)?;
        let col_count = stmt.column_count();
        let names: Vec<String> = (0..col_count).map(|i| stmt.column_name(i).unwrap_or("").to_string()).collect();
        let rows = stmt
            .query_map([], |r| {
                let mut obj = serde_json::Map::new();
                for (i, name) in names.iter().enumerate() {
                    let v: rusqlite::types::Value = r.get(i)?;
                    obj.insert(name.clone(), match v {
                        rusqlite::types::Value::Null => Value::Null,
                        rusqlite::types::Value::Integer(n) => json!(n),
                        rusqlite::types::Value::Real(f) => json!(f),
                        rusqlite::types::Value::Text(s) => json!(s),
                        rusqlite::types::Value::Blob(_) => json!("[binary omitted]"),
                    });
                }
                Ok(Value::Object(obj))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    };
    let loans = rows_json(
        "loans",
        &["id", "status", "organiser_name", "organisation", "email", "phone", "event_name", "event_location",
          "pickup_at", "return_at", "notes", "admin_notes", "message_to_organiser", "decided_by", "created_at", "updated_at", "whatsapp_updates"],
        &t.loans,
    )?;
    let bookings = rows_json(
        "bookings",
        &["id", "status", "room_id", "title", "organiser_name", "organisation", "email", "phone", "attendees",
          "start_date", "start_time", "duration_minutes", "recurrence", "until", "notes", "admin_notes", "message_to_organiser",
          "decided_by", "created_at", "updated_at", "whatsapp_updates", "public_title"],
        &t.bookings,
    )?;
    let groups = rows_json(
        "groups",
        &["id", "name", "contact_name", "contact_phone", "contact_email", "notes", "source", "whatsapp_ok"],
        &t.groups,
    )?;
    let users = rows_json(
        "users",
        &["id", "username", "display_name", "email", "phone", "whatsapp", "roles", "active", "created_at"],
        &t.users,
    )?;
    // WhatsApp messages to/from this person's numbers (bodies included: they
    // are the person's own updates; staff poll votes are staff data, so only
    // organiser-facing rows with no staff user attached are included).
    let mut outbox = Vec::new();
    if !t.phones.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT id, to_phone, body, purpose, status, created_at FROM whatsapp_outbox \
             WHERE user_id IS NULL ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({ "id": r.get::<_, Id>(0)?, "to_phone": r.get::<_, String>(1)?,
                           "body": r.get::<_, String>(2)?, "purpose": r.get::<_, String>(3)?,
                           "status": r.get::<_, String>(4)?, "created_at": r.get::<_, String>(5)? }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        outbox = rows
            .into_iter()
            .filter(|v| v["to_phone"].as_str().is_some_and(|p| t.phones.iter().any(|x| same_phone(x, p))))
            .collect();
    }
    Ok(json!({
        "exported_at": fmt_dt(now(conn)),
        "notice": "Password hashes and organiser status-link tokens are not included. Staff notes are \
                   included: review and redact other people's data before sending. Add purposes, \
                   recipients, retention and source information (RoPA) in your reply.",
        "counts": { "loans": loans.len(), "bookings": bookings.len(), "groups": groups.len(),
                    "staff_accounts": users.len(), "whatsapp_messages": outbox.len() },
        "loans": loans, "bookings": bookings, "groups": groups,
        "staff_accounts": users, "whatsapp_messages": outbox,
    }))
}

const LOAN_END: &[&str] = &["returned", "declined", "cancelled"];
const BOOKING_END: &[&str] = &["declined", "cancelled"];

/// Anonymises one request row in place and kills its status link.
fn anonymise_request(conn: &Connection, table: &str, id: Id, at: &str) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "UPDATE {table} SET organiser_name = '[erased]', organisation = '', email = '', phone = '', \
             notes = '', admin_notes = '', message_to_organiser = '', decided_by = '', \
             whatsapp_updates = 0, token = ?1, erased_at = ?2, updated_at = ?2 WHERE id = ?3"
        ),
        params![random_token(32), at, id],
    )?;
    Ok(())
}

/// Erases or anonymises a person across every table. `delete` removes
/// end-state requests outright; open requests are always anonymised (deleting
/// them silently would free rooms/gear without a decision). Returns counts.
pub fn erase_person(conn: &mut Connection, sel: &Selector, delete_closed: bool) -> Result<Value, ApiError> {
    let t = collect_targets(conn, sel)?;
    let at = fmt_dt(now(conn));
    let tx = conn.transaction()?;
    let (mut loans_gone, mut loans_anon, mut bookings_gone, mut bookings_anon) = (0, 0, 0, 0);
    for (table, ids, end) in [("loans", &t.loans, LOAN_END), ("bookings", &t.bookings, BOOKING_END)] {
        for &id in ids {
            let status: String = tx.query_row(&format!("SELECT status FROM {table} WHERE id = ?1"), [id], |r| r.get(0))?;
            if delete_closed && end.contains(&status.as_str()) {
                if table == "bookings" {
                    // An approved booking's event holds the title; end-state
                    // bookings have none, but clear defensively.
                    tx.execute("DELETE FROM events WHERE id = (SELECT event_id FROM bookings WHERE id = ?1)", [id])?;
                }
                tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
                if table == "loans" { loans_gone += 1 } else { bookings_gone += 1 }
            } else {
                anonymise_request(&tx, table, id, &at)?;
                if table == "loans" { loans_anon += 1 } else { bookings_anon += 1 }
            }
        }
    }
    let mut groups_n = 0;
    for &id in &t.groups {
        if delete_closed {
            tx.execute("DELETE FROM groups WHERE id = ?1", [id])?;
        } else {
            tx.execute(
                "UPDATE groups SET contact_name = '[erased]', contact_phone = '', contact_email = '', \
                 notes = '', whatsapp_ok = 0, consent_at = NULL WHERE id = ?1",
                [id],
            )?;
        }
        groups_n += 1;
    }
    let mut users_n = 0;
    for &id in &t.users {
        // Never hard-delete staff rows: audit history points at them.
        tx.execute(
            "UPDATE users SET username = ?1, display_name = '[erased]', email = '', phone = '', \
             whatsapp = 0, active = 0 WHERE id = ?2",
            params![format!("erased-{id}"), id],
        )?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
        users_n += 1;
    }
    for name in &t.display_names {
        tx.execute("UPDATE loans SET decided_by = '' WHERE decided_by = ?1", [name])?;
        tx.execute("UPDATE bookings SET decided_by = '' WHERE decided_by = ?1", [name])?;
        tx.execute("UPDATE occurrence_overrides SET note = '[erased]' WHERE instr(note, ?1) > 0", [name])?;
    }
    // WhatsApp rows to this person's numbers go entirely (bodies hold names
    // and status links).
    let mut outbox_n = 0;
    if !t.phones.is_empty() {
        let ids: Vec<Id> = {
            let mut stmt = tx.prepare("SELECT id, to_phone FROM whatsapp_outbox")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            rows.into_iter().filter(|(_, p)| t.phones.iter().any(|x| same_phone(x, p))).map(|(id, _)| id).collect()
        };
        for id in ids {
            tx.execute("DELETE FROM whatsapp_outbox WHERE id = ?1", [id])?;
            outbox_n += 1;
        }
    }
    tx.commit()?;
    Ok(json!({
        "loans_deleted": loans_gone, "loans_anonymised": loans_anon,
        "bookings_deleted": bookings_gone, "bookings_anonymised": bookings_anon,
        "groups": groups_n, "staff_accounts_anonymised": users_n, "whatsapp_messages_deleted": outbox_n,
        "note": "Live data done. Backups/replicas/trash age out per the retention schedule; \
                 purge them now if the request requires it (see docs/privacy/rights-procedure.md).",
    }))
}

pub fn set_restricted(conn: &Connection, sel: &Selector, restricted: bool) -> Result<Value, ApiError> {
    let t = collect_targets(conn, sel)?;
    let mut n = 0;
    for (table, ids) in [("loans", &t.loans), ("bookings", &t.bookings)] {
        for &id in ids {
            conn.execute(&format!("UPDATE {table} SET restricted = ?1 WHERE id = ?2"), params![restricted, id])?;
            n += 1;
        }
    }
    Ok(json!({ "restricted_records": n, "restricted": restricted }))
}



// -------------------------------------------------------------- retention

/// Applies the retention schedule (docs/privacy/retention-schedule.md).
/// With `dry_run`, counts what would change and changes nothing.
pub fn run_retention(conn: &mut Connection, dry_run: bool) -> Result<Value, ApiError> {
    let settings = db::get_settings(conn)?;
    let at_dt = now(conn);
    let at = fmt_dt(at_dt);
    let mut loans_anon = 0;
    let mut bookings_anon = 0;
    if settings.retention_months > 0 {
        let months = u32::try_from(settings.retention_months).unwrap_or(24);
        let cutoff = at_dt.checked_sub_months(Months::new(months)).unwrap_or(at_dt);
        for (table, end, counter) in [
            ("loans", LOAN_END, &mut loans_anon),
            ("bookings", BOOKING_END, &mut bookings_anon),
        ] {
            let placeholders = end.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
            let ids: Vec<Id> = {
                let mut stmt = conn.prepare(&format!(
                    "SELECT id FROM {table} WHERE status IN ({placeholders}) \
                     AND erased_at IS NULL AND updated_at < ?1"
                ))?;
                let rows = stmt.query_map([fmt_dt(cutoff)], |r| r.get::<_, Id>(0))?.collect::<Result<Vec<_>, _>>()?;
                rows
            };
            *counter = ids.len();
            if !dry_run {
                for id in ids {
                    anonymise_request(conn, table, id, &at)?;
                }
            }
        }
    }
    let count_or_delete = |conn: &Connection, count_sql: &str, delete_sql: &str, cut: &str| -> Result<usize, ApiError> {
        let n: i64 = conn.query_row(count_sql, [cut], |r| r.get(0))?;
        if !dry_run && n > 0 {
            conn.execute(delete_sql, [cut])?;
        }
        Ok(usize::try_from(n).unwrap_or(0))
    };
    let cut90 = fmt_dt(at_dt - Duration::days(90));
    // Pending WhatsApp rows older than 90 days will never send usefully.
    let stale_pending: i64 = conn.query_row(
        "SELECT COUNT(*) FROM whatsapp_outbox WHERE status = 'pending' AND created_at < ?1", [&cut90], |r| r.get(0))?;
    if !dry_run && stale_pending > 0 {
        conn.execute(
            "UPDATE whatsapp_outbox SET status = 'failed', last_error = 'expired by retention' \
             WHERE status = 'pending' AND created_at < ?1", [&cut90])?;
    }
    let outbox_deleted = count_or_delete(
        conn,
        "SELECT COUNT(*) FROM whatsapp_outbox WHERE status <> 'pending' AND created_at < ?1",
        "DELETE FROM whatsapp_outbox WHERE status <> 'pending' AND created_at < ?1",
        &cut90,
    )?;
    let sessions_deleted = count_or_delete(
        conn,
        "SELECT COUNT(*) FROM sessions WHERE expires_at <= ?1",
        "DELETE FROM sessions WHERE expires_at <= ?1",
        &at,
    )?;
    let cut_audit = fmt_dt(at_dt.checked_sub_months(Months::new(24)).unwrap_or(at_dt));
    let audit_deleted = count_or_delete(
        conn,
        "SELECT COUNT(*) FROM audit_log WHERE at < ?1",
        "DELETE FROM audit_log WHERE at < ?1",
        &cut_audit,
    )?;
    let cut_rights = fmt_dt(at_dt.checked_sub_months(Months::new(36)).unwrap_or(at_dt));
    let rights_deleted = count_or_delete(
        conn,
        "SELECT COUNT(*) FROM rights_requests WHERE status <> 'open' AND COALESCE(completed_at, received_at) < ?1",
        "DELETE FROM rights_requests WHERE status <> 'open' AND COALESCE(completed_at, received_at) < ?1",
        &cut_rights,
    )?;
    Ok(json!({
        "dry_run": dry_run, "retention_months": settings.retention_months,
        "loans_anonymised": loans_anon, "bookings_anonymised": bookings_anon,
        "whatsapp_expired_pending": stale_pending, "whatsapp_deleted": outbox_deleted,
        "sessions_deleted": sessions_deleted, "audit_deleted": audit_deleted,
        "rights_requests_deleted": rights_deleted,
    }))
}

// --------------------------------------------------------------- handlers

#[derive(Deserialize)]
struct PersonQuery {
    q: Option<String>,
}

/// Discovery for DSAR/erasure: matches name/email/phone fragments. Returns
/// ids + labels only (no notes), so staff pick exact records for export/erase.
async fn search_persons(staff: Staff, church: Church, Query(q): Query<PersonQuery>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let needle = q.q.unwrap_or_default().trim().to_string();
    if needle.chars().count() < 3 {
        return Err(ApiError::bad("Search with at least 3 characters of a name, email or phone number"));
    }
    let conn = church.conn();
    let like = format!("%{}%", needle.replace(['%', '_'], ""));
    let find = |sql: &str| -> Result<Vec<Value>, ApiError> {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map([&like], |r| {
                Ok(json!({ "id": r.get::<_, Id>(0)?, "name": r.get::<_, String>(1)?,
                           "email": r.get::<_, String>(2)?, "phone": r.get::<_, String>(3)?,
                           "status": r.get::<_, String>(4)?, "when": r.get::<_, String>(5)? }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    };
    let loans = find(
        "SELECT id, organiser_name, email, phone, status, pickup_at FROM loans \
         WHERE organiser_name LIKE ?1 OR email LIKE ?1 OR phone LIKE ?1 ORDER BY id DESC LIMIT 100")?;
    let bookings = find(
        "SELECT id, organiser_name, email, phone, status, start_date FROM bookings \
         WHERE organiser_name LIKE ?1 OR email LIKE ?1 OR phone LIKE ?1 OR title LIKE ?1 ORDER BY id DESC LIMIT 100")?;
    let groups = find(
        "SELECT id, contact_name, contact_email, contact_phone, name, '' FROM groups \
         WHERE contact_name LIKE ?1 OR contact_email LIKE ?1 OR contact_phone LIKE ?1 OR name LIKE ?1 ORDER BY id LIMIT 100")?;
    let users = find(
        "SELECT id, display_name, email, phone, username, created_at FROM users \
         WHERE display_name LIKE ?1 OR email LIKE ?1 OR phone LIKE ?1 OR username LIKE ?1 ORDER BY id LIMIT 100")?;
    // Phone fragments in another format (+44 vs 0…) still deserve a hit:
    // LIKE above covers stored formatting; exact-normalised hits merge via
    // export/erase selectors. Audit the search itself (it reads PII).
    audit(&conn, Some(&staff), "", "privacy.search", "person", None,
          &format!("loans={} bookings={} groups={} users={}", loans.len(), bookings.len(), groups.len(), users.len()))?;
    Ok(Json(json!({ "loans": loans, "bookings": bookings, "groups": groups, "staff_accounts": users })))
}

#[derive(Deserialize)]
struct ExportQuery {
    #[serde(default)]
    email: String,
    #[serde(default)]
    phone: String,
}

async fn export_person_handler(staff: Staff, church: Church, Query(q): Query<ExportQuery>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let sel = Selector { email: q.email, phone: q.phone, ..Selector::default() };
    let conn = church.conn();
    let out = export_person(&conn, &sel)?;
    audit(&conn, Some(&staff), "", "privacy.export", "person", None,
          &format!("counts={}", out["counts"]))?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct EraseIn {
    #[serde(flatten)]
    selector: Selector,
    /// "anonymise" (default) or "delete" (end-state records removed).
    #[serde(default)]
    mode: String,
}

async fn erase_person_handler(staff: Staff, church: Church, Json(b): Json<EraseIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let delete_closed = match b.mode.as_str() {
        "" | "anonymise" => false,
        "delete" => true,
        other => return Err(ApiError::bad(format!("Unknown mode {other:?}: use anonymise or delete"))),
    };
    let mut conn = church.conn();
    let out = erase_person(&mut conn, &b.selector, delete_closed)?;
    audit(&conn, Some(&staff), "", "privacy.erase", "person", None, &out.to_string())?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct RestrictIn {
    #[serde(flatten)]
    selector: Selector,
    restricted: bool,
}

async fn restrict_handler(staff: Staff, church: Church, Json(b): Json<RestrictIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let out = set_restricted(&conn, &b.selector, b.restricted)?;
    audit(&conn, Some(&staff), "", "privacy.restrict", "person", None, &out.to_string())?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct RetentionIn {
    #[serde(default)]
    dry_run: bool,
}

async fn retention_handler(staff: Staff, church: Church, Json(b): Json<RetentionIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let mut conn = church.conn();
    let out = run_retention(&mut conn, b.dry_run)?;
    if !b.dry_run {
        audit(&conn, Some(&staff), "", "privacy.retention", "church", None, &out.to_string())?;
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<i64>,
}

async fn audit_handler(staff: Staff, church: Church, Query(q): Query<AuditQuery>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let mut stmt = conn.prepare(
        "SELECT id, at, actor_user_id, actor_label, action, object_type, object_id, detail \
         FROM audit_log ORDER BY id DESC LIMIT ?1")?;
    let rows = stmt.query_map([limit], |r| {
        Ok(json!({ "id": r.get::<_, Id>(0)?, "at": r.get::<_, String>(1)?,
                   "actor_user_id": r.get::<_, Option<Id>>(2)?, "actor": r.get::<_, String>(3)?,
                   "action": r.get::<_, String>(4)?, "object_type": r.get::<_, String>(5)?,
                   "object_id": r.get::<_, Option<Id>>(6)?, "detail": r.get::<_, String>(7)? }))
    })?.collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!(rows)))
}

#[derive(Deserialize)]
struct RequestIn {
    kind: String,
    #[serde(default)]
    subject_label: String,
    #[serde(default)]
    notes: String,
}

async fn create_request(staff: Staff, church: Church, Json(b): Json<RequestIn>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let kind = required(&b.kind, "Kind")?;
    if !matches!(kind.as_str(), "access" | "rectification" | "erasure" | "restriction" | "objection" | "portability" | "other") {
        return Err(ApiError::bad("Kind must be access, rectification, erasure, restriction, objection, portability or other"));
    }
    let conn = church.conn();
    let received = now(&conn);
    let due = received.checked_add_months(Months::new(1)).unwrap_or(received + Duration::days(30));
    conn.execute(
        "INSERT INTO rights_requests(kind, subject_label, received_at, due_at, handled_by, notes) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![kind, clean(&b.subject_label, "Subject")?, fmt_dt(received), fmt_dt(due), staff.display_name, clean(&b.notes, "Notes")?],
    )?;
    let id = conn.last_insert_rowid();
    audit(&conn, Some(&staff), "", "privacy.request.create", "rights_request", Some(id), &kind)?;
    Ok(Json(json!({ "id": id, "due_at": fmt_dt(due) })))
}

async fn list_requests(staff: Staff, church: Church) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let mut stmt = conn.prepare(
        "SELECT id, kind, subject_label, status, received_at, due_at, completed_at, handled_by, notes \
         FROM rights_requests ORDER BY status = 'open' DESC, due_at")?;
    let rows = stmt.query_map([], |r| {
        Ok(json!({ "id": r.get::<_, Id>(0)?, "kind": r.get::<_, String>(1)?,
                   "subject_label": r.get::<_, String>(2)?, "status": r.get::<_, String>(3)?,
                   "received_at": r.get::<_, String>(4)?, "due_at": r.get::<_, String>(5)?,
                   "completed_at": r.get::<_, Option<String>>(6)?, "handled_by": r.get::<_, String>(7)?,
                   "notes": r.get::<_, String>(8)? }))
    })?.collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!(rows)))
}

#[derive(Deserialize)]
struct RequestPatch {
    status: String,
    #[serde(default)]
    notes: Option<String>,
}

async fn patch_request(staff: Staff, church: Church, Path(id): Path<Id>, Json(b): Json<RequestPatch>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    if !matches!(b.status.as_str(), "open" | "done" | "refused") {
        return Err(ApiError::bad("Status must be open, done or refused"));
    }
    let conn = church.conn();
    let completed: Option<String> = (b.status != "open").then(|| fmt_dt(now(&conn)));
    let n = conn.execute(
        "UPDATE rights_requests SET status = ?1, completed_at = ?2, handled_by = ?3 WHERE id = ?4",
        params![b.status, completed, staff.display_name, id])?;
    if n == 0 {
        return Err(ApiError::not_found());
    }
    if let Some(notes) = &b.notes {
        conn.execute("UPDATE rights_requests SET notes = ?1 WHERE id = ?2", params![clean(notes, "Notes")?, id])?;
    }
    audit(&conn, Some(&staff), "", "privacy.request.update", "rights_request", Some(id), &b.status)?;
    Ok(Json(json!({ "ok": true })))
}

/// Public: what the Privacy page and form footers need. No personal data.
async fn notice(church: Church) -> ApiResult<Value> {
    let conn = church.conn();
    let s = db::get_settings(&conn)?;
    Ok(Json(json!({
        "church_name": s.church_name,
        "privacy_contact": s.privacy_contact,
        "establishment_country": s.establishment_country,
        "retention_months": s.retention_months,
        "notice_version": db::NOTICE_VERSION,
    })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/privacy/notice", get(notice))
        .route("/api/privacy/persons", get(search_persons))
        .route("/api/privacy/persons/export", get(export_person_handler))
        .route("/api/privacy/persons/erase", post(erase_person_handler))
        .route("/api/privacy/persons/restrict", post(restrict_handler))
        .route("/api/privacy/retention/run", post(retention_handler))
        .route("/api/privacy/audit", get(audit_handler))
        .route("/api/privacy/requests", get(list_requests).post(create_request))
        .route("/api/privacy/requests/{id}", axum::routing::patch(patch_request))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_matching_tolerates_country_codes() {
        assert!(same_phone("07700 900123", "+447700900123"));
        assert!(same_phone("0400 000 001", "+61400000001"));
        assert!(same_phone("0044 7700 900123", "07700900123"));
        assert!(!same_phone("07700 900123", "07700 900999"));
        assert!(!same_phone("123", "1234"));
        assert!(!same_phone("", "+447700900123"));
    }

    #[test]
    fn closed_links_expire_but_open_ones_do_not() {
        let updated = crate::db::parse_dt("2025-01-01T10:00:00").unwrap();
        assert!(!organiser_link_expired(false, updated, updated + Duration::days(5000)));
        assert!(!organiser_link_expired(true, updated, updated + Duration::days(364)));
        assert!(organiser_link_expired(true, updated, updated + Duration::days(366)));
    }
}


