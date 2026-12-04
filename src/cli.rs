//! Configuration from the environment, and the admin commands
//! (`roomlog <command>`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rand::seq::SliceRandom;

use crate::auth::{self, Role};
use crate::replica::{Backend, Replicator};
use crate::tenancy::{ChurchDb, DEFAULT_MAX_OPEN, Multi};
use crate::{db, demo};

pub enum Mode {
    /// One church in one file (`DATABASE_PATH`): self-hosting, the default.
    Single { db_path: String },
    /// Many churches in `DATA_DIR`, told apart by subdomain of `BASE_DOMAIN`.
    Multi { data_dir: PathBuf, base_domain: String, max_open: usize, signup: bool },
}

const DEFAULT_DB: &str = "roomlog.db";
/// Database file used before the project was renamed from Quippy.
const LEGACY_DB: &str = "quippy.db";

/// Keep existing installs working: if only the pre-rename database exists,
/// carry on using it rather than silently starting with an empty one.
fn default_db_path() -> String {
    let exists = |p: &str| Path::new(p).exists();
    if !exists(DEFAULT_DB) && exists(LEGACY_DB) {
        eprintln!("Using legacy database {LEGACY_DB}; rename it to {DEFAULT_DB} or set DATABASE_PATH");
        return LEGACY_DB.into();
    }
    DEFAULT_DB.into()
}

pub fn mode_from_env() -> Result<Mode, String> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let Some(data_dir) = var("DATA_DIR") else {
        return Ok(Mode::Single { db_path: var("DATABASE_PATH").unwrap_or_else(default_db_path) });
    };
    if var("DATABASE_PATH").is_some() {
        return Err("Set DATABASE_PATH (one church) or DATA_DIR (many churches), not both".into());
    }
    let base_domain =
        var("BASE_DOMAIN").ok_or("DATA_DIR is set, so RoomLog hosts many churches: set BASE_DOMAIN too (e.g. roomlog.example.org)")?;
    let max_open = match var("MAX_OPEN_CHURCHES") {
        Some(v) => v.trim().parse().map_err(|_| format!("MAX_OPEN_CHURCHES must be a number, not {v:?}"))?,
        None => DEFAULT_MAX_OPEN,
    };
    let signup = match var("SIGNUP").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("closed") => false,
        Some("open") => true,
        Some(other) => return Err(format!("SIGNUP must be open or closed, not {other:?}")),
    };
    Ok(Mode::Multi { data_dir: data_dir.into(), base_domain, max_open, signup })
}

/// Each open church holds three files (database, write-ahead log, shared
/// memory). Many systems allow a process only 1024 open files by default, so
/// raise the soft limit as far as allowed (as Go's runtime does), and if it's
/// still too low, keep fewer churches open rather than fail under load.
pub fn fit_open_files(max_open: usize) -> usize {
    if max_open > crate::tenancy::ADVISED_MAX_OPEN {
        tracing::warn!(
            "MAX_OPEN_CHURCHES={max_open}: beyond {} open churches per process, opening more gets slow \
             (SQLite searches all open files on each open). Run several RoomLog processes instead.",
            crate::tenancy::ADVISED_MAX_OPEN
        );
    }
    const PER_CHURCH: u64 = 3;
    const SPARE: u64 = 256; // sockets, control.db, logs
    let Some(limit) = raise_open_file_limit() else { return max_open };
    let fits = usize::try_from(limit.saturating_sub(SPARE) / PER_CHURCH).unwrap_or(usize::MAX).max(1);
    if fits < max_open {
        tracing::warn!(
            "This process may only open {limit} files, enough for {fits} churches at once; using MAX_OPEN_CHURCHES={fits}. \
             Raise the limit (e.g. LimitNOFILE= in the systemd unit) to keep more open."
        );
        return fits;
    }
    max_open
}

/// Raises the soft open-file limit to the hard limit; returns the new soft limit.
#[cfg(unix)]
fn raise_open_file_limit() -> Option<u64> {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit/setrlimit only read and write the struct we pass.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
            return None;
        }
        if lim.rlim_cur < lim.rlim_max {
            let raised = libc::rlimit { rlim_cur: lim.rlim_max, rlim_max: lim.rlim_max };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) == 0 {
                lim = raised;
            }
        }
    }
    Some(u64::try_from(lim.rlim_cur).unwrap_or(u64::MAX))
}

#[cfg(not(unix))]
fn raise_open_file_limit() -> Option<u64> {
    None
}

pub fn open_multi(data_dir: &Path, base_domain: &str, max_open: usize, rep: Option<Arc<Replicator>>) -> Multi {
    Multi::open(data_dir, base_domain, max_open, rep).unwrap_or_else(|e| fail(e))
}

/// `REPLICA_URL` (file:///path or s3://bucket/prefix): copy every change there.
pub fn replicator_from_env() -> Result<Option<Arc<Replicator>>, String> {
    match std::env::var("REPLICA_URL").ok().filter(|v| !v.trim().is_empty()) {
        Some(url) => {
            let key = match std::env::var("REPLICA_KEY").ok().filter(|v| !v.trim().is_empty()) {
                Some(k) => Some(crate::replica::parse_replica_key(&k)?),
                None => None,
            };
            Ok(Some(Replicator::with_key(Backend::from_url(url.trim())?, key)))
        }
        None => Ok(None),
    }
}

