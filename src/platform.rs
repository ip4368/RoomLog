//! The main domain in multi-church mode (`BASE_DOMAIN` itself): information,
//! and sign-up when it's open (`SIGNUP=open`). Everywhere else these routes
//! don't exist.

use axum::Extension;
use axum::extract::{FromRequestParts, Query, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, ApiResult, AppState, required};
use crate::auth::{self, Role};
use crate::tenancy::{Site, check_slug, request_host};
use crate::{db, demo, limits};

/// Extractor: the request is for the main domain of a multi-church server.
struct OnPlatform;

impl FromRequestParts<AppState> for OnPlatform {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        state.store.platform().ok_or_else(ApiError::not_found)?;
        match state.store.site(request_host(parts)) {
            Site::Platform => Ok(OnPlatform),
            _ => Err(ApiError::not_found()),
        }
    }
}

async fn info(_: OnPlatform, State(st): State<AppState>) -> ApiResult<Value> {
    let (base_domain, signup_open) = st.store.platform().ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({
        "base_domain": base_domain,
        "signup_open": signup_open,
        "operator": crate::privacy::operator_links(),
        "terms_version": crate::privacy::terms_version(),
    })))
}

#[derive(Deserialize)]
struct SignupIn {
    church_name: String,
    address: String,
    your_name: String,
    username: String,
    #[serde(default)]
    email: String,
    password: String,
    #[serde(default)]
    time_zone: String,
    #[serde(default)]
    demo: bool,
    /// Accepts the terms of service and the data processing agreement for the church.
    #[serde(default)]
    accept_terms: bool,
}

async fn signup(
    _: OnPlatform,
    State(st): State<AppState>,
    Extension(client): Extension<limits::Client>,
    headers: axum::http::HeaderMap,
    Json(b): Json<SignupIn>,
) -> ApiResult<Value> {
    let (base_domain, signup_open) = st.store.platform().ok_or_else(ApiError::not_found)?;
    if !signup_open {
        return Err(ApiError::forbidden("New churches are set up by the administrator of this server"));
    }
    // Check everything a person can fix before creating anything.
    let church_name = required(&b.church_name, "Church name")?;
    let address = b.address.trim().to_ascii_lowercase();
    check_slug(&address).map_err(ApiError::bad)?;
    let your_name = required(&b.your_name, "Your name")?;
    // Also the church's data-protection contact, which the operator needs (e.g. about a breach).
    let email = required(&b.email, "Email")?;
    if !email.contains('@') {
        return Err(ApiError::bad("The email address doesn't look right"));
    }
    if !b.accept_terms {
        return Err(ApiError::bad("Please accept the terms of service and the data processing agreement"));
    }
    db::parse_time_zone(&b.time_zone).map_err(ApiError::bad)?;
    auth::check_new_account(&b.username, &b.password)?;
    if st.store.address_taken(&address)? {
        return Err(ApiError::conflict(format!("{address}.{base_domain} is already taken"), None));
    }
    let created_key = format!("signup:{}", client.0);
    if let Err(wait) = st.limiter.peek(&created_key, limits::SIGNUP) {
        let mins = wait.as_secs().div_ceil(60);
        return Err(ApiError::too_many(format!("You've set up several churches already. Please wait {mins} minutes.")));
    }

    let password_hash = auth::hash_password(&b.password);
    let created = st.store.create_church(&address, &church_name, |conn| {
        auth::insert_user(conn, &b.username, &your_name, &email, &password_hash, &[Role::Admin]).map_err(|e| e.to_string())?;
        db::set_setting(conn, "time_zone", b.time_zone.trim()).map_err(|e| e.to_string())?;
        db::set_setting(conn, "dp_contact_email", &email).map_err(|e| e.to_string())?;
        crate::privacy::accept_terms(conn, &format!("{your_name} ({}) at sign-up", b.username.trim())).map_err(|e| e.to_string())?;
        if b.demo {
            demo::seed(conn).map_err(|e| e.to_string())?;
        }
        Ok(())
    });
    let (id, slug) = match created {
        Ok(created) => created,
        // Someone took it in the meantime.
        Err(e) if e.contains("already taken") => return Err(ApiError::conflict(e, None)),
        Err(e) => {
            tracing::error!(address, "sign-up failed: {e}");
            return Err(ApiError::unavailable("Sorry, something went wrong setting up your church. Please try again."));
        }
    };
    st.limiter.hit(&created_key, limits::SIGNUP);
    tracing::info!(address = slug, church = id, "new church signed up");
    // The church's host as the visitor sees it: same port as this page.
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let port = host.rsplit_once(':').map(|(_, p)| format!(":{p}")).unwrap_or_default();
    Ok(Json(json!({ "address": slug, "host": format!("{slug}.{base_domain}{port}") })))
}

#[derive(Deserialize)]
struct TlsQuery {
    domain: String,
}

/// For Caddy's on-demand TLS (`ask`): is this a host name we serve, so it's
/// worth getting a certificate for? Stops anyone making us request
/// certificates for made-up subdomains.
async fn tls_check(State(st): State<AppState>, Query(q): Query<TlsQuery>) -> Result<&'static str, ApiError> {
    st.store.platform().ok_or_else(ApiError::not_found)?;
    match st.store.site(&q.domain) {
        Site::Platform => Ok("ok"),
        Site::Church(slug) if st.store.serves_address(&slug)? => Ok("ok"),
        _ => Err(ApiError::not_found()),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/platform/info", get(info))
        .route("/api/platform/signup", post(signup))
        .route("/api/platform/tls-check", get(tls_check))
}
