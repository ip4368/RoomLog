//! The room booking waitlist: a queue for a room and time that is taken.
//!
//! An organiser joins for one date and time (never a repeating series) and
//! gets a private status link, like a booking's, to see their place and to
//! leave. The queue is FIFO (`created_at`, then `id` for joins in the same
//! second). One organiser (by email, or phone when there's no email) can
//! hold only one active entry for the exact room and time.
//!
//! When a slot frees up — a booking for it is declined or cancelled (see
//! `bookings::set_status`), a date of an event is cancelled, or an event is
//! deleted — the first waiter whose requested time is now free is *offered*
//! it for 24 hours and told the same way booking decisions are told (a
//! WhatsApp message if they asked for updates, and their status page either
//! way; RoomLog has no email). Claiming creates an ordinary `pending`
//! booking for the church office to approve as usual. Declining, leaving,
//! being removed, or letting the offer expire offers it to the next waiter.
//!
//! A live offer (and a claimed entry whose booking is still `pending`) is a
//! hold for booking purposes: public requests for one date that is taken —
//! occupied, on offer, or claimed and undecided — join this queue behind it
//! instead of becoming competing pending bookings, and no booking can be
//! approved over the hold unless staff deliberately approve anyway. At most
//! one offer is live among entries whose times overlap in a room. The hold
//! is not a church event, so loan availability is untouched. Expired offers are swept
//! lazily on every waitlist request, by the daily clean-up, and by a
//! background pass every few minutes (`start`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::extract::{Path, Query};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::{Duration, NaiveDateTime, Timelike};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, clean, load_refs, now, random_token, required, validate_lines};
use crate::auth::{Role, Staff};
use crate::bookings;
use crate::db::{fmt_dt, parse_dt};
use crate::engine::{Id, Line, Want};
use crate::recurrence::{Recurrence, Rule, Span};
use crate::tenancy::{Church, ChurchDb, Store};
use crate::{audit, db, limits, mydata, whatsapp};

/// How long an offered waiter has to claim the slot.
pub const CLAIM_WINDOW_HOURS: i64 = 24;
/// One waitlist entry is one occurrence, like a one-off booking.
const MAX_WAIT_MINUTES: i64 = 7 * 24 * 60;
/// Statuses that are still in the queue.
const ACTIVE: [&str; 2] = ["waiting", "offered"];

// ------------------------------------------------------------------- model

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub id: Id,
    pub token: String,
    pub status: String,
    pub room_id: Id,
    pub title: String,
    pub organiser_name: String,
    pub organisation: String,
    pub email: String,
    pub phone: String,
    pub attendees: Option<i64>,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub av_support: bool,
    pub public_title: bool,
    pub notes: String,
    pub needs: Vec<Line>,
    pub whatsapp_updates: bool,
    pub offered_at: Option<NaiveDateTime>,
    pub offer_expires_at: Option<NaiveDateTime>,
    pub booking_id: Option<Id>,
    pub anonymised: bool,
    pub created_at: NaiveDateTime,
    pub updated_at: NaiveDateTime,
}

impl Entry {
    pub fn span(&self) -> Span {
        Span::new(self.start, self.end)
    }
    pub fn active(&self) -> bool {
        ACTIVE.contains(&self.status.as_str())
    }
}

const COLS: &str = "id, token, status, room_id, title, organiser_name, organisation, email, phone, attendees,
    start_at, end_at, av_support, public_title, notes, whatsapp_updates, offered_at, offer_expires_at, booking_id,
    anonymised_at IS NOT NULL, created_at, updated_at";

fn opt_dt(r: &rusqlite::Row, i: usize) -> rusqlite::Result<Option<NaiveDateTime>> {
    Ok(r.get::<_, Option<String>>(i)?.and_then(|s| parse_dt(&s)))
}

fn row_to_entry(r: &rusqlite::Row) -> rusqlite::Result<Entry> {
    let dt = |i: usize| -> rusqlite::Result<NaiveDateTime> { Ok(parse_dt(&r.get::<_, String>(i)?).unwrap_or_default()) };
    Ok(Entry {
        id: r.get(0)?,
        token: r.get(1)?,
        status: r.get(2)?,
        room_id: r.get(3)?,
        title: r.get(4)?,
        organiser_name: r.get(5)?,
        organisation: r.get(6)?,
        email: r.get(7)?,
        phone: r.get(8)?,
        attendees: r.get(9)?,
        start: dt(10)?,
        end: dt(11)?,
        av_support: r.get(12)?,
        public_title: r.get(13)?,
        notes: r.get(14)?,
        needs: vec![],
        whatsapp_updates: r.get(15)?,
        offered_at: opt_dt(r, 16)?,
        offer_expires_at: opt_dt(r, 17)?,
        booking_id: r.get(18)?,
        anonymised: r.get(19)?,
        created_at: dt(20)?,
        updated_at: dt(21)?,
    })
}

fn fill_needs(conn: &Connection, mut e: Entry) -> rusqlite::Result<Entry> {
    e.needs = db::load_lines(conn, "booking_waitlist_needs", "waitlist_id", e.id)?;
    Ok(e)
}

fn get_entry(conn: &Connection, id: Id) -> Result<Entry, ApiError> {
    let e = conn
        .query_row(&format!("SELECT {COLS} FROM booking_waitlist WHERE id = ?1"), [id], row_to_entry)
        .optional()?
        .ok_or_else(ApiError::not_found)?;
    Ok(fill_needs(conn, e)?)
}

fn get_entry_by_token(conn: &Connection, token: &str) -> Result<Entry, ApiError> {
    let e = conn
        .query_row(&format!("SELECT {COLS} FROM booking_waitlist WHERE token = ?1"), [token], row_to_entry)
        .optional()?
        .ok_or_else(ApiError::not_found)?;
    Ok(fill_needs(conn, e)?)
}

