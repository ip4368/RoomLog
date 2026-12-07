//! A waitlist for room bookings (docs/room-booking.md, "Waitlist").
//!
//! When a public booking request is for a single date (at most a day) and
//! the room is already taken then, it joins the waitlist instead of going to
//! the office (`bookings::public_create`), keeping everything they filled in.
//! Places are kept in the order people joined (first in, first out). When a booking is declined or
//! cancelled, the time it held is offered to the first waiter whose slot is
//! now free; so is time freed any other way, e.g. a church event deleted or
//! moved, one of its dates cancelled, or a request deleted ([`room_changed`]).
//! They have [`CLAIM_HOURS`] (or until their slot starts, if
//! sooner) to claim it. Claiming turns their request into an ordinary
//! pending booking, which the office approves like any other; saying no, leaving, or letting the
//! offer lapse passes the slot to the next waiter.
//!
//! | status   | meaning |
//! |----------|---------|
//! | waiting  | in the queue |
//! | offered  | the slot is free and held for them until `offer_expires_at` |
//! | claimed  | they took it: `booking_id` is their (pending, at first) booking |
//! | declined | they said no to an offer |
//! | expired  | the offer lapsed, or their date came while they waited |
//! | left     | they left the waitlist |
//! | removed  | staff took them off it |
//!
//! Only `waiting` and `offered` are active. Each person (by email, or phone if
//! they gave no email) can have one active place per room and time; a unique
//! index backs that up.
//!
//! A place that's only waiting holds nothing. An open offer, or a claimed one
//! whose booking is still pending, holds the time ([`holds`]): it counts as
//! taken for every booking check, so nobody can book over it before it's
//! answered, and it isn't offered to anyone else. If staff force something
//! into an offered slot anyway, the offer is withdrawn and the waiter goes
//! back to waiting in the same place.
//!
//! The functions here take `now` (the church's local time) so the rules can
//! be tested without a clock; the handlers pass [`api::now`].

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::{Path, Query};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use chrono::{Duration, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{self, ApiError, ApiResult, AppState, random_token};
use crate::auth::{Role, Staff};
use crate::clash::Busy;
use crate::db::{self, fmt_dt, parse_dt};
use crate::engine::{Id, Line, Want};
use crate::recurrence::Span;
use crate::tenancy::{Church, ChurchDb, Store};
use crate::{audit, bookings, limits, mydata, privacy, whatsapp};

/// How long someone has to claim a slot offered to them.
pub const CLAIM_HOURS: i64 = 24;
/// A place is for a single date: one stretch of at most a day.
const MAX_MINUTES: i64 = 24 * 60;
/// Statuses that hold a place in the queue.
const ACTIVE: &str = "('waiting', 'offered')";
/// Who a place belongs to, for duplicates: their email, or phone if they gave no email.
const PERSON: &str = "lower(CASE WHEN email <> '' THEN email ELSE phone END)";

// ------------------------------------------------------------------ model

#[derive(Serialize, Clone, Debug)]
pub struct Entry {
    pub id: Id,
    #[serde(skip)]
    pub token: String,
    pub status: String,
    pub room_id: Id,
    pub start_at: NaiveDateTime,
    pub end_at: NaiveDateTime,
    pub name: String,
    pub email: String,
    pub group_name: String,
    pub notes: String,
    /// What the booking would be called; empty means the group's (or person's) name.
    pub title: String,
    pub phone: String,
    pub whatsapp_updates: bool,
    /// The rest of the booking request, for the booking they get if they claim.
    pub attendees: Option<i64>,
    pub av_support: bool,
    pub public_title: bool,
    pub needs: Vec<Line>,
    pub offered_at: Option<NaiveDateTime>,
    pub offer_expires_at: Option<NaiveDateTime>,
    /// Staff who offered it out of turn ("promoted"); empty if it was their turn.
    pub offered_by: String,
    pub booking_id: Option<Id>,
    pub created_at: NaiveDateTime,
    pub updated_at: NaiveDateTime,
}

impl Entry {
    pub fn span(&self) -> Span {
        Span::new(self.start_at, self.end_at)
    }

    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "waiting" | "offered")
    }

    /// The name the booking gets if they claim it.
    pub fn booking_title(&self) -> String {
        [&self.title, &self.group_name, &self.name].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_default()
    }
}

const COLS: &str = "id, token, status, room_id, start_at, end_at, name, email, group_name, notes, title, phone,
    whatsapp_updates, offered_at, offer_expires_at, offered_by, booking_id, created_at, updated_at, attendees, av_support,
    public_title";

fn row_to_entry(r: &rusqlite::Row) -> rusqlite::Result<Entry> {
    let dt = |i: usize| -> rusqlite::Result<NaiveDateTime> { Ok(parse_dt(&r.get::<_, String>(i)?).unwrap_or_default()) };
    let opt = |i: usize| -> rusqlite::Result<Option<NaiveDateTime>> { Ok(r.get::<_, Option<String>>(i)?.and_then(|s| parse_dt(&s))) };
    Ok(Entry {
        id: r.get(0)?,
        token: r.get(1)?,
        status: r.get(2)?,
        room_id: r.get(3)?,
        start_at: dt(4)?,
        end_at: dt(5)?,
        name: r.get(6)?,
        email: r.get(7)?,
        group_name: r.get(8)?,
        notes: r.get(9)?,
        title: r.get(10)?,
        phone: r.get(11)?,
        whatsapp_updates: r.get(12)?,
        offered_at: opt(13)?,
        offer_expires_at: opt(14)?,
        offered_by: r.get(15)?,
        booking_id: r.get(16)?,
        created_at: dt(17)?,
        updated_at: dt(18)?,
        attendees: r.get(19)?,
        av_support: r.get(20)?,
        public_title: r.get(21)?,
        needs: vec![],
    })
}

/// Entries matching `where_sql`, first come first.
fn load(conn: &Connection, where_sql: &str, args: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<Vec<Entry>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM waitlist {where_sql} ORDER BY id"))?;
    let mut entries: Vec<Entry> = stmt.query_map(args, row_to_entry)?.collect::<Result<_, _>>()?;
    for e in &mut entries {
        e.needs = db::load_lines(conn, "waitlist_needs", "waitlist_id", e.id)?;
    }
    Ok(entries)
}

pub fn entry(conn: &Connection, id: Id) -> Result<Entry, ApiError> {
    load(conn, "WHERE id = ?1", &[&id])?.pop().ok_or_else(ApiError::not_found)
}

fn by_token(conn: &Connection, token: &str) -> Result<Entry, ApiError> {
    load(conn, "WHERE token = ?1", &[&token])?.pop().ok_or_else(ApiError::not_found)
}

/// What's in the room during `span` (approved bookings and church events).
fn occupied(conn: &Connection, room_id: Id, span: &Span) -> rusqlite::Result<Vec<db::OccurrenceView>> {
    Ok(db::room_occupancy(conn, room_id, span, None)?.into_iter().filter(|o| Span::new(o.start, o.end).overlaps(span)).collect())
}

