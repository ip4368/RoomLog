# Room booking: design

Status: v1 built. This records why it works the way it does.

## The problem it solves

Before RoomLog:

1. The organiser checks a read-only Google Sheet for availability.
2. The organiser emails church staff.
3. Staff reply yes/no, and are meant to mark it on the sheet as well.

Double bookings happened at step 3. Saying yes and recording the booking were two separate
manual steps, and the second one got forgotten. The sheet then showed the room as free, and
the next person who asked was also told yes. Nothing was racing; the record was just out of
date.

**Fix:** approving a booking *is* recording it, so there's no second step to forget. The
public calendar (`/rooms`) reads the same data, so it can't fall behind.

## Decisions (2026-11-17)

| Question | Decision |
|---|---|
| Logins | **Separate staff accounts** with roles: *admin* (users, settings, everything), *bookings* (church office: decide room bookings), *av* (equipment, stock, loans). The approver's name is recorded on each decision. |
| Public calendar | Church events are shown **by name**. External bookings show "Booked" unless the organiser opts in to showing their event name. |
| Who can book | **Anyone** can submit a request; a staff member **always** approves. Nothing auto-approves. |
| Time boundaries | **Arbitrary, minute-precise** start and end. There's no fixed turnaround gap: the booking blocks exactly the times requested, and organisers include set-up and pack-down. Back-to-back bookings don't clash. One-off bookings can run overnight or over several days (up to 7). |
| Migrating the sheet | About 100 future bookings, so **no CSV import**. Staff enter them with *+ New booking → Save & approve*. |

## Key design choice: an approved booking becomes a church event

RoomLog already modelled "something happening in a room at a time, needing some equipment":
the `events` table, with recurrence, per-date cancellation (`occurrence_overrides`) and
equipment needs (`event_needs`). The loan engine, the schedule and the "who to ask"
negotiation are all built on it.

So a booking is a **request** with its own lifecycle (`bookings` table). Approving it
**creates an `events` row** linked by `bookings.event_id`. That gets us all of this without
new code:

* The room shows as busy, both on the schedule and in conflict checks for later requests.
* The equipment the booking needs in that room is protected from external loans.
* If a loan is short, the AV team is told to ask that hirer to manage with less, the same
  way they'd ask a regular group. That's why approval offers to create a group from the
  organiser's details.
* Single dates can be cancelled (holidays, or the dates skipped because they clashed).

The other option was a separate occupancy source that the engine also reads. That would have
duplicated recurrence and override logic, and made "what's in this room?" a two-place
question. Rejected.

Consequences, all handled:

* Taking a booking off approved (cancelled, or back to pending) deletes its event. Its needs
  and overrides go with it by cascade.
* A booked event can't be deleted from the Church events page ("cancel the booking instead"),
  so the booking and the event can't disagree. It *can* be edited there, and the organiser's
  status page shows the live event's times.

## Clash rules (`src/clash.rs`, pure and unit-tested)

* A room holds one thing at a time. A clash is any non-cancelled occurrence in the same room
  overlapping the requested occurrence, using half-open intervals `[start, end)`.
* Repeating requests are expanded in full (they must end within a year). Clashes are
  reported **per date**, so staff can approve and skip just those dates.
* Pending requests don't block, matching loans — with one exception: a waitlist
  hold (below). Staff see **competing pending requests** for the same room and time,
  and whichever is approved first wins, unless the time is on offer to the waitlist
  (or claimed by a waiter and still to be decided), when approval refuses unless
  staff deliberately use *Approve anyway*.
* **Approval re-checks clashes inside the same database lock as the write**, so two staff
  approving overlapping requests at once can't both succeed. The only ways to double-book are
  explicit: *Approve anyway*, or saving an overlapping church event, which succeeds but shows
  the clashing dates.

## Equipment

* The booking form lists the equipment that lives in the chosen room, installed gear
  included. The organiser says what they'll use and can ask for AV help. On approval these
  become the event's needs.
* While a booking is pending, its detail page shows any **approved loan it would leave
  short** (`engine::check_allocation` with and without the booking), so the office can talk
  to the AV team first.

## Calendar (2026-11-29)

