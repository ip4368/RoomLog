# Data Processing Agreement — TEMPLATE (Article 28)

> **Template only — get legal advice before signing.** Brackets must be
> completed. This template assumes: church = controller, RoomLog operator =
> processor, hosted multi/cluster mode. It does not fit joint-controllership;
> use an Article 26 arrangement instead if purposes are jointly determined.

**Parties:** [Church legal name] (Controller) and [Operator legal name]
(Processor). **Main agreement:** [terms/order reference]. **Effective:** [date].

## 1. Subject matter, duration, nature, purposes

Provision of RoomLog room-booking and equipment-loan hosting: storage,
retrieval, backup/replication, and support, for the duration of the main
agreement plus return/deletion under §9. Data subjects: staff/volunteers,
room hirers and equipment borrowers, group contacts. Categories: contact
details, booking/loan details, group directory, staff accounts, optional
WhatsApp numbers/messages, audit logs. Special-category data: religious
belief revealed by affiliation/activity; no other special-category data is
intended (see §3).

## 2. Instructions

The Processor processes personal data only on documented instructions from
the Controller, including this DPA and the Controller's use of the product,
unless law requires otherwise (then it informs the Controller first where
permitted). The Processor will flag an instruction it believes infringes
data-protection law.

## 3. Controller responsibilities

Lawful basis and Article 9/10 conditions, notices, accuracy, and keeping
safeguarding/health/criminal-offence records **out of free-text notes**
unless a separate written variation with restricted access is agreed.
The Controller configures retention, public visibility, and WhatsApp use.

## 4. Confidentiality and people

Processor staff/access are bound by confidentiality. Operator/CLI access to
tenant files is limited to [roles], for [support/security purposes], and
recorded [in-app audit log / ticket system].

## 5. Security (Article 32)

Per-church database isolation; Argon2 password hashing; hashed session
tokens; role-based permissions and audit logging; rate limiting; TLS in
transit via [Caddy/host]; replica endpoints HTTPS-only (loopback dev
excepted); backup/restore with drills; vulnerability patching process:
[describe]. Encryption at rest: [disk/bucket measures actually in place —
do not claim field encryption; RoomLog stores SQLite in plaintext].

## 6. Subprocessors

Authorised subprocessors are listed in `subprocessors.md` [link/version].
The Processor will give [30] days' notice of changes; the Controller may
object and, if unresolved, terminate affected services. Equivalent duties
are flowed down in writing.

## 7. Help with rights and compliance

Taking into account the nature of processing, the Processor assists with
Articles 12–22 rights (product person-search/export/erase tools + export on
request within [5] business days), Articles 32–36 (security, breach, DPIA,
prior consultation), and makes available information reasonably needed to
demonstrate compliance, allowing audits on [30] days' notice during business
hours, subject to confidentiality and other tenants' security.

## 8. Breach notification

The Processor notifies the Controller without undue delay and no later than
[36 hours] after becoming aware of a personal-data breach affecting the
Controller, with known facts, likely consequences, measures taken, and a
contact point, updating as facts emerge. See `breach-runbook.md`.

## 9. Return and deletion

At the end of services, at the Controller's choice, return (whole-DB export)
and/or delete tenant data, then delete existing copies (`trash/`, backups on
rotation, replica snapshots via purge) within [30] days unless law requires
retention, and certify deletion on request.

## 10. International transfers

No transfer outside [UK/EEA] except as listed in `subprocessors.md` under
[SCCs / UK IDTA / adequacy] with transfer assessment available on request.
Replica region and WhatsApp (Meta) handling must be listed explicitly if used.

Signatures: [Controller] / [Processor], dates.