/// Times in the room held for someone on the waitlist: an open offer, or a
/// claimed one whose booking is still waiting for a decision.
fn held(conn: &Connection, room_id: Id) -> rusqlite::Result<Vec<(Id, Span)>> {
    let mut stmt = conn.prepare(
        "SELECT w.id, w.start_at, w.end_at FROM waitlist w LEFT JOIN bookings b ON b.id = w.booking_id
         WHERE w.room_id = ?1 AND (w.status = 'offered' OR (w.status = 'claimed' AND b.status = 'pending'))",
    )?;
    let rows = stmt.query_map([room_id], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, s, e) = row?;
        if let (Some(s), Some(e)) = (parse_dt(&s), parse_dt(&e)) {
            out.push((id, Span::new(s, e)));
        }
    }
    Ok(out)
}

/// What the public and the clash checks are told a held time is.
pub const HELD_TITLE: &str = "Held for someone on the waitlist";

/// Times held for the waitlist overlapping `window`, as busy times for
/// booking clash checks, so nobody can book over an offer before it's
/// answered: an open offer that hasn't lapsed, or a claimed one whose booking
/// is still pending (other than `except_booking`, the booking being checked).
/// With no `room_id`, every room's: `(room_id, busy)`.
pub(crate) fn holds(
    conn: &Connection,
    room_id: Option<Id>,
    window: &Span,
    now: NaiveDateTime,
    except_booking: Option<Id>,
) -> rusqlite::Result<Vec<(Id, Busy)>> {
    let mut stmt = conn.prepare(
        "SELECT w.id, w.room_id, w.start_at, w.end_at FROM waitlist w LEFT JOIN bookings b ON b.id = w.booking_id
         WHERE (?1 IS NULL OR w.room_id = ?1) AND w.start_at < ?3 AND w.end_at > ?2
           AND ((w.status = 'offered' AND w.offer_expires_at > ?4)
                OR (w.status = 'claimed' AND b.status = 'pending' AND b.id IS NOT ?5))
         ORDER BY w.start_at, w.id",
    )?;
    let rows = stmt.query_map(params![room_id, fmt_dt(window.start), fmt_dt(window.end), fmt_dt(now), except_booking], |r| {
        Ok((r.get::<_, Id>(0)?, r.get::<_, Id>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, room, s, e) = row?;
        if let (Some(start), Some(end)) = (parse_dt(&s), parse_dt(&e)) {
            out.push((room, Busy { event_id: 0, title: HELD_TITLE.into(), start, end, waitlist_id: Some(id) }));
        }
    }
    Ok(out)
}

/// Place in the queue (1 = next, or holding an offer). Ahead of someone
/// waiting are those at overlapping times in the same room who joined
/// earlier, and anyone holding an offer for an overlapping time (staff may
/// have offered it out of turn). `None` once off the waitlist.
pub fn position(conn: &Connection, e: &Entry) -> rusqlite::Result<Option<usize>> {
    match e.status.as_str() {
        "offered" => return Ok(Some(1)),
        "waiting" => {}
        _ => return Ok(None),
    }
    let ahead = load(conn, &format!("WHERE room_id = ?1 AND status IN {ACTIVE} AND id <> ?2"), &[&e.room_id, &e.id])?
        .iter()
        .filter(|o| (o.id < e.id || o.status == "offered") && o.span().overlaps(&e.span()))
        .count();
    Ok(Some(ahead + 1))
}

// ------------------------------------------------------------------- join

/// A single-date booking request for a time that's taken, already checked by
/// `bookings` like any other: what they'd have sent, and get if they claim.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub room_id: Id,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub title: String,
    pub name: String,
    pub group: String,
    pub email: String,
    pub phone: String,
    pub attendees: Option<i64>,
    pub notes: String,
    pub needs: Vec<(Want, i64)>,
    pub av_support: bool,
    pub public_title: bool,
    pub whatsapp_updates: bool,
}

/// A request goes on the waitlist rather than to the office when it's for a
/// single date of at most a day.
pub(crate) fn fits(start: NaiveDateTime, end: NaiveDateTime, repeats: bool) -> bool {
    !repeats && end > start && (end - start).num_minutes() <= MAX_MINUTES
}

pub struct Joined {
    #[cfg_attr(not(test), allow(dead_code))]
    pub id: Id,
    pub token: String,
    pub position: usize,
}

/// Puts someone on the waitlist for a room at a time that's already taken.
pub(crate) fn join(conn: &mut Connection, r: &Request, now: NaiveDateTime) -> Result<Joined, ApiError> {
    let (start, end) = (r.start, r.end);
    if !fits(start, end, false) {
        return Err(ApiError::bad("The waitlist is for a single date: at most 24 hours"));
    }
    if start <= now {
        return Err(ApiError::bad("Please choose a time in the future"));
    }
    if r.name.trim().is_empty() || (r.email.trim().is_empty() && r.phone.trim().is_empty()) {
        return Err(ApiError::bad("Please give your name, and an email or phone number so we can reach you"));
    }
    let span = Span::new(start, end);
    if occupied(conn, r.room_id, &span)?.is_empty() && holds(conn, Some(r.room_id), &span, now, None)?.is_empty() {
        return Err(ApiError::conflict(
            "The room is free at that time, so there's no need to wait: send a booking request instead",
            Some(json!({ "free": true })),
        ));
    }
    let (start_s, end_s) = (fmt_dt(start), fmt_dt(end));
    let duplicate = || ApiError::conflict("You're already on the waitlist for this room at this time", Some(json!({ "duplicate": true })));
    let who = if r.email.trim().is_empty() { r.phone.trim() } else { r.email.trim() };
    let exists: bool = conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM waitlist WHERE room_id = ?1 AND start_at = ?2 AND end_at = ?3
                              AND {PERSON} = lower(?4) AND status IN {ACTIVE})"
        ),
        params![r.room_id, start_s, end_s, who],
        |row| row.get(0),
    )?;
    if exists {
        return Err(duplicate());
    }
    let token = random_token(32);
    let ts = fmt_dt(now);
    let tx = conn.transaction()?;
    let inserted = tx.execute(
        "INSERT INTO waitlist(token, status, room_id, start_at, end_at, name, email, group_name, notes, title, phone,
                              whatsapp_updates, attendees, av_support, public_title, created_at, updated_at)
         VALUES (?1, 'waiting', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)",
        params![
            token,
            r.room_id,
            start_s,
            end_s,
            r.name.trim(),
            r.email.trim(),
            r.group,
            r.notes,
            r.title,
            r.phone.trim(),
            r.whatsapp_updates && !r.phone.trim().is_empty(),
            r.attendees,
            r.av_support,
            r.public_title,
            ts
        ],
    );
    match inserted {
        Ok(_) => {}
        // The unique index: someone else's request with the same details got in first.
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => return Err(duplicate()),
        Err(e) => return Err(e.into()),
    }
    let id = tx.last_insert_rowid();
    db::save_lines(&tx, "waitlist_needs", "waitlist_id", id, &r.needs)?;
    tx.commit()?;
    let position = position(conn, &entry(conn, id)?)?.unwrap_or(1);
    Ok(Joined { id, token, position })
}

// ----------------------------------------------------------------- offers

/// Offers an entry its slot until `CLAIM_HOURS` from now, or its start if sooner.
fn make_offer(conn: &Connection, e: &Entry, now: NaiveDateTime, by: &str) -> Result<(), ApiError> {
    let expires = (now + Duration::hours(CLAIM_HOURS)).min(e.start_at);
    conn.execute(
        "UPDATE waitlist SET status = 'offered', offered_at = ?1, offer_expires_at = ?2, offered_by = ?3, updated_at = ?1
         WHERE id = ?4",
        params![fmt_dt(now), fmt_dt(expires), by, e.id],
    )?;
    whatsapp::waitlist_update(conn, e.id)?;
    Ok(())
}

