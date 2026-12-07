//! Utilisation: the record of how rooms and equipment were actually used, and
//! the reports built from it (docs/utilisation-reports.md).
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
//! Reports read only these records, `bookings` (requests and why they were
//! declined), `loans` and `loan_shortfalls`. Nothing personal is kept here.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axum::extract::Query;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, load_refs};
use crate::auth::Staff;
use crate::db::{self, OccurrenceView, fmt_dt, parse_dt, want_from_db};
use crate::engine::{Catalog, Evaluation, Id, Want};
use crate::hours::Hours;
use crate::recurrence::{Rule, Span};
use crate::tenancy::Church;

const RECORDED_UNTIL: &str = "usage_recorded_until";
const RECORDING_SINCE: &str = "usage_recording_since";
/// How far back the first run reconstructs history.
const BACKFILL_YEARS: i64 = 5;
/// The longest period a report covers.
const MAX_REPORT_DAYS: i64 = 5 * 366;

// --------------------------------------------------------------- recording

fn recorded_until(conn: &Connection) -> rusqlite::Result<Option<NaiveDateTime>> {
    Ok(db::get_setting(conn, RECORDED_UNTIL)?.as_deref().and_then(parse_dt))
}

/// Freezes every occurrence that has ended since recording last got to, and
/// moves `usage_recorded_until` up to now. The first time, it reconstructs
/// history from the current rules. Anything about to rewrite the past calls
/// this first: if the marker were left behind, the new rules' dates in the
/// gap would later be recorded as if they had happened.
pub fn record_past(conn: &Connection) -> rusqlite::Result<usize> {
    record_up_to_now(conn, None, true)
}

/// The daily clean-up's recording: as `record_past`, but only writes when
/// something ended, so a quiet church isn't copied to replicas daily. The
/// marker may fall behind, which is safe because every change to the past
/// calls `record_past` first.
pub fn record_past_if_any(conn: &Connection) -> rusqlite::Result<usize> {
    record_up_to_now(conn, None, false)
}

/// The first run (no marker yet) reconstructs from the earliest event, but
/// not before `floor` if given, nor more than `BACKFILL_YEARS` back.
fn record_up_to_now(conn: &Connection, floor: Option<NaiveDateTime>, always_mark: bool) -> rusqlite::Result<usize> {
    let now = db::local_now(conn);
    let until = recorded_until(conn)?;
    let n = match until {
        Some(from) => record_window(conn, from, now, false, None)?,
        None => {
            let earliest: Option<String> = conn.query_row("SELECT MIN(start_date) FROM events", [], |r| r.get(0))?;
            let floor = floor.into_iter().fold(now - Duration::days(BACKFILL_YEARS * 366), NaiveDateTime::max);
            let from = earliest
                .and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok())
                .map_or(now, |d| d.and_time(NaiveTime::MIN).max(floor));
            let n = record_window(conn, from, now, true, None)?;
            db::set_setting(conn, RECORDING_SINCE, &fmt_dt(now))?;
            n
        }
    };
    if always_mark || n > 0 || until.is_none() {
        db::set_setting(conn, RECORDED_UNTIL, &fmt_dt(now))?;
    }
    Ok(n)
}

/// A new event may start in the past (staff entering a regular group's
/// history): all its dates up to now are added, marked reconstructed, since
/// they were typed in afterwards. Then recording catches up as usual.
pub fn record_new_event(conn: &Connection, event_id: Id) -> rusqlite::Result<usize> {
    if recorded_until(conn)?.is_none() {
        return Ok(0); // the first run will reconstruct it
    }
    let start: Option<String> = conn.query_row("SELECT start_date FROM events WHERE id = ?1", [event_id], |r| r.get(0)).optional()?;
    let Some(start) = start.and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok()) else {
        return Ok(0);
    };
    let now = db::local_now(conn);
    let from = start.and_time(NaiveTime::MIN).max(now - Duration::days(BACKFILL_YEARS * 366));
    let n = record_window(conn, from, now, true, Some(event_id))?;
    // Other events' dates since the marker are real history; this one's are
    // already in, so they're skipped.
    record_past(conn)?;
    Ok(n)
}

/// Records occurrences ending in `(from, to]` (one event's, if `only`).
fn record_window(
    conn: &Connection,
    from: NaiveDateTime,
    to: NaiveDateTime,
    reconstructed: bool,
    only: Option<Id>,
) -> rusqlite::Result<usize> {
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

// --------------------------------------------------------------- intervals
//
// Times as minutes since 1970-01-01 (church-local wall clock), and sets of
// times as sorted, disjoint, half-open `[start, end)` lists.

type Iv = (i64, i64);

fn mins(t: NaiveDateTime) -> i64 {
    t.and_utc().timestamp().div_euclid(60)
}

fn day_of(m: i64) -> i64 {
    m.div_euclid(1440)
}

fn date_of_day(day: i64) -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).expect("epoch") + Duration::days(day)
}