/// Entries in FIFO order: when they joined, in join order within one second.
fn load_entries(conn: &Connection, where_sql: &str, args: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<Vec<Entry>> {
    let sql = format!("SELECT {COLS} FROM booking_waitlist {where_sql} ORDER BY created_at, id");
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<Entry> = stmt.query_map(args, row_to_entry)?.collect::<Result<_, _>>()?;
    drop(stmt);
    rows.into_iter().map(|e| fill_needs(conn, e)).collect()
}

fn active_entries(conn: &Connection, room_id: Option<Id>) -> rusqlite::Result<Vec<Entry>> {
    match room_id {
        Some(r) => load_entries(conn, "WHERE status IN ('waiting','offered') AND room_id = ?1", &[&r]),
        None => load_entries(conn, "WHERE status IN ('waiting','offered')", &[]),
    }
}

/// Each active entry's place among the active entries ahead of it whose time
/// overlaps its own in the same room (the first waiter for a slot is 1).
fn positions(active: &[Entry]) -> HashMap<Id, usize> {
    let mut out = HashMap::new();
    for (i, e) in active.iter().enumerate() {
        let ahead = active[..i].iter().filter(|o| o.room_id == e.room_id && o.span().overlaps(&e.span())).count();
        out.insert(e.id, ahead + 1);
    }
    out
}

pub(crate) fn position_of(conn: &Connection, e: &Entry) -> rusqlite::Result<Option<usize>> {
    if !e.active() {
        return Ok(None);
    }
    let active = active_entries(conn, Some(e.room_id))?;
    Ok(positions(&active).get(&e.id).copied())
}

/// One entry as JSON. The private `token` (and, once claimed, the new
/// booking's) is only for the entry's own status link, never for staff.
pub(crate) fn entry_json(conn: &Connection, e: &Entry, position: Option<usize>, own_link: bool) -> Result<Value, ApiError> {
    let room: String = conn.query_row("SELECT name FROM rooms WHERE id = ?1", [e.room_id], |r| r.get(0)).optional()?.unwrap_or_default();
    let mut v = json!({
        "id": e.id,
        "status": e.status,
        "room_id": e.room_id,
        "room": room,
        "title": e.title,
        "organiser_name": e.organiser_name,
        "organisation": e.organisation,
        "group": e.organisation,
        "email": e.email,
        "phone": e.phone,
        "attendees": e.attendees,
        "start_at": e.start,
        "end_at": e.end,
        "av_support": e.av_support,
        "public_title": e.public_title,
        "notes": e.notes,
        "needs": e.needs,
        "whatsapp_updates": e.whatsapp_updates,
        "offered_at": e.offered_at,
        "offer_expires_at": e.offer_expires_at,
        "booking_id": e.booking_id,
        "anonymised": e.anonymised,
        "position": position,
        "created_at": e.created_at,
        "updated_at": e.updated_at,
    });
    if own_link {
        v["token"] = json!(e.token);
        if let Some(b) = e.booking_id {
            let booking_token: Option<String> = conn.query_row("SELECT token FROM bookings WHERE id = ?1", [b], |r| r.get(0)).optional()?;
            v["booking_token"] = json!(booking_token);
        }
    }
    Ok(v)
}

// ------------------------------------------------------------------- input

/// Joining the waitlist. Booking-shaped (`start_at`/`end_at`, as the booking
/// form sends) or date-shaped (`date` with `start_time`/`end_time`); `group`
/// is the booking form's `organisation`. The booking form's equipment needs,
/// AV help and public-calendar choices are kept and carried onto the booking
/// a claim makes, so being waitlisted loses none of the request.
#[derive(Deserialize, Clone, Default)]
pub struct JoinIn {
    #[serde(default)]
    room_id: Id,
    #[serde(default, alias = "event_name")]
    title: String,
    #[serde(default, alias = "name")]
    organiser_name: String,
    #[serde(default, alias = "group", alias = "group_name")]
    organisation: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    phone: String,
    attendees: Option<i64>,
    #[serde(default)]
    start_at: String,
    #[serde(default)]
    end_at: String,
    #[serde(default, alias = "start_date")]
    date: String,
    #[serde(default)]
    start_time: String,
    #[serde(default)]
    end_time: String,
    duration_minutes: Option<i64>,
    #[serde(default)]
    recurrence: String,
    #[serde(default)]
    needs: Vec<Line>,
    #[serde(default)]
    av_support: bool,
    #[serde(default)]
    public_title: bool,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    whatsapp_updates: bool,
}

fn minute(dt: NaiveDateTime) -> NaiveDateTime {
    dt.with_second(0).and_then(|d| d.with_nanosecond(0)).unwrap_or(dt)
}

fn resolve_span(b: &JoinIn) -> Result<Span, ApiError> {
    let start = if !b.start_at.trim().is_empty() {
        parse_dt(b.start_at.trim())
    } else if !b.date.trim().is_empty() && !b.start_time.trim().is_empty() {
        parse_dt(&format!("{}T{}", b.date.trim(), b.start_time.trim()))
    } else {
        None
    }
    .ok_or_else(|| ApiError::bad("Start date/time is invalid"))?;
    let start = minute(start);
    let end = if !b.end_at.trim().is_empty() {
        parse_dt(b.end_at.trim())
    } else if !b.date.trim().is_empty() && !b.end_time.trim().is_empty() {
        parse_dt(&format!("{}T{}", b.date.trim(), b.end_time.trim()))
    } else {
        b.duration_minutes.map(|m| start + Duration::minutes(m))
    }
    .ok_or_else(|| ApiError::bad("End date/time is invalid"))?;
    Ok(Span::new(start, minute(end)))
}

/// A join request, validated.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Validated {
    pub room_id: Id,
    pub span: Span,
    pub title: String,
    pub organiser_name: String,
    pub organisation: String,
    pub email: String,
    pub phone: String,
    pub attendees: Option<i64>,
    pub needs: Vec<(Want, i64)>,
    pub av_support: bool,
    pub public_title: bool,
    pub notes: String,
    pub whatsapp_updates: bool,
}

/// The booking form's equipment validation: real kinds/models, and no more
/// of anything than the room holds (`bookings::validate_slot` does the same).
fn validate_needs(conn: &Connection, room_id: Id, room_name: &str, needs: &[Line]) -> Result<Vec<(Want, i64)>, ApiError> {
    let merged = validate_lines(conn, needs, false, 0)?;
    if !merged.is_empty() {
        let cat = db::load_catalog(conn)?;
        let mut asked: BTreeMap<Want, i64> = BTreeMap::new();
        for (&w, &q) in &merged {
            for a in cat.path(w) {
                *asked.entry(a).or_insert(0) += q;
            }
        }
        let owned = bookings::room_stock_under(conn, &cat, room_id)?;
        let refs = load_refs(conn)?;
        for (w, q) in asked {
            let have = owned.get(&w).copied().unwrap_or(0);
            if q > have {
                return Err(ApiError::bad(format!("{room_name} only has {have} × {}", refs.want_name(w))));
            }
        }
    }
    Ok(merged.into_iter().collect())
}

