//! Calendar feeds: the public room calendar in iCalendar format (RFC 5545),
//! so people can subscribe from Google Calendar, Apple Calendar, Outlook and
//! the rest. See "Calendar feeds" in docs/room-booking.md.
//!
//! * `/calendar.ics`: every bookable room. `/rooms/{id}/calendar.ics`: one.
//! * The same entries and titles as `/rooms` (`/api/public/availability`):
//!   approved bookings and church events only, external bookings "Booked"
//!   unless the organiser chose otherwise. Nothing else about them.
//! * Each date is its own event (no RRULE), from a month ago to a year ahead.
//!   The dates come from the same expansion the rest of RoomLog uses, so the
//!   feed can't disagree with it, and cancelled dates are simply left out.
//! * Times are sent in UTC, converted from the church's time zone, so no
//!   VTIMEZONE is needed and every app shows them in its own zone.
//! * Not rate limited: Google fetches every subscriber's copy from a few
//!   shared addresses. Unchanged feeds answer 304 to `If-None-Match`.

use std::collections::HashMap;
use std::fmt::Write as _;

use axum::Router;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Duration, NaiveDateTime, NaiveTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::api::{ApiError, AppState, now};
use crate::db;
use crate::engine::Id;
use crate::recurrence::Span;
use crate::tenancy::Church;

/// How far back the feed goes, so last week's events don't vanish at once.
const DAYS_BACK: i64 = 31;
/// How far ahead. Repeating bookings must end within a year anyway.
const DAYS_AHEAD: i64 = 366;
/// Asked of apps that honour it (Apple, Outlook). Google picks its own.
const REFRESH: &str = "PT1H";

pub fn routes() -> Router<AppState> {
    Router::new().route("/calendar.ics", get(church_feed)).route("/rooms/{id}/calendar.ics", get(room_feed))
}

/// One date of something in a room, ready to write out.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedEvent {
    pub uid: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub summary: String,
    pub location: String,
}

/// The calendar as a whole.
#[derive(Debug)]
pub struct Feed {
    pub name: String,
    pub description: String,
    /// IANA name, for apps that use `X-WR-TIMEZONE`. Empty: not sent.
    pub time_zone: String,
    pub events: Vec<FeedEvent>,
}

async fn church_feed(church: Church, headers: HeaderMap) -> Result<Response, ApiError> {
    let feed = build(&church.conn(), None, &uid_domain(&headers))?;
    Ok(respond(&feed, &headers, "calendar.ics"))
}

async fn room_feed(church: Church, Path(id): Path<Id>, headers: HeaderMap) -> Result<Response, ApiError> {
    let feed = build(&church.conn(), Some(id), &uid_domain(&headers))?;
    Ok(respond(&feed, &headers, &format!("room-{id}.ics")))
}

/// The host name, for UIDs: unique to this church's calendar, like a domain
/// should be, and the same on every fetch.
fn uid_domain(headers: &HeaderMap) -> String {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let host = host.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
    let host: String =
        host.trim_end_matches('.').to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || "-.:[]".contains(*c)).collect();
    if host.is_empty() { "roomlog".into() } else { host }
}

/// The feed for every bookable room, or just `room` (404 unless it's bookable:
/// other rooms aren't on the public calendar either).
pub fn build(conn: &Connection, room: Option<Id>, domain: &str) -> Result<Feed, ApiError> {
    let settings = db::get_settings(conn)?;
    let rooms: HashMap<Id, String> = conn
        .prepare("SELECT id, name FROM rooms WHERE bookable = 1")?
        .query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<_, _>>()?;
    let (name, description, scope) = match room {
        None => {
            (format!("{} rooms", settings.church_name), format!("When rooms at {} are in use.", settings.church_name), "rooms".to_string())
        }
        Some(id) => {
            let room_name = rooms.get(&id).ok_or_else(ApiError::not_found)?;
            let notes: String =
                conn.query_row("SELECT public_notes FROM rooms WHERE id = ?1", [id], |r| r.get(0)).optional()?.unwrap_or_default();
            let mut description = format!("When {room_name} at {} is in use.", settings.church_name);
            if !notes.trim().is_empty() {
                description = format!("{description}\n\n{}", notes.trim());
            }
            (format!("{}: {room_name}", settings.church_name), description, format!("room{id}"))
        }
    };

    let today = now(conn).date().and_time(NaiveTime::MIN);
    let window = Span::new(today - Duration::days(DAYS_BACK), today + Duration::days(DAYS_AHEAD));
    let booked = db::booked_events(conn)?;
    let private = db::private_events(conn)?;
    let zone = db::parse_time_zone(&settings.time_zone).unwrap_or(None);
    let mut events: Vec<FeedEvent> = db::expand_occurrences(conn, &window)?
        .into_iter()
        .filter(|o| !o.cancelled && room.is_none_or(|r| r == o.room_id))
        .filter_map(|o| {
            let room_name = rooms.get(&o.room_id)?;
            let title = crate::bookings::public_title(o.event_id, &o.title, &booked, &private);
            Some(FeedEvent {
                // An event happens at most once a day, so the date picks it out
                // and survives staff changing the time.
                uid: format!("{}-{}-{scope}@{domain}", o.event_id, o.start.format("%Y%m%d")),
                start: to_utc(zone, o.start),
                end: to_utc(zone, o.end),
                summary: if room.is_some() { title } else { format!("{title} ({room_name})") },
                location: room_name.clone(),
            })
        })
        .collect();
    events.sort_by(|a, b| (a.start, &a.uid).cmp(&(b.start, &b.uid)));
    Ok(Feed { name, description, time_zone: zone.map(|z| z.name().to_string()).unwrap_or_default(), events })
}

