# Data protection impact assessment: hosted RoomLog

> **Template.** Have a qualified person review it before you rely on it. Replace every
> [placeholder], and check each risk score against how you actually run the service.

Status: [draft / approved]. Version: [date]. Owner: [name, role].

Part 1 is the operator's assessment of the hosted service. Part 2 is a short template a church
can use for its own.

---

## Part 1: The hosted service

### 1. Why this assessment

A DPIA is required where processing is likely to result in a high risk to people (Art. 35).
Strictly, it is the controller's duty, and for church data the controllers are the churches. We
do one for the hosted service anyway because:

* church databases may reveal **religious belief** and sometimes **health** (special category
  data, Art. 9), across many churches. That is processing on a large scale, which is on the
  ICO's and EU authorities' lists of processing that needs a DPIA;
* a processor must help its controllers with their DPIAs (Art. 28(3)(f)). Churches can rely on
  this one for the parts the operator controls, and add their own (Part 2);
* we are the controller for platform data (sign-up details, logs, IP addresses).

**Screening:**

| Criterion | Applies? |
|---|---|
| Special category data, or data of a highly personal nature | **Yes**, by inference (religious belief; health from group names) |
| Large scale | **Yes** once many churches are hosted |
| Vulnerable people | Possibly: support groups, and children named in free text against guidance |
| Matching or combining datasets | No. Churches' databases are never combined |
| Systematic monitoring, profiling, automated decisions with legal effects | No. The equipment engine suggests; staff decide |
| New technology | No |
| Transfers outside the UK/EU | No, if hosted in [Region] (UK or EU/EEA) |

Two criteria apply, so a DPIA is needed.

### 2. Description of the processing

**What RoomLog does.** Churches use it to record their rooms, equipment and regular events, and
to take requests from the public to book a room or borrow AV equipment. Staff approve or
decline each request; approving it records it on the calendar. When there isn't enough
equipment, RoomLog suggests which regular group to ask to manage with less, and drafts the
message for staff to send themselves.

**How it is hosted.** One RoomLog server (or a cluster of nodes behind routers) at [Service
address], run by [Operator legal name] on [Hosting provider] in [Region]. Each church has its
own address and its own SQLite database file. Every change is copied within seconds to
[Storage provider] in [Region]. HTTPS is provided by Caddy, with certificates from Let's
Encrypt. *[Cluster: a control service keeps the list of churches and which node serves each;
it holds no church data.]*

**Data subjects and data.** See DPA Annex 1. In short: church staff and volunteers (account
details); organisers (name, organisation, email, phone, event details, notes); regular groups'
contacts (name, phone, email); anyone named in free text; and an audit log of staff activity.
For the platform: sign-up details, data-protection contact emails, IP addresses (rate limits,
in memory) and server logs (truncated IP addresses).

**Data flows.**

1. An organiser fills in the booking or loan form on the church's public pages. The details go
   over HTTPS to the church's database. The browser keeps the private status link.
2. Staff with the right role see the request and its contact details, decide it, and contact
   the organiser themselves by email or phone. RoomLog sends nothing.
3. Staff type in group contacts. They tell the contact, using a ready-made message.
4. The database is copied to the replica store a few seconds after each change.
5. After the retention period (default 12 months after the request ends), the daily sweep
   removes the personal details and keeps the room and equipment record.
6. People use their rights from the status page (organisers), Settings → Your account (staff),
   or by asking the church (everyone else, through Settings → Data requests).
7. When a church closes, it is suspended at once, deleted after 30 days, and every copy purged
   30 days after that.

**Who has access.** The church's staff, limited by role. The operator's [named people] with
server access, for running the service. The hosting and storage providers, as sub-processors.
Nobody else: no analytics, email, advertising or script providers.

**Retention.** DPA Annex 1.

### 3. Consultation

* Churches: [describe, e.g. "discussed with three pilot churches on [date]"].
* People affected: [e.g. "feedback from organisers in the pilot"]. *If you don't consult, say
  why.*
* Data protection officer or adviser: [name, date, advice].
* Security: [penetration tester, date, summary of findings].

### 4. Necessity and proportionality

| Question | Answer |
|---|---|
| **Lawful basis** | For churches: steps towards an agreement with the organiser (Art. 6(1)(b)); legitimate interests for staff and group contacts (Art. 6(1)(f)). Art. 9(2)(d) for members and regular contacts of a religious body. Nothing relies on consent. For the platform: contract and legitimate interests |
| **Is it needed for the purpose?** | Yes. Staff need a name and a way to reach the organiser to decide and arrange a booking or loan, and a contact for a regular group to ask it to manage with less |
| **Minimisation** | The forms ask only for name, organisation, email, phone and the event. Contact details are shown only to the roles that need them. The public calendar shows "Booked" by default for bookings and new group events. Hints warn against sensitive details in free text. No tracking. No email |
| **Accuracy** | Organisers and staff correct their own details. Staff can edit the rest |
| **Retention** | Automatic depersonalisation after 12 months (1–72, set by the church). Audit log 12 months. Replica copies age out within 30 days. Closed churches, and all their copies, deleted 30 days after closing |
| **Transparency** | Each church gets a generated privacy notice at `/privacy`, linked from every form, status page, the calendar and the login page, with a short line under every contact field. Group contacts are told by the church (a tick on the group form and a ready-made message). Platform privacy notice for sign-up |
| **Rights** | Self-service for organisers and staff (see, correct, download, delete). Admin page for everyone else, and for pausing (restriction) on request. Erasures re-applied after restores |
| **Processors** | Sub-processors under Art. 28 contracts, listed publicly, with notice of changes and a right to object |
| **Transfers** | None outside the UK and the EU/EEA. The region is set explicitly: a hosted server copying to S3 refuses to start without `S3_REGION` |
| **Alternatives considered** | Self-hosting remains available for churches that want everything on their own premises, and a church's database moves between hosted and self-hosted unchanged |

