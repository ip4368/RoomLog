//! Running RoomLog across several servers: a control service that assigns
//! each church to one node, nodes that serve their churches, and routers that
//! send each request to the right node. See docs/scaling-and-deployment.md
//! (Phase 2) and "Routing and shard mapping".

pub mod control;
pub mod node;
pub mod router;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use axum::body::Body;
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::Sha256;

use control::{ChurchEntry, Control, MapUpdate, now_ms};

/// `CLUSTER_SECRET`: this process's own cluster credential. Required, and
/// long enough not to guess. With per-node keys (below) every server has a
/// different one; without them it is still shared (legacy mode).
pub fn secret_from_env() -> Result<String, String> {
    let s = std::env::var("CLUSTER_SECRET").unwrap_or_default();
    if s.len() < 24 {
        return Err("Set CLUSTER_SECRET to this server's random string (24+ characters)".into());
    }
    Ok(s)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Who is calling the control service. One leaked node secret must not be a
/// fleet-wide key: nodes can only heartbeat/release/create for themselves,
/// routers can only read the map, and only the operator manages churches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    Operator,
    Node(String),
    Router,
}

/// Per-identity secrets for the control service, from `CLUSTER_KEYS_FILE`
/// (JSON: `{"operator": "…", "nodes": {"node-a": "…"}, "routers": {"router-1": "…"}}`).
/// Without the file, `CLUSTER_SECRET` is the operator secret and every
/// identity shares it (legacy mode: identities are then only labels).
#[derive(Clone, Debug)]
pub struct ClusterKeys {
    operator: String,
    nodes: std::collections::HashMap<String, String>,
    routers: std::collections::HashMap<String, String>,
    legacy_shared: bool,
}

impl ClusterKeys {
    /// One shared secret for every identity (tests, legacy deployments).
    pub fn shared(secret: String) -> ClusterKeys {
        ClusterKeys { operator: secret, nodes: Default::default(), routers: Default::default(), legacy_shared: true }
    }

    fn lookup(&self, identity: &str) -> Option<(Role, &str)> {
        if self.legacy_shared {
            let role = if identity == "operator" {
                Role::Operator
            } else if identity.starts_with("router") {
                Role::Router
            } else {
                Role::Node(identity.to_string())
            };
            return Some((role, &self.operator));
        }
        if identity == "operator" {
            return Some((Role::Operator, &self.operator));
        }
        if let Some(s) = self.nodes.get(identity) {
            return Some((Role::Node(identity.to_string()), s));
        }
        if let Some(s) = self.routers.get(identity) {
            return Some((Role::Router, s));
        }
        None
    }
}

#[derive(Deserialize)]
struct KeysFile {
    operator: String,
    #[serde(default)]
    nodes: std::collections::HashMap<String, String>,
    #[serde(default)]
    routers: std::collections::HashMap<String, String>,
}

/// Control-service keys: `CLUSTER_KEYS_FILE` when set, else legacy shared
/// `CLUSTER_SECRET` (with a warning — per-node keys are the point).
pub fn keys_from_env() -> Result<ClusterKeys, String> {
    let check = |what: &str, s: &str| {
        if s.len() < 24 {
            Err(format!("{what}: secret must be 24+ characters"))
        } else {
            Ok(())
        }
    };
    match std::env::var("CLUSTER_KEYS_FILE").ok().filter(|v| !v.trim().is_empty()) {
        Some(path) => {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("Can't read CLUSTER_KEYS_FILE {path}: {e}"))?;
            let f: KeysFile = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
            check("operator", &f.operator)?;
            for (id, s) in f.nodes.iter().chain(&f.routers) {
                check(id, s)?;
            }
            Ok(ClusterKeys { operator: f.operator, nodes: f.nodes, routers: f.routers, legacy_shared: false })
        }
        None => {
            tracing::warn!(
                "CLUSTER_KEYS_FILE is not set: every cluster server shares CLUSTER_SECRET. \
                 Give each node/router its own secret (see docs/privacy/evidence-pack.md) \
                 so one leaked secret can't impersonate the fleet."
            );
            Ok(ClusterKeys::shared(secret_from_env()?))
        }
    }
}

type HmacSha256 = Hmac<Sha256>;

