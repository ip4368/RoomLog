//! Load test for multi-church mode: many churches, public traffic.
//!
//! ```sh
//! cargo build --release && cargo run --release --example loadtest -- \
//!     --churches 100000 --active 100000 --max-open 1000 --seconds 30 --concurrency 128
//! ```
//!
//! Creates `--churches` churches in `--data` (a template church with the demo
//! data, cloned; kept between runs, so later runs start at once), starts
//! `target/release/roomlog` on them, then sends public requests (page info,
//! availability, equipment and room checks, and a few booking requests) to
//! churches picked at random from the first `--active`. Reports throughput,
//! latency and the server's memory and open files.
//!
//! The clone step writes the control database directly, so it must match the
//! schema in src/tenancy.rs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rand::Rng;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufStream};
use tokio::net::TcpStream;

const BASE: &str = "load.test";

struct Opts {
    churches: usize,
    active: usize,
    max_open: usize,
    seconds: u64,
    /// Seconds of load before measuring starts (to open the churches first).
    warmup: u64,
    concurrency: usize,
    data: PathBuf,
    bin: PathBuf,
}

fn opts() -> Opts {
    let mut o = Opts {
        churches: 1000,
        active: 0,
        max_open: 1000,
        seconds: 20,
        warmup: 0,
        concurrency: 64,
        data: std::env::temp_dir().join("roomlog-loadtest"),
        bin: PathBuf::from("target/release/roomlog"),
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    for pair in args.chunks(2) {
        let [k, v] = pair else { panic!("options come in pairs, e.g. --churches 1000") };
        let n = || v.parse::<usize>().unwrap_or_else(|_| panic!("{k} needs a number"));
        match k.as_str() {
            "--churches" => o.churches = n(),
            "--active" => o.active = n(),
            "--max-open" => o.max_open = n(),
            "--seconds" => o.seconds = n() as u64,
            "--warmup" => o.warmup = n() as u64,
            "--concurrency" => o.concurrency = n(),
            "--data" => o.data = v.into(),
            "--bin" => o.bin = v.into(),
            _ => panic!("unknown option {k}"),
        }
    }
    if o.active == 0 || o.active > o.churches {
        o.active = o.churches;
    }
    o
}

fn roomlog(o: &Opts) -> Command {
    let mut c = Command::new(&o.bin);
    c.env("DATA_DIR", &o.data).env("BASE_DOMAIN", BASE).env_remove("DATABASE_PATH");
    c
}

/// Makes sure there are at least `o.churches` churches: `church1` (created with the
/// demo data) and clones of it.
fn populate(o: &Opts) {
    let control = rusqlite::Connection::open(o.data.join("control.db")).ok();
    // Privacy guard: this tool clones church1's file thousands of times.
    // Refuse a data directory that holds anything but its own load-test
    // churches, so real data can never be cloned by pointing --data wrong.
    if let Some(c) = &control {
        let slugs: Vec<String> = c
            .prepare("SELECT slug FROM churches")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0))?.collect())
            .unwrap_or_default();
        let foreign: Vec<&String> = slugs
            .iter()
            .filter(|s| !s.strip_prefix("church").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
            .collect();
        assert!(
            foreign.is_empty(),
            "{} contains churches this load test didn't create ({foreign:?}); refusing to clone real data — use a scratch --data directory",
            o.data.display()
        );
    }
    let existing: usize = control
        .as_ref()
        .and_then(|c| c.query_row("SELECT COUNT(*) FROM churches", [], |r| r.get::<_, i64>(0)).ok())
        .unwrap_or(0) as usize;
    if existing >= o.churches {
        println!("Using {existing} existing churches in {}", o.data.display());
        return;
    }
    drop(control);
    let started = Instant::now();
    if existing == 0 {
        let mut child = roomlog(o)
            .args(["church", "create", "church1", "Church 1", "--demo", "--time-zone", "Europe/London"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("run roomlog (build it first: cargo build --release)");
        child.stdin.take().unwrap().write_all_sync(b"load-test-password\n");
        assert!(child.wait().unwrap().success(), "creating the template church failed");
    }
    let mut control = rusqlite::Connection::open(o.data.join("control.db")).unwrap();
    let template_id: i64 = control.query_row("SELECT id FROM churches WHERE slug = 'church1'", [], |r| r.get(0)).unwrap();
    let template = std::fs::read(church_file(&o.data, template_id)).unwrap();
    let tx = control.transaction().unwrap();
    let now = chrono::Utc::now().naive_utc().format("%Y-%m-%dT%H:%M:%S").to_string();
    let start = existing.max(1) + 1;
    for i in start..=o.churches {
        tx.execute(
            "INSERT INTO churches(slug, name, status, created_at) VALUES (?1, ?2, 'active', ?3)",
            rusqlite::params![format!("church{i}"), format!("Church {i}"), now],
        )
        .unwrap();
        std::fs::write(church_file(&o.data, tx.last_insert_rowid()), &template).unwrap();
        if i % 10_000 == 0 {
            println!("  {i}/{} churches", o.churches);
        }
    }
    tx.commit().unwrap();
    println!("Created {} churches in {:.1?}", o.churches - existing, started.elapsed());
}

fn church_file(data: &Path, id: i64) -> PathBuf {
    data.join("churches").join(format!("{id}.db"))
}

trait WriteAllSync {
    fn write_all_sync(self, b: &[u8]);
}
impl WriteAllSync for std::process::ChildStdin {
    fn write_all_sync(mut self, b: &[u8]) {
        std::io::Write::write_all(&mut self, b).unwrap();
    }
}

/// Ids in the template church to use in requests: a bookable room, and a
/// lendable model with stock.
fn template_ids(o: &Opts) -> (i64, i64) {
    let control = rusqlite::Connection::open(o.data.join("control.db")).unwrap();
    let id: i64 = control.query_row("SELECT id FROM churches WHERE slug = 'church1'", [], |r| r.get(0)).unwrap();
    let c = rusqlite::Connection::open(church_file(&o.data, id)).unwrap();
    let room = c.query_row("SELECT id FROM rooms WHERE bookable = 1 ORDER BY id LIMIT 1", [], |r| r.get(0)).unwrap();
    let model = c
        .query_row(
            "SELECT t.id FROM equipment_types t JOIN stock s ON s.type_id = t.id WHERE t.lendable = 1 ORDER BY t.id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (room, model)
}

fn start_server(o: &Opts, port: u16) -> Child {
    roomlog(o)
        .env("BIND", format!("127.0.0.1:{port}"))
        .env("MAX_OPEN_CHURCHES", o.max_open.to_string())
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// One HTTP/1.1 request on a kept-alive connection; returns the status.
async fn send(conn: &mut BufStream<TcpStream>, req: &[u8]) -> std::io::Result<u16> {
    conn.write_all(req).await?;
    conn.flush().await?;
    let mut line = String::new();
    conn.read_line(&mut line).await?;
    let status: u16 = line.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or(std::io::ErrorKind::InvalidData)?;
    let mut length = 0usize;
    loop {
        line.clear();
        conn.read_line(&mut line).await?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    conn.read_exact(&mut body).await?;
    Ok(status)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Op {
    Info,
    Availability,
    EquipmentCheck,
    RoomCheck,
    BookingRequest,
}

/// The mix of public requests: mostly reads, a few writes.
fn pick_op(r: u32) -> Op {
    match r % 100 {
        0..40 => Op::Info,
        40..70 => Op::Availability,
        70..85 => Op::EquipmentCheck,
        85..97 => Op::RoomCheck,
        _ => Op::BookingRequest,
    }
}

fn request(op: Op, church: usize, ip: u32, room: i64, model: i64) -> Vec<u8> {
    let day = chrono::Local::now().date_naive() + chrono::Duration::days(i64::from(ip % 60) + 2);
    let (method, path, body) = match op {
        Op::Info => ("GET", "/api/public/info".to_string(), String::new()),
        Op::Availability => ("GET", format!("/api/public/availability?from={day}&days=7"), String::new()),
        Op::EquipmentCheck => (
            "POST",
            "/api/public/check".into(),
            format!(r#"{{"pickup_at":"{day}T10:00","return_at":"{day}T18:00","items":[{{"type_id":{model},"quantity":2}}]}}"#),
        ),
        Op::RoomCheck => {
            ("POST", "/api/public/bookings/check".into(), format!(r#"{{"room_id":{room},"start_at":"{day}T19:00","end_at":"{day}T21:00"}}"#))
        }
        Op::BookingRequest => (
            "POST",
            "/api/public/bookings".into(),
            format!(
                r#"{{"room_id":{room},"title":"Load test","organiser_name":"Tester","email":"t@example.org","start_at":"{day}T19:00","end_at":"{day}T21:00"}}"#
            ),
        ),
    };
    // Each request from a different made-up visitor, so per-visitor limits
    // don't kick in (the server trusts X-Forwarded-For from 127.0.0.1).
    let ip = std::net::Ipv4Addr::from(0x0b00_0000 | (ip & 0x00ff_ffff));
    format!(
        "{method} {path} HTTP/1.1\r\nHost: church{church}.{BASE}\r\nX-Forwarded-For: {ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[derive(Default)]
struct Stats {
    micros: Vec<u32>,
    by_op: BTreeMap<Op, Vec<u32>>,
    statuses: BTreeMap<u16, u64>,
    io_errors: u64,
}

fn proc_stat(pid: u32) -> (u64, usize) {
    let rss_kb = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0);
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count()).unwrap_or(0);
    (rss_kb / 1024, fds)
}

fn pct(sorted: &[u32], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    f64::from(sorted[i]) / 1000.0
}

#[tokio::main]
async fn main() {
    let o = opts();
    std::fs::create_dir_all(&o.data).unwrap();
    populate(&o);
    let (room, model) = template_ids(&o);
    let port = free_port();
    let mut server = start_server(&o, port);
    let pid = server.id();
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (rss0, fds0) = proc_stat(pid);
    println!(
        "Load: {} connections for {}s (after {}s warm-up) over {} of {} churches, MAX_OPEN_CHURCHES={} (server RSS {rss0} MB, {fds0} fds)",
        o.concurrency, o.seconds, o.warmup, o.active, o.churches, o.max_open
    );

    let measure_from = Instant::now() + Duration::from_secs(o.warmup);
    let deadline = measure_from + Duration::from_secs(o.seconds);
    let tasks: Vec<_> = (0..o.concurrency)
        .map(|_| {
            let active = o.active;
            tokio::spawn(async move {
                let mut stats = Stats::default();
                let mut conn = BufStream::new(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
                while Instant::now() < deadline {
                    let (op, church, ip) = {
                        let mut rng = rand::thread_rng();
                        (pick_op(rng.r#gen()), rng.gen_range(1..=active), rng.r#gen())
                    };
                    let req = request(op, church, ip, room, model);
                    let t = Instant::now();
                    match send(&mut conn, &req).await {
                        Ok(_) if t < measure_from => {}
                        Ok(status) => {
                            let us = t.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
                            stats.micros.push(us);
                            stats.by_op.entry(op).or_default().push(us);
                            *stats.statuses.entry(status).or_default() += 1;
                        }
                        Err(_) => {
                            stats.io_errors += 1;
                            conn = BufStream::new(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
                        }
                    }
                }
                stats
            })
        })
        .collect();

    // Sample the server's memory while it's under load.
    let mut peak = (rss0, fds0);
    let sampler = tokio::spawn(async move {
        let mut peak = (0, 0);
        while Instant::now() < deadline {
            let (r, f) = proc_stat(pid);
            peak = (peak.0.max(r), peak.1.max(f));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        peak
    });
    let mut all = Stats::default();
    for t in tasks {
        let s = t.await.unwrap();
        all.micros.extend(s.micros);
        for (op, v) in s.by_op {
            all.by_op.entry(op).or_default().extend(v);
        }
        for (k, v) in s.statuses {
            *all.statuses.entry(k).or_default() += v;
        }
        all.io_errors += s.io_errors;
    }
    let p = sampler.await.unwrap();
    peak = (peak.0.max(p.0), peak.1.max(p.1));
    let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
    let _ = server.wait();

    all.micros.sort_unstable();
    let n = all.micros.len();
    println!(
        "{n} requests, {:.0}/s; latency ms p50 {:.1}, p95 {:.1}, p99 {:.1}, max {:.1}",
        n as f64 / o.seconds as f64,
        pct(&all.micros, 0.5),
        pct(&all.micros, 0.95),
        pct(&all.micros, 0.99),
        pct(&all.micros, 1.0)
    );
    for (op, mut v) in all.by_op {
        v.sort_unstable();
        println!("  {:<15} {:>8}  p50 {:>6.1}  p99 {:>6.1}", format!("{op:?}"), v.len(), pct(&v, 0.5), pct(&v, 0.99));
    }
    println!("statuses {:?}, connection errors {}", all.statuses, all.io_errors);
    println!("server peak RSS {} MB, peak open fds {}", peak.0, peak.1);
}
