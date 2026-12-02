# Encryption at rest — decision record

**Decision (ASSUMED, owner to confirm — see `decisions.md` #11):** RoomLog
does not encrypt database files itself. Confidentiality at rest comes from
the platform it runs on, evidenced per deployment. What the application does
instead is listed so an auditor can verify each claim in code.

## What the application guarantees

- SQLite `secure_delete=ON` on every open (`src/db.rs`): deleted content is
  zeroed in the file instead of lingering in free pages.
- Owner-only files on Unix regardless of umask: databases + WAL (0600),
  pre-upgrade backups, `trash/` copies, manual backups, exports, replica
  snapshots on `file://`; data directories 0700 (`db::restrict_file/dir`).
- Passwords Argon2-hashed; session tokens SHA-256-hashed; recovery codes
  hashed. A leaked file still exposes organiser/staff personal data and
  TOTP secrets in plaintext — which is exactly why disk encryption below is
  required, not optional, for hosted use.
- Replica snapshots travel only over HTTPS (loopback HTTP excepted) and the
  retention/erasure tooling purges copies (`privacy purge-church-copies`).

## What each deployment must evidence (the substitute)

1. **Disk/volume encryption** for every volume holding `DATA_DIR`/`DATABASE_PATH`,
   backups, and `file://` replicas (e.g. LUKS, cloud encrypted volume).
   Evidence: host config/screenshot filed in the evidence pack.
2. **Bucket encryption** for S3 replicas (SSE with provider or customer keys),
   bucket private, key scoped to that bucket only (README already requires
   the scoping). Evidence: bucket settings export/screenshot.
3. **Key custody**: who can read volume/bucket keys and `.env` secrets;
   rotation on staff exit. Evidence: named owners in the evidence pack.

Without (1)–(3), do not claim Article 32(1)(a) pseudonymisation/encryption,
and assume any file theft is a notifiable breach with no Article 34(3)(a)
relief (see breach runbook).

## Why not SQLCipher / field encryption now

- SQLCipher would fork the SQLite build for every self-hoster, complicate
  backup/restore/replica tooling (every copy path must handle keys), and
  still leave key custody with the operator next to the data.
- Field encryption breaks search/sort on contacts (person search, lists)
  and needs a KMS story RoomLog doesn't have.
- Revisit if: a host without disk encryption must be supported, a church
  requires application-level encryption contractually, or TOTP-secret
  exposure needs reducing beyond disk encryption (then encrypt just the
  `totp_secret` column under an operator-held key first).
