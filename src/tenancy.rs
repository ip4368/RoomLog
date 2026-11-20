//! Which church a request is for, and that church's database.
//!
//! Every church has its own SQLite file; nothing in a church's database knows
//! about other churches. In single mode (self-hosting one church, the default)
//! there is exactly one. See docs/scaling-and-deployment.md.

use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use rusqlite::Connection;

use crate::api::{ApiError, AppState};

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
}

impl Store {
    /// The church a request is for, from its `Host` header.
    fn for_request(&self, _parts: &Parts) -> Result<Arc<ChurchDb>, ApiError> {
        match self {
            Store::Single(db) => Ok(db.clone()),
        }
    }

    /// Does the storage answer? For `/readyz`.
    pub fn ready(&self) -> rusqlite::Result<()> {
        match self {
            Store::Single(db) => db.conn().query_row("SELECT 1", [], |_| Ok(())),
        }
    }

    /// Before exiting: fold write-ahead logs back into the database files.
    pub fn checkpoint(&self) -> rusqlite::Result<()> {
        match self {
            Store::Single(db) => db.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)"),
        }
    }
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
