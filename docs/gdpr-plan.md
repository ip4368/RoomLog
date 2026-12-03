# GDPR: where RoomLog falls short, and the plan to close the gaps

Status: **built** (2026-12-02) on branch `gdpr`: every item in phases A, B, C and E, and the
templates for phase F (`docs/legal/`, `docs/data-protection/`). WhatsApp stays deferred. What's
left is for the operator: fill in and get the templates reviewed, and the steps outside RoomLog
in `docs/data-protection/README.md` (ICO fee, Art. 27 representative, penetration test).

Where each item ended up, and where it differs from the plan below:

| Item | Where | Notes |
|---|---|---|
| A1, A2 | `src/privacy.rs` (`policy`, `notice`), Settings → Data protection, `/privacy` | Hosted churches must give a contact email; admins see a reminder until they do |
| A3 | `docs/legal/`, `src/platform.rs` | Sign-up needs the terms ticked and an email. `OPERATOR_TERMS_VERSION` (default `2026-12`) is what churches accept; changing it asks admins again |
| A4 | Groups page, `groups.contact_informed_at` | |
| A5 | `cli::require_region_when_hosted` | Only when copying to `s3://`; a `file://` copy is the operator's own disk |
| B1, B8 | `src/maintenance.rs` | Writes only when something is due, so quiet churches aren't copied daily. Collected loans are never due |
| B2, B3 | `src/privacy.rs`, `src/bookings.rs`, `src/api.rs`, `src/auth.rs`, `src/mydata.rs` | |
| B4 | Settings → Data requests; `roomlog person` | `person` isn't available for a cluster: use the page |
| B5 | `privacy::apply_journal`, `cli::reapply_erasures` | `roomlog restore` re-applies the journal and runs the clean-up. Automatic restores (start, takeover) use the newest copy, which already carries the journal, and the daily clean-up runs at start (one church) or five minutes later (many) rather than before serving. Journal rows carry a fingerprint, as SQLite can reuse ids |
| B6, B7 | `src/tenancy.rs` (`lifecycle` in `control.db`), `src/cluster/control.rs` | A church that closes itself is deleted with every copy when its 30 days are up (not 30 more); one deleted by the operator keeps its copies 30 days |
| C1 | `bookings::contact_for`, `api::Refs::for_staff` | |
| C2 | `src/audit.rs`, Settings → Activity | |
| C3 | `main.rs` `security_headers` | The CSP allows inline styles (the app sets `style` attributes) but no inline scripts |
| C4 | `src/auth.rs` | Settings → Your account lists devices and signs them out. Session tokens are stored as SHA-256 hashes (migration 7 logs everyone out once). Password re-entry shares the login limits |
| C5 | `src/totp.rs` | `REQUIRE_ADMIN_2FA=1` makes it compulsory for admins. Turning it off or making new recovery codes needs the password and a code |
| C6 | `src/replica.rs` (`REPLICA_KEY`, AES-256-GCM, file header `RLSEAL01`) | Cluster traffic: a private, encrypted network is documented as required (README), rather than TLS between servers |
| C7 | `POST /api/export` | |
| C8 | `limits.rs`, `deploy/` | |
| E1–E3 | Event form, hints, organiser-to-group tick | |

This is an engineering review, not legal advice. Before opening sign-up to organisations, have
the legal documents (terms, DPA, privacy notices) and the DPIA reviewed by someone qualified.

**Decisions so far (2026-12-01):**

* Whoever hosts RoomLog is the operator, and may be in the UK or the EU, so RoomLog complies with
  **both UK GDPR and EU GDPR**.
* Personal details are kept for **12 months** after a request ends, for every request (approved,
  declined or cancelled alike). After that the room and equipment record is kept,
  **depersonalised**, so it isn't tied to anyone.
* **WhatsApp is out of scope for now.** It stays self-hosted only, as it is today. See "Deferred".
* **Self-service is the rule.** Everyone can see, correct, download and delete their own data in
  RoomLog. Admins only handle what the system can't: people with no link or account, pausing
  (rarely needed, and easily confused with deleting), and disputes.

