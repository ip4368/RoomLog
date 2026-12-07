//! The church calendar as an iCalendar (`.ics`) subscription feed.
//!
//! One feed per church, covering every bookable room, at an unguessable
//! address (`/calendar/<token>.ics`) that an admin creates, replaces or
//! turns off under Settings. Anyone with the address can add it to Google
//! Calendar, Apple Calendar, Outlook or Thunderbird and gets updates when
//! their app next polls (about hourly to daily; Google can take a day).
//! There is deliberately no CalDAV: nothing here can be edited from a
//! calendar app, so a read-only feed is all the protocol anyone needs.
//!
//! The feed shows exactly what the public calendar at `/rooms` shows
//! (`bookings::public_availability`): bookable rooms only, cancelled dates
//! left out, sensitive events as "Booked", and no organiser details, staff
//! notes or equipment needs. Recurring events are expanded into individual
//! occurrences over a rolling window and times are sent in UTC, which every
//! calendar app reads the same way.

use std::collections::HashMap;

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Duration, NaiveTime, Utc};
use rusqlite::Connection;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::api::{ApiError, ApiResult, AppState, now, random_token};
use crate::auth::{Role, Staff};
use crate::db;
use crate::engine::Id;
use crate::recurrence::Span;
use crate::tenancy::Church;

/// The settings key holding the feed's address token. No row: no feed.
pub const TOKEN_SETTING: &str = "calendar_token";
const TOKEN_LEN: usize = 32;
/// How much history a new subscriber sees, and how far ahead the feed runs.
/// The window rolls forward at every fetch, so subscribers never run out.
const DAYS_BACK: i64 = 30;
const DAYS_AHEAD: i64 = 366;

// ----------------------------------------------------------------- format

/// A TEXT value: backslash, semicolon, comma and line breaks escaped, and
/// other control characters (which RFC 5545 forbids) dropped.
fn escape_text(s: &str) -> String {
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push('\t'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Folds a content line to 75 octets (RFC 5545), breaking between
/// characters so multi-byte ones are never split.
fn fold_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 2);
    let mut budget = 75usize;
    for c in line.chars() {
        if c.len_utf8() > budget {
            out.push_str("\r\n ");
            budget = 74;
        }
        out.push(c);
        budget -= c.len_utf8();
    }
    out
}

fn push_line(out: &mut String, line: &str) {
    out.push_str(&fold_line(line));
    out.push_str("\r\n");
}

fn utc_stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

struct FeedEvent {
    uid: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    summary: String,
    location: String,
}

fn build_calendar(church_name: &str, events: &[FeedEvent], stamp: DateTime<Utc>) -> String {
    let mut out = String::new();
    push_line(&mut out, "BEGIN:VCALENDAR");
    push_line(&mut out, "VERSION:2.0");
    push_line(&mut out, "PRODID:-//RoomLog//Church Calendar//EN");
    push_line(&mut out, "CALSCALE:GREGORIAN");
    push_line(&mut out, "METHOD:PUBLISH");
    push_line(&mut out, &format!("X-WR-CALNAME:{}", escape_text(church_name)));
    push_line(&mut out, "REFRESH-INTERVAL;VALUE=DURATION:PT1H");
    push_line(&mut out, "X-PUBLISHED-TTL:PT1H");
    for e in events {
        push_line(&mut out, "BEGIN:VEVENT");
        push_line(&mut out, &format!("UID:{}", e.uid));
        push_line(&mut out, &format!("DTSTAMP:{}", utc_stamp(stamp)));
        push_line(&mut out, &format!("DTSTART:{}", utc_stamp(e.start)));
        push_line(&mut out, &format!("DTEND:{}", utc_stamp(e.end.max(e.start))));
        push_line(&mut out, &format!("SUMMARY:{}", escape_text(&e.summary)));
        if !e.location.is_empty() {
            push_line(&mut out, &format!("LOCATION:{}", escape_text(&e.location)));
        }
        push_line(&mut out, "STATUS:CONFIRMED");
        push_line(&mut out, "TRANSP:OPAQUE");
        push_line(&mut out, "END:VEVENT");
    }
    push_line(&mut out, "END:VCALENDAR");
    out
}

/// Whether an `If-None-Match` header names `etag`: it may list several tags,
/// mark them weak (`W/`), or be `*`.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').map(str::trim).any(|t| t == "*" || t.trim_start_matches("W/") == etag)
}