fn validate_join(conn: &Connection, b: &JoinIn, t: NaiveDateTime) -> Result<Validated, ApiError> {
    match b.recurrence.trim() {
        "" | "none" | "once" => {}
        _ => return Err(ApiError::bad("The waitlist is for a single date. For a repeating booking, send a booking request instead")),
    }
    let room: Option<(String, bool)> =
        conn.query_row("SELECT name, bookable FROM rooms WHERE id = ?1", [b.room_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let room_name = match room {
        None => return Err(ApiError::bad("Please choose a room")),
        Some((_, false)) => return Err(ApiError::bad("That room can't be booked online")),
        Some((name, true)) => name,
    };
    let needs = validate_needs(conn, b.room_id, &room_name, &b.needs)?;
    let span = resolve_span(b)?;
    if span.end <= span.start {
        return Err(ApiError::bad("The end must be after the start"));
    }
    if (span.end - span.start).num_minutes() > MAX_WAIT_MINUTES {
        return Err(ApiError::bad("A waitlist entry can be at most 7 days long"));
    }
    if span.start < t {
        return Err(ApiError::bad("Please choose a time in the future"));
    }
    let organiser_name = required(&b.organiser_name, "Your name")?;
    let organisation = clean(&b.organisation, "Organisation")?;
    let email = clean(&b.email, "Email")?;
    let phone = clean(&b.phone, "Phone")?;
    if email.is_empty() && phone.is_empty() {
        return Err(ApiError::bad("Please give an email or phone number so we can reach you"));
    }
    if b.attendees.is_some_and(|n| !(1..=100_000).contains(&n)) {
        return Err(ApiError::bad("Number of people looks wrong"));
    }
    // A claim becomes a booking, which needs an event name: the group's, or
    // the organiser's, when the form didn't give one.
    let title = clean(&b.title, "Event name")?;
    let title = if !title.is_empty() {
        title
    } else if !organisation.is_empty() {
        organisation.clone()
    } else {
        organiser_name.clone()
    };
    Ok(Validated {
        room_id: b.room_id,
        span,
        title,
        organiser_name,
        organisation,
        email,
        phone,
        attendees: b.attendees,
        needs,
        av_support: b.av_support,
        public_title: b.public_title,
        notes: clean(&b.notes, "Notes")?,
        whatsapp_updates: b.whatsapp_updates,
    })
}

// ------------------------------------------------------------- slot checks

fn rule_for_span(span: Span) -> Rule {
    Rule {
        start_date: span.start.date(),
        start_time: span.start.time(),
        duration_minutes: (span.end - span.start).num_minutes().max(1),
        recurrence: Recurrence::None,
        until: None,
    }
}

/// Overlaps something occupying the room (a church event, approved bookings
/// included), by the usual clash rules.
fn clashes_with_room(conn: &Connection, room_id: Id, span: Span) -> Result<bool, ApiError> {
    Ok(!bookings::check_clashes(conn, room_id, &rule_for_span(span), None)?.clashes.is_empty())
}

/// Entries that hold this time back from a new offer: a live offer, or a
/// claimed entry whose booking is still waiting for a decision.
pub(crate) fn blockers(conn: &Connection, room_id: Id, span: Span, exclude: Option<Id>) -> Result<Vec<Entry>, ApiError> {
    let mut out: Vec<Entry> = load_entries(
        conn,
        "WHERE (status = 'offered' OR (status = 'claimed' AND booking_id IN (SELECT id FROM bookings WHERE status = 'pending')))
           AND room_id = ?1",
        &[&room_id],
    )?
    .into_iter()
    .filter(|e| Some(e.id) != exclude && e.span().overlaps(&span))
    .collect();
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    Ok(out)
}

/// Taken for waitlist purposes: occupied, offered to someone, or claimed by
/// a waiter whose booking is still pending.
pub(crate) fn slot_taken(conn: &Connection, room_id: Id, span: Span) -> Result<bool, ApiError> {
    Ok(clashes_with_room(conn, room_id, span)? || !blockers(conn, room_id, span, None)?.is_empty())
}

/// Is a live offer (or a claimed entry's pending booking) holding this time?
pub(crate) fn has_hold(conn: &Connection, room_id: Id, span: Span) -> Result<bool, ApiError> {
    Ok(!blockers(conn, room_id, span, None)?.is_empty())
}

/// The holds standing in the way of approving booking `booking_id` for any
/// of `spans`: live offers, and other waiters' claimed bookings still to be
/// decided. Approving the claimed booking itself is never blocked by it.
pub(crate) fn blockers_for_booking(conn: &Connection, room_id: Id, spans: &[Span], booking_id: Id) -> Result<Vec<Entry>, ApiError> {
    let held = load_entries(
        conn,
        "WHERE (status = 'offered' OR (status = 'claimed' AND booking_id IN (SELECT id FROM bookings WHERE status = 'pending')))
           AND room_id = ?1",
        &[&room_id],
    )?;
    Ok(held.into_iter().filter(|e| e.booking_id != Some(booking_id) && spans.iter().any(|s| e.span().overlaps(s))).collect())
}

/// Every live offer, for showing held times as busy on the public calendar.
pub(crate) fn offered_entries(conn: &Connection) -> rusqlite::Result<Vec<Entry>> {
    load_entries(conn, "WHERE status = 'offered'", &[])
}

/// An active entry for the exact room and time by the same organiser (email,
/// case aside, or phone when either side has no email).
fn find_duplicate(conn: &Connection, v: &Validated) -> rusqlite::Result<Option<Id>> {
    conn.query_row(
        "SELECT id FROM booking_waitlist
         WHERE status IN ('waiting','offered') AND room_id = ?1 AND start_at = ?2 AND end_at = ?3
           AND ((?4 <> '' AND lower(email) = lower(?4))
             OR (?5 <> '' AND phone = ?5 AND (?4 = '' OR email = '')))
         ORDER BY created_at, id LIMIT 1",
        params![v.room_id, fmt_dt(v.span.start), fmt_dt(v.span.end), v.email, v.phone],
        |r| r.get(0),
    )
    .optional()
}

fn duplicate_error(existing: Id) -> ApiError {
    ApiError::conflict(
        "You are already on the waitlist for that room and time",
        Some(json!({ "duplicate": true, "existing_id": existing })),
    )
}

/// Joins the queue. The caller holds the transaction (checking for a
/// duplicate and inserting must be one step).
pub(crate) fn join(conn: &Connection, v: &Validated, t: NaiveDateTime) -> Result<Entry, ApiError> {
    if let Some(existing) = find_duplicate(conn, v)? {
        return Err(duplicate_error(existing));
    }
    if !slot_taken(conn, v.room_id, v.span)? {
        return Err(ApiError::conflict(
            "That room is free at that time, so you can book it instead of joining the waitlist",
            Some(json!({ "free": true })),
        ));
    }
    let token = random_token(32);
    let ts = fmt_dt(t);
    let inserted = conn.execute(
        "INSERT INTO booking_waitlist(token, status, room_id, title, organiser_name, organisation, email, phone,
             attendees, start_at, end_at, av_support, public_title, notes, whatsapp_updates, created_at, updated_at)
         VALUES (?1, 'waiting', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)",
        params![
            token,
            v.room_id,
            v.title,
            v.organiser_name,
            v.organisation,
            v.email,
            v.phone,
            v.attendees,
            fmt_dt(v.span.start),
            fmt_dt(v.span.end),
            v.av_support,
            v.public_title,
            v.notes,
            v.whatsapp_updates && !v.phone.is_empty(),
            ts,
        ],
    );
    match inserted {
        Ok(_) => {
            let id = conn.last_insert_rowid();
            db::save_lines(conn, "booking_waitlist_needs", "waitlist_id", id, &v.needs)?;
            get_entry(conn, id)
        }
        // The partial unique index, if a duplicate raced past the check.
        Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
            let existing = find_duplicate(conn, v)?.unwrap_or(0);
            Err(duplicate_error(existing))
        }
        Err(e) => Err(e.into()),
    }
}

