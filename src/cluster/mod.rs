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
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use control::{ChurchEntry, Control, MapUpdate, now_ms};

/// `CLUSTER_SECRET`: shared by the control service, nodes, routers and admin
/// commands. Required, and long enough not to guess.
pub fn secret_from_env() -> Result<String, String> {
    let s = std::env::var("CLUSTER_SECRET").unwrap_or_default();
    if s.len() < 24 {
        return Err("Set CLUSTER_SECRET to the same random string (24+ characters) on every RoomLog server".into());
    }
    Ok(s)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ------------------------------------------------------------ the service

#[derive(Clone)]
struct ControlState {
    control: Arc<Control>,
    secret: Arc<String>,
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

async fn authorized(State(st): State<ControlState>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| same(t.as_bytes(), st.secret.as_bytes()));
    if !ok {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Wrong or missing CLUSTER_SECRET" }))).into_response();
    }
    next.run(req).await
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

pub fn control_app(control: Arc<Control>, secret: String) -> Router {
    let st = ControlState { control, secret: Arc::new(secret) };
    let api =
        Router::new()
            .route(
                "/control/map",
                get(|State(st): State<ControlState>, Query(q): Query<Since>| async move { reply(st.control.map(q.since, now_ms())) }),
            )
            .route(
                "/control/heartbeat",
                post(|State(st): State<ControlState>, Json(b): Json<Heartbeat>| async move {
                    reply(st.control.heartbeat(&b.node, &b.addr, now_ms()))
                }),
            )
            .route(
                "/control/churches",
                post(|State(st): State<ControlState>, Json(b): Json<NewChurch>| async move {
                    reply(st.control.create(&b.slug, &b.name, now_ms()))
                }),
            )
            .route(
                "/control/churches/by-slug/{slug}",
                get(|State(st): State<ControlState>, Path(slug): Path<String>| async move { reply(st.control.find(&slug)) }),
            )
            .route(
                "/control/churches/{id}",
                delete(
                    |State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.delete_at(id, now_ms(), false)) },
                ),
            )
            .route(
                "/control/churches/{id}/close",
                post(|State(st): State<ControlState>, Path(id): Path<i64>| async move {
                    reply(st.control.close(id, now_ms()).map(|at| json!({ "delete_after_ms": at })))
                }),
            )
            .route(
                "/control/churches/{id}/activate",
                post(|State(st): State<ControlState>, Path(id): Path<i64>| async move { reply(st.control.activate(id)) }),
            )
            .route(
                "/control/churches/{id}/abandon",
                post(|State(st): State<ControlState>, Path(id): Path<i64>| async move {
                    reply(st.control.abandon(id).map(|()| json!({ "ok": true })))
                }),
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
                post(|State(st): State<ControlState>, Path(id): Path<String>| async move {
                    reply(st.control.undrain(&id).map(|()| json!({ "ok": true })))
                }),
            )
            .route_layer(middleware::from_fn(crate::on_blocking_pool))
            .route_layer(middleware::from_fn_with_state(st.clone(), authorized));
    api.route("/healthz", get(|| async { "ok" })).with_state(st)
}

/// Hourly: deletes churches whose closing period is over, and removes deleted
/// churches' copies from the replica storage once their grace period is over
/// (docs/gdpr-plan.md, B6, B7). Nodes drop their files when a church leaves.
fn lifecycle_sweep(control: &Control, replicator: Option<&crate::replica::Replicator>) -> Result<(), String> {
    let now = now_ms();
    for id in control.lifecycle_due(now).map_err(|e| format!("{e:?}"))?.0 {
        control.delete_at(id, now, true).map_err(|e| format!("{e:?}"))?;
        tracing::info!(church = id, "deleted a church that closed itself");
    }
    // Including the ones just deleted.
    for id in control.lifecycle_due(now).map_err(|e| format!("{e:?}"))?.1 {
        if let Some(rep) = replicator {
            let n = rep.delete_all(&crate::tenancy::replica_name(id))?;
            tracing::info!(church = id, copies = n, "removed a deleted church's copies");
        }
        control.purged(id).map_err(|e| format!("{e:?}"))?;
    }
    Ok(())
}

/// Runs the control service until Ctrl-C or SIGTERM.
pub async fn serve_control(bind: &str, control: Arc<Control>, secret: String, replicator: Option<Arc<crate::replica::Replicator>>) {
    let c = control.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let (c, rep) = (c.clone(), replicator.clone());
            match tokio::task::spawn_blocking(move || lifecycle_sweep(&c, rep.as_deref())).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::error!("removing deleted churches: {e}"),
                Err(e) => tracing::error!("removing deleted churches: {e}"),
            }
        }
    });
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
    let listener = tokio::net::TcpListener::bind(bind).await.unwrap_or_else(|e| {
        eprintln!("Failed to bind {bind}: {e}");
        std::process::exit(1);
    });
    tracing::info!("RoomLog control service listening on http://{bind}");
    axum::serve(listener, control_app(control, secret)).with_graceful_shutdown(crate::shutdown_signal()).await.expect("server error");
}

// ------------------------------------------------------------- the client

/// Talks to the control service (`CONTROL_URL`). Blocking: call from threads,
/// or `spawn_blocking`.
#[derive(Clone)]
pub struct ControlClient {
    base: String,
    secret: String,
    agent: ureq::Agent,
}

impl ControlClient {
    pub fn new(base: &str, secret: String) -> ControlClient {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(5))).http_status_as_error(false).build(),
        );
        ControlClient { base: base.trim_end_matches('/').to_string(), secret, agent }
    }

    pub fn from_env() -> Result<ControlClient, String> {
        let base = std::env::var("CONTROL_URL").ok().filter(|v| !v.is_empty()).ok_or("Set CONTROL_URL (e.g. http://10.0.0.2:7070)")?;
        Ok(ControlClient::new(&base, secret_from_env()?))
    }

    fn call<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Value>) -> Result<T, String> {
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {}", self.secret);
        let resp = match (method, body) {
            ("GET", _) => self.agent.get(&url).header(header::AUTHORIZATION.as_str(), &auth).call(),
            ("DELETE", _) => self.agent.delete(&url).header(header::AUTHORIZATION.as_str(), &auth).call(),
            (_, body) => self
                .agent
                .post(&url)
                .header(header::AUTHORIZATION.as_str(), &auth)
                .header(header::CONTENT_TYPE.as_str(), "application/json")
                .send(body.unwrap_or(json!({})).to_string()),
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
    /// The church's admin closes it. Returns when it will be deleted (unix ms).
    pub fn close(&self, id: i64) -> Result<i64, String> {
        self.call::<Value>("POST", &format!("/control/churches/{id}/close"), None)
            .map(|v| v["delete_after_ms"].as_i64().unwrap_or_default())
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
