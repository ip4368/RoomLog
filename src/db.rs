//! SQLite schema and the queries that build an engine snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::engine::{self, Catalog, Holding, Id, Occurrence, Want, World};
use crate::recurrence::{Recurrence, Rule, Span};

pub const DT_FMT: &str = "%Y-%m-%dT%H:%M:%S";

const SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;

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
    // 6: people's control over their details (docs/gdpr-plan.md, src/privacy.rs). An organiser
    // can pause a request (staff then don't see their details) or have it depersonalised.
    // Unreleased: other schema changes from the GDPR plan join this entry until it ships.
    r#"
    ALTER TABLE bookings ADD COLUMN paused_at TEXT;
    ALTER TABLE bookings ADD COLUMN anonymised_at TEXT;
    ALTER TABLE loans ADD COLUMN paused_at TEXT;
    ALTER TABLE loans ADD COLUMN anonymised_at TEXT;
    -- An admin can keep a request's details past the retention period (e.g. a legal claim).
    ALTER TABLE bookings ADD COLUMN hold_reason TEXT NOT NULL DEFAULT '';
    ALTER TABLE loans ADD COLUMN hold_reason TEXT NOT NULL DEFAULT '';
    -- The group's contact knows the church keeps their details (Art. 14).
    ALTER TABLE groups ADD COLUMN contact_informed_at TEXT;
    -- Whether the public calendar shows a church event's name, or just "Booked".
    ALTER TABLE events ADD COLUMN public_title INTEGER NOT NULL DEFAULT 1;
    -- Sessions end after a week unused; staff see their devices.
    ALTER TABLE sessions ADD COLUMN created_at TEXT;
    ALTER TABLE sessions ADD COLUMN last_seen_at TEXT;
    ALTER TABLE sessions ADD COLUMN device TEXT NOT NULL DEFAULT '';
    -- Two-factor sign-in: a TOTP secret, and hashes of unused recovery codes.
    ALTER TABLE users ADD COLUMN totp_secret TEXT NOT NULL DEFAULT '';
    ALTER TABLE users ADD COLUMN totp_recovery TEXT NOT NULL DEFAULT '';
    ALTER TABLE users ADD COLUMN totp_last_step INTEGER NOT NULL DEFAULT 0;
    -- What accounts did, for security and accountability. `detail` never holds personal data.
    CREATE TABLE audit_log (
        id       INTEGER PRIMARY KEY,
        at       TEXT NOT NULL,
        user_id  INTEGER,
        username TEXT NOT NULL DEFAULT '',
        action   TEXT NOT NULL,
        target   TEXT NOT NULL DEFAULT '',
        detail   TEXT NOT NULL DEFAULT '',
        client   TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX idx_audit_at ON audit_log(at);
    -- Rows depersonalised or deleted at someone's request, re-applied after a restore.
    -- `what`: depersonalise-booking, delete-loan, delete-user, clear-group-contact, ...
    -- `fingerprint`: the row's created_at (or a group's name), since ids can be reused.
    CREATE TABLE erasures (
        id          INTEGER PRIMARY KEY,
        at          TEXT NOT NULL,
        what        TEXT NOT NULL,
        row_id      INTEGER NOT NULL,
        fingerprint TEXT NOT NULL DEFAULT ''
    );
    "#,
    // 7: sessions.token now holds a SHA-256 of the cookie's token (src/auth.rs, session_key),
    // so a copy of the database can't be used to log in. Old sessions held the token itself;
    // they're dropped, and everyone logs in again once.
    r#"
    DELETE FROM sessions;
    "#,
    // 8: WhatsApp providers (src/whatsapp.rs). A church chooses the unofficial
    // helper or the official WhatsApp Business Platform. `provider` records
    // which one handled each outbox row. The Business Platform only allows
    // free-form messages within 24 hours of the recipient's last message, so
    // `whatsapp_windows` remembers when each number last wrote to us.
    r#"
    ALTER TABLE whatsapp_outbox ADD COLUMN provider TEXT NOT NULL DEFAULT '';
    CREATE TABLE whatsapp_windows (
        phone          TEXT PRIMARY KEY,
        last_inbound_at TEXT NOT NULL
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
    // Other processes (the CLI next to a running server) may hold the lock
    // briefly; wait rather than fail.
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    // A database stamped 3+ by the other equipment-tree line (see
    // `repair_alt_tree`) claims to be up to date but has none of migration
    // 3's tables. It must be converted even on the fast path, or every
    // query that reads a needs line fails with "no such column: kind_id".
    let stranded = version >= 3 && kinds_shape_missing(&conn)?;
    if !stranded && usize::try_from(version).is_ok_and(|v| v == MIGRATIONS.len()) {
        // Up to date (the usual case): skip the schema script, which matters
        // when hosting many churches. WAL mode is persistent, but a copy made
        // with VACUUM INTO (a restore or an import) doesn't have it, and
        // replication relies on it (replica::Replicator::watch).
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        return Ok(conn);
    }
    backup_before_upgrade(&conn, path, backup_path, stranded)?;
    if stranded {
        repair_alt_tree(&mut conn)?;
        tracing::info!("Converted {path} from the other equipment-tree schema to equipment kinds");
    }
    conn.execute_batch(SCHEMA)?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub fn backup_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// Some upgrades can't be undone (migration 3 drops a column), so before an
/// existing database is migrated it is copied. If the copy fails, nothing is
/// migrated.
fn backup_before_upgrade(conn: &Connection, path: &str, backup_path: impl Fn(i64) -> String, force: bool) -> rusqlite::Result<()> {
    if path.is_empty() || path == ":memory:" {
        return Ok(());
    }
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let has_data: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table')", [], |r| r.get(0))?;
    if !has_data || (!force && usize::try_from(version).unwrap_or(0) >= MIGRATIONS.len()) {
        return Ok(());
    }
    let dest = backup_path(version);
    conn.execute("VACUUM INTO ?1", [&dest])?;
    tracing::info!("Upgrading {path} from schema version {version}; a copy of the old database is in {dest}");
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)", [table], |r| r.get(0))
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for row in rows {
        if row? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Stamped 3+ but without migration 3's shape: no kinds table, or lines
/// without `kind_id`. Such a file was upgraded by the other equipment-tree
/// line, whose migration 3 turned `equipment_types` itself into a tree.
fn kinds_shape_missing(conn: &Connection) -> rusqlite::Result<bool> {
    if !table_exists(conn, "equipment_types")? {
        return Ok(false);
    }
    Ok(!table_exists(conn, "equipment_kinds")?
        || !has_column(conn, "equipment_types", "kind_id")?
        || !has_column(conn, "booking_needs", "kind_id")?
        || !has_column(conn, "event_needs", "kind_id")?
        || !has_column(conn, "loan_items", "kind_id")?
        || !has_column(conn, "occurrence_overrides", "kind_id")?)
}

/// Converts a database from the other equipment-tree line to migration 3's
/// kinds shape. There, an `equipment_types` row with children was a group
/// people could ask for as a whole, and a leaf was a stocked model; lines
/// could name either. Groups become kinds (requestable, as they were),
/// leaves keep their ids as models under the nearest group above them, and
/// a line naming a group becomes a kind line. A group row that also has
/// stock or allocations of its own stays as a model under its own kind, so
/// asking for the kind still covers its units. Without a `parent_id` tree
/// the file is simply pre-kinds under a wrong stamp, and migration 3 as
/// written is applied instead. Anything already in the new shape (a kinds
/// table, or one line table already rebuilt) is left as it is. The caller
/// has taken the pre-upgrade copy; this runs in one transaction.
fn repair_alt_tree(conn: &mut Connection) -> rusqlite::Result<()> {
    if !has_column(conn, "equipment_types", "parent_id")? {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(MIGRATIONS[2])?;
        return tx.commit();
    }

    // (id, name, notes, parent) for every type row, in id order.
    let types: Vec<(Id, String, String, Option<Id>)> = {
        let mut stmt = conn.prepare("SELECT id, name, notes, parent_id FROM equipment_types ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let parent: HashMap<Id, Option<Id>> = types.iter().map(|(id, _, _, p)| (*id, *p)).collect();
    let groups: HashSet<Id> = types.iter().filter_map(|(_, _, _, p)| *p).collect();
    // Rows with units of their own, which must survive as models.
    let concrete: HashSet<Id> = {
        let mut stmt = conn.prepare(
            "SELECT type_id FROM stock UNION SELECT type_id FROM loan_allocations",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, Id>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    // Old needs lines, read before their tables are rebuilt. A table that
    // already has kind_id is in the new shape and is left alone.
    let old_lines = |table: &str, parent_col: &str, conn: &Connection| -> rusqlite::Result<Option<Vec<(Id, Id, i64)>>> {
        if has_column(conn, table, "kind_id")? {
            return Ok(None);
        }
        let mut stmt = conn.prepare(&format!("SELECT {parent_col}, type_id, quantity FROM {table}"))?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(Some(rows.collect::<Result<_, _>>()?))
    };
    let event_lines = old_lines("event_needs", "event_id", conn)?;
    let booking_lines = old_lines("booking_needs", "booking_id", conn)?;
    let loan_lines = old_lines("loan_items", "loan_id", conn)?;
    let overrides_done = has_column(conn, "occurrence_overrides", "kind_id")?;

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS equipment_kinds (
            id          INTEGER PRIMARY KEY,
            name        TEXT NOT NULL UNIQUE,
            parent_id   INTEGER REFERENCES equipment_kinds(id) ON DELETE RESTRICT,
            requestable INTEGER NOT NULL DEFAULT 1,
            sort_order  INTEGER NOT NULL DEFAULT 0,
            notes       TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_kinds_parent ON equipment_kinds(parent_id);",
    )?;

    // One kind per group row, reusing an existing kind of the same name.
    let mut kind_of: HashMap<Id, Id> = HashMap::new();
    for (sort, (id, name, notes, _)) in types.iter().filter(|(id, _, _, _)| groups.contains(id)).enumerate() {
        let existing: Option<Id> =
            tx.query_row("SELECT id FROM equipment_kinds WHERE name = ?1", [name], |r| r.get(0)).optional()?;
        let kind = match existing {
            Some(k) => k,
            None => {
                tx.execute(
                    "INSERT INTO equipment_kinds(name, requestable, sort_order, notes) VALUES (?1, 1, ?2, ?3)",
                    params![name, sort as i64, notes],
                )?;
                tx.last_insert_rowid()
            }
        };
        kind_of.insert(*id, kind);
    }
    // Kind parents follow the tree; a cycle (which the old UI refused, but a
    // hand-edited file might hold) is broken by leaving that kind at the top.
    for (id, _, _, p) in types.iter().filter(|(id, _, _, _)| groups.contains(id)) {
        let mut seen = HashSet::from([*id]);
        let mut cur = *p;
        let mut kind_parent = None;
        while let Some(c) = cur {
            if !seen.insert(c) {
                tracing::warn!("equipment tree has a cycle at type {c}; leaving its kind at the top level");
                kind_parent = None;
                break;
            }
            if let Some(k) = kind_of.get(&c) {
                kind_parent = Some(*k);
                break;
            }
            cur = parent.get(&c).copied().flatten();
        }
        tx.execute("UPDATE equipment_kinds SET parent_id = ?1 WHERE id = ?2", params![kind_parent, kind_of[id]])?;
    }

    if !has_column(&tx, "equipment_types", "kind_id")? {
        tx.execute_batch(
            "ALTER TABLE equipment_types ADD COLUMN kind_id INTEGER REFERENCES equipment_kinds(id) ON DELETE RESTRICT;
             CREATE INDEX IF NOT EXISTS idx_types_kind ON equipment_types(kind_id);",
        )?;
    }
    // Each surviving model's kind: its own kind if it was a stocked group,
    // else the nearest group above it.
    for (id, _, _, p) in &types {
        let kind = if groups.contains(id) && concrete.contains(id) {
            kind_of.get(id).copied()
        } else {
            let mut seen = HashSet::from([*id]);
            let mut cur = *p;
            let mut found = None;
            while let Some(c) = cur {
                if !seen.insert(c) {
                    break;
                }
                if let Some(k) = kind_of.get(&c) {
                    found = Some(*k);
                    break;
                }
                cur = parent.get(&c).copied().flatten();
            }
            found
        };
        tx.execute("UPDATE equipment_types SET kind_id = ?1 WHERE id = ?2", params![kind, id])?;
    }

    // Rebuild each old line table in the new shape, mapping a group type to
    // its kind and a leaf to itself. These are leaf tables (nothing
    // references them), so DROP + rename is safe, as in migration 3.
    let rebuild = |table: &str, parent_col: &str, parent_table: &str, lines: &[(Id, Id, i64)]| -> rusqlite::Result<()> {
        tx.execute_batch(&format!(
            "CREATE TABLE {table}_repair (
                id         INTEGER PRIMARY KEY,
                {parent_col} INTEGER NOT NULL REFERENCES {parent_table}(id) ON DELETE CASCADE,
                kind_id    INTEGER REFERENCES equipment_kinds(id) ON DELETE CASCADE,
                type_id    INTEGER REFERENCES equipment_types(id) ON DELETE CASCADE,
                quantity   INTEGER NOT NULL,
                CHECK ((kind_id IS NULL) <> (type_id IS NULL))
            );"
        ))?;
        for (parent_id, type_id, quantity) in lines {
            let (kind, model) = match kind_of.get(type_id) {
                Some(k) => (Some(*k), None),
                None => (None, Some(*type_id)),
            };
            tx.execute(
                &format!("INSERT INTO {table}_repair({parent_col}, kind_id, type_id, quantity) VALUES (?1, ?2, ?3, ?4)"),
                params![parent_id, kind, model, quantity],
            )?;
        }
        tx.execute_batch(&format!(
            "DROP TABLE {table};
             ALTER TABLE {table}_repair RENAME TO {table};
             CREATE UNIQUE INDEX ux_{table}_kind ON {table}({parent_col}, kind_id) WHERE kind_id IS NOT NULL;
             CREATE UNIQUE INDEX ux_{table}_model ON {table}({parent_col}, type_id) WHERE type_id IS NOT NULL;"
        ))?;
        Ok(())
    };
    if let Some(lines) = &event_lines {
        rebuild("event_needs", "event_id", "events", lines)?;
    }
    if let Some(lines) = &booking_lines {
        rebuild("booking_needs", "booking_id", "bookings", lines)?;
    }
    if let Some(lines) = &loan_lines {
        rebuild("loan_items", "loan_id", "loans", lines)?;
    }
    if !overrides_done {
        tx.execute("ALTER TABLE occurrence_overrides ADD COLUMN kind_id INTEGER REFERENCES equipment_kinds(id) ON DELETE CASCADE", [])?;
        for (type_id, kind) in &kind_of {
            tx.execute("UPDATE occurrence_overrides SET kind_id = ?1, type_id = NULL WHERE type_id = ?2", params![kind, type_id])?;
        }
    }

    // Group rows that held no stock of their own are kinds now, not models.
    tx.execute("UPDATE equipment_types SET parent_id = NULL", [])?;
    for id in groups.iter().filter(|id| !concrete.contains(id)) {
        tx.execute("DELETE FROM equipment_types WHERE id = ?1", [id])?;
    }
    tx.execute("DROP INDEX IF EXISTS idx_equipment_parent", [])?;
    tx.execute("ALTER TABLE equipment_types DROP COLUMN parent_id", [])?;
    if has_column(&tx, "equipment_types", "category")? {
        tx.execute("ALTER TABLE equipment_types DROP COLUMN category", [])?;
    }
    let problems: i64 = tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    if problems > 0 {
        tracing::error!("converting the equipment tree would break {problems} foreign keys; leaving the database unchanged");
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.commit()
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

#[derive(Clone, Debug, Serialize)]
pub struct Settings {
    pub church_name: String,
    pub buffer_hours: i64,
    /// IANA name, e.g. "Europe/London". Empty: the server's local time zone.
    pub time_zone: String,
    /// The hours utilisation percentages are counted against, "HH:MM"
    /// (the end may be "24:00"). See docs/utilisation-reports.md.
    pub report_day_start: String,
    pub report_day_end: String,
}

/// Parses report hours into minutes from midnight. The end may be "24:00".
pub fn parse_report_hours(start: &str, end: &str) -> Result<(u32, u32), String> {
    let mins = |s: &str, allow_24: bool| -> Option<u32> {
        let (h, m) = s.trim().split_once(':')?;
        let h: u32 = h.parse().ok()?;
        let m: u32 = m.parse().ok()?;
        if m > 59 || h > 24 || (h == 24 && (!allow_24 || m != 0)) {
            return None;
        }
        Some(h * 60 + m)
    };
    let s = mins(start, false).ok_or_else(|| format!("Report day start \"{start}\" isn't a time like 08:00"))?;
    let e = mins(end, true).ok_or_else(|| format!("Report day end \"{end}\" isn't a time like 22:00"))?;
    if e <= s {
        return Err("The report day must end after it starts".into());
    }
    Ok((s, e))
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
        report_day_start: get("report_day_start")?.unwrap_or_else(|| "08:00".into()),
        report_day_end: get("report_day_end")?.unwrap_or_else(|| "22:00".into()),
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
    pub needs: BTreeMap<Want, i64>,
    /// The public calendar shows its name; otherwise "Booked".
    pub public_title: bool,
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
                recurrence, interval_weeks, nth, until, notes, public_title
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
            needs: BTreeMap::new(),
            public_title: r.get(12)?,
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
/// Church events whose name the public calendar doesn't show.
pub fn private_events(conn: &Connection) -> rusqlite::Result<std::collections::HashSet<Id>> {
    let mut stmt = conn.prepare("SELECT id FROM events WHERE public_title = 0")?;
    let rows = stmt.query_map([], |r| r.get::<_, Id>(0))?;
    rows.collect()
}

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
