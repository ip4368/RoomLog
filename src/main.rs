mod api;
mod auth;
mod bookings;
mod clash;
mod db;
mod demo;
mod engine;
mod limits;
mod recurrence;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "static/"]
struct Assets;

fn asset_response(path: &str, if_none_match: Option<&str>) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let etag: String = format!(
        "\"{}\"",
        file.metadata.sha256_hash()[..12].iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    // Always revalidate (cheap 304s) so a new release shows up immediately.
    let builder = Response::builder()
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::ETAG, &etag)
        .header("X-Content-Type-Options", "nosniff");
    if if_none_match == Some(etag.as_str()) {
        return Some(builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).expect("valid response"));
    }
    Some(
        builder
            .header(header::CONTENT_TYPE, mime.as_ref())
            .body(Body::from(file.data.into_owned()))
            .expect("valid response"),
    )
}

async fn static_handler(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({ "error": "Not found" }))).into_response();
    }
    let inm = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
    if !path.is_empty()
        && let Some(r) = asset_response(path, inm)
    {
        return r;
    }
    // SPA fallback: client-side routes (/request, /status/..., /admin/...).
    asset_response("index.html", inm).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

/// Largest request body accepted. Text fields are capped at 4000 characters
/// and lists at 100 items, so real requests are far smaller.
const MAX_BODY: usize = 256 * 1024;

