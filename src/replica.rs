//! Continuous replication: copies of each church's database in object storage
//! (S3 or compatible) or a directory, made a moment after it changes.
//!
//! Church databases are small (hundreds of KB), so each copy is a complete,
//! consistent snapshot (`VACUUM INTO`) rather than a stream of WAL frames:
//! simpler, and every copy is a point you can restore to. A church is copied
//! once it has been quiet for `QUIET`, or `MAX_DELAY` after its first unsaved
//! write, whichever comes first; so a lost server loses at most a few seconds.
//!
//! Layout: `<name>/e<epoch>/<UTC time>-<random>.db`, where `<name>` is
//! `churches/<id>`, `single` or `control`. The epoch is 0 until churches move
//! between servers (docs/scaling-and-deployment.md, Phase 2); a restore takes
//! the newest copy of the highest epoch it's allowed to see.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

/// Copy a church once it has had no writes for this long...
const QUIET: Duration = Duration::from_secs(2);
/// ...or this long after its first unsaved write, if writes keep coming.
const MAX_DELAY: Duration = Duration::from_secs(10);
/// After a failed upload, wait this long before trying that church again.
const RETRY: Duration = Duration::from_secs(15);
/// Copies kept per church: the newest few, plus the newest of each day for a month.
const KEEP_RECENT: usize = 10;
const KEEP_DAYS: i64 = 30;
/// Clean up old copies after every this many uploads of a church.
const PRUNE_EVERY: u32 = 10;
/// How long a signed S3 request stays valid.
const SIGNED_FOR: Duration = Duration::from_secs(300);

/// Where copies go.
pub enum Backend {
    Dir(PathBuf),
    S3 { bucket: Bucket, credentials: Credentials, prefix: String, agent: ureq::Agent },
}

