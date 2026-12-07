mod api;
mod audit;
mod auth;
mod bookings;
mod clash;
mod cli;
mod cluster;
mod db;
mod demo;
mod engine;
mod hours;
mod ical;
mod limits;
mod maintenance;
mod mydata;
mod platform;
mod privacy;
mod recurrence;
mod replica;
mod tenancy;
#[cfg(test)]
mod tests;
mod totp;
mod usage;
mod waitlist;
mod whatsapp;

use std::net::SocketAddr;
use std::sync::Arc;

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
    let etag: String = format!("\"{}\"", file.metadata.sha256_hash()[..12].iter().map(|b| format!("{b:02x}")).collect::<String>());
    // Always revalidate (cheap 304s) so a new release shows up immediately.
    let builder = Response::builder()
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::ETAG, &etag)
        .header("X-Content-Type-Options", "nosniff");
    if if_none_match == Some(etag.as_str()) {
        return Some(builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).expect("valid response"));
    }
    Some(builder.header(header::CONTENT_TYPE, mime.as_ref()).body(Body::from(file.data.into_owned())).expect("valid response"))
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
pub(crate) async fn on_blocking_pool(req: Request, next: Next) -> Response {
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
    match st.store.ready() {
        Ok(()) => "ok".into_response(),
        Err(e) => {
            tracing::error!("readiness check failed: {e}");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
        }
    }
}

/// Security headers on every response (docs/gdpr-plan.md, C3). Inline style
/// attributes are allowed (the app sets them), inline scripts aren't.
/// `Referrer-Policy: no-referrer` because status links carry private tokens.
async fn security_headers(
    axum::extract::State(hsts): axum::extract::State<bool>,
    req: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    use axum::http::HeaderValue;
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        "Content-Security-Policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
             object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
    );
    h.insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    h.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    h.insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));
    h.insert(
        "Permissions-Policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()"),
    );
    if hsts {
        h.insert("Strict-Transport-Security", HeaderValue::from_static("max-age=31536000"));
    }
    resp
}

