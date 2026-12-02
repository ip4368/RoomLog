//! The activity log (Settings → Activity): what accounts, organisers and the
//! operator did, for security and accountability (docs/gdpr-plan.md, C2).
//!
//! `target` names what was acted on ("user 4", "booking 12"); `detail` says
//! what happened in words. Neither ever holds personal data values (no names,
//! emails or search terms), so the log can be kept longer than the data it's
//! about, and shown to admins. Addresses are coarse: the last part of an IPv4
//! address is zeroed and IPv6 addresses are cut to /48. Entries are removed
//! after Settings → Data protection says (12 months by default; `maintenance`).

use axum::extract::Query;
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiResult, AppState};
use crate::auth::{Role, Staff};
use crate::db::{fmt_dt, parse_dt};
use crate::engine::Id;
use crate::tenancy::Church;

/// Who did something.
pub struct Actor {
    pub user_id: Option<Id>,
    /// A username, or a description ("organiser (status link)", "operator (command line)").
    pub name: String,
    pub client: String,
}

impl Actor {
    pub fn staff(s: &Staff, client: &str) -> Self {
        Actor { user_id: Some(s.id), name: s.username.clone(), client: coarse(client) }
    }
    pub fn organiser(client: &str) -> Self {
        Actor { user_id: None, name: "organiser (status link)".into(), client: coarse(client) }
    }
    pub fn anonymous(name: &str, client: &str) -> Self {
        Actor { user_id: None, name: name.into(), client: coarse(client) }
    }
    /// Someone with access to the server, using the `roomlog` command.
    pub fn operator() -> Self {
        Actor { user_id: None, name: "operator (command line)".into(), client: String::new() }
    }
    /// RoomLog itself (e.g. the daily clean-up).
    pub fn system() -> Self {
        Actor { user_id: None, name: "RoomLog".into(), client: String::new() }
    }
}

/// An address with the part that identifies a household removed.
pub fn coarse(client: &str) -> String {
    if let Some((net, _)) = client.split_once('/') {
        // IPv6, already cut to /64 by the rate limiter: keep /48.
        let parts: Vec<&str> = net.split(':').filter(|p| !p.is_empty()).take(3).collect();
        return format!("{}::/48", parts.join(":"));
    }
    match client.rsplit_once('.') {
        Some((head, _)) if client.parse::<std::net::Ipv4Addr>().is_ok() => format!("{head}.0"),
        _ => client.to_string(),
    }
}

/// Adds an entry. Failing to log never stops the action: it's written to the
/// server log instead.
pub fn record(conn: &Connection, who: &Actor, action: &str, target: &str, detail: &str) {
    let at = fmt_dt(chrono::Utc::now().naive_utc());
    if let Err(e) = conn.execute(
        "INSERT INTO audit_log(at, user_id, username, action, target, detail, client) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![at, who.user_id, who.name, action, target, detail, who.client],
    ) {
        tracing::error!(action, target, "writing the activity log: {e}");
    }
}

/// Removes entries older than `months`. Returns how many.
pub fn prune(conn: &Connection, months: i64) -> rusqlite::Result<usize> {
    let cutoff = chrono::Utc::now().naive_utc() - chrono::Duration::days(months * 31);
    conn.execute("DELETE FROM audit_log WHERE at < ?1", [fmt_dt(cutoff)])
}

#[derive(Deserialize)]
struct ListQuery {
    /// Entries before this id (for "older").
    before: Option<Id>,
    /// Only this account's entries.
    user_id: Option<Id>,
}

/// `GET /api/audit`: the newest 100 entries (Admin).
async fn list(staff: Staff, church: Church, Query(q): Query<ListQuery>) -> ApiResult<Value> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    let mut stmt = conn.prepare(
        "SELECT id, at, user_id, username, action, target, detail, client FROM audit_log
         WHERE (?1 IS NULL OR id < ?1) AND (?2 IS NULL OR user_id = ?2) ORDER BY id DESC LIMIT 100",
    )?;
    let rows: Vec<Value> = stmt
        .query_map(params![q.before, q.user_id], |r| {
            Ok(json!({
                "id": r.get::<_, Id>(0)?,
                // Stored in UTC; the app shows it in the viewer's time.
                "at": parse_dt(&r.get::<_, String>(1)?).map(|t| t.and_utc().to_rfc3339()),
                "user_id": r.get::<_, Option<Id>>(2)?,
                "who": r.get::<_, String>(3)?,
                "action": r.get::<_, String>(4)?,
                "target": r.get::<_, String>(5)?,
                "detail": r.get::<_, String>(6)?,
                "client": r.get::<_, String>(7)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!(rows)))
}

/// Entries about one account, for its own download (`mydata`).
pub fn for_user(conn: &Connection, user_id: Id) -> rusqlite::Result<Vec<Value>> {
    let mut stmt =
        conn.prepare("SELECT at, action, target, detail, client FROM audit_log WHERE user_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map([user_id], |r| {
        Ok(json!({
            "at_utc": parse_dt(&r.get::<_, String>(0)?),
            "action": r.get::<_, String>(1)?,
            "target": r.get::<_, String>(2)?,
            "detail": r.get::<_, String>(3)?,
            "from": r.get::<_, String>(4)?,
        }))
    })?;
    rows.collect()
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/audit", get(list))
}

#[cfg(test)]
mod tests {
    use super::coarse;

    #[test]
    fn addresses_are_made_coarse() {
        assert_eq!(coarse("203.0.113.57"), "203.0.113.0");
        assert_eq!(coarse("2001:db8:1234:5678::/64"), "2001:db8:1234::/48");
        assert_eq!(coarse("unknown"), "unknown");
        assert_eq!(coarse(""), "");
    }
}
