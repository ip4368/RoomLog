# Phase 0 decisions register

Status key: **ASSUMED** = the running default below is implemented, but the
product owner (with legal advice) has not yet confirmed it. Nothing in this
file is a signature. When the owner decides, change the status to **Decided**,
add name/date, and update the linked artefact in the same commit.

| # | Decision | Adopted default (implemented) | Status | Owner/date | Change via |
|---|---|---|---|---|---|
| 1 | Launch scope + sign-up posture | Hosted-capable; `SIGNUP=closed` unless operator opens it. Open signup requires terms/DPA acceptance. | ASSUMED | — | `SIGNUP` env; DPIA review |
| 2 | Territories / regime / representatives | Build to UK GDPR + EU GDPR common denominator. Per-deployment regime still unrecorded until operator + church establishments are known; product records `establishment_country`. No Art 27 representative appointed. | ASSUMED — **blocks naming a lead authority** | — | RoPA header per deployment |
| 3 | Retention periods | End-state loans/bookings anonymised after 24 months (`retention_months`); outbox 90d; sessions 30d/7d-idle; audit 24mo; rights log 36mo; trash purge 30d. | ASSUMED | — | Settings + `retention-schedule.md` |
| 4 | Article 9 condition | None asserted by the product. Churches must record their own (9(2)(d) only if its no-external-disclosure condition truly holds for their use). | ASSUMED — **per-church, open** | — | RoPA per church |
| 5a | WhatsApp helper | Off in hosted multi/cluster (code-enforced); single-mode opt-in only, DPIA-gated. | ASSUMED | — | Env + DPIA |
| 5b | S3 replication + region | Off unless `REPLICA_URL` set. No provider/region assumed; unset `S3_REGION` warns (default `us-east-1` kept only for compatibility). | ASSUMED — **per-deployment, open** | — | Env + subprocessors register |
| 6 | Children / youth publicity | Forms treated as adult-organiser; youth/sensitive events should use `is_private` or non-bookable rooms. No child-directed flow. | ASSUMED | — | DPIA; product change if child-directed |
| 7 | Safeguarding/pastoral notes | Prohibited in RoomLog (UI warnings; no restricted safeguarding role). Use a dedicated safeguarding system. | ASSUMED | — | DPIA; product change if reversed |
| 8 | Privacy owner / DPO | Unnamed. Per-church `privacy_contact` must be set before launch; DPO need unassessed. | ASSUMED — **open** | — | Settings + RoPA |
| 9 | Joint controllership (Art 26) | Working assumption: church controller / operator processor (+ operator controller for signup data). Umbrella-body and Meta positions untested. | ASSUMED — **open** | — | DPA or Art 26 arrangement |
| 10 | Volunteer friction (MFA, least privilege) | TOTP MFA available per account; whole-DB export always needs step-up; contacts/notes role-scoped. MFA not yet mandatory for admins. | ASSUMED | — | Account settings; policy to mandate |
| 11 | At-rest encryption | No field/SQLCipher encryption. Substitute: full-disk/volume encryption + bucket SSE, evidenced per deployment, plus `secure_delete`, 0600 files, hashed session tokens. See `at-rest-decision.md`. | ASSUMED | — | Evidence pack per deployment |
| 12 | Cluster transport | Per-node HMAC identities required when `CLUSTER_KEYS_FILE` set; TLS (mTLS-capable) when `CLUSTER_TLS_*` set; otherwise private-network assumption + startup warnings. `CLUSTER_REQUIRE_TLS=1` refuses plain HTTP. | ASSUMED | — | Env + PKI issuance record |

## Conditional regime determination (for decision 2)

Apply per deployment; fixtures in code prove none of this:

- EEA-established church → EU GDPR Art 3(1); lead SA only if cross-border (Art 56).
- UK-established church → UK GDPR + DPA 2018, ICO; EU GDPR only via EU establishment/targeting.
- AU-only, no EU/UK targeting → AU Privacy Act/OAIC (assess APP-entity status).
- Non-EU operator offering services to people in the EU → Art 3(2) + Art 27 EU representative (separate UK representative for UK targeting); no one-stop-shop.

Record for each live deployment: operator entity + establishment, mode +
`SIGNUP`, each church's establishment country, subject locations/targeting
evidence, host + replica + WhatsApp locations, representatives, lead-SA view.
