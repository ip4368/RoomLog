//! A node (`roomlog node`): serves the churches the control service assigns
//! to it, and no others.
//!
//! * It heartbeats every `HEARTBEAT`; while the last answered heartbeat was
//!   sent less than `LEASE` ago, it has a lease. Without one (the control
//!   service is unreachable) it still answers reads but refuses writes: it
//!   can't tell "the control service is down" from "I've been cut off, and
//!   my churches have gone elsewhere".
//! * It keeps the church map in memory, asking for changes once a second.
//!   Requests for churches that aren't its own get `421 Misdirected Request`,
//!   so the router refreshes its map and tries again.
//! * Files are `churches/<id>.e<epoch>.db`. A church it gets (new epoch) is
//!   restored from the newest copy no newer than that epoch; an old file is
//!   never reused. Changes are copied under its epoch.
//! * When a church is being moved off it, it stops serving it, waits for
//!   requests in progress, stores a final copy, and tells the control service.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::http::Method;
use rusqlite::Connection;

use super::ControlClient;
use super::control::{ChurchEntry, HEARTBEAT, LEASE, MapUpdate, NodeEntry};
use crate::api::ApiError;
use crate::db;
use crate::replica::Replicator;
use crate::tenancy::{ChurchDb, OpenCache, Site, replica_name, site_for_host};

pub struct NodeConfig {
    pub id: String,
    /// How routers reach this node, e.g. http://10.0.0.5:8080.
    pub addr: String,
    pub base_domain: String,
    pub data_dir: PathBuf,
    pub max_open: usize,
    pub signup_open: bool,
}

#[derive(Default)]
struct View {
    loaded: bool,
    version: i64,
    by_id: HashMap<i64, ChurchEntry>,
    by_slug: HashMap<String, i64>,
    nodes: Vec<NodeEntry>,
}

impl View {
    fn apply(&mut self, update: MapUpdate) {
        if update.full {
            self.by_id.clear();
            self.by_slug.clear();
        }
        for c in update.churches {
            if let Some(old) = self.by_id.remove(&c.id)
                && let Some(s) = old.slug
            {
                self.by_slug.remove(&s);
            }
            if c.status != "deleted" {
                if let Some(s) = &c.slug {
                    self.by_slug.insert(s.clone(), c.id);
                }
                self.by_id.insert(c.id, c);
            }
        }
        self.version = update.version;
        self.nodes = update.nodes;
        self.loaded = true;
    }
}

pub struct Node {
    cfg: NodeConfig,
    client: ControlClient,
    replicator: Arc<Replicator>,
    view: RwLock<View>,
    /// Until when this node may serve (from its last answered heartbeat).
    lease_until: Mutex<Option<Instant>>,
    cache: OpenCache<(i64, u64)>,
    releasing: Mutex<HashSet<i64>>,
}