## Who is who

| Deployment | Controller | Processor |
|---|---|---|
| Self-hosted (one church, its own server) | The church | Whoever hosts its server, if anyone. The RoomLog project is only a software supplier |
| Hosted (`DATA_DIR`/cluster, sign-up) | Each church, for the data in its database | **Whoever hosts it** (the operator, Art. 28), plus the operator's sub-processors: server host, S3 provider |
| Hosted, platform data | **The operator**, for sign-up details, logs, IP addresses used for rate limits | Same sub-processors |

**Meeting UK and EU GDPR together.** The two have the same principles, rights, deadlines and
processor duties, so one implementation serves both. The differences are about the operator,
not the code:

* **Regulator.** The ICO in the UK, or the supervisory authority of the EU country where the
  operator is established.
* **Representative (Art. 27).** A UK operator serving EU churches needs a representative in the
  EU; an EU operator serving UK churches needs one in the UK. The legal templates leave a slot.
* **Transfers.** The UK and the EU currently recognise each other as giving adequate
  protection, so data can be hosted in either for churches in either (check the status when you
  launch). Hosting anywhere else needs transfer safeguards, so RoomLog requires the region to
  be chosen explicitly (A5).
* **Fee.** A UK operator pays the ICO data protection fee. Most EU countries have no fee.
* **Children's consent age** differs (13 in the UK, 13–16 across the EU). It doesn't matter here:
  RoomLog doesn't rely on consent, and the terms say organisers must be adults.

**Lawful basis** (for the privacy notice). Handling a room or equipment request is a step
towards an agreement with the organiser (Art. 6(1)(b)). Group contacts and staff come under the
church's legitimate interests (Art. 6(1)(f)). Nothing relies on consent once WhatsApp is set
aside, so there's no consent to record or withdraw.

**Whose data it is:**

* **Staff:** name, username, email, phone, password hash, roles, sessions.
* **Organisers** (members of the public): name, organisation, email, phone, event details, notes.
* **Group contacts:** name, phone, email. Staff type these in, so the contacts never saw a form
  (Art. 14 applies, not Art. 13).
* **Anyone named in free text** (notes, event titles, messages).

**Special category data (Art. 9).** A church database reveals religious belief by its nature:
being the contact for "St Mark's Youth Group" or booking a room for a baptism says something.
Group and event names can also reveal health ("AA Tuesday", "Bereavement support"). Art. 9(2)(d)
covers a religious body processing its own members and regular contacts, but not disclosing the
data, and not organisers outside the church. **Treat every church database as possibly
special-category data.** That raises the bar for security, makes a DPIA advisable, and is why
the public calendar matters (E1).

## Where the personal data lives

| Place | What | Kept today |
|---|---|---|
| `users`, `sessions` (`db.rs` migration 1, 4) | Staff details, password hash, phone | Until an admin deletes them. Expired sessions are cleared at the next login |
| `groups` | Contact name, phone, email, notes | Forever |
| `loans`, `bookings` | Organiser name, organisation, email, phone, notes, admin notes, message, `decided_by` | **Forever**, including declined and cancelled requests |
| `events` (approved bookings become events, `bookings.rs:626`) | Booking title, linked group | Forever |
| `occurrence_overrides.note` | Free text ("agreed with Jane") | Forever |
| `usage`, `usage_needs`, `loan_shortfalls` (migrations 10 and 11, `src/usage.rs`) | No personal data: room, times, group and booking ids, attendee counts, equipment quantities. Names are looked up when a report is made | Forever, as anonymous history (docs/utilisation-reports.md) |
| `decided_by` columns | Staff display names, as text | Forever, even after the account is deleted |
| `control.db` (hosted) | Church name and address | Until the church is deleted |
| Rate limiter (`limits.rs`) | IP addresses | In memory only. **Logged** when someone hits a limit (`limits.rs:223`) |
| Logs | IPs in rate-limit lines, church addresses | Whatever journald or Docker keeps (not configured) |
| Replicas (`REPLICA_URL`) | Complete church databases | Newest 10 + one a day for 30 days. **Deleted churches: forever** ("until you remove them") |
| `backups/` (hosted) | Pre-upgrade copies | Newest 2 per church |
| `<file>.v<N>-backup-*` (self-hosted) | Pre-upgrade copies | **Never pruned** (`db.rs` `open`) |
| `trash/` (hosted) | Copies of deleted churches | **Forever** (`tenancy.rs` `delete`) |
| Admin export (`/api/export`) | The whole database, including staff password hashes | On the admin's device |
| Browser `localStorage` | Status-link tokens for the visitor's own requests (`app.js:355`), calendar preferences | On the device |