/// Some time in `room_id` has been freed (a booking declined or cancelled, an
/// offer turned down or lapsed): offers it to the waiters it can help, first
/// come first. A waiter is skipped if their slot isn't wholly free yet, or
/// overlaps a slot held for someone else; a later waiter whose slot is free
/// can still be offered theirs. Returns the entries offered.
pub(crate) fn offer_freed(conn: &Connection, room_id: Id, freed: &[Span], now: NaiveDateTime) -> Result<Vec<Id>, ApiError> {
    let freed: Vec<&Span> = freed.iter().filter(|s| s.end > now).collect();
    if freed.is_empty() {
        return Ok(vec![]);
    }
    let waiting = load(conn, "WHERE room_id = ?1 AND status = 'waiting'", &[&room_id])?;
    if waiting.is_empty() {
        return Ok(vec![]);
    }
    let mut held: Vec<Span> = held(conn, room_id)?.into_iter().map(|(_, s)| s).collect();
    let mut offered = Vec::new();
    for e in waiting {
        let span = e.span();
        if e.start_at <= now || !freed.iter().any(|f| f.overlaps(&span)) || held.iter().any(|h| h.overlaps(&span)) {
            continue;
        }
        if !occupied(conn, room_id, &span)?.is_empty() {
            continue;
        }
        make_offer(conn, &e, now, "")?;
        held.push(span);
        offered.push(e.id);
    }
    Ok(offered)
}

/// Open offers whose slot has been taken since they were made (staff forced
/// a booking over the hold, or a church event was added or moved into it) go
/// back to waiting, in the same place, and are told so. With no `room_id`,
/// every room's.
fn requeue_taken(conn: &Connection, room_id: Option<Id>, now: NaiveDateTime) -> Result<(), ApiError> {
    let offered = match room_id {
        Some(room) => load(conn, "WHERE room_id = ?1 AND status = 'offered'", &[&room])?,
        None => load(conn, "WHERE status = 'offered'", &[])?,
    };
    for e in offered {
        if occupied(conn, e.room_id, &e.span())?.is_empty() {
            continue;
        }
        conn.execute(
            "UPDATE waitlist SET status = 'waiting', offered_at = NULL, offer_expires_at = NULL, offered_by = '', updated_at = ?1
             WHERE id = ?2",
            params![fmt_dt(now), e.id],
        )?;
        whatsapp::waitlist_update(conn, e.id)?;
    }
    Ok(())
}

/// Something in `room_id` changed other than through a booking decision: a
/// church event was added, moved, deleted, or had a date cancelled or
/// restored; a booking was approved or deleted. Offers whose slot is now
/// taken go back to waiting, and any waiter whose slot is now wholly free is
/// offered it, first come first.
pub(crate) fn room_changed(conn: &Connection, room_id: Id, now: NaiveDateTime) -> Result<(), ApiError> {
    requeue_taken(conn, Some(room_id), now)?;
    let spans: Vec<Span> = load(conn, "WHERE room_id = ?1 AND status = 'waiting'", &[&room_id])?.iter().map(Entry::span).collect();
    offer_freed(conn, room_id, &spans, now)?;
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Offers that lapsed unclaimed.
    pub lapsed: usize,
    /// Places whose date came while they waited.
    pub passed: usize,
    /// New offers made to the next in line.
    pub offered: usize,
}

/// Ends offers nobody claimed in time (offering the slot to the next waiter)
/// and places whose date has come. An offer whose slot has been taken since
/// goes back to waiting instead. Writes nothing when nothing is due, so a
/// quiet church isn't copied to the replicas.
pub fn sweep(conn: &mut Connection, now: NaiveDateTime) -> Result<Swept, ApiError> {
    let n = fmt_dt(now);
    let due: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM waitlist WHERE (status = 'offered' AND offer_expires_at <= ?1)
                                                  OR (status = 'waiting' AND start_at <= ?1))",
        [&n],
        |r| r.get(0),
    )?;
    if !due {
        return Ok(Swept::default());
    }
    let tx = conn.transaction()?;
    // An offer whose slot was taken in the meantime wasn't theirs to lose:
    // they go back to waiting rather than lapsing (`room_changed` usually
    // got there first).
    requeue_taken(&tx, None, now)?;
    let lapsed = load(&tx, "WHERE status = 'offered' AND offer_expires_at <= ?1", &[&n])?;
    for e in &lapsed {
        tx.execute("UPDATE waitlist SET status = 'expired', updated_at = ?1 WHERE id = ?2", params![n, e.id])?;
        whatsapp::waitlist_update(&tx, e.id)?;
    }
    // Nothing left to offer them; they don't need telling.
    let passed = tx.execute("UPDATE waitlist SET status = 'expired', updated_at = ?1 WHERE status = 'waiting' AND start_at <= ?1", [&n])?;
    // Only now, so the lapsed offers no longer hold anything.
    let mut offered = 0;
    for e in &lapsed {
        offered += offer_freed(&tx, e.room_id, &[e.span()], now)?.len();
    }
    tx.commit()?;
    Ok(Swept { lapsed: lapsed.len(), passed, offered })
}

/// Whether the church has offers waiting to lapse, for the background pass.
fn has_open_offers(conn: &Connection) -> bool {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM waitlist WHERE status = 'offered')", [], |r| r.get(0)).unwrap_or(true)
}

/// They take the slot: a pending booking is made for them, for the office to
/// approve as usual. If the room was booked again since the offer, the offer
/// is withdrawn and they keep their place.
pub fn claim(conn: &mut Connection, token: &str, now: NaiveDateTime) -> Result<(Id, String), ApiError> {
    sweep(conn, now)?;
    let e = by_token(conn, token)?;
    if e.status != "offered" {
        return Err(ApiError::conflict(
            match e.status.as_str() {
                "expired" if e.offered_at.is_some() => "Sorry, the time to claim this has passed, so it was offered to the next person",
                "claimed" => "You've already claimed this",
                _ => "There's nothing to claim at the moment",
            },
            None,
        ));
    }
    let tx = conn.transaction()?;
    if !occupied(&tx, e.room_id, &e.span())?.is_empty() {
        tx.execute(
            "UPDATE waitlist SET status = 'waiting', offered_at = NULL, offer_expires_at = NULL, offered_by = '', updated_at = ?1
             WHERE id = ?2",
            params![fmt_dt(now), e.id],
        )?;
        tx.commit()?;
        return Err(ApiError::conflict(
            "Sorry, the room has been booked again in the meantime. You're still on the waitlist, in the same place.",
            Some(json!({ "taken": true })),
        ));
    }
    let (booking_id, booking_token) = bookings::create_from_waitlist(&tx, &e)?;
    tx.execute(
        "UPDATE waitlist SET status = 'claimed', booking_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![booking_id, fmt_dt(now), e.id],
    )?;
    tx.commit()?;
    Ok((booking_id, booking_token))
}

