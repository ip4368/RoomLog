//! Which church a request is for, and that church's database.
//!
//! Every church has its own SQLite file; nothing in a church's database knows
//! about other churches. In single mode (self-hosting one church, the default)
//! there is exactly one. In multi mode, churches live in `DATA_DIR`, are listed
//! in a small control database, and are told apart by subdomain:
//! `stmarys.<BASE_DOMAIN>`. See docs/scaling-and-deployment.md.
//!
//! ```text
//! DATA_DIR/
//!   control.db          which churches exist (no church data)
//!   churches/<id>.db    one per church, named by id so a slug can be reused or renamed
//!   backups/            copies made before upgrades (newest two per church)
//!   trash/              copies of deleted churches
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::api::{ApiError, AppState};
use crate::db;
use crate::replica::Replicator;

/// One church's database. There is at most one per church per process: the
/// mutex is what makes "check, then write" sequences (e.g. approving a booking
/// only if the room is still free) safe.
pub struct ChurchDb {
    /// Tells churches apart in process-wide state such as rate limits. Empty
    /// in single mode.
    key: String,
    conn: Mutex<Connection>,
}

impl ChurchDb {
    pub fn new(key: impl Into<String>, conn: Connection) -> Self {
        ChurchDb { key: key.into(), conn: Mutex::new(conn) }
    }

    /// Blocks until the database is free. Only call this from code running on
    /// the blocking pool (all `/api` handlers do, see `main::on_blocking_pool`).
    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub enum Store {
    /// One church, whatever the request's host name.
    Single(Arc<ChurchDb>),
    /// Many churches, one file each.
    Multi(Multi),
    /// One node of a cluster: the churches the control service gives it.
    Cluster(Arc<crate::cluster::node::Node>),
}

impl Store {
    /// The church a request is for, from its host name.
    fn for_request(&self, parts: &Parts) -> Result<Arc<ChurchDb>, ApiError> {
        match self {
            Store::Single(db) => Ok(db.clone()),
            Store::Multi(m) => match m.site(request_host(parts)) {
                Site::Church(slug) => m.church_for_request(&slug),
                Site::Platform | Site::Unknown => Err(no_church()),
            },
            Store::Cluster(n) => match n.site(request_host(parts)) {
                Site::Church(slug) => n.church_for_request(&slug, &parts.method),
                Site::Platform | Site::Unknown => Err(no_church()),
            },
        }
    }

    pub fn multi(&self) -> Option<&Multi> {
        match self {
            Store::Multi(m) => Some(m),
            _ => None,
        }
    }

    /// The main domain and whether sign-up is open, when hosting many churches.
    pub fn platform(&self) -> Option<(&str, bool)> {
        match self {
            Store::Single(_) => None,
            Store::Multi(m) => Some((m.base_domain(), m.signup_open())),
            Store::Cluster(n) => Some((n.base_domain(), n.signup_open())),
        }
    }

    pub fn site(&self, host: &str) -> Site {
        match self {
            Store::Single(_) => Site::Unknown,
            Store::Multi(m) => m.site(host),
            Store::Cluster(n) => n.site(host),
        }
    }

    /// Is the address taken (by a church, even one being set up)?
    pub fn address_taken(&self, slug: &str) -> Result<bool, ApiError> {
        match self {
            Store::Single(_) => Ok(false),
            Store::Multi(m) => Ok(m.find(slug)?.is_some()),
            Store::Cluster(n) => Ok(n.exists(slug)),
        }
    }

    /// Is there a church (ready, or suspended) at this address?
    pub fn serves_address(&self, slug: &str) -> Result<bool, ApiError> {
        match self {
            Store::Single(_) => Ok(false),
            Store::Multi(m) => Ok(m.find(slug)?.is_some_and(|c| c.status != "creating")),
            Store::Cluster(n) => Ok(n.exists(slug)),
        }
    }

    /// Creates a church whose database `setup` fills in. Returns its address.
    pub fn create_church(
        &self,
        slug: &str,
        name: &str,
        setup: impl FnOnce(&Connection) -> Result<(), String>,
    ) -> Result<(i64, String), String> {
        match self {
            Store::Single(_) => Err("Not hosting many churches".into()),
            Store::Multi(m) => m.create(slug, name, setup).map(|r| (r.id, r.slug)),
            Store::Cluster(n) => n.create(slug, name, setup).map(|c| (c.id, c.slug.unwrap_or_default())),
        }
    }

    /// Does the storage answer? For `/readyz`.
    pub fn ready(&self) -> rusqlite::Result<()> {
        match self {
            Store::Single(db) => db.conn().query_row("SELECT 1", [], |_| Ok(())),
            Store::Multi(m) => m.control().query_row("SELECT 1", [], |_| Ok(())),
            Store::Cluster(n) => {
                if n.lease_valid() {
                    Ok(())
                } else {
                    Err(rusqlite::Error::InvalidQuery)
                }
            }
        }
    }

    /// The daily clean-up of every church this process serves, and of
    /// deleted churches (`maintenance`). Single mode has its own (`start_single`).
    pub fn sweep(&self) {
        match self {
            Store::Single(_) => {}
            Store::Multi(m) => match m.sweep() {
                Ok(done) => tracing::info!("daily clean-up: {done}"),
                Err(e) => tracing::error!("daily clean-up failed: {e}"),
            },
            Store::Cluster(n) => n.sweep(),
        }
    }