/// Request signature shared by client and control service:
/// hex HMAC-SHA256 of `"<unix-secs>.<METHOD>.<path-and-query>.<body>"`.
/// The secret itself never travels, unlike a bearer token.
pub fn sign(secret: &str, ts: i64, method: &str, path: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(format!("{ts}.{method}.{path}.").as_bytes());
    mac.update(body);
    mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// What each role may do. `body` matters for heartbeat/released (a node may
/// only speak for itself).
fn role_allowed(role: &Role, method: &str, path: &str, body: &[u8]) -> bool {
    let body_node = || serde_json::from_slice::<Value>(body).ok().and_then(|v| v["node"].as_str().map(String::from));
    match role {
        Role::Operator => true,
        Role::Router => method == "GET" && path.starts_with("/control/map"),
        Role::Node(id) => match (method, path) {
            ("GET", p) if p.starts_with("/control/map") || p.starts_with("/control/churches/by-slug/") => true,
            // Sign-up on a node creates churches through the same client.
            ("POST", "/control/churches") => true,
            ("POST", p) if p.ends_with("/activate") || p.ends_with("/abandon") => true,
            ("POST", "/control/heartbeat") => body_node().as_deref() == Some(id.as_str()),
            ("POST", p) if p.ends_with("/released") => body_node().as_deref() == Some(id.as_str()),
            _ => false,
        },
    }
}

// ------------------------------------------------------------ the service

#[derive(Clone)]
struct ControlState {
    control: Arc<Control>,
    keys: Arc<ClusterKeys>,
}

fn reply<T: serde::Serialize>(r: Result<T, control::Error>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            let (status, msg) = match e {
                control::Error::Bad(m) => (StatusCode::BAD_REQUEST, m),
                control::Error::NotFound => (StatusCode::NOT_FOUND, "Not found".into()),
                control::Error::Conflict(m) => (StatusCode::CONFLICT, m),
                control::Error::Internal(m) => {
                    tracing::error!("control: {m}");
                    (StatusCode::INTERNAL_SERVER_ERROR, "Internal error".into())
                }
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

/// Authenticates by per-identity HMAC signature (see `sign`), falling back
/// to the legacy operator bearer secret while a fleet rolls over. Authorises
/// by role before the handler runs. Control bodies are tiny; cap them anyway.
async fn authorized(State(st): State<ControlState>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = http_body_util::Limited::new(body, 64 * 1024).collect().await.map(|b| b.to_bytes()) else {
        return (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({ "error": "Request too large" }))).into_response();
    };
    let method = parts.method.as_str().to_string();
    let path = parts.uri.path_and_query().map_or(parts.uri.path(), |p| p.as_str()).to_string();
    let header_str = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok()).map(String::from);
    let role = authenticate(&st.keys, &header_str, &method, &path, &bytes);
    let Some(role) = role else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Wrong or missing cluster credentials" }))).into_response();
    };
    if !role_allowed(&role, &method, parts.uri.path(), &bytes) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "This identity may not do that" }))).into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