/// Ends someone's place: they declined the offer, left, or staff removed
/// them. If they held an offer, the slot goes to the next waiter.
fn end(conn: &mut Connection, e: &Entry, status: &str, now: NaiveDateTime) -> Result<(), ApiError> {
    let tx = conn.transaction()?;
    tx.execute("UPDATE waitlist SET status = ?1, updated_at = ?2 WHERE id = ?3", params![status, fmt_dt(now), e.id])?;
    if status == "removed" {
        whatsapp::waitlist_update(&tx, e.id)?;
    }
    if e.status == "offered" {
        offer_freed(&tx, e.room_id, &[e.span()], now)?;
    }
    tx.commit()?;
    Ok(())
}

/// They say no to the slot offered to them.
pub fn decline_offer(conn: &mut Connection, token: &str, now: NaiveDateTime) -> Result<(), ApiError> {
    sweep(conn, now)?;
    let e = by_token(conn, token)?;
    if e.status != "offered" {
        return Err(ApiError::conflict("There's no offer to turn down at the moment", None));
    }
    end(conn, &e, "declined", now)
}

/// They leave the waitlist (giving up an offer, if they have one).
pub fn leave(conn: &mut Connection, token: &str, now: NaiveDateTime) -> Result<(), ApiError> {
    sweep(conn, now)?;
    let e = by_token(conn, token)?;
    if !e.active() {
        return Err(ApiError::conflict("You're not on the waitlist any more", None));
    }
    end(conn, &e, "left", now)
}

/// Staff take someone off the waitlist.
pub fn remove(conn: &mut Connection, id: Id, now: NaiveDateTime) -> Result<(), ApiError> {
    sweep(conn, now)?;
    let e = entry(conn, id)?;
    if !e.active() {
        return Err(ApiError::conflict("They're not on the waitlist any more", None));
    }
    end(conn, &e, "removed", now)
}

/// Staff offer someone their slot now, out of turn. Their slot must be free,
/// and not held for anyone else (remove them first if need be).
pub fn promote(conn: &mut Connection, id: Id, now: NaiveDateTime, by: &str) -> Result<NaiveDateTime, ApiError> {
    sweep(conn, now)?;
    let e = entry(conn, id)?;
    if e.status != "waiting" {
        return Err(ApiError::conflict("Only someone who's waiting can be offered the slot", None));
    }
    let clashes = occupied(conn, e.room_id, &e.span())?;
    if !clashes.is_empty() {
        let with: Vec<Value> =
            clashes.iter().map(|o| json!({ "event_id": o.event_id, "title": o.title, "start": o.start, "end": o.end })).collect();
        return Err(ApiError::conflict("The room is still taken at that time", Some(json!({ "clashes": with }))));
    }
    if let Some((other, _)) = held(conn, e.room_id)?.into_iter().find(|(other, s)| *other != e.id && s.overlaps(&e.span())) {
        return Err(ApiError::conflict(
            format!("That time is being held for waitlist entry #{other}. Remove them first to offer it to someone else."),
            Some(json!({ "held_by": other })),
        ));
    }
    let tx = conn.transaction()?;
    make_offer(&tx, &e, now, by)?;
    tx.commit()?;
    Ok((now + Duration::hours(CLAIM_HOURS)).min(e.start_at))
}

/// Active places for the room overlapping any of `dates`: shown on a booking,
/// so staff know cancelling it will offer the time to someone.
pub fn waiting_for(conn: &Connection, room_id: Id, dates: &[Span]) -> rusqlite::Result<usize> {
    Ok(load(conn, &format!("WHERE room_id = ?1 AND status IN {ACTIVE}"), &[&room_id])?
        .iter()
        .filter(|e| dates.iter().any(|d| d.overlaps(&e.span())))
        .count())
}

// ---------------------------------------------------------------- privacy

/// Removes an entry completely (the organiser deleted their details, a data
/// request, or the retention clean-up), with messages that carry its link.
/// Journaled unless it's the clean-up, so a restore doesn't bring it back.
pub fn forget(conn: &Connection, id: Id, journal: bool) -> rusqlite::Result<()> {
    let Some((token, phone)) = conn
        .query_row("SELECT token, phone FROM waitlist WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .optional()?
    else {
        return Ok(());
    };
    if journal {
        privacy::note_erasure(conn, "delete-waitlist", id)?;
    }
    whatsapp::forget_window(conn, &phone);
    conn.execute("DELETE FROM whatsapp_outbox WHERE body LIKE '%/waitlist/' || ?1 || '%'", [&token])?;
    conn.execute("DELETE FROM waitlist WHERE id = ?1", [id])?;
    Ok(())
}

/// Erases an entry for a data request: if it held an open offer, the slot
/// goes to the next waiter.
pub fn erase(conn: &Connection, id: Id) -> Result<(), ApiError> {
    let e = entry(conn, id)?;
    forget(conn, id, true)?;
    if e.status == "offered" {
        offer_freed(conn, e.room_id, &[e.span()], api::now(conn))?;
    }
    Ok(())
}

/// Entries whose date ended before `cutoff` (the retention clean-up).
pub fn due_for_removal(conn: &Connection, cutoff: &str) -> rusqlite::Result<Vec<Id>> {
    let mut stmt = conn.prepare("SELECT id FROM waitlist WHERE end_at < ?1")?;
    stmt.query_map([cutoff], |r| r.get(0))?.collect()
}

// ------------------------------------------------------- background pass

/// Churches that had offers open after a pass, by key: visited every pass
/// even when their database has since been closed.
static OFFERING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// One church's pass: lapse offers that are due and remember whether any are
/// still open. Errors are logged.
pub fn background_pass(key: &str, conn: &mut Connection) {
    if let Err(e) = sweep(conn, api::now(conn)) {
        tracing::error!(church = key, "waitlist: {e:?}");
    }
    let mut offering = OFFERING.lock().unwrap_or_else(|e| e.into_inner());
    if has_open_offers(conn) {
        offering.insert(key.to_string());
    } else {
        offering.remove(key);
    }
}

/// Every minute: churches whose databases are open (any new offer was made by
/// a request, which opened its church) and churches known to have offers
/// open. The daily clean-up (`maintenance::if_due`) covers the rest, e.g.
/// after a restart.
pub fn start(store: Arc<Store>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            let store = store.clone();
            let done = tokio::task::spawn_blocking(move || {
                let mut churches: Vec<Arc<ChurchDb>> = store.open_churches();
                let known: Vec<String> = {
                    let offering = OFFERING.lock().unwrap_or_else(|e| e.into_inner());
                    offering.iter().filter(|k| !churches.iter().any(|db| db.key_str() == k.as_str())).cloned().collect()
                };
                churches.extend(store.churches_by_key(&known));
                for db in churches {
                    background_pass(db.key_str(), &mut db.conn());
                }
            })
            .await;
            if let Err(e) = done {
                tracing::error!("waitlist pass failed: {e}");
            }
        }
    });
}

// ------------------------------------------------------------ public API

/// What a WhatsApp message about an entry says.
pub(crate) struct Brief {
    pub token: String,
    pub status: String,
    pub room: String,
    /// "Sat 14 Dec 2026, 10:00–12:00".
    pub when: String,
    pub offered: bool,
    pub offer_expires_at: Option<NaiveDateTime>,
    pub phone: String,
    pub whatsapp_updates: bool,
}

