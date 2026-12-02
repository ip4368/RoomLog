# Retention schedule

**Proposed defaults — owner to approve before launch.** Changing a period in
Settings changes what the retention job does; update this file and the
privacy notices in the same change. `retention_months = 0` disables automatic
anonymisation (manual erasure still works) and must be justified in the RoPA.

| Category | Period | Action | Enforced by |
|---|---|---|---|
| Loans/bookings in end states (`returned`, `declined`, `cancelled`) | 24 months after `updated_at` (setting `retention_months`) | Anonymise organiser name/email/phone; clear notes/messages/`decided_by`; delete related outbox rows; keep dates/items/status for statistics | `POST /api/privacy/retention/run` or `roomlog privacy retention-run` |
| Open loans/bookings (`pending`, `approved`, `collected`) | While open | No automatic action | — |
| Groups, events, staff accounts | Until removed by staff; review annually | Manual delete/anonymise; disabled staff still retained until deleted or erased per person | Admin UI + privacy erase |
| `whatsapp_outbox` sent/failed | 90 days (existing) | Delete | Sender tidy-up (`src/whatsapp.rs`) |
| `whatsapp_outbox` still `pending` | 90 days | Mark failed, then deleted with above | Retention run |
| Sessions | 30 days absolute; 7 days idle | Delete expired on login + retention run | `src/auth.rs` + retention run |
| Replica snapshots (live churches) | Newest 10 + daily for 30 days (existing) | Prune | `src/replica.rs` |
| Deleted-church replica snapshots | Until purged | Delete all snapshots for that church | `roomlog privacy purge-church-copies` |
| `trash/` copies (multi delete) | 30 days grace | Delete files older than grace | `roomlog privacy purge-trash` |
| Pre-upgrade backups | Newest 2 per church (multi, existing); single-mode beside DB | Prune | `src/tenancy.rs` (multi); operator for single |
| Audit log | 24 months | Delete older rows (ids/counts only, no message bodies) | Retention run |
| Rights requests (completed) | 36 months | Delete | Retention run |
| App/container/journal logs | [operator to set, e.g. 30–90 days] | Rotate/delete | Host config — **not in repo** |
| Helper `roomlog_polls` | 90 days | Delete on helper start + save | `whatsapp-helper/events.go` |
| Helper `roomlog_events` | Until delivered to RoomLog | Delete on delivery; undelivered rows need operator review | `whatsapp-helper/events.go` |

## Backups and erasure

Erasure/anonymisation applies to the live database immediately. Copies age
out per the table above; a restore from a pre-erasure snapshot can resurrect
erased data. After any restore, re-run the retention job and re-apply any
erasure completed after that snapshot (check the rights-request log).
For church exit, purge snapshots and `trash/` copies as part of the same
ticket — do not treat “deleted” in the control plane as erased.