/// 0 = Monday (1970-01-01 was a Thursday).
fn weekday_of_day(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

fn union(mut v: Vec<Iv>) -> Vec<Iv> {
    v.retain(|(a, b)| a < b);
    v.sort_unstable();
    let mut out: Vec<Iv> = Vec::with_capacity(v.len());
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn intersect(a: &[Iv], b: &[Iv]) -> Vec<Iv> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() && j < b.len() {
        let (s, e) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if s < e {
            out.push((s, e));
        }
        if a[i].1 < b[j].1 { i += 1 } else { j += 1 }
    }
    out
}

fn subtract(a: &[Iv], b: &[Iv]) -> Vec<Iv> {
    let mut out = Vec::new();
    let mut j = 0;
    for &(mut s, e) in a {
        while j < b.len() && b[j].1 <= s {
            j += 1;
        }
        let mut k = j;
        while k < b.len() && b[k].0 < e {
            if b[k].0 > s {
                out.push((s, b[k].0));
            }
            s = s.max(b[k].1);
            k += 1;
        }
        if s < e {
            out.push((s, e));
        }
    }
    out
}

fn total(v: &[Iv]) -> i64 {
    v.iter().map(|(a, b)| b - a).sum()
}

/// Calls `f(day, weekday, hour, minutes)` for each clock hour `iv` touches.
fn each_hour(v: &[Iv], mut f: impl FnMut(i64, usize, usize, i64)) {
    for &(a, b) in v {
        let mut t = a;
        while t < b {
            let next = ((t.div_euclid(60)) + 1) * 60;
            let end = next.min(b);
            let day = day_of(t);
            f(day, weekday_of_day(day), (t.rem_euclid(1440) / 60) as usize, end - t);
            t = end;
        }
    }
}

/// When `hours` are open within `[p0, p1)`.
fn open_times(hours: &Hours, p0: i64, p1: i64) -> Vec<Iv> {
    let mut out = Vec::new();
    for day in day_of(p0)..=day_of(p1 - 1).max(day_of(p0)) {
        for &(a, b) in hours.on_weekday(weekday_of_day(day)) {
            let (s, e) = ((day * 1440 + a).max(p0), (day * 1440 + b).min(p1));
            if s < e {
                out.push((s, e));
            }
        }
    }
    out
}

// ----------------------------------------------------------------- periods

#[derive(Deserialize)]
pub struct PeriodQuery {
    from: Option<String>,
    to: Option<String>,
}

/// The days a report covers (`to` included), and the times it measures:
/// up to now, since only the past is recorded.
struct Period {
    from: NaiveDate,
    to: NaiveDate,
    p0: i64,
    p1: i64,
    now: NaiveDateTime,
}

impl Period {
    fn read(conn: &Connection, q: &PeriodQuery) -> Result<Period, ApiError> {
        let now = db::local_now(conn);
        let date = |s: &Option<String>, field: &str| -> Result<Option<NaiveDate>, ApiError> {
            match s.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => Ok(None),
                Some(s) => {
                    NaiveDate::parse_from_str(s, "%Y-%m-%d").map(Some).map_err(|_| ApiError::bad(format!("{field} date is invalid")))
                }
            }
        };
        let to = date(&q.to, "End")?.unwrap_or_else(|| now.date());
        let from = date(&q.from, "Start")?.unwrap_or_else(|| to - Duration::days(364));
        if to < from {
            return Err(ApiError::bad("The end date is before the start date"));
        }
        if (to - from).num_days() >= MAX_REPORT_DAYS {
            return Err(ApiError::bad("Reports cover at most five years"));
        }
        let p0 = mins(from.and_time(NaiveTime::MIN));
        let p1 = mins((to + Duration::days(1)).and_time(NaiveTime::MIN)).min(mins(now)).max(p0);
        Ok(Period { from, to, p0, p1, now })
    }

    fn json(&self, conn: &Connection) -> rusqlite::Result<Value> {
        let since = db::get_setting(conn, RECORDING_SINCE)?;
        let reconstructed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM usage WHERE reconstructed = 1 AND end_at > ?1 AND start_at < ?2)",
            params![fmt_dt(at(self.p0)), fmt_dt(at(self.p1))],
            |r| r.get(0),
        )?;
        Ok(json!({
            "from": self.from,
            "to": self.to,
            "measured_until": at(self.p1),
            "now": self.now,
            "recording_since": since.as_deref().and_then(parse_dt),
            "includes_reconstructed": reconstructed,
        }))
    }
}

fn at(m: i64) -> NaiveDateTime {
    chrono::DateTime::from_timestamp(m * 60, 0).map(|t| t.naive_utc()).unwrap_or_default()
}

// ------------------------------------------------------------ room report

struct UsageRow {
    id: Id,
    room_id: Id,
    room_name: String,
    booking_id: Option<Id>,
    group_id: Option<Id>,
    start: NaiveDateTime,
    end: NaiveDateTime,
    attendees: Option<i64>,
    cancelled: bool,
    reconstructed: bool,
}

fn load_usage(conn: &Connection, p: &Period) -> rusqlite::Result<Vec<UsageRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, room_id, room_name, booking_id, group_id, start_at, end_at, attendees, cancelled, reconstructed
         FROM usage WHERE end_at > ?1 AND start_at < ?2 ORDER BY start_at, id",
    )?;
    let rows = stmt.query_map(params![fmt_dt(at(p.p0)), fmt_dt(at(p.p1))], |r| {
        Ok(UsageRow {
            id: r.get(0)?,
            room_id: r.get(1)?,
            room_name: r.get(2)?,
            booking_id: r.get(3)?,
            group_id: r.get(4)?,
            start: parse_dt(&r.get::<_, String>(5)?).unwrap_or_default(),
            end: parse_dt(&r.get::<_, String>(6)?).unwrap_or_default(),
            attendees: r.get(7)?,
            cancelled: r.get(8)?,
            reconstructed: r.get(9)?,
        })
    })?;
    rows.collect()
}

struct RoomInfo {
    id: Id,
    name: String,
    capacity: Option<i64>,
    bookable: bool,
    hours: Hours,
    own_hours: bool,
    removed: bool,
}

fn load_rooms(conn: &Connection, church_hours: &Hours) -> rusqlite::Result<Vec<RoomInfo>> {
    let mut stmt = conn.prepare("SELECT id, name, capacity, bookable, opening_hours FROM rooms ORDER BY name")?;
    let rows = stmt.query_map([], |r| {
        let h: String = r.get(4)?;
        let own = Hours::parse(&h).ok();
        Ok(RoomInfo {
            id: r.get(0)?,
            name: r.get(1)?,
            capacity: r.get(2)?,
            bookable: r.get(3)?,
            own_hours: own.is_some(),
            hours: own.unwrap_or_else(|| church_hours.clone()),
            removed: false,
        })
    })?;
    rows.collect()
}

fn church_hours(conn: &Connection) -> rusqlite::Result<Hours> {
    Ok(Hours::parse(&db::get_settings(conn)?.opening_hours).unwrap_or_default())
}

fn month_key(day: i64) -> String {
    date_of_day(day).format("%Y-%m").to_string()
}

/// Busy times per room (cancelled dates left out), clipped to the period.
fn busy_by_room(usage: &[UsageRow], p: &Period, only_church: bool) -> HashMap<Id, Vec<Iv>> {
    let mut m: HashMap<Id, Vec<Iv>> = HashMap::new();
    for u in usage.iter().filter(|u| !u.cancelled && (!only_church || u.booking_id.is_none())) {
        let (a, b) = (mins(u.start).max(p.p0), mins(u.end).min(p.p1));
        if a < b {
            m.entry(u.room_id).or_default().push((a, b));
        }
    }
    m.into_iter().map(|(k, v)| (k, union(v))).collect()
}