/// Compares tokens without stopping at the first different byte.
fn token_matches(stored: &str, given: &str) -> bool {
    let (a, b) = (stored.as_bytes(), given.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

// -------------------------------------------------------------- the feed

async fn feed(church: Church, Path(raw): Path<String>, headers: HeaderMap) -> Result<Response, ApiError> {
    let given = raw.strip_suffix(".ics").unwrap_or(&raw);
    let conn = church.conn();
    let stored = db::get_setting(&conn, TOKEN_SETTING)?.filter(|t| !t.is_empty());
    // A wrong (or replaced, or turned-off) address is a plain 404: the
    // response never says whether a feed exists at some other address.
    if !stored.as_deref().is_some_and(|t| token_matches(t, given)) {
        return Err(ApiError::not_found());
    }
    let settings = db::get_settings(&conn)?;
    let start = (now(&conn).date() - Duration::days(DAYS_BACK)).and_time(NaiveTime::MIN);
    let window = Span::new(start, start + Duration::days(DAYS_BACK + DAYS_AHEAD));
    let rooms: HashMap<Id, String> = conn
        .prepare("SELECT id, name FROM rooms WHERE bookable = 1")?
        .query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<_, _>>()?;
    let booked = db::booked_events(&conn)?;
    let private = db::private_events(&conn)?;
    let zone = db::church_time_zone(&conn);
    let domain = match church.key() {
        "" => "roomlog".to_string(),
        key => format!("church-{key}.roomlog"),
    };
    let events: Vec<FeedEvent> = db::expand_occurrences(&conn, &window)?
        .into_iter()
        .filter(|o| !o.cancelled && rooms.contains_key(&o.room_id))
        .map(|o| {
            let room = rooms.get(&o.room_id).cloned().unwrap_or_default();
            let title = crate::bookings::public_title(o.event_id, &o.title, &booked, &private);
            // The date, not the time, identifies an occurrence (no rule
            // repeats more than once a day), so moving an event to another
            // time updates subscribers' copies instead of replacing them.
            FeedEvent {
                uid: format!("event-{}-{}@{domain}", o.event_id, o.start.format("%Y%m%d")),
                start: db::to_utc(o.start, zone),
                end: db::to_utc(o.end, zone),
                summary: if room.is_empty() { title } else { format!("{title} — {room}") },
                location: room,
            }
        })
        .collect();
    // DTSTAMP is the time of the fetch, so the ETag is taken with it fixed:
    // it changes only when the calendar does.
    let unstamped = build_calendar(&settings.church_name, &events, DateTime::UNIX_EPOCH);
    let etag = format!("\"{}\"", Sha256::digest(unstamped.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>());
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/calendar; charset=utf-8"));
    resp_headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=3600"));
    if let Ok(v) = etag.parse() {
        resp_headers.insert(header::ETAG, v);
    }
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| etag_matches(v, &etag)) {
        return Ok((StatusCode::NOT_MODIFIED, resp_headers).into_response());
    }
    resp_headers.insert(header::CONTENT_DISPOSITION, header::HeaderValue::from_static("inline; filename=\"calendar.ics\""));
    Ok((resp_headers, build_calendar(&settings.church_name, &events, Utc::now())).into_response())
}

// ------------------------------------------------------------ staff side

#[derive(Serialize)]
struct FeedInfo {
    enabled: bool,
    /// `/calendar/<token>.ics` on this church's address, when enabled.
    path: Option<String>,
}

fn feed_info(conn: &Connection) -> Result<FeedInfo, ApiError> {
    let token = db::get_setting(conn, TOKEN_SETTING)?.filter(|t| !t.is_empty());
    Ok(FeedInfo { enabled: token.is_some(), path: token.map(|t| format!("/calendar/{t}.ics")) })
}

async fn get_feed_info(_: Staff, church: Church) -> ApiResult<FeedInfo> {
    Ok(Json(feed_info(&church.conn())?))
}

/// Creates the feed's address, or replaces it (the old one stops working,
/// so anyone subscribed through it stops getting updates).
async fn rotate_feed(staff: Staff, church: Church, Extension(client): Extension<crate::limits::Client>) -> ApiResult<FeedInfo> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    db::set_setting(&conn, TOKEN_SETTING, &random_token(TOKEN_LEN))?;
    crate::audit::record(&conn, &crate::audit::Actor::staff(&staff, &client.0), "calendar feed changed", "church", "link replaced");
    Ok(Json(feed_info(&conn)?))
}

async fn disable_feed(staff: Staff, church: Church, Extension(client): Extension<crate::limits::Client>) -> ApiResult<FeedInfo> {
    staff.require(Role::Admin)?;
    let conn = church.conn();
    db::delete_setting(&conn, TOKEN_SETTING)?;
    crate::audit::record(&conn, &crate::audit::Actor::staff(&staff, &client.0), "calendar feed changed", "church", "turned off");
    Ok(Json(feed_info(&conn)?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/calendar/{token}", get(feed))
        .route("/api/calendar-feed", get(get_feed_info))
        .route("/api/calendar-feed/rotate", post(rotate_feed))
        .route("/api/calendar-feed/disable", post(disable_feed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn text_is_escaped() {
        assert_eq!(escape_text("Tea, coffee; cake\\biscuits\nsecond line"), "Tea\\, coffee\\; cake\\\\biscuits\\nsecond line");
        assert_eq!(escape_text("plain"), "plain");
        // Any line break becomes \n; other control characters are dropped.
        assert_eq!(escape_text("a\r\nb\rc\u{7}d\u{1b}e\tf"), "a\\nb\\ncde\tf");
    }

    #[test]
    fn long_lines_fold_at_75_octets_without_splitting_characters() {
        let line = format!("SUMMARY:{}", "é".repeat(80));
        let folded = fold_line(&line);
        for part in folded.split("\r\n") {
            assert!(part.len() <= 75, "{part:?} is {} octets", part.len());
            assert!(std::str::from_utf8(part.as_bytes()).is_ok());
        }
        // Unfolding (dropping CRLF + the leading space) restores the line.
        assert_eq!(folded.replace("\r\n ", ""), line);
        assert_eq!(fold_line("SUMMARY:Short"), "SUMMARY:Short");
    }

    #[test]
    fn a_calendar_is_crlf_terminated_and_escaped() {
        let events = [FeedEvent {
            uid: "event-1-20260705T090000@roomlog".into(),
            start: dt("2026-07-05 08:00").and_utc(),
            end: dt("2026-07-05 10:00").and_utc(),
            summary: "Service, with communion — Main Hall".into(),
            location: "Main Hall".into(),
        }];
        let text = build_calendar("Grace; Church", &events, dt("2026-07-01 12:00").and_utc());
        assert!(text.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n"), "{text}");
        assert!(text.ends_with("END:VCALENDAR\r\n"), "{text}");
        assert!(text.contains("X-WR-CALNAME:Grace\\; Church\r\n"), "{text}");
        assert!(text.contains("DTSTAMP:20260701T120000Z\r\n"), "{text}");
        assert!(text.contains("DTSTART:20260705T080000Z\r\n"), "{text}");
        assert!(text.contains("SUMMARY:Service\\, with communion — Main Hall\r\n"), "{text}");
        assert!(!text.replace("\r\n", "").contains(['\r', '\n']), "every break is CRLF: {text:?}");
    }

    #[test]
    fn church_local_times_become_utc_across_dst() {
        let london: chrono_tz::Tz = "Europe/London".parse().unwrap();
        // July is BST (UTC+1), December is GMT.
        assert_eq!(utc_stamp(db::to_utc(dt("2026-07-05 09:00"), Some(london))), "20260705T080000Z");
        assert_eq!(utc_stamp(db::to_utc(dt("2026-12-06 09:00"), Some(london))), "20261206T090000Z");
        // The repeated 01:30 when clocks go back takes the earlier (BST) reading.
        assert_eq!(utc_stamp(db::to_utc(dt("2026-10-25 01:30"), Some(london))), "20261025T003000Z");
        // 01:30 on the night London jumps from 01:00 GMT to 02:00 BST never
        // shows on a clock: it is read on GMT, i.e. 02:30 BST.
        assert_eq!(utc_stamp(db::to_utc(dt("2026-03-29 01:30"), Some(london))), "20260329T013000Z");
        // The same away from UTC: New York jumps from 02:00 EST to 03:00 EDT,
        // and 02:30 must stay on the right day, at 03:30 EDT.
        let new_york: chrono_tz::Tz = "America/New_York".parse().unwrap();
        assert_eq!(utc_stamp(db::to_utc(dt("2026-03-08 02:30"), Some(new_york))), "20260308T073000Z");
        assert_eq!(utc_stamp(db::to_utc(dt("2026-03-08 03:30"), Some(new_york))), "20260308T073000Z");
        // A zone ahead of UTC lands on the previous day.
        let kiritimati: chrono_tz::Tz = "Pacific/Kiritimati".parse().unwrap();
        assert_eq!(utc_stamp(db::to_utc(dt("2026-12-25 09:00"), Some(kiritimati))), "20261224T190000Z");
    }

    #[test]
    fn if_none_match_accepts_lists_weak_tags_and_star() {
        let etag = "\"abc\"";
        assert!(etag_matches("\"abc\"", etag));
        assert!(etag_matches("W/\"abc\"", etag));
        assert!(etag_matches("\"zzz\", W/\"abc\"", etag));
        assert!(etag_matches("*", etag));
        assert!(!etag_matches("\"abd\"", etag));
        assert!(!etag_matches("", etag));
    }

    #[test]
    fn tokens_must_match_exactly() {
        assert!(token_matches("abc123", "abc123"));
        assert!(!token_matches("abc123", "abc124"));
        assert!(!token_matches("abc123", "abc12"));
        assert!(!token_matches("abc123", ""));
    }
}
