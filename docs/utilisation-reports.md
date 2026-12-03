# Utilisation reports: design

Status: v1 built (`src/reports.rs`, `/admin/reports`). This records what the
figures mean, so a number quoted at a leaders' meeting or an ACM cannot
silently mean something else.

## The problem it solves

RoomLog knows every church event, approved room booking and equipment loan,
but until now there was no way to answer two ordinary leadership questions
from that record:

1. **Do we have enough space?** Which rooms are full, at what times, and is
   use growing?
2. **Should we buy this equipment?** How much is the gear we own actually
   used, and how often was something asked for and not given?

The Reports page turns the existing history into charts and tables for any
period. Staff print it (Print → PDF) or download its tables as CSV to share
with leaders and congregants.

## Decisions

| Question | Decision |
|---|---|
| Audience | **Staff only.** Any signed-in staff account can view reports (as elsewhere in the console, roles gate changes, not viewing). There is no public page; sharing is by print/PDF and CSV. |
| Personal data | **None.** Aggregation is server-side and the API returns counts and room, equipment and group names only: no organiser names, event titles, contacts or notes are read. Depersonalised requests still count — removing a person's details keeps the room and equipment record precisely so usage reports stay correct (see `docs/gdpr-plan.md`). |
| Charting | **Hand-rendered** inline SVG and CSS bars in the existing vanilla JS. No new dependency and no external requests, keeping the no-CDN rule. Every chart is paired with the same numbers in a table. |
| Report output | The page itself, printed. Browser print (with the existing print styles) is the PDF route; there is no server-side PDF generation and no saved report snapshots — the printed copy is the frozen record. |

## Definitions

The period is a half-open range of church-local dates, `[from, to)`: `from`
is the first day counted and the day before `to` is the last. The page's
"To" box shows that last included day. A report covers at most five years,
which bounds the expansion of open-ended recurring events.

### Rooms

* Occurrences come from one stream: church events, which approved room
  bookings have already been materialised into (see `docs/room-booking.md`).
  The split into *church events* and *room bookings* uses the booking link.
  Cancelled dates (`occurrence_overrides`) are excluded from use and counted
  separately.
* **Booked hours** are the *union* of a room's occurrence spans clipped to
  the period. Overlapping or forced double-bookings (`Approve anyway`)
  count once, and an event that crosses a period edge or midnight only
  counts the part inside.
* **Utilisation** needs a denominator, and RoomLog has no opening hours.
  Settings therefore has *report hours* (default **08:00–22:00**, every
  day; stored as the `report_day_start` / `report_day_end` settings, the
  end may be `24:00`). Utilisation = booked minutes that fall inside the
  report hours of each day ÷ report hours in the period. Booked time
  outside report hours (an overnight vigil) counts in booked hours but not
  in the percentage. Per-room or per-weekday hours are deliberately not in
  v1: one stated denominator is easier to explain and compare.
* **Church/booking hours** are each unioned within their own class. Where a
  church event and a booking were forced into the same slot, the two can
  add up to slightly more than booked hours; normally they sum exactly.
* **When rooms are busy** (the heatmap) is, per weekday and hour, the share
  of dates with that weekday in the period on which the room's unioned busy
  time touched that hour at any point. A 09:30–10:15 meeting marks both the
  09:00 and 10:00 cells.
* **How full** uses the expected headcount organisers gave when booking
  (`bookings.attendees`) against the room's current capacity, per
  approved-booking occurrence, only where both are recorded; the sample
  size is always shown. Church events record no attendance.
* **Use by group** sums each occurrence's clipped duration under its
  regular group (or "No regular group"). Unlike room totals this is a sum,
  not a union, so forced overlaps count for both groups involved.

### Equipment

Two different questions, never merged:

* **Out on loan**, from concrete allocations on loans with status
  `approved`, `collected` or `returned` (pending, declined and cancelled
  loans never had gear held for them). *Unit-days* are units × days from
  pick-up to due return, clipped to the period; the turnaround buffer is
  not counted. Utilisation = unit-minutes ÷ (current stock × minutes in
  the period). Rows exist per model and as a rollup per kind; each unit
  counts once per level (its model, then each ancestor kind), so sibling
  kinds don't double-count. Overdue collected loans count to their due
  return, not beyond: there is no recorded actual return time.
