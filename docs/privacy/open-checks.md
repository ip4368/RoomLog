# Open checks — results

Closes the "unresolved" list from the GDPR code audit. Re-run and re-date on
material change. Deployment-specific rows stay in `evidence-pack.md`.

## Git-history scan (run 2026-12-01 on this checkout, 56 commits)

Commands (see evidence pack): path scan found **no `.db`/`.env`/secret paths
ever committed**. Content scan hits were code identifiers (`hash_password`,
env-var references) and known test/example values (`correct horse`,
`password1`, test webhook secret, cluster-demo password) — test fixtures,
not credentials. Email scan found only `@example.org` demo addresses and
fake WhatsApp test JIDs (`07700 900xxx` Ofcom-style fictional numbers).
**Verdict: no real personal data or credentials in history.** Untracked
`roomlog.db`/`demo.db` in a working tree are gitignored; treat them as live
data (owner-only perms now applied on open) and never commit them.

## Copy-path inventory (tools/examples/deploy-test)

| Path | What it copies | Control |
|---|---|---|
| `examples/loadtest.rs` | Clones its own demo-seeded `church1` up to N times under `--data` | **Guard added:** refuses any data dir holding slugs it didn't create (`church<N>`), so real data can't be cloned by pointing `--data` wrong |
| `tools/downgrade_v3_to_v2.py` | `VACUUM INTO` backup beside the DB, then rewrites in place. Only accepts schema v3 (refuses current v7 — stale by design) | Backup now chmod 0600; header says delete it once proven. Treat output as a backup under the retention schedule |
| `tools/cluster-demo.sh` | Creates demo churches via CLI in a scratch cluster | Demo passwords are test values; never point at production `CONTROL_URL` |
| `tools/make_icons.py` | Renders PNG icons from SVG | No personal data |
| `deploy/test/` compose | Local test stack volumes | Test data only; volumes follow host disk-encryption evidence |
| Restore-drill scratch (`src/cli.rs`) | Restores a copy to a temp dir, deletes it after | Already deleted after run; temp dir inherits host encryption |

## Article 10 (criminal-offence data)

RoomLog has no offence fields. Risk is safeguarding free-text (allegations,
convictions) in notes. Position: **prohibited** (decisions #7) — warnings in
UI, erasure tooling, role-scoped `admin_notes`. If a church has recorded such
data historically, it needs its own Article 10 condition under national law
(e.g. UK DPA 2018 Sch 1) plus an appropriate-policy document; RoomLog cannot
supply that condition. Audit sample of notes fields is recommended at launch.

## Article 88 / staff & volunteer monitoring

`decided_by`, audit log (logins, decisions, exports), WhatsApp vote
attribution and rate-limit IPs are staff monitoring. Controls: staff privacy
notice (`privacy-notices.md` §3) names the audit log; audit details carry ids
and counts, not message content; retention 24 months for audit rows;
anonymising a staff account clears its `decided_by` history. Churches must
still pick and record their employment-context basis and tell volunteers at
account creation (the Users page is the moment to do it).

## ePrivacy / PECR beyond storage

- WhatsApp `ask_group`: transactional availability asks to a known group
  contact, now gated on recorded `whatsapp_ok`. Never use for marketing.
  Organiser updates are opt-in with provenance + self-serve withdrawal.
- `sms:`/`mailto:` drafts open the staff member's own client; the resulting
  mail/SMS copies live outside RoomLog under the church's own retention.
  Churches should prefer tracked channels for anything sensitive and must not
  treat the draft body (organiser + event) as internal-only once sent.
- Direct marketing is out of scope for RoomLog: there is no bulk-messaging
  feature. Adding one needs a fresh PECR assessment + soft opt-in/consent.

## Article 12 format & Articles 77–82 remedies

Notices ship in plain language on `/privacy` with the church's contact.
Still operator/church duties (record per deployment): name the supervisory
authority + complaint route in the final notice text, offer non-digital
request routes (the rights log accepts requests however received), and use
proportionate identity checks — a status link alone is not DSAR identity
proof (see rights procedure). Child-appropriate wording is only required if
decision #6 flips to child-directed; until then forms state the
adult-organiser assumption implicitly via notices — make it explicit in the
church's own terms if children in fact book directly.

## Cluster demo note (pre-existing, not a privacy regression)

`tools/cluster-demo.sh` control-away checks ("reads still work" ×2,
"changes are refused") fail intermittently in this environment **also on the
base commit before the GDPR changes** (verified by stashing and re-running:
identical 3 failures). The race: control is killed ~0.1s after a failover
decision, before router/node maps propagate. Tracked here so nobody
misattributes it; the GDPR cluster work (HMAC identities, mTLS) is covered
by unit tests plus a dedicated mTLS smoke test instead.

## WhatsApp helper stores (closed by minimisation)

The helper no longer forwards or stores chat text/reactions (RoomLog only
acts on poll votes); polls prune after 90 days; event bodies are deleted on
delivery and never logged. The remaining whatsmeow session store
(`whatsapp.db`: device keys, LID mappings) is a credential, not a message
archive — protect the `whatsapp-data` volume like a password and record it
in the RoPA as such.