WhatsApp tables and the helper are left out for now (see "Deferred").

## What's already right

These are worth keeping as the work goes on:

* **No third parties in the browser:** no analytics, CDNs, web fonts or embeds. The only
  cookie is the session cookie, which is strictly necessary, and the service worker never caches
  `/api/` responses. **No cookie banner is needed** under either the UK's PECR or the EU's
  ePrivacy rules. (Mention `localStorage` in the privacy notice.)
* **One database per church:** strong isolation, and it makes export, deletion and moving a
  church simple.
* Argon2 password hashing, rate limits on logins and the public forms, `HttpOnly`/`SameSite`
  cookies, unguessable status tokens, a constant-time response for unknown usernames.
* **Every organiser already has a private status link,** and the browser remembers the visitor's
  own requests. That's the basis for self-service rights (B2): no new accounts, no email.
* No email is sent, so there's no mail processor.
* Admins can already download their church's data, which covers moving it to another host.
* Self-hosting stays possible: a church that wants to keep everything on its own premises can.

## The gaps

**Blocker** means don't open sign-up to organisations without fixing it. **High** means fix it
soon after. **Medium** and **Low** are hardening and polish.

| # | Gap | Article | Severity |
|---|---|---|---|
| G1 | **No privacy information anywhere.** `/book`, `/request` and the status pages collect name, email and phone with no notice. Sign-up collects the admin's details with no platform notice. Group contacts are never told | Art. 12–14 | Blocker |
| G2 | **No legal framework for hosting:** no terms, no DPA, no sub-processor list. Sign-up records no agreement (`platform.rs` `signup`). No data-protection contact per church, so the operator has nobody to notify about a breach (admin email is optional) | Art. 27, 28, 33(2) | Blocker |
| G3 | **No retention limits.** Organiser details on every loan and booking, declined and cancelled ones included, are kept forever. Status links work forever. Self-hosted pre-upgrade backups and `trash/` are never pruned. Replicas of deleted churches stay forever | Art. 5(1)(e) | Blocker |
| G4 | **Rights requests aren't supported** (see "Rights requests" below). Organisers can't see, download, correct or delete their details. Staff can't download theirs. Nothing finds everything held about a person. Erasure means deleting rows one at a time, and restoring a replica brings erased data back | Art. 12, 15–21 | Blocker |
| G5 | **No clean exit.** A church can't close its own account. CLI deletion keeps a copy in `trash/` forever and replica copies forever | Art. 28(3)(g) | Blocker |
| G6 | **Data can leave the UK/EU by default.** `S3_REGION` defaults to `us-east-1` (`replica.rs:65`), and no hosting region is stated | Ch. V (Art. 44–49) | Blocker for hosting |
| G7 | **Every staff member sees every contact.** "Everyone logged in can see everything" (README), including all organiser and group contact details | Art. 5(1)(c), 25, 32 | High |
| G8 | **No audit trail.** Logins, exports, deletions and role changes aren't recorded, so a breach can't be investigated and accountability can't be shown | Art. 5(2), 30, 33 | High |
| G9 | **Security gaps:** no MFA; 30-day sessions with no idle timeout; only `nosniff` is set (no CSP, HSTS, `frame-ancestors` or `Referrer-Policy`, and status tokens are in URLs); router, node and control talk plain HTTP; replicas and backups aren't encrypted by RoomLog; the export includes every password hash | Art. 32 | High |
| G10 | WhatsApp | | **Deferred** |
| G11 | **No breach procedure:** no runbook, no 72-hour clock, no way to reach every church's contact | Art. 33–34 | High (process) |
| G12 | **The public calendar shows church event names by default.** Titles can reveal sensitive groups. Bookings already default to "Booked"; events have no such switch | Art. 5(1)(f), 9, 25 | Medium |
| G13 | **Free-text fields invite sensitive details:** notes, admin notes, group notes, messages | Art. 5(1)(c), 9 | Medium |
| G14 | **A booking's organiser can become a group contact** (`app.js:1010`). That's a new purpose for their details, and they aren't told | Art. 5(1)(b), 14 | Medium |
| G15 | **Log retention isn't set,** and IP addresses are logged | Art. 5(1)(e) | Medium |
| G16 | **The paperwork is missing:** no record of processing (RoPA), DPIA, staff confidentiality terms, or (UK) ICO fee registration for the operator | Art. 30, 35 | Medium (process) |
| G18 | **Saved status links on shared devices:** they're kept in `localStorage` with no "forget on this device" option | Art. 5(1)(f) | Low |
| G19 | **Asking a group to manage with less names the organiser.** The drafted message (`contactMessage`, `app.js`) uses the organisation or, without one, the organiser's own name. Use the organisation or "an outside event" only | Art. 5(1)(c) | Low |