* **Needed in the room**, from each occurrence's effective needs (after
  "manage with less" overrides), as *quantity-hours*: quantity × clipped
  event hours, grouped by the kind or model as asked for. A kind-level
  need ("any vocal mic × 5") is not attributed to particular models,
  because nothing records which models were actually used in the room.

### Demand

Requests *for dates in the period*, by their current status:

* Bookings are expanded from the booking's own rule, which survives even
  after a cancelled or un-approved booking's event has been deleted.
  "Hours asked for" therefore shows what was requested, while the Rooms
  section shows what is on the calendar; where staff edited an approved
  booking's event, the two can differ.
* Loans overlapping the period are counted by status. Declined quantities
  come from the declined loans' request lines (cancelled loans are
  excluded: cancellation is usually the organiser's own change of mind).
  *Given less* compares each approved/collected/returned loan's lines with
  its allocations via `engine::match_allocation`.

Declined requests carry no recorded reason, so demand figures are never
labelled "turned away". One known hole: "manage with less" agreements are
deleted when the loan they made possible is returned, declined or
cancelled, so historical compromises of that kind cannot be reconstructed.
The page says so where it shows the demand figures.

## Reading the figures

* A single utilisation percentage mostly measures how many quiet weekday
  hours a room has. For "do we need more space?", lead with the heatmap
  (are the times people actually want saturated?), the expected-fill
  figures, and declined booking hours per room — in that order.
* For an equipment purchase, lead with *needed in the room* (reliance
  every week), then unit-days out on loan, then "given less" and declined
  quantities. A model at 3% of all hours can still be the thing every
  Sunday depends on.
* Compare like with like: the previous-period columns use the same-length
  period immediately before, with the same report hours. Church use is
  seasonal (terms, Christmas, summer), so a year-over-year period (the
  "Previous calendar year" preset against the equivalent custom range) is
  usually fairer than adjacent months.

### Worked example

January has 31 days, so at 08:00–22:00 a room has 434 report hours. A hall
with a 3-hour service every Sunday (4 in the month), one 2-hour external
booking and a forced overlap of 1 hour between two other meetings has
booked hours = 12 + 2 + (those meetings' union, overlap counted once). If
all of it falls inside 08:00–22:00, its utilisation is that total ÷ 434 —
a small percentage that says nothing about its Sunday mornings being
completely full, which the heatmap's Sunday 09:00–12:00 cells (100%) show
at once.

## Caveats (also printed on the report)

* Figures are computed from the records **as they now stand**: editing a
  recurring event rewrites its past, deleting a request removes it, and
  current stock and capacities are applied to earlier periods. Nothing is
  historised. Save the printed copy when a meeting needs the numbers as
  they were.
* **Booked is not attended.** There is no attendance, no-show, actual
  collection or actual return data; loan times are the times asked for.
* Use that predates RoomLog, or was arranged without being recorded, is
  invisible. Early periods will understate use while a church is still
  moving its bookings into RoomLog.

## How it is built

`src/reports.rs` splits pure aggregation (`aggregate_rooms`,
`aggregate_groups`, `aggregate_equipment_out`, `aggregate_inroom_needs`,
`aggregate_booking_demand`, `aggregate_loan_demand` — plain inputs in,
serialisable numbers out, unit-tested in the same file) from one thin
handler. The handler expands occurrences with `db::expand_occurrences`
(the same path the schedule uses, so overrides are already applied),
drops titles immediately, and answers
`GET /api/reports/utilisation?from=&to=` for any signed-in staff account.
It also aggregates the previous equal-length period for the room change
columns. The page (`pageReports` in `static/app.js`) is period presets
(last 12 months, previous calendar year, year to date, last 90 days,
custom), KPI cards, room bars in the calendar's room colours, a monthly
stacked-bar trend, one room's heatmap at a time, equipment and demand
sections, per-table CSV generated client-side from the same JSON, and the
caveats. No schema migration: report hours live in the `settings` table,
and older clients that don't send them leave them unchanged.

## Not in scope (candidates for later)

* **Recording what the figures can't yet know**: actual collected/returned
  timestamps, attendance or a "did it happen?" mark, a shortage snapshot
  taken at decision time (so "manage with less" history survives), stock
  and capacity history, and equipment purchase price/date for cost-per-use.
  Each needs a small change at the point the fact is known; none can be
  backfilled honestly.
* Per-room or per-weekday report hours; cross-church rollups (each church's
  database reports on itself); saved/frozen report snapshots in the
  database; scheduled or emailed reports; a public aggregate page (would
  need small-count suppression rules first).