fn rooms_report(conn: &Connection, p: &Period) -> Result<Value, ApiError> {
    let hours = church_hours(conn)?;
    let usage = load_usage(conn, p)?;
    let mut rooms = load_rooms(conn, &hours)?;
    // Rooms since removed keep their history, under the name they had.
    let known: HashSet<Id> = rooms.iter().map(|r| r.id).collect();
    let mut gone: BTreeMap<Id, String> = BTreeMap::new();
    for u in usage.iter().filter(|u| !known.contains(&u.room_id)) {
        gone.insert(u.room_id, u.room_name.clone());
    }
    for (id, name) in gone {
        rooms.push(RoomInfo { id, name, capacity: None, bookable: false, hours: hours.clone(), own_hours: false, removed: true });
    }

    let busy = busy_by_room(&usage, p, false);
    let church_busy = busy_by_room(&usage, p, true);
    let mut months: BTreeSet<String> = BTreeSet::new();
    for day in day_of(p.p0)..=day_of((p.p1 - 1).max(p.p0)) {
        months.insert(month_key(day));
    }
    let mut free_by_room: HashMap<Id, Vec<Iv>> = HashMap::new();
    let mut out_rooms = Vec::new();
    for r in &rooms {
        let open = open_times(&r.hours, p.p0, p.p1);
        let all = busy.get(&r.id).cloned().unwrap_or_default();
        let in_hours = intersect(&all, &open);
        let outside = subtract(&all, &open);
        let church = total(&intersect(church_busy.get(&r.id).map_or(&[][..], Vec::as_slice), &open));
        let mut heat_busy = vec![0i64; 168];
        let mut heat_open = vec![0i64; 168];
        let mut heat_out = vec![0i64; 168];
        let mut by_month: BTreeMap<String, [i64; 2]> = months.iter().map(|m| (m.clone(), [0, 0])).collect();
        each_hour(&in_hours, |day, wd, h, m| {
            heat_busy[wd * 24 + h] += m;
            by_month.entry(month_key(day)).or_default()[0] += m;
        });
        each_hour(&open, |day, wd, h, m| {
            heat_open[wd * 24 + h] += m;
            by_month.entry(month_key(day)).or_default()[1] += m;
        });
        each_hour(&outside, |_, wd, h, m| heat_out[wd * 24 + h] += m);

        let mine: Vec<&UsageRow> = usage.iter().filter(|u| u.room_id == r.id).collect();
        // How full it was: attendees against capacity (bookings that said).
        let mut fill = [0i64; 4];
        if let Some(cap) = r.capacity.filter(|c| *c > 0) {
            for u in mine.iter().filter(|u| !u.cancelled) {
                if let Some(a) = u.attendees {
                    let share = a as f64 / cap as f64;
                    fill[if share < 0.25 {
                        0
                    } else if share < 0.5 {
                        1
                    } else if share <= 1.0 {
                        2
                    } else {
                        3
                    }] += 1;
                }
            }
        }
        if r.bookable && !r.removed {
            free_by_room.insert(r.id, subtract(&open, &all));
        }
        let busy_total = total(&in_hours);
        out_rooms.push(json!({
            "id": r.id,
            "name": r.name,
            "capacity": r.capacity,
            "bookable": r.bookable,
            "removed": r.removed,
            "hours": r.hours.to_text(),
            "own_hours": r.own_hours,
            "open_minutes": total(&open),
            "busy_minutes": busy_total,
            "church_minutes": church.min(busy_total),
            "booking_minutes": (busy_total - church).max(0),
            "out_of_hours_minutes": total(&outside),
            "occurrences": mine.iter().filter(|u| !u.cancelled).count(),
            "cancelled": mine.iter().filter(|u| u.cancelled).count(),
            "fill": fill,
            "heat_busy": heat_busy,
            "heat_open": heat_open,
            "heat_out": heat_out,
            "months": by_month.values().collect::<Vec<_>>(),
        }));
    }

    Ok(json!({
        "period": p.json(conn)?,
        "church_hours": hours.to_text(),
        "months": months,
        "rooms": out_rooms,
        "crunch": crunch(&rooms, &free_by_room, &hours, p),
        "requests": requests(conn, p)?,
    }))
}

/// For each size of room, when none that big was free while the church was
/// open: the clearest sign there isn't enough space. Rooms without a capacity
/// only count towards "any room".
fn crunch(rooms: &[RoomInfo], free: &HashMap<Id, Vec<Iv>>, hours: &Hours, p: &Period) -> Vec<Value> {
    let bookable: Vec<&RoomInfo> = rooms.iter().filter(|r| free.contains_key(&r.id)).collect();
    if bookable.is_empty() {
        return Vec::new();
    }
    let mut sizes: BTreeSet<i64> = bookable.iter().filter_map(|r| r.capacity).collect();
    sizes.insert(0);
    let church_open = open_times(hours, p.p0, p.p1);
    let mut out = Vec::new();
    let mut seen: HashSet<Vec<Id>> = HashSet::new();
    for size in sizes {
        let ids: Vec<Id> = bookable.iter().filter(|r| size == 0 || r.capacity.is_some_and(|c| c >= size)).map(|r| r.id).collect();
        if ids.is_empty() || !seen.insert(ids.clone()) {
            continue;
        }
        let any_free = union(ids.iter().flat_map(|id| free[id].iter().copied()).collect());
        let full = subtract(&church_open, &any_free);
        let mut heat = vec![0i64; 168];
        let mut days = BTreeSet::new();
        each_hour(&full, |day, wd, h, m| {
            heat[wd * 24 + h] += m;
            days.insert(day);
        });
        out.push(json!({ "min_capacity": size, "rooms": ids, "minutes": total(&full), "days": days.len(), "heat": heat }));
    }
    out
}

