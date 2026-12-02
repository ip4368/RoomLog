//! A router (`roomlog router`): sends each request to the node that serves
//! its church, from the church map it keeps in memory.
//!
//! * The map comes from the control service (changes once a second). If the
//!   control service is down, the router carries on with the map it has.
//! * A node answering `421 Misdirected Request` means the map was out of date:
//!   the router refreshes it and tries once more.
//! * Requests for a church being moved wait (a few seconds at most) until it
//!   arrives on its new node. Requests to the main domain, or for addresses
//!   that aren't churches, go to any live node.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::json;

use super::ControlClient;
use super::control::{ChurchEntry, MapUpdate, NodeEntry};
use crate::tenancy::{Site, site_for_host};

/// Largest request body passed on (nodes accept 256 KB).
const MAX_BODY: usize = 512 * 1024;
/// How long a request may wait for a church that's moving or failing over.
const WAIT_FOR_CHURCH: Duration = Duration::from_secs(8);

#[derive(Default)]
struct Map {
    loaded: bool,
    version: i64,
    by_slug: HashMap<String, ChurchEntry>,
    slug_of: HashMap<i64, String>,
    nodes: HashMap<String, NodeEntry>,
}

impl Map {
    fn apply(&mut self, u: MapUpdate) {
        if u.full {
            self.by_slug.clear();
            self.slug_of.clear();
        }
        for c in u.churches {
            if let Some(old) = self.slug_of.remove(&c.id) {
                self.by_slug.remove(&old);
            }
            if c.status == "active"
                && let Some(s) = c.slug.clone()
            {
                self.slug_of.insert(c.id, s.clone());
                self.by_slug.insert(s, c);
            }
        }
        self.nodes = u.nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
        self.version = u.version;
        self.loaded = true;
    }
}

struct Router {
    base_domain: String,
    client: ControlClient,
    map: RwLock<Map>,
    http: Client<HttpsConnector<HttpConnector>, Body>,
    next: AtomicUsize,
}

/// Forwards to http or https nodes. With `CLUSTER_TLS_*` set, presents this
/// router's certificate and trusts only that CA (mTLS to nodes).
fn forward_client(config: std::sync::Arc<rustls::ClientConfig>) -> Client<HttpsConnector<HttpConnector>, Body> {
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config((*config).clone())
        .https_or_http()
        .enable_http1()
        .build();
    Client::builder(TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(30)).build(connector)
}

fn forward_client_from_env() -> Client<HttpsConnector<HttpConnector>, Body> {
    let files = crate::tls::tls_files_from_env().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let config = crate::tls::client_config(files.as_ref()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    forward_client(config)
}

enum Target {
    Node(String),
    /// Wait and look again.
    NotYet,
    Unavailable(&'static str),
}

impl Router {
    fn refresh(&self) {
        let since = self.map.read().unwrap_or_else(|e| e.into_inner()).version;
        match self.client.map(since) {
            Ok(u) => self.map.write().unwrap_or_else(|e| e.into_inner()).apply(u),
            Err(e) => tracing::debug!("map update failed: {e}"),
        }
    }

    fn target(&self, host: &str) -> Target {
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        if !map.loaded {
            return Target::Unavailable("starting up");
        }
        let alive = |id: &str| map.nodes.get(id).filter(|n| n.alive).map(|n| n.addr.clone());
        if let Site::Church(slug) = site_for_host(host, &self.base_domain)
            && let Some(c) = map.by_slug.get(&slug)
        {
            if c.moving {
                return Target::NotYet;
            }
            return match c.node.as_deref().and_then(alive) {
                Some(addr) => Target::Node(addr),
                // Its node stopped checking in; it'll be reassigned shortly.
                None => Target::NotYet,
            };
        }
        // The main domain, or not a church: any live node answers (sign-up,
        // or "there's no church at this address").
        let live: Vec<&NodeEntry> = map.nodes.values().filter(|n| n.alive).collect();
        if live.is_empty() {
            return Target::Unavailable("no servers available");
        }
        let i = self.next.fetch_add(1, Ordering::Relaxed) % live.len();
        Target::Node(live[i].addr.clone())
    }

    async fn forward(&self, addr: &str, parts: &axum::http::request::Parts, body: &Bytes, client_ip: &str) -> Result<Response, String> {
        let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let uri: Uri = format!("{}{path}", addr.trim_end_matches('/')).parse().map_err(|e| format!("{e}"))?;
        let mut req = axum::http::Request::builder().method(parts.method.clone()).uri(uri);
        for (k, v) in &parts.headers {
            if k != header::CONNECTION && k != "x-forwarded-for" {
                req = req.header(k, v);
            }
        }
        // The client's address, after any the client (or a proxy in front) sent.
        let forwarded = match parts.headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            Some(prev) => format!("{prev}, {client_ip}"),
            None => client_ip.to_string(),
        };
        req = req.header("x-forwarded-for", forwarded);
        let req = req.body(Body::from(body.clone())).map_err(|e| e.to_string())?;
        let resp = self.http.request(req).await.map_err(|e| format!("{addr}: {e}"))?;
        Ok(resp.map(Body::new))
    }
}

fn unavailable(why: &str) -> Response {
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "error": format!("Please try again in a moment ({why}).") })))
        .into_response();
    r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    r
}

