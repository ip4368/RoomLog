//! Utilisation reports (docs/utilisation-reports.md): how much the rooms
//! and equipment are used, and what was asked for but not given, over any
//! period. Staff only, aggregates only: no organiser names, event titles,
//! contacts or notes are read here, let alone returned.
//!
//! The aggregation functions are pure (plain inputs in, numbers out) so the
//! definitions can be unit-tested without a database. The handler below is
//! the only part that touches SQL.
//!
//! Definitions, in short:
//! * A room's *booked hours* are the union of its non-cancelled occurrence
//!   spans clipped to the period, so forced double-bookings count once.
//! * *Utilisation* uses only the part of those hours inside the church's
//!   report hours (Settings, default 08:00–22:00) over the report hours in
//!   the period.
//! * Equipment *out on loan* is measured in unit-days from concrete
//!   allocations (pickup → return, no turnaround buffer); equipment *needed
//!   in-room* is quantity-hours from each occurrence's effective needs.
//! * *Demand* counts requests for dates in the period by their current
//!   status. It is reported separately from use: a decline has no recorded
//!   reason, so it is never labelled "turned away".

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axum::extract::Query;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Datelike, Duration, Months, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, now};
use crate::auth::Staff;
use crate::db::{self, fmt_dt, parse_dt};
use crate::engine::{self, Catalog, Id, Pick, Want};
use crate::recurrence::{Rule, Span};
use crate::tenancy::Church;

/// The longest period one report can cover (bounds recurrence expansion).
const MAX_DAYS: i64 = 366 * 5;
/// Loans whose gear counts as out (or booked out) for the period.
const LOAN_OUT: [&str; 3] = ["approved", "collected", "returned"];

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn hours_of(minutes: i64) -> f64 {
    r2(minutes as f64 / 60.0)
}

/// The hours of the day utilisation is counted against, in minutes from
/// midnight (`end_min` may be 1440 for "24:00").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportHours {
    pub start_min: u32,
    pub end_min: u32,
}

impl ReportHours {
    fn per_day_minutes(&self) -> i64 {
        i64::from(self.end_min.saturating_sub(self.start_min))
    }
}

/// Minutes of `span` that fall inside the report hours of each day it touches.
fn minutes_within_hours(span: &Span, hours: ReportHours) -> i64 {
    let mut total = 0i64;
    let mut day = span.start.date();
    while day.and_time(NaiveTime::MIN) < span.end {
        let midnight = day.and_time(NaiveTime::MIN);
        let open = Span::new(
            midnight + Duration::minutes(i64::from(hours.start_min)),
            midnight + Duration::minutes(i64::from(hours.end_min)),
        );
        if let Some(part) = span.clip(&open) {
            total += (part.end - part.start).num_minutes();
        }
        day += Duration::days(1);
    }
    total
}

/// Sorts and merges half-open spans; overlapping or touching spans become one.
fn merged(spans: &[Span]) -> Vec<Span> {
    let mut spans: Vec<Span> = spans.iter().copied().filter(|s| s.start < s.end).collect();
    spans.sort();
    let mut out: Vec<Span> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some(last) if s.start <= last.end => last.end = last.end.max(s.end),
            _ => out.push(s),
        }
    }
    out
}

fn union_minutes(spans: &[Span]) -> i64 {
    merged(spans).iter().map(|s| (s.end - s.start).num_minutes()).sum()
}

/// One concrete occurrence, as the aggregation sees it (no title, by design).
#[derive(Clone, Debug)]
pub struct OccIn {
    pub room_id: Id,
    pub span: Span,
    pub cancelled: bool,
    /// The occurrence came from an approved room booking, not a church event
    /// entered directly.
    pub is_booking: bool,
    pub group_id: Option<Id>,
    /// Effective equipment needs (overrides already applied).
    pub needs: BTreeMap<Want, i64>,
}