// --------------------------------------------------------- offers & expiry

fn set_status(conn: &Connection, id: Id, status: &str, t: NaiveDateTime) -> rusqlite::Result<()> {
    conn.execute("UPDATE booking_waitlist SET status = ?1, updated_at = ?2 WHERE id = ?3", params![status, fmt_dt(t), id])?;
    Ok(())
}

/// Offers the slot to one entry: 24 hours from `t` to claim it, and tells
/// the organiser the way booking decisions are told.
fn mark_offered(conn: &Connection, id: Id, t: NaiveDateTime) -> Result<(), ApiError> {
    conn.execute(
        "UPDATE booking_waitlist SET status = 'offered', offered_at = ?1, offer_expires_at = ?2, updated_at = ?1 WHERE id = ?3",
        params![fmt_dt(t), fmt_dt(t + Duration::hours(CLAIM_WINDOW_HOURS)), id],
    )?;
    whatsapp::waitlist_offered(conn, id)
}

/// Offers every waiting entry whose time is now free, in FIFO order,
/// skipping any that overlap a live offer or a claimed entry's pending
/// booking in the same room. Entries whose date has passed expire. Returns
/// the entries newly offered. The caller holds the transaction.
pub(crate) fn offer_available(conn: &Connection, t: NaiveDateTime) -> Result<Vec<Id>, ApiError> {
    let candidates = load_entries(conn, "WHERE status = 'waiting'", &[])?;
    let mut held: Vec<(Id, Span)> = load_entries(
        conn,
        "WHERE status = 'offered'
            OR (status = 'claimed' AND booking_id IN (SELECT id FROM bookings WHERE status = 'pending'))",
        &[],
    )?
    .into_iter()
    .map(|e| (e.room_id, e.span()))
    .collect();
    let mut offered = Vec::new();
    for cand in candidates {
        if cand.end <= t {
            set_status(conn, cand.id, "expired", t)?;
            continue;
        }
        if held.iter().any(|(room, span)| *room == cand.room_id && span.overlaps(&cand.span())) {
            continue;
        }
        if clashes_with_room(conn, cand.room_id, cand.span())? {
            continue;
        }
        mark_offered(conn, cand.id, t)?;
        held.push((cand.room_id, cand.span()));
        offered.push(cand.id);
    }
    Ok(offered)
}

/// Marks offers whose claim window has run out (`offer_expires_at <= t`) as
/// expired. Returns how many. The caller holds the transaction.
pub(crate) fn expire_offers(conn: &Connection, t: NaiveDateTime) -> rusqlite::Result<usize> {
    let mut stmt =
        conn.prepare("SELECT id FROM booking_waitlist WHERE status = 'offered' AND offer_expires_at <= ?1 ORDER BY offer_expires_at, id")?;
    let ids: Vec<Id> = stmt.query_map([fmt_dt(t)], |r| r.get(0))?.collect::<Result<_, _>>()?;
    drop(stmt);
    for id in &ids {
        set_status(conn, *id, "expired", t)?;
    }
    Ok(ids.len())
}