impl Backend {
    /// `file:///path` or `s3://bucket/prefix`. For S3: `AWS_ACCESS_KEY_ID`,
    /// `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN`, `S3_REGION`
    /// (default us-east-1), and `S3_ENDPOINT` for S3-compatible services
    /// (MinIO, R2, B2...; uses path-style URLs).
    pub fn from_url(url: &str) -> Result<Backend, String> {
        if let Some(path) = url.strip_prefix("file://") {
            if !path.starts_with('/') {
                return Err(format!("REPLICA_URL {url:?}: use an absolute path, e.g. file:///srv/roomlog-replicas"));
            }
            std::fs::create_dir_all(path).map_err(|e| format!("Can't create {path}: {e}"))?;
            return Ok(Backend::Dir(path.into()));
        }
        let Some(rest) = url.strip_prefix("s3://") else {
            return Err(format!("REPLICA_URL must start with file:// or s3://, not {url:?}"));
        };
        let (bucket_name, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket_name.is_empty() {
            return Err("REPLICA_URL s3://<bucket>/<prefix>: the bucket is missing".into());
        }
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let region = env("S3_REGION").unwrap_or_else(|| "us-east-1".into());
        let (endpoint, style) = match env("S3_ENDPOINT") {
            Some(e) => (e, UrlStyle::Path),
            None => (format!("https://s3.{region}.amazonaws.com"), UrlStyle::VirtualHost),
        };
        let endpoint = endpoint.parse().map_err(|e| format!("S3_ENDPOINT: {e}"))?;
        let bucket = Bucket::new(endpoint, style, bucket_name.to_string(), region).map_err(|e| format!("S3 bucket: {e}"))?;
        let (Some(key), Some(secret)) = (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) else {
            return Err("REPLICA_URL is s3://: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY".into());
        };
        let credentials = match env("AWS_SESSION_TOKEN") {
            Some(token) => Credentials::new_with_token(key, secret, token),
            None => Credentials::new(key, secret),
        };
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).build(),
        );
        let prefix = prefix.trim_matches('/');
        let prefix = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
        Ok(Backend::S3 { bucket, credentials, prefix, agent })
    }

    /// Where copies go, without secrets (for logs).
    pub fn describe(&self) -> String {
        match self {
            Backend::Dir(p) => p.display().to_string(),
            Backend::S3 { bucket, prefix, .. } => format!("s3://{}/{prefix} at {}", bucket.name(), bucket.base_url()),
        }
    }

    fn put(&self, key: &str, bytes: &[u8]) -> Result<(), String> {
        match self {
            Backend::Dir(root) => {
                let dest = root.join(key);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                // Write then rename, so a copy is never seen half-written.
                let tmp = dest.with_extension("partial");
                std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
                std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())
            }
            Backend::S3 { bucket, credentials, prefix, agent } => {
                let object = format!("{prefix}{key}");
                let url = bucket.put_object(Some(credentials), &object).sign(SIGNED_FOR);
                agent.put(url.as_str()).send(bytes).map(|_| ()).map_err(|e| format!("S3 PUT {object}: {e}"))
            }
        }
    }

    fn get_to(&self, key: &str, dest: &Path) -> Result<(), String> {
        match self {
            Backend::Dir(root) => std::fs::copy(root.join(key), dest).map(|_| ()).map_err(|e| e.to_string()),
            Backend::S3 { bucket, credentials, prefix, agent } => {
                let object = format!("{prefix}{key}");
                let url = bucket.get_object(Some(credentials), &object).sign(SIGNED_FOR);
                let resp = agent.get(url.as_str()).call().map_err(|e| format!("S3 GET {object}: {e}"))?;
                let mut file = std::fs::File::create(dest).map_err(|e| e.to_string())?;
                std::io::copy(&mut resp.into_body().into_reader(), &mut file).map_err(|e| e.to_string())?;
                file.sync_all().map_err(|e| e.to_string())
            }
        }
    }

    /// Keys under `prefix` (relative to the backend), sorted.
    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let mut keys = Vec::new();
        match self {
            Backend::Dir(root) => {
                fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
                    let Ok(entries) = std::fs::read_dir(dir) else { return };
                    for e in entries.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            walk(&p, root, out);
                        } else if p.extension().is_some_and(|x| x == "db")
                            && let Ok(rel) = p.strip_prefix(root)
                        {
                            out.push(rel.to_string_lossy().replace('\\', "/"));
                        }
                    }
                }
                walk(&root.join(prefix), root, &mut keys);
            }
            Backend::S3 { bucket, credentials, prefix: base, agent } => {
                let full = format!("{base}{prefix}");
                let mut token: Option<String> = None;
                loop {
                    let mut action = bucket.list_objects_v2(Some(credentials));
                    action.with_prefix(full.as_str());
                    if let Some(t) = &token {
                        action.with_continuation_token(t.as_str());
                    }
                    let url = action.sign(SIGNED_FOR);
                    let body = agent
                        .get(url.as_str())
                        .call()
                        .map_err(|e| match e {
                            ureq::Error::StatusCode(404) => {
                                format!("S3 bucket {} doesn't exist; create it first", bucket.name())
                            }
                            ureq::Error::StatusCode(403) => {
                                format!("S3 refused access to bucket {}: check the credentials", bucket.name())
                            }
                            e => format!("S3 list {full}: {e}"),
                        })?
                        .into_body()
                        .read_to_string()
                        .map_err(|e| e.to_string())?;
                    let page = rusty_s3::actions::ListObjectsV2::parse_response(&body).map_err(|e| format!("S3 list {full}: {e}"))?;
                    keys.extend(page.contents.into_iter().filter_map(|c| c.key.strip_prefix(base.as_str()).map(String::from)));
                    match page.next_continuation_token {
                        Some(t) => token = Some(t),
                        None => break,
                    }
                }
            }
        }
        keys.sort();
        Ok(keys)
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        match self {
            Backend::Dir(root) => std::fs::remove_file(root.join(key)).map_err(|e| e.to_string()),
            Backend::S3 { bucket, credentials, prefix, agent } => {
                let object = format!("{prefix}{key}");
                let url = bucket.delete_object(Some(credentials), &object).sign(SIGNED_FOR);
                agent.delete(url.as_str()).call().map(|_| ()).map_err(|e| format!("S3 DELETE {object}: {e}"))
            }
        }
    }
}

/// One stored copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub key: String,
    pub epoch: u64,
    /// When it was taken (UTC).
    pub at: NaiveDateTime,
}

const STAMP: &str = "%Y%m%dT%H%M%S%.3fZ";

