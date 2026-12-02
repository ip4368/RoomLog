//! Abuse limits: per-client rate limits on login and the public forms.
//!
//! Token buckets kept in memory, per process: each key can make `burst`
//! requests at once, then gets one more every `every`. That's right for one
//! server; a cluster would want them shared, but RoomLog isn't there yet.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::api::AppState;

#[derive(Clone, Copy, Debug)]
pub struct Rule {
    pub burst: u32,
    pub every: Duration,
}

/// Logging in, and changing your own password (which checks the current one).
pub const LOGIN: Rule = Rule { burst: 10, every: Duration::from_secs(30) };
/// Failed logins for one username, from anywhere. Slows down guessing spread
/// over many addresses; the cost is that someone attacking an account can make
/// its owner wait too.
pub const LOGIN_FAILURES: Rule = Rule { burst: 10, every: Duration::from_secs(60) };
/// Submitting a public loan or booking request.
pub const SUBMIT: Rule = Rule { burst: 5, every: Duration::from_secs(6 * 60) };
/// Churches created per address (multi-church mode, when sign-up is open).
/// Only successful sign-ups count, so typos in the form don't lock anyone out.
pub const SIGNUP: Rule = Rule { burst: 3, every: Duration::from_secs(20 * 60) };
/// Sign-up attempts, successful or not.
pub const SIGNUP_ATTEMPTS: Rule = Rule { burst: 20, every: Duration::from_secs(30) };
/// Public availability checks: organisers click these a lot, bots more.
pub const CHECK: Rule = Rule { burst: 60, every: Duration::from_secs(2) };
/// Organiser status links (bearer tokens): viewing/cancelling by link.
/// Generous for a person refreshing, useless for guessing 32-char tokens.
pub const TOKEN: Rule = Rule { burst: 30, every: Duration::from_secs(30) };

/// Which limit applies to a request, if any. The name keys the bucket, so
/// routes sharing a name share a budget.
fn rule_for(method: &Method, path: &str) -> Option<(&'static str, Rule)> {
    match (method.as_str(), path) {
        ("POST", "/api/login" | "/api/login/mfa" | "/api/me/password") => Some(("login", LOGIN)),
        // Authenticated password re-entry: same pace, own bucket so confirming
        // for an export can't lock the account out of logging in.
        ("POST", "/api/me/step-up") => Some(("step-up", LOGIN)),
        ("POST", "/api/public/requests" | "/api/public/bookings") => Some(("submit", SUBMIT)),
        ("POST", "/api/platform/signup") => Some(("signup-attempts", SIGNUP_ATTEMPTS)),
        ("POST", "/api/public/check" | "/api/public/bookings/check") | ("GET", "/api/public/availability") => {
            Some(("check", CHECK))
        }
        // Anything under a status link: /api/public/{requests,bookings}/<token>[/...]
        _ if (path.starts_with("/api/public/requests/") || path.starts_with("/api/public/bookings/"))
            && matches!(method.as_str(), "GET" | "POST") =>
        {
            Some(("token", TOKEN))
        }
        _ => None,
    }
}

/// Above this many buckets, full ones (idle long enough to have refilled) are
/// dropped before adding another. The next sweep waits until the map has
/// doubled, so a flood of new clients costs O(1) per request on average.
const PRUNE_AT: usize = 10_000;
/// Never keep more than this many (about 20 MB). Reaching it means a flood from
/// very many addresses; the buckets are then cleared, briefly forgetting limits
/// rather than running out of memory.
const MAX_BUCKETS: usize = 200_000;

struct Bucket {
    tokens: f64,
    at: Instant,
    rule: Rule,
}

impl Bucket {
    fn refill(&mut self, now: Instant) {
        let earned = now.saturating_duration_since(self.at).as_secs_f64() / self.rule.every.as_secs_f64();
        self.tokens = (self.tokens + earned).min(f64::from(self.rule.burst));
        self.at = now;
    }
    fn wait(&self) -> Duration {
        self.rule.every.mul_f64((1.0 - self.tokens).max(0.0))
    }
}

#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<Buckets>,
}

#[derive(Default)]
struct Buckets {
    map: HashMap<String, Bucket>,
    /// Sweep again when the map reaches this size.
    next_prune: usize,
}

impl RateLimiter {
    /// Take one token, or say how long until one is available.
    pub fn check(&self, key: &str, rule: Rule) -> Result<(), Duration> {
        self.take(key, rule, Instant::now(), true)
    }

    /// Would `check` succeed? Doesn't take a token.
    pub fn peek(&self, key: &str, rule: Rule) -> Result<(), Duration> {
        self.take(key, rule, Instant::now(), false)
    }

    /// Take a token without checking (e.g. record a failed login).
    pub fn hit(&self, key: &str, rule: Rule) {
        let _ = self.take(key, rule, Instant::now(), true);
    }