/// Expires lapsed offers, then offers freed slots on. The caller holds the
/// transaction (a booking change and the offers it causes are one step).
/// Offers whose slot has been taken again (staff approved another booking
/// anyway, or a church event was put over it) go back to waiting in their
/// original place, so the waiter is offered it again if it frees up rather
/// than quietly losing their turn.
fn requeue_taken_offers(conn: &Connection, t: NaiveDateTime) -> Result<(), ApiError> {
    for e in load_entries(conn, "WHERE status = 'offered'", &[])? {
        if clashes_with_room(conn, e.room_id, e.span())? {
            conn.execute(
                "UPDATE booking_waitlist SET status = 'waiting', offered_at = NULL, offer_expires_at = NULL, updated_at = ?1 WHERE id = ?2",
                params![fmt_dt(t), e.id],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn expire_and_offer(conn: &Connection, t: NaiveDateTime) -> Result<Vec<Id>, ApiError> {
    expire_offers(conn, t)?;
    requeue_taken_offers(conn, t)?;
    offer_available(conn, t)
}

/// [`expire_and_offer`] in its own transaction, in the church's local time.
/// Run at the top of waitlist requests and by the background pass, so an
/// expired offer is never seen (or claimed) and the next waiter is offered
/// the slot without waiting for a booking to change.
pub(crate) fn run_expiry(conn: &mut Connection) -> Result<Vec<Id>, ApiError> {
    run_expiry_at(conn, now(conn))
}

pub(crate) fn run_expiry_at(conn: &mut Connection, t: NaiveDateTime) -> Result<Vec<Id>, ApiError> {
    let tx = conn.transaction()?;
    let offered = expire_and_offer(&tx, t)?;
    tx.commit()?;
    Ok(offered)
}

// ---------------------------------------------------------------- claiming

/// Creates the ordinary pending booking a claim becomes. The caller holds
/// the transaction.
fn create_pending_booking(conn: &Connection, e: &Entry, t: NaiveDateTime) -> Result<(Id, String), ApiError> {
    let token = random_token(32);
    let ts = fmt_dt(t);
    conn.execute(
        "INSERT INTO bookings(token, status, room_id, title, organiser_name, organisation, email, phone, attendees,
             start_date, start_time, duration_minutes, recurrence, interval_weeks, nth, until, av_support,
             public_title, notes, whatsapp_updates, created_at, updated_at)
         VALUES (?1, 'pending', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'none', 1, 1, NULL, ?12, ?13, ?14, ?15, ?16, ?16)",
        params![
            token,
            e.room_id,
            e.title,
            e.organiser_name,
            e.organisation,
            e.email,
            e.phone,
            e.attendees,
            e.start.date().format("%Y-%m-%d").to_string(),
            e.start.time().format("%H:%M").to_string(),
            (e.end - e.start).num_minutes(),
            e.av_support,
            e.public_title,
            e.notes,
            e.whatsapp_updates && !e.phone.is_empty(),
            ts,
        ],
    )?;
    let booking_id = conn.last_insert_rowid();
    let needs: Vec<(Want, i64)> = e.needs.iter().map(|n| (n.want, n.quantity)).collect();
    db::save_lines(conn, "booking_needs", "booking_id", booking_id, &needs)?;
    Ok((booking_id, token))
}

/// Turns an offered (or, for staff, a waiting) entry into a pending booking
/// and marks it claimed. `notify_staff`: a claim is a new public request, so
/// staff hear about it like one; a staff promotion is their own doing. The
/// caller holds the transaction.
fn claim_entry(conn: &Connection, e: &Entry, t: NaiveDateTime, notify_staff: bool) -> Result<(Id, String), ApiError> {
    let clashes = bookings::check_clashes(conn, e.room_id, &rule_for_span(e.span()), None)?.clashes.len();
    let (booking_id, booking_token) = create_pending_booking(conn, e, t)?;
    conn.execute(
        "UPDATE booking_waitlist SET status = 'claimed', booking_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![booking_id, fmt_dt(t), e.id],
    )?;
    if notify_staff {
        whatsapp::booking_requested(conn, booking_id, clashes)?;
    }
    Ok((booking_id, booking_token))
}

/// An offered waiter says no: the slot goes to the next waiter. The caller
/// holds the transaction.
fn decline_offer(conn: &Connection, e: &Entry, t: NaiveDateTime) -> Result<(), ApiError> {
    if e.status != "offered" {
        return Err(ApiError::conflict("This waitlist entry hasn't been offered the room", None));
    }
    set_status(conn, e.id, "declined", t)?;
    offer_available(conn, t)?;
    Ok(())
}

/// A waiter leaves the queue (an offered one's slot goes to the next
/// waiter). The caller holds the transaction.
fn leave_queue(conn: &Connection, e: &Entry, t: NaiveDateTime, to: &str) -> Result<(), ApiError> {
    if !e.active() {
        return Err(ApiError::conflict(format!("This waitlist entry is already {}", e.status), None));
    }
    let was_offered = e.status == "offered";
    set_status(conn, e.id, to, t)?;
    if was_offered {
        offer_available(conn, t)?;
    }
    Ok(())
}

/// What a WhatsApp message about an offer says (see `whatsapp`).
pub(crate) struct Brief {
    pub token: String,
    pub status: String,
    pub title: String,
    pub room: String,
    /// "Sat 14 Dec 2026, 10:00–12:00".
    pub when: String,
    pub phone: String,
    pub whatsapp_updates: bool,
    pub offer_expires_at: Option<NaiveDateTime>,
}

pub(crate) fn brief(conn: &Connection, id: Id) -> Result<Brief, ApiError> {
    let e = get_entry(conn, id)?;
    let room: String = conn.query_row("SELECT name FROM rooms WHERE id = ?1", [e.room_id], |r| r.get(0)).optional()?.unwrap_or_default();
    Ok(Brief {
        when: whatsapp::describe_rule(&rule_for_span(e.span())),
        token: e.token,
        status: e.status,
        title: e.title,
        room,
        phone: e.phone,
        whatsapp_updates: e.whatsapp_updates,
        offer_expires_at: e.offer_expires_at,
    })
}

// ------------------------------------------------------------- public API

async fn public_join(church: Church, Json(b): Json<JoinIn>) -> ApiResult<Value> {
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let t = now(&conn);
    let v = validate_join(&conn, &b, t)?;
    let tx = conn.transaction()?;
    let entry = join(&tx, &v, t)?;
    tx.commit()?;
    let position = position_of(&conn, &entry)?;
    Ok(Json(json!({
        "token": entry.token,
        "id": entry.id,
        "status": entry.status,
        "position": position,
        "waitlist": entry_json(&conn, &entry, position, true)?,
    })))
}

async fn public_status(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entry = get_entry_by_token(&conn, &token)?;
    let position = position_of(&conn, &entry)?;
    let refs = load_refs(&conn)?;
    let needs: Vec<Value> = entry.needs.iter().map(|n| json!({ "name": refs.want_name(n.want), "quantity": n.quantity })).collect();
    let mut v = entry_json(&conn, &entry, position, true)?;
    v["needs"] = json!(needs);
    v["church_name"] = json!(db::get_settings(&conn)?.church_name);
    Ok(Json(v))
}

/// "Download my details" for a waitlist entry (see `mydata`).
async fn public_data(church: Church, Path(token): Path<String>) -> Result<Response, ApiError> {
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let e = get_entry_by_token(&conn, &token)?;
    let refs = load_refs(&conn)?;
    let position = position_of(&conn, &e)?;
    let request = json!({
        "reference": format!("Waitlist entry #{}", e.id),
        "status": e.status,
        "joined_at": e.created_at,
        "last_changed_at": e.updated_at,
        "your_name": e.organiser_name,
        "organisation": e.organisation,
        "email": e.email,
        "phone": e.phone,
        "event_name": e.title,
        "room": refs.rooms.get(&e.room_id).cloned().unwrap_or_default(),
        "starts_at": e.start,
        "ends_at": e.end,
        "place_in_the_queue": position,
        "offered_at": e.offered_at,
        "offer_ends_at": e.offer_expires_at,
        "number_of_people": e.attendees,
        "equipment": e.needs.iter().map(|n| json!({ "name": refs.want_name(n.want), "quantity": n.quantity })).collect::<Vec<_>>(),
        "av_help_requested": e.av_support,
        "show_event_name_on_public_calendar": e.public_title,
        "your_notes": e.notes,
        "whatsapp_updates": e.whatsapp_updates,
    });
    let messages = mydata::messages_with_link(&conn, &format!("/waitlist/{}", e.token))?;
    let church_name = db::get_settings(&conn)?.church_name;
    mydata::file(
        &conn,
        &format!("waitlist-{}", e.id),
        mydata::About {
            what: "this waitlist entry for a room",
            why: "To hold your place for a room and time that is already booked, and to get in touch if it \
                  becomes free. Claiming an offer turns it into a normal room booking request.",
            who_sees_it: format!("Staff at {church_name} who handle room bookings."),
            source: "You gave these details when you joined the waitlist, on the room booking form.",
            kept: mydata::organiser_retention(&conn)?,
        },
        json!({ "request": request, "whatsapp_messages": messages }),
    )
}

async fn public_leave(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entry = get_entry_by_token(&conn, &token)?;
    let tx = conn.transaction()?;
    leave_queue(&tx, &entry, now(&tx), "left")?;
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

async fn public_claim(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entry = get_entry_by_token(&conn, &token)?;
    if entry.status == "expired" {
        return Err(ApiError::conflict("The time to claim this room has run out, so it has been offered to the next person waiting", None));
    }
    if entry.status != "offered" {
        return Err(ApiError::conflict("This room hasn't been offered to you yet", None));
    }
    let t = now(&conn);
    if entry.offer_expires_at.is_some_and(|x| x <= t) {
        return Err(ApiError::conflict("The time to claim this room has run out, so it has been offered to the next person waiting", None));
    }
    if entry.end <= t {
        let tx = conn.transaction()?;
        set_status(&tx, entry.id, "expired", t)?;
        tx.commit()?;
        return Err(ApiError::conflict("That time has passed, so this waitlist entry has expired", None));
    }
    let tx = conn.transaction()?;
    let (booking_id, booking_token) = claim_entry(&tx, &entry, t, true)?;
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "booking_id": booking_id, "booking_token": booking_token })))
}