fn authenticate(
    keys: &ClusterKeys,
    header_str: &impl Fn(&str) -> Option<String>,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<Role> {
    // Signed requests (current clients).
    if let (Some(identity), Some(ts), Some(sig)) = (
        header_str("x-roomlog-identity"),
        header_str("x-roomlog-timestamp"),
        header_str("x-roomlog-signature"),
    ) {
        let ts: i64 = ts.parse().ok()?;
        if (unix_now() - ts).abs() > 300 {
            return None;
        }
        let (role, secret) = keys.lookup(&identity)?;
        let expected = format!("sha256={}", sign(secret, ts, method, path, body));
        return same(sig.as_bytes(), expected.as_bytes()).then_some(role);
    }
    // Legacy bearer (operator secret) while old binaries roll over.
    let bearer = header_str("authorization")?.strip_prefix("Bearer ")?.to_string();
    same(bearer.as_bytes(), keys.operator.as_bytes()).then_some(Role::Operator)
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    fn headers(pairs: &[(&str, String)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn per_node_keys_bind_identity_and_role() {
        let keys = ClusterKeys {
            operator: "operator-secret-24-chars-long".into(),
            nodes: [("node-a".to_string(), "node-a-secret-24-chars-long".to_string())].into(),
            routers: [("router-1".to_string(), "router-secret-24-chars-long".to_string())].into(),
            legacy_shared: false,
        };
        let body = br#"{"node":"node-a","addr":"http://a"}"#;
        let ts = unix_now();
        let sig = format!("sha256={}", sign("node-a-secret-24-chars-long", ts, "POST", "/control/heartbeat", body));
        let hs_pairs = [
            ("x-roomlog-identity", "node-a".to_string()),
            ("x-roomlog-timestamp", ts.to_string()),
            ("x-roomlog-signature", sig),
        ];
        let hs = headers(&hs_pairs);
        let role = authenticate(&keys, &hs, "POST", "/control/heartbeat", body).unwrap();
        assert_eq!(role, Role::Node("node-a".into()));
        assert!(role_allowed(&role, "POST", "/control/heartbeat", body));
        assert!(!role_allowed(&role, "POST", "/control/heartbeat", br#"{"node":"node-b"}"#), "can't speak for another node");
        assert!(!role_allowed(&role, "DELETE", "/control/churches/1", b""), "nodes can't delete");
        assert!(!role_allowed(&Role::Router, "POST", "/control/heartbeat", body));
        assert!(role_allowed(&Role::Router, "GET", "/control/map?since=1", b""));
        // The operator secret doesn't verify as node-a (wrong key for the identity).
        let bad = format!("sha256={}", sign("operator-secret-24-chars-long", ts, "POST", "/control/heartbeat", body));
        let hs2_pairs = [
            ("x-roomlog-identity", "node-a".to_string()),
            ("x-roomlog-timestamp", ts.to_string()),
            ("x-roomlog-signature", bad),
        ];
        let hs2 = headers(&hs2_pairs);
        assert!(authenticate(&keys, &hs2, "POST", "/control/heartbeat", body).is_none());
        // Replays outside the window fail; tampered bodies fail.
        let old = format!("sha256={}", sign("node-a-secret-24-chars-long", ts - 3600, "POST", "/control/heartbeat", body));
        let hs3_pairs = [
            ("x-roomlog-identity", "node-a".to_string()),
            ("x-roomlog-timestamp", (ts - 3600).to_string()),
            ("x-roomlog-signature", old),
        ];
        let hs3 = headers(&hs3_pairs);
        assert!(authenticate(&keys, &hs3, "POST", "/control/heartbeat", body).is_none());
        assert!(authenticate(&keys, &hs, "POST", "/control/heartbeat", br#"{"node":"node-b"}"#).is_none());
    }
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: i64,
}
#[derive(Deserialize)]
struct Heartbeat {
    node: String,
    addr: String,
}
#[derive(Deserialize)]
struct NewChurch {
    slug: String,
    name: String,
}
#[derive(Deserialize)]
struct MoveTo {
    to: Option<String>,
}
#[derive(Deserialize)]
struct Released {
    node: String,
    epoch: u64,
}

pub fn control_app(control: Arc<Control>, keys: ClusterKeys) -> Router {
    let st = ControlState { control, keys: Arc::new(keys) };
    let api = Router::new()
        .route("/control/map", get(|State(st): State<ControlState>, Query(q): Query<Since>| async move { reply(st.control.map(q.since, now_ms())) }))
        .route(
            "/control/heartbeat",
            post(|State(st): State<ControlState>, Json(b): Json<Heartbeat>| async move {
                reply(st.control.heartbeat(&b.node, &b.addr, now_ms()))
            }),
        )
        .route(
            "/control/churches",
            post(|State(st): State<ControlState>, Json(b): Json<NewChurch>| async move { reply(st.control.create(&b.slug, &b.name, now_ms())) }),
        )
        .route(
            "/control/churches/by-slug/{slug}",
            get(|State(st): State<ControlState>, Path(slug): Path<String>| async move { reply(st.control.find(&slug)) }),
        )
        .route(
            "/control/churches/{id}",
            delete(|State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.delete(id)) }),
        )
        .route(
            "/control/churches/{id}/activate",
            post(|State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.activate(id)) }),
        )
        .route(
            "/control/churches/{id}/abandon",
            post(|State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.abandon(id).map(|()| json!({ "ok": true }))) }),
        )
        .route(
            "/control/churches/{id}/suspend",
            post(|State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.set_suspended(id, true)) }),
        )
        .route(
            "/control/churches/{id}/resume",
            post(|State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.set_suspended(id, false)) }),
        )
        .route(
            "/control/churches/{id}/move",
            post(|State(st): State<ControlState>, Path(id): Path<i64>, Json(b): Json<MoveTo>| async move {
                reply(st.control.start_move(id, b.to.as_deref(), now_ms()))
            }),
        )
        .route(
            "/control/churches/{id}/released",
            post(|State(st): State<ControlState>, Path(id): Path<i64>, Json(b): Json<Released>| async move {
                reply(st.control.released(id, &b.node, b.epoch, now_ms()))
            }),
        )
        .route(
            "/control/nodes/{id}/drain",
            post(|State(st): State<ControlState>, Path(id): Path<String>| async move {
                reply(st.control.drain(&id, now_ms()).map(|n| json!({ "moving": n })))
            }),
        )
        .route(
            "/control/nodes/{id}/undrain",
            post(|State(st): State<ControlState>, Path(id): Path<String>| async move { reply(st.control.undrain(&id).map(|()| json!({ "ok": true }))) }),
        )
        .route_layer(middleware::from_fn(crate::on_blocking_pool))
        .route_layer(middleware::from_fn_with_state(st.clone(), authorized));
    api.route("/healthz", get(|| async { "ok" })).with_state(st)
}