### 5. Risks to individuals

Likelihood: **remote**, **possible**, **probable**. Severity: **minimal**, **significant**,
**severe**. The score is before the measures in section 6.

| # | Risk | Likelihood | Severity | Score |
|---|---|---|---|---|
| R1 | **Special category inference disclosed.** Someone's religious belief or health is revealed, through a group or event name on the public calendar, a breach, or an export left lying around (e.g. being the contact for "Bereavement support") | Possible | Severe | **High** |
| R2 | **Staff account taken over** (guessed or reused password, phishing), exposing that church's contacts | Possible | Significant | **High** |
| R3 | **One church sees another's data**, through a software fault in routing or isolation | Remote | Severe | Medium |
| R4 | **Replica copies exposed**: a misconfigured bucket or leaked storage key exposes complete copies of many churches | Remote | Severe | Medium |
| R5 | **Operator or provider staff misuse access** to church data | Remote | Significant | Medium |
| R6 | **Kept too long**: old organisers' details stay for years, adding to what a breach exposes | Probable (without measures) | Significant | **High** |
| R7 | **Erased data comes back** when a copy is restored | Possible | Significant | Medium |
| R8 | **People can't use their rights**: no way to see or delete their details, or a church misses the one-month deadline | Possible | Significant | Medium |
| R9 | **People don't know**: organisers aren't told, and group contacts never saw a form | Probable (without measures) | Significant | **High** |
| R10 | **Status link leaks**: links in URLs passed on, seen on a shared device, or sent to other sites in the referrer | Possible | Significant | Medium |
| R11 | **Sensitive free text**: staff record health, safeguarding or children's details in notes | Possible | Severe | **High** |
| R12 | **Data leaves the UK/EU** by default through the storage region | Possible (without measures) | Significant | Medium |
| R13 | **Loss of data or service**: a server fails or data is corrupted, and bookings are lost | Possible | Minimal to significant | Medium |
| R14 | **New purpose**: an organiser becomes a regular group contact without knowing | Possible | Minimal | Low |
| R15 | **Exit leaves copies behind**: a closed church's data stays in trash, backups or replicas | Probable (without measures) | Significant | **High** |
| R16 | **Platform data**: IP addresses or sign-up details kept or used beyond their purpose | Possible | Minimal | Low |

### 6. Measures