impl Node {
    /// Starts heartbeating, following the map and tidying up, in background threads.
    pub fn start(cfg: NodeConfig, client: ControlClient, replicator: Arc<Replicator>) -> Result<Arc<Node>, String> {
        for sub in ["churches", "backups", "tmp"] {
            let d = cfg.data_dir.join(sub);
            std::fs::create_dir_all(&d).map_err(|e| format!("Can't create {}: {e}", d.display()))?;
        }
        let node = Arc::new(Node {
            cache: OpenCache::new(cfg.max_open),
            cfg,
            client,
            replicator,
            view: RwLock::default(),
            lease_until: Mutex::new(None),
            releasing: Mutex::default(),
        });
        let n = node.clone();
        std::thread::spawn(move || n.heartbeat_loop());
        let n = node.clone();
        std::thread::spawn(move || n.follow_map());
        let n = node.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(30));
                n.tidy();
            }
        });
        Ok(node)
    }

    pub fn id(&self) -> &str {
        &self.cfg.id
    }
    pub fn base_domain(&self) -> &str {
        &self.cfg.base_domain
    }
    pub fn signup_open(&self) -> bool {
        self.cfg.signup_open
    }
    pub fn site(&self, host: &str) -> Site {
        site_for_host(host, &self.cfg.base_domain)
    }

    fn heartbeat_loop(self: &Arc<Self>) {
        let mut had_lease = false;
        loop {
            let sent = Instant::now();
            // The lease only counts once this node has seen every assignment
            // up to the heartbeat: after a pause (or a split that healed), its
            // churches may have gone elsewhere, and its map must say so before
            // it serves anything again.
            let renewed = self.client.heartbeat(&self.cfg.id, &self.cfg.addr).and_then(|version| {
                let have = self.view.read().unwrap_or_else(|e| e.into_inner()).version;
                if have < version {
                    self.apply(self.client.map(have)?);
                }
                Ok(())
            });
            match renewed {
                Ok(()) => {
                    *self.lease_until.lock().unwrap_or_else(|e| e.into_inner()) = Some(sent + LEASE);
                    if !had_lease {
                        tracing::info!(node = self.cfg.id, "checked in with the control service");
                    }
                    had_lease = true;
                }
                Err(e) => {
                    if had_lease && !self.lease_valid() {
                        tracing::error!(node = self.cfg.id, "lost touch with the control service; refusing changes until it's back: {e}");
                        had_lease = false;
                    } else if !had_lease {
                        tracing::warn!(node = self.cfg.id, "can't check in with the control service: {e}");
                    }
                }
            }
            std::thread::sleep(HEARTBEAT.saturating_sub(sent.elapsed()));
        }
    }

    pub fn lease_valid(&self) -> bool {
        self.lease_until.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| Instant::now() < t)
    }

    /// Churches assigned to this node (active, not moving), as `(id, epoch)`.
    fn mine(&self) -> Vec<(i64, u64)> {
        let view = self.view.read().unwrap_or_else(|e| e.into_inner());
        view.by_id
            .values()
            .filter(|c| c.status == "active" && !c.moving && c.node.as_deref() == Some(self.cfg.id.as_str()))
            .map(|c| (c.id, c.epoch))
            .collect()
    }

    /// Already-open databases for churches this node serves. Empty without a
    /// lease: its churches may already be elsewhere, so background writers
    /// (the WhatsApp sender) must not touch them.
    pub fn open_served_churches(&self) -> Vec<Arc<ChurchDb>> {
        if !self.lease_valid() {
            return vec![];
        }
        self.mine().into_iter().filter_map(|k| self.cache.peek(k)).collect()
    }

    /// The churches this node serves that `keep` (given the church id)
    /// selects, opening databases as needed.
    pub fn served_churches(&self, keep: impl Fn(i64) -> bool) -> Vec<Arc<ChurchDb>> {
        if !self.lease_valid() {
            return vec![];
        }
        self.mine()
            .into_iter()
            .filter(|&(id, _)| keep(id))
            .filter_map(|(id, epoch)| match self.cache.get((id, epoch), &id.to_string(), || self.open_file(id, epoch)) {
                Ok(db) => Some(db),
                Err(e) => {
                    tracing::error!(church = id, "can't open church database: {e}");
                    None
                }
            })
            .collect()
    }

    fn follow_map(self: &Arc<Self>) {
        loop {
            let since = self.view.read().unwrap_or_else(|e| e.into_inner()).version;
            match self.client.map(since) {
                Ok(update) => self.apply(update),
                Err(e) => tracing::debug!("map update failed: {e}"),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn apply(self: &Arc<Self>, update: MapUpdate) {
        let changed: Vec<ChurchEntry> = update.churches.clone();
        let full = update.full;
        self.view.write().unwrap_or_else(|e| e.into_inner()).apply(update);
        // Close churches (or old epochs of them) that aren't ours any more.
        for (id, epoch) in self.cache.keys() {
            if !self.serves(id, epoch) {
                self.cache.forget((id, epoch));
            }
        }
        // Hand over churches being moved off this node.
        let view = self.view.read().unwrap_or_else(|e| e.into_inner());
        let leaving: Vec<(i64, u64)> = if full { view.by_id.values().cloned().collect() } else { changed }
            .into_iter()
            .filter(|c| c.moving && c.node.as_deref() == Some(self.cfg.id.as_str()))
            .map(|c| (c.id, c.epoch))
            .collect();
        drop(view);
        for (id, epoch) in leaving {
            if self.releasing.lock().unwrap_or_else(|e| e.into_inner()).insert(id) {
                let n = self.clone();
                std::thread::spawn(move || {
                    n.release(id, epoch);
                    n.releasing.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                });
            }
        }
    }

    /// Is `(id, epoch)` this node's to serve right now (moving or not)?
    fn serves(&self, id: i64, epoch: u64) -> bool {
        self.view
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .by_id
            .get(&id)
            .is_some_and(|c| c.node.as_deref() == Some(self.cfg.id.as_str()) && c.epoch == epoch && c.status == "active")
    }

    fn release(&self, id: i64, epoch: u64) {
        // Requests in progress finish first (new ones are refused: it's moving).
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.cache.forget((id, epoch)) {
            if Instant::now() > deadline {
                tracing::error!(church = id, "still in use after 30 s; not handing it over yet");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let name = replica_name(id);
        let path = self.path(id, epoch);
        if path.exists() {
            if let Err(e) = self.replicator.upload(&name, &path, epoch) {
                tracing::error!(church = id, "storing the final copy failed, so it stays here for now: {e}");
                return;
            }
            self.replicator.forget(&name);
        }
        match self.client.released(id, &self.cfg.id, epoch) {
            Ok(c) => tracing::info!(church = id, to = c.node.as_deref().unwrap_or("?"), "handed over"),
            Err(e) => tracing::warn!(church = id, "handing over: {e}"),
        }
    }

    fn path(&self, id: i64, epoch: u64) -> PathBuf {
        self.cfg.data_dir.join("churches").join(format!("{id}.e{epoch}.db"))
    }

    /// Deletes files of churches (or epochs) this node no longer serves.
    /// Daily clean-up of the churches this node serves (docs/gdpr-plan.md, B1),
    /// and pre-upgrade copies older than 30 days. Only while it holds a lease:
    /// otherwise its churches may already be elsewhere.
    pub fn sweep(&self) {
        crate::maintenance::prune_files(&self.cfg.data_dir.join("backups"), "", usize::MAX, crate::maintenance::FILE_DAYS);
        if !self.lease_valid() || !crate::maintenance::first_today("node") {
            return;
        }
        let mine: Vec<(i64, u64)> = {
            let view = self.view.read().unwrap_or_else(|e| e.into_inner());
            view.by_id
                .values()
                .filter(|c| c.status == "active" && !c.moving && c.node.as_deref() == Some(self.cfg.id.as_str()))
                .map(|c| (c.id, c.epoch))
                .collect()
        };
        for (id, epoch) in mine {
            if !self.lease_valid() {
                return;
            }
            match self.cache.get((id, epoch), &id.to_string(), || self.open_file(id, epoch)) {
                Ok(db) => {
                    if let Err(e) = crate::maintenance::if_due(db.key_str(), &mut db.conn()) {
                        tracing::error!(church = id, "daily clean-up failed: {e}");
                    }
                }
                Err(e) => tracing::error!(church = id, "can't open church database for its clean-up: {e}"),
            }
        }
    }

    /// The church's admin closes it (docs/gdpr-plan.md, B7). Returns when it
    /// will be deleted.
    pub fn close(&self, id: i64) -> Result<String, String> {
        let ms = self.client.close(id)?;
        let at = chrono::DateTime::from_timestamp_millis(ms).map(|t| t.naive_utc()).unwrap_or_default();
        Ok(db::fmt_dt(at))
    }

    fn tidy(&self) {
        if !self.view.read().unwrap_or_else(|e| e.into_inner()).loaded {
            return;
        }
        let Ok(entries) = std::fs::read_dir(self.cfg.data_dir.join("churches")) else { return };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let Some((id, epoch)) = parse_file(&file) else { continue };
            if !self.serves(id, epoch) && self.cache.forget((id, epoch)) {
                remove_db_files(&self.path(id, epoch));
                tracing::debug!(church = id, epoch, "removed a file this server no longer needs");
            }
        }
    }

    /// The church a request is for, if it's ours and may be served.
    pub fn church_for_request(&self, slug: &str, method: &Method) -> Result<Arc<ChurchDb>, ApiError> {
        let entry = {
            let view = self.view.read().unwrap_or_else(|e| e.into_inner());
            if !view.loaded {
                return Err(ApiError::unavailable("This server is starting up. Please try again in a moment."));
            }
            view.by_slug.get(slug).and_then(|id| view.by_id.get(id)).cloned()
        };
        let Some(c) = entry.filter(|c| c.status != "creating") else {
            return Err(ApiError::not_found_msg("There's no church at this address"));
        };
        if c.node.as_deref() != Some(self.cfg.id.as_str()) {
            return Err(ApiError::misdirected());
        }
        if c.moving {
            return Err(ApiError::unavailable("This church's RoomLog is moving to another server. Please try again in a moment."));
        }
        if c.suspended {
            return Err(ApiError::forbidden("This church's RoomLog is suspended. Please contact the church office."));
        }
        if !self.lease_valid() && !matches!(*method, Method::GET | Method::HEAD) {
            return Err(ApiError::unavailable("Changes can't be saved right now. Please try again in a minute."));
        }
        self.cache.get((c.id, c.epoch), &c.id.to_string(), || self.open_file(c.id, c.epoch)).map_err(|e| {
            tracing::error!(church = c.id, "can't open church database: {e}");
            ApiError::unavailable("This church's RoomLog can't be opened right now. Please try again later.")
        })
    }

    fn open_file(&self, id: i64, epoch: u64) -> Result<Connection, String> {
        let path = self.path(id, epoch);
        let name = replica_name(id);
        if !path.exists() {
            // New to this node at this epoch: start from the newest copy.
            match self.replicator.restore(&name, Some(epoch), None, &path)? {
                Some(s) => tracing::info!(church = id, epoch, "took over; restored the copy from {} UTC", s.at),
                None => return Err(format!("no copy of church {id} to start from")),
            }
        }
        let backups = self.cfg.data_dir.join("backups");
        let mut conn = db::open_with_backup(&path.to_string_lossy(), |v| {
            backups.join(format!("{id}.e{epoch}.v{v}-backup-{}.db", db::backup_stamp())).to_string_lossy().into_owned()
        })
        .map_err(|e| e.to_string())?;
        self.replicator.watch(&mut conn, &name, &path, epoch).map_err(|e| e.to_string())?;
        Ok(conn)
    }

    pub fn exists(&self, slug: &str) -> bool {
        self.view.read().unwrap_or_else(|e| e.into_inner()).by_slug.contains_key(slug)
    }

    /// Creates a church: listed by the control service, its first copy stored
    /// here, then made active. The node it's assigned to restores that copy on
    /// first use.
    pub fn create(&self, slug: &str, name: &str, setup: impl FnOnce(&Connection) -> Result<(), String>) -> Result<ChurchEntry, String> {
        create_church(&self.client, &self.replicator, &self.cfg.data_dir.join("tmp"), slug, name, |path| {
            let conn = db::open(path).map_err(|e| e.to_string())?;
            db::set_setting(&conn, "church_name", name.trim()).map_err(|e| e.to_string())?;
            setup(&conn)?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e| e.to_string())
        })
    }

    pub fn checkpoint(&self) -> rusqlite::Result<()> {
        self.cache.checkpoint()
    }
}

/// Creates a church in a cluster: `make` builds its database at the given
/// path, which is stored as the first copy (epoch 1) before the church goes
/// live. Used by nodes (sign-up) and by admin commands.
pub fn create_church(
    client: &ControlClient,
    replicator: &Replicator,
    tmp_dir: &Path,
    slug: &str,
    name: &str,
    make: impl FnOnce(&str) -> Result<(), String>,
) -> Result<ChurchEntry, String> {
    let entry = client.create(slug, name)?;
    std::fs::create_dir_all(tmp_dir).map_err(|e| e.to_string())?;
    let tmp = tmp_dir.join(format!("new-{}-{:08x}.db", entry.id, rand::random::<u32>()));
    let stored = make(&tmp.to_string_lossy()).and_then(|()| replicator.upload(&replica_name(entry.id), &tmp, entry.epoch));
    remove_db_files(&tmp);
    if let Err(e) = stored {
        let _ = client.abandon(entry.id);
        return Err(e);
    }
    client.activate(entry.id)
}

fn parse_file(file: &str) -> Option<(i64, u64)> {
    let (id, rest) = file.strip_suffix(".db")?.split_once(".e")?;
    Some((id.parse().ok()?, rest.parse().ok()?))
}

fn remove_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(parse_file("42.e3.db"), Some((42, 3)));
        assert_eq!(parse_file("42.e3.db-wal"), None);
        assert_eq!(parse_file("42.db"), None);
    }

    #[test]
    fn the_view_follows_changes() {
        let entry = |id: i64, slug: &str, status: &str| ChurchEntry {
            id,
            slug: (status != "deleted").then(|| slug.to_string()),
            name: "C".into(),
            status: status.into(),
            suspended: false,
            node: Some("a".into()),
            epoch: 1,
            moving: false,
        };
        let mut v = View::default();
        v.apply(MapUpdate { version: 1, full: true, churches: vec![entry(1, "one", "active"), entry(2, "two", "active")], nodes: vec![] });
        assert_eq!(v.by_slug.len(), 2);
        v.apply(MapUpdate { version: 2, full: false, churches: vec![entry(1, "", "deleted")], nodes: vec![] });
        assert!(!v.by_slug.contains_key("one") && !v.by_id.contains_key(&1));
        v.apply(MapUpdate { version: 3, full: true, churches: vec![entry(3, "three", "active")], nodes: vec![] });
        assert_eq!((v.by_slug.len(), v.version), (1, 3));
    }
}