pub(crate) fn brief(conn: &Connection, id: Id) -> Result<Brief, ApiError> {
    let e = entry(conn, id)?;
    let room = conn.query_row("SELECT name FROM rooms WHERE id = ?1", [e.room_id], |r| r.get(0)).optional()?.unwrap_or_default();
    Ok(Brief {
        when: whatsapp::describe_span(e.start_at, e.end_at),
        token: e.token,
        status: e.status,
        room,
        offered: e.offered_at.is_some(),
        offer_expires_at: e.offer_expires_at,
        phone: e.phone,
        whatsapp_updates: e.whatsapp_updates,
    })
}

async fn public_status(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    let now = api::now(&conn);
    sweep(&mut conn, now)?;
    let e = by_token(&conn, &token)?;
    let room: String = conn.query_row("SELECT name FROM rooms WHERE id = ?1", [e.room_id], |r| r.get(0)).optional()?.unwrap_or_default();
    // Once claimed, their booking's own page takes over.
    let booking: Option<(String, String)> = match e.booking_id {
        Some(b) => conn
            .query_row("SELECT token, status FROM bookings WHERE id = ?1 AND anonymised_at IS NULL", [b], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?,
        None => None,
    };
    Ok(Json(json!({
        "church_name": db::get_settings(&conn)?.church_name,
        "status": e.status,
        "room": room,
        "start_at": e.start_at,
        "end_at": e.end_at,
        "title": e.title,
        "notes": e.notes,
        "attendees": e.attendees,
        "needs": e.needs,
        "av_support": e.av_support,
        "public_title": e.public_title,
        "position": position(&conn, &e)?,
        "offered_at": e.offered_at,
        "offer_expires_at": e.offer_expires_at,
        "claim_hours": CLAIM_HOURS,
        "booking_token": booking.as_ref().map(|b| &b.0),
        "booking_status": booking.as_ref().map(|b| &b.1),
        // The same shape as a booking's, for the "Your details" card.
        "organiser_name": e.name,
        "organisation": e.group_name,
        "email": e.email,
        "phone": e.phone,
        "rights": { "paused": false, "delete": "now" },
    })))
}

async fn public_claim(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    let now = api::now(&conn);
    let (_, booking_token) = claim(&mut conn, &token, now)?;
    Ok(Json(json!({ "ok": true, "booking_token": booking_token })))
}

async fn public_decline(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    let now = api::now(&conn);
    decline_offer(&mut conn, &token, now)?;
    Ok(Json(json!({ "ok": true })))
}

async fn public_leave(church: Church, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    let now = api::now(&conn);
    leave(&mut conn, &token, now)?;
    Ok(Json(json!({ "ok": true })))
}

/// "Correct my details". An email or phone stays required, as on a booking.
async fn public_contact(
    church: Church,
    Extension(client): Extension<limits::Client>,
    Path(token): Path<String>,
    Json(b): Json<privacy::ContactIn>,
) -> ApiResult<Value> {
    let conn = church.conn();
    let e = by_token(&conn, &token)?;
    let c = privacy::clean_contact(&b)?;
    if c.email.is_empty() && c.phone.is_empty() {
        return Err(ApiError::bad("Please give an email or phone number so we can reach you"));
    }
    let updated = conn.execute(
        "UPDATE waitlist SET name = ?1, group_name = ?2, email = ?3, phone = ?4,
             whatsapp_updates = whatsapp_updates AND ?4 <> '', updated_at = ?5 WHERE id = ?6",
        params![c.name, c.organisation, c.email, c.phone, fmt_dt(api::now(&conn)), e.id],
    );
    if let Err(rusqlite::Error::SqliteFailure(err, _)) = &updated
        && err.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return Err(ApiError::conflict("Someone with that email (or phone) is already on the waitlist for this room at this time", None));
    }
    updated?;
    audit::record(&conn, &audit::Actor::organiser(&client.0), "contact details corrected", &format!("waitlist {}", e.id), "");
    Ok(Json(json!({ "ok": true })))
}

/// "Delete my details": leaves the waitlist if still on it, then removes the
/// entry entirely. Nothing about a place on the waitlist needs keeping.
async fn public_delete(church: Church, Extension(client): Extension<limits::Client>, Path(token): Path<String>) -> ApiResult<Value> {
    let mut conn = church.conn();
    let now = api::now(&conn);
    let e = by_token(&conn, &token)?;
    if e.active() {
        end(&mut conn, &e, "left", now)?;
    }
    let tx = conn.transaction()?;
    forget(&tx, e.id, true)?;
    audit::record(&tx, &audit::Actor::organiser(&client.0), "details deleted", &format!("waitlist {}", e.id), "");
    tx.commit()?;
    Ok(Json(json!({ "ok": true })))
}

/// "Download my details".
async fn public_data(church: Church, Path(token): Path<String>) -> Result<Response, ApiError> {
    let conn = church.conn();
    let e = by_token(&conn, &token)?;
    let room: String = conn.query_row("SELECT name FROM rooms WHERE id = ?1", [e.room_id], |r| r.get(0)).optional()?.unwrap_or_default();
    let refs = api::load_refs(&conn)?;
    let entry = json!({
        "reference": format!("Waitlist entry #{}", e.id),
        "status": e.status,
        "joined_at": e.created_at,
        "last_changed_at": e.updated_at,
        "your_name": e.name,
        "group": e.group_name,
        "email": e.email,
        "phone": e.phone,
        "event_name": e.title,
        "room": room,
        "starts_at": e.start_at,
        "ends_at": e.end_at,
        "your_notes": e.notes,
        "expected_people": e.attendees,
        "equipment_asked_for": e.needs.iter().map(|n| json!({ "name": refs.want_name(n.want), "quantity": n.quantity })).collect::<Vec<_>>(),
        "av_team_help": e.av_support,
        "event_name_shown_publicly": e.public_title,
        "offered_at": e.offered_at,
        "offer_expires_at": e.offer_expires_at,
        "whatsapp_updates": e.whatsapp_updates,
    });
    let messages = mydata::messages_with_link(&conn, &format!("/waitlist/{}", e.token))?;
    let church_name = db::get_settings(&conn)?.church_name;
    mydata::file(
        &conn,
        &format!("waitlist-{}", e.id),
        mydata::About {
            what: "your place on a room's waitlist",
            why: "To offer you the room if it becomes free at the time you asked for, and to get in touch with you about it.",
            who_sees_it: format!("Staff at {church_name} who handle room bookings."),
            source: "You gave these details in your booking request, which joined the waitlist because the room was taken. The status is from RoomLog and the church office.",
            kept: mydata::organiser_retention(&conn)?,
        },
        json!({ "waitlist_entry": entry, "whatsapp_messages": messages }),
    )
}

// ------------------------------------------------------------- staff API

#[derive(Deserialize)]
struct ListQuery {
    room_id: Option<Id>,
    /// "all" includes those no longer waiting; otherwise only active places.
    status: Option<String>,
}

#[derive(Serialize)]
struct StaffEntry {
    #[serde(flatten)]
    entry: Entry,
    position: Option<usize>,
    /// The equipment asked for, named: "2 × Microphone".
    equipment: Vec<String>,
}

