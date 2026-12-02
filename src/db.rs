//! SQLite schema and the queries that build an engine snapshot.

use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::engine::{self, Catalog, Holding, Id, Occurrence, Want, World};
use crate::recurrence::{Recurrence, Rule, Span};

pub const DT_FMT: &str = "%Y-%m-%dT%H:%M:%S";

const SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA secure_delete = ON;

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rooms (
    id    INTEGER PRIMARY KEY,
    name  TEXT NOT NULL UNIQUE,
    notes TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS equipment_types (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL UNIQUE,
    category TEXT NOT NULL DEFAULT '',
    notes    TEXT NOT NULL DEFAULT '',
    lendable INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS stock (
    room_id  INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    type_id  INTEGER NOT NULL REFERENCES equipment_types(id) ON DELETE CASCADE,
    quantity INTEGER NOT NULL CHECK (quantity >= 0),
    PRIMARY KEY (room_id, type_id)
);

CREATE TABLE IF NOT EXISTS groups (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL UNIQUE,
    contact_name  TEXT NOT NULL DEFAULT '',
    contact_phone TEXT NOT NULL DEFAULT '',
    contact_email TEXT NOT NULL DEFAULT '',
    notes         TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS events (
    id               INTEGER PRIMARY KEY,
    title            TEXT NOT NULL,
    room_id          INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    group_id         INTEGER REFERENCES groups(id) ON DELETE SET NULL,
    start_date       TEXT NOT NULL,
    start_time       TEXT NOT NULL,
    duration_minutes INTEGER NOT NULL CHECK (duration_minutes > 0),
    recurrence       TEXT NOT NULL CHECK (recurrence IN ('none','weekly','monthly')),
    interval_weeks   INTEGER NOT NULL DEFAULT 1,
    nth              INTEGER NOT NULL DEFAULT 1,
    until            TEXT,
    notes            TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS event_needs (
    event_id INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    type_id  INTEGER NOT NULL REFERENCES equipment_types(id) ON DELETE CASCADE,
    quantity INTEGER NOT NULL CHECK (quantity >= 0),
    PRIMARY KEY (event_id, type_id)
);

CREATE TABLE IF NOT EXISTS loans (
    id                   INTEGER PRIMARY KEY,
    token                TEXT NOT NULL UNIQUE,
    status               TEXT NOT NULL,
    organiser_name       TEXT NOT NULL,
    organisation         TEXT NOT NULL DEFAULT '',
    email                TEXT NOT NULL DEFAULT '',
    phone                TEXT NOT NULL DEFAULT '',
    event_name           TEXT NOT NULL DEFAULT '',
    event_location       TEXT NOT NULL DEFAULT '',
    pickup_at            TEXT NOT NULL,
    return_at            TEXT NOT NULL,
    notes                TEXT NOT NULL DEFAULT '',
    admin_notes          TEXT NOT NULL DEFAULT '',
    message_to_organiser TEXT NOT NULL DEFAULT '',
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS loan_items (
    loan_id  INTEGER NOT NULL REFERENCES loans(id) ON DELETE CASCADE,
    type_id  INTEGER NOT NULL REFERENCES equipment_types(id) ON DELETE CASCADE,
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (loan_id, type_id)
);

CREATE TABLE IF NOT EXISTS loan_allocations (
    loan_id  INTEGER NOT NULL REFERENCES loans(id) ON DELETE CASCADE,
    room_id  INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    type_id  INTEGER NOT NULL REFERENCES equipment_types(id) ON DELETE CASCADE,
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (loan_id, room_id, type_id)
);

-- Per-occurrence adjustments: a group agreed to manage with less on one date
-- (type_id set), or the occurrence is cancelled entirely (type_id NULL).
CREATE TABLE IF NOT EXISTS occurrence_overrides (
    id               INTEGER PRIMARY KEY,
    event_id         INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    occurrence_start TEXT NOT NULL,
    type_id          INTEGER REFERENCES equipment_types(id) ON DELETE CASCADE,
    quantity         INTEGER NOT NULL DEFAULT 0,
    note             TEXT NOT NULL DEFAULT '',
    loan_id          INTEGER REFERENCES loans(id) ON DELETE SET NULL,
    created_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_overrides_event ON occurrence_overrides(event_id, occurrence_start);

"#;

/// Schema changes after the original release, applied in order and tracked
/// with `PRAGMA user_version`. Append only; never edit a released entry.
const MIGRATIONS: &[&str] = &[
    // 1: individual staff accounts with roles replace the shared password.
    r#"
    DROP TABLE IF EXISTS sessions;
    CREATE TABLE users (
        id            INTEGER PRIMARY KEY,
        username      TEXT NOT NULL UNIQUE COLLATE NOCASE,
        display_name  TEXT NOT NULL,
        email         TEXT NOT NULL DEFAULT '',
        password_hash TEXT NOT NULL,
        roles         TEXT NOT NULL,
        active        INTEGER NOT NULL DEFAULT 1,
        created_at    TEXT NOT NULL
    );
    CREATE TABLE sessions (
        token      TEXT PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at TEXT NOT NULL
    );
    ALTER TABLE loans ADD COLUMN decided_by TEXT NOT NULL DEFAULT '';
    "#,
    // 2: room booking. An approved booking is materialised as an `events` row
    // (bookings.event_id), so it occupies the room and protects its equipment
    // exactly like any other church event.
    r#"
    ALTER TABLE rooms ADD COLUMN bookable INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE rooms ADD COLUMN capacity INTEGER;
    ALTER TABLE rooms ADD COLUMN public_notes TEXT NOT NULL DEFAULT '';
    CREATE TABLE bookings (
        id                   INTEGER PRIMARY KEY,
        token                TEXT NOT NULL UNIQUE,
        status               TEXT NOT NULL,
        room_id              INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
        title                TEXT NOT NULL,
        organiser_name       TEXT NOT NULL,
        organisation         TEXT NOT NULL DEFAULT '',
        email                TEXT NOT NULL DEFAULT '',
        phone                TEXT NOT NULL DEFAULT '',
        attendees            INTEGER,
        start_date           TEXT NOT NULL,
        start_time           TEXT NOT NULL,
        duration_minutes     INTEGER NOT NULL CHECK (duration_minutes > 0),
        recurrence           TEXT NOT NULL CHECK (recurrence IN ('none','weekly','monthly')),
        interval_weeks       INTEGER NOT NULL DEFAULT 1,
        nth                  INTEGER NOT NULL DEFAULT 1,
        until                TEXT,
        av_support           INTEGER NOT NULL DEFAULT 0,
        public_title         INTEGER NOT NULL DEFAULT 0,
        notes                TEXT NOT NULL DEFAULT '',
        admin_notes          TEXT NOT NULL DEFAULT '',
        message_to_organiser TEXT NOT NULL DEFAULT '',
        event_id             INTEGER REFERENCES events(id) ON DELETE SET NULL,
        decided_by           TEXT NOT NULL DEFAULT '',
        decided_at           TEXT,
        created_at           TEXT NOT NULL,
        updated_at           TEXT NOT NULL
    );
    CREATE INDEX idx_bookings_room_status ON bookings(room_id, status);
    CREATE INDEX idx_bookings_event ON bookings(event_id);
    CREATE TABLE booking_needs (
        booking_id INTEGER NOT NULL REFERENCES bookings(id) ON DELETE CASCADE,
        type_id    INTEGER NOT NULL REFERENCES equipment_types(id) ON DELETE CASCADE,
        quantity   INTEGER NOT NULL CHECK (quantity > 0),
        PRIMARY KEY (booking_id, type_id)
    );
    "#,
    // 3: equipment kinds (see docs/equipment-kinds.md). Kinds form a tree;
    // models (equipment_types) hang under a kind. Request lines and needs
    // name either "any of a kind" or "exactly this model". Existing
    // categories become top-level, not-requestable kinds and existing lines
    // become exact-model lines, so nothing behaves differently until the AV
    // team builds out the tree. equipment_types is altered, never rebuilt:
    // dropping it would cascade-delete stock, needs and allocations.
    r#"
    CREATE TABLE equipment_kinds (
        id          INTEGER PRIMARY KEY,
        name        TEXT NOT NULL UNIQUE,
        parent_id   INTEGER REFERENCES equipment_kinds(id) ON DELETE RESTRICT,
        requestable INTEGER NOT NULL DEFAULT 1,
        sort_order  INTEGER NOT NULL DEFAULT 0,
        notes       TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX idx_kinds_parent ON equipment_kinds(parent_id);
    INSERT INTO equipment_kinds(name, requestable)
        SELECT DISTINCT TRIM(category), 0 FROM equipment_types WHERE TRIM(category) <> '';
    ALTER TABLE equipment_types ADD COLUMN kind_id INTEGER REFERENCES equipment_kinds(id) ON DELETE RESTRICT;
    UPDATE equipment_types SET kind_id = (SELECT k.id FROM equipment_kinds k WHERE k.name = TRIM(equipment_types.category));
    ALTER TABLE equipment_types DROP COLUMN category;
    CREATE INDEX idx_types_kind ON equipment_types(kind_id);

    CREATE TABLE event_needs_v3 (
        id       INTEGER PRIMARY KEY,
        event_id INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
        kind_id  INTEGER REFERENCES equipment_kinds(id) ON DELETE CASCADE,
        type_id  INTEGER REFERENCES equipment_types(id) ON DELETE CASCADE,
        quantity INTEGER NOT NULL CHECK (quantity >= 0),
        CHECK ((kind_id IS NULL) <> (type_id IS NULL))
    );
    INSERT INTO event_needs_v3(event_id, type_id, quantity) SELECT event_id, type_id, quantity FROM event_needs;
    DROP TABLE event_needs;
    ALTER TABLE event_needs_v3 RENAME TO event_needs;
    CREATE UNIQUE INDEX ux_event_needs_kind ON event_needs(event_id, kind_id) WHERE kind_id IS NOT NULL;
    CREATE UNIQUE INDEX ux_event_needs_model ON event_needs(event_id, type_id) WHERE type_id IS NOT NULL;

    CREATE TABLE booking_needs_v3 (
        id         INTEGER PRIMARY KEY,
        booking_id INTEGER NOT NULL REFERENCES bookings(id) ON DELETE CASCADE,
        kind_id    INTEGER REFERENCES equipment_kinds(id) ON DELETE CASCADE,
        type_id    INTEGER REFERENCES equipment_types(id) ON DELETE CASCADE,
        quantity   INTEGER NOT NULL CHECK (quantity > 0),
        CHECK ((kind_id IS NULL) <> (type_id IS NULL))
    );
    INSERT INTO booking_needs_v3(booking_id, type_id, quantity) SELECT booking_id, type_id, quantity FROM booking_needs;
    DROP TABLE booking_needs;
    ALTER TABLE booking_needs_v3 RENAME TO booking_needs;
    CREATE UNIQUE INDEX ux_booking_needs_kind ON booking_needs(booking_id, kind_id) WHERE kind_id IS NOT NULL;
    CREATE UNIQUE INDEX ux_booking_needs_model ON booking_needs(booking_id, type_id) WHERE type_id IS NOT NULL;

    CREATE TABLE loan_items_v3 (
        id       INTEGER PRIMARY KEY,
        loan_id  INTEGER NOT NULL REFERENCES loans(id) ON DELETE CASCADE,
        kind_id  INTEGER REFERENCES equipment_kinds(id) ON DELETE CASCADE,
        type_id  INTEGER REFERENCES equipment_types(id) ON DELETE CASCADE,
        quantity INTEGER NOT NULL CHECK (quantity > 0),
        CHECK ((kind_id IS NULL) <> (type_id IS NULL))
    );
    INSERT INTO loan_items_v3(loan_id, type_id, quantity) SELECT loan_id, type_id, quantity FROM loan_items;
    DROP TABLE loan_items;
    ALTER TABLE loan_items_v3 RENAME TO loan_items;
    CREATE UNIQUE INDEX ux_loan_items_kind ON loan_items(loan_id, kind_id) WHERE kind_id IS NOT NULL;
    CREATE UNIQUE INDEX ux_loan_items_model ON loan_items(loan_id, type_id) WHERE type_id IS NOT NULL;

    ALTER TABLE occurrence_overrides ADD COLUMN kind_id INTEGER REFERENCES equipment_kinds(id) ON DELETE CASCADE;
    "#,
    // 4: WhatsApp notifications (see src/whatsapp.rs). Staff can add a number
    // and opt in; organisers can ask for updates. Messages wait in an outbox
    // until the WhatsApp helper has sent them; a sent poll stays there so the
    // votes on it can be matched up (by message_id).
    r#"
    ALTER TABLE users ADD COLUMN phone TEXT NOT NULL DEFAULT '';
    ALTER TABLE users ADD COLUMN whatsapp INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE bookings ADD COLUMN whatsapp_updates INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE loans ADD COLUMN whatsapp_updates INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE whatsapp_outbox (
        id              INTEGER PRIMARY KEY,
        to_phone        TEXT NOT NULL,
        body            TEXT NOT NULL,
        options         TEXT,
        purpose         TEXT NOT NULL DEFAULT '',
        target_id       INTEGER,
        user_id         INTEGER REFERENCES users(id) ON DELETE SET NULL,
        group_id        INTEGER REFERENCES groups(id) ON DELETE SET NULL,
        payload         TEXT NOT NULL DEFAULT '',
        status          TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','sent','failed')),
        attempts        INTEGER NOT NULL DEFAULT 0,
        next_attempt_at TEXT NOT NULL,
        last_error      TEXT NOT NULL DEFAULT '',
        message_id      TEXT,
        chat            TEXT,
        answer          TEXT NOT NULL DEFAULT '',
        created_at      TEXT NOT NULL,
        sent_at         TEXT,
        answered_at     TEXT
    );
    CREATE INDEX idx_whatsapp_outbox_due ON whatsapp_outbox(status, next_attempt_at);
    CREATE UNIQUE INDEX ux_whatsapp_outbox_message ON whatsapp_outbox(message_id) WHERE message_id IS NOT NULL;
    "#,
    // 5: which version of a request a WhatsApp poll was about ("<token>|<updated_at>"), so a
    // vote can't decide a request that changed since, or a new one that reused its id.
    r#"
    ALTER TABLE whatsapp_outbox ADD COLUMN target_version TEXT NOT NULL DEFAULT '';
    "#,
    // 6: privacy/GDPR (see docs/privacy/). Private-by-choice church events,
    // public equipment notes split from staff notes, consent provenance,
    // restriction/erasure flags, an audit log, and rights-request tracking.
    // Existing sessions end here: session tokens are hashed at rest from now
    // on (src/auth.rs), so old plaintext rows could never match again.
    r#"
    ALTER TABLE events ADD COLUMN is_private INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE equipment_types ADD COLUMN public_notes TEXT NOT NULL DEFAULT '';
    ALTER TABLE equipment_kinds ADD COLUMN public_notes TEXT NOT NULL DEFAULT '';
    -- Kind notes were labelled "Notes for people asking", i.e. already meant
    -- for public pages: keep showing them. Model notes had no such promise,
    -- so they become staff-only until staff publish a public description.
    UPDATE equipment_kinds SET public_notes = notes;
    ALTER TABLE groups ADD COLUMN whatsapp_ok INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE groups ADD COLUMN consent_at TEXT;
    ALTER TABLE groups ADD COLUMN source TEXT NOT NULL DEFAULT '';
    ALTER TABLE loans ADD COLUMN restricted INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE loans ADD COLUMN erased_at TEXT;
    ALTER TABLE loans ADD COLUMN consent_at TEXT;
    ALTER TABLE loans ADD COLUMN notice_version TEXT NOT NULL DEFAULT '';
    ALTER TABLE bookings ADD COLUMN restricted INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE bookings ADD COLUMN erased_at TEXT;
    ALTER TABLE bookings ADD COLUMN consent_at TEXT;
    ALTER TABLE bookings ADD COLUMN notice_version TEXT NOT NULL DEFAULT '';
    ALTER TABLE sessions ADD COLUMN created_at TEXT NOT NULL DEFAULT '';
    ALTER TABLE sessions ADD COLUMN last_seen_at TEXT NOT NULL DEFAULT '';
    DELETE FROM sessions;
    CREATE TABLE audit_log (
        id            INTEGER PRIMARY KEY,
        at            TEXT NOT NULL,
        actor_user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
        actor_label   TEXT NOT NULL DEFAULT '',
        action        TEXT NOT NULL,
        object_type   TEXT NOT NULL DEFAULT '',
        object_id     INTEGER,
        detail        TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX idx_audit_log_at ON audit_log(at);
    CREATE INDEX idx_audit_log_actor ON audit_log(actor_user_id, at);
    CREATE TABLE rights_requests (
        id            INTEGER PRIMARY KEY,
        kind          TEXT NOT NULL,
        subject_label TEXT NOT NULL DEFAULT '',
        status        TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','done','refused')),
        received_at   TEXT NOT NULL,
        due_at        TEXT NOT NULL,
        completed_at  TEXT,
        handled_by    TEXT NOT NULL DEFAULT '',
        notes         TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX idx_rights_requests_status ON rights_requests(status, due_at);
    "#,
    // 7: two-factor auth (TOTP) and step-up confirmation. `totp_secret` is
    // set while enrolment is pending and kept once enabled; recovery codes
    // are stored hashed. Session rows learn when they last stepped up.
    r#"
    ALTER TABLE users ADD COLUMN totp_secret TEXT;
    ALTER TABLE users ADD COLUMN totp_enabled INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN step_up_at TEXT NOT NULL DEFAULT '';
    CREATE TABLE recovery_codes (
        id        INTEGER PRIMARY KEY,
        user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        code_hash TEXT NOT NULL UNIQUE,
        used_at   TEXT
    );
    CREATE INDEX idx_recovery_codes_user ON recovery_codes(user_id);
    CREATE TABLE mfa_challenges (
        token_hash TEXT PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    "#,
];

/// Turns a `(kind_id, type_id)` pair read from a line table into a [`Want`].
pub fn want_from_db(kind_id: Option<Id>, type_id: Option<Id>) -> Option<Want> {
    match (kind_id, type_id) {
        (Some(k), None) => Some(Want::Kind(k)),
        (None, Some(t)) => Some(Want::Model(t)),
        _ => None,
    }
}

/// Reads the request lines of one parent row from a line table
/// (`loan_items`, `booking_needs` or `event_needs`).
pub fn load_lines(conn: &Connection, table: &str, parent_col: &str, parent: Id) -> rusqlite::Result<Vec<engine::Line>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT kind_id, type_id, quantity FROM {table} WHERE {parent_col} = ?1 ORDER BY kind_id IS NULL, kind_id, type_id"
    ))?;
    let rows = stmt.query_map([parent], |r| Ok((r.get::<_, Option<Id>>(0)?, r.get::<_, Option<Id>>(1)?, r.get::<_, i64>(2)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (k, t, quantity) = row?;
        if let Some(want) = want_from_db(k, t) {
            out.push(engine::Line { want, quantity });
        }
    }
    Ok(out)
}

/// Replaces the request lines of one parent row.
pub fn save_lines(conn: &Connection, table: &str, parent_col: &str, parent: Id, lines: &[(Want, i64)]) -> rusqlite::Result<()> {
    conn.execute(&format!("DELETE FROM {table} WHERE {parent_col} = ?1"), [parent])?;
    let sql = format!("INSERT INTO {table}({parent_col}, kind_id, type_id, quantity) VALUES (?1, ?2, ?3, ?4)");
    for (w, q) in lines {
        conn.execute(&sql, params![parent, w.kind_id(), w.type_id(), q])?;
    }
    Ok(())
}

/// The shape of the equipment tree, for the engine.
pub fn load_catalog(conn: &Connection) -> rusqlite::Result<Catalog> {
    let mut cat = Catalog::default();
    let mut stmt = conn.prepare("SELECT id, parent_id FROM equipment_kinds")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, Option<Id>>(1)?)))? {
        let (id, parent) = row?;
        cat.kind_parent.insert(id, parent);
    }
    let mut stmt = conn.prepare("SELECT id, kind_id, lendable FROM equipment_types")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, Option<Id>>(1)?, r.get::<_, bool>(2)?)))? {
        let (id, kind, lendable) = row?;
        cat.model_kind.insert(id, kind);
        if lendable {
            cat.lendable.insert(id);
        }
    }
    Ok(cat)
}

/// Opens (creating if needed) and upgrades a church database. Before an
/// upgrade, a copy is saved next to it as `<path>.v<version>-backup-<time>`.
pub fn open(path: &str) -> rusqlite::Result<Connection> {
    open_with_backup(path, |version| format!("{path}.v{version}-backup-{}", backup_stamp()))
}

/// `open`, with the pre-upgrade copy saved where `backup_path(version)` says.
pub fn open_with_backup(path: &str, backup_path: impl Fn(i64) -> String) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    restrict_db_files(path);
    // Other processes (the CLI next to a running server) may hold the lock
    // briefly; wait rather than fail.
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if usize::try_from(version).is_ok_and(|v| v == MIGRATIONS.len()) {
        // Up to date (the usual case): skip the schema script, which matters
        // when hosting many churches. WAL mode is persistent, but a copy made
        // with VACUUM INTO (a restore or an import) doesn't have it, and
        // replication relies on it (replica::Replicator::watch).
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA secure_delete = ON;")?;
        return Ok(conn);
    }
    backup_before_upgrade(&conn, path, backup_path)?;
    conn.execute_batch(SCHEMA)?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub fn backup_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// Database files are whole churches in plaintext: keep them owner-only
/// regardless of umask (see docs/privacy/at-rest-decision.md). Best effort —
/// a failed chmod is logged, never fatal.
pub fn restrict_file(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!("restricting {} to owner-only failed: {e}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Owner-only directory (data dirs, replica roots). Best effort, as above.
pub fn restrict_dir(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!("restricting {} to owner-only failed: {e}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Restricts a database file and its WAL siblings when they exist.
pub fn restrict_db_files(path: &str) {
    if path.is_empty() || path == ":memory:" {
        return;
    }
    for suffix in ["", "-wal", "-shm"] {
        let p = std::path::PathBuf::from(format!("{path}{suffix}"));
        if p.exists() {
            restrict_file(&p);
        }
    }
}

/// Some upgrades can't be undone (migration 3 drops a column), so before an
/// existing database is migrated it is copied. If the copy fails, nothing is
/// migrated.
fn backup_before_upgrade(conn: &Connection, path: &str, backup_path: impl Fn(i64) -> String) -> rusqlite::Result<()> {
    if path.is_empty() || path == ":memory:" {
        return Ok(());
    }
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let has_data: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table')", [], |r| r.get(0))?;
    if !has_data || usize::try_from(version).unwrap_or(0) >= MIGRATIONS.len() {
        return Ok(());
    }
    let dest = backup_path(version);
    conn.execute("VACUUM INTO ?1", [&dest])?;
    restrict_file(std::path::Path::new(&dest));
    tracing::info!("Upgrading {path} from schema version {version}; a copy of the old database is in {dest}");
    Ok(())
}

/// The schema version this build upgrades databases to.
pub fn schema_version() -> usize {
    MIGRATIONS.len()
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    migrate_to(conn, MIGRATIONS.len())
}

/// What [`check_file`] found.
#[derive(Debug)]
pub struct FileCheck {
    pub version: usize,
    pub counts: RowCounts,
}

/// Rows in the main tables (those that exist at the file's version).
#[derive(Debug, PartialEq, Eq)]
pub struct RowCounts(pub Vec<(&'static str, i64)>);

impl std::fmt::Display for RowCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.0.iter().map(|(t, n)| format!("{n} {t}")).collect();
        f.write_str(&parts.join(", "))
    }
}

/// Tables every version has had; a file without them isn't RoomLog's.
const CORE_TABLES: [&str; 4] = ["settings", "rooms", "events", "loans"];
const COUNTED_TABLES: [&str; 5] = ["rooms", "events", "bookings", "loans", "users"];

pub fn row_counts(conn: &Connection) -> rusqlite::Result<RowCounts> {
    let mut counts = Vec::new();
    for table in COUNTED_TABLES {
        let exists: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)", [table], |r| r.get(0))?;
        if exists {
            counts.push((table, conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?));
        }
    }
    Ok(RowCounts(counts))
}

/// Checks that `path` is a RoomLog database this build can use: undamaged (a
/// full integrity check), not from a newer RoomLog, and with the tables every
/// version has had. Read-only, so it's safe on a live database.
pub fn check_file(path: &std::path::Path) -> Result<FileCheck, String> {
    let shown = path.display();
    if !path.is_file() {
        return Err(format!("{shown} doesn't exist"));
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("Can't open {shown}: {e}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
    // The first read is where a file that isn't SQLite at all shows up.
    let problems: Vec<String> = conn
        .prepare("PRAGMA integrity_check(10)")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .map_err(|e| format!("{shown} isn't a RoomLog database: {e}"))?;
    if problems != ["ok"] {
        return Err(format!("{shown} is damaged: {}", problems.join("; ")));
    }
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    let version = usize::try_from(version).map_err(|_| format!("{shown} has an invalid schema version {version}"))?;
    if version > schema_version() {
        return Err(format!(
            "{shown} is from a newer RoomLog (schema v{version}; this one understands up to v{}); upgrade RoomLog first",
            schema_version()
        ));
    }
    for table in CORE_TABLES {
        let exists: bool = conn
            .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)", [table], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if !exists {
            return Err(format!("{shown} isn't a RoomLog database (no {table} table)"));
        }
    }
    let counts = row_counts(&conn).map_err(|e| e.to_string())?;
    Ok(FileCheck { version, counts })
}

/// Opens a database as an older release would have left it (tests only).
#[cfg(test)]
pub fn open_at_version(path: &str, version: usize) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.execute_batch(SCHEMA)?;
    migrate_to(&mut conn, version)?;
    Ok(conn)
}

fn migrate_to(conn: &mut Connection, target: usize) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in (1..).zip(MIGRATIONS.iter().take(target)).skip(usize::try_from(version).unwrap_or(0)) {
        // Take the write lock first, then re-check: another process may have
        // applied this step since the version was read.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? >= i64::from(i) {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i64::from(i))?;
        tx.commit()?;
    }
    Ok(())
}

pub fn fmt_dt(dt: NaiveDateTime) -> String {
    dt.format(DT_FMT).to_string()
}

/// Accepts `YYYY-MM-DDTHH:MM[:SS]` (as produced by `<input type=datetime-local>`).
pub fn parse_dt(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim().replace(' ', "T");
    NaiveDateTime::parse_from_str(&s, DT_FMT)
        .or_else(|_| NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M"))
        .or_else(|_| NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f"))
        .ok()
}

// ---------------------------------------------------------------- settings

/// Version of the privacy-notice wording shipped in the app. Stored with
/// each new public request's opt-ins so consent can be demonstrated later.
pub const NOTICE_VERSION: &str = "2026-12-01";

#[derive(Clone, Debug, Serialize)]
pub struct Settings {
    pub church_name: String,
    pub buffer_hours: i64,
    /// IANA name, e.g. "Europe/London". Empty: the server's local time zone.
    pub time_zone: String,
    /// Where people send privacy questions/rights requests. Empty = unset
    /// (notices then say "contact the church office").
    pub privacy_contact: String,
    /// Establishment country for the Article 3 record, e.g. "GB". Free text;
    /// empty = not yet recorded (see docs/privacy/ropa.md).
    pub establishment_country: String,
    /// Months after a loan/booking ends before the retention job anonymises
    /// the organiser's details. 0 disables automatic anonymisation.
    pub retention_months: i64,
}

pub fn get_setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()
}

pub fn get_settings(conn: &Connection) -> rusqlite::Result<Settings> {
    let get = |k: &str| get_setting(conn, k);
    Ok(Settings {
        church_name: get("church_name")?.unwrap_or_else(|| "Our Church".into()),
        buffer_hours: get("buffer_hours")?.and_then(|v| v.parse().ok()).unwrap_or(12),
        time_zone: get("time_zone")?.unwrap_or_default(),
        privacy_contact: get("privacy_contact")?.unwrap_or_default(),
        establishment_country: get("establishment_country")?.unwrap_or_default(),
        retention_months: get("retention_months")?.and_then(|v| v.parse().ok()).unwrap_or(24),
    })
}

/// Parses a time zone setting; empty means the server's local zone.
pub fn parse_time_zone(s: &str) -> Result<Option<chrono_tz::Tz>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<chrono_tz::Tz>().map(Some).map_err(|_| format!("Unknown time zone \"{s}\""))
}

/// The current wall-clock time in the church's time zone. Never fails: if the
/// setting can't be read, the server's local time is the best there is.
pub fn local_now(conn: &Connection) -> NaiveDateTime {
    let zone = match get_setting(conn, "time_zone") {
        Ok(v) => parse_time_zone(v.as_deref().unwrap_or("")).unwrap_or(None),
        Err(e) => {
            tracing::error!("reading the time zone setting: {e}");
            None
        }
    };
    match zone {
        Some(tz) => chrono::Utc::now().with_timezone(&tz).naive_local(),
        None => chrono::Local::now().naive_local(),
    }
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

// ------------------------------------------------------------------ events

#[derive(Clone, Debug)]
pub struct EventRow {
    pub id: Id,
    pub title: String,
    pub room_id: Id,
    pub group_id: Option<Id>,
    pub rule: Rule,
    pub notes: String,
    /// Hide the title on public pages (shown as "Booked"): for youth,
    /// prayer, counselling and similar sensitive activities.
    pub is_private: bool,
    pub needs: BTreeMap<Want, i64>,
}

pub fn recurrence_from_db(kind: &str, interval: i64, nth: i64) -> Recurrence {
    match kind {
        "weekly" => Recurrence::Weekly { interval: interval.clamp(1, 52) as u32 },
        "monthly" => Recurrence::Monthly { nth: nth as i32 },
        _ => Recurrence::None,
    }
}

pub fn load_events(conn: &Connection) -> rusqlite::Result<Vec<EventRow>> {
    let mut needs: HashMap<Id, BTreeMap<Want, i64>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT event_id, kind_id, type_id, quantity FROM event_needs")?;
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, Id>(0)?, r.get::<_, Option<Id>>(1)?, r.get::<_, Option<Id>>(2)?, r.get::<_, i64>(3)?))
    })? {
        let (e, k, t, q) = row?;
        if let Some(w) = want_from_db(k, t) {
            needs.entry(e).or_default().insert(w, q);
        }
    }
    let mut stmt = conn.prepare(
        "SELECT id, title, room_id, group_id, start_date, start_time, duration_minutes,
                recurrence, interval_weeks, nth, until, notes, is_private
         FROM events ORDER BY title",
    )?;
    let rows = stmt.query_map([], |r| {
        let start_date: String = r.get(4)?;
        let start_time: String = r.get(5)?;
        let until: Option<String> = r.get(10)?;
        let kind: String = r.get(7)?;
        Ok(EventRow {
            id: r.get(0)?,
            title: r.get(1)?,
            room_id: r.get(2)?,
            group_id: r.get(3)?,
            rule: Rule {
                start_date: NaiveDate::parse_from_str(&start_date, "%Y-%m-%d").unwrap_or_default(),
                start_time: NaiveTime::parse_from_str(&start_time, "%H:%M").unwrap_or_default(),
                duration_minutes: r.get(6)?,
                recurrence: recurrence_from_db(&kind, r.get(8)?, r.get(9)?),
                until: until.and_then(|u| NaiveDate::parse_from_str(&u, "%Y-%m-%d").ok()),
            },
            notes: r.get(11)?,
            is_private: r.get(12)?,
            needs: BTreeMap::new(),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        let mut e = row?;
        e.needs = needs.remove(&e.id).unwrap_or_default();
        out.push(e);
    }
    Ok(out)
}

#[derive(Clone, Debug, Serialize)]
pub struct OverrideRow {
    pub id: Id,
    pub event_id: Id,
    pub occurrence_start: NaiveDateTime,
    /// Set when a group agreed to manage with less "any of this kind".
    pub kind_id: Option<Id>,
    /// Set when a group agreed to manage with less of this exact model.
    pub type_id: Option<Id>,
    pub quantity: i64,
    pub note: String,
    pub loan_id: Option<Id>,
}

pub fn load_overrides(conn: &Connection) -> rusqlite::Result<Vec<OverrideRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, event_id, occurrence_start, type_id, quantity, note, loan_id, kind_id FROM occurrence_overrides",
    )?;
    let rows = stmt.query_map([], |r| {
        let s: String = r.get(2)?;
        Ok(OverrideRow {
            id: r.get(0)?,
            event_id: r.get(1)?,
            occurrence_start: parse_dt(&s).unwrap_or_default(),
            type_id: r.get(3)?,
            quantity: r.get(4)?,
            note: r.get(5)?,
            loan_id: r.get(6)?,
            kind_id: r.get(7)?,
        })
    })?;
    rows.collect()
}

impl OverrideRow {
    /// The need this override changes; `None` means the occurrence is cancelled.
    pub fn want(&self) -> Option<Want> {
        want_from_db(self.kind_id, self.type_id)
    }
}

/// A concrete occurrence with display info and overrides applied.
#[derive(Clone, Debug, Serialize)]
pub struct OccurrenceView {
    pub event_id: Id,
    pub title: String,
    pub room_id: Id,
    pub group_id: Option<Id>,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub cancelled: bool,
    /// Hide the title on public pages (see `EventRow::is_private`).
    pub is_private: bool,
    /// Effective needs after overrides.
    #[serde(serialize_with = "engine::ser_lines")]
    pub needs: BTreeMap<Want, i64>,
    /// Usual needs from the event definition.
    #[serde(serialize_with = "engine::ser_lines")]
    pub usual_needs: BTreeMap<Want, i64>,
    pub overrides: Vec<OverrideRow>,
}

pub fn expand_occurrences(conn: &Connection, window: &Span) -> rusqlite::Result<Vec<OccurrenceView>> {
    let events = load_events(conn)?;
    let mut overrides: HashMap<(Id, NaiveDateTime), Vec<OverrideRow>> = HashMap::new();
    for o in load_overrides(conn)? {
        overrides.entry((o.event_id, o.occurrence_start)).or_default().push(o);
    }
    let mut out = Vec::new();
    for e in &events {
        for span in e.rule.occurrences_in(window) {
            let ovs = overrides.remove(&(e.id, span.start)).unwrap_or_default();
            let mut needs = e.needs.clone();
            let mut cancelled = false;
            for o in &ovs {
                match o.want() {
                    None => cancelled = true,
                    Some(w) => {
                        needs.insert(w, o.quantity);
                    }
                }
            }
            out.push(OccurrenceView {
                event_id: e.id,
                title: e.title.clone(),
                room_id: e.room_id,
                group_id: e.group_id,
                start: span.start,
                end: span.end,
                cancelled,
                is_private: e.is_private,
                needs,
                usual_needs: e.needs.clone(),
                overrides: ovs,
            });
        }
    }
    out.sort_by(|a, b| a.start.cmp(&b.start).then(a.title.cmp(&b.title)));
    Ok(out)
}

/// Non-cancelled occurrences in `room_id` overlapping `window`, optionally
/// ignoring one event (e.g. the booking's own).
pub fn room_occupancy(
    conn: &Connection,
    room_id: Id,
    window: &Span,
    exclude_event: Option<Id>,
) -> rusqlite::Result<Vec<OccurrenceView>> {
    Ok(expand_occurrences(conn, window)?
        .into_iter()
        .filter(|o| o.room_id == room_id && !o.cancelled && Some(o.event_id) != exclude_event)
        .collect())
}

/// event_id -> (booking_id, show the booking's title publicly) for events
/// that came from an approved room booking.
pub fn booked_events(conn: &Connection) -> rusqlite::Result<HashMap<Id, (Id, bool)>> {
    let mut stmt = conn.prepare("SELECT event_id, id, public_title FROM bookings WHERE event_id IS NOT NULL")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, (r.get::<_, Id>(1)?, r.get::<_, bool>(2)?))))?;
    rows.collect()
}

