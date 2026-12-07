//! The daily clean-up of a church's database (docs/gdpr-plan.md, B1, B8):
//!
//! * Organisers' details are removed (`privacy::depersonalise_*`) once a
//!   request ended longer ago than Settings → Data protection says (12 months
//!   by default): declined and cancelled requests from when that happened,
//!   approved bookings from their last date, loans from their return, and
//!   requests nobody decided from their last date. The room and equipment
//!   record stays. Requests an admin put on hold (`hold_reason`) are kept.
//! * Expired login sessions are removed, and activity-log entries older than
//!   the setting.
//! * Room use that has happened since is frozen into the usage record
//!   (`usage::record_past_if_any`, docs/utilisation-reports.md).
//!
//! It only writes when there's something to remove or record, so a quiet church isn't
//! copied to the replicas every day. `if_due` runs it at most once a day per
//! church per process; servers call it from a background pass (`start_*`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use chrono::{Months, NaiveDate};
use rusqlite::{Connection, params};

use crate::api::now;
use crate::db::fmt_dt;
use crate::engine::Id;
use crate::{audit, privacy};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub bookings: usize,
    pub loans: usize,
    pub waitlist: usize,
    pub sessions: usize,
    pub activity: usize,
    /// Occurrences frozen into the usage record.
    pub recorded: usize,
}

/// Bookings whose organiser's details are due to go, given the cutoff (the
/// church's local time, `retention` months ago).
fn due_bookings(conn: &Connection, cutoff: &str, cutoff_date: &str) -> rusqlite::Result<Vec<Id>> {
    // The last date: the live event's (staff may have changed it), else the request's.
    let mut stmt = conn.prepare(
        "SELECT b.id FROM bookings b LEFT JOIN events e ON e.id = b.event_id
         WHERE b.anonymised_at IS NULL AND b.hold_reason = ''
           AND CASE
                 WHEN b.status IN ('declined', 'cancelled') THEN COALESCE(b.decided_at, b.updated_at) < ?1
                 ELSE COALESCE(e.until, CASE WHEN e.id IS NOT NULL AND e.recurrence = 'none' THEN e.start_date END,
                               b.until, b.start_date) < ?2
               END",
    )?;
    let rows = stmt.query_map(params![cutoff, cutoff_date], |r| r.get(0))?;
    rows.collect()
}

fn due_loans(conn: &Connection, cutoff: &str) -> rusqlite::Result<Vec<Id>> {
    // Equipment that's out ('collected') is never due: the church needs the contact.
    let mut stmt = conn.prepare(
        "SELECT id FROM loans
         WHERE anonymised_at IS NULL AND hold_reason = ''
           AND CASE
                 WHEN status IN ('declined', 'cancelled', 'returned') THEN updated_at < ?1
                 WHEN status IN ('pending', 'approved') THEN return_at < ?1
                 ELSE 0
               END",
    )?;
    let rows = stmt.query_map([cutoff], |r| r.get(0))?;
    rows.collect()
}

fn due_waitlist(conn: &Connection, cutoff: &str) -> rusqlite::Result<Vec<Id>> {
    // Finished entries from when they finished; entries still waiting for a
    // date long past (their offer machinery expires them long before this).
    let mut stmt = conn.prepare(
        "SELECT id FROM booking_waitlist
         WHERE anonymised_at IS NULL
           AND CASE
                 WHEN status IN ('claimed', 'declined', 'expired', 'left', 'removed') THEN updated_at < ?1
                 ELSE end_at < ?1
               END",
    )?;
    let rows = stmt.query_map([cutoff], |r| r.get(0))?;
    rows.collect()
}