/// Opens the single church's database, restoring the newest copy first if the
/// file is missing, and watches it for changes.
pub fn open_single(db_path: &str, rep: Option<&Arc<Replicator>>) -> Result<rusqlite::Connection, String> {
    if let Some(rep) = rep
        && !Path::new(db_path).exists()
        && let Some(snap) = rep.restore(SINGLE, None, None, Path::new(db_path))?
    {
        tracing::warn!("{db_path} was missing; restored the copy from {} UTC", snap.at);
    }
    let mut conn = db::open(db_path).map_err(|e| format!("Failed to open database {db_path}: {e}"))?;
    if let Some(rep) = rep {
        rep.watch(&mut conn, SINGLE, Path::new(db_path), 0).map_err(|e| e.to_string())?;
    }
    Ok(conn)
}

/// The single church's name in the replica storage.
pub const SINGLE: &str = "single";

const USAGE: &str = "\
Usage: roomlog [command]

With no command, runs the server.

  healthcheck                    Exit 0 if the server on BIND is up
  backup <new-file>              Copy the database (safe while running)
  seed-demo                      Load sample rooms, equipment and events into an empty database
  reset-password <username>      Set a staff member's password (read from stdin)
  check-database <file>          Check a database file is undamaged and usable by this
                                 RoomLog (e.g. before importing it); changes nothing
  person find <email, phone or name>
                                 Everything held about someone (a data request), as
                                 Settings → Data requests does
  person export <...>            A copy of it, as JSON
  person erase <...> --yes       Erase it (requests are depersonalised, accounts deleted,
                                 group contacts removed)

With REPLICA_URL set (continuous copies; also with --church):

  replicate-all                  Copy everything now (e.g. after turning replication on)
  snapshots                      List the stored copies
  restore <new-file> [--at <time>]
                                 Restore the newest copy (or the newest at or before a UTC
                                 time like \"2026-11-20 14:00\") to a new file
  restore-drill [--at <time>]    Prove the newest copy restores: fetch it to a scratch
                                 file, check it, upgrade it, and compare it with the live
                                 database (which isn't touched)

Hosting many churches (DATA_DIR and BASE_DOMAIN set): add --church <address> to
the commands above, and:

  church list
  church create <address> <name> [--demo] [--time-zone <zone>]
                                 New church with an `admin` account (password from stdin)
  church import <address> <file> <name>
                                 New church from a self-hosted RoomLog database
  church suspend <address>       Stop serving it (its data is kept)
  church resume <address>
  church delete <address> --yes  Remove it. A copy stays in DATA_DIR/trash, and its
                                 copies in REPLICA_URL, for 30 days; then all go
  church contacts                Each church's data-protection contact email and the
                                 version of the terms it accepted (e.g. to tell churches
                                 about a breach)
  migrate-all [--sample <n>] [--jobs <n>]
                                 Upgrade every church's database now, rather than on first use

Running a cluster (servers: roomlog control | node | router; these commands
need CONTROL_URL, CLUSTER_SECRET, and REPLICA_URL for create and import):

  cluster nodes                  Servers, whether they're alive, and their churches
  cluster list                   Churches and where they're served
  cluster create <address> <name> [--demo] [--time-zone <zone>]
  cluster import <address> <file> <name>
  cluster suspend|resume <address>
  cluster delete <address> --yes (its copies in REPLICA_URL go after 30 days)
  cluster move <address> [--to <node>]
  cluster drain <node>           Move every church off a server (e.g. before maintenance)
  cluster undrain <node>
  cluster contacts               As `church contacts`, from the newest copies in REPLICA_URL
";

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

fn usage_error(msg: &str) -> ! {
    eprintln!("{msg}\n\n{USAGE}");
    std::process::exit(2);
}

/// Removes `--name` from `args`; was it there?
fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != name);
    args.len() != before
}