async fn public_decline(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entry = get_entry_by_token(&conn, &token)?;
    let tx = conn.transaction()?;
    decline_offer(&tx, &entry, now(&tx))?;
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

// -------------------------------------------------------------- staff API

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    room_id: Option<Id>,
}

/// The queue, in FIFO order. Without `status`, the active queue (waiting
/// and offered); `status=all`, or one status, for the rest.
async fn staff_list(staff: Staff, church: Church, Query(q): Query<ListQuery>) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entries: Vec<Entry> = match (q.status.as_deref().filter(|s| !s.is_empty()), q.room_id) {
        (None, None) => active_entries(&conn, None)?,
        (None, Some(r)) => active_entries(&conn, Some(r))?,
        (Some("all"), None) => load_entries(&conn, "", &[])?,
        (Some("all"), Some(r)) => load_entries(&conn, "WHERE room_id = ?1", &[&r])?,
        (Some(s), None) => load_entries(&conn, "WHERE status = ?1", &[&s])?,
        (Some(s), Some(r)) => load_entries(&conn, "WHERE status = ?1 AND room_id = ?2", &[&s, &r])?,
    };
    let pos = positions(&active_entries(&conn, None)?);
    let out: Vec<Value> = entries.iter().map(|e| entry_json(&conn, e, pos.get(&e.id).copied(), false)).collect::<Result<_, _>>()?;
    Ok(Json(json!(out)))
}

async fn staff_get(staff: Staff, church: Church, Path(id): Path<Id>) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entry = get_entry(&conn, id)?;
    let position = position_of(&conn, &entry)?;
    Ok(Json(entry_json(&conn, &entry, position, false)?))
}

async fn staff_remove(staff: Staff, church: Church, Extension(client): Extension<limits::Client>, Path(id): Path<Id>) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let mut conn = church.conn();
    run_expiry(&mut conn)?;
    let entry = get_entry(&conn, id)?;
    let tx = conn.transaction()?;
    leave_queue(&tx, &entry, now(&tx), "removed")?;
    audit::record(&tx, &audit::Actor::staff(&staff, &client.0), "waitlist entry removed", &format!("waitlist {id}"), "");
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct PromoteIn {
    /// Skip the offer and the claim: make the pending booking now (for when
    /// staff have already heard from the organiser that they want it).
    #[serde(default)]
    create_booking: bool,
}

/// Promotes one waiter by hand: offers them the slot now (the usual 24-hour
/// claim window), ahead of an automatic offer. The slot must actually be
/// free, and not already offered to someone overlapping. With
/// `create_booking`, the pending booking is made at once instead.
async fn staff_promote(
    staff: Staff,
    church: Church,
    Extension(client): Extension<limits::Client>,
    Path(id): Path<Id>,
    body: Option<Json<PromoteIn>>,
) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let create_booking = body.map(|Json(b)| b.create_booking).unwrap_or(false);
    let mut conn = church.conn();
    // Only lapse old offers here, without offering the next waiter: this
    // promotion is staff choosing who gets the slot, possibly out of turn.
    {
        let t = now(&conn);
        let tx = conn.transaction()?;
        expire_offers(&tx, t)?;
        tx.commit()?;
    }
    let entry = get_entry(&conn, id)?;
    let t = now(&conn);
    let tx = conn.transaction()?;
    let (booking_id, booking_token) = if create_booking {
        if !entry.active() {
            return Err(ApiError::conflict(format!("This waitlist entry is already {}", entry.status), None));
        }
        let (b, tok) = claim_entry(&tx, &entry, t, false)?;
        (Some(b), Some(tok))
    } else {
        match entry.status.as_str() {
            "offered" => (None, None),
            "waiting" => {
                if entry.end <= t {
                    set_status(&tx, entry.id, "expired", t)?;
                    tx.commit()?;
                    return Err(ApiError::conflict("That date has passed, so the entry has expired", None));
                }
                if !blockers(&tx, entry.room_id, entry.span(), Some(entry.id))?.is_empty() {
                    return Err(ApiError::conflict(
                        "That time is already offered to someone waiting, or claimed by a booking still to be decided",
                        None,
                    ));
                }
                if clashes_with_room(&tx, entry.room_id, entry.span())? {
                    return Err(ApiError::conflict("That room is still taken at that time", None));
                }
                mark_offered(&tx, entry.id, t)?;
                (None, None)
            }
            other => return Err(ApiError::conflict(format!("A {other} waitlist entry can't be promoted"), None)),
        }
    };
    audit::record(
        &tx,
        &audit::Actor::staff(&staff, &client.0),
        if create_booking { "waitlist entry promoted to a booking" } else { "waitlist entry offered the room" },
        &format!("waitlist {id}"),
        "",
    );
    tx.commit()?;
    let entry = get_entry(&conn, id)?;
    let mut v = entry_json(&conn, &entry, position_of(&conn, &entry)?, false)?;
    v["ok"] = json!(true);
    if let Some(b) = booking_id {
        v["booking_id"] = json!(b);
    }
    if let Some(tok) = booking_token {
        v["booking_token"] = json!(tok);
    }
    Ok(Json(v))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/waitlist", get(staff_list))
        .route("/api/waitlist/{id}", get(staff_get).delete(staff_remove))
        .route("/api/waitlist/{id}/promote", post(staff_promote))
        .route("/api/public/waitlist", post(public_join))
        .route("/api/public/waitlist/{token}", get(public_status))
        .route("/api/public/waitlist/{token}/data", get(public_data))
        .route("/api/public/waitlist/{token}/leave", post(public_leave))
        .route("/api/public/waitlist/{token}/claim", post(public_claim))
        .route("/api/public/waitlist/{token}/decline", post(public_decline))
}

// ---------------------------------------------------------- background pass