/// Church-local wall-clock time to UTC. In the hour skipped when clocks go
/// forward, the time is read with the offset from before the change (01:30
/// becomes 02:30 summer time); when they go back, the first 01:30 wins.
/// Without a time zone setting, the server's, as everywhere else.
pub fn to_utc(zone: Option<chrono_tz::Tz>, t: NaiveDateTime) -> DateTime<Utc> {
    fn resolve<Z: TimeZone>(z: &Z, t: NaiveDateTime) -> Option<DateTime<Utc>> {
        z.from_local_datetime(&t)
            .earliest()
            .or_else(|| z.from_local_datetime(&(t + Duration::hours(1))).earliest())
            .map(|d| d.with_timezone(&Utc))
    }
    match zone {
        Some(z) => resolve(&z, t),
        None => resolve(&chrono::Local, t),
    }
    .unwrap_or_else(|| t.and_utc())
}

fn respond(feed: &Feed, headers: &HeaderMap, filename: &str) -> Response {
    // The ETag leaves out DTSTAMP (the time of this fetch), so it only changes
    // when the calendar does.
    let etag = format!("\"{}\"", &hex(&Sha256::digest(render(feed, "19700101T000000Z")))[..32]);
    let common = [
        (header::ETAG, etag.clone()),
        (header::CACHE_CONTROL, "max-age=900".to_string()),
        // Public data; lets web calendar apps fetch it from the browser.
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".to_string()),
    ];
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*"));
    if matches {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    let body = render(feed, &Utc::now().format("%Y%m%dT%H%M%SZ").to_string());
    (
        common,
        [
            (header::CONTENT_TYPE, "text/calendar; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{filename}\"")),
        ],
        body,
    )
        .into_response()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The iCalendar text. `stamp` is DTSTAMP, `YYYYMMDDTHHMMSSZ`.
pub fn render(feed: &Feed, stamp: &str) -> String {
    let mut out = String::new();
    let mut line = |s: &str| fold(&mut out, s);
    line("BEGIN:VCALENDAR");
    line("VERSION:2.0");
    line("PRODID:-//RoomLog//Room calendar//EN");
    line("CALSCALE:GREGORIAN");
    line("METHOD:PUBLISH");
    line(&format!("NAME:{}", text(&feed.name)));
    line(&format!("X-WR-CALNAME:{}", text(&feed.name)));
    line(&format!("DESCRIPTION:{}", text(&feed.description)));
    line(&format!("X-WR-CALDESC:{}", text(&feed.description)));
    if !feed.time_zone.is_empty() {
        line(&format!("X-WR-TIMEZONE:{}", text(&feed.time_zone)));
    }
    line(&format!("REFRESH-INTERVAL;VALUE=DURATION:{REFRESH}"));
    line(&format!("X-PUBLISHED-TTL:{REFRESH}"));
    let utc = |d: &DateTime<Utc>| d.format("%Y%m%dT%H%M%SZ").to_string();
    for e in &feed.events {
        line("BEGIN:VEVENT");
        line(&format!("UID:{}", e.uid));
        line(&format!("DTSTAMP:{stamp}"));
        line(&format!("DTSTART:{}", utc(&e.start)));
        line(&format!("DTEND:{}", utc(&e.end)));
        line(&format!("SUMMARY:{}", text(&e.summary)));
        line(&format!("LOCATION:{}", text(&e.location)));
        line("STATUS:CONFIRMED");
        line("TRANSP:OPAQUE");
        line("END:VEVENT");
    }
    line("END:VCALENDAR");
    out
}

/// A TEXT value: backslash, semicolon, comma and line breaks escaped, other
/// control characters dropped.
fn text(s: &str) -> String {
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Appends a content line, folded so no line is over 75 octets (continuations
/// start with a space), never splitting a character, and ended with CRLF.
fn fold(out: &mut String, line: &str) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn text_is_escaped() {
        assert_eq!(text("Tea, cake; and C:\\path\r\nnext\u{7}"), "Tea\\, cake\\; and C:\\\\path\\nnext");
    }

    #[test]
    fn long_lines_fold_at_75_octets_without_splitting_characters() {
        let mut out = String::new();
        let line = format!("SUMMARY:{}", "é".repeat(60));
        fold(&mut out, &line);
        assert!(out.ends_with("\r\n"));
        let parts: Vec<&str> = out.trim_end_matches("\r\n").split("\r\n").collect();
        assert!(parts.len() > 1);
        for (i, p) in parts.iter().enumerate() {
            assert!(p.len() <= 75, "{p:?} is {} octets", p.len());
            assert_eq!(i > 0, p.starts_with(' '));
        }
        let unfolded: String = parts.iter().enumerate().map(|(i, p)| if i == 0 { *p } else { &p[1..] }).collect();
        assert_eq!(unfolded, line);

        let mut short = String::new();
        fold(&mut short, "BEGIN:VEVENT");
        assert_eq!(short, "BEGIN:VEVENT\r\n");
    }

    #[test]
    fn church_times_become_utc() {
        let london: chrono_tz::Tz = "Europe/London".parse().unwrap();
        let utc = |s: &str| dt(s).and_utc();
        assert_eq!(to_utc(Some(london), dt("2026-01-11 10:30")), utc("2026-01-11 10:30"), "winter: GMT");
        assert_eq!(to_utc(Some(london), dt("2026-07-12 10:30")), utc("2026-07-12 09:30"), "summer: BST");
        // Clocks go forward at 01:00 GMT on 29 March 2026: 01:30 doesn't exist.
        assert_eq!(to_utc(Some(london), dt("2026-03-29 01:30")), utc("2026-03-29 01:30"));
        // They go back at 02:00 BST on 25 October 2026: 01:30 happens twice.
        assert_eq!(to_utc(Some(london), dt("2026-10-25 01:30")), utc("2026-10-25 00:30"), "the first one");
        let kiritimati: chrono_tz::Tz = "Pacific/Kiritimati".parse().unwrap();
        assert_eq!(to_utc(Some(kiritimati), dt("2026-12-25 09:00")), utc("2026-12-24 19:00"));
    }

    #[test]
    fn renders_a_calendar() {
        let feed = Feed {
            name: "St Test rooms".into(),
            description: "When rooms at St Test are in use.".into(),
            time_zone: "Europe/London".into(),
            events: vec![FeedEvent {
                uid: "7-20261206-rooms@st-test.example".into(),
                start: NaiveDate::from_ymd_opt(2026, 12, 6).unwrap().and_hms_opt(10, 0, 0).unwrap().and_utc(),
                end: NaiveDate::from_ymd_opt(2026, 12, 6).unwrap().and_hms_opt(11, 30, 0).unwrap().and_utc(),
                summary: "Carols, mince pies (Main Hall)".into(),
                location: "Main Hall".into(),
            }],
        };
        let ics = render(&feed, "20261204T120000Z");
        assert!(ics.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n"), "{ics}");
        assert!(ics.ends_with("END:VCALENDAR\r\n"));
        assert!(!ics.replace("\r\n", "").contains('\n'), "CRLF only");
        for want in [
            "X-WR-CALNAME:St Test rooms\r\n",
            "X-WR-TIMEZONE:Europe/London\r\n",
            "REFRESH-INTERVAL;VALUE=DURATION:PT1H\r\n",
            "BEGIN:VEVENT\r\nUID:7-20261206-rooms@st-test.example\r\nDTSTAMP:20261204T120000Z\r\n",
            "DTSTART:20261206T100000Z\r\nDTEND:20261206T113000Z\r\n",
            "SUMMARY:Carols\\, mince pies (Main Hall)\r\n",
            "LOCATION:Main Hall\r\n",
        ] {
            assert!(ics.contains(want), "missing {want:?} in\n{ics}");
        }

        let no_zone = Feed { time_zone: String::new(), events: vec![], ..feed };
        assert!(!render(&no_zone, "20261204T120000Z").contains("X-WR-TIMEZONE"));
    }

    #[test]
    fn uid_domain_comes_from_the_host() {
        let with = |h: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::HOST, h.parse().unwrap());
            uid_domain(&m)
        };
        assert_eq!(with("St-Marys.RoomLog.org:443"), "st-marys.roomlog.org");
        assert_eq!(with("rooms.example.org."), "rooms.example.org");
        assert_eq!(with("[::1]:8080"), "[::1]");
        assert_eq!(uid_domain(&HeaderMap::new()), "roomlog");
    }
}
