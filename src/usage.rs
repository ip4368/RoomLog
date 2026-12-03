//! Utilisation: the record of how rooms and equipment were actually used
//! (docs/utilisation-reports.md).
//!
//! Church events are rules ("every Sunday 10:00, Hall"), so the past is worked
//! out from today's rules, and editing, cancelling or deleting one rewrites
//! its history. So each occurrence is **frozen into `usage` once it has
//! ended**: by the daily clean-up, and just before anything that would rewrite
//! the past (cancelling a booking, editing or deleting an event or a room,
//! closing a loan whose groups managed with less). Changing one past date
//! (cancelling it, or a reduced need) updates its record: that's a correction.
//!
//! `usage_recorded_until` (a setting) is how far recording has got. The first
//! run reconstructs earlier history from the rules as they are now, marked
//! `reconstructed`, as are past dates of events entered after the fact.
//!
//! Nothing personal is kept here: no titles, only ids, times and counts.

use std::collections::{BTreeSet, HashMap};

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use rusqlite::{Connection, OptionalExtension, params};

use crate::db::{self, OccurrenceView, fmt_dt, parse_dt};
use crate::engine::{Evaluation, Id, Want};
use crate::recurrence::Span;

const RECORDED_UNTIL: &str = "usage_recorded_until";
const RECORDING_SINCE: &str = "usage_recording_since";
/// How far back the first run reconstructs history.
const BACKFILL_YEARS: i64 = 5;

// --------------------------------------------------------------- recording

fn recorded_until(conn: &Connection) -> rusqlite::Result<Option<NaiveDateTime>> {
    Ok(db::get_setting(conn, RECORDED_UNTIL)?.as_deref().and_then(parse_dt))
}

/// Freezes every occurrence that has ended since recording last got to. The
/// first time, it reconstructs history from the current rules. Only writes
/// when something ended, so a quiet church isn't copied to replicas daily.
pub fn record_past(conn: &Connection) -> rusqlite::Result<usize> {
    let now = db::local_now(conn);
    let until = recorded_until(conn)?;
    let n = match until {
        Some(from) => record_window(conn, from, now, false, None)?,
        None => {
            let earliest: Option<String> = conn.query_row("SELECT MIN(start_date) FROM events", [], |r| r.get(0))?;
            let floor = now - Duration::days(BACKFILL_YEARS * 366);
            let from = earliest
                .and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok())
                .map_or(now, |d| d.and_time(NaiveTime::MIN).max(floor));
            let n = record_window(conn, from, now, true, None)?;
            db::set_setting(conn, RECORDING_SINCE, &fmt_dt(now))?;
            n
        }
    };
    if n > 0 || until.is_none() {
        db::set_setting(conn, RECORDED_UNTIL, &fmt_dt(now))?;
    }
    Ok(n)
}

/// A new event may start in the past (staff entering a regular group's
/// history): its dates before recording got to are added, marked
/// reconstructed. Later ones are recorded as usual.
pub fn record_new_event(conn: &Connection, event_id: Id) -> rusqlite::Result<usize> {
    let Some(until) = recorded_until(conn)? else {
        return Ok(0); // the first run will reconstruct it
    };
    let start: Option<String> = conn.query_row("SELECT start_date FROM events WHERE id = ?1", [event_id], |r| r.get(0)).optional()?;
    let Some(start) = start.and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok()) else {
        return Ok(0);
    };
    let from = start.and_time(NaiveTime::MIN).max(until - Duration::days(BACKFILL_YEARS * 366));
    record_window(conn, from, until, true, Some(event_id))
}

/// Records occurrences ending in `(from, to]` (one event's, if `only`).
fn record_window(conn: &Connection, from: NaiveDateTime, to: NaiveDateTime, reconstructed: bool, only: Option<Id>) -> rusqlite::Result<usize> {
    if from >= to {
        return Ok(0);
    }
    let ended: Vec<OccurrenceView> = db::expand_occurrences(conn, &Span::new(from, to))?
        .into_iter()
        .filter(|o| o.end > from && o.end <= to && only.is_none_or(|e| e == o.event_id))
        .collect();
    if ended.is_empty() {
        return Ok(0);
    }
    let booked = db::booked_events(conn)?;
    let attendees: HashMap<Id, Option<i64>> =
        conn.prepare("SELECT id, attendees FROM bookings")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let rooms: HashMap<Id, String> =
        conn.prepare("SELECT id, name FROM rooms")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let ts = fmt_dt(db::local_now(conn));
    let mut insert = conn.prepare(
        "INSERT INTO usage(event_id, booking_id, room_id, room_name, group_id, start_at, end_at, attendees, cancelled,
                           reconstructed, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(event_id, start_at) DO NOTHING",
    )?;
    let mut n = 0;
    for o in ended {
        let booking = booked.get(&o.event_id).map(|b| b.0);
        let inserted = insert.execute(params![
            o.event_id,
            booking,
            o.room_id,
            rooms.get(&o.room_id).cloned().unwrap_or_default(),
            o.group_id,
            fmt_dt(o.start),
            fmt_dt(o.end),
            booking.and_then(|b| attendees.get(&b).copied().flatten()),
            o.cancelled,
            reconstructed,
            ts,
        ])?;
        if inserted == 1 {
            write_needs(conn, conn.last_insert_rowid(), &o)?;
            n += 1;
        }
    }
    Ok(n)
}

