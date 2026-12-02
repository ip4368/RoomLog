//! The control service (`roomlog control`): which churches exist, and which
//! node serves each one. No church data.
//!
//! * Nodes heartbeat every `HEARTBEAT`. A node serves only while its lease is
//!   current (`LEASE`, measured on the node from when it sent the heartbeat);
//!   the control service reassigns a node's churches only after hearing
//!   nothing for `DEAD_AFTER`, which is longer, so two nodes never serve one
//!   church at once.
//! * Every reassignment increments the church's epoch. Nodes name their files,
//!   and their copies in the replica storage, by epoch, so a node that was cut
//!   off can't overwrite the new owner's data.
//! * Moving a church: it's marked `moving`, its node stops serving it, stores
//!   a final copy and says it has `released` it; then it goes to the new node
//!   with the next epoch.
//! * Every change to a church bumps a version number; routers and nodes keep
//!   the whole map in memory and ask for changes since the version they have.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::replica::Replicator;
use crate::tenancy::check_slug;

/// How often nodes heartbeat.
pub const HEARTBEAT: Duration = Duration::from_secs(2);
/// How long a node may serve after sending a heartbeat that was answered.
pub const LEASE: Duration = Duration::from_secs(10);
/// How long without a heartbeat before a node's churches go elsewhere.
/// Comfortably more than `LEASE`, for delays and clock-rate differences.
pub const DEAD_AFTER_MS: i64 = 15_000;

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
INSERT OR IGNORE INTO meta(key, value) VALUES ('version', 0);
CREATE TABLE IF NOT EXISTS nodes (
    id        TEXT PRIMARY KEY,
    addr      TEXT NOT NULL,
    last_seen INTEGER NOT NULL,          -- unix ms, this service's clock
    draining  INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS churches (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,  -- never reused: ids name files
    slug       TEXT UNIQUE,                        -- NULL once deleted
    name       TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN ('creating', 'active', 'deleted')),
    suspended  INTEGER NOT NULL DEFAULT 0,
    node       TEXT,
    epoch      INTEGER NOT NULL DEFAULT 1,
    moving_to  TEXT,
    created_at TEXT NOT NULL,
    version    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS churches_by_version ON churches(version);
-- When churches go for good (docs/gdpr-plan.md, B6, B7), in unix ms: a closing
-- church is deleted after `delete_after` (unless resumed); a deleted church's
-- copies in the replica storage are removed after `purge_after`.
CREATE TABLE IF NOT EXISTS lifecycle (
    church_id    INTEGER PRIMARY KEY,
    delete_after INTEGER,
    purge_after  INTEGER
);
";

const GRACE_MS: i64 = crate::tenancy::GRACE_DAYS * 86_400_000;

/// A church as nodes and routers see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChurchEntry {
    pub id: i64,
    /// `None` once deleted.
    pub slug: Option<String>,
    pub name: String,
    /// creating | active | deleted
    pub status: String,
    pub suspended: bool,
    pub node: Option<String>,
    pub epoch: u64,
    /// Being moved: its node is handing it over.
    pub moving: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeEntry {
    pub id: String,
    pub addr: String,
    pub alive: bool,
    pub draining: bool,
    pub churches: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MapUpdate {
    pub version: i64,
    /// Everything (not just changes since the version asked for).
    pub full: bool,
    pub churches: Vec<ChurchEntry>,
    pub nodes: Vec<NodeEntry>,
}

/// What went wrong, and roughly whose fault it is.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Bad(String),
    NotFound,
    Conflict(String),
    Internal(String),
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Internal(e.to_string())
    }
}

type Result<T> = std::result::Result<T, Error>;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub struct Control {
    conn: Mutex<Connection>,
}

const CHURCH_COLS: &str = "id, slug, name, status, suspended, node, epoch, moving_to IS NOT NULL";

fn row_to_entry(r: &rusqlite::Row) -> rusqlite::Result<ChurchEntry> {
    Ok(ChurchEntry {
        id: r.get(0)?,
        slug: r.get(1)?,
        name: r.get(2)?,
        status: r.get(3)?,
        suspended: r.get(4)?,
        node: r.get(5)?,
        epoch: r.get::<_, i64>(6)? as u64,
        moving: r.get(7)?,
    })
}

fn bump(tx: &Transaction) -> rusqlite::Result<i64> {
    tx.query_row("UPDATE meta SET value = value + 1 WHERE key = 'version' RETURNING value", [], |r| r.get(0))
}

