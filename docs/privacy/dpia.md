# Data Protection Impact Assessment (Article 35)

**Status:** draft for owner sign-off. **Date:** [ ]. **Owner:** [ ].
**Scope:** RoomLog (Rust/SQLite per-church DBs + optional WhatsApp helper)
for room bookings and equipment loans, in single, multi, and cluster modes.

## 1. Why a DPIA

Large-scale special-category data is likely at hosted scale: named people
linked to church groups, events, bookings, and loans reveals religious
belief (Article 9). Add children's activities, vulnerable people who may
use churches, systematic WhatsApp messaging, and a public busy-times
calendar. Treat a DPIA as required before hosted launch (Art 35(3)(b)).

## 2. Description

Purposes, data, flows, and retention: see `ropa.md` and
`retention-schedule.md`. Notable design points: one SQLite file per church
(no shared tenant column); no uploads/photos; attendees are counts only;
staff always decide (no Article 22 automated decisions); public forms need
no account and return a bearer status link; replicas are whole-DB snapshots.

## 3. Necessity and proportionality

- Minimised: email **or** phone suffices on public forms; only used fields
  collected; count-only attendees; no analytics trackers.
- Purpose-creep risk controlled: booking→group promotion now records source
  and requires disclosure; WhatsApp group asks require recorded `whatsapp_ok`.
- Disclosure minimised: external booking titles hidden unless opted in;
  per-event `is_private`; equipment public notes split from staff notes;
  organisers never receive group contacts.
- Residual: free-text notes (4,000 chars) remain the main over-collection
  vector. Mitigation is prohibition + warnings + erasure, not classification.
  If that proves unenforceable in practice, revisit with a restricted role
  or structured fields — record the review date here: [ ].

## 4. Risks and mitigations

| Risk | Severity before | Mitigations in product/process | Residual |
|---|---|---|---|
| Indefinite retention; erasure defeated by copies | High | Retention anonymisation job; per-person erase cascade; trash/snapshot purge commands; schedule published | Medium — restores can resurrect; runbook requires re-applying erasures |
| Unlawful Art 9 reliance (9(2)(d) exceeded by public/WhatsApp/S3 disclosures) | High | Consent gates + provenance; private events; RoPA forces a recorded condition; WhatsApp off in multi mode | Medium/High until each church records a valid condition |
| Children: no age/parental flow; youth events public by name/location/time | High if child-directed | Adult-organiser assumption stated; `is_private`; non-bookable-room option; owner decision gate | Medium — depends on real church practice [verify] |
| Safeguarding/Art 10 data typed into notes, visible to all staff, kept forever | High if it happens | Prohibit + warn; role-scoped `admin_notes`; erase tooling; no safeguarding role claims | Medium — policy-dependent; audit samples recommended |
| Plaintext DB/backups/replicas (theft = full breach, no Art 34(3)(a) relief) | High | Host/bucket encryption to evidence; hashed session tokens; least-privilege file access | Medium/High — **field encryption not implemented** |
| Bearer status links forwarded/stored indefinitely | Medium | Rate limits; closed-record expiry; selective withdrawal; device-forget control | Medium — tokens still plaintext (staff/WhatsApp need links) |
| Over-broad staff reads; single-factor whole-DB export | Medium/High | Cross-role contact/`admin_notes` redaction; audited export; privacy tools Admin-only; TOTP MFA + step-up for export/account changes | Low/Medium — enrolment still voluntary unless owner mandates it (decision #10) |
| WhatsApp unofficial channel (Meta terms, transfers, ban) | High if enabled | Single-mode only; opt-ins; helper prune/log minimisation; DPA/DPIA gate | High if enabled without contract — keep off hosted |
| Cluster internal HTTP + one shared secret | High in cluster mode | Per-node HMAC identities + roles (`CLUSTER_KEYS_FILE`); optional mTLS everywhere (`CLUSTER_TLS_*`, `CLUSTER_REQUIRE_TLS=1` refuses plain HTTP) | Medium with mTLS on; High remains on plain HTTP + legacy shared secret — evidence per deployment |
| Breach cannot be scoped in 72h | High | Per-church files + audit log + person export + runbook/tabletop | Medium |

## 5. Consultation and sign-off

- Data subjects / representatives consulted: [or why not appropriate].
- DPO/privacy-owner advice: [ ]. Prior consultation (Art 36) needed? [No/Yes + outcome].
- Approved by: [name, role, date]. Review triggers: enabling WhatsApp or S3
  replication, opening sign-up, entering a new territory, supporting
  safeguarding data, or any High residual risk materialising.