## Rights requests: what they are, and how RoomLog handles them

GDPR gives everyone whose data is held a set of rights. When someone asks to use one, that's a
**rights request** (often called a "subject access request" or DSAR when it's about seeing their
data). The church, as controller, must answer **within one month**, free of charge, after
checking it's really them. The operator must help (Art. 28(3)(e)), but it's the church's
request to answer.

| Right | What the person can ask | Who it mostly concerns |
|---|---|---|
| Access (Art. 15) | "What do you hold about me, why, who sees it, how long do you keep it?" and a copy | Anyone |
| Rectification (Art. 16) | "Correct my details" | Organisers, staff |
| Erasure (Art. 17) | "Delete my details" (unless there's still a reason to keep them, e.g. a booking that's still going ahead) | Organisers, group contacts, former staff |
| Restriction (Art. 18) | "Don't use my details while we sort out a dispute" | Rare |
| Portability (Art. 20) | "Give me my details in a machine-readable file" | Organisers (their requests are a step towards an agreement), staff |
| Objection (Art. 21) | "Stop using my details" where it rests on legitimate interests | Group contacts, mostly |
| Automated decisions (Art. 22) | Not to be decided about by a machine alone | **Doesn't apply:** the engine suggests, staff decide |

**Self-service is the rule; admins handle only what the system can't.** Most deletion needs no
request at all, because the 12-month depersonalisation (B1) removes old details by itself. Each
right then has a button for the people it concerns:

| Right | Organisers (on the request's status page) | Staff (Settings → Your account) |
|---|---|---|
| **See** | The status page shows everything held: contact details, what was asked for, status, messages (built) | Their account details, devices and the requests they decided |
| **Download** | **Download my details** (built). The home page's **Your requests on this device** downloads every saved request at once (built) | **Download my data** (built) |
| **Correct** | **Correct my details**: name, organisation, email, phone (built) | Edit their own name and email (built; phone was already there) |
| **Pause** | Asked of the church; an admin pauses it on Settings → Data requests (built). Staff see "Paused at the organiser's request" and no contact details or status link, nothing is sent, and it can't be decided or changed until an admin resumes it. The status page says it's paused | Asked of an admin, who turns the login off under Users |
| **Delete** | **Delete my details** (built): depersonalised at once (see B2 for bookings still to happen) | **Delete my account** (built; not the last admin): the account goes, and their name on decisions becomes "Former staff member" |
| **Object** | Delete covers it: there's no other use to stop | Delete covers it |

The link (organisers) or the login (staff) is the proof it's them, so none of this waits for
anyone.

**What's left for admins** (Settings → Data requests, B4):

* **Group contacts**, who have no link or account. There are a handful per church.
* **Organisers who lost their link,** and requests sent by letter, email or phone. The church
  checks who's asking, e.g. by a reply from the email address on record.
* **Pausing** (restriction), when someone asks.
* **Disputes:** keeping data past 12 months for a legal claim.

*Option for later:* "email me a link to everything you hold for this address" would let people
who lost their links serve themselves too. RoomLog would then send email, which adds an email
provider as a sub-processor. Not proposed now.

## Plan

The phases are ordered so that the **Blockers** (A, B, and C3/C6) come first. Each item lists
where the change goes; sizes are S (≤1 day), M (2–4 days) and L (a week or more). Every code
item comes with tests in `src/tests.rs`, in the style already used.

### Phase A: transparency and the legal framework (Blockers G1, G2, G6)

* **A1. Data-protection settings per church** (S). New keys in `settings` (no migration needed):
  `dp_controller` (defaults to the church name), `dp_contact_email` (**required** when hosted;
  asked for at sign-up and on first admin login for existing churches), optional `dp_officer`,
  optional `privacy_notice_url` or `privacy_notice_text`, and the retention periods from B1.
  Shown under **Settings → Data protection**. `/api/public/info` returns what the public pages need.
* **A2. Privacy notices on the public pages** (M). A built-in notice at `/privacy`, generated
  from A1 and the retention settings. It covers what's collected, the lawful basis, who sees it,
  how long it's kept, the rights and how to use them (the status-page buttons and the contact
  address), and the right to complain to the ICO or an EU supervisory authority. A church can
  replace it with its own URL or text. Every form with contact fields (`/book`, `/request`)
  gets a short line under them, e.g. "We use these details to handle this request and remove
  them 12 months after it ends. *Privacy notice*". Link it from status pages, the calendar
  footer and the login page. Mention the `localStorage` use.
* **A3. Platform documents and sign-up** (M, mostly writing). Write `docs/legal/` as templates
  the operator fills in: operator name and country, regulator, Art. 27 representative, hosting
  region. The set is terms of service, a DPA covering the Art. 28(3) clauses (processing only
  on instructions, confidentiality, security, sub-processors, help with rights requests and
  breaches, deletion or return at the end, audits), a sub-processor list, and a platform
  privacy notice for sign-up data and logs. The UK and EU wording are kept in one document.
  Sign-up gets a required "I accept the terms and the DPA on behalf of <church>" tick and a
  required contact email. Record acceptances in a new
  `agreements(church_id, doc, version, accepted_by, accepted_at)` table in `control.db` (both
  `tenancy.rs` and `cluster/control.rs`). When terms change, show a banner to admins until they
  accept the new version.
* **A4. Telling group contacts** (S). On the group form, a tick: "<contact> knows we keep these
  details to arrange room and equipment use". Add a ready-made message the office can send them
  (copy/`sms:`/`mailto:`, as the "who to ask" drafts already work). Store
  `groups.contact_informed_at` (migration 6). The "who to ask" panel nudges when it's empty.
* **A5. Hosting region** (S). In hosted mode (`DATA_DIR` or cluster) with an `s3://`
  `REPLICA_URL`, require `S3_REGION` to be set explicitly and refuse to start without it
  (`replica.rs`, `main.rs`). The operator documentation says to pick a UK or EU region.
  Self-hosted keeps today's default and gets a warning.

### Phase B: retention and rights (Blockers G3, G4, G5)

