# Phase 4 live-deployment evidence pack

No code review can prove a *deployment* compliant. For each live deployment,
collect the artefacts below, file them together (dated, named owner), and
only then mark that deployment launched. Until a row is evidenced, treat the
corresponding DPIA risk as open.

Generate the machine-readable half on the host itself:

```sh
roomlog privacy evidence > evidence-<deployment>-<date>.md
```

## Checklist

### Identity and scope
- [ ] Operator legal entity, establishment country, privacy owner/DPO named (`decisions.md` #2, #8 decided, not assumed).
- [ ] Mode recorded (single/multi/cluster), `SIGNUP` posture, base domain.
- [ ] Per-church establishment countries recorded (Settings field populated).

### Contracts (DPA execution)
- [ ] DPA from `dpa-template.md` completed (no brackets left), reviewed by a qualified adviser, **signed by operator and each hosted church** (or incorporated by reference into signed terms with the version pinned).
- [ ] Subprocessor register (`subprocessors.md`) completed for *this* deployment: host, CA, DNS (if any), object store (if any), with regions, transfer bases, DPA dates.
- [ ] Art 26 position recorded where an umbrella body exists.
- Signature log: church | signed by | date | DPA version
  - [ ] …

### Hosting and encryption at rest
- [ ] Host/VPS identity + region; disk/volume encryption evidence filed (see `at-rest-decision.md`).
- [ ] If S3 replicas: bucket region pinned (`S3_REGION` set — the evidence command warns otherwise), SSE on, lifecycle covering deleted churches, key scoped to the bucket, SCC/IDTA + transfer assessment filed where needed.
- [ ] File permissions observed (evidence command `mode` lines show 0600/0700).
- [ ] Backup rotation + restore drill output (`roomlog restore-drill`) filed, dated within the last quarter.

### Transport and access
- [ ] Public HTTPS enforced (Caddy/proxy config filed); `COOKIE_SECURE` effective true (evidence command).
- [ ] Cluster (if used): `CLUSTER_KEYS_FILE` with one secret per node/router/operator filed by reference (not the secrets); `CLUSTER_REQUIRE_TLS=1`; CA + per-node certificates issued (serials/expiry log below); `openssl x509 -dates` checked.
- [ ] Control service not reachable from the public internet (firewall/security-group evidence).
- [ ] Admin accounts have TOTP on (Settings → Users shows it per account / audit `auth.totp.enable` events); decision #10 updated if mandated.
- [ ] Log retention configured on host (journald/docker/Caddy) with period recorded in the retention schedule.

### Church-facing readiness
- [ ] Each church: privacy contact + country set; retention months confirmed; Article 9 condition recorded in its RoPA.
- [ ] WhatsApp: off, or DPIA addendum + recipient notices + transfer position filed.
- [ ] Youth/sensitive events reviewed: `is_private` or non-bookable rooms used where needed.
- [ ] Breach tabletop run (date, attendees, gaps → breach register).

### Open checks closed for this repo state (re-run on change)
- [ ] Git-history content scan (command + date + result filed; see below).
- [ ] Copy-path inventory includes `examples/loadtest.rs`, `tools/*`, restore-drill scratch, manual backups (RoPA copy register).
- [ ] Dependency audit in CI or scheduled `cargo audit` equivalent recorded.

## Git-history scan (run and file the output)

```sh
git log --all --oneline --name-only --pretty=format:'%H' | sort -u | grep -iE '\.db$|\.env|secret|credential' || echo "no suspect paths ever"
git grep -I -i -E '(password|secret|api[_-]?key)\s*[:=]' $(git rev-list --all) -- ':!Cargo.lock' | head -50
```

A path-name hit or a diff hit needs a human verdict recorded next to it;
"no hits" without the commands above is not evidence.

## Certificate log (cluster mTLS)

| Identity | Cert subject/serial | Expires | Filed |
|---|---|---|---|
| control | | | |
| node: … | | | |
| router: … | | | |