fn snapshot_key(name: &str, epoch: u64, at: DateTime<Utc>) -> String {
    let tag: u16 = rand::random();
    format!("{name}/e{epoch:08}/{}-{tag:04x}.db", at.format(STAMP))
}

fn parse_key(key: &str) -> Option<Snapshot> {
    let mut parts = key.rsplit('/');
    let file = parts.next()?;
    let epoch = parts.next()?.strip_prefix('e')?.parse().ok()?;
    let stamp = file.strip_suffix(".db")?.rsplit_once('-')?.0;
    let at = NaiveDateTime::parse_from_str(stamp, STAMP).ok()?;
    Some(Snapshot { key: key.to_string(), epoch, at })
}

/// Which copies to delete: all but the newest `KEEP_RECENT`, and the newest
/// of each day for the last `KEEP_DAYS` days.
fn to_prune(snaps: &[Snapshot], now: NaiveDateTime) -> Vec<String> {
    let mut sorted: Vec<&Snapshot> = snaps.iter().collect();
    sorted.sort_by_key(|s| (s.epoch, s.at));
    let recent_from = sorted.len().saturating_sub(KEEP_RECENT);
    let mut newest_per_day: HashMap<NaiveDate, usize> = HashMap::new();
    for (i, s) in sorted.iter().enumerate() {
        if now - s.at <= chrono::Duration::days(KEEP_DAYS) {
            newest_per_day.insert(s.at.date(), i);
        }
    }
    sorted
        .iter()
        .enumerate()
        .filter(|(i, s)| *i < recent_from && newest_per_day.get(&s.at.date()) != Some(i))
        .map(|(_, s)| s.key.clone())
        .collect()
}

struct Dirty {
    path: PathBuf,
    epoch: u64,
    first: Instant,
    last: Instant,
    /// Bumped on every write, to tell whether a copy caught the latest one.
    generation: u64,
    in_flight: bool,
    retry_at: Option<Instant>,
    last_error: Option<String>,
    warned: bool,
}

#[derive(Default)]
struct State {
    dirty: HashMap<String, Dirty>,
    uploads: HashMap<String, u32>,
}

pub struct Replicator {
    backend: Backend,
    state: Mutex<State>,
    wake: Condvar,
    stopping: AtomicBool,
    /// `REPLICA_KEY`: copies are encrypted before they leave the server.
    key: Option<[u8; 32]>,
}

/// Starts an encrypted copy: then a 12-byte nonce and the AES-256-GCM
/// ciphertext, with the church's replica name as associated data (so a copy
/// can't be passed off as another church's).
const SEALED: &[u8; 8] = b"RLSEAL01";

/// `REPLICA_KEY`: 64 hex digits (e.g. `openssl rand -hex 32`).
pub fn parse_replica_key(hex: &str) -> Result<[u8; 32], String> {
    let hex = hex.trim();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("REPLICA_KEY must be 64 hex digits (make one with: openssl rand -hex 32)".into());
    }
    let mut key = [0u8; 32];
    for (i, k) in key.iter_mut().enumerate() {
        *k = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(key)
}

fn seal(key: &[u8; 32], name: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    let cipher = aes_gcm::Aes256Gcm::new(key.into());
    let nonce: [u8; 12] = rand::random();
    let sealed = cipher
        .encrypt(&nonce.into(), Payload { msg: plain, aad: name.as_bytes() })
        .map_err(|_| "encrypting the copy failed".to_string())?;
    Ok([SEALED.as_slice(), &nonce, &sealed].concat())
}

/// Decrypts a copy if it's sealed; plain copies (made before `REPLICA_KEY`
/// was set) come back as they are.
fn open_sealed(key: Option<&[u8; 32]>, name: &str, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    let Some(rest) = bytes.strip_prefix(SEALED.as_slice()) else { return Ok(bytes) };
    let key = key.ok_or("This copy is encrypted: set REPLICA_KEY to the key it was made with")?;
    if rest.len() < 12 {
        return Err("The encrypted copy is damaged".into());
    }
    let (nonce, sealed) = rest.split_at(12);
    let cipher = aes_gcm::Aes256Gcm::new(key.into());
    cipher
        .decrypt(nonce.into(), Payload { msg: sealed, aad: name.as_bytes() })
        .map_err(|_| "Can't decrypt this copy: wrong REPLICA_KEY, or it isn't this church's".to_string())
}