* **B1. Depersonalise after 12 months** (L). Migration 6 adds `anonymised_at` to `loans` and
  `bookings`. The church can change the periods within limits:

  | Data | Default | Range |
  |---|---|---|
  | Personal details on finished loans and bookings (returned, or past their last date) | **12 months** | 1–72 months |
  | Declined and cancelled requests (12 months after they were decided) | **12 months** | 1–72 months |
  | Audit log (C2) | 12 months | 6–36 months |

  **What stays, the room and equipment record:** room, dates and times, duration, how it
  repeats, status, attendee count, whether AV help was asked for, equipment requested and
  allocated, from which rooms, cancelled dates, and the linked regular group (an organisation,
  not a person; its contact details live on the group and follow its own rules). Usage reports
  and equipment history stay correct.

  **What's removed:** `organiser_name` (set to "Removed"), `organisation`, `email`, `phone`,
  `notes`, `admin_notes`, `message_to_organiser` and `decided_by`. Loans also lose `event_name`
  and `event_location`. Booking titles become "Booking #<id>", in `bookings` and the linked
  `events` row, since titles are often personal ("Smith wedding"). Overrides created for the
  request lose their note. The token is replaced, so the old status link stops working, and
  `anonymised_at` is set.

  It runs as a **daily sweep**. Self-hosted: a task in `main.rs`. Hosted: for each church when
  it's opened, plus a slow background pass over idle churches with limited concurrency. Cluster:
  each node sweeps the churches it serves. One function, `retention::sweep(conn, now)`, is used
  by all three, so it's tested once.