    /// A church's admin closes it (hosted only). Returns when it's deleted.
    pub fn close(&self, church_key: &str, by: &str) -> Result<String, ApiError> {
        let id: i64 = church_key.parse().map_err(|_| ApiError::not_found())?;
        let r = match self {
            Store::Single(_) => return Err(ApiError::not_found()),
            Store::Multi(m) => m.close(id, by),
            Store::Cluster(n) => n.close(id),
        };
        r.map_err(|e| {
            tracing::error!(church = id, "closing: {e}");
            ApiError::unavailable("The church couldn't be closed just now. Please try again.")
        })
    }

    /// Churches whose databases are already open in this process. For
    /// background work (the WhatsApp sender) that should follow requests
    /// rather than opening every church: anything queued was queued by a
    /// request, which opened its church.
    pub fn open_churches(&self) -> Vec<Arc<ChurchDb>> {
        match self {
            Store::Single(db) => vec![db.clone()],
            Store::Multi(m) => m.open.open_dbs(),
            Store::Cluster(n) => n.open_served_churches(),
        }
    }

    /// Every church this process serves, opening databases as needed. For a
    /// slow periodic pass (retrying WhatsApp messages of quiet churches);
    /// errors opening one church are logged there, not returned.
    pub fn all_churches(&self) -> Vec<Arc<ChurchDb>> {
        self.served_where(|_| true)
    }

    /// The churches with these keys ([`ChurchDb::key_str`]) that this process
    /// still serves, opening databases as needed. For background work that
    /// knows which churches it left unfinished.
    pub fn churches_by_key(&self, keys: &[String]) -> Vec<Arc<ChurchDb>> {
        if keys.is_empty() {
            return vec![];
        }
        self.served_where(|key| keys.iter().any(|k| *k == key))
    }

    fn served_where(&self, keep: impl Fn(&str) -> bool) -> Vec<Arc<ChurchDb>> {
        match self {
            Store::Single(db) => if keep(db.key_str()) { vec![db.clone()] } else { vec![] },
            Store::Multi(m) => match m.list() {
                Ok(rows) => rows
                    .into_iter()
                    .filter(|r| r.status == "active" && keep(&r.id.to_string()))
                    .filter_map(|r| match m.church(r.id) {
                        Ok(db) => Some(db),
                        Err(e) => {
                            tracing::error!(church = r.id, "can't open church database: {e}");
                            None
                        }
                    })
                    .collect(),
                Err(e) => {
                    tracing::error!("listing churches: {e}");
                    vec![]
                }
            },
            Store::Cluster(n) => n.served_churches(|id| keep(&id.to_string())),
        }
    }

