# Personal data breach runbook: hosted RoomLog

> **Template.** Have a qualified person review it before you rely on it. Replace every
> [placeholder], and rehearse it once before launch.

For the operator of a hosted RoomLog. It covers UK GDPR (the ICO) and EU GDPR (the lead or
local supervisory authority) together: the duties and deadlines are the same.

## The short version

1. **Contain** it.
2. **Find out** which churches and how many people, from the audit log and server logs.
3. **Write it in the breach log** straight away, and keep it up to date.
4. **Tell every affected church** without undue delay: **aim for 24 hours** from when you
   became aware. Their contacts: `roomlog church contacts`.
5. **Help the churches** notify their supervisory authority within **72 hours**, and the people
   affected if the risk to them is high.
6. **Review** what happened and fix the cause.

**Who's in charge:** [Incident lead, name, phone]. Deputy: [name, phone]. Adviser: [DPO or
lawyer, name, phone].

## What counts as a breach

A personal data breach is a breach of security leading to the accidental or unlawful
**destruction, loss, alteration, unauthorised disclosure of, or access to** personal data.
It doesn't need an attacker. Examples for RoomLog:

* a staff account at a church is taken over;
* a fault shows one church's data to another, or shows contact details to a role that shouldn't
  see them;
* the replica bucket, or its key, is exposed;
* a server, disk or backup is lost or stolen unencrypted;
* someone with server access looks at church data without a reason;
* a church's database is deleted or corrupted and can't be restored (loss of availability);
* erased data comes back after a restore;
* an export or log file is sent to the wrong person.

**You "become aware"** when you are reasonably certain a security incident has happened that
affects personal data. A short investigation to find out is allowed, but start the clock as
soon as you're reasonably sure. Note the time.

## Step 1: Detect and record (first hour)

* Reports come from: [Security contact email], churches, the audit log, alerts from
  `roomlog restore-drill` or monitoring, the hosting or storage provider, or a researcher.
* Open an entry in the breach log (below) **now**, with the time you became aware. Every
  incident goes in, even if it turns out not to be a breach or not to need notifying.
* Tell the incident lead.

## Step 2: Contain (as fast as possible)

Pick what fits:

| Situation | Do |
|---|---|
| Staff account taken over | Ask the church's admin to turn the account off under Users (or `roomlog reset-password <user> --church <address>`, which also resets two-factor sign-in). Ask them to check its signed-in devices and log it out everywhere |
| Many accounts, or a church under attack | `roomlog church suspend <address>` (`roomlog cluster suspend <address>` in a cluster) |
| Storage key leaked | Revoke the key at [Storage provider], issue a new one, restart with it. Check the bucket's access logs if the provider keeps them |
| `REPLICA_KEY` leaked | Treat every copy made with it as readable. Start using a new key [following your key-change procedure], and delete the old copies or let them age out (30 days) |
| Server compromised | Take it off the network. Keep the disk for investigation. Restore churches on a clean server from the replica store |
| Software fault exposing data | Stop the affected version, or turn off the affected feature; roll back |
| Wrong recipient | Ask them to delete it and confirm in writing |

Don't destroy evidence: copy logs before rotation removes them (they're kept for only
[14 days]).

## Step 3: Assess the scope

Work out **which churches, which people, which data, and since when**.

* **Audit log** (in each church's database; admins see it under Settings → Activity). It records
  logins (successful and failed), logouts, password and account changes, role changes, exports,
  rights requests, settings changes and closing, with the username, time and truncated IP
  address. Look for logins from unusual networks, exports, role changes and new accounts.
  On the server, read the `audit_log` table of the church's database read-only (from a copy,
  not the live file).
* **Server logs** (`journalctl -u roomlog`, or `docker compose logs roomlog`): rate-limit
  hits, errors, which church addresses were involved. IP addresses are truncated.
* **Replica store:** `roomlog snapshots --church <address>` lists copies, which helps date
  when data changed or disappeared.
* **Provider reports:** what the hosting or storage provider tells you.

Then decide, for each affected church:

* categories of people (staff, organisers, group contacts) and roughly how many;
* categories of data, and whether any is likely to reveal **religious belief or health**
  (check group and event names);
* whether the data was **encrypted** and the key safe (if so, the risk may be very low);
* whether it was disclosed, altered, lost or just unavailable, and for how long.

## Step 4: Decide whether it's notifiable

The churches are the controllers, so **they** decide whether to notify their authority and the
people affected. Your duty is to **tell the churches** of every breach affecting their data. Give
them your view to help.

| Level | Test | Who must be told |
|---|---|---|
| Unlikely to result in a risk | E.g. encrypted copies with the key safe; a short outage with nothing lost | The church (from you). Record it. No authority notice |
| A risk to people's rights and freedoms | Most disclosures of contact details | The church's supervisory authority, **within 72 hours** of the church becoming aware |
| A **high** risk | E.g. special category data inferred and disclosed; data published; many people; identity fraud possible | The authority **and** the people affected, without undue delay |

**Platform data** (sign-up details, contact emails, logs): you are the controller. Make the same
decision yourself, and notify **your** supervisory authority ([Supervisory authority]) within
72 hours if it's notifiable.

## Step 5: Tell the churches (target 24 hours)

Get the list of contacts:

```sh
roomlog church contacts                # every church's data-protection contact email
```

Send to each affected church's contact, by email, without waiting for every detail. Send more
in stages. Use this:

> **Subject:** Personal data breach affecting [church name] on RoomLog
>
> We are writing as your processor under our data processing agreement to tell you about a
> personal data breach affecting your church's data on RoomLog.
>
> **What happened:** [description]. **When:** [start, end, when we found out].
> **Whose data:** [staff / organisers / group contacts], about [N] people, [N] records.
> **What data:** [fields]. [It may reveal religious belief or health because …]
> **Likely consequences:** [ ].
> **What we have done:** [containment, fixes]. **What we will do next:** [ ].
> **What you may need to do:** consider whether to notify [the ICO / your supervisory
> authority] within 72 hours of [time you became aware], and the people affected if the risk
> to them is high. We can help with the wording and the details.
> **Contact:** [name, email, phone].
>
> We will update you by [time].

If a church's contact email bounces, try its admins' email addresses, and record that you did.

## Step 6: Help the churches notify

* Give them everything they need for the authority's form: the nature of the breach,
  categories and approximate numbers, likely consequences, measures taken, and a contact.
  ICO: ico.org.uk/for-organisations/report-a-breach. EU: [Supervisory authority]'s form.
* Where people must be told, help draft a plain message: what happened, what it means for them,
  what has been done, and what they can do (e.g. watch for phishing using their details). The
  church sends it; RoomLog sends no email, but you can give each church a list of the affected
  people's contact details from its own database if it asks.
* If many churches are affected and individual messages would be a disproportionate effort, a
  public notice may be acceptable. Agree this with the churches and their authorities.

## Step 7: Record

Every incident, notifiable or not, goes in the breach log. Keep it for [at least 6 years]. The
authority may ask to see it (Art. 33(5)).

## Step 8: Review (within 2 weeks)

* What was the cause? What stopped it? What would have found it sooner?
* Fix the cause, and update the DPIA, Annex 2 of the DPA and this runbook if needed.
* Tell the churches what changed.

## Breach log

Keep one row per incident, in [where: a spreadsheet only the incident team can open].

| Field | Entry |
|---|---|
| Reference | [YYYY-NN] |
| Reported by, and when | |
| Became aware (date, time) | |
| What happened | |
| Start and end of the breach | |
| Churches affected | |
| Categories of people, approximate number | |
| Categories of data; special category inferred? | |
| Encrypted? Key safe? | |
| Containment, with times | |
| Risk assessment (none / risk / high), and why | |
| Churches notified (date, time, who) | |
| Our authority notified? (platform data only) | |
| Churches' decisions on notifying (if they tell us) | |
| Cause | |
| Actions to stop it happening again | |
| Closed (date, by) | |