#[derive(Clone, Debug)]
pub struct RoomIn {
    pub id: Id,
    pub name: String,
    pub bookable: bool,
    pub capacity: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MonthBucket {
    /// "2026-01".
    pub month: String,
    pub hours: f64,
    pub church_hours: f64,
    pub booking_hours: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CapacityPressure {
    /// Approved-booking occurrences with an attendee count in a room whose
    /// capacity is known.
    pub samples: i64,
    pub avg_fill_pct: Option<f64>,
    pub peak_fill_pct: Option<f64>,
    /// Occurrences expected to fill at least 80% of the room.
    pub near_full: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RoomReport {
    pub room_id: Id,
    pub name: String,
    pub bookable: bool,
    pub capacity: Option<i64>,
    pub occurrences: i64,
    pub cancelled_occurrences: i64,
    pub booked_hours: f64,
    pub hours_within_report_hours: f64,
    pub available_hours: f64,
    pub utilisation_pct: Option<f64>,
    pub church_hours: f64,
    pub booking_hours: f64,
    pub days_used: i64,
    pub avg_occurrence_hours: Option<f64>,
    pub monthly: Vec<MonthBucket>,
    /// 7 rows (Monday first) × 24 hours: the percentage of dates with that
    /// weekday on which the room was busy at some point in that hour.
    pub heatmap: Vec<Vec<f64>>,
    /// How many dates of each weekday the period held (heatmap denominators).
    pub weekday_dates: Vec<i64>,
    pub capacity_pressure: CapacityPressure,
}

/// The calendar months a window touches, as (label, span) pairs.
fn month_spans(window: &Span) -> Vec<(String, Span)> {
    let mut out = Vec::new();
    if window.end <= window.start {
        return out;
    }
    let last = (window.end - Duration::minutes(1)).date();
    let (mut y, mut m) = (window.start.year(), window.start.month());
    loop {
        let first = NaiveDate::from_ymd_opt(y, m, 1).expect("valid month");
        if first > last {
            break;
        }
        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        let next = NaiveDate::from_ymd_opt(ny, nm, 1).expect("valid month");
        out.push((format!("{y:04}-{m:02}"), Span::new(first.and_time(NaiveTime::MIN), next.and_time(NaiveTime::MIN))));
        (y, m) = (ny, nm);
    }
    out
}

/// Per-room utilisation for `window`. `capacity_samples` is one
/// (room, expected attendees) entry per approved-booking occurrence that
/// recorded a headcount.
pub fn aggregate_rooms(
    rooms: &[RoomIn],
    occs: &[OccIn],
    window: &Span,
    hours: ReportHours,
    capacity_samples: &[(Id, i64)],
) -> Vec<RoomReport> {
    let months = month_spans(window);
    let window_days = (window.end - window.start).num_days().max(0);
    let available = hours_of(window_days * hours.per_day_minutes());

    // How many dates of each weekday the period holds (Monday first).
    let mut weekday_dates = vec![0i64; 7];
    let mut day = window.start.date();
    while day.and_time(NaiveTime::MIN) < window.end {
        weekday_dates[day.weekday().num_days_from_monday() as usize] += 1;
        day += Duration::days(1);
    }

    rooms
        .iter()
        .map(|room| {
            let mine: Vec<(&OccIn, Span)> = occs
                .iter()
                .filter(|o| o.room_id == room.id)
                .filter_map(|o| o.span.clip(window).map(|s| (o, s)))
                .collect();
            let cancelled = mine.iter().filter(|(o, _)| o.cancelled).count() as i64;
            let live: Vec<(&OccIn, Span)> = mine.into_iter().filter(|(o, _)| !o.cancelled).collect();

            let all: Vec<Span> = live.iter().map(|(_, s)| *s).collect();
            let busy = merged(&all);
            let booked_min: i64 = busy.iter().map(|s| (s.end - s.start).num_minutes()).sum();
            let within_min: i64 = busy.iter().map(|s| minutes_within_hours(s, hours)).sum();
            let class_min = |booking: bool| {
                union_minutes(&live.iter().filter(|(o, _)| o.is_booking == booking).map(|(_, s)| *s).collect::<Vec<_>>())
            };

            let mut days = BTreeSet::new();
            for s in &busy {
                let mut d = s.start.date();
                while d.and_time(NaiveTime::MIN) < s.end {
                    days.insert(d);
                    d += Duration::days(1);
                }
            }

            let monthly = months
                .iter()
                .map(|(label, ms)| {
                    let clip = |want_booking: Option<bool>| {
                        union_minutes(
                            &live
                                .iter()
                                .filter(|(o, _)| want_booking.is_none_or(|b| o.is_booking == b))
                                .filter_map(|(_, s)| s.clip(ms))
                                .collect::<Vec<_>>(),
                        )
                    };
                    MonthBucket {
                        month: label.clone(),
                        hours: hours_of(clip(None)),
                        church_hours: hours_of(clip(Some(false))),
                        booking_hours: hours_of(clip(Some(true))),
                    }
                })
                .collect();

            // Dates on which each (weekday, hour) was busy at any point.
            let mut busy_slots: HashSet<(NaiveDate, u32)> = HashSet::new();
            for s in &busy {
                let mut t = s.start.with_minute(0).and_then(|x| x.with_second(0)).unwrap_or(s.start);
                if t > s.start {
                    t -= Duration::hours(1);
                }
                while t < s.end {
                    busy_slots.insert((t.date(), t.hour()));
                    t += Duration::hours(1);
                }
            }
            let mut slot_counts: HashMap<(usize, u32), i64> = HashMap::new();
            for (date, hour) in &busy_slots {
                *slot_counts.entry((date.weekday().num_days_from_monday() as usize, *hour)).or_insert(0) += 1;
            }
            let heatmap = (0..7)
                .map(|wd| {
                    (0..24)
                        .map(|hr| {
                            let denom = weekday_dates[wd];
                            if denom == 0 {
                                0.0
                            } else {
                                r1(slot_counts.get(&(wd, hr)).copied().unwrap_or(0) as f64 / denom as f64 * 100.0)
                            }
                        })
                        .collect()
                })
                .collect();

            let mut pressure = CapacityPressure::default();
            if let Some(cap) = room.capacity.filter(|c| *c > 0) {
                let fills: Vec<f64> = capacity_samples
                    .iter()
                    .filter(|(r, _)| *r == room.id)
                    .map(|(_, n)| *n as f64 / cap as f64 * 100.0)
                    .collect();
                if !fills.is_empty() {
                    pressure.samples = fills.len() as i64;
                    pressure.avg_fill_pct = Some(r1(fills.iter().sum::<f64>() / fills.len() as f64));
                    pressure.peak_fill_pct = fills.iter().copied().reduce(f64::max).map(r1);
                    pressure.near_full = fills.iter().filter(|f| **f >= 80.0).count() as i64;
                }
            }

            let occurrences = live.len() as i64;
            let summed_min: i64 = live.iter().map(|(_, s)| (s.end - s.start).num_minutes()).sum();
            RoomReport {
                room_id: room.id,
                name: room.name.clone(),
                bookable: room.bookable,
                capacity: room.capacity,
                occurrences,
                cancelled_occurrences: cancelled,
                booked_hours: hours_of(booked_min),
                hours_within_report_hours: hours_of(within_min),
                available_hours: available,
                utilisation_pct: (available > 0.0).then(|| r1(hours_of(within_min) / available * 100.0)),
                church_hours: hours_of(class_min(false)),
                booking_hours: hours_of(class_min(true)),
                days_used: days.len() as i64,
                avg_occurrence_hours: (occurrences > 0).then(|| r2(summed_min as f64 / occurrences as f64 / 60.0)),
                monthly,
                heatmap,
                weekday_dates: weekday_dates.clone(),
                capacity_pressure: pressure,
            }
        })
        .collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupUse {
    pub group_id: Option<Id>,
    pub name: String,
    pub occurrences: i64,
    pub hours: f64,
}

/// Room use by regular group ("No regular group" for the rest). Hours are
/// summed per occurrence, not unioned: a group's own occurrences in one room
/// cannot overlap each other in a way that matters here, and overlaps with
/// other groups are the forced double-bookings the room totals already show.
pub fn aggregate_groups(occs: &[OccIn], window: &Span, names: &HashMap<Id, String>) -> Vec<GroupUse> {
    let mut by_group: BTreeMap<Option<Id>, (i64, i64)> = BTreeMap::new();
    for o in occs.iter().filter(|o| !o.cancelled) {
        let Some(s) = o.span.clip(window) else { continue };
        let e = by_group.entry(o.group_id).or_default();
        e.0 += 1;
        e.1 += (s.end - s.start).num_minutes();
    }
    let mut out: Vec<GroupUse> = by_group
        .into_iter()
        .map(|(group_id, (occurrences, minutes))| GroupUse {
            group_id,
            name: group_id
                .and_then(|g| names.get(&g).cloned())
                .unwrap_or_else(|| "No regular group".into()),
            occurrences,
            hours: hours_of(minutes),
        })
        .collect();
    out.sort_by(|a, b| b.hours.total_cmp(&a.hours).then(a.name.cmp(&b.name)));
    out
}

// --------------------------------------------------------------- equipment

/// One loan, as the aggregation sees it.
#[derive(Clone, Debug)]
pub struct LoanIn {
    pub status: String,
    pub pickup: NaiveDateTime,
    pub return_at: NaiveDateTime,
    pub items: Vec<(Want, i64)>,
    /// (room, model, quantity) actually handed out, or promised.
    pub allocations: Vec<(Id, Id, i64)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EquipRow {
    pub kind_id: Option<Id>,
    pub type_id: Option<Id>,
    pub name: String,
    pub depth: usize,
    pub is_model: bool,
    /// Current stock at or below this node (all rooms). Stock changes are not
    /// historised, so past utilisation is counted against today's stock.
    pub stock: i64,
    pub loans: i64,
    pub unit_days: f64,
    pub utilisation_pct: Option<f64>,
}

fn want_name(w: Want, models: &HashMap<Id, String>, kinds: &HashMap<Id, String>) -> String {
    match w {
        Want::Model(t) => models.get(&t).cloned().unwrap_or_else(|| format!("#{t}")),
        Want::Kind(k) => kinds.get(&k).cloned().unwrap_or_else(|| format!("#{k}")),
    }
}

/// Equipment out on loan: per model, plus a rollup row per kind covering
/// everything below it. Each allocated unit counts once per level (its model,
/// then each ancestor kind), so sibling kinds never double-count.
pub fn aggregate_equipment_out(
    loans: &[LoanIn],
    window: &Span,
    cat: &Catalog,
    stock_by_model: &HashMap<Id, i64>,
    model_names: &HashMap<Id, String>,
    kind_names: &HashMap<Id, String>,
) -> Vec<EquipRow> {
    let window_minutes = (window.end - window.start).num_minutes();
    let mut unit_min: HashMap<Want, i64> = HashMap::new();
    let mut loan_sets: HashMap<Want, HashSet<usize>> = HashMap::new();
    for (idx, loan) in loans.iter().enumerate() {
        if !LOAN_OUT.contains(&loan.status.as_str()) {
            continue;
        }
        let Some(part) = Span::new(loan.pickup, loan.return_at).clip(window) else { continue };
        let minutes = (part.end - part.start).num_minutes();
        for (_, type_id, qty) in &loan.allocations {
            for node in cat.path(Want::Model(*type_id)) {
                *unit_min.entry(node).or_insert(0) += qty * minutes;
                loan_sets.entry(node).or_default().insert(idx);
            }
        }
    }
    let mut stock_under: HashMap<Want, i64> = HashMap::new();
    for (model, qty) in stock_by_model {
        for node in cat.path(Want::Model(*model)) {
            *stock_under.entry(node).or_insert(0) += qty;
        }
    }

    let mut nodes: BTreeSet<Want> = BTreeSet::new();
    nodes.extend(unit_min.keys().copied());
    nodes.extend(stock_under.iter().filter(|(_, q)| **q > 0).map(|(w, _)| *w));
    let mut rows: Vec<(String, EquipRow)> = nodes
        .into_iter()
        .map(|node| {
            let stock = stock_under.get(&node).copied().unwrap_or(0);
            let minutes = unit_min.get(&node).copied().unwrap_or(0);
            // Tree order, as on the Stock page: sort by the names from the root down.
            let mut trail: Vec<String> = cat.path(node).iter().map(|w| want_name(*w, model_names, kind_names)).collect();
            trail.reverse();
            (
                trail.join("\u{1}"),
                EquipRow {
                    kind_id: node.kind_id(),
                    type_id: node.type_id(),
                    name: want_name(node, model_names, kind_names),
                    depth: cat.depth(node).saturating_sub(1),
                    is_model: matches!(node, Want::Model(_)),
                    stock,
                    loans: loan_sets.get(&node).map_or(0, |s| s.len() as i64),
                    unit_days: r2(minutes as f64 / 1440.0),
                    utilisation_pct: (stock > 0 && window_minutes > 0)
                        .then(|| r1(minutes as f64 / (stock * window_minutes) as f64 * 100.0)),
                },
            )
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.into_iter().map(|(_, r)| r).collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct NeedRow {
    pub kind_id: Option<Id>,
    pub type_id: Option<Id>,
    /// The want as asked for: a model name, or "Kind (any)".
    pub name: String,
    pub occurrences: i64,
    pub quantity_hours: f64,
}

/// Equipment needed in-room, by the kind/model as asked for (no rollup: a
/// kind-level need cannot be attributed to particular models).
pub fn aggregate_inroom_needs(
    occs: &[OccIn],
    window: &Span,
    model_names: &HashMap<Id, String>,
    kind_names: &HashMap<Id, String>,
) -> Vec<NeedRow> {
    let mut by_want: HashMap<Want, (i64, i64)> = HashMap::new();
    for o in occs.iter().filter(|o| !o.cancelled) {
        let Some(s) = o.span.clip(window) else { continue };
        let minutes = (s.end - s.start).num_minutes();
        for (want, qty) in o.needs.iter().filter(|(_, q)| **q > 0) {
            let e = by_want.entry(*want).or_default();
            e.0 += 1;
            e.1 += qty * minutes;
        }
    }
    let mut rows: Vec<NeedRow> = by_want
        .into_iter()
        .map(|(want, (occurrences, minutes))| NeedRow {
            kind_id: want.kind_id(),
            type_id: want.type_id(),
            name: match want {
                Want::Kind(_) => format!("{} (any)", want_name(want, model_names, kind_names)),
                Want::Model(_) => want_name(want, model_names, kind_names),
            },
            occurrences,
            quantity_hours: hours_of(minutes),
        })
        .collect();
    rows.sort_by(|a, b| b.quantity_hours.total_cmp(&a.quantity_hours).then(a.name.cmp(&b.name)));
    rows
}

// ------------------------------------------------------------------ demand

#[derive(Clone, Debug)]
pub struct BookingDemandIn {
    pub status: String,
    pub room_id: Id,
    pub rule: Rule,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct StatusDemand {
    pub requests: i64,
    pub occurrences: i64,
    pub hours: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BookingDemand {
    pub requests: i64,
    pub by_status: BTreeMap<String, StatusDemand>,
    pub by_room_declined: BTreeMap<String, f64>,
}

/// Room-booking demand for dates in `window`, by current status. The
/// booking's own rule is used, so declined and cancelled requests still have
/// dates even though their event (if any) is gone. `room_names` labels the
/// declined-hours-per-room breakdown.
pub fn aggregate_booking_demand(bookings: &[BookingDemandIn], window: &Span, room_names: &HashMap<Id, String>) -> BookingDemand {
    let mut by_status: BTreeMap<String, StatusDemand> =
        ["pending", "approved", "declined", "cancelled"].iter().map(|s| (s.to_string(), StatusDemand::default())).collect();
    let mut declined_min: BTreeMap<Id, i64> = BTreeMap::new();
    let mut requests = 0i64;
    for b in bookings {
        let spans: Vec<Span> = b.rule.occurrences_in(window).iter().filter_map(|s| s.clip(window)).collect();
        if spans.is_empty() {
            continue;
        }
        requests += 1;
        let minutes: i64 = spans.iter().map(|s| (s.end - s.start).num_minutes()).sum();
        let e = by_status.entry(b.status.clone()).or_default();
        e.requests += 1;
        e.occurrences += spans.len() as i64;
        e.hours = r2(e.hours + minutes as f64 / 60.0);
        if b.status == "declined" {
            *declined_min.entry(b.room_id).or_insert(0) += minutes;
        }
    }
    BookingDemand {
        requests,
        by_status,
        by_room_declined: declined_min
            .into_iter()
            .map(|(r, m)| (room_names.get(&r).cloned().unwrap_or_else(|| format!("#{r}")), hours_of(m)))
            .collect(),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WantQty {
    pub kind_id: Option<Id>,
    pub type_id: Option<Id>,
    pub name: String,
    pub quantity: i64,
    pub loans: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct LoanDemand {
    pub requests: i64,
    pub by_status: BTreeMap<String, i64>,
    /// Approved/collected/returned loans given less than was asked for.
    pub partly_filled_loans: i64,
    pub declined_items: Vec<WantQty>,
    pub shortfall_items: Vec<WantQty>,
}

/// Loan demand for loans overlapping `window`: declined quantities, and how
/// much less than asked for was handed out on the loans that went ahead.
pub fn aggregate_loan_demand(
    loans: &[LoanIn],
    window: &Span,
    cat: &Catalog,
    model_names: &HashMap<Id, String>,
    kind_names: &HashMap<Id, String>,
) -> LoanDemand {
    let mut by_status: BTreeMap<String, i64> = ["pending", "approved", "collected", "returned", "declined", "cancelled"]
        .iter()
        .map(|s| (s.to_string(), 0))
        .collect();
    let mut requests = 0i64;
    let mut partly = 0i64;
    let mut declined: HashMap<Want, (i64, HashSet<usize>)> = HashMap::new();
    let mut shortfall: HashMap<Want, (i64, HashSet<usize>)> = HashMap::new();

    for (idx, loan) in loans.iter().enumerate() {
        if !Span::new(loan.pickup, loan.return_at).overlaps(window) {
            continue;
        }
        requests += 1;
        *by_status.entry(loan.status.clone()).or_insert(0) += 1;
        if loan.status == "declined" {
            for (want, qty) in &loan.items {
                let e = declined.entry(*want).or_default();
                e.0 += qty;
                e.1.insert(idx);
            }
        }
        if LOAN_OUT.contains(&loan.status.as_str()) {
            let picks: Vec<Pick> =
                loan.allocations.iter().map(|(room_id, type_id, qty)| Pick { room_id: *room_id, type_id: *type_id, qty: *qty }).collect();
            let given = engine::match_allocation(cat, &loan.items, &picks);
            let mut loan_short = false;
            for ((want, asked), got) in loan.items.iter().zip(&given) {
                let short = asked - got.iter().map(|p| p.qty).sum::<i64>();
                if short > 0 {
                    loan_short = true;
                    let e = shortfall.entry(*want).or_default();
                    e.0 += short;
                    e.1.insert(idx);
                }
            }
            if loan_short {
                partly += 1;
            }
        }
    }

    let rows = |map: HashMap<Want, (i64, HashSet<usize>)>| {
        let mut rows: Vec<WantQty> = map
            .into_iter()
            .map(|(want, (quantity, loans))| WantQty {
                kind_id: want.kind_id(),
                type_id: want.type_id(),
                name: match want {
                    Want::Kind(_) => format!("{} (any)", want_name(want, model_names, kind_names)),
                    Want::Model(_) => want_name(want, model_names, kind_names),
                },
                quantity,
                loans: loans.len() as i64,
            })
            .collect();
        rows.sort_by(|a, b| b.quantity.cmp(&a.quantity).then(a.name.cmp(&b.name)));
        rows
    };
    LoanDemand {
        requests,
        by_status,
        partly_filled_loans: partly,
        declined_items: rows(declined),
        shortfall_items: rows(shortfall),
    }
}

// ------------------------------------------------------------------ handler

#[derive(Deserialize)]
struct ReportQuery {
    from: Option<String>,
    /// Exclusive.
    to: Option<String>,
}

fn name_map(conn: &Connection, table: &str) -> rusqlite::Result<HashMap<Id, String>> {
    let mut stmt = conn.prepare(&format!("SELECT id, name FROM {table}"))?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, String>(1)?)))?;
    rows.collect()
}

/// Occurrences in `window` as aggregation inputs. Titles are dropped here:
/// nothing downstream of this function can leak one.
fn load_occs(conn: &Connection, window: &Span, booked: &HashSet<Id>) -> rusqlite::Result<Vec<OccIn>> {
    Ok(db::expand_occurrences(conn, window)?
        .into_iter()
        .map(|o| OccIn {
            room_id: o.room_id,
            span: Span::new(o.start, o.end),
            cancelled: o.cancelled,
            is_booking: booked.contains(&o.event_id),
            group_id: o.group_id,
            needs: o.needs,
        })
        .collect())
}

/// Loans overlapping `window`, with their request lines and allocations.
fn load_loans(conn: &Connection, window: &Span) -> rusqlite::Result<Vec<LoanIn>> {
    let mut allocations: HashMap<Id, Vec<(Id, Id, i64)>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT loan_id, room_id, type_id, quantity FROM loan_allocations")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, Id>(1)?, r.get::<_, Id>(2)?, r.get::<_, i64>(3)?)))? {
        let (loan, room, ty, q) = row?;
        allocations.entry(loan).or_default().push((room, ty, q));
    }
    drop(stmt);

    let mut stmt = conn.prepare(
        "SELECT id, status, pickup_at, return_at FROM loans WHERE pickup_at < ?1 AND return_at > ?2 ORDER BY pickup_at",
    )?;
    let rows: Vec<(Id, String, String, String)> = stmt
        .query_map([fmt_dt(window.end), fmt_dt(window.start)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    drop(stmt);

    let mut out = Vec::new();
    for (id, status, pickup, ret) in rows {
        let items = db::load_lines(conn, "loan_items", "loan_id", id)?
            .iter()
            .map(|l| (l.want, l.quantity))
            .collect();
        out.push(LoanIn {
            status,
            pickup: parse_dt(&pickup).unwrap_or_default(),
            return_at: parse_dt(&ret).unwrap_or_default(),
            items,
            allocations: allocations.remove(&id).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// All bookings, as demand inputs (their own rules; see
/// `aggregate_booking_demand`).
fn load_booking_demand(conn: &Connection) -> rusqlite::Result<Vec<BookingDemandIn>> {
    let mut stmt = conn.prepare(
        "SELECT status, room_id, start_date, start_time, duration_minutes, recurrence, interval_weeks, nth, until FROM bookings",
    )?;
    let rows = stmt.query_map([], |r| {
        let start_date: String = r.get(2)?;
        let start_time: String = r.get(3)?;
        let kind: String = r.get(5)?;
        let until: Option<String> = r.get(8)?;
        Ok(BookingDemandIn {
            status: r.get(0)?,
            room_id: r.get(1)?,
            rule: Rule {
                start_date: NaiveDate::parse_from_str(&start_date, "%Y-%m-%d").unwrap_or_default(),
                start_time: NaiveTime::parse_from_str(&start_time, "%H:%M").unwrap_or_default(),
                duration_minutes: r.get(4)?,
                recurrence: db::recurrence_from_db(&kind, r.get(6)?, r.get(7)?),
                until: until.and_then(|u| NaiveDate::parse_from_str(&u, "%Y-%m-%d").ok()),
            },
        })
    })?;
    rows.collect()
}

async fn utilisation(_: Staff, church: Church, Query(q): Query<ReportQuery>) -> ApiResult<Value> {
    let conn = church.conn();
    let settings = db::get_settings(&conn)?;
    let parse_date = |s: &str, what: &str| {
        NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_err(|_| ApiError::bad(format!("{what} date must look like 2026-01-31")))
    };
    let today = now(&conn).date();
    // Default: the last 12 months including today. `to` is exclusive.
    let to = match &q.to { Some(t) => parse_date(t, "End")?, None => today + Duration::days(1) };
    let from = match &q.from {
        Some(f) => parse_date(f, "Start")?,
        None => today.checked_sub_months(Months::new(12)).map_or(today, |d| d + Duration::days(1)),
    };
    let days = (to - from).num_days();
    if days <= 0 {
        return Err(ApiError::bad("The end date must be after the start date"));
    }
    if days > MAX_DAYS {
        return Err(ApiError::bad("A report can cover at most five years"));
    }
    let window = Span::new(from.and_time(NaiveTime::MIN), to.and_time(NaiveTime::MIN));
    let (start_min, end_min) = db::parse_report_hours(&settings.report_day_start, &settings.report_day_end).unwrap_or((480, 1320));
    let report_hours = ReportHours { start_min, end_min };

    let mut rooms = Vec::new();
    let mut room_names: HashMap<Id, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, name, bookable, capacity FROM rooms ORDER BY name")?;
        for row in stmt.query_map([], |r| {
            Ok(RoomIn { id: r.get(0)?, name: r.get(1)?, bookable: r.get(2)?, capacity: r.get(3)? })
        })? {
            let room = row?;
            room_names.insert(room.id, room.name.clone());
            rooms.push(room);
        }
    }
    let booked: HashSet<Id> = db::booked_events(&conn)?.keys().copied().collect();

    // Expected headcounts per approved-booking occurrence, for capacity pressure.
    let attendees: HashMap<Id, i64> = {
        let mut stmt = conn.prepare(
            "SELECT event_id, attendees FROM bookings
             WHERE status = 'approved' AND event_id IS NOT NULL AND attendees IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, i64>(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let samples: Vec<(Id, i64)> = db::expand_occurrences(&conn, &window)?
        .iter()
        .filter(|o| !o.cancelled)
        .filter_map(|o| attendees.get(&o.event_id).map(|n| (o.room_id, *n)))
        .collect();

    let occs = load_occs(&conn, &window, &booked)?;
    let room_reports = aggregate_rooms(&rooms, &occs, &window, report_hours, &samples);
    let groups = aggregate_groups(&occs, &window, &name_map(&conn, "groups")?);

    // The same-length period immediately before, rooms only (for change columns).
    let prev_window = Span::new(window.start - Duration::days(days), window.start);
    let prev_occs = load_occs(&conn, &prev_window, &booked)?;
    let previous: Vec<Value> = aggregate_rooms(&rooms, &prev_occs, &prev_window, report_hours, &[])
        .iter()
        .map(|r| json!({"room_id": r.room_id, "occurrences": r.occurrences, "booked_hours": r.booked_hours, "utilisation_pct": r.utilisation_pct}))
        .collect();

    // All rooms together, month by month.
    let mut monthly: BTreeMap<String, MonthBucket> = BTreeMap::new();
    for room in &room_reports {
        for m in &room.monthly {
            let e = monthly
                .entry(m.month.clone())
                .or_insert_with(|| MonthBucket { month: m.month.clone(), hours: 0.0, church_hours: 0.0, booking_hours: 0.0 });
            e.hours = r2(e.hours + m.hours);
            e.church_hours = r2(e.church_hours + m.church_hours);
            e.booking_hours = r2(e.booking_hours + m.booking_hours);
        }
    }

    let cat = db::load_catalog(&conn)?;
    let model_names = name_map(&conn, "equipment_types")?;
    let kind_names = name_map(&conn, "equipment_kinds")?;
    let stock_by_model: HashMap<Id, i64> = {
        let mut stmt = conn.prepare("SELECT type_id, SUM(quantity) FROM stock GROUP BY type_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, i64>(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let loans = load_loans(&conn, &window)?;
    let equip_out = aggregate_equipment_out(&loans, &window, &cat, &stock_by_model, &model_names, &kind_names);
    let inroom = aggregate_inroom_needs(&occs, &window, &model_names, &kind_names);
    let loan_demand = aggregate_loan_demand(&loans, &window, &cat, &model_names, &kind_names);
    let booking_demand = aggregate_booking_demand(&load_booking_demand(&conn)?, &window, &room_names);

    let totals = json!({
        "booked_hours": r2(room_reports.iter().map(|r| r.booked_hours).sum::<f64>()),
        "occurrences": room_reports.iter().map(|r| r.occurrences).sum::<i64>(),
        "rooms_used": room_reports.iter().filter(|r| r.occurrences > 0).count(),
        "loans_out": loans.iter().filter(|l| LOAN_OUT.contains(&l.status.as_str())).count(),
        "equipment_unit_days": r2(equip_out.iter().filter(|r| r.is_model).map(|r| r.unit_days).sum::<f64>()),
        "booking_requests": booking_demand.requests,
        "loan_requests": loan_demand.requests,
    });

    Ok(Json(json!({
        "church_name": settings.church_name,
        "generated_at": now(&conn),
        "from": from.format("%Y-%m-%d").to_string(),
        "to": to.format("%Y-%m-%d").to_string(),
        "days": days,
        "report_hours": {"start": settings.report_day_start, "end": settings.report_day_end},
        "totals": totals,
        "rooms": room_reports,
        "monthly": monthly.into_values().collect::<Vec<_>>(),
        "groups": groups,
        "equipment": {"out": equip_out, "in_room": inroom},
        "demand": {"bookings": booking_demand, "loans": loan_demand},
        "previous": {
            "from": prev_window.start.format("%Y-%m-%d").to_string(),
            "to": prev_window.end.format("%Y-%m-%d").to_string(),
            "rooms": previous,
        },
    })))
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/reports/utilisation", get(utilisation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recurrence::Recurrence;

    const HALL: Id = 1;
    const MICS: Id = 100;
    const VOCAL: Id = 101;
    const SM58: Id = 10;
    const E835: Id = 11;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }
    fn span(a: &str, b: &str) -> Span {
        Span::new(dt(a), dt(b))
    }
    /// January 2026, Monday 2026-01-05 included.
    fn jan() -> Span {
        span("2026-01-01 00:00", "2026-02-01 00:00")
    }
    fn hours() -> ReportHours {
        ReportHours { start_min: 8 * 60, end_min: 22 * 60 }
    }
    fn occ(a: &str, b: &str) -> OccIn {
        OccIn { room_id: HALL, span: span(a, b), cancelled: false, is_booking: false, group_id: None, needs: BTreeMap::new() }
    }
    fn hall(capacity: Option<i64>) -> RoomIn {
        RoomIn { id: HALL, name: "Main Hall".into(), bookable: true, capacity }
    }
    fn catalog() -> Catalog {
        let mut c = Catalog::default();
        c.kind_parent.insert(MICS, None);
        c.kind_parent.insert(VOCAL, Some(MICS));
        c.model_kind.insert(SM58, Some(VOCAL));
        c.model_kind.insert(E835, Some(VOCAL));
        c.lendable.insert(SM58);
        c.lendable.insert(E835);
        c
    }
    fn model_names() -> HashMap<Id, String> {
        HashMap::from([(SM58, "Shure SM58".into()), (E835, "Sennheiser e835".into())])
    }
    fn kind_names() -> HashMap<Id, String> {
        HashMap::from([(MICS, "Microphones".into()), (VOCAL, "Vocal mic".into())])
    }
    fn loan(status: &str, pickup: &str, ret: &str) -> LoanIn {
        LoanIn { status: status.into(), pickup: dt(pickup), return_at: dt(ret), items: vec![], allocations: vec![] }
    }

    #[test]
    fn overlaps_count_once_spans_clip_and_cancelled_dates_are_left_out() {
        let mut booking = occ("2026-01-05 10:00", "2026-01-05 13:00");
        booking.is_booking = true;
        let mut cancelled = occ("2026-01-06 09:00", "2026-01-06 10:00");
        cancelled.cancelled = true;
        let occs = vec![
            occ("2025-12-31 22:00", "2026-01-01 02:00"), // clipped to 2h, all outside report hours
            occ("2026-01-05 09:00", "2026-01-05 12:00"),
            booking,
            cancelled,
        ];
        let reports = aggregate_rooms(&[hall(Some(100))], &occs, &jan(), hours(), &[(HALL, 80), (HALL, 40)]);
        let r = &reports[0];
        assert_eq!(r.occurrences, 3);
        assert_eq!(r.cancelled_occurrences, 1);
        assert_eq!(r.booked_hours, 6.0, "2 clipped + the 09:00–13:00 union, not 3 + 3");
        assert_eq!(r.church_hours, 5.0);
        assert_eq!(r.booking_hours, 3.0);
        assert_eq!(r.hours_within_report_hours, 4.0);
        assert_eq!(r.available_hours, 31.0 * 14.0);
        assert_eq!(r.utilisation_pct, Some(0.9));
        assert_eq!(r.days_used, 2);
        assert_eq!(r.monthly.len(), 1);
        assert_eq!(r.monthly[0].hours, 6.0);
        // Mondays in Jan 2026: 5, 12, 19, 26 → one busy Monday 09:00 hour is 25%.
        assert_eq!(r.weekday_dates[0], 4);
        assert_eq!(r.heatmap[0][9], 25.0);
        assert_eq!(r.heatmap[0][14], 0.0);
        // Thursdays: 1, 8, 15, 22, 29 → the clipped 00:00 hour on 1 Jan is 20%.
        assert_eq!(r.heatmap[3][0], 20.0);
        assert_eq!(r.capacity_pressure.samples, 2);
        assert_eq!(r.capacity_pressure.avg_fill_pct, Some(60.0));
        assert_eq!(r.capacity_pressure.peak_fill_pct, Some(80.0));
        assert_eq!(r.capacity_pressure.near_full, 1);
    }

    #[test]
    fn overnight_and_multiday_spans_split_over_report_days() {
        assert_eq!(minutes_within_hours(&span("2026-01-05 20:00", "2026-01-06 10:00"), hours()), 240);
        assert_eq!(minutes_within_hours(&span("2026-01-05 12:00", "2026-01-07 12:00"), hours()), 600 + 840 + 240);
        assert_eq!(minutes_within_hours(&span("2026-01-05 00:00", "2026-01-06 00:00"), ReportHours { start_min: 0, end_min: 1440 }), 1440);
    }

    #[test]
    fn missing_capacity_gives_no_fill_figures() {
        let reports = aggregate_rooms(&[hall(None)], &[occ("2026-01-05 09:00", "2026-01-05 10:00")], &jan(), hours(), &[(HALL, 50)]);
        assert_eq!(reports[0].capacity_pressure.samples, 0);
        assert_eq!(reports[0].capacity_pressure.avg_fill_pct, None);
    }

    #[test]
    fn declined_bookings_are_demand_not_room_use_and_recurrence_expands() {
        let weekly = Rule {
            start_date: NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
            start_time: NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
            duration_minutes: 120,
            recurrence: Recurrence::Weekly { interval: 1 },
            until: Some(NaiveDate::from_ymd_opt(2026, 1, 26).unwrap()),
        };
        let bookings = vec![
            BookingDemandIn { status: "declined".into(), room_id: HALL, rule: weekly },
            BookingDemandIn {
                status: "approved".into(),
                room_id: HALL,
                rule: Rule {
                    start_date: NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
                    start_time: NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
                    duration_minutes: 60,
                    recurrence: Recurrence::None,
                    until: None,
                },
            },
        ];
        let demand = aggregate_booking_demand(&bookings, &jan(), &HashMap::from([(HALL, "Main Hall".into())]));
        assert_eq!(demand.requests, 1, "the March booking is not demand for January");
        assert_eq!(demand.by_status["declined"].occurrences, 4);
        assert_eq!(demand.by_status["declined"].hours, 8.0);
        assert_eq!(demand.by_status["approved"].requests, 0);
        assert_eq!(demand.by_room_declined["Main Hall"], 8.0);
    }

    #[test]
    fn returned_loans_count_pending_do_not_and_kinds_roll_up_once_per_level() {
        let mut returned = loan("returned", "2026-01-03 09:00", "2026-01-05 09:00");
        returned.allocations = vec![(HALL, SM58, 2), (2, E835, 1)];
        let mut pending = loan("pending", "2026-01-03 09:00", "2026-01-05 09:00");
        pending.allocations = vec![(HALL, SM58, 5)];
        let mut clipped = loan("collected", "2025-12-31 00:00", "2026-01-02 00:00");
        clipped.allocations = vec![(HALL, SM58, 1)];
        let stock = HashMap::from([(SM58, 6), (E835, 2)]);
        let rows = aggregate_equipment_out(&[returned, pending, clipped], &jan(), &catalog(), &stock, &model_names(), &kind_names());
        let by_name: HashMap<&str, &EquipRow> = rows.iter().map(|r| (r.name.as_str(), r)).collect();
        // 2 units × 2 days, plus 1 unit for the clipped day inside January.
        assert_eq!(by_name["Shure SM58"].unit_days, 5.0);
        assert_eq!(by_name["Shure SM58"].loans, 2);
        assert_eq!(by_name["Shure SM58"].utilisation_pct, Some(2.7));
        assert_eq!(by_name["Sennheiser e835"].unit_days, 2.0);
        assert_eq!(by_name["Vocal mic"].unit_days, 7.0);
        assert_eq!(by_name["Vocal mic"].stock, 8);
        assert_eq!(by_name["Microphones"].unit_days, 7.0);
        // Tree order: parent kinds before their models.
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert!(names.iter().position(|n| *n == "Microphones").unwrap() < names.iter().position(|n| *n == "Shure SM58").unwrap());
    }

    #[test]
    fn equipment_with_no_stock_has_no_utilisation_percentage() {
        let mut returned = loan("returned", "2026-01-03 09:00", "2026-01-04 09:00");
        returned.allocations = vec![(HALL, SM58, 1)];
        let rows = aggregate_equipment_out(&[returned], &jan(), &catalog(), &HashMap::new(), &model_names(), &kind_names());
        let sm58 = rows.iter().find(|r| r.name == "Shure SM58").unwrap();
        assert_eq!(sm58.stock, 0);
        assert_eq!(sm58.unit_days, 1.0);
        assert_eq!(sm58.utilisation_pct, None);
    }

    #[test]
    fn inroom_needs_are_quantity_hours_and_skip_cancelled_dates() {
        let mut live = occ("2026-01-05 09:00", "2026-01-05 11:00");
        live.needs = BTreeMap::from([(Want::Kind(VOCAL), 5), (Want::Model(SM58), 1)]);
        let mut cancelled = occ("2026-01-12 09:00", "2026-01-12 11:00");
        cancelled.cancelled = true;
        cancelled.needs = live.needs.clone();
        let rows = aggregate_inroom_needs(&[live, cancelled], &jan(), &model_names(), &kind_names());
        assert_eq!(rows[0].name, "Vocal mic (any)");
        assert_eq!(rows[0].quantity_hours, 10.0);
        assert_eq!(rows[0].occurrences, 1);
        assert_eq!(rows[1].quantity_hours, 2.0);
    }

    #[test]
    fn loan_demand_shows_declined_quantities_and_what_was_given_less() {
        let mut declined = loan("declined", "2026-01-10 09:00", "2026-01-12 09:00");
        declined.items = vec![(Want::Kind(VOCAL), 4), (Want::Model(E835), 1)];
        let mut returned = loan("returned", "2026-01-10 09:00", "2026-01-12 09:00");
        returned.items = vec![(Want::Kind(VOCAL), 4), (Want::Model(SM58), 2)];
        // The SM58 line takes 2 first; the 1 SM58 left plus 1 e835 leave the kind line 2 short.
        returned.allocations = vec![(HALL, SM58, 3), (HALL, E835, 1)];
        let mut cancelled = loan("cancelled", "2026-01-10 09:00", "2026-01-12 09:00");
        cancelled.items = vec![(Want::Kind(VOCAL), 9)];
        let demand = aggregate_loan_demand(&[declined, returned, cancelled], &jan(), &catalog(), &model_names(), &kind_names());
        assert_eq!(demand.requests, 3);
        assert_eq!(demand.by_status["declined"], 1);
        assert_eq!(demand.partly_filled_loans, 1);
        assert_eq!(demand.declined_items[0].name, "Vocal mic (any)");
        assert_eq!(demand.declined_items[0].quantity, 4, "the cancelled loan's 9 are not counted as unmet");
        assert_eq!(demand.shortfall_items.len(), 1);
        assert_eq!(demand.shortfall_items[0].quantity, 2);
    }
}
