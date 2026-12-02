# Subprocessor register

Complete one row per *live* deployment. “In code” means the provider is
chosen by configuration, not that the named vendor is in use. Never copy a
code default (e.g. S3 `us-east-1`) into this register as a fact.

| # | Subprocessor [legal name] | Purpose | Data | Location(s) | Transfer basis | DPA signed? | Notes |
|---|---|---|---|---|---|---|---|
| 1 | [Host / VPS] | Runs RoomLog + tenant DBs | All tenant data | [region] | [ ] | [date] | Disk encryption: [ ] |
| 2 | [ACME CA, e.g. Let's Encrypt — confirm issuer Caddy uses] | TLS certificates | Domain, IP | [ ] | [ ] | [terms] | Caddy default; pin/record issuer |
| 3 | [DNS provider — only if wildcard/Tunnel used] | DNS / cert challenge | Domain, IP | [ ] | [ ] | [ ] | Commented example in `deploy/multi/Caddyfile` |
| 4 | [Object store — only if `REPLICA_URL` is S3] | Encrypted? snapshots (plaintext SQLite) | Whole DBs | Bucket region: [ ]; SSE: [ ] | [SCC/IDTA/TIA ref] | [ ] | HTTPS enforced in code; lifecycle for deleted churches: [ ] |
| 5 | Meta / WhatsApp — only if helper enabled | Message delivery (unofficial linked-device client) | Phones, titles, times, status links, votes | [unknown — assess] | [assess; no in-repo contract] | [ ] | **Hosted launch: keep off until contracted or replaced.** See DPIA |
| 6 | Staff mail/SMS clients (`mailto:`/`sms:` drafts) | Staff-chosen contact | Drafted message incl. organiser/event | Staff device/provider | Controller-to-recipient disclosure | n/a | Copies sit outside RoomLog; church policy applies |

Not used (verified absent in code at audit): analytics, advertising,
payments, hosted fonts/CDNs, SMTP/SMS sending providers, maps, error-tracking
SaaS. Re-verify on dependency changes (`Cargo.toml`, `whatsapp-helper/go.mod`,
`static/`).

Change process: give hosted churches the DPA notice period before adding or
replacing a subprocessor; record objections and outcomes here.