/// Booking requests with dates in the period (a regular one that began
/// earlier counts too), how they were decided, and the hours asked for in
/// rooms that were already taken: declined for that reason, or put on the
/// waitlist and never offered the room.
fn requests(conn: &Connection, p: &Period) -> rusqlite::Result<Value> {
    // A first cut by date range; the rule decides whether a date falls inside.
    let mut stmt = conn.prepare(
        "SELECT status, decline_reason, start_date, start_time, duration_minutes, recurrence, interval_weeks, nth, until, room_id
         FROM bookings WHERE start_date <= ?2 AND (start_date >= ?1 OR (recurrence != 'none' AND (until IS NULL OR until >= ?1)))",
    )?;
    let (mut by_status, mut reasons): (BTreeMap<String, i64>, BTreeMap<String, i64>) = Default::default();
    let mut taken_minutes = 0;
    let mut taken_by_room: BTreeMap<Id, (i64, i64)> = BTreeMap::new();
    let window = Span::new(at(p.p0), at(mins((p.to + Duration::days(1)).and_time(NaiveTime::MIN))));
    let mut rows = stmt.query(params![p.from.to_string(), p.to.to_string()])?;
    while let Some(r) = rows.next()? {
        let rule = Rule {
            start_date: NaiveDate::parse_from_str(&r.get::<_, String>(2)?, "%Y-%m-%d").unwrap_or_default(),
            start_time: NaiveTime::parse_from_str(&r.get::<_, String>(3)?, "%H:%M").unwrap_or_default(),
            duration_minutes: r.get(4)?,
            recurrence: db::recurrence_from_db(&r.get::<_, String>(5)?, r.get(6)?, r.get(7)?),
            until: r.get::<_, Option<String>>(8)?.and_then(|u| NaiveDate::parse_from_str(&u, "%Y-%m-%d").ok()),
        };
        // Dates in the period: those starting on one of its days.
        let dates: Vec<Span> = rule.occurrences_in(&window).into_iter().filter(|s| (p.from..=p.to).contains(&s.start.date())).collect();
        if dates.is_empty() {
            continue;
        }
        let status: String = r.get(0)?;
        *by_status.entry(status.clone()).or_default() += 1;
        if status != "declined" {
            continue;
        }
        let reason: String = r.get(1)?;
        *reasons.entry(if reason.is_empty() { "unspecified".into() } else { reason.clone() }).or_default() += 1;
        if reason == "room_taken" {
            let m: i64 = dates.iter().filter_map(|s| s.clip(&window)).map(|s| (s.end - s.start).num_minutes()).sum();
            taken_minutes += m;
            let e = taken_by_room.entry(r.get(9)?).or_default();
            e.0 += 1;
            e.1 += m;
        }
    }
    // Single-date requests for a taken time join the waitlist instead. Those
    // never offered the room before their date (or before they left or were
    // removed) were turned away too. One offered it, or that claimed it, is
    // counted by what happened next (a claim is a booking request above).
    let mut waitlist_turned_away = 0;
    let mut stmt = conn.prepare(
        "SELECT room_id, start_at, end_at FROM waitlist
         WHERE offered_at IS NULL AND status IN ('expired', 'left', 'removed') AND start_at >= ?1 AND start_at < ?2",
    )?;
    let mut rows = stmt.query(params![p.from.to_string(), (p.to + Duration::days(1)).to_string()])?;
    while let Some(r) = rows.next()? {
        let (Some(start), Some(end)) = (db::parse_dt(&r.get::<_, String>(1)?), db::parse_dt(&r.get::<_, String>(2)?)) else {
            continue;
        };
        let m = Span::new(start, end).clip(&window).map(|s| (s.end - s.start).num_minutes()).unwrap_or(0);
        waitlist_turned_away += 1;
        taken_minutes += m;
        let e = taken_by_room.entry(r.get(0)?).or_default();
        e.0 += 1;
        e.1 += m;
    }
    Ok(json!({
        "by_status": by_status,
        "declined_reasons": reasons,
        "waitlist_turned_away": waitlist_turned_away,
        "room_taken_minutes": taken_minutes,
        "room_taken_by_room": taken_by_room,
    }))
}

// ------------------------------------------------------- equipment report

/// Something wanting equipment over a time: a church event or booking's need,
/// or a loan's request or what went out on it.
struct Demand {
    span: Iv,
    want: Want,
    qty: i64,
}

struct Peaks {
    peak: i64,
    buckets: Vec<i64>,
    days_over: usize,
}

/// The most wanted at once, overall and per bucket, and on how many days
/// that went over `stock`.
fn peaks(demands: &[&Demand], bucket_starts: &[i64], stock: i64) -> Peaks {
    let mut ev: Vec<(i64, i64)> = Vec::with_capacity(demands.len() * 2);
    for d in demands {
        ev.push((d.span.0, d.qty));
        ev.push((d.span.1, -d.qty));
    }
    // Half-open: at the same minute, ends come before starts.
    ev.sort_unstable_by_key(|&(t, q)| (t, q > 0));
    let mut out = Peaks { peak: 0, buckets: vec![0; bucket_starts.len()], days_over: 0 };
    let mut over_days = BTreeSet::new();
    let mut level = 0;
    let mut i = 0;
    while i < ev.len() {
        let t = ev[i].0;
        while i < ev.len() && ev[i].0 == t {
            level += ev[i].1;
            i += 1;
        }
        let Some(&(next, _)) = ev.get(i) else { break };
        if level <= 0 || next <= t {
            continue;
        }
        out.peak = out.peak.max(level);
        // Buckets [t, next) touches.
        let first = bucket_starts.partition_point(|&s| s <= t).saturating_sub(1);
        for (start, peak) in bucket_starts.iter().zip(out.buckets.iter_mut()).skip(first) {
            if *start >= next {
                break;
            }
            *peak = (*peak).max(level);
        }
        if level > stock {
            for day in day_of(t)..=day_of(next - 1) {
                over_days.insert(day);
            }
        }
    }
    out.days_over = over_days.len();
    out
}

/// Weeks for periods up to four months, otherwise months.
fn buckets(p: &Period) -> (&'static str, Vec<NaiveDate>) {
    let weekly = (p.to - p.from).num_days() < 122;
    let mut out = Vec::new();
    if weekly {
        let mut d = p.from - Duration::days(i64::from(p.from.weekday().num_days_from_monday()));
        while d <= p.to {
            out.push(d);
            d += Duration::days(7);
        }
        ("week", out)
    } else {
        let mut d = p.from.with_day(1).expect("first of month");
        while d <= p.to {
            out.push(d);
            d = d.checked_add_months(chrono::Months::new(1)).expect("next month");
        }
        ("month", out)
    }
}