async fn list(staff: Staff, church: Church, Query(q): Query<ListQuery>) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let mut conn = church.conn();
    let now = api::now(&conn);
    sweep(&mut conn, now)?;
    let all = q.status.as_deref() == Some("all");
    let mut where_sql = if all { "WHERE 1".to_string() } else { format!("WHERE status IN {ACTIVE}") };
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![];
    if let Some(r) = &q.room_id {
        where_sql.push_str(" AND room_id = ?1");
        args.push(r);
    }
    let entries = load(&conn, &where_sql, &args)?;
    let refs = api::load_refs(&conn)?;
    let rows: Vec<StaffEntry> = entries
        .into_iter()
        .map(|e| {
            let equipment = e.needs.iter().map(|n| format!("{} × {}", n.quantity, refs.want_name(n.want))).collect();
            Ok(StaffEntry { position: position(&conn, &e)?, equipment, entry: e })
        })
        .collect::<rusqlite::Result<_>>()?;
    Ok(Json(json!({ "entries": rows, "claim_hours": CLAIM_HOURS })))
}

async fn staff_remove(staff: Staff, church: Church, Extension(client): Extension<limits::Client>, Path(id): Path<Id>) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let mut conn = church.conn();
    let now = api::now(&conn);
    remove(&mut conn, id, now)?;
    audit::record(&conn, &audit::Actor::staff(&staff, &client.0), "waitlist entry removed", &format!("waitlist {id}"), "");
    Ok(Json(json!({ "ok": true })))
}

