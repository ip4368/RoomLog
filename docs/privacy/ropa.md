# Records of processing (Article 30)

Complete the bracketed fields per deployment. Keep one operator record and
give each hosted church the church table to adopt as its own.

Controller/processor identities, establishment countries, representatives,
and DPO/privacy-owner contacts go in the header of each live copy — they
cannot be derived from code.

## Operator as processor (hosted multi/cluster) — Article 30(2)

- Processor: [legal name, address, contact, representative if Art 27 applies]
- DPO / privacy owner: [name, contact]
- Controllers: each hosted church (list in control plane; export on request).

| Processing | Data subjects | Categories (source tables) | Recipients / subprocessors | Transfers | Security (Art 32 summary) |
|---|---|---|---|---|---|
| Hosting tenant DBs (one SQLite file per church) | Staff, organisers, group contacts | Users, groups, loans, bookings, events, outbox, audit log (`src/db.rs`) | Host/VPS; ACME CA for certs | Host region: [ ] | Per-file isolation, Argon2, rate limits, audit log, TLS via proxy |
| Continuous replication (optional) | As above (whole-DB snapshots) | Full DB copies (`src/replica.rs`) | S3-compatible or file store: [provider] | Region: [ ]; mechanism: [SCC/IDTA/none-needed] | HTTPS enforced (loopback excepted); bucket encryption: [evidenced?] |
| Operator support/CLI | As above | Full DB via backup/restore/reset | Operator staff: [roles] | — | Audited where in-app; CLI use logged off-system: [process] |
| Platform sign-up (operator as controller) | Church admins | Church name, subdomain, admin name/email/username, time zone, establishment country if given (`src/platform.rs`) | Host | [ ] | As hosting |

Erasure: on controller instruction, delete tenant live file, purge `trash/`
copy, purge replica snapshots for that church (`roomlog privacy purge-church-copies`),
confirm in writing. See `rights-procedure.md` and the DPA template.

## Church as controller — Article 30(1)

- Controller: [church legal name], [address], privacy contact: [ ].
- Purposes and bases below are a **starting point**. The church must confirm
  its own Article 6 basis and Article 9 condition; RoomLog cannot pick them.

| Purpose | Subjects | Data | Art 6 basis [church to confirm] | Art 9 condition [confirm] | Recipients | Retention |
|---|---|---|---|---|---|---|
| Room bookings | Hirers/organisers, staff deciders | Name, organisation, email/phone, title/times/room, attendees count, notes, decision audit | [e.g. contract / legitimate interests] | Religion revealed by church affiliation: [e.g. 9(2)(d) if conditions truly met, else explicit consent / other] | Staff (role-scoped), processor, public calendar (title only if opted in / not private) | See schedule |
| Equipment loans | Organisers, staff, group contacts (availability asks) | As bookings + event name/location, items | [ ] | [ ] | Staff, processor, WhatsApp if opted in | See schedule |
| Groups directory | Group contacts | Name, phone/email, notes, source, WhatsApp permission | [ ] — note booking→group promotion is a further purpose; disclose it | [ ] | Staff; WhatsApp only if `whatsapp_ok` recorded | Until removed / reviewed |
| Church events diary | Groups, attendees by inference (counts only) | Title, room, group link, times, notes | [ ] | [ ] — public-by-name unless `is_private` | Staff; public (busy times) | Diary history: [ ] |
| Staff accounts | Staff/volunteers | Username, display name, email, phone (WhatsApp), password hash, roles, audit actions | [e.g. contract / legitimate interests; note Art 88 transparency] | Affiliation inferred | Admins | While active + schedule |
| WhatsApp updates (optional) | Opted-in staff/organisers; group contacts only with recorded permission | Phone, message bodies incl. status links, votes | Consent [provenance stored] | [ ] | Meta/WhatsApp via unofficial helper — see DPIA | Outbox 90 days |

Special-category warning: free-text `notes`/`admin_notes` can contain health,
pastoral, safeguarding, or criminal-offence (Article 10) data. Current policy
is **do not put it in RoomLog** (UI warns; no restricted role). If a church
needs safeguarding records, use a dedicated system and record that decision.
