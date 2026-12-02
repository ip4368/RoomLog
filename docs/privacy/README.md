# Privacy & GDPR — start here

This folder is RoomLog's data-protection pack. It turns the GDPR gap audit
into artefacts an operator and a church can actually use. Read this page
first, then work through the decisions below before opening hosted sign-up
to a new organisation.

> This pack is an engineering and governance aid, not legal advice. Have it
> reviewed by a qualified adviser in each territory you serve.

## Operating model (assumed throughout)

- **Each church is controller** for the personal data in its own tenant
  database (staff, organisers, group contacts).
- **The hosted RoomLog operator is processor** for that tenant data under
  Article 28, and **controller** for platform sign-up account data
  (church name, first admin identity, subdomain, time zone).
- **Single-church self-hosting:** the church is controller and operator;
  there is no separate RoomLog processor. Host, certificate authority, and
  any replica/WhatsApp providers remain the church's processors.

If a diocese, network, or umbrella body sets purposes for member churches,
or the operator determines purposes beyond providing the software, test for
joint controllership (Article 26) before relying on the model above.

## Decisions only the owner can make

Code enforces defaults for these, but defaults are not decisions. Record
each answer, with date and owner, before hosted launch:

| # | Decision | Code default today | Where recorded |
|---|----------|--------------------|----------------|
| 1 | Launch scope: self-host only, or hosted multi/cluster? `SIGNUP` open/closed? | Closed unless `SIGNUP=open` | DPIA + RoPA header |
| 2 | Territories served; governing regime(s); Art 27 EU/UK representatives; lead authority | Unknown — product now records `establishment_country` per church if set | RoPA + notices |
| 3 | Retention period per category; erase vs anonymise for history | 24 months to anonymise end-state loans/bookings (`retention_months`) | Retention schedule |
| 4 | Article 9 condition(s) for religion-revealing data; which external disclosures continue | No condition recorded; disclosures gated where noted | RoPA |
| 5 | Keep/drop WhatsApp helper; keep/drop S3 replication; provider + region if kept | Off unless env configured; S3 default region warns | Subprocessors + DPA |
| 6 | Child-directed? Youth-event publicity rule | Adult-organiser assumption + per-event `is_private` | DPIA + notices |
| 7 | Safeguarding/pastoral notes: prohibited in RoomLog, or restricted-role support? | Prohibited by UI warning; no safeguarding role | DPIA |
| 8 | Privacy owner identity; DPO needed? | Unnamed — set `privacy_contact` per church | Notices + RoPA |
| 9 | Article 26 positions (operator/church, church/Meta, umbrella bodies) | Untested | DPA / Art 26 arrangement |

## Contents

- `decisions.md` — Phase 0 decisions register (defaults assumed until the owner confirms).
- `at-rest-decision.md` — encryption-at-rest decision and its evidenced substitute.
- `evidence-pack.md` — Phase 4 live-deployment evidence checklist (+ `roomlog privacy evidence`).
- `open-checks.md` — git-history scan, copy-path inventory, Article 10/88/ePrivacy assessments.
- `ropa.md` — records of processing (Article 30) for operator and church.
- `retention-schedule.md` — how long each category is kept, and what the
  retention job does.
- `privacy-notices.md` — model Article 13/14 wording for sign-up, public
  forms, staff, and group contacts. The app shows short-form notices and a
  Privacy page generated per church; keep both in step.
- `dpa-template.md` — Article 28 template for hosted use. **Template only.**
- `subprocessors.md` — subprocessor register to complete per deployment.
- `dpia.md` — data protection impact assessment (Article 35).
- `breach-runbook.md` — 72-hour breach process (Articles 33–34).
- `rights-procedure.md` — how a church admin fulfils access, rectification,
  erasure, restriction, objection, and portability in the product.

## What the product now does (and does not)

Does: per-person search/export/erase/restrict, retention anonymisation,
audit log, consent provenance for WhatsApp/public-title opt-ins, HTTPS-only
replica endpoints (loopback excepted), secure-by-default cookies behind
HTTPS, security headers, hashed session tokens, rate-limited status links.

Since added: TOTP MFA with recovery codes, step-up confirmation for export
and staff-account changes, per-node HMAC cluster identities with optional
mTLS (`CLUSTER_KEYS_FILE` + `CLUSTER_TLS_*`), and the
`roomlog privacy evidence` generator. Does not (yet): field-level encryption
(see `at-rest-decision.md` for the evidenced substitute), hashed organiser
capability tokens (staff/WhatsApp links need the token; see DPIA residual
risks), certificate-CN-to-identity binding (PKI discipline instead), or
automatic discovery of your live host/bucket settings. Do not claim them.