fn write_needs(conn: &Connection, usage_id: Id, o: &OccurrenceView) -> rusqlite::Result<()> {
    let wants: BTreeSet<Want> = o.needs.keys().chain(o.usual_needs.keys()).copied().collect();
    for w in wants {
        let (q, usual) = (o.needs.get(&w).copied().unwrap_or(0), o.usual_needs.get(&w).copied().unwrap_or(0));
        if q > 0 || usual > 0 {
            conn.execute(
                "INSERT INTO usage_needs(usage_id, kind_id, type_id, quantity, usual) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![usage_id, w.kind_id(), w.type_id(), q, usual],
            )?;
        }
    }
    Ok(())
}

/// After one date of an event changed (cancelled, or a need reduced, or that
/// undone): brings its record, if it has one, up to date.
pub fn refresh_occurrence(conn: &Connection, event_id: Id, start: NaiveDateTime) -> rusqlite::Result<()> {
    let id: Option<Id> = conn
        .query_row("SELECT id FROM usage WHERE event_id = ?1 AND start_at = ?2", params![event_id, fmt_dt(start)], |r| r.get(0))
        .optional()?;
    let Some(id) = id else { return Ok(()) };
    let probe = Span::new(start, start + Duration::minutes(1));
    let Some(o) = db::expand_occurrences(conn, &probe)?.into_iter().find(|o| o.event_id == event_id && o.start == start) else {
        return Ok(()); // the event has changed since: keep what happened
    };
    conn.execute("UPDATE usage SET cancelled = ?1 WHERE id = ?2", params![o.cancelled, id])?;
    conn.execute("DELETE FROM usage_needs WHERE usage_id = ?1", [id])?;
    write_needs(conn, id, &o)
}

/// What wasn't free when a loan was asked for (or its dates or items changed).
pub fn record_loan_shortfalls(conn: &Connection, loan_id: Id, ev: &Evaluation) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM loan_shortfalls WHERE loan_id = ?1", [loan_id])?;
    for i in ev.items.iter().filter(|i| i.shortfall > 0) {
        conn.execute(
            "INSERT INTO loan_shortfalls(loan_id, kind_id, type_id, requested, short, unresolvable) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![loan_id, i.want.kind_id(), i.want.type_id(), i.requested, i.shortfall, i.unresolvable],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    #[test]
    fn past_dates_are_frozen_and_corrections_kept() {
        let conn = db::open(":memory:").unwrap();
        // Weekly, the last date yesterday: four dates, all over.
        let start = db::local_now(&conn).date() - Duration::days(22);
        conn.execute("INSERT INTO rooms(id, name) VALUES (1, 'Hall'), (2, 'Room 2')", []).unwrap();
        conn.execute(
            "INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
             VALUES (1, 'Youth', 1, ?1, '10:00', 60, 'weekly')",
            [start.to_string()],
        )
        .unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };

        // The first run reconstructs them from the rule; running again adds nothing.
        assert_eq!(record_past(&conn).unwrap(), 4);
        assert_eq!(count("SELECT COUNT(*) FROM usage WHERE room_id = 1 AND reconstructed = 1"), 4);
        assert_eq!(record_past(&conn).unwrap(), 0);

        // Cancelling a date afterwards corrects its record.
        let first = start.and_hms_opt(10, 0, 0).unwrap();
        conn.execute(
            "INSERT INTO occurrence_overrides(event_id, occurrence_start, quantity, created_at) VALUES (1, ?1, 0, ?1)",
            [fmt_dt(first)],
        )
        .unwrap();
        refresh_occurrence(&conn, 1, first).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM usage WHERE cancelled = 1"), 1);

        // Moving the event, then deleting it, doesn't rewrite where it met.
        conn.execute("UPDATE events SET room_id = 2 WHERE id = 1", []).unwrap();
        assert_eq!(record_past(&conn).unwrap(), 0);
        conn.execute("DELETE FROM events WHERE id = 1", []).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM usage WHERE room_id = 1"), 4);
    }
}
