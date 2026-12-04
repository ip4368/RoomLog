# Utilisation reports: design

Status: v1 built (migrations 9 to 11). This records why it works the way it does.

## The problem it solves

RoomLog knows what's booked, but nobody could say how well the rooms and equipment are used.
The church wants numbers it can show congregants and leaders: do we have enough space, and is
buying more equipment justified? Leaders asking "do we need another room?" or "why another four
wireless mics?" want evidence, not impressions.

## Decisions (2026-12-03)

| Question | Decision |
|---|---|
| What "utilisation" is measured against | **Opening hours.** Against 24 hours a day every room looks empty. The church sets its hours (Settings, default `Daily 08:00-22:00`), and a room can have its own (Rooms page), e.g. a chapel only open on Sundays, or `Closed` for a store room. |
| Who sees reports | **All staff**, on a dashboard (**Reports**). It's shared as a **printable report** (print / save as PDF from the browser) and **CSV** files. No public page. |
| Expected attendance on church events | **Out of scope for now.** Room size against attendance uses room bookings, which already ask how many people are coming. |

## Key design choice: freeze history as it happens

Church events are *rules* ("every Sunday 10:00 in the Hall"). The calendar works out the
dates from today's rules, which is right for the future and wrong for the past:

* **Cancelling a booking deletes its event**, so months of use it already had disappear.
* **Editing an event** (a new room or time) rewrites every past date as if it had always been so.
* **Deleting an event or a room** deletes its history.
* Overrides ("manage with less" for a loan) are removed when the loan ends.

So each occurrence is **frozen into `usage` once it has ended** (`src/usage.rs`), with its room,
group, booking, attendees, whether it was cancelled, and the equipment it had and usually needs
(`usage_needs`). It's recorded:

* by the daily clean-up (`maintenance::run`);
* **just before anything that would rewrite the past**: cancelling or reopening an approved
  booking, editing or deleting a church event, deleting a room, and closing a loan whose
  groups agreed to manage with less;
* not when a report is opened: a report adds what has ended since, in a transaction it rolls
  back, so reading never writes (a cluster node without a lease still answers reads). Before
  the first daily clean-up after upgrading, a report reconstructs only its own period.

`usage_recorded_until` (a setting) is how far recording has got. The daily clean-up only writes
when something has ended, so a quiet church still isn't copied to replicas every day. Recording
before a change always moves it up to now: otherwise the changed rules' dates in the quiet gap
would later be recorded as if they had happened.

* **Correcting one date** (cancelling it afterwards, a reduced need, or undoing either) updates
  that date's record: staff marking a no-show is a correction, not a rewrite.
* **History from before recording began** is worked out from the rules as they are now (up to
  five years back) and marked `reconstructed`, as are all the past dates of events entered
  after the fact (e.g. typing in a regular group that started in January). Reports say so.
* `usage` has **no foreign keys**: history outlives the room, event, group and booking it came
  from. A removed room appears in reports under the name it had.

The other option was an audit log of rule changes, replayed to rebuild the past. That makes
every report a replay and every bug a wrong history. Rejected.

## Other things recorded

* **Why a booking was declined** (`bookings.decline_reason`): `room_taken`, `unsuitable` or
  `other`. Staff choose it when declining (it starts as *room taken* if dates clash). A decline
  without one (a WhatsApp vote, an older app) is `room_taken` if some dates clash, else unsaid.
  Requests turned away because the room was taken are *unmet demand for space*.
* **What wasn't free when a loan was asked for** (`loan_shortfalls`): the engine's shortfall
  per line when the request is made, and again if its dates or items change while pending. This
  is the purchase evidence: demand measured before anyone negotiated it away.

## What the reports show

### Rooms (`GET /api/reports/rooms?from=&to=`)

All figures are per room, so the dashboard can add up any selection without asking again.

* **Share of opening hours booked**: busy time within opening hours ÷ open time. Overlapping
  bookings count once. Time booked outside opening hours is shown separately, not added.
* **Heatmap**: weekday × hour, the share of open time booked. This is the "do we have enough
  space" picture: an average of 30% can hide Sunday 10:00–12:00 being full.
* **When there was no room free**: for each room size (seats N+, from the rooms' capacities,
  and "any room"), the hours within the church's opening hours when every bookable room that
  big was booked or closed, and on how many days. Rooms without a capacity only count towards
  "any room".
* **Room size**: attendees against capacity for room bookings that said, in four bands
  (under a quarter, to half, to full, over capacity).
* **Booking requests** with dates in the period (including regular ones that began earlier),
  by outcome, and declines by reason, with the hours asked for in rooms already taken.

### Equipment (`GET /api/reports/equipment?from=&to=`)

For every kind and model, in tree order:

* **Most in use at once**: what church events and bookings had (after "manage with less") plus
  what went out on loans (approved, collected or returned), at the busiest moment.
* **Most asked for at once**: what events usually need plus what loans asked for (unless the
  organiser cancelled), at the busiest moment; and **on how many days that went over stock**.
* Per week (periods up to four months) or month, for the trend.
* Loan shortfalls when asked, and dates groups managed with less.

A line counts towards its own node **and every kind above it**, never below: "any vocal mic" is
demand for Vocal mic and Microphones, but not for Wireless vocal mic, since a wired mic would
have done. So a kind's figure can be higher than the sum of its models'. Demand is church-wide
against total stock: it answers "do we own enough?", not "is it in the right room?".

Stock is **today's** stock: buying more changes how last year looks against it. Recording stock
changes is listed under "Next".

### CSV (`GET /api/reports/usage.csv?from=&to=`)

One row per recorded occurrence: date, times, hours, room, church event or room booking, group,
attendees, cancelled, reconstructed, equipment. Cells that a spreadsheet would read as a formula
are prefixed with `'`. The dashboard also downloads the room and equipment summaries as CSV,
built in the browser from what it shows.

## Caveat shown on every report

RoomLog knows what was **booked**, not who came. A booking that wasn't used counts unless its
date was cancelled.

## Privacy

`usage` holds ids, times and counts: no titles, names or contact details. A group's or room's
name is looked up when a report is made. Depersonalising or erasing a booking leaves its usage
(times and attendee count) as anonymous history; nothing in it identifies the organiser. It isn't
covered by the organiser retention period, for that reason.

## The dashboard (`/admin/reports`, `static/reports.js`)

* One row of filters above everything: period (last 4 weeks, 3 months, 12 months, this year,
  last year, custom) and rooms. The URL keeps them, so a view can be bookmarked.
* Rooms: headline share booked (compared with the period before, when it had data), busiest
  hour, requests turned away, time outside opening hours; then the heatmap, rooms side by side
  (choose one to see just that room), month by month, "no room free", room size and requests.
* Equipment: items asked for beyond stock, loan requests and shortfalls, managing with less,
  unused models; a table of the tree with a sparkline each, and a detail chart for the chosen
  item (most asked for and most in use, against what we own).
* Charts are plain HTML/CSS and SVG, no library. Colours are validated for colour-blind readers
  in light and dark mode; every chart has a hover/focus tooltip and a table view.
* **Print** shows both tabs with a title, the period and the caveat, without the controls.

## Next

1. **Stock history**, so equipment is compared with what was owned at the time.
2. **Looking ahead**: how full the next few months already are, from the live schedule.
3. Expected attendance for church events (decided out of scope for now).
4. A monthly summary sent to leaders.
