# Fulfilling data-subject rights in RoomLog

For church admins (Admin role). Log every request in **Settings → Privacy →
Requests** on receipt (starts the one-month clock; +2 months only for complex
cases with notice). Verify identity proportionately — a status link alone
proves possession of the link, not identity for a full DSAR; use a second
check (known email/phone callback) and record what you did. Never send the
whole-church database export as a DSAR reply (it contains everyone else).

| Right | In product | Path |
|---|---|---|
| Access / portability (15, 20) | Person search → per-person JSON export (audited) | Privacy → People → search email/phone/name → Export. Add Art 15(1) info (purposes, recipients, retention, source) from RoPA in your covering letter. |
| Rectification (16) | Loan contact patch + booking contact patch (any status); group/user edit | Loan/booking page edit, or Privacy export to find records first. |
| Erasure (17) | Erase/anonymise cascade across loans, bookings, groups, `decided_by`, outbox; staff anonymisation | Privacy → People → Erase (choose anonymise to keep counts, delete to remove end-state records). Then purge copies per schedule; note backup ageing in reply. |
| Restriction (18) | `restricted` flag stops WhatsApp and flags records | Privacy → People → Restrict. Keep data, don't otherwise process until resolved. |
| Objection (21) | Record as rights request; restrict while balancing; stop WhatsApp/public-title via preferences | Organiser can self-serve WhatsApp/title withdrawal from status link. |
| Withdraw consent (7(3)) | Selective preferences endpoint (no need to cancel) | Status page toggles; staff can also untick on pending records. |
| Account/church exit | Whole-DB export (Admin, audited) + operator deletion | Settings → Your data → Download. Hosted church deletion is operator-run (`church delete` + purge commands); confirm completion in writing. |

Refusals/exemptions: record the ground in the request log and tell the person
about complaint routes ([authority] + court). If RoomLog staff/operator help
is needed (e.g. replica purge), raise it the same day — the clock does not pause.

CLI (operator): `roomlog privacy retention-run [--dry-run] [--church <slug>]`,
`roomlog privacy purge-trash`, `roomlog privacy purge-church-copies --church <slug>`.
Single mode acts on `DATABASE_PATH`; multi mode needs `--church` except
`purge-trash` (whole `DATA_DIR/trash`).