impl Replicator {
    pub fn new(backend: Backend) -> Arc<Replicator> {
        Self::with_key(backend, None)
    }

    pub fn with_key(backend: Backend, key: Option<[u8; 32]>) -> Arc<Replicator> {
        Arc::new(Replicator { backend, state: Mutex::default(), wake: Condvar::new(), stopping: AtomicBool::new(false), key })
    }

    pub fn describe(&self) -> String {
        self.backend.describe()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Something was written to `name` (at `path`): copy it soon.
    pub fn mark(&self, name: &str, path: &Path, epoch: u64) {
        let now = Instant::now();
        let mut st = self.state();
        let d = st.dirty.entry(name.to_string()).or_insert_with(|| Dirty {
            path: path.to_path_buf(),
            epoch,
            first: now,
            last: now,
            generation: 0,
            in_flight: false,
            retry_at: None,
            last_error: None,
            warned: false,
        });
        d.last = now;
        d.epoch = epoch;
        d.generation += 1;
    }

    /// Drops any unsaved-changes note for `name` (e.g. after storing a final
    /// copy by hand).
    pub fn forget(&self, name: &str) {
        let mut st = self.state();
        if st.dirty.get(name).is_some_and(|d| !d.in_flight) {
            st.dirty.remove(name);
        }
    }

    /// Watches `conn` (a database at `path`): every commit marks it. This
    /// replaces SQLite's automatic checkpoints (which use the same hook), so
    /// it checkpoints too.
    pub fn watch(self: &Arc<Self>, conn: &mut rusqlite::Connection, name: &str, path: &Path, epoch: u64) -> rusqlite::Result<()> {
        let (rep, name, path) = (self.clone(), name.to_string(), path.to_path_buf());
        conn.wal_hook(Some(move |wal: &mut rusqlite::hooks::Wal, pages: std::ffi::c_int| {
            // Runs after the commit, so a copy started from here on includes it.
            rep.mark(&name, &path, epoch);
            if pages >= 1000 {
                wal.checkpoint()?;
            }
            Ok(())
        }))
    }

    /// Starts copying in the background with `workers` threads.
    pub fn start(self: &Arc<Self>, workers: usize) {
        let (tx, rx) = std::sync::mpsc::channel::<(String, PathBuf, u64, u64)>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..workers.max(1) {
            let (rep, rx) = (self.clone(), rx.clone());
            std::thread::spawn(move || {
                loop {
                    let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok((name, path, epoch, generation)) = job else { return };
                    let result = rep.upload(&name, &path, epoch);
                    rep.finished(&name, generation, result);
                }
            });
        }
        let rep = self.clone();
        std::thread::spawn(move || {
            while !rep.stopping.load(Ordering::Relaxed) {
                for job in rep.take_due(Instant::now(), false) {
                    if tx.send(job).is_err() {
                        return;
                    }
                }
                let st = rep.state();
                let _ = rep.wake.wait_timeout(st, Duration::from_millis(250));
            }
        });
    }

    /// Churches ready to copy (all of them if `everything`), marked in flight.
    fn take_due(&self, now: Instant, everything: bool) -> Vec<(String, PathBuf, u64, u64)> {
        let mut st = self.state();
        let mut due = Vec::new();
        for (name, d) in &mut st.dirty {
            if d.in_flight {
                continue;
            }
            let ready = d.last + QUIET <= now || d.first + MAX_DELAY <= now;
            let retry_ok = d.retry_at.is_none_or(|t| t <= now);
            if everything || (ready && retry_ok) {
                d.in_flight = true;
                due.push((name.clone(), d.path.clone(), d.epoch, d.generation));
            } else if !d.warned && d.first + Duration::from_secs(60) <= now {
                d.warned = true;
                tracing::warn!(
                    church = name,
                    "not copied to {} for over a minute: {}",
                    self.backend.describe(),
                    d.last_error.as_deref().unwrap_or("still waiting")
                );
            }
        }
        due
    }

    fn finished(&self, name: &str, generation: u64, result: Result<(), String>) {
        let mut st = self.state();
        let Some(d) = st.dirty.get_mut(name) else { return };
        d.in_flight = false;
        match result {
            Ok(()) if d.generation == generation => {
                st.dirty.remove(name);
            }
            // Written again while copying: copy again soon.
            Ok(()) => d.first = Instant::now(),
            Err(e) => {
                tracing::error!(church = name, "copy failed: {e}");
                d.retry_at = Some(Instant::now() + RETRY);
                d.last_error = Some(e);
            }
        }
    }

    /// Takes a consistent copy of the database at `path` and stores it.
    pub fn upload(&self, name: &str, path: &Path, epoch: u64) -> Result<(), String> {
        let tmp = path.with_extension(format!("snapshot-{:08x}", rand::random::<u32>()));
        let made = (|| {
            // A separate read-only connection: doesn't wait for, or block, requests.
            let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| format!("open {}: {e}", path.display()))?;
            conn.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
            conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy()]).map_err(|e| format!("snapshot: {e}"))?;
            drop(conn);
            let bytes = std::fs::read(&tmp).map_err(|e| e.to_string())?;
            let bytes = match &self.key {
                Some(k) => seal(k, name, &bytes)?,
                None => bytes,
            };
            self.backend.put(&snapshot_key(name, epoch, Utc::now()), &bytes)
        })();
        let _ = std::fs::remove_file(&tmp);
        made?;
        let n = {
            let mut st = self.state();
            let n = st.uploads.entry(name.to_string()).or_insert(0);
            *n += 1;
            *n
        };
        if n % PRUNE_EVERY == 1
            && let Err(e) = self.prune(name)
        {
            tracing::warn!(church = name, "cleaning up old copies failed: {e}");
        }
        Ok(())
    }

    fn prune(&self, name: &str) -> Result<(), String> {
        let snaps = self.snapshots(name)?;
        for key in to_prune(&snaps, Utc::now().naive_utc()) {
            self.backend.delete(&key)?;
        }
        Ok(())
    }

    /// Copies everything with unsaved changes now, waiting for copies already
    /// under way. For shutdown, and for commands that wrote something;
    /// background copying stops for good.
    pub fn flush(&self) -> Result<(), String> {
        self.stopping.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut errors = Vec::new();
        loop {
            for (name, path, epoch, generation) in self.take_due(Instant::now(), true) {
                let result = self.upload(&name, &path, epoch);
                let failed = result.is_err();
                if let Err(e) = &result {
                    errors.push(format!("{name}: {e}"));
                }
                self.finished(&name, generation, result);
                if failed {
                    // Reported above; don't keep retrying.
                    self.state().dirty.remove(&name);
                }
            }
            // Left: copies a background worker is still making, or churches
            // written again meanwhile.
            if self.state().dirty.is_empty() || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }

    /// Deletes every stored copy of `name` (a church that's gone for good).
    /// Returns how many.
    pub fn delete_all(&self, name: &str) -> Result<usize, String> {
        let keys = self.backend.list(&format!("{name}/"))?;
        for k in &keys {
            self.backend.delete(k)?;
        }
        Ok(keys.len())
    }

    /// Stored copies of `name`, oldest first.
    pub fn snapshots(&self, name: &str) -> Result<Vec<Snapshot>, String> {
        let mut snaps: Vec<Snapshot> = self.backend.list(&format!("{name}/"))?.iter().filter_map(|k| parse_key(k)).collect();
        snaps.sort_by_key(|s| (s.epoch, s.at));
        Ok(snaps)
    }

    /// Restores the newest copy of `name` (no newer than `epoch`, taken no
    /// later than `at`) to `dest`. Returns which copy, or `None` if there's none.
    pub fn restore(&self, name: &str, epoch: Option<u64>, at: Option<NaiveDateTime>, dest: &Path) -> Result<Option<Snapshot>, String> {
        let Some(snap) = self
            .snapshots(name)?
            .into_iter()
            .filter(|s| epoch.is_none_or(|e| s.epoch <= e) && at.is_none_or(|t| s.at <= t))
            .next_back()
        else {
            return Ok(None);
        };
        let tmp = dest.with_extension("restoring");
        self.backend.get_to(&snap.key, &tmp)?;
        let bytes = std::fs::read(&tmp).map_err(|e| e.to_string())?;
        if bytes.starts_with(SEALED) {
            let plain = open_sealed(self.key.as_ref(), name, bytes);
            match plain {
                Ok(p) => std::fs::write(&tmp, p).map_err(|e| e.to_string())?,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
            }
        }
        // Make sure it's a database before putting it in place.
        rusqlite::Connection::open_with_flags(&tmp, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)))
            .map_err(|e| e.to_string())
            .and_then(|ok| if ok == "ok" { Ok(()) } else { Err(ok) })
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("copy {} is damaged: {e}", snap.key)
            })?;
        std::fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
        Ok(Some(snap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(day: u32, hour: u32, epoch: u64) -> Snapshot {
        let at = NaiveDate::from_ymd_opt(2026, 11, day).unwrap().and_hms_opt(hour, 0, 0).unwrap();
        Snapshot { key: format!("e{epoch}-{day}-{hour}"), epoch, at }
    }

    #[test]
    fn copies_can_be_encrypted() {
        let dir = std::env::temp_dir().join(format!("roomlog-sealed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("church.db");
        let conn = rusqlite::Connection::open(&src).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('Casey, casey@example.org');").unwrap();
        drop(conn);
        let key = parse_replica_key(&"ab".repeat(32)).unwrap();
        assert!(parse_replica_key("short").is_err());
        let plain = Replicator::new(Backend::Dir(dir.join("r")));
        plain.upload("churches/1", &src, 0).unwrap();
        let sealed = Replicator::with_key(Backend::Dir(dir.join("r")), Some(key));
        std::thread::sleep(Duration::from_millis(5));
        sealed.upload("churches/1", &src, 0).unwrap();

        // What's stored says nothing about anyone.
        let newest = &sealed.snapshots("churches/1").unwrap()[1];
        let stored = std::fs::read(dir.join("r").join(&newest.key)).unwrap();
        assert!(stored.starts_with(SEALED));
        assert!(!stored.windows(5).any(|w| w == b"Casey"));

        let out = dir.join("out.db");
        let read = |p: &Path| rusqlite::Connection::open(p).unwrap().query_row("SELECT x FROM t", [], |r| r.get::<_, String>(0)).unwrap();
        sealed.restore("churches/1", None, None, &out).unwrap().unwrap();
        assert_eq!(read(&out), "Casey, casey@example.org");
        std::fs::remove_file(&out).unwrap();
        // Without the key, or with the wrong one, it can't be read.
        assert!(plain.restore("churches/1", None, None, &out).unwrap_err().contains("REPLICA_KEY"));
        let wrong = Replicator::with_key(Backend::Dir(dir.join("r")), Some([7; 32]));
        assert!(wrong.restore("churches/1", None, None, &out).is_err());
        assert!(!out.exists());
        // Copies made before the key was set still restore.
        let first = sealed.snapshots("churches/1").unwrap()[0].at;
        sealed.restore("churches/1", None, Some(first), &out).unwrap().unwrap();
        assert_eq!(read(&out), "Casey, casey@example.org");
        // A copy can't be passed off as another church's.
        assert!(open_sealed(Some(&key), "churches/2", stored).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_round_trip() {
        let at = DateTime::parse_from_rfc3339("2026-11-20T14:03:07.250Z").unwrap().with_timezone(&Utc);
        let key = snapshot_key("churches/42", 3, at);
        assert!(key.starts_with("churches/42/e00000003/20261120T140307.250Z-"), "{key}");
        let s = parse_key(&key).unwrap();
        assert_eq!((s.epoch, s.at), (3, at.naive_utc()));
        assert_eq!(parse_key("churches/42/e00000003/junk.db"), None);
    }

    #[test]
    fn keeps_recent_copies_and_one_per_day() {
        let now = snap(20, 23, 0).at;
        // 3 a day for 10 days, plus 3 from two months ago.
        let mut snaps: Vec<Snapshot> = (11..=20).flat_map(|d| (9..12).map(move |h| snap(d, h, 0))).collect();
        let long_ago = snaps[0].at - chrono::Duration::days(60);
        snaps.extend((9..12).map(|h| Snapshot { at: long_ago + chrono::Duration::hours(h), key: format!("old{h}"), epoch: 0 }));
        let gone = to_prune(&snaps, now);
        let kept: Vec<&Snapshot> = snaps.iter().filter(|s| !gone.contains(&s.key)).collect();
        // The newest 10, plus the newest of each earlier day within the month.
        assert!(kept.iter().any(|s| s.key == "e0-20-11"));
        for d in 11..=17 {
            assert!(kept.iter().any(|s| s.key == format!("e0-{d}-11")), "day {d}");
            assert!(gone.contains(&format!("e0-{d}-9")), "day {d}");
        }
        assert!(gone.iter().all(|k| k != "e0-20-9"), "recent ones stay");
        assert!(gone.contains(&"old9".to_string()) && gone.contains(&"old11".to_string()));
        // Day 17's newest is already among the newest 10.
        assert_eq!(kept.len(), 10 + 6);
    }

    #[test]
    fn a_later_epoch_counts_as_newer() {
        let now = snap(20, 23, 0).at;
        let mut snaps: Vec<Snapshot> = (0..12).map(|h| snap(20, h, 1)).collect();
        snaps.push(snap(20, 23, 2));
        let gone = to_prune(&snaps, now);
        assert!(!gone.contains(&"e2-20-23".to_string()));
        assert!(gone.contains(&"e1-20-0".to_string()));
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("roomlog-replica-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn writes_are_copied_and_can_be_restored() {
        let dir = temp("roundtrip");
        let rep = Replicator::new(Backend::Dir(dir.join("replicas")));
        let path = dir.join("church.db");
        let mut conn = crate::db::open(path.to_str().unwrap()).unwrap();
        rep.watch(&mut conn, "churches/7", &path, 0).unwrap();

        conn.execute("INSERT INTO rooms(name) VALUES ('Main Hall')", []).unwrap();
        assert!(rep.state().dirty.contains_key("churches/7"), "a write marks it");
        rep.flush().unwrap();
        assert!(rep.state().dirty.is_empty());
        let first = rep.snapshots("churches/7").unwrap();
        assert_eq!(first.len(), 1);

        // Reads don't mark it.
        let _: i64 = conn.query_row("SELECT COUNT(*) FROM rooms", [], |r| r.get(0)).unwrap();
        assert!(rep.state().dirty.is_empty());

        std::thread::sleep(Duration::from_millis(5));
        conn.execute("INSERT INTO rooms(name) VALUES ('Chapel')", []).unwrap();
        rep.flush().unwrap();

        let count = |p: &Path| {
            rusqlite::Connection::open(p).unwrap().query_row("SELECT COUNT(*) FROM rooms", [], |r| r.get::<_, i64>(0)).unwrap()
        };
        let restored = dir.join("restored.db");
        assert!(rep.restore("churches/7", None, None, &restored).unwrap().is_some());
        assert_eq!(count(&restored), 2);
        // Back to the first copy.
        std::fs::remove_file(&restored).unwrap();
        rep.restore("churches/7", None, Some(first[0].at), &restored).unwrap().unwrap();
        assert_eq!(count(&restored), 1);
        assert_eq!(rep.restore("churches/8", None, None, &dir.join("none.db")).unwrap(), None);

        // A restored database is watched like any other (copies aren't in WAL
        // mode until opened, and the watch relies on it).
        let mut conn = crate::db::open(restored.to_str().unwrap()).unwrap();
        rep.watch(&mut conn, "churches/9", &restored, 0).unwrap();
        conn.execute("INSERT INTO rooms(name) VALUES ('Annexe')", []).unwrap();
        assert!(rep.state().dirty.contains_key("churches/9"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_happen_in_the_background_after_a_quiet_moment() {
        let dir = temp("background");
        let rep = Replicator::new(Backend::Dir(dir.join("replicas")));
        rep.start(2);
        let path = dir.join("church.db");
        let mut conn = crate::db::open(path.to_str().unwrap()).unwrap();
        rep.watch(&mut conn, "single", &path, 0).unwrap();
        conn.execute("INSERT INTO rooms(name) VALUES ('Main Hall')", []).unwrap();
        let deadline = Instant::now() + QUIET + Duration::from_secs(5);
        while rep.snapshots("single").unwrap().is_empty() {
            assert!(Instant::now() < deadline, "not copied");
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