async fn staff_promote(staff: Staff, church: Church, Path(id): Path<Id>) -> ApiResult<Value> {
    staff.require(Role::Bookings)?;
    let mut conn = church.conn();
    let now = api::now(&conn);
    let expires = promote(&mut conn, id, now, &staff.display_name)?;
    Ok(Json(json!({ "ok": true, "offer_expires_at": expires })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/waitlist", get(list))
        .route("/api/waitlist/{id}", delete(staff_remove))
        .route("/api/waitlist/{id}/promote", post(staff_promote))
        .route("/api/public/waitlist/{token}", get(public_status))
        .route("/api/public/waitlist/{token}/claim", post(public_claim))
        .route("/api/public/waitlist/{token}/decline", post(public_decline))
        .route("/api/public/waitlist/{token}/leave", post(public_leave))
        .route("/api/public/waitlist/{token}/contact", put(public_contact))
        .route("/api/public/waitlist/{token}/delete", post(public_delete))
        .route("/api/public/waitlist/{token}/data", get(public_data))
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn t(day: u32, hm: &str) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2030, 6, day).unwrap().and_time(chrono::NaiveTime::parse_from_str(hm, "%H:%M").unwrap())
    }

    /// A church with one bookable room (id 1) holding an approved booking
    /// (id 1, event 1) on 2030-06-10 10:00–14:00.
    fn setup() -> Connection {
        let conn = db::open(":memory:").unwrap();
        conn.execute_batch(
            "INSERT INTO rooms(id, name) VALUES (1, 'Hall'), (2, 'Store');
             UPDATE rooms SET bookable = 0 WHERE id = 2;
             INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
                 VALUES (1, 'Wedding', 1, '2030-06-10', '10:00', 240, 'none');
             INSERT INTO bookings(id, token, status, room_id, title, organiser_name, email, start_date, start_time,
                                  duration_minutes, recurrence, event_id, created_at, updated_at)
                 VALUES (1, 'b1', 'approved', 1, 'Wedding', 'Wendy', 'w@example.org', '2030-06-10', '10:00', 240,
                         'none', 1, '2030-01-01T00:00:00', '2030-01-01T00:00:00');",
        )
        .unwrap();
        conn
    }

    /// A request for the Hall on 2030-06-10, as `bookings` passes it on.
    fn input(name: &str, email: &str, start: &str, end: &str) -> Request {
        let at = |hm: &str| t(10, hm);
        Request {
            room_id: 1,
            start: at(start),
            end: at(end),
            title: format!("{name}'s party"),
            name: name.into(),
            group: format!("{name}'s group"),
            email: email.into(),
            phone: String::new(),
            attendees: Some(30),
            notes: "Please".into(),
            needs: vec![],
            av_support: true,
            public_title: false,
            whatsapp_updates: false,
        }
    }

    fn status(conn: &Connection, id: Id) -> String {
        entry(conn, id).unwrap().status
    }

    /// The approved booking is cancelled: the room is free again.
    fn free_the_room(conn: &Connection, now: NaiveDateTime) -> Vec<Id> {
        conn.execute_batch("DELETE FROM events WHERE id = 1; UPDATE bookings SET status = 'cancelled', event_id = NULL WHERE id = 1;")
            .unwrap();
        offer_freed(conn, 1, &[Span::new(t(10, "10:00"), t(10, "14:00"))], now).unwrap()
    }

    fn err_status(e: ApiError) -> u16 {
        axum::response::IntoResponse::into_response(e).status().as_u16()
    }

    #[test]
    fn only_taken_future_single_dates_can_be_waited_for() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let free = join(&mut conn, &input("Ann", "ann@example.org", "15:00", "16:00"), now).err().unwrap();
        assert_eq!(err_status(free), 409, "free time: book it instead");
        let mut long = input("Ann", "ann@example.org", "10:00", "12:00");
        long.end = t(11, "12:00");
        assert_eq!(err_status(join(&mut conn, &long, now).err().unwrap()), 400, "more than one date");
        assert!(!fits(long.start, long.end, false) && !fits(t(10, "10:00"), t(10, "12:00"), true));
        assert!(fits(t(10, "10:00"), t(11, "10:00"), false), "a whole day is a single date");
        assert_eq!(err_status(join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), t(10, "11:00")).err().unwrap()), 400);
        assert_eq!(err_status(join(&mut conn, &input("", "ann@example.org", "10:00", "12:00"), now).err().unwrap()), 400);
        assert_eq!(err_status(join(&mut conn, &input("Ann", "", "10:00", "12:00"), now).err().unwrap()), 400, "no way to reach them");
        let mut r = input("Ann", "ann@example.org", "10:00", "12:00");
        r.needs = vec![(Want::Model(7), 2)];
        conn.execute_batch("INSERT INTO equipment_types(id, name) VALUES (7, 'Microphone');").unwrap();
        let j = join(&mut conn, &r, now).unwrap();
        assert_eq!(j.position, 1);
        // The whole request is kept, for the booking they'd get.
        let e = entry(&conn, j.id).unwrap();
        assert_eq!((e.status.as_str(), e.group_name.as_str(), e.notes.as_str()), ("waiting", "Ann's group", "Please"));
        assert_eq!((e.title.as_str(), e.attendees, e.av_support, e.public_title), ("Ann's party", Some(30), true, false));
        assert_eq!(e.needs, vec![Line { want: Want::Model(7), quantity: 2 }]);
    }

    #[test]
    fn duplicates_for_the_same_slot_are_refused() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let first = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        // Same person, same room and time, however the email is written.
        for email in ["ann@example.org", "  ANN@Example.org "] {
            let e = join(&mut conn, &input("Ann B", email, "10:00", "12:00"), now).err().unwrap();
            assert_eq!(err_status(e), 409, "{email}");
        }
        // A different time, or a different person, is fine.
        join(&mut conn, &input("Ann", "ann@example.org", "11:00", "13:00"), now).unwrap();
        join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        // Without an email, they're told apart by phone.
        let by_phone = |name: &str, phone: &str| Request { phone: phone.into(), ..input(name, "", "10:00", "12:00") };
        join(&mut conn, &by_phone("Cat", "07700 900001"), now).unwrap();
        join(&mut conn, &by_phone("Dan", "07700 900002"), now).unwrap();
        assert_eq!(err_status(join(&mut conn, &by_phone("Cat", "07700 900001"), now).err().unwrap()), 409);
        // The database refuses it too, should two requests race past the check.
        let raced = conn.execute(
            "INSERT INTO waitlist(token, status, room_id, start_at, end_at, name, email, created_at, updated_at)
             VALUES ('x', 'waiting', 1, '2030-06-10T10:00:00', '2030-06-10T12:00:00', 'Ann', 'Ann@example.org', '', '')",
            [],
        );
        assert!(raced.is_err());
        // Once off the waitlist, they can join again.
        leave(&mut conn, &first.token, now).unwrap();
        join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
    }

    #[test]
    fn the_freed_slot_goes_to_waiters_first_come_first_served() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        let cat = join(&mut conn, &input("Cat", "cat@example.org", "11:00", "12:00"), now).unwrap();
        // Dee wants a time the freed booking didn't cover.
        conn.execute_batch(
            "INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
             VALUES (2, 'Choir', 1, '2030-06-10', '18:00', 60, 'none');",
        )
        .unwrap();
        let dee = join(&mut conn, &input("Dee", "dee@example.org", "18:00", "19:00"), now).unwrap();
        // Eve wants 13:00–15:00, but 14:00–15:00 stays taken.
        conn.execute_batch(
            "INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
             VALUES (3, 'Lunch', 1, '2030-06-10', '14:00', 60, 'none');",
        )
        .unwrap();
        let eve = join(&mut conn, &input("Eve", "eve@example.org", "13:00", "15:00"), now).unwrap();
        assert_eq!([ann.position, bob.position, cat.position, dee.position, eve.position], [1, 2, 3, 1, 1]);

        // Only the first in line for an overlapping time is offered it.
        let offered = free_the_room(&conn, now);
        assert_eq!(offered, vec![ann.id]);
        assert_eq!(status(&conn, bob.id), "waiting", "Bob's time overlaps Ann's offer");
        assert_eq!(status(&conn, cat.id), "waiting");
        assert_eq!(status(&conn, dee.id), "waiting", "not freed");
        assert_eq!(status(&conn, eve.id), "waiting", "only partly free");
        let e = entry(&conn, ann.id).unwrap();
        assert_eq!(e.offer_expires_at, Some(now + Duration::hours(CLAIM_HOURS)));

        // Ann says no: next is Bob.
        decline_offer(&mut conn, &ann.token, now).unwrap();
        assert_eq!(status(&conn, ann.id), "declined");
        assert_eq!(status(&conn, bob.id), "offered");
        assert_eq!(position(&conn, &entry(&conn, cat.id).unwrap()).unwrap(), Some(2), "Bob's still ahead");

        // Bob claims it: a pending booking for normal approval. Cat must wait
        // for the office's decision on it.
        let (booking, _) = claim(&mut conn, &bob.token, now).unwrap();
        let (st, title, organisation, room): (String, String, String, Id) = conn
            .query_row("SELECT status, title, organisation, room_id FROM bookings WHERE id = ?1", [booking], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!((st.as_str(), title.as_str(), organisation.as_str(), room), ("pending", "Bob's party", "Bob's group", 1));
        assert_eq!(status(&conn, bob.id), "claimed");
        assert!(offer_freed(&conn, 1, &[Span::new(t(10, "10:00"), t(10, "14:00"))], now).unwrap().is_empty());
        assert_eq!(status(&conn, cat.id), "waiting");
    }

    #[test]
    fn unclaimed_offers_expire_and_pass_to_the_next_waiter() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        free_the_room(&conn, now);
        assert_eq!(status(&conn, ann.id), "offered");

        // Within the 24 hours nothing happens, and nothing is written.
        let changes = conn.total_changes();
        assert_eq!(sweep(&mut conn, now + Duration::hours(23)).unwrap(), Swept::default());
        assert_eq!(conn.total_changes(), changes);

        // After them, Ann's offer lapses and Bob gets 24 hours from then.
        let later = now + Duration::hours(CLAIM_HOURS) + Duration::minutes(1);
        assert_eq!(sweep(&mut conn, later).unwrap(), Swept { lapsed: 1, passed: 0, offered: 1 });
        assert_eq!(status(&conn, ann.id), "expired");
        let b = entry(&conn, bob.id).unwrap();
        assert_eq!((b.status.as_str(), b.offer_expires_at), ("offered", Some(later + Duration::hours(CLAIM_HOURS))));
        // Ann can't claim it any more.
        assert_eq!(err_status(claim(&mut conn, &ann.token, later).err().unwrap()), 409);
    }

    #[test]
    fn offers_close_to_the_date_end_when_it_starts_and_past_places_expire() {
        let mut conn = setup();
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), t(1, "09:00")).unwrap();
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), t(1, "09:00")).unwrap();
        // Freed the evening before: Ann has until it starts, not 24 hours.
        let eve = t(9, "20:00");
        free_the_room(&conn, eve);
        assert_eq!(entry(&conn, ann.id).unwrap().offer_expires_at, Some(t(10, "10:00")));
        // Then the time comes: Ann's offer lapses, and there's nothing left to give Bob.
        assert_eq!(sweep(&mut conn, t(10, "10:00")).unwrap(), Swept { lapsed: 1, passed: 1, offered: 0 });
        assert_eq!(status(&conn, ann.id), "expired");
        assert_eq!(status(&conn, bob.id), "expired");
    }

    #[test]
    fn claims_recheck_the_room_and_staff_can_promote_or_remove() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        // Staff can't offer a slot that's still taken.
        assert_eq!(err_status(promote(&mut conn, bob.id, now, "Olive").err().unwrap()), 409);
        free_the_room(&conn, now);

        // The room is booked again before Ann claims: she keeps her place.
        conn.execute_batch(
            "INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
             VALUES (5, 'Funeral', 1, '2030-06-10', '11:00', 60, 'none');",
        )
        .unwrap();
        assert_eq!(err_status(claim(&mut conn, &ann.token, now).err().unwrap()), 409);
        let a = entry(&conn, ann.id).unwrap();
        assert_eq!((a.status.as_str(), a.offer_expires_at), ("waiting", None));
        assert_eq!(position(&conn, &a).unwrap(), Some(1));
        conn.execute("DELETE FROM events WHERE id = 5", []).unwrap();

        // Staff promote Bob out of turn.
        let expires = promote(&mut conn, bob.id, now, "Olive").unwrap();
        assert_eq!(expires, now + Duration::hours(CLAIM_HOURS));
        let b = entry(&conn, bob.id).unwrap();
        assert_eq!((b.status.as_str(), b.offered_by.as_str()), ("offered", "Olive"));
        // While Bob's offer is open, nobody else can be offered that time.
        assert_eq!(err_status(promote(&mut conn, ann.id, now, "Olive").err().unwrap()), 409);
        // Removing Bob passes it on to Ann.
        remove(&mut conn, bob.id, now).unwrap();
        assert_eq!(status(&conn, bob.id), "removed");
        assert_eq!(status(&conn, ann.id), "offered");
        assert_eq!(err_status(remove(&mut conn, bob.id, now).err().unwrap()), 409);
    }

    #[test]
    fn leaving_an_offer_passes_it_on_and_forgetting_removes_everything() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        free_the_room(&conn, now);
        leave(&mut conn, &ann.token, now).unwrap();
        assert_eq!(status(&conn, ann.id), "left");
        assert_eq!(status(&conn, bob.id), "offered");
        forget(&conn, ann.id, true).unwrap();
        assert!(entry(&conn, ann.id).is_err());
        let journaled: String = conn.query_row("SELECT what FROM erasures", [], |r| r.get(0)).unwrap();
        assert_eq!(journaled, "delete-waitlist");
        // Retention: entries whose date ended before the cutoff.
        assert_eq!(due_for_removal(&conn, "2030-06-10T12:00:00").unwrap(), Vec::<Id>::new());
        assert_eq!(due_for_removal(&conn, "2030-06-10T12:00:01").unwrap(), vec![bob.id]);
    }

    #[test]
    fn an_offer_holds_the_room_until_it_lapses_or_its_booking_is_decided() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        let day = Span::new(t(10, "00:00"), t(11, "00:00"));
        let held_at = |conn: &Connection, at: NaiveDateTime, except: Option<Id>| -> Vec<(Id, NaiveDateTime, NaiveDateTime)> {
            holds(conn, Some(1), &day, at, except).unwrap().into_iter().map(|(room, b)| (room, b.start, b.end)).collect()
        };
        // Waiting holds nothing: the room is taken anyway.
        assert!(held_at(&conn, now, None).is_empty());

        free_the_room(&conn, now);
        let offered = vec![(1, t(10, "10:00"), t(10, "12:00"))];
        assert_eq!(held_at(&conn, now, None), offered);
        let h = &holds(&conn, None, &day, now, None).unwrap()[0].1;
        assert_eq!((h.event_id, h.waitlist_id, h.title.as_str()), (0, Some(ann.id), HELD_TITLE));
        // Only times overlapping the window, in the room asked about.
        assert!(holds(&conn, Some(1), &Span::new(t(10, "12:00"), t(10, "13:00")), now, None).unwrap().is_empty());
        assert!(holds(&conn, Some(2), &day, now, None).unwrap().is_empty());
        // Someone else can join the waitlist behind Ann rather than book over her offer.
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        assert_eq!(bob.position, 2);
        // Once the claim window has passed it holds nothing, even before the sweep passes it on.
        assert!(held_at(&conn, now + Duration::hours(CLAIM_HOURS), None).is_empty());

        // Claimed: held while the booking waits for a decision, except from that booking's own checks.
        let (booking, _) = claim(&mut conn, &ann.token, now).unwrap();
        assert_eq!(held_at(&conn, now + Duration::hours(CLAIM_HOURS), None), offered);
        assert!(held_at(&conn, now, Some(booking)).is_empty());
        conn.execute("UPDATE bookings SET status = 'declined' WHERE id = ?1", [booking]).unwrap();
        assert!(held_at(&conn, now, None).is_empty());
    }

    #[test]
    fn a_claim_is_the_request_they_sent_less_equipment_the_room_no_longer_has() {
        let mut conn = setup();
        let now = t(1, "09:00");
        conn.execute_batch(
            "INSERT INTO equipment_types(id, name) VALUES (7, 'Microphone'), (8, 'Projector');
             INSERT INTO stock(room_id, type_id, quantity) VALUES (1, 7, 2), (1, 8, 1);",
        )
        .unwrap();
        let mic = Request { needs: vec![(Want::Model(7), 2)], ..input("Ann", "ann@example.org", "10:00", "12:00") };
        let projector = Request { needs: vec![(Want::Model(8), 1)], ..input("Bob", "bob@example.org", "10:00", "12:00") };
        let (ann, bob) = (join(&mut conn, &mic, now).unwrap(), join(&mut conn, &projector, now).unwrap());
        let booking = |conn: &Connection, id: Id| -> (i64, bool, String, Vec<Line>) {
            let b = entry(conn, id).unwrap().booking_id.unwrap();
            let (attendees, av, notes) = conn
                .query_row("SELECT attendees, av_support, admin_notes FROM bookings WHERE id = ?1", [b], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
            (attendees, av, notes, db::load_lines(conn, "booking_needs", "booking_id", b).unwrap())
        };

        free_the_room(&conn, now);
        claim(&mut conn, &ann.token, now).unwrap();
        let (attendees, av, notes, needs) = booking(&conn, ann.id);
        assert_eq!((attendees, av, needs), (30, true, vec![Line { want: Want::Model(7), quantity: 2 }]));
        assert_eq!(notes, format!("From the waitlist (entry #{})", ann.id));

        // The projector went while Bob waited: he still gets the room, and the office is told.
        conn.execute("DELETE FROM stock WHERE type_id = 8", []).unwrap();
        let ann_booking = entry(&conn, ann.id).unwrap().booking_id.unwrap();
        conn.execute("UPDATE bookings SET status = 'declined' WHERE id = ?1", [ann_booking]).unwrap();
        offer_freed(&conn, 1, &[Span::new(t(10, "10:00"), t(10, "12:00"))], now).unwrap();
        claim(&mut conn, &bob.token, now).unwrap();
        let (_, _, notes, needs) = booking(&conn, bob.id);
        assert!(needs.is_empty());
        assert!(notes.contains("equipment they asked for was left off") && notes.contains("Projector"), "{notes}");
    }

    #[test]
    fn time_freed_any_way_is_offered_and_a_taken_offer_goes_back_to_waiting() {
        let mut conn = setup();
        let now = t(1, "09:00");
        let ann = join(&mut conn, &input("Ann", "ann@example.org", "10:00", "12:00"), now).unwrap();
        let bob = join(&mut conn, &input("Bob", "bob@example.org", "10:00", "12:00"), now).unwrap();
        let both = |conn: &Connection| (status(conn, ann.id), status(conn, bob.id));
        let choir = "INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
                     VALUES (2, 'Choir', 1, '2030-06-10', '11:00', 60, 'none')";

        // The time is freed some other way than a booking decision (as when a church event is deleted).
        conn.execute("DELETE FROM events WHERE id = 1", []).unwrap();
        room_changed(&conn, 1, now).unwrap();
        assert_eq!(both(&conn), ("offered".into(), "waiting".into()));

        // Something is put over Ann's offer: it's withdrawn and she's first in line again.
        conn.execute(choir, []).unwrap();
        room_changed(&conn, 1, now).unwrap();
        let e = entry(&conn, ann.id).unwrap();
        assert_eq!((e.status.as_str(), e.offered_at, e.offer_expires_at), ("waiting", None, None));
        assert_eq!(position(&conn, &e).unwrap(), Some(1));
        assert_eq!(status(&conn, bob.id), "waiting");

        // When it's freed again, it's still Ann's turn.
        conn.execute("DELETE FROM events WHERE id = 2", []).unwrap();
        room_changed(&conn, 1, now).unwrap();
        assert_eq!(both(&conn), ("offered".into(), "waiting".into()));

        // Taken without telling the waitlist: when the window ends she goes back to waiting rather than lapsing,
        // and nobody is offered a time that's taken.
        conn.execute(choir, []).unwrap();
        assert_eq!(sweep(&mut conn, now + Duration::hours(CLAIM_HOURS)).unwrap(), Swept::default());
        assert_eq!(both(&conn), ("waiting".into(), "waiting".into()));
        assert_eq!(position(&conn, &entry(&conn, ann.id).unwrap()).unwrap(), Some(1));
    }
}