    /// Before exiting: fold write-ahead logs back into the database files.
    pub fn checkpoint(&self) -> rusqlite::Result<()> {
        const SQL: &str = "PRAGMA wal_checkpoint(TRUNCATE)";
        match self {
            Store::Single(db) => db.conn().execute_batch(SQL),
            Store::Multi(m) => {
                m.open.checkpoint()?;
                m.control().execute_batch(SQL)
            }
            Store::Cluster(n) => n.checkpoint(),
        }
    }
}

fn no_church() -> ApiError {
    ApiError::not_found_msg("There's no church at this address")
}

/// The host the client asked for: the URI authority (HTTP/2) or `Host`.
pub fn request_host(parts: &Parts) -> &str {
    parts
        .uri
        .host()
        .or_else(|| parts.headers.get(header::HOST).and_then(|h| h.to_str().ok()))
        .unwrap_or("")
}

/// What a host name points at, in multi mode.
#[derive(Debug, PartialEq, Eq)]
pub enum Site {
    /// `BASE_DOMAIN` itself (or `www.`): sign-up and information.
    Platform,
    /// `<slug>.BASE_DOMAIN`.
    Church(String),
    Unknown,
}

pub fn site_for_host(host: &str, base_domain: &str) -> Site {
    // Drop the port; IPv6 literals ("[::1]:8080") are never a church.
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.starts_with('[') {
        return Site::Unknown;
    }
    let host = host.rsplit_once(':').map_or(host.as_str(), |(h, _)| h);
    if host == base_domain || host.strip_prefix("www.") == Some(base_domain) {
        return Site::Platform;
    }
    match host.strip_suffix(base_domain).and_then(|h| h.strip_suffix('.')) {
        Some(label) if check_slug(label).is_ok() => Site::Church(label.to_string()),
        _ => Site::Unknown,
    }
}

/// Subdomains that aren't churches, now or later.
const RESERVED_SLUGS: &[&str] = &[
    "www", "api", "app", "admin", "administrator", "root", "mail", "email", "smtp", "imap", "pop", "ftp", "static",
    "assets", "cdn", "media", "status", "docs", "help", "support", "blog", "news", "about", "login", "logout",
    "signup", "register", "account", "accounts", "billing", "pay", "dashboard", "console", "control", "internal",
    "dev", "test", "staging", "demo", "example", "roomlog", "router", "node", "ns1", "ns2", "localhost",
];

/// Subdomain rules: 3–40 of a–z, 0–9 and single hyphens, not at the ends.
pub fn check_slug(slug: &str) -> Result<(), String> {
    let ok_chars = slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !(3..=40).contains(&slug.len()) || !ok_chars || slug.starts_with('-') || slug.ends_with('-') || slug.contains("--")
    {
        return Err("The address must be 3 to 40 lowercase letters, digits and single hyphens (e.g. st-marys)".into());
    }
    if RESERVED_SLUGS.contains(&slug) {
        return Err(format!("\"{slug}\" is reserved; please choose another address"));
    }
    Ok(())
}

const CONTROL_SCHEMA: &str = "
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS churches (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,  -- never reused: ids name the files
    slug        TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL,
    -- 'creating': being set up, not visible yet.
    status      TEXT NOT NULL DEFAULT 'creating' CHECK (status IN ('creating', 'active', 'suspended')),
    created_at  TEXT NOT NULL
);
-- When churches go for good (docs/gdpr-plan.md, B6, B7). A closing church is
-- deleted after `delete_after` (unless resumed); a deleted church's trash copy,
-- pre-upgrade copies and replicas are removed after `purge_after`.
CREATE TABLE IF NOT EXISTS lifecycle (
    church_id    INTEGER PRIMARY KEY,
    delete_after TEXT,
    purge_after  TEXT,
    closed_by    TEXT NOT NULL DEFAULT ''
);
";

/// How long a closing church waits before it's deleted, and how long a
/// deleted church's copies are kept.
pub const GRACE_DAYS: i64 = 30;

fn days_from_now(days: i64) -> String {
    db::fmt_dt(chrono::Utc::now().naive_utc() + chrono::Duration::days(days))
}

#[derive(Clone, Debug, Serialize)]
pub struct ChurchRow {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub status: String,
    pub created_at: String,
}

/// Default for `MAX_OPEN_CHURCHES`. Measured with 100,000 churches
/// (examples/loadtest.rs): 10,000 open is fast (~17k requests/s) and takes
/// ~2.3 GB if that many are in use. Far fewer means constant reopening, which
/// is slow; far more is slower still, because SQLite walks a process-wide list
/// of open files on every open.
pub const DEFAULT_MAX_OPEN: usize = 10_000;
/// Above this, opening churches gets markedly slower (see `DEFAULT_MAX_OPEN`).
pub const ADVISED_MAX_OPEN: usize = 20_000;
/// Pre-upgrade copies kept per church.
const BACKUPS_KEPT: usize = 2;

struct Entry {
    /// Held while the church is being opened, so it's only opened once.
    cell: Arc<Mutex<Option<Arc<ChurchDb>>>>,
    last_used: u64,
}

impl Entry {
    /// Nobody is opening or using it, so closing it can't lead to a second
    /// connection to the same church. Call with the cache's lock held: that's
    /// the only place `cell` is cloned.
    fn is_idle(&self) -> bool {
        Arc::strong_count(&self.cell) == 1
            && self.cell.try_lock().is_ok_and(|slot| slot.as_ref().is_none_or(|db| Arc::strong_count(db) == 1))
    }
}

/// Open church databases, at most one per key, closing the least recently
/// used idle ones beyond `max_open`.
pub struct OpenCache<K> {
    open: Mutex<OpenChurches<K>>,
    max_open: usize,
}

struct OpenChurches<K> {
    by_key: HashMap<K, Entry>,
    clock: u64,
}

impl<K: std::hash::Hash + Eq + Copy> OpenCache<K> {
    pub fn new(max_open: usize) -> Self {
        OpenCache { open: Mutex::new(OpenChurches { by_key: HashMap::new(), clock: 0 }), max_open: max_open.max(1) }
    }

    fn lock(&self) -> MutexGuard<'_, OpenChurches<K>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The database for `key`, opened with `open` if it isn't already.
    pub fn get(&self, key: K, label: &str, open: impl FnOnce() -> Result<Connection, String>) -> Result<Arc<ChurchDb>, String> {
        let cell = {
            let mut open = self.lock();
            open.clock += 1;
            let clock = open.clock;
            let e = open.by_key.entry(key).or_insert_with(|| Entry { cell: Arc::default(), last_used: 0 });
            e.last_used = clock;
            e.cell.clone()
        };
        let mut slot = cell.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(db) = &*slot {
            return Ok(db.clone());
        }
        let db = Arc::new(ChurchDb::new(label, open()?));
        *slot = Some(db.clone());
        drop(slot);
        drop(cell);
        self.evict_idle();
        Ok(db)
    }

    /// Closes the least recently used churches beyond `max_open`, but never
    /// one that is in use or being opened (that could mean two connections to
    /// one church).
    fn evict_idle(&self) {
        let mut open = self.lock();
        if open.by_key.len() <= self.max_open {
            return;
        }
        // Evict down to 90%, so this runs once per many opens.
        let target = self.max_open * 9 / 10;
        let mut idle: Vec<(u64, K)> =
            open.by_key.iter().filter(|(_, e)| e.is_idle()).map(|(&k, e)| (e.last_used, k)).collect();
        idle.sort_unstable_by_key(|(t, _)| *t);
        let excess = open.by_key.len().saturating_sub(target);
        let closing: Vec<Entry> = idle.into_iter().take(excess).filter_map(|(_, k)| open.by_key.remove(&k)).collect();
        // Closing a database checkpoints it to disk: do that after letting go
        // of the lock, so other requests aren't kept waiting.
        drop(open);
        drop(closing);
    }