struct Node {
    want: Want,
    name: String,
    depth: usize,
}

/// The kinds and models in tree order, as the Equipment page lists them.
fn tree(conn: &Connection) -> rusqlite::Result<Vec<Node>> {
    let kinds: Vec<(Id, String, Option<Id>)> = conn
        .prepare("SELECT id, name, parent_id FROM equipment_kinds ORDER BY sort_order, name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let models: Vec<(Id, String, Option<Id>)> = conn
        .prepare("SELECT id, name, kind_id FROM equipment_types ORDER BY name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    fn walk(
        parent: Option<Id>,
        depth: usize,
        kinds: &[(Id, String, Option<Id>)],
        models: &[(Id, String, Option<Id>)],
        out: &mut Vec<Node>,
    ) {
        if depth > 32 {
            return;
        }
        for (id, name, _) in kinds.iter().filter(|k| k.2 == parent) {
            out.push(Node { want: Want::Kind(*id), name: name.clone(), depth });
            walk(Some(*id), depth + 1, kinds, models, out);
        }
        for (id, name, _) in models.iter().filter(|m| m.2 == parent) {
            out.push(Node { want: Want::Model(*id), name: name.clone(), depth });
        }
    }
    let mut out = Vec::new();
    walk(None, 0, &kinds, &models, &mut out);
    Ok(out)
}

fn key(w: Want) -> String {
    match w {
        Want::Kind(k) => format!("k{k}"),
        Want::Model(m) => format!("m{m}"),
    }
}

fn equipment_report(conn: &Connection, p: &Period) -> Result<Value, ApiError> {
    let cat: Catalog = db::load_catalog(conn)?;
    let nodes = tree(conn)?;
    let (bucket_kind, starts) = buckets(p);
    let bucket_mins: Vec<i64> = starts.iter().map(|d| mins(d.and_time(NaiveTime::MIN))).collect();
    let clip = |a: NaiveDateTime, b: NaiveDateTime| -> Option<Iv> {
        let (s, e) = (mins(a).max(p.p0), mins(b).min(p.p1));
        (s < e).then_some((s, e))
    };

    // Church events and bookings: what they had, and what they usually need.
    let usage = load_usage(conn, p)?;
    let spans: HashMap<Id, Iv> = usage.iter().filter(|u| !u.cancelled).filter_map(|u| Some((u.id, clip(u.start, u.end)?))).collect();
    let (mut used, mut asked): (Vec<Demand>, Vec<Demand>) = Default::default();
    let mut less: Vec<(Id, Want, i64)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT n.usage_id, n.kind_id, n.type_id, n.quantity, n.usual FROM usage_needs n JOIN usage u ON u.id = n.usage_id
             WHERE u.cancelled = 0 AND u.end_at > ?1 AND u.start_at < ?2",
        )?;
        let mut rows = stmt.query(params![fmt_dt(at(p.p0)), fmt_dt(at(p.p1))])?;
        while let Some(r) = rows.next()? {
            let (uid, q, usual): (Id, i64, i64) = (r.get(0)?, r.get(3)?, r.get(4)?);
            let (Some(want), Some(&span)) = (want_from_db(r.get(1)?, r.get(2)?), spans.get(&uid)) else { continue };
            if q > 0 {
                used.push(Demand { span, want, qty: q });
            }
            if usual > 0 {
                asked.push(Demand { span, want, qty: usual });
            }
            if q < usual {
                less.push((uid, want, usual - q));
            }
        }
    }
    // Loans: what went out, and what was asked for (unless the organiser cancelled).
    let window = (fmt_dt(at(p.p0)), fmt_dt(at(p.p1)));
    {
        let mut stmt = conn.prepare(
            "SELECT l.pickup_at, l.return_at, a.type_id, a.quantity FROM loans l JOIN loan_allocations a ON a.loan_id = l.id
             WHERE l.status IN ('approved', 'collected', 'returned') AND l.return_at > ?1 AND l.pickup_at < ?2",
        )?;
        let mut rows = stmt.query(params![window.0, window.1])?;
        while let Some(r) = rows.next()? {
            let (Some(a), Some(b)) = (parse_dt(&r.get::<_, String>(0)?), parse_dt(&r.get::<_, String>(1)?)) else { continue };
            if let Some(span) = clip(a, b) {
                used.push(Demand { span, want: Want::Model(r.get(2)?), qty: r.get(3)? });
            }
        }
        let mut stmt = conn.prepare(
            "SELECT l.pickup_at, l.return_at, i.kind_id, i.type_id, i.quantity FROM loans l JOIN loan_items i ON i.loan_id = l.id
             WHERE l.status <> 'cancelled' AND l.return_at > ?1 AND l.pickup_at < ?2",
        )?;
        let mut rows = stmt.query(params![window.0, window.1])?;
        while let Some(r) = rows.next()? {
            let (Some(a), Some(b)) = (parse_dt(&r.get::<_, String>(0)?), parse_dt(&r.get::<_, String>(1)?)) else { continue };
            if let (Some(span), Some(want)) = (clip(a, b), want_from_db(r.get(2)?, r.get(3)?)) {
                asked.push(Demand { span, want, qty: r.get(4)? });
            }
        }
    }
    // Loans asked for in the period, and what wasn't free when they were.
    let mut loans: BTreeMap<String, i64> = BTreeMap::new();
    let mut short_loans = 0;
    let mut short: Vec<(Id, Want, i64, i64)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT l.id, l.status, s.kind_id, s.type_id, s.short, s.unresolvable FROM loans l
             LEFT JOIN loan_shortfalls s ON s.loan_id = l.id WHERE l.pickup_at >= ?1 AND l.pickup_at < ?2 ORDER BY l.id",
        )?;
        let mut rows = stmt.query(params![fmt_dt(at(p.p0)), fmt_dt(at(mins((p.to + Duration::days(1)).and_time(NaiveTime::MIN))))])?;
        let mut last = None;
        while let Some(r) = rows.next()? {
            let id: Id = r.get(0)?;
            let want = want_from_db(r.get(2)?, r.get(3)?);
            if last != Some(id) {
                *loans.entry(r.get(1)?).or_default() += 1;
                short_loans += i64::from(want.is_some());
                last = Some(id);
            }
            if let Some(w) = want {
                short.push((id, w, r.get(4)?, r.get(5)?));
            }
        }
    }

    // Each line counts towards its own node and every kind above it.
    let mut paths: HashMap<Want, Vec<Want>> = HashMap::new();
    let mut path = |w: Want| paths.entry(w).or_insert_with(|| cat.path(w)).clone();
    let mut used_by: HashMap<Want, Vec<usize>> = HashMap::new();
    let mut asked_by: HashMap<Want, Vec<usize>> = HashMap::new();
    let mut last_asked: HashMap<Want, i64> = HashMap::new();
    for (i, d) in used.iter().enumerate() {
        for n in path(d.want) {
            used_by.entry(n).or_default().push(i);
        }
    }
    for (i, d) in asked.iter().enumerate() {
        for n in path(d.want) {
            asked_by.entry(n).or_default().push(i);
            let e = last_asked.entry(n).or_insert(d.span.0);
            *e = (*e).max(d.span.0);
        }
    }
    let mut stock: HashMap<Want, i64> = HashMap::new();
    for row in conn
        .prepare("SELECT type_id, SUM(quantity) FROM stock GROUP BY type_id")?
        .query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, i64>(1)?)))?
    {
        let (t, q) = row?;
        for n in path(Want::Model(t)) {
            *stock.entry(n).or_default() += q;
        }
    }
    let mut short_units: HashMap<Want, (i64, i64, HashSet<Id>)> = HashMap::new();
    for (loan, w, s, unres) in &short {
        for n in path(*w) {
            let e = short_units.entry(n).or_default();
            e.0 += s;
            e.1 += unres;
            e.2.insert(*loan);
        }
    }
    let mut less_by: HashMap<Want, (HashSet<Id>, i64)> = HashMap::new();
    for (uid, w, units) in &less {
        for n in path(*w) {
            let e = less_by.entry(n).or_default();
            e.0.insert(*uid);
            e.1 += units;
        }
    }

    fn pick<'a>(idx: Option<&Vec<usize>>, from: &'a [Demand]) -> Vec<&'a Demand> {
        idx.map(|v| v.iter().map(|&i| &from[i]).collect()).unwrap_or_default()
    }
    let out_nodes: Vec<Value> = nodes
        .iter()
        .map(|n| {
            let s = stock.get(&n.want).copied().unwrap_or(0);
            let u = peaks(&pick(used_by.get(&n.want), &used), &bucket_mins, s);
            let a = peaks(&pick(asked_by.get(&n.want), &asked), &bucket_mins, s);
            let sh = short_units.get(&n.want);
            let l = less_by.get(&n.want);
            json!({
                "key": key(n.want),
                "kind": matches!(n.want, Want::Kind(_)),
                "name": n.name,
                "depth": n.depth,
                "parent": cat.parent(n.want).map(key),
                "stock": s,
                "peak_used": u.peak,
                "peak_asked": a.peak,
                "days_over": a.days_over,
                "used": u.buckets,
                "asked": a.buckets,
                "short_units": sh.map_or(0, |x| x.0),
                "unresolvable_units": sh.map_or(0, |x| x.1),
                "short_loans": sh.map_or(0, |x| x.2.len()),
                "less_occurrences": l.map_or(0, |x| x.0.len()),
                "less_units": l.map_or(0, |x| x.1),
                "last_asked": last_asked.get(&n.want).map(|&m| at(m)),
            })
        })
        .collect();

    Ok(json!({
        "period": p.json(conn)?,
        "bucket": bucket_kind,
        "buckets": starts,
        "nodes": out_nodes,
        "loans": { "by_status": loans, "short_when_asked": short_loans },
        "manage_with_less": less.iter().map(|l| l.0).collect::<HashSet<_>>().len(),
    }))
}