`/rooms` (public) and `/admin/calendar` (staff) are one calendar (`static/calendar.js`) with
day, week (rooms × days), room (one room's week), month and list views.

* The public version reads `/api/public/availability` as before: busy times only, no pending
  requests, the same title rules. A time on offer to the waitlist shows as "Booked".
* Staff read `/api/calendar`: every room, church events (with `booking_id` for approved
  bookings, and cancelled dates marked), **pending requests expanded to their dates** and
  flagged `clash` (overlaps something not cancelled in the room) or `competing` (overlaps
  another pending request), and loans in the period. This is the "check it at a glance" view
  the bookings list couldn't give: a request is seen next to what it would collide with.
* Times are church-local wall-clock times throughout. The browser handles them as UTC
  milliseconds so its own time zone and DST never move anything, and the "now" line uses
  the server's clock (the church's time zone), returned as `now`.
* Colour means **room** (assigned in id order, bookable rooms first, so the public and staff
  calendars agree); the fill means the kind of entry (solid event, light booking, hatched
  request). Red is kept for clashes and the "now" line.
* Choosing a time on the calendar opens the normal booking form prefilled
  (`?room=&start=&end=`), so all the validation and clash checks stay in one place.

## Waitlist

`src/waitlist.rs`, migration 12 (`booking_waitlist`). For when the answer right now
would be "the room is taken": an organiser joins a queue for **one** date and time
(never a series) with their name, email, group and notes (plus phone, if they want
WhatsApp updates), and gets a status link like a booking's to see their place and to
leave. One organiser (by email, or phone without one) can hold one active entry for
the exact room and time; joining a time that is free points them at booking it.
Their equipment needs, AV help and public-calendar choices are kept too, and
carried onto the booking a claim makes.

* The queue is FIFO (`created_at`, `id`). Staff with the bookings role see it under
  **Waitlist**, can remove entries, and can promote someone by hand: offer them the
  room now (the usual claim window, possibly out of turn), or make their pending
  booking at once when staff have already heard they want it.
* When a booking is declined or cancelled (in the same transaction, from
  `bookings::set_status` — also when an event is deleted or one of its dates is
  cancelled), the first waiter whose time is now free is **offered** it for
  **24 hours** and told the same way as a booking decision (a WhatsApp message if
  they asked for updates, and their status page either way; there is no email).
  **Claiming** creates an ordinary `pending` booking for the office to approve as
  usual, clash checks and all. Declining, leaving, being removed, or letting the
  offer expire offers it to the next waiter. Offers lapse lazily on waitlist
  requests, in the daily clean-up, and in a background pass every few minutes.
* Nobody can jump the queue. A public request for **one date** that is taken —
  occupied, on offer to a waiter, or claimed by a waiter whose booking is still
  to be decided — joins the waitlist behind everyone already waiting instead of
  becoming a competing pending booking (the response and the form both say so,
  and the link it returns is the waitlist one). A live offer shows as "Booked"
  on the public calendar and in availability checks. Approving any booking over
  a live offer, or over another waiter's undecided claim, is refused unless
  staff use *Approve anyway*; the claimed booking itself approves as usual.
  If staff do approve someone else anyway, the offered waiter goes back to
  waiting in their original place rather than losing their turn.
  A repeating request can't go on a single-date waitlist, so it stays a pending
  request as before (the office can approve its free dates) — but the approval
  guard still stops it taking a held date. At most one offer is live among
  entries whose times overlap in a room, and a claimed entry whose booking is
  still pending holds back the next offer until that booking is decided
  (declining or cancelling it then offers the slot on, approving it occupies
  the room as usual). The hold is not a church event, so equipment loan
  availability is unchanged.

## Data model

See migration 2 in `src/db.rs`: `rooms.bookable/capacity/public_notes`, `bookings`
(the request, its rule in the same shape as `events`, contact details, decision and
`event_id`) and `booking_needs`. Migration 1 added `users` and user-linked `sessions`.
Migration 12 adds `booking_waitlist`; migration 13 adds its AV/public-calendar
flags and `booking_waitlist_needs` (see "Waitlist" above).
Upgrades are automatic: the first start creates an `admin` account from the old
`ADMIN_PASSWORD`.

## Next

1. **iCal feed per room** (`/rooms/{id}.ics`) so staff can subscribe in Google Calendar.
2. **Email notifications** via SMTP settings: new request → office; decision → organiser.
   The status link covers this for now.
3. **Linked equipment loans** for gear that isn't in the booked room: create a loan request
   (pickup = booking start, location = room) that goes through the normal AV approval flow.
4. Optional per-room minimum gap between bookings, if the office finds they want one after
   all (currently organisers include it in their times).