/// SQLite calls block, and so does waiting for the database lock. Running the
/// whole API request on tokio's blocking pool keeps that off the async worker
/// threads, so a slow query can't stall other requests or static files.
async fn on_blocking_pool(req: Request, next: Next) -> Response {
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || handle.block_on(next.run(req))).await.unwrap_or_else(|e| {
        tracing::error!("request handler failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

/// Liveness: the process is up. Doesn't touch the database.
async fn healthz() -> &'static str {
    "ok"
}

/// Readiness: the database answers.
async fn readyz(State(st): State<api::AppState>) -> Response {
    match st.conn().query_row("SELECT 1", [], |r| r.get::<_, i64>(0)) {
        Ok(_) => "ok".into_response(),
        Err(e) => {
            tracing::error!("readiness check failed: {e}");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
        }
    }
}

pub fn app(state: api::AppState) -> axum::Router {
    api::router(state.clone())
        .merge(axum::Router::new().route("/readyz", get(readyz)).with_state(state.clone()))
        // Only matched routes, so static files stay on the async threads.
        .route_layer(middleware::from_fn(on_blocking_pool))
        // Added last, so it runs first: refused requests never wait for a thread.
        .route_layer(middleware::from_fn_with_state(state, limits::limit))
        .route("/healthz", get(healthz))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .fallback(static_handler)
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // No colour codes when logs go to a file, journald or `docker logs`.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stdout());
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(ansi);
    match std::env::var("LOG_FORMAT").as_deref() {
        Ok("json") => builder.json().init(),
        _ => builder.init(),
    }
}

/// Resolves on Ctrl-C or SIGTERM (what `docker stop` and systemd send).
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::warn!("can't listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = term => {}
    }
    tracing::info!("Shutting down: finishing requests in progress");
}

const DEFAULT_DB: &str = "roomlog.db";
/// Database file used before the project was renamed from Quippy.
const LEGACY_DB: &str = "quippy.db";

/// Keep existing installs working: if only the pre-rename database exists,
/// carry on using it rather than silently starting with an empty one.
fn default_db_path() -> String {
    let exists = |p: &str| std::path::Path::new(p).exists();
    if !exists(DEFAULT_DB) && exists(LEGACY_DB) {
        eprintln!("Using legacy database {LEGACY_DB}; rename it to {DEFAULT_DB} or set DATABASE_PATH");
        return LEGACY_DB.into();
    }
    DEFAULT_DB.into()
}

/// On first start there are no staff accounts: create an `admin` account from
/// `ADMIN_PASSWORD`. Upgrades from the shared-password version keep working,
/// since that variable was already set.
fn bootstrap_admin(conn: &rusqlite::Connection) {
    let count = auth::user_count(conn).unwrap_or_else(|e| {
        eprintln!("Failed to read staff accounts: {e}");
        std::process::exit(1);
    });
    let password = std::env::var("ADMIN_PASSWORD").ok();
    if count > 0 {
        if password.is_some() {
            tracing::warn!("ADMIN_PASSWORD is ignored now that staff accounts exist; manage them under Users");
        }
        return;
    }
    let Some(password) = password else {
        eprintln!("No staff accounts yet. Set ADMIN_PASSWORD to create the first admin account (username \"admin\").");
        std::process::exit(1);
    };
    match auth::create_user(conn, "admin", "Administrator", &password, &[auth::Role::Admin]) {
        Ok(_) => tracing::info!("Created admin account \"admin\" from ADMIN_PASSWORD. Add staff accounts under Users."),
        Err(e) => {
            eprintln!("Could not create the admin account: {e}");
            std::process::exit(1);
        }
    }
}

/// `roomlog healthcheck`: exit 0 if the server on `BIND` answers `/healthz`.
/// For container health checks, where there's no curl.
fn healthcheck() -> ! {
    use std::io::{Read, Write};
    let bind = std::env::var("BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let port = bind.rsplit(':').next().unwrap_or("8080");
    let ok = (|| -> std::io::Result<bool> {
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().map_err(std::io::Error::other)?;
        let mut s = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(3))?;
        s.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
        s.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
        let mut reply = String::new();
        s.read_to_string(&mut reply)?;
        Ok(reply.starts_with("HTTP/1.0 200") || reply.starts_with("HTTP/1.1 200"))
    })();
    match ok {
        Ok(true) => std::process::exit(0),
        Ok(false) => eprintln!("RoomLog on port {port} isn't healthy"),
        Err(e) => eprintln!("Can't reach RoomLog on port {port}: {e}"),
    }
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    init_logging();

    let args: Vec<String> = std::env::args().collect();
    // Before opening the database: a health check must never migrate it.
    if args.get(1).map(String::as_str) == Some("healthcheck") {
        healthcheck();
    }

    let db_path = std::env::var("DATABASE_PATH").unwrap_or_else(|_| default_db_path());
    let conn = db::open(&db_path).unwrap_or_else(|e| {
        eprintln!("Failed to open database {db_path}: {e}");
        std::process::exit(1);
    });

    if args.get(1).map(String::as_str) == Some("backup") {
        let Some(dest) = args.get(2) else {
            eprintln!("Usage: roomlog backup <new-file>   (safe while RoomLog is running)");
            std::process::exit(2);
        };
        if std::path::Path::new(dest).exists() {
            eprintln!("{dest} already exists; choose a new file name");
            std::process::exit(1);
        }
        // A consistent, compacted copy, even while the server is writing.
        match conn.execute("VACUUM INTO ?1", [dest]) {
            Ok(_) => println!("Backed up {db_path} to {dest}"),
            Err(e) => {
                eprintln!("Backup failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.get(1).map(String::as_str) == Some("seed-demo") {
        match demo::seed(&conn) {
            Ok(true) => println!("Demo data loaded into {db_path}"),
            Ok(false) => println!("{db_path} already has rooms; demo data not loaded"),
            Err(e) => {
                eprintln!("Failed to seed demo data: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.get(1).map(String::as_str) == Some("reset-password") {
        let Some(username) = args.get(2) else {
            eprintln!("Usage: roomlog reset-password <username>   (new password is read from stdin)");
            std::process::exit(2);
        };
        eprint!("New password for {username}: ");
        let mut password = String::new();
        if std::io::stdin().read_line(&mut password).is_err() {
            std::process::exit(1);
        }
        match auth::reset_password(&conn, username, password.trim_end_matches(['\r', '\n'])) {
            Ok(true) => println!("Password reset for {username}; the account is enabled."),
            Ok(false) => {
                eprintln!("No account called {username}");
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }

    bootstrap_admin(&conn);
    let cookie_secure = matches!(std::env::var("COOKIE_SECURE").as_deref(), Ok("1" | "true" | "yes"));
    let bind = std::env::var("BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let trust_proxy = limits::TrustProxy::from_env(std::env::var("TRUST_PROXY").ok().as_deref()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });

    let state = api::AppState::new(conn, cookie_secure).with_trust_proxy(trust_proxy);
    let listener = tokio::net::TcpListener::bind(&bind).await.unwrap_or_else(|e| {
        eprintln!("Failed to bind {bind}: {e}");
        std::process::exit(1);
    });
    tracing::info!("RoomLog listening on http://{bind} (database: {db_path})");
    let service = app(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, service).with_graceful_shutdown(shutdown_signal()).await.expect("server error");

    // Fold the write-ahead log back into the database file, so the file on its
    // own is a complete copy (e.g. for a backup taken while stopped).
    match state.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)") {
        Ok(()) => tracing::info!("Database checkpointed; stopped"),
        Err(e) => tracing::warn!("Final checkpoint failed (the database is still safe): {e}"),
    }
}