/// Runs the control service until Ctrl-C or SIGTERM. Serves HTTPS (mTLS when
/// a CA is configured) if `CLUSTER_TLS_*` is set; plain HTTP otherwise.
pub async fn serve_control(bind: &str, control: Arc<Control>, keys: ClusterKeys) {
    // Failover: once a second, give silent nodes' churches to live ones.
    let c = control.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let c = c.clone();
            match tokio::task::spawn_blocking(move || c.failover(now_ms())).await {
                Ok(Ok(0)) => {}
                Ok(Ok(n)) => tracing::warn!("moved {n} churches off servers that stopped checking in"),
                Ok(Err(e)) => tracing::error!("failover: {e:?}"),
                Err(e) => tracing::error!("failover: {e}"),
            }
        }
    });
    let app = control_app(control, keys);
    match crate::tls::tls_files_from_env() {
        Ok(Some(files)) => {
            let config = crate::tls::server_config(&files, true).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(2);
            });
            if files.ca.is_none() {
                tracing::warn!("control service TLS without CLUSTER_TLS_CA: clients are encrypted but not certificate-authenticated (HMAC still applies)");
            }
            let listener = crate::tls::TlsListener::bind(bind, config).await.unwrap_or_else(|e| {
                eprintln!("Failed to bind {bind}: {e}");
                std::process::exit(1);
            });
            tracing::info!("RoomLog control service listening on https://{bind}");
            axum::serve(listener, app).with_graceful_shutdown(crate::shutdown_signal()).await.expect("server error");
        }
        Ok(None) => {
            let listener = tokio::net::TcpListener::bind(bind).await.unwrap_or_else(|e| {
                eprintln!("Failed to bind {bind}: {e}");
                std::process::exit(1);
            });
            tracing::info!("RoomLog control service listening on http://{bind}");
            axum::serve(listener, app).with_graceful_shutdown(crate::shutdown_signal()).await.expect("server error");
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}

// ------------------------------------------------------------- the client

/// Talks to the control service (`CONTROL_URL`). Blocking: call from threads,
/// or `spawn_blocking`.
#[derive(Clone)]
pub struct ControlClient {
    base: String,
    identity: String,
    secret: String,
    agent: ureq::Agent,
}

impl ControlClient {
    pub fn new(base: &str, secret: String) -> ControlClient {
        Self::with_identity(base, "operator", secret)
    }