// ---------------------------------------------------------------- the CSV

/// A spreadsheet cell: quoted when needed, and never read as a formula.
fn cell(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

fn usage_csv(conn: &Connection, p: &Period) -> Result<String, ApiError> {
    let usage = load_usage(conn, p)?;
    let refs = load_refs(conn)?;
    let groups: HashMap<Id, String> =
        conn.prepare("SELECT id, name FROM groups")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let rooms: HashMap<Id, String> =
        conn.prepare("SELECT id, name FROM rooms")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut needs: HashMap<Id, Vec<String>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT n.usage_id, n.kind_id, n.type_id, n.quantity, n.usual FROM usage_needs n JOIN usage u ON u.id = n.usage_id
             WHERE u.end_at > ?1 AND u.start_at < ?2",
        )?;
        let mut rows = stmt.query(params![fmt_dt(at(p.p0)), fmt_dt(at(p.p1))])?;
        while let Some(r) = rows.next()? {
            let Some(w) = want_from_db(r.get(1)?, r.get(2)?) else { continue };
            let (q, usual): (i64, i64) = (r.get(3)?, r.get(4)?);
            let less = if q < usual { format!(" (usually {usual})") } else { String::new() };
            needs.entry(r.get(0)?).or_default().push(format!("{q} × {}{less}", refs.want_name(w)));
        }
    }
    let mut out = String::from("Date,Start,End,Hours,Room,Source,Group,Attendees,Cancelled,Reconstructed,Equipment\r\n");
    for u in &usage {
        let room = rooms.get(&u.room_id).unwrap_or(&u.room_name);
        let fields = [
            u.start.format("%Y-%m-%d").to_string(),
            u.start.format("%H:%M").to_string(),
            u.end.format(if u.end.date() == u.start.date() { "%H:%M" } else { "%Y-%m-%d %H:%M" }).to_string(),
            format!("{:.2}", (u.end - u.start).num_minutes() as f64 / 60.0),
            cell(room),
            (if u.booking_id.is_some() { "Room booking" } else { "Church event" }).to_string(),
            cell(u.group_id.and_then(|g| groups.get(&g)).map_or("", String::as_str)),
            u.attendees.map(|a| a.to_string()).unwrap_or_default(),
            (if u.cancelled { "yes" } else { "" }).to_string(),
            (if u.reconstructed { "yes" } else { "" }).to_string(),
            cell(&needs.get(&u.id).map(|v| v.join("; ")).unwrap_or_default()),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    Ok(out)
}

// ------------------------------------------------------------------ routes

/// Reports include what has ended since recording last got to, without
/// saving it: the record is brought up to date in a transaction that's rolled
/// back. A GET mustn't write, as a cluster node without a lease still answers
/// GETs for churches that may have moved elsewhere (src/cluster/node.rs).
/// Before the first daily clean-up (just after upgrading), nothing is
/// recorded yet: only the period's own history is reconstructed, not years of it.
fn with_recent<T>(conn: &Connection, q: &PeriodQuery, f: impl FnOnce(&Connection, &Period) -> Result<T, ApiError>) -> Result<T, ApiError> {
    let tx = conn.unchecked_transaction()?;
    let p = Period::read(&tx, q)?;
    record_up_to_now(&tx, Some(p.from.and_time(NaiveTime::MIN)), true)?;
    f(&tx, &p)
    // `tx` is dropped here, undoing the recording.
}

async fn rooms(_: Staff, church: Church, Query(q): Query<PeriodQuery>) -> ApiResult<Value> {
    Ok(Json(with_recent(&church.conn(), &q, rooms_report)?))
}

async fn equipment(_: Staff, church: Church, Query(q): Query<PeriodQuery>) -> ApiResult<Value> {
    Ok(Json(with_recent(&church.conn(), &q, equipment_report)?))
}

async fn csv(_: Staff, church: Church, Query(q): Query<PeriodQuery>) -> Result<Response, ApiError> {
    let (body, name) =
        with_recent(&church.conn(), &q, |conn, p| Ok((usage_csv(conn, p)?, format!("room-use-{}-to-{}.csv", p.from, p.to))))?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        // A byte-order mark, so spreadsheet programs read it as UTF-8.
        format!("\u{feff}{body}"),
    )
        .into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/reports/rooms", get(rooms))
        .route("/api/reports/equipment", get(equipment))
        .route("/api/reports/usage.csv", get(csv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_sets() {
        assert_eq!(union(vec![(5, 8), (1, 3), (2, 4), (8, 9), (7, 7)]), vec![(1, 4), (5, 9)]);
        assert_eq!(intersect(&[(0, 10), (20, 30)], &[(5, 25)]), vec![(5, 10), (20, 25)]);
        assert_eq!(subtract(&[(0, 10), (20, 30)], &[(2, 4), (8, 22), (29, 40)]), vec![(0, 2), (4, 8), (22, 29)]);
        assert_eq!(subtract(&[(0, 10)], &[]), vec![(0, 10)]);
        assert_eq!(total(&[(0, 10), (20, 25)]), 15);
    }

    #[test]
    fn hours_and_weekdays() {
        // 2026-12-07 is a Monday.
        let monday = mins(NaiveDate::from_ymd_opt(2026, 12, 7).unwrap().and_time(NaiveTime::MIN));
        assert_eq!(weekday_of_day(day_of(monday)), 0);
        assert_eq!(weekday_of_day(day_of(monday + 6 * 1440)), 6);
        let mut seen = vec![];
        each_hour(&[(monday + 9 * 60 + 30, monday + 11 * 60)], |_, wd, h, m| seen.push((wd, h, m)));
        assert_eq!(seen, vec![(0, 9, 30), (0, 10, 60)]);
        let h = Hours::parse("Mon 09:00-12:00; Wed 18:00-20:00").unwrap();
        let open = open_times(&h, monday + 10 * 60, monday + 7 * 1440);
        assert_eq!(open, vec![(monday + 600, monday + 720), (monday + 2 * 1440 + 1080, monday + 2 * 1440 + 1200)]);
    }

    #[test]
    fn peaks_count_overlaps_only() {
        let d = |a, b, qty| Demand { span: (a, b), want: Want::Model(1), qty };
        let (x, y, z) = (d(0, 60, 2), d(60, 120, 3), d(30, 90, 1));
        // Back to back doesn't add up; overlapping does.
        let p = peaks(&[&x, &y], &[0], 5);
        assert_eq!((p.peak, p.days_over), (3, 0));
        let p = peaks(&[&x, &y, &z], &[0, 60], 2);
        assert_eq!((p.peak, p.buckets.clone(), p.days_over), (4, vec![3, 4], 1));
    }

    #[test]
    fn csv_cells_are_safe() {
        assert_eq!(cell("Hall"), "Hall");
        assert_eq!(cell("Hall, upstairs"), "\"Hall, upstairs\"");
        assert_eq!(cell("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
    }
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

    fn marker(conn: &Connection) -> NaiveDateTime {
        recorded_until(conn).unwrap().unwrap()
    }

    fn event(conn: &Connection, id: Id, start: NaiveDate, recurrence: &str) {
        conn.execute(
            "INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
             VALUES (?1, 'Group', 1, ?2, '10:00', 60, ?3)",
            params![id, start.to_string(), recurrence],
        )
        .unwrap();
    }

    #[test]
    fn a_change_after_a_quiet_spell_does_not_invent_history() {
        let conn = db::open(":memory:").unwrap();
        let now = db::local_now(&conn);
        conn.execute("INSERT INTO rooms(id, name) VALUES (1, 'Hall')", []).unwrap();
        event(&conn, 1, now.date() - Duration::days(20), "none");
        assert_eq!(record_past(&conn).unwrap(), 1);
        // Nothing has ended for three days.
        let quiet_since = now - Duration::days(3);
        db::set_setting(&conn, RECORDED_UNTIL, &fmt_dt(quiet_since)).unwrap();

        // The daily clean-up doesn't write for a quiet church...
        assert_eq!(record_past_if_any(&conn).unwrap(), 0);
        assert_eq!(marker(&conn), parse_dt(&fmt_dt(quiet_since)).unwrap());
        // ...but recording before a change catches the marker up,
        assert_eq!(record_past(&conn).unwrap(), 0);
        assert!(marker(&conn) >= now - Duration::minutes(1));
        // so moving the event into the quiet days isn't recorded as having happened there.
        conn.execute("UPDATE events SET start_date = ?1 WHERE id = 1", [(now.date() - Duration::days(2)).to_string()]).unwrap();
        assert_eq!(record_past(&conn).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM usage", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn events_entered_afterwards_are_reconstructed_up_to_now() {
        let conn = db::open(":memory:").unwrap();
        let now = db::local_now(&conn);
        conn.execute("INSERT INTO rooms(id, name) VALUES (1, 'Hall')", []).unwrap();
        record_past(&conn).unwrap();
        db::set_setting(&conn, RECORDED_UNTIL, &fmt_dt(now - Duration::days(3))).unwrap();
        // One that really happened since the marker...
        event(&conn, 1, now.date() - Duration::days(2), "none");
        // ...and a weekly group typed in now: 8 days ago and yesterday, either side of the marker.
        event(&conn, 2, now.date() - Duration::days(8), "weekly");

        assert_eq!(record_new_event(&conn, 2).unwrap(), 2);
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM usage WHERE event_id = 2 AND reconstructed = 1"), 2);
        assert_eq!(count("SELECT COUNT(*) FROM usage WHERE event_id = 1 AND reconstructed = 0"), 1);
        assert!(marker(&conn) >= now - Duration::minutes(1));
        assert_eq!(record_past(&conn).unwrap(), 0);
    }

    #[test]
    fn a_first_report_reconstructs_only_its_period() {
        let conn = db::open(":memory:").unwrap();
        let today = db::local_now(&conn).date();
        conn.execute("INSERT INTO rooms(id, name) VALUES (1, 'Hall')", []).unwrap();
        event(&conn, 1, today - Duration::days(3 * 365), "weekly");
        let from = today - Duration::days(28);
        let q = PeriodQuery { from: Some(from.to_string()), to: Some(today.to_string()) };
        let (n, earliest): (i64, String) =
            with_recent(
                &conn,
                &q,
                |c, _| Ok(c.query_row("SELECT COUNT(*), MIN(start_at) FROM usage", [], |r| Ok((r.get(0)?, r.get(1)?)))?),
            )
            .unwrap();
        assert!((4..=5).contains(&n), "{n}");
        assert!(earliest >= fmt_dt(from.and_time(NaiveTime::MIN)), "{earliest}");
        // And the report didn't keep it.
        assert_eq!(recorded_until(&conn).unwrap(), None);
    }

    #[test]
    fn requests_count_regular_bookings_that_began_earlier() {
        let conn = db::open(":memory:").unwrap();
        let today = db::local_now(&conn).date();
        conn.execute("INSERT INTO rooms(id, name) VALUES (1, 'Hall')", []).unwrap();
        let booking = |id: i64, start: NaiveDate, recurrence: &str, until: Option<NaiveDate>| {
            conn.execute(
                "INSERT INTO bookings(id, token, status, decline_reason, room_id, title, organiser_name, start_date, start_time,
                                      duration_minutes, recurrence, until, created_at, updated_at)
                 VALUES (?1, ?1, 'declined', 'room_taken', 1, 'Choir', 'Ann', ?2, '19:00', 60, ?3, ?4, ?2, ?2)",
                params![id, start.to_string(), recurrence, until.map(|u| u.to_string())],
            )
            .unwrap();
        };
        let from = today - Duration::days(13);
        booking(1, from - Duration::days(70), "weekly", None); // still going: two dates in the period
        booking(2, from - Duration::days(70), "none", None); // one date, long before
        booking(3, from - Duration::days(70), "weekly", Some(from - Duration::days(7))); // ended before
        booking(4, from + Duration::days(1), "none", None); // in the period
        let q = PeriodQuery { from: Some(from.to_string()), to: Some(today.to_string()) };
        let p = Period::read(&conn, &q).unwrap();
        let r = requests(&conn, &p).unwrap();
        assert_eq!(r["by_status"]["declined"], 2, "{r}");
        assert_eq!(r["room_taken_minutes"], 3 * 60, "{r}");
    }

    #[test]
    fn waitlist_places_never_offered_the_room_count_as_turned_away() {
        let conn = db::open(":memory:").unwrap();
        let today = db::local_now(&conn).date();
        let from = today - Duration::days(13);
        conn.execute_batch("INSERT INTO rooms(id, name) VALUES (1, 'Hall'), (2, 'Lounge');").unwrap();
        let place = |id: i64, room: i64, day: NaiveDate, status: &str, offered: bool| {
            let start = day.and_hms_opt(10, 0, 0).unwrap();
            conn.execute(
                "INSERT INTO waitlist(id, token, status, room_id, start_at, end_at, name, email, offered_at, created_at, updated_at)
                 VALUES (?1, ?1, ?2, ?3, ?4, ?5, 'Ann', ?6, ?7, ?4, ?4)",
                params![
                    id,
                    status,
                    room,
                    fmt_dt(start),
                    fmt_dt(start + Duration::minutes(90)),
                    format!("ann{id}@example.org"),
                    offered.then(|| fmt_dt(start - Duration::days(1)))
                ],
            )
            .unwrap();
        };
        place(1, 1, from + Duration::days(1), "expired", false); // waited until the date: turned away
        place(2, 2, from + Duration::days(2), "left", false); // gave up waiting
        place(3, 1, from + Duration::days(3), "removed", false); // taken off by staff
        place(4, 1, from + Duration::days(4), "expired", true); // offered it, didn't claim
        place(5, 1, from + Duration::days(5), "declined", true); // offered it, said no
        place(6, 1, from + Duration::days(6), "claimed", true); // counted as a booking request
        place(7, 1, from - Duration::days(3), "expired", false); // before the period
        let q = PeriodQuery { from: Some(from.to_string()), to: Some(today.to_string()) };
        let r = requests(&conn, &Period::read(&conn, &q).unwrap()).unwrap();
        assert_eq!(r["waitlist_turned_away"], 3, "{r}");
        assert_eq!(r["room_taken_minutes"], 3 * 90, "{r}");
        assert_eq!(r["room_taken_by_room"]["1"], json!([2, 180]), "{r}");
        assert_eq!(r["room_taken_by_room"]["2"], json!([1, 90]), "{r}");
    }
}
