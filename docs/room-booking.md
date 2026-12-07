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
* Pending requests don't block, matching loans. Staff see **competing pending requests** for
  the same room and time, and whichever is approved first wins.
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
  requests, the same title rules.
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

## Waitlist (2026-12-06)

`src/waitlist.rs`, migrations 12 (`waitlist`) and 13 (the whole request: `waitlist_needs` and the
extra columns; it rebuilds the table, as SQLite can't add a CHECK in place). For one room at one
time (a single date, at most 24 hours) that's taken by an approved booking, a church event, or
a time held for another waiter.

| Question | Decision |
|---|---|
| How do people join? | By sending the booking form (2026-12-07). A public request for a single date of at most 24 hours whose time is taken joins the waitlist instead of becoming a pending request (`bookings::waits`); there's no separate button or endpoint. Such a request would almost certainly be declined, and the old way let it compete with the waiters. *Check availability* says it will join the waitlist, and the submit button reads *Join the waitlist*. Repeating requests still go to the office, which can approve the free dates, as do one-off requests over a day long (the waitlist is for single dates) and bookings staff enter. An organiser editing an existing request isn't moved to the waitlist. |
| What does a place keep? | The whole request: event name, contact, organisation, number of people, equipment (`waitlist_needs`), AV help, public-title choice, notes, WhatsApp opt-in. Claiming makes exactly that request. If the room no longer has equipment they asked for, it's left off with a note to the office rather than blocking the claim. |
| Reports | A place never offered the room (`offered_at` null, and it expired, they left or staff removed them) counts as turned away because the room was taken, with its hours, alongside requests declined for that reason. One offered the time is counted by what happened next. |
| What is "the queue"? | Per room, entries ordered by id (join order). A waiter's place counts the active entries at overlapping times that joined earlier, plus anyone holding an offer for an overlapping time. |
| Duplicates | One active (`waiting`/`offered`) place per room, start, end and person: their email (case-insensitive), or their phone if they gave no email, as booking requests need one or the other. A partial unique index backs up the check, so racing requests can't both get in. |
| What triggers an offer? | A booking declined or cancelled (in `set_status`, same transaction), an offer ending (declined, lapsed, left, removed), and anything else that changes what's in the room (`waitlist::room_changed`, same transaction): a church event added, moved, deleted, or a date of it cancelled or restored; a booking approved; a request deleted (a claimed one held its time). The freed dates are offered, first come first served, to waiters whose slot overlaps them and is now **wholly** free. A waiter whose slot is still partly taken is skipped, and a later waiter whose slot is free can be offered theirs. |
| What holds a slot? | An open offer that hasn't lapsed, or a claimed one whose booking is still pending (`waitlist::holds`). A held time counts as taken everywhere a booking is checked: the public check and availability ("Held for someone on the waitlist", without saying whose), joining the waitlist (newcomers queue behind), approval (refused unless forced or skipping the clashing dates) and the clash warning for church events. Otherwise a newcomer's request could be approved inside the claim window, before the waiter has a booking to compete with. The claimed booking isn't held against itself. Pending requests from outside the waitlist still don't hold anything. Declining the claimed booking releases it to the next waiter. If staff force something into an offered time anyway (approval with *force*, or a church event, which never fails on a clash), the offer is withdrawn and the waiter goes back to waiting in the same place; they're told on WhatsApp if they opted in. The sweep does the same for an offer whose time was taken, rather than lapsing it. |
| Claim window | 24 hours, or until the slot starts if sooner. |
| Claiming | Re-checks the room. If it's free, a normal pending booking is created (organisation = group, title = event name, group or name) and the office is notified as for a new request. If the room was taken again, the offer is withdrawn and they keep their place. |
| Staff "promote" | Offers the slot now, out of turn, with the staff name recorded. Refused while the slot is taken or held for someone else (remove them first). Anything else would quietly break an offer already made. Since freed time is offered to the first in line straight away, this is mostly for overlapping places, where a later waiter's slot is free but an earlier one's isn't. |
| Expiry | `waitlist::sweep` lapses due offers and passes them on, and expires places whose date has come. It writes only when something is due. It runs on every waitlist request, every minute for open churches and churches known to have open offers (`waitlist::start`), and from the daily clean-up's `if_due`. |
| Notifications | WhatsApp to the waiter if they opted in, like booking decisions: offered, offer lapsed, offer withdrawn because the time was taken again, removed by staff. The status link always shows the current state. RoomLog doesn't send email yet. |
| Personal data | Visible only to Room bookings staff. Organisers correct, download and delete their details from the status link. Data requests find and erase places (journaled as `delete-waitlist`). The clean-up deletes places whose date ended longer ago than the retention setting. A room with people waiting can't be deleted (its places would go with it). |

## Data model

See migration 2 in `src/db.rs`: `rooms.bookable/capacity/public_notes`, `bookings`
(the request, its rule in the same shape as `events`, contact details, decision and
`event_id`) and `booking_needs`. Migration 1 added `users` and user-linked `sessions`.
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