    /// Closes a church's database now, unless something is using it. Returns
    /// whether it's closed (or wasn't open).
    pub fn forget(&self, key: K) -> bool {
        let mut open = self.lock();
        let idle = open.by_key.get(&key).is_none_or(Entry::is_idle);
        let closing = if idle { open.by_key.remove(&key) } else { None };
        drop(open);
        drop(closing);
        idle
    }

    /// Keys currently open.
    pub fn keys(&self) -> Vec<K> {
        self.lock().by_key.keys().copied().collect()
    }

    fn open_churches(&self) -> Vec<Arc<ChurchDb>> {
        self.lock().by_key.values().filter_map(|e| e.cell.try_lock().ok().and_then(|s| s.clone())).collect()
    }

    /// The database for `key` if it is already open, without opening it.
    pub fn peek(&self, key: K) -> Option<Arc<ChurchDb>> {
        let cell = self.lock().by_key.get(&key)?.cell.clone();
        cell.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Every database currently open.
    pub fn open_dbs(&self) -> Vec<Arc<ChurchDb>> {
        self.open_churches()
    }

    /// Before exiting: fold write-ahead logs back into the database files.
    pub fn checkpoint(&self) -> rusqlite::Result<()> {
        for db in self.open_churches() {
            db.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().by_key.len()
    }
}

pub struct Multi {
    data_dir: PathBuf,
    base_domain: String,
    control: Mutex<Connection>,
    open: OpenCache<i64>,
    signup_open: bool,
    replicator: Option<Arc<Replicator>>,
}

impl Multi {
    /// Opens (creating if needed) the data directory. With a `replicator`,
    /// every change is copied, and missing files are restored from the copies.
    pub fn open(
        data_dir: impl Into<PathBuf>,
        base_domain: &str,
        max_open: usize,
        replicator: Option<Arc<Replicator>>,
    ) -> Result<Multi, String> {
        let data_dir = data_dir.into();
        for sub in ["churches", "backups", "trash"] {
            let d = data_dir.join(sub);
            std::fs::create_dir_all(&d).map_err(|e| format!("Can't create {}: {e}", d.display()))?;
        }
        let path = data_dir.join("control.db");
        if let Some(rep) = &replicator
            && !path.exists()
            && let Some(snap) = rep.restore("control", None, None, &path)?
        {
            tracing::warn!("{} was missing; restored the copy from {} UTC", path.display(), snap.at);
        }
        let control = (|| {
            let mut c = Connection::open(&path)?;
            c.busy_timeout(std::time::Duration::from_secs(5))?;
            c.execute_batch(CONTROL_SCHEMA)?;
            if let Some(rep) = &replicator {
                rep.watch(&mut c, "control", &path, 0)?;
            }
            Ok::<_, rusqlite::Error>(c)
        })()
        .map_err(|e| format!("Can't open {}: {e}", path.display()))?;
        let base_domain = base_domain.trim().trim_matches('.').to_ascii_lowercase();
        if base_domain.is_empty() {
            return Err("BASE_DOMAIN must be set in multi-church mode (e.g. roomlog.example.org)".into());
        }
        Ok(Multi {
            data_dir,
            base_domain,
            control: Mutex::new(control),
            open: OpenCache::new(max_open),
            signup_open: false,
            replicator,
        })
    }

    /// Let anyone create a church on the main domain.
    pub fn with_signup(self, open: bool) -> Self {
        Multi { signup_open: open, ..self }
    }

    pub fn signup_open(&self) -> bool {
        self.signup_open
    }

    pub fn base_domain(&self) -> &str {
        &self.base_domain
    }

    pub fn site(&self, host: &str) -> Site {
        site_for_host(host, &self.base_domain)
    }

    fn control(&self) -> MutexGuard<'_, Connection> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn church_path(&self, id: i64) -> PathBuf {
        self.data_dir.join("churches").join(format!("{id}.db"))
    }

    pub fn find(&self, slug: &str) -> rusqlite::Result<Option<ChurchRow>> {
        self.control()
            .query_row(
                "SELECT id, slug, name, status, created_at FROM churches WHERE slug = ?1",
                [slug],
                row_to_church,
            )
            .optional()
    }

    pub fn list(&self) -> rusqlite::Result<Vec<ChurchRow>> {
        let conn = self.control();
        let mut stmt = conn.prepare("SELECT id, slug, name, status, created_at FROM churches ORDER BY slug")?;
        stmt.query_map([], row_to_church)?.collect()
    }

    /// Looks the church up on every request, so a suspension (e.g. from the
    /// CLI, another process) takes effect immediately.
    fn church_for_request(&self, slug: &str) -> Result<Arc<ChurchDb>, ApiError> {
        let row = self.find(slug)?.ok_or_else(no_church)?;
        match row.status.as_str() {
            "active" => {}
            "suspended" => {
                return Err(ApiError::forbidden("This church's RoomLog is suspended. Please contact the church office."));
            }
            _ => return Err(no_church()),
        }
        self.church(row.id).map_err(|e| {
            tracing::error!(church = row.id, "can't open church database: {e}");
            ApiError::unavailable("This church's RoomLog can't be opened right now. Please try again later.")
        })
    }

    /// A church's database, opening (and upgrading) it if needed.
    pub fn church(&self, id: i64) -> Result<Arc<ChurchDb>, String> {
        self.open.get(id, &id.to_string(), || self.open_file(id))
    }

    pub fn replicator(&self) -> Option<&Arc<Replicator>> {
        self.replicator.as_ref()
    }

    fn open_file(&self, id: i64) -> Result<Connection, String> {
        let path = self.church_path(id);
        let name = replica_name(id);
        if !path.exists() {
            // Never create one by accident: a listed church without a file is
            // a fault, unless there's a copy to restore.
            let restored = match &self.replicator {
                Some(rep) => rep.restore(&name, None, None, &path)?,
                None => None,
            };
            match restored {
                Some(snap) => tracing::warn!(church = id, "database was missing; restored the copy from {} UTC", snap.at),
                None => return Err(format!("{} is missing", path.display())),
            }
        }
        let backups = self.data_dir.join("backups");
        let mut conn = db::open_with_backup(&path.to_string_lossy(), |v| {
            backups.join(format!("{id}.v{v}-backup-{}.db", db::backup_stamp())).to_string_lossy().into_owned()
        })
        .map_err(|e| e.to_string())?;
        prune_backups(&backups, id);
        if let Some(rep) = &self.replicator {
            rep.watch(&mut conn, &name, &path, 0).map_err(|e| e.to_string())?;
        }
        Ok(conn)
    }

    /// Queues a copy of every church and the control database (e.g. when
    /// replication is first turned on), then makes them.
    pub fn replicate_all(&self) -> Result<usize, String> {
        let rep = self.replicator.as_ref().ok_or("Set REPLICA_URL first")?;
        let churches = self.list().map_err(|e| e.to_string())?;
        rep.mark("control", &self.data_dir.join("control.db"), 0);
        for c in &churches {
            rep.mark(&replica_name(c.id), &self.church_path(c.id), 0);
        }
        rep.flush()?;
        Ok(churches.len())
    }

    /// Closes a church's database now, unless something is using it.
    pub fn forget(&self, id: i64) {
        self.open.forget(id);
    }

    #[cfg(test)]
    fn open_count(&self) -> usize {
        self.open.len()
    }

    /// Adds a church: its control row and a fresh database, which `setup` fills
    /// in (first admin, settings). Keep `setup` quick: hash passwords first.
    pub fn create(
        &self,
        slug: &str,
        name: &str,
        setup: impl FnOnce(&Connection) -> Result<(), String>,
    ) -> Result<ChurchRow, String> {
        self.add(slug, name, |path| {
            let conn = db::open(path).map_err(|e| e.to_string())?;
            db::set_setting(&conn, "church_name", name.trim()).map_err(|e| e.to_string())?;
            setup(&conn)?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e| e.to_string())
        })
    }