/// Removes `--name <value>` from `args`.
fn take_opt(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    if i + 1 >= args.len() {
        usage_error(&format!("{name} needs a value"));
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Some(v)
}

fn read_password(prompt: &str) -> String {
    eprint!("{prompt}");
    let mut password = String::new();
    if std::io::stdin().read_line(&mut password).is_err() {
        std::process::exit(1);
    }
    password.trim_end_matches(['\r', '\n']).to_string()
}

/// `roomlog check-database <file>`. Needs no configuration and opens nothing
/// else, so it runs before the environment is read. `args` excludes the program name.
pub fn check_database(args: &[String]) -> ! {
    let [_, file] = args else { usage_error("Usage: roomlog check-database <file>") };
    let check = db::check_file(Path::new(file)).unwrap_or_else(|e| fail(e));
    let upgrade = if check.version < db::schema_version() {
        format!(", upgraded to v{} when this RoomLog opens it", db::schema_version())
    } else {
        String::new()
    };
    println!("{file} is a usable RoomLog database: schema v{}{upgrade}; {}", check.version, check.counts);
    std::process::exit(0);
}

/// Runs an admin command. `args` excludes the program name.
pub fn run(mode: &Mode, mut args: Vec<String>) {
    let church = take_opt(&mut args, "--church");
    let at = take_opt(&mut args, "--at");
    let cmd = args.first().cloned().unwrap_or_default();
    let rep = replicator_from_env().unwrap_or_else(|e| fail(e));
    match cmd.as_str() {
        "help" | "--help" | "-h" => print!("{USAGE}"),
        "backup" | "seed-demo" | "reset-password" | "person" => {
            let (db, label) = church_db(mode, church.as_deref(), rep.clone());
            church_command(&cmd, &args[1..], &db, &label);
        }
        "replicate-all" | "snapshots" | "restore" | "restore-drill" => {
            let rep = rep.clone().unwrap_or_else(|| fail(format!("`{cmd}` needs REPLICA_URL")));
            replica_command(mode, &cmd, &args[1..], church.as_deref(), at.as_deref(), &rep);
        }
        "cluster" => {
            if church.is_some() {
                usage_error("--church doesn't apply here");
            }
            cluster_admin(args.split_off(1), rep.clone());
        }
        "church" | "migrate-all" => {
            let Mode::Multi { data_dir, base_domain, max_open, .. } = mode else {
                fail(format!("`{cmd}` is for hosting many churches: set DATA_DIR and BASE_DOMAIN"));
            };
            if church.is_some() {
                usage_error("--church doesn't apply here");
            }
            let m = open_multi(data_dir, base_domain, *max_open, rep.clone());
            if cmd == "church" {
                church_admin(&m, args.split_off(1));
            } else {
                migrate_all(&m, args.split_off(1));
            }
        }
        other => usage_error(&format!("Unknown command {other:?}")),
    }
    // Whatever the command changed goes to the replicas before we exit.
    if let Some(rep) = rep
        && let Err(e) = rep.flush()
    {
        fail(format!("The change was made, but copying it to {} failed: {e}", rep.describe()));
    }
}

/// After restoring an older copy to `dest`: applies the erasure journal of the
/// live database at `live` (or, if there isn't one, of the newest copy), so
/// nothing people had erased comes back (docs/gdpr-plan.md, B5). Then runs the
/// retention clean-up on it, for details that have expired since.
pub fn reapply_erasures(dest: &Path, live: &Path, rep: &Replicator, name: &str) -> Result<usize, String> {
    let target = db::open(&dest.to_string_lossy()).map_err(|e| e.to_string())?;
    let newest = std::env::temp_dir().join(format!("roomlog-journal-{}.db", crate::api::random_token(12)));
    let source_path = if live.exists() {
        live.to_path_buf()
    } else {
        match rep.restore(name, None, None, &newest)? {
            Some(_) => newest.clone(),
            None => return Ok(0),
        }
    };
    let result = (|| {
        let source =
            rusqlite::Connection::open_with_flags(&source_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
        let has_journal: bool = source
            .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'erasures')", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if !has_journal {
            return Ok(0);
        }
        crate::privacy::apply_journal(&target, &source).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&newest);
    let n = result?;
    // An older copy may hold details that have since passed their retention period.
    let mut target = target;
    crate::maintenance::run(&mut target).map_err(|e| e.to_string())?;
    target.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e| e.to_string())?;
    Ok(n)
}

fn replica_command(mode: &Mode, cmd: &str, args: &[String], church: Option<&str>, at: Option<&str>, rep: &Arc<Replicator>) {
    // Which database: the single one, or a church by address.
    let (name, path) = match (mode, church) {
        (Mode::Single { db_path }, None) => (SINGLE.to_string(), PathBuf::from(db_path)),
        (Mode::Single { .. }, Some(_)) => fail("--church is for hosting many churches (DATA_DIR and BASE_DOMAIN)"),
        (Mode::Multi { data_dir, base_domain, max_open, .. }, None) if cmd == "replicate-all" => {
            let n = open_multi(data_dir, base_domain, *max_open, Some(rep.clone())).replicate_all().unwrap_or_else(|e| fail(e));
            println!("Copied {n} churches and the church list to {}", rep.describe());
            return;
        }
        (Mode::Multi { .. }, None) => usage_error("Which church? Add --church <address>"),
        (Mode::Multi { data_dir, base_domain, max_open, .. }, Some(slug)) => {
            let m = open_multi(data_dir, base_domain, *max_open, None);
            let row = m.find(slug).unwrap_or_else(|e| fail(e)).unwrap_or_else(|| fail(format!("No church called {slug}")));
            (crate::tenancy::replica_name(row.id), m.church_path(row.id))
        }
    };
    match cmd {
        "replicate-all" => {
            rep.mark(&name, &path, 0);
            rep.flush().unwrap_or_else(|e| fail(e));
            println!("Copied {} to {}", path.display(), rep.describe());
        }
        "snapshots" => {
            let snaps = rep.snapshots(&name).unwrap_or_else(|e| fail(e));
            for s in &snaps {
                println!("{} UTC  epoch {}  {}", s.at.format("%Y-%m-%d %H:%M:%S%.3f"), s.epoch, s.key);
            }
            eprintln!("{} {} in {}", snaps.len(), if snaps.len() == 1 { "copy" } else { "copies" }, rep.describe());
        }
        "restore" => {
            let Some(dest) = args.first() else { usage_error("Usage: roomlog restore <new-file> [--at <time>]") };
            if Path::new(dest).exists() {
                fail(format!("{dest} already exists; restore to a new file, then put it in place with RoomLog stopped"));
            }
            let at =
                at.map(|t| parse_at(t).unwrap_or_else(|| usage_error(&format!("--at {t:?}: use a UTC time like \"2026-11-20 14:00\""))));
            match rep.restore(&name, None, at, Path::new(dest)).unwrap_or_else(|e| fail(e)) {
                Some(s) => println!("Restored the copy from {} UTC to {dest}", s.at.format("%Y-%m-%d %H:%M:%S")),
                None => fail(format!("No copy of {name} in {}{}", rep.describe(), if at.is_some() { " from then" } else { "" })),
            }
            // An older copy mustn't bring back what people have since had erased.
            match reapply_erasures(Path::new(dest), &path, rep, &name) {
                Ok(0) => {}
                Ok(n) => println!("Erased {n} records again that were erased after that copy was made"),
                Err(e) => fail(format!("Restored, but re-applying later erasures failed ({e}); don't use {dest} until that works")),
            }
        }
        "restore-drill" => {
            let at =
                at.map(|t| parse_at(t).unwrap_or_else(|| usage_error(&format!("--at {t:?}: use a UTC time like \"2026-11-20 14:00\""))));
            let label = church.map_or_else(|| path.display().to_string(), str::to_string);
            match restore_drill(rep, &name, &path, at) {
                Ok(report) => println!("Restore drill passed for {label}\n{report}"),
                Err(e) => fail(format!("Restore drill FAILED for {label}: {e}")),
            }
        }
        _ => unreachable!(),
    }
}

