# Model privacy notices (Articles 13–14)

Short-form notices ship in the app (Privacy page + form footers). Each church
must set **Settings → Privacy contact** and confirm the bracketed choices.
The texts below are the long-form source; keep app text consistent with them.
Controller identity and contact must never be left as placeholders in live use.

## 1. Public booking / loan forms (Article 13, from the organiser)

> [Church name] (“we”) uses the name, organisation, email/phone, event and
> timing details you give us to consider and manage your room booking /
> equipment loan, and to contact you about it. Our legal basis is
> [contract / legitimate interests — church to confirm]. Because a booking
> links you to a church, it can reveal religious belief; our condition for
> that is [church to confirm].
> Staff who manage bookings/loans can see your details. Your event title is
> shown on the public busy-times page **only if you tick “show the event
> name”** (otherwise it shows as “Booked”); church-run events marked private
> are also shown as “Booked”. If you tick WhatsApp updates, we will message
> that number about this request via WhatsApp (Meta) — you can change this
> any time from your status link without cancelling. We keep completed
> requests as described in our retention schedule [link/period], then remove
> your contact details. You can ask to see, correct, erase, restrict, or
> object to our use of your details via [privacy contact], and complain to
> [supervisory authority]. The status link we give you is a private key to
> your request — keep it safe; anyone with the link can view and cancel it.
> Please don't include health, safeguarding, or other sensitive details in
> the notes box.

## 2. Hosted sign-up (operator as controller for account data)

> [Operator legal name] uses your church name, your name, email, username,
> and time zone [and establishment country if you give it] to create and
> operate your church's RoomLog account under our terms and data processing
> agreement. Your church is controller for the booking/loan data you enter;
> we process it only on your church's instructions. Subprocessors and regions:
> [link]. Contact: [privacy contact]. Rights and complaints: [authority].

Sign-up must not launch without the operator's own notice, terms, and DPA
acceptance in place. The form checkbox records `notice_version` + time.

## 3. Staff/volunteers (Article 13 + Article 88 transparency)

> We hold your name, username, email, [phone if you opt in to WhatsApp],
> roles, and a log of logins, views, decisions, and exports so the service
> can run safely and we can show who did what. [Basis]. WhatsApp votes
> identify you as the decider. Disabled accounts stop logging in
> immediately; decision history naming you is retained per the schedule,
> then anonymised. Rights via [privacy contact].

## 4. Group contacts entered by staff (Article 14, not from the person)

Give this within one month and no later than first contact (including the
first WhatsApp “ask”):

> [Church] was given your name/[phone/email] by [staff member/group] so we
> can coordinate rooms and equipment for [group]. [Basis + Article 9
> condition]. We will only WhatsApp you about availability if permission is
> recorded — tell us if you'd prefer another channel. Source, retention,
> rights, and complaints as in our full notice: [link/contact].

RoomLog records `groups.source` and `groups.whatsapp_ok`; staff must not tick
WhatsApp permission on someone else's behalf without that person's agreement.

## 5. Cookies and device storage (ePrivacy / PECR)

RoomLog sets one essential session cookie for staff logins (`roomlog_session`,
HttpOnly, up to 30 days, 7-day idle timeout). Organiser status links you open
are remembered on *this device only* (`localStorage`, up to 20) so you can
find them again — use “Forget on this device” on shared computers. The
service worker caches the app shell only, never API responses. No analytics
or advertising storage is used.