    /// Adds a church from an existing RoomLog database file (e.g. a self-hosted
    /// one): a consistent copy, upgraded to this version.
    pub fn import(&self, slug: &str, name: &str, source: &Path) -> Result<ChurchRow, String> {
        db::check_file(source)?;
        let src = Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("Can't open {}: {e}", source.display()))?;
        let backups = self.data_dir.join("backups");
        self.add(slug, name, |path| {
            src.execute("VACUUM INTO ?1", [path]).map_err(|e| format!("Copying failed: {e}"))?;
            let conn = db::open_with_backup(path, |v| {
                backups.join(format!("import-{slug}.v{v}-backup-{}.db", db::backup_stamp())).to_string_lossy().into_owned()
            })
            .map_err(|e| format!("Upgrading the copy failed: {e}"))?;
            // Sessions from the old server mean nothing here.
            conn.execute("DELETE FROM sessions", []).map_err(|e| e.to_string())?;
            conn.execute("INSERT OR IGNORE INTO settings(key, value) VALUES ('church_name', ?1)", [name.trim()])
                .map_err(|e| e.to_string())?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e| e.to_string())
        })
    }

    /// Lists the church as `creating` (invisible to requests), lets `make`
    /// build its file, then makes it active. If anything fails, nothing is
    /// left behind. The control database isn't locked while `make` runs.
    fn add(&self, slug: &str, name: &str, make: impl FnOnce(&str) -> Result<(), String>) -> Result<ChurchRow, String> {
        check_slug(slug)?;
        let name = name.trim();
        if name.is_empty() {
            return Err("The church name is required".into());
        }
        let created_at = db::fmt_dt(chrono::Utc::now().naive_utc());
        let inserted = self
            .control()
            .execute("INSERT INTO churches(slug, name, created_at) VALUES (?1, ?2, ?3)", params![slug, name, created_at]);
        let id = match inserted {
            Ok(_) => self.control().query_row("SELECT id FROM churches WHERE slug = ?1", [slug], |r| r.get::<_, i64>(0)),
            Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
                return Err(format!("{slug}.{} is already taken", self.base_domain));
            }
            Err(e) => Err(e),
        }
        .map_err(|e| e.to_string())?;
        let path = self.church_path(id);
        let made = if path.exists() { Err(format!("{} already exists", path.display())) } else { make(&path.to_string_lossy()) };
        let activated = made.and_then(|()| {
            self.control()
                .execute("UPDATE churches SET status = 'active' WHERE id = ?1", [id])
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        if let Err(e) = activated {
            let _ = self.control().execute("DELETE FROM churches WHERE id = ?1", [id]);
            remove_db_files(&path);
            return Err(e);
        }
        // Built without the watched connection, so copy it explicitly.
        if let Some(rep) = &self.replicator {
            rep.mark(&replica_name(id), &path, 0);
        }
        Ok(ChurchRow { id, slug: slug.into(), name: name.into(), status: "active".into(), created_at })
    }

    pub fn set_status(&self, slug: &str, status: &str) -> Result<(), String> {
        let n = self
            .control()
            .execute("UPDATE churches SET status = ?1 WHERE slug = ?2", params![status, slug])
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("No church called {slug}"));
        }
        if status == "active" {
            // Resuming a closing church keeps it.
            self.control()
                .execute(
                    "UPDATE lifecycle SET delete_after = NULL WHERE church_id = (SELECT id FROM churches WHERE slug = ?1)",
                    [slug],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// A church's admin closes it (docs/gdpr-plan.md, B7): it's suspended now
    /// and deleted for good after `GRACE_DAYS`, unless resumed. Returns when.
    pub fn close(&self, id: i64, by: &str) -> Result<String, String> {
        let when = days_from_now(GRACE_DAYS);
        let c = self.control();
        c.execute("UPDATE churches SET status = 'suspended' WHERE id = ?1", [id]).map_err(|e| e.to_string())?;
        c.execute(
            "INSERT INTO lifecycle(church_id, delete_after, closed_by) VALUES (?1, ?2, ?3)
             ON CONFLICT(church_id) DO UPDATE SET delete_after = ?2, closed_by = ?3",
            params![id, when, by],
        )
        .map_err(|e| e.to_string())?;
        Ok(when)
    }

    /// When a church is due to be deleted, if it's closing.
    pub fn closing(&self, id: i64) -> Result<Option<String>, String> {
        self.control()
            .query_row("SELECT delete_after FROM lifecycle WHERE church_id = ?1", [id], |r| r.get::<_, Option<String>>(0))
            .optional()
            .map(Option::flatten)
            .map_err(|e| e.to_string())
    }

    /// Daily (docs/gdpr-plan.md, B1, B6, B7): deletes churches whose closing
    /// period is over, removes what's left of deleted churches once their
    /// grace period is over, prunes old copies, and runs every church's
    /// clean-up. Returns what it did, for the log.
    pub fn sweep(&self) -> Result<String, String> {
        let now = db::fmt_dt(chrono::Utc::now().naive_utc());
        let due = |sql: &str| -> Result<Vec<i64>, String> {
            let c = self.control();
            let mut stmt = c.prepare(sql).map_err(|e| e.to_string())?;
            let ids = stmt.query_map([&now], |r| r.get(0)).map_err(|e| e.to_string())?.collect::<Result<Vec<i64>, _>>();
            ids.map_err(|e| e.to_string())
        };
        let mut closed = 0;
        for id in due("SELECT church_id FROM lifecycle WHERE delete_after <= ?1")? {
            let slug: Option<String> = self
                .control()
                .query_row("SELECT slug FROM churches WHERE id = ?1", [id], |r| r.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            match slug {
                // Closed by the church: nothing to keep, so it all goes now.
                Some(slug) => {
                    self.delete_inner(&slug, false)?;
                    closed += 1;
                }
                None => {
                    self.control().execute("DELETE FROM lifecycle WHERE church_id = ?1", [id]).map_err(|e| e.to_string())?;
                }
            }
        }
        let mut purged = 0;
        for id in due("SELECT church_id FROM lifecycle WHERE purge_after <= ?1")? {
            self.purge(id)?;
            purged += 1;
        }
        crate::maintenance::prune_files(&self.data_dir.join("trash"), "", usize::MAX, crate::maintenance::FILE_DAYS);
        let mut cleaned = 0;
        // Opening every church is the slow part: once a day.
        let churches = if crate::maintenance::first_today("multi") { self.list().map_err(|e| e.to_string())? } else { vec![] };
        for row in churches.into_iter().filter(|r| r.status != "creating") {
            prune_backups(&self.data_dir.join("backups"), row.id);
            match self.church(row.id) {
                Ok(db) => match crate::maintenance::if_due(db.key_str(), &mut db.conn()) {
                    Ok(Some(s)) if s.bookings + s.loans > 0 => cleaned += 1,
                    Ok(_) => {}
                    Err(e) => tracing::error!(church = row.id, "daily clean-up failed: {e}"),
                },
                Err(e) => tracing::error!(church = row.id, "can't open church database for its clean-up: {e}"),
            }
        }
        Ok(format!("{closed} closed churches deleted, {purged} deleted churches' copies removed, {cleaned} churches had details removed"))
    }

    /// Removes a deleted church's trash copy, pre-upgrade copies and replicas.
    fn purge(&self, id: i64) -> Result<(), String> {
        for (dir, prefix) in [("trash", format!("{id}-")), ("backups", format!("{id}.v"))] {
            crate::maintenance::prune_files(&self.data_dir.join(dir), &prefix, 0, 0);
        }
        if let Some(rep) = &self.replicator {
            rep.forget(&replica_name(id));
            rep.delete_all(&replica_name(id))?;
        }
        self.control().execute("DELETE FROM lifecycle WHERE church_id = ?1", [id]).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Removes a church. A copy is kept in `trash/` for `GRACE_DAYS`, then it
    /// and the church's replicas and pre-upgrade copies are removed (`sweep`).
    /// The slug can be reused at once.
    pub fn delete(&self, slug: &str) -> Result<PathBuf, String> {
        self.delete_inner(slug, true).map(|p| p.unwrap_or_default())
    }

    fn delete_inner(&self, slug: &str, keep_copy: bool) -> Result<Option<PathBuf>, String> {
        let row = self.find(slug).map_err(|e| e.to_string())?.ok_or_else(|| format!("No church called {slug}"))?;
        let path = self.church_path(row.id);
        let copy = self.data_dir.join("trash").join(format!("{}-{}-{}.db", row.id, row.slug, db::backup_stamp()));
        self.control()
            .execute(
                "INSERT INTO lifecycle(church_id, purge_after) VALUES (?1, ?2)
                 ON CONFLICT(church_id) DO UPDATE SET purge_after = ?2, delete_after = NULL",
                params![row.id, if keep_copy { days_from_now(GRACE_DAYS) } else { days_from_now(0) }],
            )
            .map_err(|e| e.to_string())?;
        if !keep_copy {
            self.control().execute("DELETE FROM churches WHERE id = ?1", [row.id]).map_err(|e| e.to_string())?;
            self.open.forget(row.id);
            remove_db_files(&path);
            self.purge(row.id)?;
            return Ok(None);
        }
        if path.exists() {
            let conn = Connection::open(&path).map_err(|e| e.to_string())?;
            conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
            conn.execute("VACUUM INTO ?1", [copy.to_string_lossy()]).map_err(|e| format!("Couldn't copy it to the trash: {e}"))?;
        }
        self.control().execute("DELETE FROM churches WHERE id = ?1", [row.id]).map_err(|e| e.to_string())?;
        self.open.forget(row.id);
        remove_db_files(&path);
        Ok(Some(copy))
    }
}

/// A church's name in the replica storage.
pub fn replica_name(id: i64) -> String {
    format!("churches/{id}")
}

fn row_to_church(r: &rusqlite::Row) -> rusqlite::Result<ChurchRow> {
    Ok(ChurchRow { id: r.get(0)?, slug: r.get(1)?, name: r.get(2)?, status: r.get(3)?, created_at: r.get(4)? })
}

fn remove_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

/// Keeps the newest `BACKUPS_KEPT` pre-upgrade copies of a church, none older
/// than `maintenance::FILE_DAYS`.
fn prune_backups(dir: &Path, id: i64) {
    crate::maintenance::prune_files(dir, &format!("{id}.v"), BACKUPS_KEPT, crate::maintenance::FILE_DAYS);
}

/// Extractor: the church the request is for. Resolved once per request.
#[derive(Clone)]
pub struct Church(Arc<ChurchDb>);

impl Church {
    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.0.conn()
    }
    pub fn key(&self) -> &str {
        &self.0.key
    }
}

impl ChurchDb {
    pub fn key_str(&self) -> &str {
        &self.key
    }
}

impl FromRequestParts<AppState> for Church {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        if let Some(c) = parts.extensions.get::<Church>() {
            return Ok(c.clone());
        }
        let church = Church(state.store.for_request(parts)?);
        parts.extensions.insert(church.clone());
        Ok(church)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_map_to_sites() {
        let site = |h: &str| site_for_host(h, "roomlog.test");
        assert_eq!(site("roomlog.test"), Site::Platform);
        assert_eq!(site("www.roomlog.test:8080"), Site::Platform);
        assert_eq!(site("St-Marys.RoomLog.test."), Site::Church("st-marys".into()));
        assert_eq!(site("st-marys.roomlog.test:443"), Site::Church("st-marys".into()));
        assert_eq!(site("a.b.roomlog.test"), Site::Unknown, "one label only");
        assert_eq!(site("evilroomlog.test"), Site::Unknown);
        assert_eq!(site("st-marys.other.test"), Site::Unknown);
        assert_eq!(site("api.roomlog.test"), Site::Unknown, "reserved");
        assert_eq!(site("[::1]:8080"), Site::Unknown);
        assert_eq!(site(""), Site::Unknown);
    }

    #[test]
    fn slugs() {
        assert!(check_slug("st-marys").is_ok());
        assert!(check_slug("grace2").is_ok());
        for bad in ["ab", "-abc", "abc-", "a--b", "St-Marys", "st marys", "st.marys", "admin", &"x".repeat(41)] {
            assert!(check_slug(bad).is_err(), "{bad}");
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("roomlog-tenancy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn create_suspend_delete_and_reuse_a_slug() {
        let dir = temp_dir("lifecycle");
        let m = Multi::open(&dir, "roomlog.test", 10, None).unwrap();
        let a = m.create("grace", "Grace Church", |_| Ok(())).unwrap();
        assert!(m.create("grace", "Another", |_| Ok(())).unwrap_err().contains("already taken"));
        assert!(m.church_path(a.id).exists());
        let db = m.church(a.id).unwrap();
        assert_eq!(db::get_settings(&db.conn()).unwrap().church_name, "Grace Church");

        // A failing setup leaves neither a row nor a file.
        assert!(m.create("broken", "Broken", |_| Err("nope".into())).is_err());
        assert!(m.find("broken").unwrap().is_none());
        assert_eq!(std::fs::read_dir(dir.join("churches")).unwrap().filter(|e| {
            e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".db")
        }).count(), 1);

        m.set_status("grace", "suspended").unwrap();
        assert_eq!(m.find("grace").unwrap().unwrap().status, "suspended");
        m.set_status("grace", "active").unwrap();

        drop(db);
        let copy = m.delete("grace").unwrap();
        assert!(copy.exists() && !m.church_path(a.id).exists());
        // The slug is free again, and gets a new file: never the old church's.
        let b = m.create("grace", "Grace Again", |_| Ok(())).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(db::get_settings(&m.church(b.id).unwrap().conn()).unwrap().church_name, "Grace Again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closed_and_deleted_churches_go_for_good() {
        use crate::replica::{Backend, Replicator};
        let dir = temp_dir("lifecycle-purge");
        let rep = Replicator::new(Backend::Dir(dir.join("replicas")));
        let m = Multi::open(&dir, "roomlog.test", 10, Some(rep.clone())).unwrap();
        let closing = m.create("closing", "Closing", |_| Ok(())).unwrap();
        let deleted = m.create("deleted", "Deleted", |_| Ok(())).unwrap();
        rep.flush().unwrap();
        let copies = |id: i64| rep.snapshots(&replica_name(id)).unwrap().len();
        assert!(copies(closing.id) > 0 && copies(deleted.id) > 0);
        let past = db::fmt_dt(chrono::Utc::now().naive_utc() - chrono::Duration::days(1));

        // Closed by its admin: suspended, then deleted with everything once the 30 days are up.
        m.close(closing.id, "admin").unwrap();
        assert_eq!(m.find("closing").unwrap().unwrap().status, "suspended");
        m.sweep().unwrap();
        assert!(m.find("closing").unwrap().is_some(), "not yet");
        m.control().execute("UPDATE lifecycle SET delete_after = ?1", [&past]).unwrap();
        m.sweep().unwrap();
        assert!(m.find("closing").unwrap().is_none());
        assert!(!m.church_path(closing.id).exists());
        assert_eq!(copies(closing.id), 0, "its replicas are gone");

        // Deleted by the operator: a trash copy for 30 days, then that and the replicas go.
        let trash = m.delete("deleted").unwrap();
        assert!(trash.exists() && copies(deleted.id) > 0);
        m.sweep().unwrap();
        assert!(trash.exists(), "kept for the grace period");
        m.control().execute("UPDATE lifecycle SET purge_after = ?1", [&past]).unwrap();
        m.sweep().unwrap();
        assert!(!trash.exists());
        assert_eq!(copies(deleted.id), 0);
        assert_eq!(m.control().query_row("SELECT COUNT(*) FROM lifecycle", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_churches_are_closed_but_not_ones_in_use() {
        let dir = temp_dir("evict");
        let m = Multi::open(&dir, "roomlog.test", 5, None).unwrap();
        let ids: Vec<i64> = (0..8).map(|i| m.create(&format!("church{i}"), "C", |_| Ok(())).unwrap().id).collect();
        let held = m.church(ids[0]).unwrap();
        for &id in &ids[1..] {
            m.church(id).unwrap();
        }
        assert!(m.open_count() <= 5, "{}", m.open_count());
        // The one in use is still the same connection.
        assert!(Arc::ptr_eq(&held, &m.church(ids[0]).unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_a_self_hosted_database() {
        let dir = temp_dir("import");
        let m = Multi::open(&dir, "roomlog.test", 10, None).unwrap();
        let src = dir.join("selfhosted.db");
        {
            let conn = db::open(&src.to_string_lossy()).unwrap();
            conn.execute("INSERT INTO rooms(name) VALUES ('Main Hall')", []).unwrap();
        }
        let row = m.import("imported", "Imported", &src).unwrap();
        let db = m.church(row.id).unwrap();
        let rooms: i64 = db.conn().query_row("SELECT COUNT(*) FROM rooms", [], |r| r.get(0)).unwrap();
        assert_eq!(rooms, 1);

        std::fs::write(dir.join("junk.db"), b"not a database").unwrap();
        assert!(m.import("junk", "Junk", &dir.join("junk.db")).is_err());
        assert!(m.find("junk").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