    fn take(&self, key: &str, rule: Rule, now: Instant, consume: bool) -> Result<(), Duration> {
        let mut guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let buckets = &mut *guard;
        if buckets.map.len() >= buckets.next_prune.max(PRUNE_AT) && !buckets.map.contains_key(key) {
            buckets.map.retain(|_, b| {
                b.refill(now);
                b.tokens < f64::from(b.rule.burst)
            });
            if buckets.map.len() >= MAX_BUCKETS {
                tracing::warn!("rate limiter: {} clients being limited at once; starting afresh", buckets.map.len());
                buckets.map.clear();
            }
            buckets.next_prune = buckets.map.len() * 2;
        }
        let b = buckets.map.entry(key.to_string()).or_insert(Bucket { tokens: f64::from(rule.burst), at: now, rule });
        b.refill(now);
        if b.tokens < 1.0 {
            return Err(b.wait());
        }
        if consume {
            b.tokens -= 1.0;
        }
        Ok(())
    }
}

/// How `X-Forwarded-For` is treated when working out who a client is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustProxy {
    /// Believe it only from loopback or private addresses: a reverse proxy on
    /// the same machine or network (Caddy, a container network, a tunnel).
    Auto,
    Always,
    Never,
}

impl TrustProxy {
    pub fn from_env(v: Option<&str>) -> Result<Self, String> {
        match v.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            None | Some("" | "auto") => Ok(TrustProxy::Auto),
            Some("1" | "true" | "yes" | "always") => Ok(TrustProxy::Always),
            Some("0" | "false" | "no" | "never") => Ok(TrustProxy::Never),
            Some(other) => Err(format!("TRUST_PROXY must be auto, always or never, not {other:?}")),
        }
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local(IpAddr::V4(v4));
            }
            // Unique local (fc00::/7) and link-local (fe80::/10).
            v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// The address the nearest proxy saw: the last entry of `X-Forwarded-For`.
/// Earlier entries are whatever the client claimed, so they're ignored.
fn forwarded_for(headers: &HeaderMap) -> Option<IpAddr> {
    let last = headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).last()?;
    last.rsplit(',').next()?.trim().parse().ok()
}

/// Who is asking. IPv6 clients usually control a whole /64, so they're
/// counted per /64 rather than per address.
pub fn client_key(req: &Request, trust: TrustProxy) -> String {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let believe_header = match trust {
        TrustProxy::Always => true,
        TrustProxy::Never => false,
        TrustProxy::Auto => peer.is_none_or(is_local),
    };
    let ip = believe_header.then(|| forwarded_for(req.headers())).flatten().or(peer);
    match ip {
        Some(IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0).to_string() + "/64"
        }
        Some(IpAddr::V6(v6)) => v6.to_ipv4_mapped().map_or_else(String::new, |v4| v4.to_string()),
        Some(ip) => ip.to_string(),
        None => "unknown".into(),
    }
}

pub fn too_many(wait: Duration) -> Response {
    let secs = wait.as_secs().max(1);
    let when = if secs < 90 { format!("{secs} seconds") } else { format!("{} minutes", secs.div_ceil(60)) };
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": format!("Too many attempts. Please wait {when} and try again.") })),
    )
        .into_response();
    resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
    resp
}

/// Who is asking (see `client_key`), for handlers with limits of their own.
#[derive(Clone, Debug)]
pub struct Client(pub String);

