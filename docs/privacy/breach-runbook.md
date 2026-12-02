# Breach runbook (Articles 33–34)

Clock starts at **awareness**. Target: supervisory notification within 72
hours where required (controller's duty); processor→controller notice within
the DPA period. Keep a breach register (even for non-notifiable incidents):
ID, discovered/aware times, churches/people affected, data, likely
consequences, measures, decisions, notifications.

Contacts (complete before launch): Incident lead [ ], DPO/privacy owner [ ],
host [ ], bucket [ ], supervisory authority [ICO / lead SA], legal [ ].

## 1. Contain (first hour)

1. Preserve evidence: snapshot logs/audit before rotation; do not wipe.
2. Stop the bleed: suspend affected church (`church suspend` / cluster
   suspend), disable accounts, rotate `CLUSTER_SECRET`/S3 keys/helper tokens
   if implicated, revoke sessions by disabling users or deleting sessions.
3. If a DB/backup/S3 object may be exposed, assume **plaintext = readable**
   (no encryption safe harbour). Restrict bucket/host access immediately.

## 2. Scope (hours 1–24)

- Which church files? Tenant isolation means start per-file: list churches,
  snapshot times (`roomlog snapshots --church <slug>`), restore point-in-time
  to scratch for comparison (`restore` / `restore-drill`).
- Who accessed/exported what? Query `audit_log` (Settings → Privacy → Audit,
  or SQLite read-only on a copy): logins, exports, privacy exports/erasures,
  user changes, deletes. Note audit starts at deployment of this feature —
  earlier access may be unprovable; say so honestly.
- Which people? Use per-person export on a **copy** to enumerate affected
  subjects; count by category (staff/organisers/group contacts, Art 9 data).

## 3. Assess and decide

Record: nature, categories/approx. numbers, likely consequences (weight Art 9
religion data, children, bearer links, password hashes if export/DB taken),
and measures. Decide notify authority (risk to rights) and notify people
(high risk) with reasons. Phased notification is allowed if facts emerge.

## 4. Notify

- Processor → each affected controller church: facts, categories, contact
  point, likely consequences, measures, recommended subject wording.
- Controller → authority within 72h (or explain delay); → affected people in
  plain language without undue delay if high risk. Force password resets if
  hashes/sessions may be compromised; rotate organiser links by cancelling/
  reissuing affected requests where links leaked.

## 5. Recover and learn

Restore from a known-good snapshot to scratch first, verify, then place;
re-run retention and re-apply post-snapshot erasures. Tabletop this runbook
before hosted launch and annually; record date/attendees/gaps in the register.