pub fn app(state: api::AppState) -> axum::Router {
    let hsts = state.cookie_secure;
    api::router(state.clone())
        .merge(axum::Router::new().route("/readyz", get(readyz)).with_state(state.clone()))
        // Only matched routes, so static files stay on the async threads.
        .route_layer(middleware::from_fn(on_blocking_pool))
        // Added last, so it runs first: refused requests never wait for a thread.
        .route_layer(middleware::from_fn_with_state(state, limits::limit))
        .route("/healthz", get(healthz))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .fallback(static_handler)
        .layer(middleware::from_fn_with_state(hsts, security_headers))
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
pub(crate) async fn shutdown_signal() {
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

    let args: Vec<String> = std::env::args().skip(1).collect();
    // Before anything opens a database: a health check must never migrate one.
    if args.first().map(String::as_str) == Some("healthcheck") {
        healthcheck();
    }
    if args.first().map(String::as_str) == Some("check-database") {
        cli::check_database(&args);
    }
    match args.first().map(String::as_str) {
        Some("control") => return run_control().await,
        Some("node") => return run_node().await,
        Some("router") => return run_router().await,
        _ => {}
    }
    let mode = cli::mode_from_env().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    if !args.is_empty() && args[0] != "serve" {
        cli::run(&mode, args);
        return;
    }
    serve(mode).await;
}

/// `COOKIE_SECURE`: on by default when hosting many churches (always HTTPS),
/// off for a self-hosted server unless set (it may be plain HTTP on a LAN).
fn cookie_secure(hosted: bool) -> bool {
    match std::env::var("COOKIE_SECURE").as_deref() {
        Ok("1" | "true" | "yes") => true,
        Ok("0" | "false" | "no") => false,
        _ => hosted,
    }
}

/// `REQUIRE_ADMIN_2FA=1`: admins must set up two-factor sign-in.
fn require_admin_2fa() -> bool {
    matches!(std::env::var("REQUIRE_ADMIN_2FA").as_deref(), Ok("1" | "true" | "yes"))
}

async fn serve(mode: cli::Mode) {
    let cookie_secure = cookie_secure(matches!(mode, cli::Mode::Multi { .. }));
    let bind = std::env::var("BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let trust_proxy = limits::TrustProxy::from_env(std::env::var("TRUST_PROXY").ok().as_deref()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });

    let replicator = cli::replicator_from_env().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let whatsapp = whatsapp::Helper::from_env().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let mut whatsapp_db = None;
    let (store, serving) = match mode {
        cli::Mode::Single { db_path } => {
            let conn = cli::open_single(&db_path, replicator.as_ref()).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(1);
            });
            bootstrap_admin(&conn);
            // A first copy, if there isn't one yet (e.g. replication just turned on).
            if let Some(rep) = &replicator {
                match rep.snapshots(cli::SINGLE) {
                    Ok(s) if s.is_empty() => rep.mark(cli::SINGLE, std::path::Path::new(&db_path), 0),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("Can't list the copies in {}: {e}", rep.describe()),
                }
            }
            let db = Arc::new(tenancy::ChurchDb::new("", conn));
            maintenance::start_single(db.clone(), db_path.clone());
            whatsapp_db = Some(db.clone());
            (tenancy::Store::Single(db), format!("database: {db_path}"))
        }
        cli::Mode::Multi { data_dir, base_domain, max_open, signup } => {
            or_exit(cli::require_region_when_hosted());
            if std::env::var("ADMIN_PASSWORD").is_ok() {
                tracing::warn!("ADMIN_PASSWORD is ignored when hosting many churches; each church gets its own admin");
            }
            let max_open = cli::fit_open_files(max_open);
            let multi = cli::open_multi(&data_dir, &base_domain, max_open, replicator.clone()).with_signup(signup);
            if let Some(rep) = &replicator {
                rep.mark("control", &data_dir.join("control.db"), 0);
            }
            let serving =
                format!("churches at *.{base_domain}, data in {}, sign-up {}", data_dir.display(), if signup { "open" } else { "closed" });
            (tenancy::Store::Multi(multi), serving)
        }
    };

    if let Some(rep) = &replicator {
        let jobs = std::env::var("REPLICA_JOBS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
        rep.start(jobs);
        tracing::info!("Copying every change to {}", rep.describe());
    }
    let mut state =
        api::AppState::with_store(store, cookie_secure).with_trust_proxy(trust_proxy).with_require_admin_2fa(require_admin_2fa());
    if state.store.multi().is_some() {
        maintenance::start_store(state.store.clone());
    }
    // WhatsApp: each church chooses its provider under Settings → WhatsApp.
    // The unofficial helper is this server's one linked number, so it is only
    // offered for a single church (one banned number would silence every
    // church, and messages would come from the same number for all of them).
    // The Business Platform takes per-church credentials, so it is offered in
    // every mode and needs no server setup beyond this sender.
    let unofficial = match (whatsapp, whatsapp_db) {
        (Some(helper), Some(_)) => {
            tracing::info!("WhatsApp: the unofficial helper is available; each church chooses its connection under Settings → WhatsApp");
            Some(Arc::new(helper))
        }
        (Some(_), None) => {
            tracing::warn!(
                "WHATSAPP_HELPER_URL is ignored when hosting many churches; churches can use the WhatsApp Business Platform instead"
            );
            None
        }
        (None, _) => None,
    };
    let providers = Arc::new(whatsapp::Providers::new(unofficial, whatsapp::Providers::business_base_from_env()));
    whatsapp::start(state.store.clone(), providers.clone());
    // Waitlist offers that lapse are passed on even when nobody's looking.
    waitlist::start(state.store.clone());
    state = state.with_whatsapp_providers(providers);
    run_app(state, &bind, &serving, replicator).await;
}

fn env_or_exit(key: &str, hint: &str) -> String {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| {
        eprintln!("Set {key} ({hint})");
        std::process::exit(2);
    })
}

fn or_exit<T>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    })
}

/// `roomlog control`: the control service for a cluster.
async fn run_control() {
    let secret = or_exit(cluster::secret_from_env());
    or_exit(cli::require_region_when_hosted());
    let bind = std::env::var("BIND").unwrap_or_else(|_| "0.0.0.0:7070".into());
    let data_dir = std::path::PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| ".".into()));
    let replicator = or_exit(cli::replicator_from_env());
    if replicator.is_none() {
        tracing::warn!("REPLICA_URL isn't set: if this server's disk is lost, so is the list of churches");
    }
    or_exit(std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string()));
    let control = Arc::new(or_exit(cluster::control::Control::open(&data_dir.join("cluster.db"), replicator.as_ref())));
    if let Some(rep) = &replicator {
        rep.start(1);
        rep.mark("cluster", &data_dir.join("cluster.db"), 0);
    }
    cluster::serve_control(&bind, control, secret, replicator.clone()).await;
    if let Some(rep) = &replicator
        && let Err(e) = rep.flush()
    {
        tracing::error!("Copying the latest changes failed: {e}");
    }
}