    /// Signs requests as `identity` (see `sign`). Plain HTTP agent; use
    /// `from_env_as` for TLS from the environment.
    pub fn with_identity(base: &str, identity: &str, secret: String) -> ControlClient {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(5))).http_status_as_error(false).build(),
        );
        ControlClient { base: base.trim_end_matches('/').to_string(), identity: identity.to_string(), secret, agent }
    }

    pub fn from_env() -> Result<ControlClient, String> {
        Self::from_env_as("operator")
    }

    /// `CONTROL_URL` + this process's `CLUSTER_SECRET`, calling as `identity`.
    /// Uses mTLS client settings from `CLUSTER_TLS_*` when configured.
    pub fn from_env_as(identity: &str) -> Result<ControlClient, String> {
        let base = std::env::var("CONTROL_URL").ok().filter(|v| !v.is_empty()).ok_or("Set CONTROL_URL (e.g. http://10.0.0.2:7070)")?;
        if base.starts_with("http://") && crate::tls::require_tls() {
            return Err("CLUSTER_REQUIRE_TLS=1 but CONTROL_URL is plain http://".into());
        }
        if base.starts_with("http://") {
            tracing::warn!(
                "CONTROL_URL is plain http://: signed but unencrypted cluster traffic. \
                 Keep control, nodes and routers on a private network or VPN, or set \
                 CLUSTER_TLS_* for mTLS — see docs/privacy/evidence-pack.md"
            );
        }
        let files = crate::tls::tls_files_from_env()?;
        let mut config = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(5))).http_status_as_error(false);
        if let Some(tls) = crate::tls::ureq_tls_config(files.as_ref())? {
            config = config.tls_config(tls);
        }
        let identity =
            std::env::var("CLUSTER_IDENTITY").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| identity.to_string());
        Ok(ControlClient {
            base: base.trim_end_matches('/').to_string(),
            identity,
            secret: secret_from_env()?,
            agent: ureq::Agent::new_with_config(config.build()),
        })
    }

    fn call<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Value>) -> Result<T, String> {
        let url = format!("{}{path}", self.base);
        let body_text = match (method, &body) {
            ("GET" | "DELETE", _) => String::new(),
            _ => body.unwrap_or(json!({})).to_string(),
        };
        let ts = unix_now();
        let sig = format!("sha256={}", sign(&self.secret, ts, method, path, body_text.as_bytes()));
        macro_rules! signed {
            ($req:expr) => {
                $req.header("x-roomlog-identity", &self.identity)
                    .header("x-roomlog-timestamp", ts.to_string())
                    .header("x-roomlog-signature", &sig)
            };
        }
        let resp = match method {
            "GET" => signed!(self.agent.get(&url)).call(),
            "DELETE" => signed!(self.agent.delete(&url)).call(),
            _ => signed!(self.agent.post(&url))
                .header(header::CONTENT_TYPE.as_str(), "application/json")
                .send(body_text),
        }
        .map_err(|e| format!("Can't reach the control service at {}: {e}", self.base))?;
        let status = resp.status().as_u16();
        let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"].as_str().map(String::from)).unwrap_or(text);
            return Err(if status == 404 { "Not found".into() } else { msg });
        }
        serde_json::from_str(&text).map_err(|e| format!("Unexpected reply from the control service: {e}"))
    }

    pub fn map(&self, since: i64) -> Result<MapUpdate, String> {
        self.call("GET", &format!("/control/map?since={since}"), None)
    }
    /// Returns the map's current version: the node must have caught up to it
    /// before relying on its lease.
    pub fn heartbeat(&self, node: &str, addr: &str) -> Result<i64, String> {
        self.call::<Value>("POST", "/control/heartbeat", Some(json!({ "node": node, "addr": addr })))
            .map(|v| v["version"].as_i64().unwrap_or(i64::MAX))
    }
    pub fn find(&self, slug: &str) -> Result<Option<ChurchEntry>, String> {
        match self.call("GET", &format!("/control/churches/by-slug/{slug}"), None) {
            Ok(c) => Ok(Some(c)),
            Err(e) if e == "Not found" => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn create(&self, slug: &str, name: &str) -> Result<ChurchEntry, String> {
        self.call("POST", "/control/churches", Some(json!({ "slug": slug, "name": name })))
    }
    pub fn activate(&self, id: i64) -> Result<ChurchEntry, String> {
        self.call("POST", &format!("/control/churches/{id}/activate"), None)
    }
    pub fn abandon(&self, id: i64) -> Result<(), String> {
        self.call::<Value>("POST", &format!("/control/churches/{id}/abandon"), None).map(|_| ())
    }
    pub fn set_suspended(&self, id: i64, suspended: bool) -> Result<ChurchEntry, String> {
        self.call("POST", &format!("/control/churches/{id}/{}", if suspended { "suspend" } else { "resume" }), None)
    }
    pub fn delete(&self, id: i64) -> Result<ChurchEntry, String> {
        self.call("DELETE", &format!("/control/churches/{id}"), None)
    }
    pub fn start_move(&self, id: i64, to: Option<&str>) -> Result<ChurchEntry, String> {
        self.call("POST", &format!("/control/churches/{id}/move"), Some(json!({ "to": to })))
    }
    pub fn released(&self, id: i64, node: &str, epoch: u64) -> Result<ChurchEntry, String> {
        self.call("POST", &format!("/control/churches/{id}/released"), Some(json!({ "node": node, "epoch": epoch })))
    }
    pub fn drain(&self, node: &str) -> Result<usize, String> {
        self.call::<Value>("POST", &format!("/control/nodes/{node}/drain"), None).map(|v| v["moving"].as_u64().unwrap_or(0) as usize)
    }
    pub fn undrain(&self, node: &str) -> Result<(), String> {
        self.call::<Value>("POST", &format!("/control/nodes/{node}/undrain"), None).map(|_| ())
    }
}