/// Restores the newest copy of `name` (at or before `at`) into a scratch
/// directory, checks it, upgrades it to this version and compares it with the
/// live file at `live`, which is only read. Returns a report for people.
fn restore_drill(rep: &Replicator, name: &str, live: &Path, at: Option<chrono::NaiveDateTime>) -> Result<String, String> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let scratch = std::env::temp_dir().join(format!("roomlog-drill-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&scratch).map_err(|e| format!("Can't make a scratch directory: {e}"))?;
    let result = (|| {
        let restored = scratch.join("restored.db");
        let snap = rep
            .restore(name, None, at, &restored)?
            .ok_or_else(|| format!("no copy in {}{}", rep.describe(), if at.is_some() { " from then" } else { "" }))?;
        let check = db::check_file(&restored).map_err(|e| format!("copy {}: {e}", snap.key))?;
        let path = restored.to_string_lossy();
        let upgraded = db::open_with_backup(&path, |v| scratch.join(format!("pre-upgrade-v{v}.db")).to_string_lossy().into_owned())
            .map_err(|e| format!("copy {} doesn't open on this RoomLog: {e}", snap.key))?;
        drop(upgraded);
        let age = chrono::Utc::now().naive_utc() - snap.at;
        let mut report = format!(
            "  copy:  taken {} UTC ({} ago), epoch {}, schema v{}{}\n  copy:  {}",
            snap.at.format("%Y-%m-%d %H:%M:%S"),
            human_age(age),
            snap.epoch,
            check.version,
            if check.version < db::schema_version() { format!(" (upgrades to v{})", db::schema_version()) } else { String::new() },
            check.counts,
        );
        // The live file may be ahead by whatever was written since the copy.
        let live_counts = rusqlite::Connection::open_with_flags(live, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| db::row_counts(&c))
            .ok()
            .filter(|_| live.is_file());
        match live_counts {
            Some(now) if now == check.counts => report.push_str("\n  live:  the same"),
            Some(now) => report.push_str(&format!("\n  live:  {now} (changes since the copy are normal)")),
            None => report.push_str(&format!("\n  live:  {} can't be read, so not compared", live.display())),
        }
        Ok(report)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn human_age(d: chrono::Duration) -> String {
    let s = d.num_seconds().max(0);
    match s {
        0..120 => format!("{s} s"),
        120..7200 => format!("{} min", s / 60),
        7200..172_800 => format!("{} h", s / 3600),
        _ => format!("{} days", s / 86_400),
    }
}

/// `--at`: a UTC time. Given to the minute or second, it means the end of that
/// minute or second, so a time copied from `snapshots` (shown to the second)
/// includes that copy.
fn parse_at(t: &str) -> Option<chrono::NaiveDateTime> {
    let t = t.trim().trim_end_matches('Z').replacen('T', " ", 1);
    let parse = |f: &str| chrono::NaiveDateTime::parse_from_str(&t, f).ok();
    parse("%Y-%m-%d %H:%M:%S%.f")
        .filter(|_| t.contains('.'))
        .or_else(|| parse("%Y-%m-%d %H:%M:%S").map(|d| d + chrono::Duration::milliseconds(999)))
        .or_else(|| parse("%Y-%m-%d %H:%M").map(|d| d + chrono::Duration::milliseconds(59_999)))
}

#[cfg(test)]
#[test]
fn at_times_include_the_whole_unit() {
    let dt = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").unwrap();
    assert_eq!(parse_at("2026-11-20 14:25:22"), Some(dt("2026-11-20 14:25:22.999")));
    assert_eq!(parse_at("2026-11-20T14:25Z"), Some(dt("2026-11-20 14:25:59.999")));
    assert_eq!(parse_at("2026-11-20 14:25:22.047"), Some(dt("2026-11-20 14:25:22.047")));
    assert_eq!(parse_at("yesterday"), None);
}

#[cfg(test)]
#[test]
fn restore_drills_check_a_copy_without_touching_the_live_file() {
    let dir = std::env::temp_dir().join(format!("roomlog-drill-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rep = Replicator::new(Backend::Dir(dir.join("replicas")));
    let live = dir.join("live.db");
    let mut conn = db::open(live.to_str().unwrap()).unwrap();

    assert!(restore_drill(&rep, SINGLE, &live, None).unwrap_err().contains("no copy"));

    rep.watch(&mut conn, SINGLE, &live, 0).unwrap();
    conn.execute("INSERT INTO rooms(name) VALUES ('Main Hall')", []).unwrap();
    rep.flush().unwrap();
    let report = restore_drill(&rep, SINGLE, &live, None).unwrap();
    assert!(report.contains("1 rooms") && report.contains("live:  the same"), "{report}");

    // Written since the copy: still passes, and says how they differ.
    conn.execute("INSERT INTO rooms(name) VALUES ('Chapel')", []).unwrap();
    let report = restore_drill(&rep, SINGLE, &live, None).unwrap();
    assert!(report.contains("live:  2 rooms"), "{report}");

    // A damaged copy fails the drill.
    let snap = rep.snapshots(SINGLE).unwrap().pop().unwrap();
    std::fs::write(dir.join("replicas").join(&snap.key), b"garbage").unwrap();
    assert!(restore_drill(&rep, SINGLE, &live, None).is_err());

    // Nothing left behind, and the live file is untouched.
    let rooms: i64 = conn.query_row("SELECT COUNT(*) FROM rooms", [], |r| r.get(0)).unwrap();
    assert_eq!(rooms, 2);
    let leftovers = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with(&format!("roomlog-drill-{}-", std::process::id())));
    assert!(!leftovers);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The database a per-church command acts on.
fn church_db(mode: &Mode, church: Option<&str>, rep: Option<Arc<Replicator>>) -> (Arc<ChurchDb>, String) {
    match (mode, church) {
        (Mode::Single { db_path }, None) => {
            let conn = open_single(db_path, rep.as_ref()).unwrap_or_else(|e| fail(e));
            (Arc::new(ChurchDb::new("", conn)), db_path.clone())
        }
        (Mode::Single { .. }, Some(_)) => fail("--church is for hosting many churches (DATA_DIR and BASE_DOMAIN)"),
        (Mode::Multi { .. }, None) => usage_error("Which church? Add --church <address>"),
        (Mode::Multi { data_dir, base_domain, max_open, .. }, Some(slug)) => {
            let m = open_multi(data_dir, base_domain, *max_open, rep);
            let row = m.find(slug).unwrap_or_else(|e| fail(e)).unwrap_or_else(|| fail(format!("No church called {slug}")));
            let db = m.church(row.id).unwrap_or_else(|e| fail(e));
            (db, format!("{slug}.{base_domain}"))
        }
    }
}

fn church_command(cmd: &str, args: &[String], db: &ChurchDb, label: &str) {
    let conn = db.conn();
    match cmd {
        "backup" => {
            let Some(dest) = args.first() else { usage_error("Usage: roomlog backup <new-file>") };
            if Path::new(dest).exists() {
                fail(format!("{dest} already exists; choose a new file name"));
            }
            // A consistent, compacted copy, even while the server is writing.
            conn.execute("VACUUM INTO ?1", [dest]).unwrap_or_else(|e| fail(format!("Backup failed: {e}")));
            println!("Backed up {label} to {dest}");
        }
        "seed-demo" => match demo::seed(&conn) {
            Ok(true) => println!("Demo data loaded into {label}"),
            Ok(false) => println!("{label} already has rooms; demo data not loaded"),
            Err(e) => fail(format!("Failed to seed demo data: {e}")),
        },
        "reset-password" => {
            let Some(username) = args.first() else { usage_error("Usage: roomlog reset-password <username>") };
            let password = read_password(&format!("New password for {username}: "));
            match auth::reset_password(&conn, username, &password) {
                Ok(true) => {
                    crate::audit::record(
                        &conn,
                        &crate::audit::Actor::operator(),
                        "password reset",
                        &format!("username {username}"),
                        "account enabled, two-factor sign-in off",
                    );
                    println!("Password reset for {username}; the account is enabled and two-factor sign-in is off.");
                }
                Ok(false) => fail(format!("No account called {username}")),
                Err(e) => fail(e),
            }
        }
        "person" => person_command(&conn, args),
        _ => unreachable!(),
    }
}

/// `roomlog person find|export|erase <email, phone or name> [--yes]`: data
/// requests from the command line (docs/gdpr-plan.md, B4), the same as
/// Settings → Data requests. Logged in the church's activity log.
fn person_command(conn: &rusqlite::Connection, args: &[String]) {
    let mut args = args.to_vec();
    let yes = take_flag(&mut args, "--yes");
    let usage = "Usage: roomlog person find|export|erase <email, phone or name> [--yes] [--church <address>]";
    let (Some(sub), Some(q)) = (args.first(), args.get(1..).map(|a| a.join(" "))) else { usage_error(usage) };
    let found = crate::privacy::find_person(conn, &q).unwrap_or_else(|e| fail(e));
    let who = crate::audit::Actor::operator();
    match sub.as_str() {
        "find" => {
            for f in &found {
                let flags: Vec<&str> = [
                    (!f.status.is_empty()).then_some(f.status.as_str()),
                    f.paused.then_some("paused"),
                    (!f.held.is_empty()).then_some("held"),
                ]
                .into_iter()
                .flatten()
                .collect();
                println!("{}:{:<6} {}  [{}]  matched {}", f.kind, f.id, f.label, flags.join(", "), f.matched.join(", "));
            }
            eprintln!("{} records", found.len());
        }
        "export" => {
            let all: Vec<&crate::privacy::Found> = found.iter().collect();
            let records = crate::privacy::export_person(conn, &all).unwrap_or_else(|e| fail(e));
            crate::audit::record(conn, &who, "data request: copy made", "person", &format!("{} records", found.len()));
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "records": records })).unwrap_or_default());
        }
        "erase" => {
            if !yes {
                for f in &found {
                    println!("{}:{:<6} {}", f.kind, f.id, f.label);
                }
                fail(format!("This erases the {} records above. Add --yes if you're sure.", found.len()));
            }
            let mut done = 0;
            for f in &found {
                if let Some(why) = &f.erase_blocked {
                    eprintln!("Skipped {}:{}: {why}", f.kind, f.id);
                    continue;
                }
                match crate::privacy::erase_found(conn, f.kind, f.id).and_then(|()| auth::check_an_admin_remains(conn)) {
                    Ok(()) => done += 1,
                    Err(e) => eprintln!("Skipped {}:{}: {e}", f.kind, f.id),
                }
            }
            crate::audit::record(conn, &who, "data request: erased", "person", &format!("{done} records"));
            println!("Erased {done} records");
        }
        _ => usage_error(usage),
    }
}

fn church_admin(m: &Multi, mut args: Vec<String>) {
    let demo = take_flag(&mut args, "--demo");
    let yes = take_flag(&mut args, "--yes");
    let time_zone = take_opt(&mut args, "--time-zone");
    let sub = args.first().map(String::as_str).unwrap_or("");
    let slug = args.get(1).map(String::as_str);
    let need_slug = || slug.unwrap_or_else(|| usage_error(&format!("Usage: roomlog church {sub} <address>")));
    let url = |slug: &str| format!("https://{slug}.{}", m.base_domain());
    match sub {
        "list" => {
            let rows = m.list().unwrap_or_else(|e| fail(e));
            for r in &rows {
                println!("{:<24} {:<10} {}  {}", r.slug, r.status, &r.created_at[..10.min(r.created_at.len())], r.name);
            }
            eprintln!("{} {}", rows.len(), if rows.len() == 1 { "church" } else { "churches" });
        }
        "create" => {
            let slug = need_slug();
            let name = args[2..].join(" ");
            if name.trim().is_empty() {
                usage_error("Usage: roomlog church create <address> <name>");
            }
            if let Some(tz) = &time_zone {
                db::parse_time_zone(tz).unwrap_or_else(|e| fail(e));
            }
            // Check what we can before asking for a password.
            crate::tenancy::check_slug(slug).unwrap_or_else(|e| fail(e));
            if m.find(slug).unwrap_or_else(|e| fail(e)).is_some() {
                fail(format!("{slug}.{} is already taken", m.base_domain()));
            }
            let password = read_password("Password for the new church's `admin` account: ");
            let row = m
                .create(slug, &name, |conn| {
                    auth::create_user(conn, "admin", "Administrator", &password, &[Role::Admin]).map_err(|e| e.to_string())?;
                    if let Some(tz) = &time_zone {
                        db::set_setting(conn, "time_zone", tz.trim()).map_err(|e| e.to_string())?;
                    }
                    if demo {
                        demo::seed(conn).map_err(|e| e.to_string())?;
                    }
                    Ok(())
                })
                .unwrap_or_else(|e| fail(e));
            println!("Created {} at {}; log in at {}/admin/login as admin", row.name, url(&row.slug), url(&row.slug));
        }
        "import" => {
            let slug = need_slug();
            let (Some(file), name) = (args.get(2), args.get(3..).map(|a| a.join(" ")).unwrap_or_default()) else {
                usage_error("Usage: roomlog church import <address> <file> <name>");
            };
            if name.trim().is_empty() {
                usage_error("Usage: roomlog church import <address> <file> <name>");
            }
            let row = m.import(slug, &name, Path::new(file)).unwrap_or_else(|e| fail(e));
            println!("Imported {file} as {} at {}; staff log in with their existing accounts", row.name, url(&row.slug));
        }
        "suspend" | "resume" => {
            let slug = need_slug();
            m.set_status(slug, if sub == "suspend" { "suspended" } else { "active" }).unwrap_or_else(|e| fail(e));
            println!("{} {slug}", if sub == "suspend" { "Suspended" } else { "Resumed" });
        }
        "delete" => {
            let slug = need_slug();
            if !yes {
                fail(format!("This removes {slug} from the server. Add --yes if you're sure (a copy is kept in the trash)."));
            }
            let copy = m.delete(slug).unwrap_or_else(|e| fail(e));
            println!("Deleted {slug}; a copy is in {}", copy.display());
        }
        "contacts" => {
            let rows = m.list().unwrap_or_else(|e| fail(e));
            for r in &rows {
                let line = m.church(r.id).map_err(|e| e.to_string()).and_then(|db| contact_line(&db.conn()));
                println!("{:<24} {}", r.slug, line.unwrap_or_else(|e| format!("(can't read: {e})")));
            }
        }
        _ => usage_error("Usage: roomlog church list|create|import|suspend|resume|delete|contacts ..."),
    }
}

/// "<contact email>  terms <version>  <name>" for `church contacts`.
fn contact_line(conn: &rusqlite::Connection) -> Result<String, String> {
    let p = crate::privacy::policy(conn).map_err(|e| e.to_string())?;
    let terms = db::get_setting(conn, "terms_version").map_err(|e| e.to_string())?.unwrap_or_else(|| "-".into());
    let name = db::get_settings(conn).map_err(|e| e.to_string())?.church_name;
    let email = if p.contact_email.is_empty() { "(no contact email)".to_string() } else { p.contact_email };
    Ok(format!("{email:<36} terms {terms:<8} {name}"))
}

/// Hosting for others, data must stay where the terms say: S3 copies need an
/// explicit region (docs/gdpr-plan.md, A5). `S3_ENDPOINT` services name theirs too.
pub fn require_region_when_hosted() -> Result<(), String> {
    let s3 = std::env::var("REPLICA_URL").is_ok_and(|u| u.starts_with("s3://"));
    let region = std::env::var("S3_REGION").is_ok_and(|r| !r.trim().is_empty());
    if s3 && !region {
        return Err("Set S3_REGION when hosting many churches, to a UK or EU region (e.g. eu-west-2), so you know \
                    where church data is kept. For S3-compatible services, use the region they give (e.g. auto)."
            .into());
    }
    Ok(())
}

fn cluster_admin(mut args: Vec<String>, rep: Option<Arc<Replicator>>) {
    use crate::cluster::{ControlClient, node::create_church};
    let demo = take_flag(&mut args, "--demo");
    let yes = take_flag(&mut args, "--yes");
    let time_zone = take_opt(&mut args, "--time-zone");
    let to = take_opt(&mut args, "--to");
    let client = ControlClient::from_env().unwrap_or_else(|e| fail(e));
    let sub = args.first().map(String::as_str).unwrap_or("");
    let arg =
        |i: usize| args.get(i).map(String::as_str).unwrap_or_else(|| usage_error(&format!("roomlog cluster {sub}: missing argument")));
    let find = |slug: &str| client.find(slug).unwrap_or_else(|e| fail(e)).unwrap_or_else(|| fail(format!("No church called {slug}")));
    let need_rep = || rep.clone().unwrap_or_else(|| fail("Set REPLICA_URL: new churches start as a copy there"));
    let tmp = std::env::temp_dir().join("roomlog-cluster");
    match sub {
        "nodes" => {
            let map = client.map(0).unwrap_or_else(|e| fail(e));
            for n in &map.nodes {
                let state = match (n.alive, n.draining) {
                    (false, _) => "DOWN",
                    (true, true) => "draining",
                    (true, false) => "up",
                };
                println!("{:<20} {:<9} {:>6} churches  {}", n.id, state, n.churches, n.addr);
            }
        }
        "contacts" => {
            let rep = need_rep();
            let mut map = client.map(0).unwrap_or_else(|e| fail(e));
            map.churches.sort_by(|a, b| a.slug.cmp(&b.slug));
            std::fs::create_dir_all(&tmp).unwrap_or_else(|e| fail(e));
            for c in map.churches.iter().filter(|c| c.status == "active") {
                let path = tmp.join(format!("contacts-{}.db", c.id));
                let line = rep
                    .restore(&crate::tenancy::replica_name(c.id), None, None, &path)
                    .and_then(|s| s.ok_or_else(|| "no copy yet".to_string()))
                    .and_then(|_| rusqlite::Connection::open(&path).map_err(|e| e.to_string()))
                    .and_then(|conn| contact_line(&conn));
                let _ = std::fs::remove_file(&path);
                println!("{:<24} {}", c.slug.as_deref().unwrap_or("?"), line.unwrap_or_else(|e| format!("(can't read: {e})")));
            }
        }
        "list" => {
            let mut map = client.map(0).unwrap_or_else(|e| fail(e));
            map.churches.sort_by(|a, b| a.slug.cmp(&b.slug));
            for c in &map.churches {
                let flags =
                    [(c.status != "active").then_some(c.status.as_str()), c.suspended.then_some("suspended"), c.moving.then_some("moving")];
                let flags: Vec<&str> = flags.into_iter().flatten().collect();
                println!(
                    "{:<24} {:<16} epoch {:<4} {}  {}",
                    c.slug.as_deref().unwrap_or("?"),
                    c.node.as_deref().unwrap_or("-"),
                    c.epoch,
                    flags.join(","),
                    c.name
                );
            }
            eprintln!("{} churches", map.churches.len());
        }
        "create" => {
            let (slug, name) = (arg(1), args[2..].join(" "));
            if name.trim().is_empty() {
                usage_error("Usage: roomlog cluster create <address> <name>");
            }
            crate::tenancy::check_slug(slug).unwrap_or_else(|e| fail(e));
            if let Some(tz) = &time_zone {
                db::parse_time_zone(tz).unwrap_or_else(|e| fail(e));
            }
            let rep = need_rep();
            let password = read_password("Password for the new church's `admin` account: ");
            let c = create_church(&client, &rep, &tmp, slug, &name, |path| {
                let conn = db::open(path).map_err(|e| e.to_string())?;
                db::set_setting(&conn, "church_name", name.trim()).map_err(|e| e.to_string())?;
                if let Some(tz) = &time_zone {
                    db::set_setting(&conn, "time_zone", tz.trim()).map_err(|e| e.to_string())?;
                }
                auth::create_user(&conn, "admin", "Administrator", &password, &[Role::Admin]).map_err(|e| e.to_string())?;
                if demo {
                    demo::seed(&conn).map_err(|e| e.to_string())?;
                }
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e| e.to_string())
            })
            .unwrap_or_else(|e| fail(e));
            println!("Created {} on {}", c.slug.unwrap_or_default(), c.node.unwrap_or_default());
        }
        "import" => {
            let (slug, file, name) = (arg(1), arg(2), args.get(3..).map(|a| a.join(" ")).unwrap_or_default());
            if name.trim().is_empty() {
                usage_error("Usage: roomlog cluster import <address> <file> <name>");
            }
            db::check_file(Path::new(file)).unwrap_or_else(|e| fail(e));
            let rep = need_rep();
            let c = create_church(&client, &rep, &tmp, slug, &name, |path| {
                let src =
                    rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
                src.execute("VACUUM INTO ?1", [path]).map_err(|e| format!("Copying {file}: {e}"))?;
                let conn = db::open(path).map_err(|e| e.to_string())?;
                conn.execute("DELETE FROM sessions", []).map_err(|e| e.to_string())?;
                conn.execute("INSERT OR IGNORE INTO settings(key, value) VALUES ('church_name', ?1)", [name.trim()])
                    .map_err(|e| e.to_string())?;
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e| e.to_string())
            })
            .unwrap_or_else(|e| fail(e));
            println!("Imported {file} as {} on {}", c.slug.unwrap_or_default(), c.node.unwrap_or_default());
        }
        "suspend" | "resume" => {
            let c = find(arg(1));
            client.set_suspended(c.id, sub == "suspend").unwrap_or_else(|e| fail(e));
            println!("{} {}", if sub == "suspend" { "Suspended" } else { "Resumed" }, arg(1));
        }
        "delete" => {
            let c = find(arg(1));
            if !yes {
                fail(format!(
                    "This removes {} from the cluster. Add --yes if you're sure (its copies in the replica storage are kept).",
                    arg(1)
                ));
            }
            client.delete(c.id).unwrap_or_else(|e| fail(e));
            println!("Deleted {}", arg(1));
        }
        "move" => {
            let c = find(arg(1));
            let m = client.start_move(c.id, to.as_deref()).unwrap_or_else(|e| fail(e));
            println!("Moving {} off {}; it takes a few seconds", arg(1), m.node.unwrap_or_default());
        }
        "drain" => {
            let n = client.drain(arg(1)).unwrap_or_else(|e| fail(e));
            println!("Moving {n} churches off {}", arg(1));
        }
        "undrain" => {
            client.undrain(arg(1)).unwrap_or_else(|e| fail(e));
            println!("{} takes new churches again", arg(1));
        }
        _ => usage_error("Usage: roomlog cluster nodes|list|create|import|suspend|resume|delete|move|drain|undrain ..."),
    }
}