impl Control {
    /// Opens `path` (restoring the newest copy first if it's missing).
    pub fn open(path: &Path, rep: Option<&Arc<Replicator>>) -> std::result::Result<Control, String> {
        if let Some(rep) = rep
            && !path.exists()
            && let Some(snap) = rep.restore("cluster", None, None, path)?
        {
            tracing::warn!("{} was missing; restored the copy from {} UTC", path.display(), snap.at);
        }
        let mut conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        if let Some(rep) = rep {
            rep.watch(&mut conn, "cluster", path, 0).map_err(|e| e.to_string())?;
        }
        // However long this service was down, give every node a full period
        // to check in before anything is moved: nodes couldn't heartbeat
        // while it was away, but kept serving reads.
        conn.execute("UPDATE nodes SET last_seen = MAX(last_seen, ?1)", [now_ms()]).map_err(|e| e.to_string())?;
        Ok(Control { conn: Mutex::new(conn) })
    }

    #[cfg(test)]
    pub fn in_memory() -> Control {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        Control { conn: Mutex::new(conn) }
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records that `node` is alive. Returns the map's version, so the node
    /// can make sure it has seen every assignment up to now before serving.
    pub fn heartbeat(&self, node: &str, addr: &str, now: i64) -> Result<serde_json::Value> {
        if node.is_empty() || node.len() > 100 || addr.is_empty() || addr.len() > 300 {
            return Err(Error::Bad("node id and address are required".into()));
        }
        let conn = self.conn();
        conn.execute(
            "INSERT INTO nodes(id, addr, last_seen) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET addr = excluded.addr, last_seen = excluded.last_seen",
            params![node, addr, now],
        )?;
        let version: i64 = conn.query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| r.get(0))?;
        Ok(serde_json::json!({ "version": version }))
    }

    fn nodes(conn: &Connection, now: i64) -> rusqlite::Result<Vec<NodeEntry>> {
        let mut stmt = conn.prepare(
            "SELECT n.id, n.addr, n.last_seen > ?1, n.draining,
                    (SELECT COUNT(*) FROM churches c WHERE c.node = n.id AND c.status != 'deleted')
             FROM nodes n ORDER BY n.id",
        )?;
        stmt.query_map([now - DEAD_AFTER_MS], |r| {
            Ok(NodeEntry { id: r.get(0)?, addr: r.get(1)?, alive: r.get(2)?, draining: r.get(3)?, churches: r.get(4)? })
        })?
        .collect()
    }

    /// The live, non-draining node with the fewest churches, other than `except`.
    fn least_loaded(conn: &Connection, now: i64, except: Option<&str>) -> rusqlite::Result<Option<String>> {
        Ok(Self::nodes(conn, now)?
            .into_iter()
            .filter(|n| n.alive && !n.draining && Some(n.id.as_str()) != except)
            .min_by_key(|n| (n.churches, n.id.clone()))
            .map(|n| n.id))
    }

    /// Changes since `since` (everything if 0, or if `since` is from the future,
    /// e.g. after this service was restored from an older copy).
    pub fn map(&self, since: i64, now: i64) -> Result<MapUpdate> {
        let conn = self.conn();
        let version: i64 = conn.query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| r.get(0))?;
        let full = since <= 0 || since > version;
        let churches = if full {
            let mut stmt = conn.prepare(&format!("SELECT {CHURCH_COLS} FROM churches WHERE status != 'deleted'"))?;
            stmt.query_map([], row_to_entry)?.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = conn.prepare(&format!("SELECT {CHURCH_COLS} FROM churches WHERE version > ?1"))?;
            stmt.query_map([since], row_to_entry)?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(MapUpdate { version, full, churches, nodes: Self::nodes(&conn, now)? })
    }

    pub fn get(&self, id: i64) -> Result<ChurchEntry> {
        self.conn()
            .query_row(&format!("SELECT {CHURCH_COLS} FROM churches WHERE id = ?1"), [id], row_to_entry)
            .optional()?
            .ok_or(Error::NotFound)
    }

    pub fn find(&self, slug: &str) -> Result<ChurchEntry> {
        self.conn()
            .query_row(&format!("SELECT {CHURCH_COLS} FROM churches WHERE slug = ?1"), [slug], row_to_entry)
            .optional()?
            .ok_or(Error::NotFound)
    }

