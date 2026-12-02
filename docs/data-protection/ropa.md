# Records of processing activities (Art. 30)

> **Template.** Have a qualified person review it before you rely on it. Replace every
> [placeholder].

Article 30 asks controllers and processors to keep a written record of their processing. It
must be available to the supervisory authority on request. Organisations with fewer than 250
staff are exempt unless the processing is not occasional, is likely to be a risk, or includes
special category data. RoomLog's processing is continuous and may reveal religious belief, so
**keep a record either way**.

This file has three parts:

1. **The operator, as controller** for platform data (Art. 30(1)).
2. **The operator, as processor** for the churches it hosts (Art. 30(2)).
3. **A template for a church** (Art. 30(1)). Copy it into the church's own records.

Review each record at least once a year, and whenever the processing changes.

Last reviewed: [date], by [name].

---

## Part 1: The operator as controller (platform data)

| Item | Record |
|---|---|
| **Controller** | [Operator legal name], [Operator address], [Contact email] |
| **Representative (Art. 27)** | [EU or UK representative under Art. 27, if needed] |
| **Data protection officer** | [Name and email, or "None appointed: not required because …"] |
| **Supervisory authority** | [Supervisory authority] |

| Activity | Purpose | Data subjects | Personal data | Lawful basis | Recipients | Transfers | Retention | Security |
|---|---|---|---|---|---|---|---|---|
| **Sign-up and church accounts** | Create churches and run the agreement with each | People who sign up; church admins | Name, username, email, church name and address, time zone. (The admin account itself is stored in the church's database) | Art. 6(1)(b) contract; 6(1)(f) | [Hosting provider], [Storage provider] | None ([Region]) | While the church exists; see below after closing | Annex 2 of the DPA |
| **Record of acceptance** | Show which terms and DPA each church accepted | The admin who accepted | Name or username, church, document, version, time (`agreements` table in `control.db`) | Art. 6(1)(f); 6(1)(c) | As above | None | [6 years] after the church is deleted | As above |
| **Church contacts** | Notify churches of breaches, changes to terms, sub-processor changes | Each church's data-protection contact | Email address, sometimes a name (`dp_contact_email`, listed by `roomlog church contacts`) | Art. 6(1)(b); 6(1)(c) (Art. 33(2) duty) | As above, [Email provider] | None | Until changed or the church is deleted | As above |
| **Support and correspondence** | Answer questions and complaints | Anyone who writes to us | Name, email, what they write | Art. 6(1)(f) | [Email provider] | [None / see Annex 4] | [2 years] after the matter closes | Mailbox with two-factor sign-in, [named people] |
| **Rate limiting** | Slow down password guessing, form spam and mass sign-ups | Every visitor | IP address, in memory | Art. 6(1)(f) | None | None | Minutes, in memory only | Never written to disk except as below |
| **Server logs** | Keep the service running, investigate faults and attacks | Visitors, staff | Time, church address, errors, IP addresses with the last part removed | Art. 6(1)(f) | [Hosting provider] | None | [14 days] (log rotation) | Access limited to [named people] |
| **Deletion records** | Purge a deleted church's copies after 30 days | None directly | Church id and purge date (`deletions` table) | Art. 6(1)(c) | None | None | Until the purge is done | |
| [**Billing**] | [Charge fees] | [Church contacts] | [Name, billing address, invoices] | [Art. 6(1)(b); 6(1)(c)] | [Payment provider, accountant] | [ ] | [As tax law requires] | [ ] |

---

## Part 2: The operator as processor (Art. 30(2))

| Item | Record |
|---|---|
| **Processor** | [Operator legal name], [Operator address], [Contact email] |
| **Representative (Art. 27)** | [EU or UK representative under Art. 27, if needed] |
| **Data protection officer** | [Name and email, or "None appointed"] |
| **Controllers** | Each church that has signed up. The list is in `control.db` (`roomlog church list`, or `roomlog cluster list` in a cluster); each church's data-protection contact is listed by `roomlog church contacts`. Each church's representative, if it has one, is in its own records |
| **Agreement** | Terms of service and DPA, version 2026-12 (`docs/legal/`). Acceptance recorded per church |

**Categories of processing carried out for each church** (DPA, Annex 1):

* Hosting the church's database and running RoomLog for it: storing, organising, retrieving,
  displaying, copying to the replica store, restoring, depersonalising and deleting.
* Daily retention sweep: depersonalising personal details on requests after the church's
  retention period (default 12 months) and removing old audit log entries.
* Carrying out the church's instructions: exports, erasures, closing the account.
* On written instruction: running `roomlog person find|export|erase --church <address>` (in a
  cluster, the church's Settings → Data requests page instead), `reset-password` or a restore.

**Sub-processors:** [Hosting provider] (servers, [Region]); [Storage provider] (replica copies,
[Region]). See `docs/legal/subprocessors.md`.

**Transfers outside the UK and EU/EEA:** [None.] *or* [To [country], by [sub-processor], under
[IDTA / UK Addendum / EU SCCs module 3].]

**Security measures (Art. 32):** DPA, Annex 2. In short: one database per church; contact
details shown by role; Argon2 passwords; optional two-factor sign-in [required for admins];
sessions with a 7-day idle timeout and 30-day maximum; rate limits; HTTPS with HSTS and a
Content Security Policy; [encrypted replica copies]; an audit log; automatic depersonalisation;
an erasure journal re-applied after restores; closed churches and all their copies deleted 30 days after closing.

---

## Part 3: Template for a church (Art. 30(1))

*Copy this into your church's records and fill in the brackets. It describes what RoomLog holds
by default; add anything else you record.*

| Item | Record |
|---|---|
| **Controller** | [Church legal name], [address], [registered charity number, if any] |
| **Contact** | [Name, role, email]. This should match the data-protection contact in RoomLog's Settings |
| **Data protection officer** | [Name, or "None appointed"] |
| **Representative (Art. 27)** | [Only if the church is outside the UK/EU and serves people in it; usually "Not needed"] |
| **Processor** | [Operator legal name] (hosted RoomLog), under its DPA version [2026-12], accepted on [date]. *Self-hosted: "None: we run RoomLog on our own server", or whoever runs your server* |
| **Sub-processors** | As listed by the operator: [Hosting provider], [Storage provider] |
| **Where** | [Region] |

| Activity | Purpose | Data subjects | Personal data | Lawful basis | Recipients | Retention |
|---|---|---|---|---|---|---|
| **Room bookings** | Take and decide requests to use our rooms, and keep the calendar | Organisers (public, other organisations) | Name, organisation, email, phone, event title, dates, room, attendee count, equipment, notes, messages from staff, staff's private notes, who decided | Art. 6(1)(b): steps towards an agreement at the organiser's request | Staff with the Room bookings or Admin role see contact details; other staff see names; the public calendar shows "Booked" unless the organiser chose to show the title | Personal details depersonalised [12] months after the request ends (approved, declined or cancelled alike); room record kept without them |
| **Equipment loans** | Take and decide requests to borrow AV equipment | Organisers | Name, organisation, email, phone, event name and location, dates, equipment, notes, messages, staff's private notes, who decided | Art. 6(1)(b) | Staff with AV & loans or Admin see contact details | As above |
| **Regular groups** | Know who uses our rooms regularly, and whom to ask to manage with less equipment | Group contacts | Name, phone, email, notes, whether they were told we keep their details | Art. 6(1)(f): our legitimate interest in running our rooms. Art. 9(2)(d) if the details reveal religious belief and the person is a member or regular contact | Staff with AV & loans or Admin | While the group uses our rooms. [Review once a year and remove contacts who have left] |
| **Church events and calendar** | Keep our own events and their equipment needs | People named in event titles or notes | Whatever is typed | Art. 6(1)(f) | All staff; the public calendar shows names unless set to "Booked" | Until we delete the event. [Review once a year] |
| **Staff accounts** | Let staff and volunteers log in and decide requests | Staff and volunteers | Name, username, email, phone, password hash, roles, two-factor secrets, devices and sessions, decisions they made | Art. 6(1)(b) (employment or volunteer agreement) or 6(1)(f) | Admins | Until the account is deleted; their name on past decisions then becomes "Former staff member" |
| **Audit log** | Show who did what, investigate incidents | Staff, and anyone exercising their rights | Username, action, time, IP address with the last part removed. No personal data values | Art. 6(1)(f); 6(1)(c) (Art. 5(2), 32) | Admins (Settings → Activity) | [12] months |
| **Rights requests** | Answer people who use their data protection rights | Anyone | The request, identity checks, the reply (kept outside RoomLog; RoomLog logs counts only) | Art. 6(1)(c) | [Who handles them] | [2 years] after the request is closed |

**Special category data:** Our records may reveal religious belief (being a contact for a church
group, booking a room for a baptism) and sometimes health (support group names). We rely on
Art. 9(2)(d) for members and regular contacts, and keep such details out of public titles and
free text. [Add anything else, e.g. a separate condition under DPA 2018 Schedule 1 in the UK.]

**Transfers outside the UK and EU/EEA:** [None.] *or* as listed by the operator.

**Security (Art. 32):** The operator's measures (DPA Annex 2), plus ours: [each person has
their own account; two-factor sign-in for admins; roles set to what each person needs; accounts
paused or deleted when people leave; staff told not to record sensitive details in free text;
exports kept on [where] and deleted when no longer needed].