/// Expires offers for quiet churches too: churches already open every few
/// minutes, every church this process serves about hourly. On a cluster
/// node only churches it currently serves are included (`Store` sees to
/// that), as with the WhatsApp sender.
pub fn start(store: Arc<Store>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(StdDuration::from_secs(900));
        let mut passes: u64 = 0;
        loop {
            tick.tick().await;
            passes += 1;
            let sweep = passes % 4 == 1;
            let store2 = store.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || {
                let churches: Vec<Arc<ChurchDb>> = if sweep { store2.all_churches() } else { store2.open_churches() };
                for db in churches {
                    if let Err(err) = run_expiry(&mut db.conn()) {
                        tracing::error!("waitlist expiry pass failed: {err}");
                    }
                }
            })
            .await
            {
                tracing::error!("waitlist expiry pass failed: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").unwrap()
    }

    const SLOT_START: &str = "2030-03-05T19:00";
    const SLOT_END: &str = "2030-03-05T21:00";
    const T0: &str = "2030-03-01T09:00";

    fn setup() -> (Connection, Id) {
        let conn = db::open(":memory:").unwrap();
        conn.execute("INSERT INTO rooms(name) VALUES ('Main Hall')", []).unwrap();
        let room = conn.last_insert_rowid();
        (conn, room)
    }

    /// Puts a church event in the room at `date` `time` for `mins`.
    fn occupy(conn: &Connection, room: Id, date: &str, time: &str, mins: i64) -> Id {
        conn.execute(
            "INSERT INTO events(title, room_id, start_date, start_time, duration_minutes, recurrence)
             VALUES ('Service', ?1, ?2, ?3, ?4, 'none')",
            params![room, date, time, mins],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn waiter(room: Id, name: &str, email: &str, start: &str, end: &str) -> Validated {
        Validated {
            room_id: room,
            span: Span::new(at(start), at(end)),
            title: format!("{name}'s event"),
            organiser_name: name.into(),
            organisation: "Community Choir".into(),
            email: email.into(),
            phone: String::new(),
            attendees: None,
            needs: vec![],
            av_support: false,
            public_title: false,
            notes: String::new(),
            whatsapp_updates: false,
        }
    }

    fn add(conn: &mut Connection, v: &Validated, t: NaiveDateTime) -> Result<Entry, String> {
        let tx = conn.transaction().unwrap();
        let entry = join(&tx, v, t).map_err(|e| e.to_string())?;
        tx.commit().unwrap();
        Ok(entry)
    }

    fn status(conn: &Connection, id: Id) -> String {
        get_entry(conn, id).unwrap().status
    }

    fn in_tx(conn: &mut Connection, f: impl FnOnce(&Connection) -> Result<(), ApiError>) {
        let tx = conn.transaction().unwrap();
        f(&tx).unwrap();
        tx.commit().unwrap();
    }

    #[test]
    fn fifo_offers_in_join_order_and_declining_or_leaving_moves_on() {
        let (mut conn, room) = setup();
        let event = occupy(&conn, room, "2030-03-05", "19:00", 120);
        let t0 = at(T0);
        let ana = add(&mut conn, &waiter(room, "Ana", "ana@example.org", SLOT_START, SLOT_END), t0).unwrap();
        let ben = add(&mut conn, &waiter(room, "Ben", "ben@example.org", SLOT_START, SLOT_END), t0 + Duration::minutes(1)).unwrap();
        let cy = add(&mut conn, &waiter(room, "Cy", "cy@example.org", SLOT_START, SLOT_END), t0 + Duration::minutes(2)).unwrap();
        let pos = positions(&active_entries(&conn, Some(room)).unwrap());
        assert_eq!((pos[&ana.id], pos[&ben.id], pos[&cy.id]), (1, 2, 3));

        // Still taken: nobody is offered anything.
        assert!(offer_available(&conn, t0).unwrap().is_empty());
        conn.execute("DELETE FROM events WHERE id = ?1", [event]).unwrap();

        // Only the first waiter is offered it, for 24 hours from the offer.
        let offer_at = t0 + Duration::hours(1);
        assert_eq!(offer_available(&conn, offer_at).unwrap(), vec![ana.id]);
        let offered = get_entry(&conn, ana.id).unwrap();
        assert_eq!(offered.status, "offered");
        assert_eq!(offered.offer_expires_at, Some(offer_at + Duration::hours(CLAIM_WINDOW_HOURS)));
        assert_eq!((status(&conn, ben.id), status(&conn, cy.id)), ("waiting".into(), "waiting".into()));

        // Ana says no: Ben is offered it next, nobody jumps the queue.
        let ana_now = offered;
        in_tx(&mut conn, |tx| decline_offer(tx, &ana_now, offer_at + Duration::hours(2)));
        assert_eq!(status(&conn, ana.id), "declined");
        assert_eq!(status(&conn, ben.id), "offered");
        assert_eq!(status(&conn, cy.id), "waiting");

        // Ben leaves instead of claiming: Cy is offered it.
        let ben_now = get_entry(&conn, ben.id).unwrap();
        in_tx(&mut conn, |tx| leave_queue(tx, &ben_now, offer_at + Duration::hours(3), "left"));
        assert_eq!(status(&conn, ben.id), "left");
        assert_eq!(status(&conn, cy.id), "offered");
    }

    #[test]
    fn duplicates_for_the_same_slot_are_blocked() {
        let (mut conn, room) = setup();
        occupy(&conn, room, "2030-03-05", "19:00", 120);
        occupy(&conn, room, "2030-03-05", "21:00", 60);
        let t0 = at(T0);
        let ana = add(&mut conn, &waiter(room, "Ana", "Ana@Example.org", SLOT_START, SLOT_END), t0).unwrap();
        // The same person (email case aside), the exact same room and time.
        let again = add(&mut conn, &waiter(room, "Ana Again", "ana@example.org", SLOT_START, SLOT_END), t0);
        assert!(again.is_err_and(|e| e.contains("already on the waitlist")), "duplicate blocked");
        // A different person for the same slot is the whole point of a queue.
        assert!(add(&mut conn, &waiter(room, "Ben", "ben@example.org", SLOT_START, SLOT_END), t0).is_ok());
        // The same person for a different (also taken) time is fine.
        assert!(add(&mut conn, &waiter(room, "Ana", "ana@example.org", "2030-03-05T21:00", "2030-03-05T22:00"), t0).is_ok());
        // No email? The phone identifies the organiser instead.
        let mut by_phone = waiter(room, "Pat", "", SLOT_START, SLOT_END);
        by_phone.phone = "+447700900123".into();
        assert!(add(&mut conn, &by_phone, t0).is_ok());
        assert!(add(&mut conn, &by_phone, t0).is_err(), "phone duplicate blocked");
        // Once Ana has left, she can join again.
        let ana_now = get_entry(&conn, ana.id).unwrap();
        in_tx(&mut conn, |tx| leave_queue(tx, &ana_now, t0, "left"));
        assert!(add(&mut conn, &waiter(room, "Ana", "ana@example.org", SLOT_START, SLOT_END), t0).is_ok());
    }

    #[test]
    fn a_free_slot_and_a_repeating_request_are_refused() {
        let (mut conn, room) = setup();
        let t0 = at(T0);
        let free = add(&mut conn, &waiter(room, "Ana", "ana@example.org", SLOT_START, SLOT_END), t0);
        assert!(free.is_err_and(|e| e.contains("is free")), "joining a free slot points at booking it");
        occupy(&conn, room, "2030-03-05", "19:00", 120);
        let repeating: JoinIn = serde_json::from_value(serde_json::json!({
            "room_id": room, "organiser_name": "Ana", "email": "ana@example.org",
            "start_at": SLOT_START, "end_at": SLOT_END, "recurrence": "weekly",
        }))
        .unwrap();
        assert!(validate_join(&conn, &repeating, t0).is_err_and(|e| e.to_string().contains("single date")));
        // The booking form's field spellings work: `group` becomes the
        // organisation, and stands in for the event name on a claim.
        let by_group: JoinIn = serde_json::from_value(serde_json::json!({
            "room_id": room, "name": "Ana", "group": "Choir", "email": "ana@example.org",
            "date": "2030-03-05", "start_time": "19:00", "end_time": "21:00", "notes": "Piano please",
        }))
        .unwrap();
        let v = validate_join(&conn, &by_group, t0).unwrap();
        assert_eq!((v.organisation.as_str(), v.title.as_str(), v.notes.as_str()), ("Choir", "Choir", "Piano please"));
        assert_eq!(v.span, Span::new(at(SLOT_START), at(SLOT_END)));
    }

    #[test]
    fn an_offer_expires_after_24_hours_and_the_next_waiter_is_offered() {
        let (mut conn, room) = setup();
        let event = occupy(&conn, room, "2030-03-05", "19:00", 120);
        let t0 = at(T0);
        let ana = add(&mut conn, &waiter(room, "Ana", "ana@example.org", SLOT_START, SLOT_END), t0).unwrap();
        let ben = add(&mut conn, &waiter(room, "Ben", "ben@example.org", SLOT_START, SLOT_END), t0 + Duration::minutes(1)).unwrap();
        conn.execute("DELETE FROM events WHERE id = ?1", [event]).unwrap();
        let offer_at = t0 + Duration::hours(1);
        assert_eq!(offer_available(&conn, offer_at).unwrap(), vec![ana.id]);
        let expiry = offer_at + Duration::hours(CLAIM_WINDOW_HOURS);

        // A minute before the deadline the offer is still Ana's.
        assert!(run_expiry_at(&mut conn, expiry - Duration::minutes(1)).unwrap().is_empty());
        assert_eq!(status(&conn, ana.id), "offered");
        assert_eq!(status(&conn, ben.id), "waiting");

        // At the deadline it has run out: Ana expires, Ben gets a fresh 24 hours.
        assert_eq!(run_expiry_at(&mut conn, expiry).unwrap(), vec![ben.id]);
        assert_eq!(status(&conn, ana.id), "expired");
        let ben_now = get_entry(&conn, ben.id).unwrap();
        assert_eq!(ben_now.status, "offered");
        assert_eq!(ben_now.offer_expires_at, Some(expiry + Duration::hours(CLAIM_WINDOW_HOURS)));
    }

    #[test]
    fn claiming_makes_a_pending_booking_and_holds_the_next_offer() {
        let (mut conn, room) = setup();
        let event = occupy(&conn, room, "2030-03-05", "19:00", 120);
        let t0 = at(T0);
        let ana = add(&mut conn, &waiter(room, "Ana", "ana@example.org", SLOT_START, SLOT_END), t0).unwrap();
        let ben = add(&mut conn, &waiter(room, "Ben", "ben@example.org", SLOT_START, SLOT_END), t0 + Duration::minutes(1)).unwrap();
        conn.execute("DELETE FROM events WHERE id = ?1", [event]).unwrap();
        let offer_at = t0 + Duration::hours(1);
        assert_eq!(offer_available(&conn, offer_at).unwrap(), vec![ana.id]);

        let ana_now = get_entry(&conn, ana.id).unwrap();
        let mut claimed = (0, String::new());
        in_tx(&mut conn, |tx| {
            claimed = claim_entry(tx, &ana_now, offer_at + Duration::hours(1), false)?;
            Ok(())
        });
        let (booking_id, booking_token) = claimed;
        assert!(!booking_token.is_empty());
        let booking: (String, Id, String, String, String, String, i64) = conn
            .query_row(
                "SELECT status, room_id, title, email, start_date, start_time, duration_minutes FROM bookings WHERE id = ?1",
                [booking_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .unwrap();
        assert_eq!(
            booking,
            ("pending".into(), room, "Ana's event".into(), "ana@example.org".into(), "2030-03-05".into(), "19:00".into(), 120)
        );
        let ana_after = get_entry(&conn, ana.id).unwrap();
        assert_eq!((ana_after.status.as_str(), ana_after.booking_id), ("claimed", Some(booking_id)));

        // While Ana's booking waits for a decision, Ben is not offered the room.
        assert!(offer_available(&conn, offer_at + Duration::hours(2)).unwrap().is_empty());
        assert_eq!(status(&conn, ben.id), "waiting");
        // The office declines Ana's booking (the API does this through
        // `bookings::set_status`, which runs the same offer pass): Ben is next.
        conn.execute("UPDATE bookings SET status = 'declined' WHERE id = ?1", [booking_id]).unwrap();
        assert_eq!(offer_available(&conn, offer_at + Duration::hours(3)).unwrap(), vec![ben.id]);
    }

    #[test]
    fn an_offer_is_told_on_whatsapp_like_a_booking_decision() {
        let (mut conn, room) = setup();
        for (k, v) in [
            ("whatsapp_enabled", "1"),
            ("whatsapp_provider", "business"),
            ("whatsapp_business_phone_number_id", "123"),
            ("whatsapp_business_access_token", "token"),
            ("public_url", "https://rooms.example.org"),
        ] {
            db::set_setting(&conn, k, v).unwrap();
        }
        let event = occupy(&conn, room, "2030-03-05", "19:00", 120);
        let t0 = at(T0);
        let mut ana = waiter(room, "Ana", "ana@example.org", SLOT_START, SLOT_END);
        ana.phone = "+447700900123".into();
        ana.whatsapp_updates = true;
        let entry = add(&mut conn, &ana, t0).unwrap();
        conn.execute("DELETE FROM events WHERE id = ?1", [event]).unwrap();
        assert_eq!(offer_available(&conn, t0 + Duration::hours(1)).unwrap(), vec![entry.id]);
        let (to, body): (String, String) = conn
            .query_row("SELECT to_phone, body FROM whatsapp_outbox WHERE body LIKE '%/waitlist/%'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(to, "+447700900123");
        assert!(body.contains(&format!("https://rooms.example.org/waitlist/{}", entry.token)), "{body}");
        assert!(body.contains("claim"), "{body}");
    }
}