/// Middleware: apply `rule_for` limits per client, and tell handlers who the
/// client is.
pub async fn limit(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let client = client_key(&req, st.trust_proxy);
    req.extensions_mut().insert(Client(client.clone()));
    if let Some((name, rule)) = rule_for(req.method(), req.uri().path()) {
        let key = format!("{name}:{client}");
        if let Err(wait) = st.limiter.check(&key, rule) {
            tracing::warn!(limit = name, client = %key, "rate limited");
            return too_many(wait);
        }
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[test]
    fn bucket_bursts_then_refills() {
        let l = RateLimiter::default();
        let rule = Rule { burst: 3, every: Duration::from_secs(10) };
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(l.take("k", rule, t0, true).is_ok());
        }
        let wait = l.take("k", rule, t0, true).unwrap_err();
        assert_eq!(wait.as_secs(), 10);
        assert!(l.take("other", rule, t0, true).is_ok(), "keys are independent");
        assert!(l.take("k", rule, t0 + Duration::from_secs(5), true).is_err());
        assert!(l.take("k", rule, t0 + Duration::from_secs(10), true).is_ok());
        assert!(l.take("k", rule, t0 + Duration::from_secs(10), true).is_err());
    }

    #[test]
    fn peek_does_not_consume() {
        let l = RateLimiter::default();
        let rule = Rule { burst: 1, every: Duration::from_secs(60) };
        let t0 = Instant::now();
        assert!(l.take("k", rule, t0, false).is_ok());
        assert!(l.take("k", rule, t0, false).is_ok());
        assert!(l.take("k", rule, t0, true).is_ok());
        assert!(l.take("k", rule, t0, false).is_err());
    }

    #[test]
    fn full_buckets_are_pruned() {
        let l = RateLimiter::default();
        let rule = Rule { burst: 1, every: Duration::from_secs(1) };
        let t0 = Instant::now();
        for i in 0..PRUNE_AT {
            let _ = l.take(&i.to_string(), rule, t0, true);
        }
        let _ = l.take("new", rule, t0 + Duration::from_secs(5), true);
        assert_eq!(l.buckets.lock().unwrap().map.len(), 1);
    }

    #[test]
    fn a_flood_of_new_clients_sweeps_rarely() {
        let l = RateLimiter::default();
        let rule = Rule { burst: 5, every: Duration::from_secs(3600) };
        let t0 = Instant::now();
        // None of these refill in time, so a sweep frees nothing...
        for i in 0..PRUNE_AT {
            let _ = l.take(&i.to_string(), rule, t0, true);
        }
        let _ = l.take("one more", rule, t0, true);
        // ...and the next one waits until the map has doubled.
        assert_eq!(l.buckets.lock().unwrap().next_prune, 2 * PRUNE_AT);
        let _ = l.take("and another", rule, t0, true);
        assert_eq!(l.buckets.lock().unwrap().map.len(), PRUNE_AT + 2);
    }

    fn req(peer: Option<&str>, xff: Option<&str>) -> Request {
        let mut r = Request::builder().uri("/");
        if let Some(x) = xff {
            r = r.header("x-forwarded-for", x);
        }
        let mut r = r.body(Body::empty()).unwrap();
        if let Some(p) = peer {
            r.extensions_mut().insert(ConnectInfo(p.parse::<SocketAddr>().unwrap()));
        }
        r
    }

    #[test]
    fn client_key_trusts_forwarded_for_only_from_proxies() {
        use TrustProxy::*;
        // Behind a local proxy: the last X-Forwarded-For hop, not the spoofable first one.
        assert_eq!(client_key(&req(Some("127.0.0.1:1"), Some("6.6.6.6, 1.2.3.4")), Auto), "1.2.3.4");
        assert_eq!(client_key(&req(Some("172.18.0.2:1"), Some("1.2.3.4")), Auto), "1.2.3.4");
        // Straight from the internet: the header is ignored.
        assert_eq!(client_key(&req(Some("9.9.9.9:1"), Some("1.2.3.4")), Auto), "9.9.9.9");
        assert_eq!(client_key(&req(Some("9.9.9.9:1"), Some("1.2.3.4")), Always), "1.2.3.4");
        assert_eq!(client_key(&req(Some("127.0.0.1:1"), Some("1.2.3.4")), Never), "127.0.0.1");
        // No header: the peer.
        assert_eq!(client_key(&req(Some("127.0.0.1:1"), None), Auto), "127.0.0.1");
        // IPv6 per /64; IPv4-mapped addresses as IPv4.
        assert_eq!(client_key(&req(Some("[2001:db8:1:2:3:4:5:6]:1"), None), Auto), "2001:db8:1:2::/64");
        assert_eq!(client_key(&req(Some("[::ffff:9.9.9.9]:1"), None), Auto), "9.9.9.9");
        assert_eq!(client_key(&req(None, None), Auto), "unknown");
    }

    #[test]
    fn status_links_are_rate_limited() {
        let m = |s: &str| Method::from_bytes(s.as_bytes()).unwrap();
        assert_eq!(rule_for(&m("GET"), "/api/public/requests/abc123").map(|r| r.0), Some("token"));
        assert_eq!(rule_for(&m("POST"), "/api/public/bookings/abc123/cancel").map(|r| r.0), Some("token"));
        assert_eq!(rule_for(&m("POST"), "/api/public/bookings/abc123/preferences").map(|r| r.0), Some("token"));
        // Exact routes keep their own (stricter/different) budgets.
        assert_eq!(rule_for(&m("POST"), "/api/public/bookings").map(|r| r.0), Some("submit"));
        assert_eq!(rule_for(&m("POST"), "/api/public/bookings/check").map(|r| r.0), Some("check"));
        assert!(rule_for(&m("GET"), "/api/public/rooms").is_none());
    }

    #[test]
    fn trust_proxy_parses() {
        assert_eq!(TrustProxy::from_env(None), Ok(TrustProxy::Auto));
        assert_eq!(TrustProxy::from_env(Some("never")), Ok(TrustProxy::Never));
        assert_eq!(TrustProxy::from_env(Some("1")), Ok(TrustProxy::Always));
        assert!(TrustProxy::from_env(Some("maybe")).is_err());
    }
}