* **B2. Self-service rights for organisers** (M, **built**: `src/privacy.rs`). Status pages for both bookings
  (`/booking/<token>`) and loans (`/status/<token>`) get:
  * **Download my details** (**built**, `src/mydata.rs`): a JSON file (`GET
    /api/public/{bookings,requests}/<token>/data`) with an `about` section (who holds it, why, who
    sees it, where it came from, how long it's kept, their rights) and every field of the request,
    plus WhatsApp messages sent about it. The home page's **Your requests on this device**
    downloads all saved requests at once, skipping any that have gone. Left out: staff's private
    notes and who decided (see the open question), and the link's token.
  * **Your details:** the page shows the contact details held, not only the event.
  * **Correct my details:** name, organisation, email and phone (`PUT …/<token>/contact`),
    recorded in the audit log and shown to staff on the request.
  * **Pause** (`paused_at`, migration 6): first built as self-service, then moved to admins only
    (B4) on 2026-12-02. Staff see "Paused at the organiser's request" instead of the name, contact
    details, notes, title and status link, nothing is sent, and approving, declining, editing and
    asking groups are refused until it's resumed. The 12-month clock keeps running; an admin can
    hold it (B4).
  * **Delete my details** (`POST …/<token>/delete`, `anonymised_at`, migration 6): pending
    requests are cancelled and depersonalised at once. Requests that are declined, cancelled or
    finished are depersonalised at once. Approved requests still to happen offer **Cancel and
    delete**, because the church needs a contact for a booking it's honouring. Equipment that's
    out can't be deleted until it's back. `privacy::depersonalise_booking`/`_loan` are what B1
    will run.
  * **Forget on this device**, per request and for all of them.
* **B3. Self-service rights for staff** (S, **built**). **Settings → Your account**: **Download my data**
  (**built**: account, signed-in devices, requests they decided as references only, WhatsApp
  messages sent to them; never the password hash, session tokens or organisers' details). Staff
  can also edit their own name and email (today only an admin can; they can already edit their
  phone), and **Delete my account** (with the existing last-admin check). When an account is deleted, its
  name in `decided_by` becomes "Former staff member".
* **B4. Data requests page for admins** (M). **Settings → Data requests**: search by email,
  phone or name across `users`, `groups`, `loans`, `bookings`, `events` (from bookings) and
  `occurrence_overrides.note`. Results link to each record. **Download** builds the same JSON
  as B2 across every match; **Erase** depersonalises every match in one transaction, the same
  way as B1. Approved future bookings are listed first: cancel them, or remove only the contact
  details. Groups have their contact removed, or are deleted. Staff accounts are deleted (with
  the existing last-admin check). **Pause** (restriction) is here only, for anyone who asks, and an
  admin can also **hold** a record past its 12 months (a legal claim), with a reason. Objection is
  handled by Erase. The page reminds admins to check identity and of the one-month deadline.
  Each request is written to the audit log with counts only (never the details searched for).
  Ship the CLI first (`roomlog person find|export|erase [--church <address>]`, the same code)
  if the page isn't ready by launch.
* **B5. Backups never bring erased data back** (M). Every erasure (B2, B4) is written to an
  **erasure journal** (`erasures(id, at, table, row_id)`, migration 6). `restore`, and the
  automatic restores on start and takeover (`cli.rs`, `tenancy.rs`, `cluster/node.rs`), re-apply
  the journal and run the retention sweep before serving. The privacy notice says copies age out
  within 30 days.
* **B6. Deleted churches really go** (M). `trash/` copies are purged after 30 days, swept
  daily. Church deletion records `(church_id, purge_after)` in a `deletions` table in
  `control.db`. After the grace period, the server (or the control service in a cluster)
  deletes the church's `churches/<id>/` replica prefix and its `backups/` files. The README line
  "Copies of deleted churches stay until you remove them" is replaced.
* **B7. Self-service closing** (M). **Settings → Close this church** (Admin, hosted only). It
  offers the export, asks for the password again, suspends the church at once, and deletes it
  after 30 days unless it's reopened. Deletion then goes through B6.
* **B8. Smaller retention fixes** (S). Self-hosted pre-upgrade backups keep the newest 2, like
  hosted mode (`db.rs` `open_with_backup`). Expired sessions are cleared in the daily sweep, not
  only at login.

### Phase C: access control and security (High G7, G8, G9, G15; C3 and C6 are Blockers)

* **C1. Contact details on a need-to-know basis** (M). Organiser email and phone: only for the
  **Bookings** role on bookings, **AV** on loans, and Admin. Group contact details: **AV** and
  Admin, who need them for "who to ask". Everyone else sees names only. Enforce this in the API
  DTOs (`BookingDto`, the loan list and detail, `list_groups`), not only in the UI. The calendar
  never includes contact details.
* **C2. Audit log** (M). Migration 6 adds `audit_log(id, at, user_id, username, action,
  target_type, target_id, detail, client)`. `detail` never holds personal data values, and
  `client` is the IP address with the last octet (IPv4) or last 80 bits (IPv6) zeroed. Record:
  logins (successful and failed), logouts, password changes, account create/update/delete and
  role changes, exports, rights requests (B2–B4), retention runs (counts), settings changes, and
  church closing. It's kept as long as B1 says, and shown under **Settings → Activity**.
* **C3. Security headers** (S, Blocker). In `main.rs`, for every response:
  `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'none';
  form-action 'self'`, `Referrer-Policy: no-referrer` (status tokens are in URLs), and
  `Permissions-Policy` with everything off. Also `Strict-Transport-Security` when
  `COOKIE_SECURE=1`. Check how `h(..., { style })` sets styles: properties set through the
  CSSOM are allowed, but `setAttribute('style', …)` would need `style-src 'unsafe-inline'`.
  In hosted mode, make `COOKIE_SECURE` default to on.
* **C4. Sessions** (S). Add `sessions.last_seen_at`, with an idle timeout of 7 days, inside
  today's 30-day maximum. **Settings → Your account** lists your devices and has "log out
  everywhere".
* **C5. Two-factor sign-in** (M). TOTP with recovery codes, an option for everyone. The operator
  can require it for admins on hosted servers (`REQUIRE_ADMIN_2FA=1`), and the CLI
  `reset-password` also resets 2FA.
* **C6. Encryption and transport** (M, Blocker for hosting). Optional client-side encryption of
  replicas with `REPLICA_KEY` (AES-256-GCM per object, key never stored with the copies), or at
  least document and check SSE on the bucket. Cluster: either TLS between router, node and
  control (`https://` `CONTROL_URL`/`NODE_ADDR` with a CA file), or document a private network
  (WireGuard or VPC) as a hard requirement in `docs/scaling-and-deployment.md`. Document
  full-disk encryption for `DATA_DIR`.
* **C7. Safer export** (S). Ask for the password again, record it in the audit log, and offer
  "leave out staff passwords" (set them to unusable hashes; staff use `reset-password` after
  moving).
* **C8. Logs** (S). Truncate IP addresses in the rate-limit log line, as in C2. Set log
  rotation in every Compose file (`logging: options: max-size/max-file`) and document journald
  retention for the systemd unit. Caddy's access log stays off, as now.

### Phase E: what the public sees (Medium G12, G13, G14, G18)

* **E1.** Add `events.public_title` (migration 6). Existing events stay as they are; new events
  linked to a group default to "Booked". The event form explains the choice.
* **E2.** Hints next to free-text fields: "Don't record health or other sensitive details here."
* **E3.** Turning an organiser into a group asks whether they agreed to be a regular contact,
  then sets `contact_informed_at` (A4).

("Forget on this device" moved into B2.)

### Phase F: paperwork and process (Blockers G2, G11 and Medium G16; no code)

* A RoPA for the operator (platform data, processing for churches) and a template RoPA for
  churches, built from the inventory above.
* A DPIA for the hosted service, because special-category data is likely. Write a church
  template too.
* A breach runbook covering both regimes. Find the scope from the audit log (C2). Notify the
  churches affected without undue delay (aim for 24 hours, so they can meet their own 72 hours
  to the ICO or EU authority), using the `dp_contact_email` list from A1
  (`roomlog church contacts`).
* Handling rights requests sent to the operator: pass them to the church within a few days. The
  operator has no reason to answer them itself.
* Confidentiality terms for anyone with server access. A UK operator pays the ICO fee; appoint
  an Art. 27 representative in the other jurisdiction if serving churches there.
* An external penetration test before launch.

## Deferred: WhatsApp

Not part of this plan (decided 2026-12-01). It stays self-hosted only, as today, and RoomLog in
hosted mode never queues messages. What to fix when it comes back:

* Group contacts are messaged without opting in (`whatsapp.rs:1176`).
* The helper stores every incoming message from anyone until delivered, and logs message bodies
  when it drops one (`events.go:234, 274`).
* Organiser opt-in records no time or wording.
* The unofficial link can't come with a DPA from Meta, breaks WhatsApp's terms, and sends data
  to the US. The likely way forward is the official Cloud API under the church's own Meta
  business account, or email.

Until then, the README's WhatsApp section says it isn't suitable for a church that needs to show
GDPR compliance. B2/B4 exports and erasure include the `whatsapp_outbox` rows for a person, so
a self-hosted church using it isn't left with a gap.

## Order of work

1. **Before sign-up is opened (every Blocker):** A1–A3, A5, B1, the rest of B2 and B3, B4 (CLI
   at least), B5–B7, C3, C6, F. (Downloads are done.)
2. **Soon after:** B3, B4 in the web app, C1, C2, C4, C7, C8, A4, E1.
3. **Then:** C5, E2, E3, B8.

Migration 6 (on the `gdpr` branch; it already adds `paused_at` and `anonymised_at`) should
gather every schema change above while it's unreleased (`anonymised_at`, `paused_at`,
`audit_log`, `erasures`, `contact_informed_at`, `events.public_title`,
`sessions.last_seen_at`) so churches upgrade once. `migrate-all` already handles the hosted
fleet.

## Decided (2026-12-02)

1. **Staff notes stay out of every copy a person gets**: their own download and the admin's
   Data requests copy alike, and so do staff names (who decided). They're the church's working
   notes. If someone formally asks for notes about them, the church decides, with advice if
   needed (`docs/data-protection/rights-requests.md`, "Exemptions").
2. **Data requests are Admin only.** People serve themselves in the normal cases: anyone with
   their status link, or the device they asked from, can download, correct, pause or delete
   without an admin. Admins are needed only when the link is lost, for group contacts, and for
   holds.
3. **No email for now.**
4. **Pause and delete stay separate rights, but only delete is self-service.** Pausing
   (restriction, Art. 18) keeps the details but stops them being used, and can be undone;
   deleting (erasure, Art. 17) can't. The law needs the church to be able to restrict when asked,
   not a button for it, and people confuse the two, so admins pause on request (Settings → Data
   requests) and the privacy notice says how to ask. Staff who want a break ask an admin to turn
   their login off.