| Risk | Measures | Effect | Residual risk |
|---|---|---|---|
| R1 | Public calendar shows "Booked" for bookings and new group-linked events unless staff choose to show the name; contact details never on the calendar; hints by free-text fields; DPA tells churches to keep special category data out of free text; encryption and access measures below; exports need the password again and are logged | Reduced | Medium |
| R2 | Argon2 hashing; per-address and per-username login limits, also covering password re-entry; optional two-factor sign-in [required for admins], which only the password and a code can turn off; session tokens stored only as hashes; 7-day idle and 30-day maximum sessions; "log out everywhere"; contact details limited by role; audit log of logins and exports; terms require individual accounts | Reduced | Medium |
| R3 | One database file per church, chosen from the host name before any query; ids never reused, so a reused address never reaches an old file; automated tests of isolation; [penetration test] | Reduced | Low |
| R4 | Bucket not public; key limited to that bucket; [client-side encryption with `REPLICA_KEY` (AES-256-GCM), key kept apart from the copies] *or* [provider encryption at rest]; copies age out within 30 days | Reduced | Low [with client-side encryption] / Medium [without] |
| R5 | Access limited to [named people] with individual accounts and two-factor sign-in at the providers; confidentiality terms; access to church data only for the reasons in DPA 5.2; sub-processor contracts; [operator access to a church's data is recorded in [where]] | Reduced | Low |
| R6 | Daily depersonalisation sweep after the church's period (default 12 months); status links stop working; audit log trimmed; expired sessions removed daily | Removed in practice | Low |
| R7 | Restoring an older copy (`roomlog restore`) re-applies the erasure journal and runs the retention clean-up; automatic recovery uses the newest copy, which already holds the journal; the daily clean-up catches anything else | Reduced | Low |
| R8 | Self-service for organisers and staff; Settings → Data requests for admins; CLI as a fallback; operator forwards requests within 5 working days; guidance in `rights-requests.md` | Reduced | Low |
| R9 | Generated privacy notice per church, linked from every form and page; short notice under contact fields; group form tick and ready-made message for contacts; terms make it the church's duty | Reduced | Low |
| R10 | Unguessable tokens; `Referrer-Policy: no-referrer`; "Forget on this device"; links stop working after depersonalisation; organisers can delete their details | Reduced | Low |
| R11 | Hints by every free-text field; DPA and terms guidance; data requests search covers notes; depersonalisation clears request notes | Reduced, but depends on staff | Medium |
| R12 | Hosted servers refuse to start without an explicit storage region; operator chooses UK or EU; DPA Chapter V clauses | Removed | Low |
| R13 | Continuous replication; restore drill; [cluster failover]; churches can export at any time | Reduced | Low |
| R14 | Turning an organiser into a group asks whether they agreed, and records that they were told | Reduced | Low |
| R15 | Self-service closing with export; deletion after 30 days; trash, pre-upgrade copies and replicas purged 30 days after deletion | Removed | Low |
| R16 | Rate-limit addresses in memory only; truncated in logs and the audit log; logs kept [14 days]; no access logs | Reduced | Low |

### 7. Residual risk and conclusion

With the measures in place, no risk remains **high**. The ones that remain **medium** are:

* **R1 and R11**, which depend on what each church types. RoomLog can warn and set safe
  defaults, but can't stop a church naming a group "Cancer support" and showing it publicly.
  Each church should consider this in its own DPIA (Part 2).
* **R2**, which depends on staff passwords and on two-factor sign-in being used.
  [Requiring two-factor sign-in for admins lowers this.]
* **R4**, if replica copies aren't encrypted by RoomLog.

Prior consultation with the supervisory authority (Art. 36) is **[not needed]**, because no
high risk remains. *If any high risk remains, it is needed before processing starts.*

### 8. Actions before launch

| Action | Owner | Done |
|---|---|---|
| Choose and record the hosting and storage regions | [ ] | [ ] |
| Decide on `REPLICA_KEY` and keep the key apart from the copies | [ ] | [ ] |
| Decide whether to require two-factor sign-in for admins | [ ] | [ ] |
| Set log retention and check it works | [ ] | [ ] |
| Confidentiality terms signed by everyone with server access | [ ] | [ ] |
| External penetration test, findings fixed | [ ] | [ ] |
| Breach runbook rehearsed once | [ ] | [ ] |
| [UK: ICO fee paid] [Art. 27 representative appointed, if needed] | [ ] | [ ] |

### 9. Sign-off

| Item | Name and date | Notes |
|---|---|---|
| Measures approved by | | |
| Residual risks approved by | | If a high risk remains, consult the supervisory authority first |
| DPO or adviser's advice | | Summary, and whether it was followed (and if not, why) |
| Reviewed by | | |

**Review:** every year, and whenever something changes: a new sub-processor, a new kind of data,
a new feature that shows data to more people (such as email or WhatsApp in the hosted service),
or a breach.

---

## Part 2: Template for a church

*Use this if your church decides it needs a DPIA, or wants to record why it doesn't. Many small
churches will find a short one is enough. Rely on the operator's assessment (Part 1) for
hosting and security, and focus on what you control.*

**Church:** [name]. **Completed by:** [name, role], [date]. **Hosted by:** [Operator legal
name], DPA version [2026-12]. *or* **Self-hosted** on [where].

**1. What we use RoomLog for.** [e.g. "Room bookings for the hall and two meeting rooms, and
lending our PA system to local groups. About [N] requests a year."]

**2. Whose data.** [Staff and volunteers: N. Organisers: about N a year. Regular groups: N
contacts.]

**3. Is it sensitive?** [Do group or event names reveal faith activities, health (support
groups), or children's activities? List any. Do staff record notes about people?]

**4. Lawful basis.** Organisers: Art. 6(1)(b). Group contacts and staff: Art. 6(1)(f).
[Art. 9(2)(d) for members and regular contacts.]

**5. Risks we control, and what we do:**

| Risk | What we do | Residual |
|---|---|---|
| Sensitive group or event names shown publicly | [Keep new group events as "Booked"; review existing titles] | [ ] |
| Sensitive details in notes | [Staff told not to; check notes [quarterly]] | [ ] |
| A staff account taken over | [Own accounts; two-factor sign-in for admins; remove leavers promptly] | [ ] |
| Too many people see contact details | [Roles set to what each person needs] | [ ] |
| Group contacts not told | [Use the tick and the ready-made message for every group] | [ ] |
| Missing a rights request | [Who checks the data-protection email; one-month deadline in the diary] | [ ] |
| Exported files left on laptops | [Where exports are kept; deleted after [N] days] | [ ] |
| Kept too long | [Retention set to [12] months; group contacts reviewed yearly] | [ ] |

**6. Conclusion.** [Residual risk is low/medium. No prior consultation needed.]

**Approved by:** [name, role, date]. **Review by:** [date].