pub fn recurrence_to_db(r: Recurrence) -> (&'static str, i64, i64) {
    match r {
        Recurrence::None => ("none", 1, 1),
        Recurrence::Weekly { interval } => ("weekly", i64::from(interval), 1),
        Recurrence::Monthly { nth } => ("monthly", 1, i64::from(nth)),
    }
}

// ------------------------------------------------------------------- loans

pub const COMMITTED: [&str; 2] = ["approved", "collected"];

/// The period a loan's gear is unavailable at church.
pub fn loan_occupancy(pickup: NaiveDateTime, ret: NaiveDateTime, status: &str, buffer_hours: i64, now: NaiveDateTime) -> Span {
    // Overdue gear is still out: extend until it actually comes back.
    let effective_return = if status == "collected" { ret.max(now) } else { ret };
    Span::new(pickup, effective_return + Duration::hours(buffer_hours.max(0)))
}

/// Build an engine snapshot covering `window`.
pub fn load_world(
    conn: &Connection,
    window: &Span,
    exclude_loan: Option<Id>,
    buffer_hours: i64,
    now: NaiveDateTime,
) -> rusqlite::Result<World> {
    let mut world = World { catalog: load_catalog(conn)?, ..World::default() };
    let mut stmt = conn.prepare("SELECT room_id, type_id, quantity FROM stock WHERE quantity > 0")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, Id>(0)?, r.get::<_, Id>(1)?, r.get::<_, i64>(2)?)))? {
        let (room, ty, q) = row?;
        world.stock.insert((room, ty), q);
    }

    for o in expand_occurrences(conn, window)? {
        if o.cancelled {
            continue;
        }
        world.occurrences.push(Occurrence {
            event_id: o.event_id,
            group_id: o.group_id,
            room_id: o.room_id,
            span: Span::new(o.start, o.end),
            needs: o.needs,
        });
    }

    let mut stmt = conn.prepare(
        "SELECT l.id, l.pickup_at, l.return_at, l.status, a.room_id, a.type_id, a.quantity
         FROM loans l JOIN loan_allocations a ON a.loan_id = l.id
         WHERE l.status IN ('approved', 'collected')",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Id>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Id>(4)?,
            r.get::<_, Id>(5)?,
            r.get::<_, i64>(6)?,
        ))
    })?;
    for row in rows {
        let (loan_id, p, rt, status, room_id, type_id, qty) = row?;
        if Some(loan_id) == exclude_loan {
            continue;
        }
        let (Some(p), Some(rt)) = (parse_dt(&p), parse_dt(&rt)) else { continue };
        let span = loan_occupancy(p, rt, &status, buffer_hours, now);
        if span.overlaps(window) {
            world.holdings.push(Holding { loan_id, span, room_id, type_id, qty });
        }
    }
    Ok(world)
}