    /// Lists a new church as `creating` on the least loaded node. Whoever
    /// creates it stores its first copy (epoch 1), then calls `activate`.
    pub fn create(&self, slug: &str, name: &str, now: i64) -> Result<ChurchEntry> {
        check_slug(slug).map_err(Error::Bad)?;
        let name = name.trim();
        if name.is_empty() || name.len() > 200 {
            return Err(Error::Bad("The church name is required".into()));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let node = Self::least_loaded(&tx, now, None)?.ok_or_else(|| Error::Conflict("No servers are available".into()))?;
        let version = bump(&tx)?;
        let created_at = crate::db::fmt_dt(chrono::Utc::now().naive_utc());
        let inserted = tx.execute(
            "INSERT INTO churches(slug, name, status, node, epoch, created_at, version) VALUES (?1, ?2, 'creating', ?3, 1, ?4, ?5)",
            params![slug, name, node, created_at, version],
        );
        match inserted {
            Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
                return Err(Error::Conflict(format!("The address {slug} is already taken")));
            }
            other => other?,
        };
        let id = tx.last_insert_rowid();
        tx.commit()?;
        drop(conn);
        self.get(id)
    }

    fn update(&self, id: i64, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<ChurchEntry> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let version = bump(&tx)?;
        let mut all: Vec<&dyn rusqlite::ToSql> = vec![&version, &id];
        all.extend_from_slice(args);
        if tx.execute(sql, all.as_slice())? == 0 {
            return Err(Error::NotFound);
        }
        tx.commit()?;
        drop(conn);
        self.get(id)
    }

    pub fn activate(&self, id: i64) -> Result<ChurchEntry> {
        self.update(id, "UPDATE churches SET status = 'active', version = ?1 WHERE id = ?2 AND status = 'creating'", &[])
    }