/// `roomlog node`: serves the churches the control service assigns to it.
async fn run_node() {
    let client = or_exit(cluster::ControlClient::from_env());
    or_exit(cli::require_region_when_hosted());
    let replicator = or_exit(cli::replicator_from_env()).unwrap_or_else(|| {
        eprintln!("A cluster node needs REPLICA_URL: it's how churches move between servers");
        std::process::exit(2);
    });
    let id = std::env::var("NODE_ID")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| env_or_exit("NODE_ID", "a name for this server, unique in the cluster"));
    let cfg = cluster::node::NodeConfig {
        id,
        addr: env_or_exit("NODE_ADDR", "how routers reach this server, e.g. http://10.0.0.5:8080"),
        base_domain: env_or_exit("BASE_DOMAIN", "e.g. rooms.example.org"),
        data_dir: env_or_exit("DATA_DIR", "this server's working copies of its churches").into(),
        max_open: cli::fit_open_files(
            std::env::var("MAX_OPEN_CHURCHES").ok().and_then(|v| v.parse().ok()).unwrap_or(tenancy::DEFAULT_MAX_OPEN),
        ),
        signup_open: matches!(std::env::var("SIGNUP").as_deref(), Ok("open")),
    };
    let serving = format!("cluster node {} for *.{}", cfg.id, cfg.base_domain);
    let node = or_exit(cluster::node::Node::start(cfg, client, replicator.clone()));
    replicator.start(std::env::var("REPLICA_JOBS").ok().and_then(|v| v.parse().ok()).unwrap_or(4));
    let trust_proxy = or_exit(limits::TrustProxy::from_env(std::env::var("TRUST_PROXY").ok().as_deref()));
    let bind = std::env::var("BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let mut state = api::AppState::with_store(tenancy::Store::Cluster(node), cookie_secure(true))
        .with_trust_proxy(trust_proxy)
        .with_require_admin_2fa(require_admin_2fa());
    // WhatsApp Business works per church on the node serving it (the sender
    // only touches churches this node holds a lease for). The unofficial
    // helper is a single-church affair and is never used in a cluster.
    if std::env::var("WHATSAPP_HELPER_URL").ok().is_some_and(|v| !v.trim().is_empty()) {
        tracing::warn!("WHATSAPP_HELPER_URL is ignored on a cluster node; churches can use the WhatsApp Business Platform instead");
    }
    let providers = Arc::new(whatsapp::Providers::new(None, whatsapp::Providers::business_base_from_env()));
    whatsapp::start(state.store.clone(), providers.clone());
    // Waitlist offers that lapse are passed on even when nobody's looking.
    waitlist::start(state.store.clone());
    state = state.with_whatsapp_providers(providers);
    maintenance::start_store(state.store.clone());
    run_app(state, &bind, &serving, Some(replicator)).await;
}

/// `roomlog router`: sends each request to the node serving its church.
async fn run_router() {
    let client = or_exit(cluster::ControlClient::from_env());
    let base_domain = env_or_exit("BASE_DOMAIN", "e.g. rooms.example.org");
    let bind = std::env::var("BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    cluster::router::serve(&bind, &base_domain, client).await;
}

async fn run_app(state: api::AppState, bind: &str, serving: &str, replicator: Option<Arc<replica::Replicator>>) {
    let listener = tokio::net::TcpListener::bind(bind).await.unwrap_or_else(|e| {
        eprintln!("Failed to bind {bind}: {e}");
        std::process::exit(1);
    });
    tracing::info!("RoomLog listening on http://{bind} ({serving})");
    let service = app(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, service).with_graceful_shutdown(shutdown_signal()).await.expect("server error");

    // Fold write-ahead logs back into the database files, so each file on its
    // own is a complete copy (e.g. for a backup taken while stopped).
    match state.store.checkpoint() {
        Ok(()) => tracing::info!("Databases checkpointed; stopped"),
        Err(e) => tracing::warn!("Final checkpoint failed (the data is still safe): {e}"),
    }
    if let Some(rep) = &replicator {
        match rep.flush() {
            Ok(()) => tracing::info!("Latest changes copied to {}", rep.describe()),
            Err(e) => tracing::error!("Copying the latest changes to {} failed: {e}", rep.describe()),
        }
    }
}