/// Opens (and so upgrades) every church's database. Safe while the server runs.
fn migrate_all(m: &Multi, mut args: Vec<String>) {
    let num = |args: &mut Vec<String>, name: &str| {
        take_opt(args, name).map(|v| v.parse::<usize>().unwrap_or_else(|_| usage_error(&format!("{name} needs a number"))))
    };
    let sample = num(&mut args, "--sample");
    let jobs = num(&mut args, "--jobs").unwrap_or(4).max(1);
    if !args.is_empty() {
        usage_error("Usage: roomlog migrate-all [--sample <n>] [--jobs <n>]");
    }
    let mut churches = m.list().unwrap_or_else(|e| fail(e));
    if let Some(n) = sample {
        churches.shuffle(&mut rand::thread_rng());
        churches.truncate(n);
    }
    let total = churches.len();
    let done = AtomicUsize::new(0);
    let failed = std::sync::Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                while let Some(c) = churches.get(next.fetch_add(1, Ordering::Relaxed)) {
                    // Opened here, then closed straight away (not kept in memory).
                    if let Err(e) = m.church(c.id).map(|_| m.forget(c.id)) {
                        failed.lock().unwrap().push(format!("{}: {e}", c.slug));
                    }
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n % 500 == 0 || n == total {
                        eprintln!("{n}/{total}");
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    for f in &failed {
        eprintln!("FAILED {f}");
    }
    println!(
        "{} of {total} churches are at schema version {}{}",
        total - failed.len(),
        db::schema_version(),
        if failed.is_empty() { String::new() } else { format!("; {} failed (above)", failed.len()) }
    );
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