    /// Creating it failed: forget it.
    pub fn abandon(&self, id: i64) -> Result<()> {
        let n = self.conn().execute("DELETE FROM churches WHERE id = ?1 AND status = 'creating'", [id])?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    pub fn set_suspended(&self, id: i64, suspended: bool) -> Result<ChurchEntry> {
        let c = self.update(
            id,
            "UPDATE churches SET suspended = ?3, version = ?1 WHERE id = ?2 AND status = 'active'",
            &[&suspended],
        )?;
        if !suspended {
            // Resuming a closing church keeps it.
            self.conn().execute("UPDATE lifecycle SET delete_after = NULL WHERE church_id = ?1", [id])?;
        }
        Ok(c)
    }

    /// The church's admin closed it: suspended now, deleted after the grace
    /// period unless resumed. Returns when (unix ms).
    pub fn close(&self, id: i64, now: i64) -> Result<i64> {
        self.set_suspended(id, true)?;
        let when = now + GRACE_MS;
        self.conn().execute(
            "INSERT INTO lifecycle(church_id, delete_after) VALUES (?1, ?2)
             ON CONFLICT(church_id) DO UPDATE SET delete_after = ?2",
            params![id, when],
        )?;
        Ok(when)
    }

    /// Churches whose closing period is over (to delete now), and deleted
    /// churches whose copies are due to go.
    pub fn lifecycle_due(&self, now: i64) -> Result<(Vec<i64>, Vec<i64>)> {
        let conn = self.conn();
        let ids = |sql: &str| -> rusqlite::Result<Vec<i64>> { conn.prepare(sql)?.query_map([now], |r| r.get(0))?.collect() };
        Ok((
            ids("SELECT church_id FROM lifecycle WHERE delete_after <= ?1")?,
            ids("SELECT church_id FROM lifecycle WHERE purge_after <= ?1")?,
        ))
    }

    /// A deleted church's copies are gone.
    pub fn purged(&self, id: i64) -> Result<()> {
        self.conn().execute("DELETE FROM lifecycle WHERE church_id = ?1", [id])?;
        Ok(())
    }

    /// Deletes a church and schedules its copies' removal: after the grace
    /// period, or now (`closed`: the church itself asked to go).
    pub fn delete_at(&self, id: i64, now: i64, closed: bool) -> Result<ChurchEntry> {
        let c = self.delete(id)?;
        self.conn().execute(
            "INSERT INTO lifecycle(church_id, purge_after) VALUES (?1, ?2)
             ON CONFLICT(church_id) DO UPDATE SET purge_after = ?2, delete_after = NULL",
            params![id, if closed { now } else { now + GRACE_MS }],
        )?;
        Ok(c)
    }

    /// Its copies in the replica storage stay, for recovery.
    pub fn delete(&self, id: i64) -> Result<ChurchEntry> {
        self.update(
            id,
            "UPDATE churches SET status = 'deleted', slug = NULL, node = NULL, moving_to = NULL, version = ?1
             WHERE id = ?2 AND status != 'deleted'",
            &[],
        )
    }

    /// Starts moving a church to `to` (or the least loaded other node).
    pub fn start_move(&self, id: i64, to: Option<&str>, now: i64) -> Result<ChurchEntry> {
        let c = self.get(id)?;
        if c.status != "active" {
            return Err(Error::Conflict("Only active churches can be moved".into()));
        }
        let from = c.node.as_deref();
        let conn = self.conn();
        let target = match to {
            Some(t) => {
                let alive = Self::nodes(&conn, now)?.iter().any(|n| n.id == t && n.alive);
                if !alive {
                    return Err(Error::Bad(format!("{t} isn't a live server")));
                }
                t.to_string()
            }
            None => Self::least_loaded(&conn, now, from)?.ok_or_else(|| Error::Conflict("No other server is available".into()))?,
        };
        drop(conn);
        if from == Some(target.as_str()) {
            return Err(Error::Bad(format!("It's already on {target}")));
        }
        self.update(id, "UPDATE churches SET moving_to = ?3, version = ?1 WHERE id = ?2 AND status = 'active'", &[&target])
    }

    /// The node serving a church being moved has stopped serving it and stored
    /// its final copy: hand it to the new node, with the next epoch.
    pub fn released(&self, id: i64, node: &str, epoch: u64, now: i64) -> Result<ChurchEntry> {
        let c = self.get(id)?;
        if c.node.as_deref() != Some(node) || c.epoch != epoch || !c.moving {
            return Err(Error::Conflict("That church isn't being moved from this server (any more)".into()));
        }
        let conn = self.conn();
        let target: Option<String> = conn.query_row("SELECT moving_to FROM churches WHERE id = ?1", [id], |r| r.get(0))?;
        let alive = |n: &str| Self::nodes(&conn, now).map(|ns| ns.iter().any(|x| x.id == n && x.alive));
        let target = match target {
            Some(t) if alive(&t)? => t,
            // The destination went away meanwhile: somewhere else, or back.
            _ => Self::least_loaded(&conn, now, Some(node))?.unwrap_or_else(|| node.to_string()),
        };
        drop(conn);
        self.update(
            id,
            "UPDATE churches SET node = ?3, epoch = epoch + 1, moving_to = NULL, version = ?1 WHERE id = ?2",
            &[&target],
        )
    }

    /// Stop placing churches on `node`, and move its churches elsewhere.
    pub fn drain(&self, node: &str, now: i64) -> Result<usize> {
        let n = self.conn().execute("UPDATE nodes SET draining = 1 WHERE id = ?1", [node])?;
        if n == 0 {
            return Err(Error::NotFound);
        }
        let ids: Vec<i64> = {
            let conn = self.conn();
            let mut stmt = conn.prepare("SELECT id FROM churches WHERE node = ?1 AND status = 'active' AND moving_to IS NULL")?;
            stmt.query_map([node], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut moved = 0;
        for id in ids {
            match self.start_move(id, None, now) {
                Ok(_) => moved += 1,
                Err(Error::Conflict(_)) => break, // nowhere to put them
                Err(e) => return Err(e),
            }
        }
        Ok(moved)
    }

    pub fn undrain(&self, node: &str) -> Result<()> {
        let n = self.conn().execute("UPDATE nodes SET draining = 0 WHERE id = ?1", [node])?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Gives the churches of nodes silent for `DEAD_AFTER_MS` to live nodes,
    /// each with its next epoch. Returns how many moved.
    pub fn failover(&self, now: i64) -> Result<usize> {
        let mut conn = self.conn();
        let nodes = Self::nodes(&conn, now)?;
        let dead: Vec<&str> = nodes.iter().filter(|n| !n.alive && n.churches > 0).map(|n| n.id.as_str()).collect();
        let tx = conn.transaction()?;
        // Moves towards a dead node are called off; the current node keeps it.
        let mut changed = 0;
        for d in nodes.iter().filter(|n| !n.alive) {
            let ids: Vec<i64> = {
                let mut stmt = tx.prepare("SELECT id FROM churches WHERE moving_to = ?1")?;
                stmt.query_map([&d.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            for id in ids {
                let version = bump(&tx)?;
                changed += tx.execute("UPDATE churches SET moving_to = NULL, version = ?1 WHERE id = ?2", params![version, id])?;
            }
        }
        if dead.is_empty() {
            if changed > 0 {
                tx.commit()?;
            }
            return Ok(0);
        }
        let mut load: HashMap<String, i64> =
            nodes.iter().filter(|n| n.alive && !n.draining).map(|n| (n.id.clone(), n.churches)).collect();
        if load.is_empty() {
            // Draining nodes are better than none.
            load = nodes.iter().filter(|n| n.alive).map(|n| (n.id.clone(), n.churches)).collect();
        }
        if load.is_empty() {
            tracing::error!("No live servers to take over from {}", dead.join(", "));
            if changed > 0 {
                tx.commit()?;
            }
            return Ok(0);
        }
        let mut moved = 0;
        for d in &dead {
            let ids: Vec<i64> = {
                let mut stmt = tx.prepare("SELECT id FROM churches WHERE node = ?1 AND status != 'deleted'")?;
                stmt.query_map([d], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            for id in ids {
                let target = load.iter().min_by_key(|(n, c)| (**c, (*n).clone())).map(|(n, _)| n.clone()).expect("non-empty");
                *load.get_mut(&target).expect("present") += 1;
                let version = bump(&tx)?;
                tx.execute(
                    "UPDATE churches SET node = ?1, epoch = epoch + 1, moving_to = NULL, version = ?2 WHERE id = ?3",
                    params![target, version, id],
                )?;
                moved += 1;
            }
            tracing::warn!(node = d, "server stopped checking in; its churches have moved");
        }
        tx.commit()?;
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000_000;

    fn two_nodes() -> Control {
        let c = Control::in_memory();
        c.heartbeat("a", "http://a", T0).unwrap();
        c.heartbeat("b", "http://b", T0).unwrap();
        c
    }

    fn church(c: &Control, slug: &str) -> ChurchEntry {
        let e = c.create(slug, "Church", T0).unwrap();
        c.activate(e.id).unwrap()
    }

    #[test]
    fn closing_and_deleting_schedule_removal() {
        let c = two_nodes();
        let closing = church(&c, "closing");
        let deleted = church(&c, "deleted");
        let when = c.close(closing.id, T0).unwrap();
        assert!(c.get(closing.id).unwrap().suspended);
        assert_eq!(c.lifecycle_due(T0).unwrap(), (vec![], vec![]));
        assert_eq!(c.lifecycle_due(when).unwrap().0, vec![closing.id]);
        // Resuming keeps it.
        c.set_suspended(closing.id, false).unwrap();
        assert_eq!(c.lifecycle_due(when).unwrap().0, Vec::<i64>::new());
        // A deleted church's copies go after the grace period; a closed one's at once.
        c.delete_at(deleted.id, T0, false).unwrap();
        assert_eq!(c.lifecycle_due(T0).unwrap().1, Vec::<i64>::new());
        assert_eq!(c.lifecycle_due(T0 + GRACE_MS).unwrap().1, vec![deleted.id]);
        c.delete_at(closing.id, T0, true).unwrap();
        assert_eq!(c.lifecycle_due(T0).unwrap().1, vec![closing.id]);
        c.purged(closing.id).unwrap();
        assert_eq!(c.lifecycle_due(T0).unwrap().1, Vec::<i64>::new());
    }

    #[test]
    fn new_churches_spread_over_nodes() {
        let c = two_nodes();
        let nodes: Vec<String> = ["one", "two", "three", "four"].iter().map(|s| church(&c, s).node.unwrap()).collect();
        assert_eq!(nodes.iter().filter(|n| *n == "a").count(), 2);
        assert_eq!(c.create("one", "Again", T0).unwrap_err(), Error::Conflict("The address one is already taken".into()));
        assert!(matches!(c.create("x", "Bad", T0), Err(Error::Bad(_))));
    }

    #[test]
    fn the_map_sends_only_changes() {
        let c = two_nodes();
        let grace = church(&c, "grace");
        let m = c.map(0, T0).unwrap();
        assert!(m.full);
        assert_eq!(m.churches.len(), 1);
        let v = m.version;
        assert!(c.map(v, T0).unwrap().churches.is_empty());
        c.set_suspended(grace.id, true).unwrap();
        let m = c.map(v, T0).unwrap();
        assert!(!m.full && m.churches.len() == 1 && m.churches[0].suspended);
        // Deleting shows up as a change too, without the slug.
        let v = m.version;
        c.delete(grace.id).unwrap();
        let m = c.map(v, T0).unwrap();
        assert_eq!((m.churches[0].status.as_str(), m.churches[0].slug.as_deref()), ("deleted", None));
        assert!(c.map(0, T0).unwrap().churches.is_empty());
        // A version from the future (control restored from an older copy) gets everything.
        assert!(c.map(v + 100, T0).unwrap().full);
    }

    #[test]
    fn a_silent_node_loses_its_churches_after_the_dead_period() {
        let c = two_nodes();
        let ids: Vec<i64> = ["one", "two", "three", "four"].iter().map(|s| church(&c, s).id).collect();
        // b goes quiet; a keeps checking in.
        let t = T0 + DEAD_AFTER_MS - 1;
        c.heartbeat("a", "http://a", t).unwrap();
        assert_eq!(c.failover(t).unwrap(), 0, "not yet");
        let t = T0 + DEAD_AFTER_MS + 1;
        c.heartbeat("a", "http://a", t).unwrap();
        assert_eq!(c.failover(t).unwrap(), 2);
        let entries: Vec<ChurchEntry> = ids.iter().map(|&id| c.get(id).unwrap()).collect();
        assert!(entries.iter().all(|e| e.node.as_deref() == Some("a")));
        assert_eq!(entries.iter().filter(|e| e.epoch == 2).count(), 2, "the moved ones get the next epoch");
        let v = c.map(0, t).unwrap().version;
        assert_eq!(c.failover(t).unwrap(), 0, "only once");
        assert_eq!(c.map(0, t).unwrap().version, v, "and nothing changes when nothing moves");
        // b comes back with nothing, and gets new churches.
        c.heartbeat("b", "http://b", t).unwrap();
        assert_eq!(church(&c, "five").node.as_deref(), Some("b"));
    }

    #[test]
    fn nothing_moves_if_no_node_is_alive() {
        let c = two_nodes();
        let id = church(&c, "one").id;
        assert_eq!(c.failover(T0 + DEAD_AFTER_MS * 2).unwrap(), 0);
        assert_eq!(c.get(id).unwrap().epoch, 1);
    }

    #[test]
    fn moving_hands_over_with_the_next_epoch() {
        let c = two_nodes();
        let e = church(&c, "grace");
        let from = e.node.clone().unwrap();
        let to = if from == "a" { "b" } else { "a" };
        let m = c.start_move(e.id, None, T0).unwrap();
        assert!(m.moving && m.node.as_deref() == Some(from.as_str()), "still on the old node until released");
        assert!(matches!(c.released(e.id, to, 1, T0), Err(Error::Conflict(_))), "only the current node releases");
        assert!(matches!(c.released(e.id, &from, 0, T0), Err(Error::Conflict(_))), "for the current epoch");
        let done = c.released(e.id, &from, 1, T0).unwrap();
        assert_eq!((done.node.as_deref(), done.epoch, done.moving), (Some(to), 2, false));
        assert!(matches!(c.released(e.id, &from, 1, T0), Err(Error::Conflict(_))), "once");
    }

    #[test]
    fn a_move_to_a_node_that_dies_is_called_off() {
        let c = two_nodes();
        let e = church(&c, "grace");
        let from = e.node.clone().unwrap();
        c.start_move(e.id, None, T0).unwrap();
        let t = T0 + DEAD_AFTER_MS + 1;
        c.heartbeat(&from, "http://x", t).unwrap();
        c.failover(t).unwrap();
        let e = c.get(e.id).unwrap();
        assert_eq!((e.node.as_deref(), e.moving, e.epoch), (Some(from.as_str()), false, 1));
    }

    #[test]
    fn draining_moves_everything_off() {
        let c = two_nodes();
        for s in ["one", "two", "three", "four"] {
            church(&c, s);
        }
        assert_eq!(c.drain("a", T0).unwrap(), 2);
        let m = c.map(0, T0).unwrap();
        assert!(m.churches.iter().filter(|e| e.node.as_deref() == Some("a")).all(|e| e.moving));
        assert_eq!(church(&c, "five").node.as_deref(), Some("b"), "no new churches on a draining node");
    }

    #[test]
    fn restarting_gives_nodes_a_fresh_grace_period() {
        let dir = std::env::temp_dir().join(format!("roomlog-control-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cluster.db");
        {
            let c = Control::open(&path, None).unwrap();
            c.heartbeat("a", "http://a", now_ms() - 10 * DEAD_AFTER_MS).unwrap();
        }
        let c = Control::open(&path, None).unwrap();
        assert!(c.map(0, now_ms()).unwrap().nodes[0].alive);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