async fn handle(State(r): State<Arc<Router>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> Response {
    if req.uri().path() == "/healthz" {
        return "ok".into_response();
    }
    let (parts, body) = req.into_parts();
    let Ok(body) = http_body_util::Limited::new(body, MAX_BODY).collect().await.map(|b| b.to_bytes()) else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "Request too large").into_response();
    };
    let host = parts.uri.host().or_else(|| parts.headers.get(header::HOST).and_then(|h| h.to_str().ok())).unwrap_or("").to_string();
    let client_ip = peer.ip().to_string();
    let deadline = Instant::now() + WAIT_FOR_CHURCH;
    let mut refreshed = false;
    loop {
        match r.target(&host) {
            Target::Node(addr) => match r.forward(&addr, &parts, &body, &client_ip).await {
                Ok(resp) if resp.status() == StatusCode::MISDIRECTED_REQUEST && !refreshed => {
                    // Our map is behind: catch up and try again, once.
                    refreshed = true;
                    let r2 = r.clone();
                    let _ = tokio::task::spawn_blocking(move || r2.refresh()).await;
                }
                Ok(resp) => return resp,
                Err(e) => {
                    tracing::warn!("forwarding to {e}");
                    return unavailable("server unreachable");
                }
            },
            Target::NotYet if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(200)).await,
            Target::NotYet => return unavailable("this church is moving between servers"),
            Target::Unavailable(why) => return unavailable(why),
        }
    }
}

/// Runs a router until Ctrl-C or SIGTERM.
pub async fn serve(bind: &str, base_domain: &str, client: ControlClient) {
    let router = Arc::new(Router {
        base_domain: base_domain.trim().trim_matches('.').to_ascii_lowercase(),
        client,
        map: RwLock::default(),
        http: forward_client_from_env(),
        next: AtomicUsize::new(0),
    });
    let r = router.clone();
    std::thread::spawn(move || {
        loop {
            r.refresh();
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    let app = axum::Router::new().fallback(handle).with_state(router);
    let listener = tokio::net::TcpListener::bind(bind).await.unwrap_or_else(|e| {
        eprintln!("Failed to bind {bind}: {e}");
        std::process::exit(1);
    });
    tracing::info!("RoomLog router listening on http://{bind} for *.{base_domain}");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(crate::shutdown_signal())
        .await
        .expect("server error");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i64, slug: &str, node: &str, moving: bool) -> ChurchEntry {
        ChurchEntry {
            id,
            slug: Some(slug.into()),
            name: "C".into(),
            status: "active".into(),
            suspended: false,
            node: Some(node.into()),
            epoch: 1,
            moving,
        }
    }
    fn node(id: &str, alive: bool) -> NodeEntry {
        NodeEntry { id: id.into(), addr: format!("http://{id}"), alive, draining: false, churches: 0 }
    }

    #[test]
    fn picks_the_churchs_node_and_waits_while_it_moves_or_fails_over() {
        let r = Router {
            base_domain: "rl.test".into(),
            client: ControlClient::new("http://127.0.0.1:9", "x".repeat(24)),
            map: RwLock::default(),
            http: forward_client(crate::tls::client_config(None).unwrap()),
            next: AtomicUsize::new(0),
        };
        assert!(matches!(r.target("grace.rl.test"), Target::Unavailable(_)), "no map yet");
        r.map.write().unwrap().apply(MapUpdate {
            version: 1,
            full: true,
            churches: vec![entry(1, "grace", "a", false), entry(2, "hope", "a", true), entry(3, "faith", "b", false)],
            nodes: vec![node("a", true), node("b", false)],
        });
        assert!(matches!(r.target("grace.rl.test:443"), Target::Node(a) if a == "http://a"));
        assert!(matches!(r.target("hope.rl.test"), Target::NotYet), "moving");
        assert!(matches!(r.target("faith.rl.test"), Target::NotYet), "its node is down");
        assert!(matches!(r.target("rl.test"), Target::Node(a) if a == "http://a"), "main domain: a live node");
        assert!(matches!(r.target("nowhere.rl.test"), Target::Node(a) if a == "http://a"));
    }
}
