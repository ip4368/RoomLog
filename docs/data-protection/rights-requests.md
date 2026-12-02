# Rights requests

> **Template.** Have a qualified person review it before you rely on it. Replace every
> [placeholder].

People whose data is in RoomLog can ask to see it, correct it, delete it, limit its use, take a
copy, or object to its use. When someone asks, that's a **rights request** (a request to see
your data is often called a "subject access request"). This document has two parts:

1. **For the operator:** what to do with a request that reaches you.
2. **For church admins:** how to answer requests, and what RoomLog does for you.

Same rules in the UK (UK GDPR, DPA 2018, the ICO) and the EU (EU GDPR, national law, the
supervisory authority).

---

## Part 1: For the operator

**The church is the controller, so the church answers.** You never decide a request about a
church's data yourself. Your job is to pass it on quickly and to help if the church asks
(DPA, section 8.1).

### When a request reaches you

1. **Log it** (see "Request log" below): date received, who from, what they ask, which church.
2. **Work out which church.** If the person says, use that. If not, reply asking which church
   they dealt with (each church has its own address, e.g. `grace.[Base domain]`). Don't search
   every church's database to find them: that would be using churches' data for your own
   purpose.
3. **Forward it to the church within 5 working days**, to its data-protection contact
   (`roomlog church contacts`). Include the request as received, the date it reached you, and
   a reminder that the church's one-month deadline may already be running.
4. **Reply to the person** that you have passed it on, and give them the church's privacy notice
   (`https://<address>.[Base domain]/privacy`). Don't confirm or deny what data is held, and
   don't send any.
5. **Help if the church asks in writing**, for example by running the CLI commands below for
   it, or by sending a church that has lost access its export.

Template reply:

> Thank you for your message. [Church name] decides how your details in its RoomLog are used,
> and it will answer your request. We passed your message to it on [date]. Its privacy notice
> is at [link]. If you made a request through its booking or loan form, you can also see,
> correct, download or delete your details yourself from the request's status page.

### Requests about platform data

If the request is about data **you** control (sign-up details, the record of acceptance,
support emails, logs: see the platform privacy notice), you answer it yourself, using Part 2's
deadlines and checks. Staff accounts are in the church's database: point staff to
Settings → Your account first.

---

## Part 2: For church admins

### Deadlines

* Answer **within one month** of receiving the request. If you receive it on 3 March, answer
  by 3 April. It's free of charge.
* If you need to check who's asking, the month starts once you've confirmed it. Ask straight
  away.
* You can **extend by two more months** if the request is complex or the person has sent
  several. Tell them within the first month, and say why.
* *UK: check the ICO's current guidance on pausing the clock while you wait for clarification.*
* A request doesn't have to use any particular words, mention GDPR or be in writing. A phone
  call or a note in a booking message can be a request.
* If the operator forwards one, the month started when the operator received it.

### Most of it is self-service

RoomLog is built so that people rarely need to ask:

| Who | Where | What they can do |
|---|---|---|
| **Organisers** | Their request's status page (the private link they got when they asked). The home page lists every request saved on their device | See everything held, **download** it, **correct** name, organisation, email and phone, **delete** their details |
| **Staff** | Settings → Your account | See, **download**, correct name and email, **delete** the account (not the last admin) |
| **Everyone** | Automatic | Personal details on requests are depersonalised [12] months after the request ends. Nothing to ask for |

So when an organiser with their link asks you to delete their details, the quickest answer is
often to point them to the button. You can also do it for them.

What's **left for you**:

* **group contacts**, who have no link or account;
* **organisers who lost their link**, and requests by letter, email or phone;
* **people named in notes** or event titles;
* **pausing** (restriction): someone wants their details kept but not used for a while;
* **disputes**: someone wants their data kept past the retention period (for a legal claim).

### Check who's asking

The status link and the staff login are proof enough, which is why self-service needs no
checks. For everything else:

* ask for a reply **from the email address on record**, or call the **phone number on record**;
* ask only for what you need. Don't ask for passports for a room booking;
* send data only to the email address or phone on record, unless you're sure;
* if someone asks for another person (a parent for a child, a solicitor for a client), check they
  are allowed to act for them.

### Using Settings → Data requests (admins)

1. **Search** by email, phone or name. It looks through staff accounts, groups, loans,
   bookings, church events made from bookings, and notes on single dates. Try each piece of
   information you have (name and email), and spelling variations.