/// Runs the clean-up now.
pub fn run(conn: &mut Connection) -> rusqlite::Result<Summary> {
    // Lapsed waitlist offers expire and move on, whatever else happens.
    if let Err(e) = crate::waitlist::run_expiry(conn) {
        tracing::error!("waitlist expiry during the daily clean-up failed: {e}");
    }
    let p = privacy::policy(conn)?;
    let t = now(conn);
    let cutoff_dt = t.checked_sub_months(Months::new(p.retention_months as u32)).unwrap_or(t);
    let (cutoff, cutoff_date) = (fmt_dt(cutoff_dt), cutoff_dt.date().format("%Y-%m-%d").to_string());
    let bookings = due_bookings(conn, &cutoff, &cutoff_date)?;
    let loans = due_loans(conn, &cutoff)?;
    let waitlist = due_waitlist(conn, &cutoff)?;
    let mut s = Summary { bookings: bookings.len(), loans: loans.len(), waitlist: waitlist.len(), ..Summary::default() };
    let tx = conn.transaction()?;
    // Before anything else: freeze yesterday's room use (src/usage.rs).
    s.recorded = crate::usage::record_past_if_any(&tx)?;
    for id in bookings {
        privacy::depersonalise_booking(&tx, id)?;
    }
    for id in loans {
        privacy::depersonalise_loan(&tx, id)?;
    }
    for id in waitlist {
        privacy::depersonalise_waitlist(&tx, id)?;
    }
    s.sessions = tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", [fmt_dt(t)])?;
    // WhatsApp Business 24-hour windows (kept in UTC) are meaningless after a
    // day; don't keep phone numbers around longer than that.
    tx.execute(
        "DELETE FROM whatsapp_windows WHERE last_inbound_at < ?1",
        [fmt_dt(chrono::Utc::now().naive_utc() - chrono::Duration::days(2))],
    )?;
    s.activity = audit::prune(&tx, p.audit_months)?;
    if s.bookings + s.loans + s.waitlist > 0 {
        let detail = if s.waitlist > 0 {
            format!(
                "removed organisers' details from {} room bookings, {} loans and {} waitlist entries that ended over {} months ago",
                s.bookings, s.loans, s.waitlist, p.retention_months
            )
        } else {
            format!(
                "removed organisers' details from {} room bookings and {} loans that ended over {} months ago",
                s.bookings, s.loans, p.retention_months
            )
        };
        audit::record(&tx, &audit::Actor::system(), "retention clean-up", "church", &detail);
    }
    tx.commit()?;
    Ok(s)
}

/// When each church (by key) was last cleaned up by this process.
static LAST_RUN: LazyLock<Mutex<HashMap<String, NaiveDate>>> = LazyLock::new(Mutex::default);

/// True the first time it's called each day for `name` (in this process).
pub fn first_today(name: &str) -> bool {
    let today = chrono::Utc::now().date_naive();
    let mut last = LAST_RUN.lock().unwrap_or_else(|e| e.into_inner());
    last.insert(format!("*{name}"), today) != Some(today)
}

/// Runs the clean-up if it hasn't run today for this church.
pub fn if_due(key: &str, conn: &mut Connection) -> rusqlite::Result<Option<Summary>> {
    let today = chrono::Utc::now().date_naive();
    {
        let last = LAST_RUN.lock().unwrap_or_else(|e| e.into_inner());
        if last.get(key) == Some(&today) {
            return Ok(None);
        }
    }
    let s = run(conn)?;
    LAST_RUN.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_string(), today);
    Ok(Some(s))
}

/// Removes files in `dir` whose name starts with `prefix`, beyond the newest
/// `keep`, and any older than `max_days` (pre-upgrade backups, the trash).
pub fn prune_files(dir: &std::path::Path, prefix: &str, keep: usize, max_days: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_unstable_by_key(|f| std::cmp::Reverse(f.0));
    let too_old = std::time::SystemTime::now() - std::time::Duration::from_secs(max_days * 86400);
    for (i, (modified, path)) in files.into_iter().enumerate() {
        if i >= keep || modified < too_old {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Pre-upgrade copies and deleted churches are kept at most this long.
pub const FILE_DAYS: u64 = 30;

/// Single mode: clean up the one church now and then (hourly check, daily run).
pub fn start_single(db: std::sync::Arc<crate::tenancy::ChurchDb>, db_path: String) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let db = db.clone();
            let path = db_path.clone();
            let done = tokio::task::spawn_blocking(move || {
                // Copies made before upgrades, next to the database.
                let p = std::path::Path::new(&path);
                if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                    let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
                    prune_files(dir, &format!("{}.v", name.to_string_lossy()), 2, FILE_DAYS);
                }
                if_due("", &mut db.conn())
            })
            .await;
            log_result("", done);
        }
    });
}

/// Hosting many churches (or a cluster node): the daily pass over all of them,
/// on its own thread, checked hourly. The first pass waits a few minutes, so
/// startup isn't slowed.
pub fn start_store(store: std::sync::Arc<crate::tenancy::Store>) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(300));
        loop {
            store.sweep();
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    });
}

pub fn log_result(church: &str, done: Result<rusqlite::Result<Option<Summary>>, tokio::task::JoinError>) {
    match done {
        Ok(Ok(Some(s))) if s.bookings + s.loans + s.waitlist > 0 => {
            tracing::info!(
                church,
                bookings = s.bookings,
                loans = s.loans,
                waitlist = s.waitlist,
                "removed organisers' details past their retention period"
            );
        }
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::error!(church, "daily clean-up failed: {e}"),
        Err(e) => tracing::error!(church, "daily clean-up failed: {e}"),
    }
}
