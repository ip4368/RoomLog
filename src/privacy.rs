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

use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, clean, now, random_token, required};
use crate::db::fmt_dt;
use crate::engine::Id;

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
    conn.execute(
        "DELETE FROM whatsapp_outbox WHERE body LIKE '%/booking/' || ?1 || '%' OR (purpose = 'booking' AND target_id = ?2)",
        params![token, id],
    )?;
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
    conn.execute(
        "DELETE FROM whatsapp_outbox
         WHERE body LIKE '%/status/' || ?1 || '%' OR (purpose IN ('loan', 'ask') AND target_id = ?2)",
        params![token, id],
    )?;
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

/// A token nobody has, so the old status link stops working.
fn gone_token() -> String {
    format!("gone-{}", random_token(32))
}