2. **Check the results** are all the same person. A common name may match someone else.
3. Then do what was asked:

| Request | Do |
|---|---|
| **Access** ("what do you hold?") | **Download**: a file with everything that matched, and an explanation of who holds it, why, who sees it, how long it's kept and their rights. Check it for other people's details first (see "Other people's data"). Staff's private notes on a request and who decided it aren't in the download; if they're about the person, decide whether to add them (see "Exemptions") |
| **Portability** ("in a file I can take elsewhere") | **Download** (the file is JSON). Applies to organisers and staff, not to group contacts |
| **Correction** | Edit the record |
| **Erasure** | **Erase**: depersonalises every match at once, the same way as the automatic retention, and every restore re-applies it. **Approved bookings still to happen** are listed first: cancel them, or remove only the contact details. Equipment still out can't be erased until it's back. Groups have their contact removed, or are deleted. Staff accounts are deleted (not the last admin) |
| **Restriction** ("don't use it while we sort this out") | **Pause**: staff then see "Paused at the organiser's request" instead of their details, and the request can't be decided or changed until an admin resumes it. The person's status page says it's paused. Applies while you check a correction or consider an objection, when processing was unlawful but they don't want it deleted, or when they need the details kept for a legal claim (then also **Keep past the usual time**). For a staff account, turn the login off under Users |
| **Objection** (mostly group contacts) | **Erase**, unless you have a compelling reason to carry on. Usually you won't |
| **Keep it longer** (legal claim) | **Hold** past the retention period, with a reason. Remove the hold when it's no longer needed |

4. **Reply** to the person, saying what you did. For an access request, include the download
   and the privacy notice (`/privacy`).
5. **Record it** in your request log. RoomLog's audit log records that a data request was made,
   with counts only, never what was searched for, so it won't hold your notes.

### Using the command line

If the web page isn't available, or you host RoomLog yourself, the same tools exist on the
server:

```sh
roomlog person find   "<email, phone or name>" --church <address>   # what is held, where
roomlog person export "<email, phone or name>" --church <address>   # the download file
roomlog person erase  "<email, phone or name>" --church <address>   # depersonalise every match
```

* **Self-hosted** (one church): leave out `--church`.
* **Hosted:** church admins can't run these. Ask the operator in writing; they run them for you
  and send you the result.
* Run `find` first and check every match before `erase`. Erasure can't be undone.
* In a cluster, `person` isn't available on the command line: the operator uses the church's
  Settings → Data requests page with the church's consent, or the church does it itself.
* *Check `roomlog help` for the exact arguments.*

### Other people's data

A download can include details of other people, for example a group contact named in a booking
note. Before you send it, remove what's about someone else, unless they agree or it's
reasonable to share it.

### Exemptions to consider

You can refuse or limit a request only for a good reason, and you must tell the person why and
that they can complain to the supervisory authority.

* **Manifestly unfounded or excessive** (Art. 12(5)): e.g. repeated requests meant only to cause
  disruption. You may refuse or charge a reasonable fee. The bar is high.
* **Other people's rights** (Art. 15(4)): see above.
* **Erasure exceptions** (Art. 17(3)): you may keep data needed for a legal claim (use **Hold**)
  or to meet a legal obligation. An approved booking still to happen needs a contact; offer to
  cancel it.
* **Objection:** you may carry on only if you have compelling legitimate grounds that override
  the person's interests, or for legal claims.
* **Portability** applies only to data processed on the basis of a contract (organisers, staff)
  or consent, not to group contacts (legitimate interests).
* **Staff's private notes** are personal data about the person if they're about them. They're
  covered by the right of access unless an exemption applies (for example legal advice, or
  information about someone else). Don't leave them out only because they're awkward.
* **National exemptions:** UK: DPA 2018 Schedules 2–4 (e.g. legal professional privilege,
  crime prevention, confidential references). EU: whatever your member state's law provides
  under Art. 23. Take advice before relying on one.

### Request log

Keep a log of every request outside RoomLog, for [2 years] after it closes. One row per request:

| Field | Entry |
|---|---|
| Reference | |
| Received (date, how, by whom; or forwarded by the operator on) | |
| Person, and how identity was checked (date) | |
| What they asked for | |
| Deadline (and extension, with reason and date told) | |
| What was done (search terms used, download sent, erased, paused, held) | |
| Exemptions relied on, and why | |
| Replied (date) | |
| Complaint or follow-up | |
