//! End-to-end API tests through the real router with an in-memory database.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::{Datelike, Duration, Local, NaiveDate, Weekday};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::auth::{self, Role};
use crate::{api, app, db};

struct Client {
    app: Router,
    cookie: Option<String>,
    /// Sent as `Host` (multi-church mode).
    host: Option<String>,
}

impl Client {
    /// A fresh system with one admin account (`admin` / `correct horse`).
    fn new() -> Self {
        let conn = db::open(":memory:").unwrap();
        auth::create_user(&conn, "admin", "Admin", "correct horse", &[Role::Admin]).unwrap();
        Client { app: app(api::AppState::new(conn, false)), cookie: None, host: None }
    }

    /// Another session against the same system (e.g. a second staff member).
    fn same_system(&self) -> Self {
        Client { app: self.app.clone(), cookie: None, host: self.host.clone() }
    }

    async fn login(&mut self, username: &str, password: &str) {
        self.ok("POST", "/api/login", Some(json!({"username": username, "password": password}))).await;
    }

    async fn login_admin(&mut self) {
        self.login("admin", "correct horse").await;
    }

    async fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, v) = self.call_with(method, path, body, &[]).await;
        (status, v)
    }

    /// `call` with extra request headers, also returning the response headers.
    async fn call_with(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, header::HeaderMap, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(h) = &self.host {
            req = req.header(header::HOST, h);
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, c);
        }
        let req = match body {
            Some(b) => req.header(header::CONTENT_TYPE, "application/json").body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        if let Some(sc) = resp.headers().get(header::SET_COOKIE) {
            self.cookie = Some(sc.to_str().unwrap().split(';').next().unwrap().to_string());
        }
        let resp_headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, resp_headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn ok(&mut self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method, path, body).await;
        assert!(s.is_success(), "{method} {path} -> {s}: {v}");
        v
    }

    /// Like `call_with`, but returns the body as text (for non-JSON responses).
    async fn call_text(&mut self, method: &str, path: &str, headers: &[(&str, &str)]) -> (StatusCode, header::HeaderMap, String) {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(h) = &self.host {
            req = req.header(header::HOST, h);
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, c);
        }
        let req = req.body(Body::empty()).unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let resp_headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, resp_headers, String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Backups the upgrade made of the database at `path`.
fn backups_of(path: &std::path::Path) -> Vec<std::path::PathBuf> {
    let prefix = format!("{}.v", path.file_name().unwrap().to_str().unwrap());
    std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(&prefix))
        .collect()
}

/// Removes a test database and any backups of it.
fn remove_db(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    for b in backups_of(path) {
        let _ = std::fs::remove_file(b);
    }
}

fn next_sunday() -> NaiveDate {
    let mut d = Local::now().date_naive() + Duration::days(1);
    while d.weekday() != Weekday::Sun {
        d += Duration::days(1);
    }
    d
}

#[tokio::test]
async fn admin_endpoints_require_login() {
    let mut c = Client::new();
    let (s, _) = c.call("GET", "/api/rooms", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = c.call("POST", "/api/login", Some(json!({"username": "admin", "password": "nope"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = c.call("POST", "/api/login", Some(json!({"username": "nobody", "password": "correct horse"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    c.login_admin().await;
    c.ok("GET", "/api/rooms", None).await;
    // Public endpoints and the SPA shell work without a session.
    let mut anon = Client::new();
    anon.ok("GET", "/api/public/catalog", None).await;
    let (s, _) = anon.call("GET", "/request", None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn full_loan_workflow_with_negotiation() {
    let mut c = Client::new();
    c.login_admin().await;

    let hall = c.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let youth = c.ok("POST", "/api/rooms", Some(json!({"name": "Youth Room"}))).await["id"].as_i64().unwrap();
    let mic = c.ok("POST", "/api/equipment", Some(json!({"name": "SM58", "category": "Mics"}))).await["id"].as_i64().unwrap();
    let fixed =
        c.ok("POST", "/api/equipment", Some(json!({"name": "Installed projector", "lendable": false}))).await["id"].as_i64().unwrap();
    c.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 6}))).await;
    c.ok("PUT", "/api/stock", Some(json!({"room_id": youth, "type_id": mic, "quantity": 2}))).await;
    c.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": fixed, "quantity": 1}))).await;
    let group =
        c.ok("POST", "/api/groups", Some(json!({"name": "Sunday Team", "contact_name": "Sam", "contact_phone": "0400"}))).await["id"]
            .as_i64()
            .unwrap();
    let sunday = next_sunday();
    let event = c
        .ok(
            "POST",
            "/api/events",
            Some(json!({
                "title": "Morning Service", "room_id": hall, "group_id": group,
                "start_date": sunday.format("%Y-%m-%d").to_string(), "start_time": "09:00",
                "duration_minutes": 180, "recurrence": "weekly", "interval_weeks": 1,
                "needs": [{"type_id": mic, "quantity": 5}]
            })),
        )
        .await["id"]
        .as_i64()
        .unwrap();

    // Non-lendable equipment is hidden from the public catalog and rejected.
    let catalog = c.ok("GET", "/api/public/catalog", None).await;
    assert_eq!(catalog["models"].as_array().unwrap().len(), 1);

    let sat = sunday - Duration::days(1);
    let pickup = format!("{}T10:00", sat.format("%Y-%m-%d"));
    let ret = format!("{}T20:00", sunday.format("%Y-%m-%d"));
    let (s, _) = c
        .call(
            "POST",
            "/api/public/check",
            Some(json!({"pickup_at": pickup, "return_at": ret, "items": [{"type_id": fixed, "quantity": 1}]})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Over the weekend: hall can spare 1, youth 2 → 3 available, organiser wants 4.
    let created = c
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({
                "organiser_name": "Pat", "email": "pat@example.org", "event_name": "Camp",
                "pickup_at": pickup, "return_at": ret, "items": [{"type_id": mic, "quantity": 4}]
            })),
        )
        .await;
    assert_eq!(created["check"]["fully_available"], false);
    assert_eq!(created["check"]["items"][0]["available"], 3);
    let token = created["token"].as_str().unwrap().to_string();

    let loans = c.ok("GET", "/api/loans?status=pending", None).await;
    let loan_id = loans[0]["id"].as_i64().unwrap();
    let detail = c.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    let item = &detail["evaluation"]["items"][0];
    assert_eq!(item["shortfall"], 1);
    let ask = &item["resolutions"][0]["asks"][0];
    assert_eq!(ask["event_id"], event);
    assert_eq!(ask["group_id"], group);
    assert_eq!(ask["normally"], 5);
    assert_eq!(ask["reduce_to"], 4);
    // Contact details are visible to the admin…
    assert_eq!(detail["refs"]["groups"][group.to_string()]["contact_name"], "Sam");

    // …but never to the organiser.
    let status = c.ok("GET", &format!("/api/public/requests/{token}"), None).await;
    assert_eq!(status["status"], "pending");
    assert!(!status.to_string().contains("Sam"));

    // Approving without resolving the shortage needs an explicit force.
    let (s, _) = c.call("POST", &format!("/api/loans/{loan_id}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Sam agrees to manage with 4 that Sunday.
    c.ok(
        "POST",
        "/api/overrides",
        Some(json!({
            "event_id": event, "occurrence_start": ask["start"], "type_id": mic,
            "quantity": 4, "loan_id": loan_id
        })),
    )
    .await;
    let detail = c.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["evaluation"]["fully_available"], true);

    c.ok("POST", &format!("/api/loans/{loan_id}/approve"), Some(json!({"message": "See you Saturday"}))).await;
    let status = c.ok("GET", &format!("/api/public/requests/{token}"), None).await;
    assert_eq!(status["status"], "approved");
    assert_eq!(status["message"], "See you Saturday");
    let collected_total: i64 = status["collection"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["items"].as_array().unwrap().iter().map(|i| i["quantity"].as_i64().unwrap()))
        .sum();
    assert_eq!(collected_total, 4);

    // A second organiser for the same weekend finds nothing left.
    let check = c
        .ok("POST", "/api/public/check", Some(json!({"pickup_at": pickup, "return_at": ret, "items": [{"type_id": mic, "quantity": 1}]})))
        .await;
    assert_eq!(check["items"][0]["available"], 0);

    // Cancelling releases both the equipment and the group's agreement.
    c.ok("POST", &format!("/api/public/requests/{token}/cancel"), None).await;
    let check = c
        .ok("POST", "/api/public/check", Some(json!({"pickup_at": pickup, "return_at": ret, "items": [{"type_id": mic, "quantity": 4}]})))
        .await;
    assert_eq!(check["items"][0]["available"], 3);
    let detail = c.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["agreed_overrides"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn invalid_transitions_and_input_are_rejected() {
    let mut c = Client::new();
    c.login_admin().await;
    let room = c.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let mic = c.ok("POST", "/api/equipment", Some(json!({"name": "Mic"}))).await["id"].as_i64().unwrap();
    c.ok("PUT", "/api/stock", Some(json!({"room_id": room, "type_id": mic, "quantity": 2}))).await;

    let (s, v) = c.call("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    let (s, _) = c
        .call(
            "POST",
            "/api/public/requests",
            Some(json!({
                "organiser_name": "Pat", "email": "p@x", "event_name": "E",
                "pickup_at": "2030-01-02T10:00", "return_at": "2030-01-01T10:00",
                "items": [{"type_id": mic, "quantity": 1}]
            })),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, _) = c
        .call(
            "POST",
            "/api/public/requests",
            Some(json!({
                "organiser_name": "Pat", "event_name": "E",
                "pickup_at": "2030-01-01T10:00", "return_at": "2030-01-02T10:00",
                "items": [{"type_id": mic, "quantity": 1}]
            })),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "contact details are required");

    let id = c
        .ok(
            "POST",
            "/api/loans",
            Some(json!({
                "organiser_name": "Pat", "pickup_at": "2030-01-01T10:00", "return_at": "2030-01-02T10:00",
                "items": [{"type_id": mic, "quantity": 1}]
            })),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let (s, _) = c.call("POST", &format!("/api/loans/{id}/status"), Some(json!({"status": "returned"}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    c.ok("POST", &format!("/api/loans/{id}/approve"), Some(json!({}))).await;
    c.ok("POST", &format!("/api/loans/{id}/status"), Some(json!({"status": "collected"}))).await;
    c.ok("POST", &format!("/api/loans/{id}/status"), Some(json!({"status": "returned"}))).await;

    // Equipment can't be deleted out from under an open request.
    c.ok(
        "POST",
        "/api/loans",
        Some(json!({
            "organiser_name": "Q", "pickup_at": "2030-02-01T10:00", "return_at": "2030-02-02T10:00",
            "items": [{"type_id": mic, "quantity": 1}]
        })),
    )
    .await;
    let (s, _) = c.call("DELETE", &format!("/api/equipment/{mic}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[test]
fn demo_seed_loads() {
    let conn = db::open(":memory:").unwrap();
    assert!(crate::demo::seed(&conn).unwrap());
    assert!(!crate::demo::seed(&conn).unwrap());
    let events = db::load_events(&conn).unwrap();
    assert_eq!(events.len(), 7, "six church events plus one approved booking");
    let bookings: i64 = conn.query_row("SELECT COUNT(*) FROM bookings", [], |r| r.get(0)).unwrap();
    assert_eq!(bookings, 2);
}

#[tokio::test]
async fn staff_roles_are_enforced() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let room = admin.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "Mic"}))).await["id"].as_i64().unwrap();
    let office_id = admin
        .ok(
            "POST",
            "/api/users",
            Some(json!({"username": "office", "display_name": "Olive Office", "roles": ["bookings"], "password": "office-pass"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    admin
        .ok(
            "POST",
            "/api/users",
            Some(json!({"username": "sound", "display_name": "Sam Sound", "roles": ["av"], "password": "sound-pass"})),
        )
        .await;
    let (s, _) =
        admin.call("POST", "/api/users", Some(json!({"username": "x", "display_name": "X", "roles": [], "password": "long-enough"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "an account needs a role");

    let mut av = admin.same_system();
    av.login("sound", "sound-pass").await;
    let me = av.ok("GET", "/api/me", None).await;
    assert_eq!(me["roles"], json!(["av"]));
    av.ok("PUT", "/api/stock", Some(json!({"room_id": room, "type_id": mic, "quantity": 2}))).await;
    let (s, _) = av.call("GET", "/api/users", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    let mut office = admin.same_system();
    office.login("OFFICE", "office-pass").await; // usernames are case-insensitive
    let (s, v) = office.call("PUT", "/api/stock", Some(json!({"room_id": room, "type_id": mic, "quantity": 5}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    office.ok("GET", "/api/stock", None).await; // can still see everything
    office.ok("POST", "/api/groups", Some(json!({"name": "Choir"}))).await; // shared reference data
    let loan = av
        .ok(
            "POST",
            "/api/loans",
            Some(json!({"organiser_name": "Pat", "pickup_at": "2030-01-01T10:00", "return_at": "2030-01-02T10:00",
                        "items": [{"type_id": mic, "quantity": 1}]})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let (s, _) = office.call("POST", &format!("/api/loans/{loan}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    av.ok("POST", &format!("/api/loans/{loan}/approve"), Some(json!({}))).await;
    let detail = av.ok("GET", &format!("/api/loans/{loan}"), None).await;
    assert_eq!(detail["loan"]["decided_by"], "Sam Sound");

    // Changing your own password keeps you logged in and the old password stops working.
    let (s, _) =
        office.call("POST", "/api/me/password", Some(json!({"current_password": "wrong", "new_password": "new-office-pass"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    office.ok("POST", "/api/me/password", Some(json!({"current_password": "office-pass", "new_password": "new-office-pass"}))).await;
    office.ok("GET", "/api/me", None).await;
    let mut again = admin.same_system();
    let (s, _) = again.call("POST", "/api/login", Some(json!({"username": "office", "password": "office-pass"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Disabling an account ends its sessions and blocks login.
    admin
        .ok(
            "PUT",
            &format!("/api/users/{office_id}"),
            Some(json!({"username": "office", "display_name": "Olive Office", "roles": ["bookings"], "active": false})),
        )
        .await;
    let (s, _) = office.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = again.call("POST", "/api/login", Some(json!({"username": "office", "password": "new-office-pass"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // The last admin can't remove their own admin role, disable or delete themselves.
    let me = admin.ok("GET", "/api/me", None).await;
    let admin_id = me["id"].as_i64().unwrap();
    let (s, _) = admin
        .call("PUT", &format!("/api/users/{admin_id}"), Some(json!({"username": "admin", "display_name": "Admin", "roles": ["av"]})))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = admin.call("DELETE", &format!("/api/users/{admin_id}"), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[test]
fn migrations_upgrade_a_pre_accounts_database() {
    // A database from before staff accounts: old sessions table, user_version 0.
    let path = std::env::temp_dir().join(format!("roomlog-migrate-{}.db", std::process::id()));
    remove_db(&path);
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (token TEXT PRIMARY KEY, expires_at TEXT NOT NULL);
             INSERT INTO sessions VALUES ('old', '2099-01-01T00:00:00');
             CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, notes TEXT NOT NULL DEFAULT '');
             INSERT INTO rooms(name) VALUES ('Main Hall');",
        )
        .unwrap();
    }
    let conn = db::open(path.to_str().unwrap()).unwrap();
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert!(version >= 1);
    let rooms: i64 = conn.query_row("SELECT COUNT(*) FROM rooms", [], |r| r.get(0)).unwrap();
    assert_eq!(rooms, 1, "existing data is kept");
    assert_eq!(auth::user_count(&conn).unwrap(), 0);
    drop(conn);
    assert_eq!(backups_of(&path).len(), 1, "the old database was copied before upgrading");
    // Re-opening is a no-op, and makes no further backups.
    db::open(path.to_str().unwrap()).unwrap();
    assert_eq!(backups_of(&path).len(), 1);
    remove_db(&path);
}

fn at(d: NaiveDate, hm: &str) -> String {
    format!("{}T{hm}", d.format("%Y-%m-%d"))
}

#[tokio::test]
async fn room_booking_workflow() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall", "capacity": 200}))).await["id"].as_i64().unwrap();
    let store = admin.ok("POST", "/api/rooms", Some(json!({"name": "AV Store", "bookable": false}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58", "category": "Mics"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 4}))).await;
    for (u, n, r) in [("office", "Olive Office", "bookings"), ("sound", "Sam Sound", "av")] {
        admin.ok("POST", "/api/users", Some(json!({"username": u, "display_name": n, "roles": [r], "password": "password1"}))).await;
    }
    let mut office = admin.same_system();
    office.login("office", "password1").await;
    let mut av = admin.same_system();
    av.login("sound", "password1").await;
    let mut public = admin.same_system();

    let sunday = next_sunday();
    let tuesday = sunday + Duration::days(2);
    let saturday = sunday + Duration::days(6);
    admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Sunday Service", "room_id": hall, "group_id": null, "start_date": sunday.to_string(),
                        "start_time": "09:00", "duration_minutes": 180, "recurrence": "weekly",
                        "needs": [{"type_id": mic, "quantity": 2}]})),
        )
        .await;

    // Only bookable rooms are offered, with the equipment that lives there.
    let rooms = public.ok("GET", "/api/public/rooms", None).await;
    assert_eq!(rooms.as_array().unwrap().len(), 1);
    assert_eq!(rooms[0]["equipment"][0]["quantity"], 4);

    // Exact time boundaries: overlapping clashes, back-to-back doesn't.
    let slot = |start: String, end: String| json!({"room_id": hall, "start_at": start, "end_at": end});
    let check = public.ok("POST", "/api/public/bookings/check", Some(slot(at(sunday, "11:00"), at(sunday, "13:00")))).await;
    assert_eq!(check["clashes"][0]["with"][0]["title"], "Sunday Service", "church events are shown by name");
    let check = public.ok("POST", "/api/public/bookings/check", Some(slot(at(sunday, "12:00"), at(sunday, "14:00")))).await;
    assert_eq!(check["clashes"].as_array().unwrap().len(), 0);

    let request = |room: i64, title: &str, start: String, end: String, extra: Value| {
        let mut b = json!({"room_id": room, "title": title, "organiser_name": "Casey", "organisation": "Community Choir",
                           "email": "choir@example.org", "start_at": start, "end_at": end});
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b
    };
    let (s, _) =
        public.call("POST", "/api/public/bookings", Some(request(store, "X", at(tuesday, "19:00"), at(tuesday, "21:00"), json!({})))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "store room isn't bookable");
    let (s, _) = public
        .call(
            "POST",
            "/api/public/bookings",
            Some(request(hall, "X", at(tuesday, "19:00"), at(tuesday, "21:00"), json!({"recurrence": "weekly"}))),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "repeating bookings need an end date");
    let (s, v) = public
        .call(
            "POST",
            "/api/public/bookings",
            Some(request(hall, "X", at(tuesday, "19:00"), at(tuesday, "21:00"), json!({"needs": [{"type_id": mic, "quantity": 5}]}))),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("only has 4"), "{v}");

    // A weekly choir rehearsal for four Tuesdays, using two mics.
    let choir = public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(request(
                hall,
                "Choir rehearsal",
                at(tuesday, "19:00"),
                at(tuesday, "21:00"),
                json!({"recurrence": "weekly", "until": (tuesday + Duration::days(21)).to_string(),
                       "needs": [{"type_id": mic, "quantity": 2}], "av_support": true}),
            )),
        )
        .await;
    assert_eq!(choir["check"]["dates"], 4);
    let choir_token = choir["token"].as_str().unwrap().to_string();
    // A competing request for the first Tuesday evening.
    public
        .ok("POST", "/api/public/bookings", Some(request(hall, "Quiz night", at(tuesday, "20:00"), at(tuesday, "22:00"), json!({}))))
        .await;
    let me = office.ok("GET", "/api/me", None).await;
    assert_eq!(me["pending_bookings"], 2);

    let list = office.ok("GET", "/api/bookings?status=pending", None).await;
    let id_of = |title: &str| list.as_array().unwrap().iter().find(|b| b["title"] == title).unwrap()["id"].as_i64().unwrap();
    let (choir_id, quiz_id) = (id_of("Choir rehearsal"), id_of("Quiz night"));
    let detail = office.ok("GET", &format!("/api/bookings/{choir_id}"), None).await;
    assert_eq!(detail["clashes"].as_array().unwrap().len(), 0);
    assert_eq!(detail["competing_pending"][0]["id"], quiz_id);

    // Only staff with the bookings role can decide.
    let (s, _) = av.call("POST", &format!("/api/bookings/{choir_id}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let approved = office
        .ok(
            "POST",
            &format!("/api/bookings/{choir_id}/approve"),
            Some(json!({"create_group": true, "contact_agreed": true, "message": "See you then"})),
        )
        .await;
    let choir_event = approved["event_id"].as_i64().unwrap();
    let detail = office.ok("GET", &format!("/api/bookings/{choir_id}"), None).await;
    assert_eq!(detail["booking"]["status"], "approved");
    assert_eq!(detail["booking"]["decided_by"], "Olive Office");
    let groups = admin.ok("GET", "/api/groups", None).await;
    assert!(groups.as_array().unwrap().iter().any(|g| g["name"] == "Community Choir" && g["contact_email"] == "choir@example.org"));

    // The approved booking now occupies the room: the competing request clashes.
    let (s, v) = office.call("POST", &format!("/api/bookings/{quiz_id}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["detail"]["clashes"][0]["with"][0]["event_id"], choir_event);
    let (s, _) = office.call("POST", &format!("/api/bookings/{quiz_id}/approve"), Some(json!({"skip_clashing": true}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "every date clashes");
    office
        .ok("POST", &format!("/api/bookings/{quiz_id}/status"), Some(json!({"status": "declined", "message": "Sorry, the hall is taken"})))
        .await;

    // The public calendar hides external booking names unless the organiser opted in.
    let avail = public.ok("GET", &format!("/api/public/availability?from={sunday}&days=7"), None).await;
    let titles: Vec<&str> = avail["busy"].as_array().unwrap().iter().map(|b| b["title"].as_str().unwrap()).collect();
    assert!(titles.contains(&"Sunday Service"));
    assert!(titles.contains(&"Booked"));
    assert!(!titles.contains(&"Choir rehearsal"));
    let choir_slot = format!("{}:00", at(tuesday, "19:00"));
    assert!(avail["busy"].as_array().unwrap().iter().any(|b| b["start"] == choir_slot.as_str()), "{avail}");

    // The booking's equipment is protected from loans like any church event's.
    let check = public
        .ok(
            "POST",
            "/api/public/check",
            Some(json!({"pickup_at": at(tuesday, "18:00"), "return_at": at(tuesday, "21:30"),
                        "items": [{"type_id": mic, "quantity": 4}]})),
        )
        .await;
    assert_eq!(check["items"][0]["available"], 2);

    // A booked event can't be deleted out from under its booking.
    let (s, _) = admin.call("DELETE", &format!("/api/events/{choir_event}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let sched = admin.ok("GET", &format!("/api/schedule?from={tuesday}&days=1"), None).await;
    assert_eq!(sched["booked_events"][choir_event.to_string()], choir_id);

    // Partly clashing repeat: approve and skip only the clashing date.
    let week3 = tuesday + Duration::days(21);
    office
        .ok(
            "POST",
            "/api/bookings",
            Some(request(
                hall,
                "Youth band",
                at(week3, "20:00"),
                at(week3, "21:30"),
                json!({"recurrence": "weekly", "until": (week3 + Duration::days(14)).to_string()}),
            )),
        )
        .await;
    let band_id = office.ok("GET", "/api/bookings?status=pending", None).await[0]["id"].as_i64().unwrap();
    let (s, v) = office.call("POST", &format!("/api/bookings/{band_id}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v["error"].as_str().unwrap().starts_with("1 of 3 dates"), "{v}");
    let r = office.ok("POST", &format!("/api/bookings/{band_id}/approve"), Some(json!({"skip_clashing": true}))).await;
    assert_eq!(r["skipped_dates"], 1);
    let detail = office.ok("GET", &format!("/api/bookings/{band_id}"), None).await;
    assert_eq!(detail["cancelled_dates"].as_array().unwrap().len(), 1);

    // Editing a church event warns about room clashes but still saves.
    let saved = admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Prayer meeting", "room_id": hall, "group_id": null, "start_date": tuesday.to_string(),
                        "start_time": "20:30", "duration_minutes": 60, "recurrence": "none"})),
        )
        .await;
    assert_eq!(saved["clashes"][0]["with"][0]["event_id"], choir_event);

    // The organiser sees the decision and can cancel, which frees the room.
    let status = public.ok("GET", &format!("/api/public/bookings/{choir_token}"), None).await;
    assert_eq!(status["status"], "approved");
    assert_eq!(status["message"], "See you then");
    assert_eq!(status["room"], "Main Hall");
    public.ok("POST", &format!("/api/public/bookings/{choir_token}/cancel"), None).await;
    let avail = public.ok("GET", &format!("/api/public/availability?from={tuesday}&days=1"), None).await;
    assert!(avail["busy"].as_array().unwrap().iter().all(|b| b["start"] != choir_slot.as_str()), "{avail}");
    let events = admin.ok("GET", "/api/events", None).await;
    assert!(events.as_array().unwrap().iter().all(|e| e["id"] != choir_event), "cancelling removes the event");

    // Equipment impact: a pending booking that would leave an approved loan short.
    let loan = av
        .ok(
            "POST",
            "/api/loans",
            Some(json!({"organiser_name": "Pat", "pickup_at": at(saturday, "08:00"), "return_at": at(saturday, "12:00"),
                        "items": [{"type_id": mic, "quantity": 2}]})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    av.ok("POST", &format!("/api/loans/{loan}/approve"), Some(json!({}))).await;
    office
        .ok(
            "POST",
            "/api/bookings",
            Some(request(
                hall,
                "Wedding",
                at(saturday, "10:00"),
                at(saturday, "16:00"),
                json!({"needs": [{"type_id": mic, "quantity": 4}]}),
            )),
        )
        .await;
    let pending = office.ok("GET", "/api/bookings?status=pending", None).await;
    let wedding = pending.as_array().unwrap().iter().find(|b| b["title"] == "Wedding").unwrap()["id"].as_i64().unwrap();
    let detail = office.ok("GET", &format!("/api/bookings/{wedding}"), None).await;
    assert_eq!(detail["equipment_impact"][0]["loan_id"], loan);
    assert_eq!(detail["equipment_impact"][0]["short_by"], 2);
}

/// Sends a public booking request as a visitor of its own (public submissions
/// are rate limited per visitor). One for a taken single date joins the
/// waitlist: then it's what the waitlist said (token, position).
async fn join_from(c: &mut Client, visitor: usize, body: Value) -> (StatusCode, Value) {
    let (s, _, v) = post_from(c, &format!("7.7.7.{visitor}"), "/api/public/bookings", body).await;
    assert_ne!(s, StatusCode::TOO_MANY_REQUESTS);
    match v.get("waitlist") {
        Some(w) if s == StatusCode::OK => (s, w.clone()),
        _ => (s, v),
    }
}

#[tokio::test]
async fn a_waitlist_offer_holds_the_room_against_new_requests() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    admin
        .ok(
            "POST",
            "/api/users",
            Some(json!({"username": "office", "display_name": "Olive Office", "roles": ["bookings"], "password": "password1"})),
        )
        .await;
    let mut office = admin.same_system();
    office.login("office", "password1").await;
    let mut public = admin.same_system();
    let saturday = next_sunday() + Duration::days(6);
    let request = |title: &str, name: &str, email: &str| {
        json!({"room_id": hall, "title": title, "organiser_name": name, "email": email,
               "start_at": at(saturday, "10:00"), "end_at": at(saturday, "12:00")})
    };
    let pending_id =
        |list: &Value, title: &str| list.as_array().unwrap().iter().find(|b| b["title"] == title).unwrap()["id"].as_i64().unwrap();

    // The hall is booked on Saturday morning, so Ann's request for it joins the waitlist.
    let wedding = post_from(&mut public, "7.7.8.1", "/api/public/bookings", request("Wedding", "Wendy", "w@example.org")).await.2["token"]
        .as_str()
        .unwrap()
        .to_string();
    let wedding_id = pending_id(&office.ok("GET", "/api/bookings?status=pending", None).await, "Wedding");
    office.ok("POST", &format!("/api/bookings/{wedding_id}/approve"), Some(json!({}))).await;
    let ann = join_from(&mut public, 31, request("Ann's party", "Ann", "ann@example.org")).await.1["token"].as_str().unwrap().to_string();

    // The wedding is cancelled and Ann is offered the time. Until she answers, it isn't free to anyone else.
    public.ok("POST", &format!("/api/public/bookings/{wedding}/cancel"), None).await;
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{ann}"), None).await["status"], "offered");
    let check = public.ok("POST", "/api/public/bookings/check", Some(request("Party", "Nick", "nick@example.org"))).await;
    assert_eq!(check["clashes"][0]["with"][0]["title"], "Held for someone on the waitlist", "{check}");
    assert!(check["clashes"][0]["with"][0].get("waitlist_id").is_none(), "the public aren't told whose");
    assert_eq!(check["waitlist"], true, "sending it would join the waitlist");
    let avail = public.ok("GET", &format!("/api/public/availability?from={saturday}&days=1"), None).await;
    assert!(avail["busy"].as_array().unwrap().iter().any(|b| b["title"] == "Held for someone on the waitlist"), "{avail}");

    // Nick's request joins the waitlist behind her rather than going to the office.
    let nick = join_from(&mut public, 32, request("Party", "Nick", "nick@example.org")).await.1;
    assert_eq!(nick["position"], 2, "{nick}");
    assert!(office.ok("GET", "/api/bookings?status=pending", None).await.as_array().unwrap().is_empty());
    // A request staff enter themselves goes to the office, but can't be approved over Ann's offer.
    let party_id = office.ok("POST", "/api/bookings", Some(request("Staff party", "Sid", "sid@example.org"))).await["id"].as_i64().unwrap();
    let detail = office.ok("GET", &format!("/api/bookings/{party_id}"), None).await;
    assert!(detail["clashes"][0]["with"][0]["waitlist_id"].is_i64(), "staff see it's held for the waitlist: {detail}");
    let (s, v) = office.call("POST", &format!("/api/bookings/{party_id}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    // Ann claims: her request still has the time first, while it waits for approval.
    public.ok("POST", &format!("/api/public/waitlist/{ann}/claim"), None).await;
    let claimed_id = pending_id(&office.ok("GET", "/api/bookings?status=pending", None).await, "Ann's party");
    assert_eq!(office.ok("GET", &format!("/api/bookings/{claimed_id}"), None).await["clashes"], json!([]), "not held against itself");
    let (s, _) = office.call("POST", &format!("/api/bookings/{party_id}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    office.ok("POST", &format!("/api/bookings/{claimed_id}/approve"), Some(json!({}))).await;
    // Ann cancels after all, so Nick is offered it; staff can still approve over a hold when they mean to.
    office.ok("POST", &format!("/api/bookings/{claimed_id}/status"), Some(json!({"status": "cancelled"}))).await;
    let nick_status = public.ok("GET", &format!("/api/public/waitlist/{}", nick["token"].as_str().unwrap()), None).await;
    assert_eq!(nick_status["status"], "offered");
    office.ok("POST", &format!("/api/bookings/{party_id}/approve"), Some(json!({"force": true}))).await;
}

#[tokio::test]
async fn time_freed_or_taken_outside_booking_decisions_reaches_the_waitlist() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let mut public = admin.same_system();
    let saturday = next_sunday() + Duration::days(6);
    let request = |title: &str, name: &str, email: &str| {
        json!({"room_id": hall, "title": title, "organiser_name": name, "email": email,
               "start_at": at(saturday, "10:00"), "end_at": at(saturday, "12:00")})
    };
    let choir = json!({"title": "Choir", "room_id": hall, "group_id": null, "start_date": saturday.format("%Y-%m-%d").to_string(),
                       "start_time": "10:00", "duration_minutes": 120, "recurrence": "none", "until": null});
    let event = admin.ok("POST", "/api/events", Some(choir.clone())).await["id"].as_i64().unwrap();

    // The choir has the hall, so Ann and then Bob wait for it.
    let ann = join_from(&mut public, 41, request("Ann's party", "Ann", "ann@example.org")).await.1["token"].as_str().unwrap().to_string();
    let bob = join_from(&mut public, 42, request("Bob's party", "Bob", "bob@example.org")).await.1["token"].as_str().unwrap().to_string();
    async fn both(public: &mut Client, ann: &str, bob: &str) -> (String, Value, String) {
        let a = public.ok("GET", &format!("/api/public/waitlist/{ann}"), None).await;
        let b = public.ok("GET", &format!("/api/public/waitlist/{bob}"), None).await;
        (a["status"].as_str().unwrap().to_string(), a["position"].clone(), b["status"].as_str().unwrap().to_string())
    }
    let offered = || ("offered".to_string(), json!(1), "waiting".to_string());
    let waiting = || ("waiting".to_string(), json!(1), "waiting".to_string());

    // Deleting the church event frees the hall: Ann is offered it.
    admin.ok("DELETE", &format!("/api/events/{event}"), None).await;
    assert_eq!(both(&mut public, &ann, &bob).await, offered());
    // An event put back over her offer withdraws it; she keeps her place rather than losing it.
    let event = admin.ok("POST", "/api/events", Some(choir.clone())).await["id"].as_i64().unwrap();
    assert_eq!(both(&mut public, &ann, &bob).await, waiting());
    // Cancelling that date offers it again; restoring the date withdraws it again.
    let cancel = json!({"event_id": event, "occurrence_start": at(saturday, "10:00")});
    let override_id = admin.ok("POST", "/api/overrides", Some(cancel.clone())).await["id"].as_i64().unwrap();
    assert_eq!(both(&mut public, &ann, &bob).await, offered());
    admin.ok("DELETE", &format!("/api/overrides/{override_id}"), None).await;
    assert_eq!(both(&mut public, &ann, &bob).await, waiting());
    // Moving the event to the afternoon frees the morning.
    let afternoon = json!({"start_time": "14:00"});
    let mut moved = choir.clone();
    moved.as_object_mut().unwrap().extend(afternoon.as_object().unwrap().clone());
    admin.ok("PUT", &format!("/api/events/{event}"), Some(moved)).await;
    assert_eq!(both(&mut public, &ann, &bob).await, offered());

    // Staff force a booking over Ann's offer: she goes back to waiting, first in line.
    let sid = admin.ok("POST", "/api/bookings", Some(request("Staff party", "Sid", "sid@example.org"))).await["id"].as_i64().unwrap();
    let (s, _) = admin.call("POST", &format!("/api/bookings/{sid}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "held for Ann");
    admin.ok("POST", &format!("/api/bookings/{sid}/approve"), Some(json!({"force": true}))).await;
    assert_eq!(both(&mut public, &ann, &bob).await, waiting());
    admin.ok("POST", &format!("/api/bookings/{sid}/status"), Some(json!({"status": "cancelled"}))).await;
    assert_eq!(both(&mut public, &ann, &bob).await, offered());

    // Ann claims; staff delete her pending request instead of declining it: Bob is offered the time.
    public.ok("POST", &format!("/api/public/waitlist/{ann}/claim"), None).await;
    let pending = admin.ok("GET", "/api/bookings?status=pending", None).await;
    let claimed = pending.as_array().unwrap().iter().find(|b| b["organiser_name"] == "Ann").unwrap()["id"].as_i64().unwrap();
    admin.ok("DELETE", &format!("/api/bookings/{claimed}"), None).await;
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{bob}"), None).await["status"], "offered");

    // The hall can't be deleted from under the people waiting for it.
    let (s, v) = admin.call("DELETE", &format!("/api/rooms/{hall}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
}

#[tokio::test]
async fn room_waitlist_workflow() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    for (u, n, r) in [("office", "Olive Office", "bookings"), ("sound", "Sam Sound", "av")] {
        admin.ok("POST", "/api/users", Some(json!({"username": u, "display_name": n, "roles": [r], "password": "password1"}))).await;
    }
    let mut office = admin.same_system();
    office.login("office", "password1").await;
    let mut av = admin.same_system();
    av.login("sound", "password1").await;
    let mut public = admin.same_system();
    let saturday = next_sunday() + Duration::days(6);

    // A wedding has the hall on Saturday morning.
    let wedding = public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(json!({"room_id": hall, "title": "Wedding", "organiser_name": "Wendy", "email": "w@example.org",
                        "start_at": at(saturday, "10:00"), "end_at": at(saturday, "12:00")})),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let wedding_id = office.ok("GET", "/api/bookings?status=pending", None).await[0]["id"].as_i64().unwrap();
    office.ok("POST", &format!("/api/bookings/{wedding_id}/approve"), Some(json!({}))).await;

    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 2}))).await;
    // The booking form, filled in as anyone would.
    let place = |name: &str, email: &str, start: &str, end: &str| {
        json!({"room_id": hall, "title": format!("{name}'s event"), "start_at": at(saturday, start), "end_at": at(saturday, end),
               "organiser_name": name, "email": email, "organisation": format!("{name}'s group"), "notes": "Flexible on set-up time",
               "attendees": 40, "needs": [{"type_id": mic, "quantity": 2}], "av_support": true, "public_title": true})
    };
    // A free time is an ordinary request; so is a repeating one, even with a taken date (the office can approve the free dates).
    let (s, v) = join_from(&mut public, 4, place("Zoe", "zoe@example.org", "13:00", "14:00")).await;
    assert_eq!((s, v["token"].is_string(), v.get("waitlist")), (StatusCode::OK, true, None), "{v}");
    let mut weekly = place("Zed", "zed@example.org", "10:00", "12:00");
    weekly["recurrence"] = json!("weekly");
    weekly["until"] = json!((saturday + Duration::days(14)).to_string());
    let (s, v) = join_from(&mut public, 6, weekly).await;
    assert_eq!((s, v["check"]["clashes"].as_array().map(|c| c.len())), (StatusCode::OK, Some(1)), "{v}");
    let pending = office.ok("GET", "/api/bookings?status=pending", None).await;
    for name in ["Zoe", "Zed"] {
        let id = pending.as_array().unwrap().iter().find(|b| b["organiser_name"] == name).unwrap()["id"].as_i64().unwrap();
        office.ok("POST", &format!("/api/bookings/{id}/status"), Some(json!({"status": "declined"}))).await;
    }
    // A single date that's taken joins the waitlist when it's sent.
    // Four people wait for the taken time, in order; the same person can't join twice.
    let mut tokens = vec![];
    for (i, (name, email)) in
        [("Ann", "ann@example.org"), ("Bob", "bob@example.org"), ("Cat", "cat@example.org"), ("Dan", "dan@example.org")]
            .into_iter()
            .enumerate()
    {
        let j = join_from(&mut public, 10 + i, place(name, email, "10:00", "12:00")).await.1;
        assert_eq!(j["position"], i + 1);
        tokens.push(j["token"].as_str().unwrap().to_string());
    }
    let (ann, bob, cat, dan) = (&tokens[0], &tokens[1], &tokens[2], &tokens[3]);
    let (s, v) = join_from(&mut public, 5, place("Ann again", "ANN@example.org", "10:00", "12:00")).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["detail"]["duplicate"], true);

    // Only staff with the Room bookings role see the queue: first come, first in it.
    let (s, _) = av.call("GET", "/api/waitlist", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = public.call("GET", "/api/waitlist", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let queue = office.ok("GET", &format!("/api/waitlist?room_id={hall}"), None).await;
    let names: Vec<&str> = queue["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Ann", "Bob", "Cat", "Dan"]);
    assert_eq!(queue["entries"][3]["position"], 4);
    assert_eq!(queue["entries"][0]["group_name"], "Ann's group");
    assert_eq!(queue["entries"][0]["notes"], "Flexible on set-up time");
    assert!(queue["entries"][0].get("token").is_none(), "staff don't get the organiser's link");
    let entry_id = |name: &str| queue["entries"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap()["id"].as_i64().unwrap();
    // The booking shows people are waiting for its time.
    assert_eq!(office.ok("GET", &format!("/api/bookings/{wedding_id}"), None).await["waitlist"], 4);

    let status = public.ok("GET", &format!("/api/public/waitlist/{ann}"), None).await;
    assert_eq!((status["status"].as_str(), status["position"].as_i64()), (Some("waiting"), Some(1)));
    assert_eq!(status["room"], "Main Hall");
    let (s, _) = public.call("POST", &format!("/api/public/waitlist/{ann}/claim"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "nothing to claim yet");

    // The wedding is cancelled: Ann (first) is offered it, for 24 hours.
    public.ok("POST", &format!("/api/public/bookings/{wedding}/cancel"), None).await;
    let status = public.ok("GET", &format!("/api/public/waitlist/{ann}"), None).await;
    assert_eq!(status["status"], "offered");
    assert!(status["offer_expires_at"].is_string(), "{status}");
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{bob}"), None).await["status"], "waiting");

    // Ann says no thanks: Bob's turn. Staff remove Bob: Cat's turn.
    public.ok("POST", &format!("/api/public/waitlist/{ann}/decline"), None).await;
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{bob}"), None).await["status"], "offered");
    office.ok("DELETE", &format!("/api/waitlist/{}", entry_id("Bob")), None).await;
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{bob}"), None).await["status"], "removed");
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{cat}"), None).await["status"], "offered");
    let queue = office.ok("GET", "/api/waitlist", None).await;
    let names: Vec<&str> = queue["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Cat", "Dan"], "only those still waiting");

    // Cat claims it: a pending booking, decided the normal way.
    let claimed = public.ok("POST", &format!("/api/public/waitlist/{cat}/claim"), None).await;
    let cat_booking = claimed["booking_token"].as_str().unwrap().to_string();
    let b = public.ok("GET", &format!("/api/public/bookings/{cat_booking}"), None).await;
    assert_eq!(
        (b["status"].as_str(), b["title"].as_str(), b["organisation"].as_str()),
        (Some("pending"), Some("Cat's event"), Some("Cat's group"))
    );
    let status = public.ok("GET", &format!("/api/public/waitlist/{cat}"), None).await;
    assert_eq!((status["status"].as_str(), status["booking_token"].as_str()), (Some("claimed"), Some(cat_booking.as_str())));
    let pending = office.ok("GET", "/api/bookings?status=pending", None).await;
    let cat_id = pending.as_array().unwrap().iter().find(|b| b["organiser_name"] == "Cat").unwrap()["id"].as_i64().unwrap();
    // It's the request Cat sent, everything included.
    let b = &office.ok("GET", &format!("/api/bookings/{cat_id}"), None).await["booking"];
    assert_eq!(
        (b["attendees"].as_i64(), b["av_support"].as_bool(), b["public_title"].as_bool()),
        (Some(40), Some(true), Some(true)),
        "{b}"
    );
    assert_eq!((b["needs"][0]["type_id"].as_i64(), b["needs"][0]["quantity"].as_i64()), (Some(mic), Some(2)), "{b}");
    assert_eq!(b["notes"], "Flexible on set-up time");
    // While Cat's request waits for a decision, Dan isn't offered the same time.
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{dan}"), None).await["status"], "waiting");

    // The office declines Cat's request: Dan's turn. Dan claims, and it's approved.
    office.ok("POST", &format!("/api/bookings/{cat_id}/status"), Some(json!({"status": "declined"}))).await;
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{dan}"), None).await["status"], "offered");
    let dan_booking =
        public.ok("POST", &format!("/api/public/waitlist/{dan}/claim"), None).await["booking_token"].as_str().unwrap().to_string();
    let pending = office.ok("GET", "/api/bookings?status=pending", None).await;
    let dan_id = pending.as_array().unwrap().iter().find(|b| b["organiser_name"] == "Dan").unwrap()["id"].as_i64().unwrap();
    office.ok("POST", &format!("/api/bookings/{dan_id}/approve"), Some(json!({}))).await;
    assert_eq!(public.ok("GET", &format!("/api/public/bookings/{dan_booking}"), None).await["status"], "approved");

    // Staff can't offer a slot out of turn while it's taken, or once it's been offered to the first in line.
    let funeral = admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Funeral", "room_id": hall, "group_id": null, "start_date": saturday.to_string(),
                        "start_time": "14:00", "duration_minutes": 60, "recurrence": "none"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let fay = join_from(&mut public, 3, place("Fay", "fay@example.org", "14:00", "15:00")).await.1["token"].as_str().unwrap().to_string();
    let eve = join_from(&mut public, 2, place("Eve", "eve@example.org", "14:00", "15:00")).await.1["token"].as_str().unwrap().to_string();
    let queue = office.ok("GET", "/api/waitlist", None).await;
    let id_of = |name: &str| queue["entries"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap()["id"].as_i64().unwrap();
    let (fay_id, eve_id) = (id_of("Fay"), id_of("Eve"));
    let (s, v) = office.call("POST", &format!("/api/waitlist/{eve_id}/promote"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "still taken");
    assert_eq!(v["detail"]["clashes"][0]["title"], "Funeral");
    let (s, _) = av.call("POST", &format!("/api/waitlist/{eve_id}/promote"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Deleting the funeral frees the time: Fay, first in line, is offered it straight away.
    admin.ok("DELETE", &format!("/api/events/{funeral}"), None).await;
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{fay}"), None).await["status"], "offered");
    let (s, v) = office.call("POST", &format!("/api/waitlist/{eve_id}/promote"), None).await;
    assert_eq!((s, v["detail"]["held_by"].as_i64()), (StatusCode::CONFLICT, Some(fay_id)), "{v}");
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{eve}"), None).await["position"], 2, "Fay's offer is ahead");

    // Leaving from the link; Fay leaving passes her offer on to Eve.
    public.ok("POST", &format!("/api/public/waitlist/{fay}/leave"), None).await;
    let status = public.ok("GET", &format!("/api/public/waitlist/{fay}"), None).await;
    assert_eq!((status["status"].as_str(), status["position"].as_i64()), (Some("left"), None));
    assert_eq!(public.ok("GET", &format!("/api/public/waitlist/{eve}"), None).await["status"], "offered");

    // Their details: corrected, downloaded and deleted from the link, like a booking's.
    public
        .ok(
            "PUT",
            &format!("/api/public/waitlist/{eve}/contact"),
            Some(json!({"organiser_name": "Eve Evans", "organisation": "Eve's choir", "email": "eve@example.org", "phone": ""})),
        )
        .await;
    let (s, _, file) = public.call_text("GET", &format!("/api/public/waitlist/{eve}/data"), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(file.contains("Eve Evans") && file.contains("Eve's choir"), "{file}");
    public.ok("POST", &format!("/api/public/waitlist/{eve}/delete"), Some(json!({}))).await;
    let (s, _) = public.call("GET", &format!("/api/public/waitlist/{eve}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Admins answering a data request find (and can erase) waitlist places too.
    let found = admin.ok("GET", "/api/data-requests?q=eve@example.org", None).await;
    assert!(found.as_array().unwrap().iter().all(|f| f["kind"] != "waitlist"), "{found}");
    let found = admin.ok("GET", "/api/data-requests?q=ann@example.org", None).await;
    assert!(found.as_array().unwrap().iter().any(|f| f["kind"] == "waitlist"), "{found}");
    admin
        .ok("POST", "/api/data-requests/erase", Some(json!({"q": "ann@example.org", "items": [format!("waitlist:{}", entry_id("Ann"))]})))
        .await;
    let (s, _) = public.call("GET", &format!("/api/public/waitlist/{ann}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[test]
fn migration_13_keeps_waitlist_places_and_matches_a_new_database() {
    let path = std::env::temp_dir().join(format!("roomlog-waitlist13-{}.db", std::process::id()));
    remove_db(&path);
    {
        let conn = db::open_at_version(path.to_str().unwrap(), 12).unwrap();
        conn.execute_batch(
            "INSERT INTO rooms(id, name) VALUES (1, 'Hall');
             INSERT INTO waitlist(id, token, status, room_id, start_at, end_at, name, email, phone, whatsapp_updates,
                                  offered_at, offer_expires_at, created_at, updated_at)
                 VALUES (7, 'tok', 'offered', 1, '2030-06-10T10:00:00', '2030-06-10T12:00:00', 'Ann', 'ann@example.org',
                         '07700 900123', 1, '2030-06-01T09:00:00', '2030-06-02T09:00:00', '2030-05-01T00:00:00',
                         '2030-06-01T09:00:00');",
        )
        .unwrap();
    }
    let conn = db::open(path.to_str().unwrap()).unwrap();
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(usize::try_from(version).unwrap(), db::schema_version());
    let e = crate::waitlist::entry(&conn, 7).unwrap();
    assert_eq!(
        (e.status.as_str(), e.email.as_str(), e.phone.as_str(), e.whatsapp_updates),
        ("offered", "ann@example.org", "07700 900123", true)
    );
    assert_eq!((e.attendees, e.av_support, e.public_title, e.needs.len()), (None, false, false, 0));
    assert!(e.offer_expires_at.is_some());

    // The same columns, constraints and indexes as a database made new.
    let fresh = db::open(":memory:").unwrap();
    let shape = |c: &rusqlite::Connection| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for table in ["waitlist", "waitlist_needs"] {
            let mut cols = c.prepare(&format!("PRAGMA table_info({table})")).unwrap();
            out.extend(
                cols.query_map([], |r| {
                    Ok(format!(
                        "{table}.{}:{}:{}:{:?}",
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?
                    ))
                })
                .unwrap()
                .map(Result::unwrap),
            );
        }
        let mut idx = c
            .prepare(
                "SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name LIKE 'waitlist%' AND sql IS NOT NULL ORDER BY name",
            )
            .unwrap();
        out.extend(
            idx.query_map([], |r| Ok(format!("{}: {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap().map(Result::unwrap),
        );
        out
    };
    assert_eq!(shape(&conn), shape(&fresh));
    let checks = |c: &rusqlite::Connection| -> String {
        let sql: String = c.query_row("SELECT sql FROM sqlite_master WHERE name = 'waitlist'", [], |r| r.get(0)).unwrap();
        sql[sql.find('(').unwrap()..].split_whitespace().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(checks(&conn), checks(&fresh));
    // A place with only a phone number is allowed now; one with neither isn't.
    let place = |email: &str, phone: &str, token: &str| {
        conn.execute(
            "INSERT INTO waitlist(token, room_id, start_at, end_at, name, email, phone, created_at, updated_at)
             VALUES (?1, 1, '2030-06-11T10:00:00', '2030-06-11T12:00:00', 'Bob', ?2, ?3, '2030-05-01T00:00:00', '2030-05-01T00:00:00')",
            rusqlite::params![token, email, phone],
        )
    };
    assert!(place("", "07700 900456", "t2").is_ok());
    assert!(place("", "", "t3").is_err());
    drop(conn);
    remove_db(&path);
}

#[test]
fn migration_3_turns_categories_into_kinds_and_keeps_everything() {
    let path = std::env::temp_dir().join(format!("roomlog-migrate3-{}.db", std::process::id()));
    remove_db(&path);
    {
        let conn = db::open_at_version(path.to_str().unwrap(), 2).unwrap();
        conn.execute_batch(
            "INSERT INTO rooms(id, name) VALUES (1, 'Hall');
             INSERT INTO equipment_types(id, name, category) VALUES (1, 'SM58', 'Mics'), (2, 'e835', ' Mics '), (3, 'Odd', '');
             INSERT INTO stock VALUES (1, 1, 6), (1, 2, 2), (1, 3, 1);
             INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
                 VALUES (1, 'Service', 1, '2026-01-04', '09:00', 60, 'weekly');
             INSERT INTO event_needs VALUES (1, 1, 5);
             INSERT INTO loans(id, token, status, organiser_name, pickup_at, return_at, created_at, updated_at)
                 VALUES (1, 't', 'approved', 'Pat', '2026-01-10T10:00:00', '2026-01-11T10:00:00', 'x', 'x');
             INSERT INTO loan_items VALUES (1, 2, 2);
             INSERT INTO loan_allocations VALUES (1, 1, 2, 2);
             INSERT INTO occurrence_overrides(event_id, occurrence_start, type_id, quantity, created_at)
                 VALUES (1, '2026-01-11T09:00:00', 1, 3, 'x'), (1, '2026-01-18T09:00:00', NULL, 0, 'x');
             INSERT INTO bookings(id, token, status, room_id, title, organiser_name, start_date, start_time,
                 duration_minutes, recurrence, created_at, updated_at)
                 VALUES (1, 'b', 'pending', 1, 'Party', 'Robin', '2026-02-01', '10:00', 60, 'none', 'x', 'x');
             INSERT INTO booking_needs VALUES (1, 1, 2);",
        )
        .unwrap();
    }
    let conn = db::open(path.to_str().unwrap()).unwrap();
    let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    // One not-requestable kind per distinct (trimmed) category.
    assert_eq!(count("SELECT COUNT(*) FROM equipment_kinds WHERE name = 'Mics' AND requestable = 0"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM equipment_kinds"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM equipment_types WHERE kind_id IS NOT NULL"), 2);
    assert_eq!(count("SELECT kind_id IS NULL FROM equipment_types WHERE id = 3"), 1);
    let has_category = conn.prepare("SELECT category FROM equipment_types").is_ok();
    assert!(!has_category, "category column is dropped");
    // Nothing was cascade-deleted, and existing lines are exact-model lines.
    assert_eq!(count("SELECT COUNT(*) FROM stock"), 3);
    assert_eq!(count("SELECT COUNT(*) FROM loan_allocations"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM event_needs WHERE type_id = 1 AND kind_id IS NULL AND quantity = 5"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM loan_items WHERE type_id = 2 AND quantity = 2"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM booking_needs WHERE type_id = 1 AND quantity = 2"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM occurrence_overrides WHERE kind_id IS NULL"), 2);
    let events = db::load_events(&conn).unwrap();
    assert_eq!(events[0].needs.get(&crate::engine::Want::Model(1)), Some(&5));
    let fk: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
    assert_eq!(fk, 0);
    drop(conn);
    db::open(path.to_str().unwrap()).unwrap();

    // The pre-upgrade copy is the untouched version 2 database.
    let backups = backups_of(&path);
    assert_eq!(backups.len(), 1, "{backups:?}");
    let old = rusqlite::Connection::open(&backups[0]).unwrap();
    let version: i64 = old.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, 2);
    let category: String = old.query_row("SELECT category FROM equipment_types WHERE id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(category, "Mics");
    drop(old);
    remove_db(&path);
}

#[tokio::test]
async fn equipment_kinds_workflow() {
    let mut c = Client::new();
    c.login_admin().await;
    let id = |v: Value| v["id"].as_i64().unwrap();
    let hall = id(c.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await);
    let youth = id(c.ok("POST", "/api/rooms", Some(json!({"name": "Youth Room"}))).await);

    // Microphones > Vocal mic > Wired vocal mic; Cables is only a heading.
    let mics = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Microphones"}))).await);
    let vocal = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Vocal mic", "parent_id": mics}))).await);
    let wired = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Wired vocal mic", "parent_id": vocal}))).await);
    let cables = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Cables", "requestable": false}))).await);
    let (s, _) = c.call("POST", "/api/kinds", Some(json!({"name": "Vocal mic"}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "kind names are unique");
    let (s, _) = c.call("PUT", &format!("/api/kinds/{mics}"), Some(json!({"name": "Microphones", "parent_id": wired}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "no cycles");

    let sm58 = id(c.ok("POST", "/api/equipment", Some(json!({"name": "SM58", "kind_id": wired}))).await);
    let e835 = id(c.ok("POST", "/api/equipment", Some(json!({"name": "e835", "kind_id": wired}))).await);
    let xlr = id(c.ok("POST", "/api/equipment", Some(json!({"name": "XLR", "kind_id": cables}))).await);
    for (room, t, q) in [(hall, sm58, 3), (hall, e835, 2), (youth, sm58, 1), (hall, xlr, 4)] {
        c.ok("PUT", "/api/stock", Some(json!({"room_id": room, "type_id": t, "quantity": q}))).await;
    }
    let sunday = next_sunday();
    let event = id(c
        .ok(
            "POST",
            "/api/events",
            Some(json!({
                "title": "Service", "room_id": hall, "group_id": null,
                "start_date": sunday.to_string(), "start_time": "09:00", "duration_minutes": 180,
                "recurrence": "weekly", "needs": [{"kind_id": wired, "quantity": 4}]
            })),
        )
        .await);
    let events = c.ok("GET", "/api/events", None).await;
    assert_eq!(events[0]["needs"][0], json!({"kind_id": wired, "type_id": null, "quantity": 4}));

    let catalog = c.ok("GET", "/api/public/catalog", None).await;
    assert_eq!(catalog["kinds"].as_array().unwrap().len(), 4);
    assert_eq!(catalog["models"].as_array().unwrap().len(), 3);

    // Not-requestable kinds are refused; unknown shapes too.
    let weekday = (at(sunday + Duration::days(2), "10:00"), at(sunday + Duration::days(3), "10:00"));
    let check = |items: Value| json!({"pickup_at": weekday.0, "return_at": weekday.1, "items": items});
    let (s, _) = c.call("POST", "/api/public/check", Some(check(json!([{"kind_id": cables, "quantity": 1}])))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = c.call("POST", "/api/public/check", Some(check(json!([{"kind_id": vocal, "type_id": sm58, "quantity": 1}])))).await;
    assert!(s.is_client_error());

    // Midweek all 6 wired mics are free; over Sunday the service keeps 4 of the hall's 5.
    let v = c.ok("POST", "/api/public/check", Some(check(json!([{"kind_id": vocal, "quantity": 6}])))).await;
    assert_eq!(v["fully_available"], true);
    assert_eq!(v["items"][0]["name"], "Vocal mic (any)");
    let weekend = (at(sunday - Duration::days(1), "10:00"), at(sunday, "20:00"));
    let created = c
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({
                "organiser_name": "Pat", "email": "pat@example.org",
                "pickup_at": weekend.0, "return_at": weekend.1, "items": [{"kind_id": vocal, "quantity": 3}]
            })),
        )
        .await;
    assert_eq!(created["check"]["items"][0]["available"], 2);
    let token = created["token"].as_str().unwrap().to_string();
    let loan_id = c.ok("GET", "/api/loans?status=pending", None).await[0]["id"].as_i64().unwrap();
    let detail = c.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    let item = &detail["evaluation"]["items"][0];
    assert_eq!(item["kind_id"], vocal);
    assert_eq!(item["shortfall"], 1);
    let ask = &item["resolutions"][0]["asks"][0];
    assert_eq!((ask["kind_id"].as_i64(), ask["normally"].as_i64(), ask["reduce_to"].as_i64()), (Some(wired), Some(4), Some(3)));
    assert_eq!(detail["refs"]["kinds"][wired.to_string()]["name"], "Wired vocal mic");

    // The service agrees to manage with 3 wired mics; now it all fits.
    c.ok(
        "POST",
        "/api/overrides",
        Some(json!({"event_id": event, "occurrence_start": ask["start"], "kind_id": wired, "quantity": 3, "loan_id": loan_id})),
    )
    .await;
    let detail = c.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["evaluation"]["fully_available"], true, "{}", detail["evaluation"]);
    c.ok("POST", &format!("/api/loans/{loan_id}/approve"), Some(json!({}))).await;
    let status = c.ok("GET", &format!("/api/public/requests/{token}"), None).await;
    let given: i64 = status["items"][0]["given"].as_array().unwrap().iter().map(|g| g["quantity"].as_i64().unwrap()).sum();
    assert_eq!(given, 3, "{status}");
    assert_eq!(status["items"][0]["name"], "Vocal mic (any)");

    // Kinds in use can't be deleted.
    let (s, _) = c.call("DELETE", &format!("/api/kinds/{wired}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "still has models");
    let spare = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Spare", "parent_id": mics}))).await);
    c.ok(
        "PUT",
        &format!("/api/events/{event}"),
        Some(json!({
            "title": "Service", "room_id": hall, "group_id": null,
            "start_date": sunday.to_string(), "start_time": "09:00", "duration_minutes": 180,
            "recurrence": "weekly", "needs": [{"kind_id": spare, "quantity": 0}, {"kind_id": vocal, "quantity": 1}]
        })),
    )
    .await;
    c.ok("DELETE", &format!("/api/kinds/{spare}"), None).await;

    // Booking needs must fit the room together, at every level of the tree.
    let booking = |needs: Value| {
        json!({
            "room_id": hall, "title": "Party", "organiser_name": "Robin", "email": "r@example.org",
            "start_at": at(sunday + Duration::days(4), "18:00"), "end_at": at(sunday + Duration::days(4), "21:00"),
            "needs": needs
        })
    };
    let (s, v) = c.call("POST", "/api/public/bookings/check", Some(booking(json!([{"kind_id": vocal, "quantity": 6}])))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("only has 5"), "{v}");
    let (s, _) = c
        .call(
            "POST",
            "/api/public/bookings/check",
            Some(booking(json!([{"kind_id": vocal, "quantity": 2}, {"type_id": e835, "quantity": 2}]))),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = c
        .call(
            "POST",
            "/api/public/bookings/check",
            Some(booking(json!([{"kind_id": vocal, "quantity": 4}, {"type_id": e835, "quantity": 2}]))),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "4 any + 2 e835 is more than the 5 vocal mics");
}

#[tokio::test]
async fn staff_choose_which_models_go_out() {
    let mut c = Client::new();
    c.login_admin().await;
    let id = |v: Value| v["id"].as_i64().unwrap();
    let hall = id(c.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await);
    let youth = id(c.ok("POST", "/api/rooms", Some(json!({"name": "Youth Room"}))).await);
    let mics = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Microphones"}))).await);
    let wired = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Wired vocal mic", "parent_id": mics}))).await);
    let ceiling = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Ceiling mic", "parent_id": mics}))).await);
    let cables = id(c.ok("POST", "/api/kinds", Some(json!({"name": "Cables", "requestable": false}))).await);
    let sm58 = id(c.ok("POST", "/api/equipment", Some(json!({"name": "SM58", "kind_id": wired}))).await);
    let e835 = id(c.ok("POST", "/api/equipment", Some(json!({"name": "e835", "kind_id": wired}))).await);
    let fixed = id(c.ok("POST", "/api/equipment", Some(json!({"name": "Array mic", "kind_id": ceiling, "lendable": false}))).await);
    let xlr = id(c.ok("POST", "/api/equipment", Some(json!({"name": "XLR", "kind_id": cables}))).await);
    for (room, t, q) in [(hall, sm58, 3), (hall, e835, 2), (youth, sm58, 1), (hall, xlr, 4), (hall, fixed, 1)] {
        c.ok("PUT", "/api/stock", Some(json!({"room_id": room, "type_id": t, "quantity": q}))).await;
    }
    let sunday = next_sunday();
    let (pickup, ret) = (at(sunday + Duration::days(2), "10:00"), at(sunday + Duration::days(3), "10:00"));

    // The public can't ask for a kind with nothing lendable under it; staff can.
    let request =
        |items: Value| json!({"organiser_name": "Pat", "email": "p@example.org", "pickup_at": pickup, "return_at": ret, "items": items});
    let (s, v) = c.call("POST", "/api/public/check", Some(request(json!([{"kind_id": ceiling, "quantity": 1}])))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Ceiling mic"), "{v}");

    // The youth room's SM58 is needed by an event during the loan.
    c.ok(
        "POST",
        "/api/events",
        Some(json!({
            "title": "Youth night", "room_id": youth, "group_id": null,
            "start_date": (sunday + Duration::days(2)).to_string(), "start_time": "18:00", "duration_minutes": 120,
            "recurrence": "none", "needs": [{"type_id": sm58, "quantity": 1}]
        })),
    )
    .await;

    let loan = id(c.ok("POST", "/api/loans", Some(request(json!([{"kind_id": wired, "quantity": 2}])))).await);
    let approve = |body: Value| (format!("/api/loans/{loan}/approve"), body);
    let alloc = |picks: &[(i64, i64, i64)]| -> Value {
        picks.iter().map(|&(r, t, q)| json!({"room_id": r, "type_id": t, "quantity": q})).collect()
    };

    // Each chosen unit must be owned by the room and serve something requested.
    for (picks, why) in [
        (vec![(hall, xlr, 1), (hall, sm58, 1)], "doesn't match"),
        (vec![(hall, sm58, 5)], "only has 3"),
        (vec![(hall, sm58, 3)], "more than was asked for"),
    ] {
        let (path, body) = approve(json!({"allocations": alloc(&picks)}));
        let (s, v) = c.call("POST", &path, Some(body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains(why), "{why}: {v}");
    }

    // Handing out less than requested needs `partial`.
    let (path, body) = approve(json!({"allocations": alloc(&[(hall, e835, 1)])}));
    let (s, v) = c.call("POST", &path, Some(body)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["detail"]["shortfall"][0]["shortfall"], 1, "{v}");

    // A partial approval still can't overbook; only an explicit force can.
    let (path, body) = approve(json!({"allocations": alloc(&[(youth, sm58, 1)]), "partial": true}));
    let (s, v) = c.call("POST", &path, Some(body)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["detail"][0]["room_id"], youth, "{v}");

    // The AV team prefers to send both e835s rather than the suggested SM58s.
    let detail = c.ok("GET", &format!("/api/loans/{loan}"), None).await;
    assert_eq!(detail["evaluation"]["fully_available"], true);
    let (path, body) = approve(json!({"allocations": alloc(&[(hall, e835, 2)])}));
    c.ok("POST", &path, Some(body)).await;
    let detail = c.ok("GET", &format!("/api/loans/{loan}"), None).await;
    assert_eq!(detail["loan"]["status"], "approved");
    assert_eq!(detail["loan"]["allocations"], json!([{"room_id": hall, "type_id": e835, "quantity": 2}]));
    assert_eq!(detail["given"][0][0]["type_id"], e835);

    // Forcing an overbooking is possible, but only on purpose.
    let loan2 = id(c.ok("POST", "/api/loans", Some(request(json!([{"type_id": sm58, "quantity": 1}])))).await);
    let path = format!("/api/loans/{loan2}/approve");
    let (s, _) = c.call("POST", &path, Some(json!({"allocations": alloc(&[(youth, sm58, 1)])}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    c.ok("POST", &path, Some(json!({"allocations": alloc(&[(youth, sm58, 1)]), "force": true}))).await;
}

#[tokio::test]
async fn health_checks_and_body_limit() {
    let mut c = Client::new();
    assert_eq!(c.call("GET", "/healthz", None).await.0, StatusCode::OK);
    assert_eq!(c.call("GET", "/readyz", None).await.0, StatusCode::OK);
    c.login_admin().await;
    let huge = json!({ "name": "x".repeat(300 * 1024) });
    assert_eq!(c.call("POST", "/api/rooms", Some(huge)).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn time_zone_setting() {
    let mut c = Client::new();
    c.login_admin().await;
    let settings = |tz: &str| json!({ "church_name": "St Test", "buffer_hours": 12, "time_zone": tz });

    let (s, v) = c.call("PUT", "/api/settings", Some(settings("Mars/Olympus_Mons"))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let v = c.ok("PUT", "/api/settings", Some(settings("Pacific/Kiritimati"))).await;
    assert_eq!(v["time_zone"], "Pacific/Kiritimati");
    // Not sending it leaves it alone (older clients).
    let v = c.ok("PUT", "/api/settings", Some(json!({ "church_name": "St Test", "buffer_hours": 12 }))).await;
    assert_eq!(v["time_zone"], "Pacific/Kiritimati");
    let v = c.ok("PUT", "/api/settings", Some(settings(""))).await;
    assert_eq!(v["time_zone"], "");
}

#[test]
fn local_now_follows_the_time_zone() {
    let conn = db::open(":memory:").unwrap();
    let close = |a: chrono::NaiveDateTime, b: chrono::NaiveDateTime| (a - b).num_seconds().abs() < 5;
    let utc = chrono::Utc::now().naive_utc();

    assert!(close(db::local_now(&conn), Local::now().naive_local()), "unset: the server's zone");
    // Kiritimati is UTC+14 all year and Pago Pago UTC-11: 25 hours apart, so
    // at least one of them is on a different date from the server.
    db::set_setting(&conn, "time_zone", "Pacific/Kiritimati").unwrap();
    assert!(close(db::local_now(&conn), utc + Duration::hours(14)));
    db::set_setting(&conn, "time_zone", "Pacific/Pago_Pago").unwrap();
    assert!(close(db::local_now(&conn), utc - Duration::hours(11)));
    db::set_setting(&conn, "time_zone", "not a zone").unwrap();
    assert!(close(db::local_now(&conn), Local::now().naive_local()), "bad value: the server's zone");
}

/// POST as if from `ip` (behind a local proxy, which is how tests look).
async fn post_from(c: &mut Client, ip: &str, path: &str, body: Value) -> (StatusCode, header::HeaderMap, Value) {
    c.call_with("POST", path, Some(body), &[("x-forwarded-for", ip)]).await
}

#[tokio::test]
async fn logins_are_rate_limited() {
    let mut c = Client::new();
    let login = |user: &str, password: &str| json!({ "username": user, "password": password });
    let good = || login("admin", "correct horse");

    // Per address: the 11th attempt in a row is refused, even with the right password.
    for _ in 0..10 {
        assert_eq!(post_from(&mut c, "1.1.1.1", "/api/login", good()).await.0, StatusCode::OK);
    }
    let (s, h, v) = post_from(&mut c, "1.1.1.1", "/api/login", good()).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert!(h.get(header::RETRY_AFTER).is_some());
    assert!(v["error"].as_str().unwrap().contains("Please wait"), "{v}");
    // Another address is unaffected.
    assert_eq!(post_from(&mut c, "2.2.2.2", "/api/login", good()).await.0, StatusCode::OK);

    // Per username: 10 failures from 10 addresses lock the account for a while,
    // whoever asks and whatever the password. Other accounts are unaffected.
    for i in 0..10 {
        let ip = format!("10.0.0.{i}");
        let (s, _, _) = post_from(&mut c, &ip, "/api/login", login("Admin", "wrong")).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(post_from(&mut c, "3.3.3.3", "/api/login", good()).await.0, StatusCode::TOO_MANY_REQUESTS);
    let (s, _, _) = post_from(&mut c, "4.4.4.4", "/api/login", login("someone", "x")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn public_submissions_are_rate_limited() {
    let mut c = Client::new();
    // Rejected as invalid, but each still counts: the limit runs before the handler.
    for _ in 0..5 {
        let (s, _, _) = post_from(&mut c, "5.5.5.5", "/api/public/requests", json!({})).await;
        assert_ne!(s, StatusCode::TOO_MANY_REQUESTS);
    }
    let (s, _, _) = post_from(&mut c, "5.5.5.5", "/api/public/bookings", json!({})).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "loan and booking requests (and so the waitlist) share a budget");
    let (s, _, _) = post_from(&mut c, "6.6.6.6", "/api/public/requests", json!({})).await;
    assert_ne!(s, StatusCode::TOO_MANY_REQUESTS);
}

/// A multi-church server in a temporary directory with churches `grace` and
/// `hope`, each with an `admin` account (`correct horse`).
fn multi_server(name: &str) -> (Router, std::sync::Arc<crate::tenancy::Store>, std::path::PathBuf) {
    multi_server_with_signup(name, false)
}

fn multi_server_with_signup(name: &str, signup: bool) -> (Router, std::sync::Arc<crate::tenancy::Store>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("roomlog-multi-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let m = crate::tenancy::Multi::open(&dir, "roomlog.test", 100, None).unwrap().with_signup(signup);
    for (slug, church) in [("grace", "Grace Church"), ("hope", "Hope Chapel")] {
        m.create(slug, church, |conn| {
            auth::create_user(conn, "admin", "Admin", "correct horse", &[Role::Admin]).map(|_| ()).map_err(|e| e.to_string())
        })
        .unwrap();
    }
    let state = api::AppState::with_store(crate::tenancy::Store::Multi(m), false);
    let store = state.store.clone();
    (app(state), store, dir)
}

fn client_at(app: &Router, host: &str) -> Client {
    Client { app: app.clone(), cookie: None, host: Some(host.into()) }
}

#[tokio::test]
async fn hosted_churches_accept_terms_and_give_a_contact() {
    let (app, _store, dir) = multi_server("terms");
    let mut grace = client_at(&app, "grace.roomlog.test");
    grace.login("admin", "correct horse").await;
    // Set up from the command line: nothing accepted, no contact yet.
    let me = grace.ok("GET", "/api/me", None).await;
    assert_eq!((me["hosted"].as_bool(), me["needs_dp_contact"].as_bool()), (Some(true), Some(true)));
    assert_eq!(me["terms_to_accept"]["version"], crate::privacy::terms_version());
    grace.ok("POST", "/api/terms/accept", None).await;
    assert_eq!(grace.ok("GET", "/api/me", None).await["terms_to_accept"], Value::Null);
    // Hosted, the contact email is required.
    let mut p = grace.ok("GET", "/api/settings/data-protection", None).await;
    assert_eq!(grace.call("PUT", "/api/settings/data-protection", Some(p.clone())).await.0, StatusCode::BAD_REQUEST);
    p["contact_email"] = json!("office@grace.example");
    grace.ok("PUT", "/api/settings/data-protection", Some(p)).await;
    assert_eq!(grace.ok("GET", "/api/me", None).await["needs_dp_contact"], false);
    // The notice says someone hosts it for the church.
    assert!(grace.ok("GET", "/api/public/privacy", None).await.to_string().contains("run for us by"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn churches_are_found_by_subdomain_and_kept_apart() {
    let (app, store, dir) = multi_server("apart");
    let mut grace = client_at(&app, "grace.roomlog.test");
    let mut hope = client_at(&app, "hope.roomlog.test:8080");

    assert_eq!(grace.ok("GET", "/api/public/info", None).await["church_name"], "Grace Church");
    assert_eq!(hope.ok("GET", "/api/public/info", None).await["church_name"], "Hope Chapel");

    grace.login_admin().await;
    hope.login_admin().await;
    grace.ok("POST", "/api/rooms", Some(json!({"name": "Grace Hall"}))).await;
    let rooms = hope.ok("GET", "/api/rooms", None).await;
    assert_eq!(rooms, json!([]), "one church never sees another's data");

    // A session belongs to one church: sent to another, it's not a login.
    let mut stolen = client_at(&app, "hope.roomlog.test");
    stolen.cookie = grace.cookie.clone();
    assert_eq!(stolen.call("GET", "/api/rooms", None).await.0, StatusCode::UNAUTHORIZED);

    // Hosts that aren't a church.
    for host in ["nowhere.roomlog.test", "roomlog.test", "grace.elsewhere.test", "api.roomlog.test"] {
        let (s, v) = client_at(&app, host).call("GET", "/api/public/info", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{host}: {v}");
    }
    // Caddy asks before getting a certificate.
    let mut caddy = client_at(&app, "roomlog:8080");
    for (domain, status) in [("grace.roomlog.test", 200), ("roomlog.test", 200), ("nowhere.roomlog.test", 404), ("evil.test", 404)] {
        let (s, _) = caddy.call("GET", &format!("/api/platform/tls-check?domain={domain}"), None).await;
        assert_eq!(s.as_u16(), status, "{domain}");
    }
    // Health checks don't depend on a church.
    assert_eq!(client_at(&app, "roomlog.test").call("GET", "/readyz", None).await.0, StatusCode::OK);

    // Suspension takes effect on the next request, sessions or not.
    let m = store.multi().unwrap();
    m.set_status("grace", "suspended").unwrap();
    let (s, v) = grace.call("GET", "/api/rooms", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("suspended"));
    m.set_status("grace", "active").unwrap();
    assert_eq!(grace.ok("GET", "/api/rooms", None).await[0]["name"], "Grace Hall");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn churches_can_sign_up_on_the_main_domain() {
    let (app, _store, dir) = multi_server_with_signup("signup", true);
    let mut main = client_at(&app, "roomlog.test:8080");
    assert_eq!(main.ok("GET", "/api/platform/info", None).await["signup_open"], true);
    let form = |address: &str, password: &str| {
        json!({
            "church_name": "St Peter's", "address": address, "your_name": "Pat Vicar", "username": "pat",
            "email": "pat@example.org", "password": password, "time_zone": "Europe/London", "demo": true,
            "accept_terms": true,
        })
    };
    // The terms must be accepted, and a contact email given.
    for (field, value) in [("accept_terms", json!(false)), ("email", json!(""))] {
        let mut f = form("st-peters", "long enough");
        f[field] = value;
        let (s, v) = main.call("POST", "/api/platform/signup", Some(f)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{field}: {v}");
    }

    for (address, password, status) in [
        ("ab", "long enough", StatusCode::BAD_REQUEST),
        ("admin", "long enough", StatusCode::BAD_REQUEST),
        ("st-peters", "short", StatusCode::BAD_REQUEST),
        ("grace", "long enough", StatusCode::CONFLICT),
    ] {
        let (s, v) = main.call("POST", "/api/platform/signup", Some(form(address, password))).await;
        assert_eq!(s, status, "{address}: {v}");
    }
    let v = main.ok("POST", "/api/platform/signup", Some(form("St-Peters", "long enough"))).await;
    assert_eq!(v["host"], "st-peters.roomlog.test:8080");

    // The new church works straight away, with its admin, settings and sample data.
    let mut church = client_at(&app, "st-peters.roomlog.test");
    church.login("pat", "long enough").await;
    let settings = church.ok("GET", "/api/settings", None).await;
    assert_eq!((settings["church_name"].as_str(), settings["time_zone"].as_str()), (Some("St Peter's"), Some("Europe/London")));
    assert!(!church.ok("GET", "/api/rooms", None).await.as_array().unwrap().is_empty());
    let me = church.ok("GET", "/api/me", None).await;
    assert_eq!(me["display_name"], "Pat Vicar");
    // Signing up accepted the current terms and set the data-protection contact.
    assert_eq!((me["terms_to_accept"].clone(), me["needs_dp_contact"].clone()), (Value::Null, json!(false)));
    assert_eq!(church.ok("GET", "/api/settings/data-protection", None).await["contact_email"], "pat@example.org");

    // Mistakes above didn't count against the limit; creating churches does.
    for address in ["second", "third"] {
        main.ok("POST", "/api/platform/signup", Some(form(address, "long enough"))).await;
    }
    let (s, v) = main.call("POST", "/api/platform/signup", Some(form("fourth", "long enough"))).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");

    // Sign-up only exists on the main domain.
    let (s, _) = church.call("POST", "/api/platform/signup", Some(form("other", "long enough"))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sign_up_is_closed_by_default_and_absent_in_single_mode() {
    let (app, _store, dir) = multi_server("closed");
    let mut main = client_at(&app, "roomlog.test");
    assert_eq!(main.ok("GET", "/api/platform/info", None).await["signup_open"], false);
    let body = json!({"church_name": "X", "address": "xyz", "your_name": "X", "username": "x", "password": "long enough"});
    assert_eq!(main.call("POST", "/api/platform/signup", Some(body)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(Client::new().call("GET", "/api/platform/info", None).await.0, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn admins_can_export_a_working_copy() {
    let mut c = Client::new();
    c.login_admin().await;
    c.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await;
    c.ok(
        "PUT",
        "/api/whatsapp/settings",
        Some(json!({"enabled": false, "provider": "business", "notify_bookings": true, "notify_loans": true,
                    "organiser_updates": true, "country_code": "", "public_url": "", "business_phone_number_id": "123456789",
                    "business_access_token": "meta-token", "business_app_secret": "meta-app-secret",
                    "business_verify_token": "verify-me-please"})),
    )
    .await;
    let export = |body: Value| {
        Request::builder()
            .method("POST")
            .uri("/api/export")
            .header(header::COOKIE, c.cookie.clone().unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    // The admin's password is asked for again.
    let resp = c.app.clone().oneshot(export(json!({"password": "wrong"}))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    for without_passwords in [false, true] {
        let resp =
            c.app.clone().oneshot(export(json!({"password": "correct horse", "without_passwords": without_passwords}))).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment; filename=\"roomlog-"));
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();

        // It runs as a self-hosted database: same data and accounts, no sessions.
        let path = std::env::temp_dir().join(format!("roomlog-export-test-{}.db", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let conn = db::open(path.to_str().unwrap()).unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM rooms"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM users"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM sessions"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM users WHERE password_hash = '!'"), i64::from(without_passwords));
        // The church's Meta credentials go only with the passwords.
        let secrets = count(
            "SELECT COUNT(*) FROM settings WHERE key IN \
             ('whatsapp_business_access_token', 'whatsapp_business_app_secret', 'whatsapp_business_verify_token')",
        );
        assert_eq!(secrets, if without_passwords { 0 } else { 3 });
        drop(conn);
        remove_db(&path);
    }
    let log = c.ok("GET", "/api/audit", None).await.to_string();
    assert!(log.contains("church data downloaded") && log.contains("without staff passwords"), "{log}");

    // Only admins.
    c.ok(
        "POST",
        "/api/users",
        Some(json!({"username": "av", "display_name": "AV", "password": "long enough", "roles": ["av"], "active": true})),
    )
    .await;
    let mut av = c.same_system();
    av.login("av", "long enough").await;
    assert_eq!(av.call("POST", "/api/export", Some(json!({"password": "long enough"}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn people_can_download_what_is_held_about_them() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 4}))).await;
    admin
        .ok(
            "POST",
            "/api/users",
            Some(json!({"username": "office", "display_name": "Olive Office", "email": "olive@church.example",
                        "roles": ["bookings", "av"], "password": "password1"})),
        )
        .await;
    let mut office = admin.same_system();
    office.login("office", "password1").await;
    let mut public = admin.same_system();

    // A room booking, with a staff note and a decision on it.
    let tuesday = next_sunday() + Duration::days(2);
    let booking = public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(json!({"room_id": hall, "title": "Choir practice", "organiser_name": "Casey", "organisation": "Community Choir",
                        "email": "casey@example.org", "phone": "07700 900123", "notes": "We'll bring our own piano",
                        "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00"),
                        "needs": [{"type_id": mic, "quantity": 2}]})),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let booking_id = office.ok("GET", "/api/bookings", None).await[0]["id"].as_i64().unwrap();
    office.ok("PATCH", &format!("/api/bookings/{booking_id}"), Some(json!({"admin_notes": "Staff-only remark"}))).await;
    office
        .ok(
            "POST",
            &format!("/api/bookings/{booking_id}/status"),
            Some(json!({"status": "declined", "message": "Sorry, the hall is being painted"})),
        )
        .await;

    let (s, h, file) = public.call_with("GET", &format!("/api/public/bookings/{booking}/data"), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    let disposition = h[header::CONTENT_DISPOSITION].to_str().unwrap();
    assert!(disposition.starts_with(&format!("attachment; filename=\"roomlog-booking-{booking_id}-")), "{disposition}");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    let r = &file["request"];
    assert_eq!(r["your_name"], "Casey");
    assert_eq!(r["email"], "casey@example.org");
    assert_eq!(r["phone"], "07700 900123");
    assert_eq!(r["your_notes"], "We'll bring our own piano");
    assert_eq!(r["status"], "declined");
    assert_eq!(r["message_to_you"], "Sorry, the hall is being painted");
    assert_eq!(r["room"], "Main Hall");
    assert_eq!(r["equipment"][0]["quantity"], 2);
    for part in ["held_by", "why", "who_sees_it", "where_it_came_from", "how_long_it_is_kept", "your_rights"] {
        assert!(file["about"][part].as_str().is_some_and(|t| !t.is_empty()), "about.{part}: {file}");
    }
    let text = file.to_string();
    assert!(!text.contains("Staff-only remark"), "staff notes are left out");
    assert!(!text.contains("Olive Office"), "so is who decided");
    assert!(!text.contains(&booking), "and the status link's token");

    // An equipment loan, approved: the file says where to collect it.
    let loan = public
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({"organiser_name": "Pat", "email": "pat@example.org", "event_name": "Camp", "event_location": "The Woods",
                        "pickup_at": at(tuesday + Duration::days(1), "10:00"), "return_at": at(tuesday + Duration::days(2), "10:00"),
                        "items": [{"type_id": mic, "quantity": 3}]})),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let loan_id = office.ok("GET", "/api/loans", None).await[0]["id"].as_i64().unwrap();
    office.ok("PATCH", &format!("/api/loans/{loan_id}"), Some(json!({"admin_notes": "Staff-only remark"}))).await;
    office.ok("POST", &format!("/api/loans/{loan_id}/approve"), Some(json!({}))).await;
    let (s, h, file) = public.call_with("GET", &format!("/api/public/requests/{loan}/data"), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(h[header::CONTENT_DISPOSITION].to_str().unwrap().contains(&format!("roomlog-loan-{loan_id}-")));
    let r = &file["request"];
    assert_eq!(r["your_name"], "Pat");
    assert_eq!(r["event_location"], "The Woods");
    assert_eq!(r["status"], "approved");
    assert_eq!(r["equipment_asked_for"][0]["quantity"], 3);
    assert_eq!(r["equipment_set_aside"][0]["collect_from"], "Main Hall");
    assert!(!file.to_string().contains("Staff-only remark"));

    // Only with the right link.
    for path in ["/api/public/bookings/nope/data", "/api/public/requests/nope/data"] {
        assert_eq!(public.call("GET", path, None).await.0, StatusCode::NOT_FOUND, "{path}");
    }

    // Staff download their own account, with the requests they decided by reference only.
    assert_eq!(public.call("GET", "/api/me/data", None).await.0, StatusCode::UNAUTHORIZED);
    let (s, h, file) = office.call_with("GET", "/api/me/data", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(h[header::CONTENT_DISPOSITION].to_str().unwrap().contains("roomlog-my-account-"));
    assert_eq!(file["account"]["username"], "office");
    assert_eq!(file["account"]["email"], "olive@church.example");
    assert_eq!(file["account"]["roles"], json!(["bookings", "av"]));
    assert_eq!(file["signed_in_devices"].as_array().unwrap().len(), 1);
    let decided: Vec<&str> = file["requests_you_decided"].as_array().unwrap().iter().map(|d| d["request"].as_str().unwrap()).collect();
    assert_eq!(decided, [format!("Room booking #{booking_id}"), format!("Equipment loan #{loan_id}")]);
    let text = file.to_string();
    assert!(!text.contains("argon2") && !text.contains("password"), "no password hash");
    assert!(!text.contains(office.cookie.as_ref().unwrap().split('=').nth(1).unwrap()), "no session token");
    assert!(!text.contains("Casey") && !text.contains("pat@example.org"), "no organisers' details");
    // Each person gets their own.
    let mine = admin.ok("GET", "/api/me/data", None).await;
    assert_eq!(mine["account"]["username"], "admin");
    assert_eq!(mine["requests_you_decided"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn organisers_correct_and_delete_their_details_and_admins_pause_them() {
    let mut office = Client::new();
    office.login_admin().await;
    let hall = office.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let mic = office.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    office.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 4}))).await;
    let mut public = office.same_system();
    let day = next_sunday() + Duration::days(2);
    let book = |title: &str, start: String, end: String| {
        json!({"room_id": hall, "title": title, "organiser_name": "Casey", "email": "casey@example.org",
               "notes": "Bringing a piano", "start_at": start, "end_at": end})
    };
    let token = public.ok("POST", "/api/public/bookings", Some(book("Smith wedding", at(day, "10:00"), at(day, "12:00")))).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/public/bookings/{token}");
    let id = office.ok("GET", "/api/bookings", None).await[0]["id"].as_i64().unwrap();
    let staff_view = |v: &Value| v["booking"].clone();

    // See: the status page shows the contact details held, and what can be done.
    let s = public.ok("GET", &base, None).await;
    assert_eq!((s["email"].as_str(), s["phone"].as_str()), (Some("casey@example.org"), Some("")));
    assert_eq!(s["rights"], json!({"paused": false, "delete": "now"}));
    // Pausing isn't self-service: the organiser asks the church.
    assert_eq!(public.call("POST", &format!("{base}/pause"), Some(json!({"paused": true}))).await.0, StatusCode::NOT_FOUND);

    // Correct.
    let (st, _) = public.call("PUT", &format!("{base}/contact"), Some(json!({"organiser_name": "Casey", "email": "", "phone": ""}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "still needs a way to reach them");
    public
        .ok(
            "PUT",
            &format!("{base}/contact"),
            Some(json!({"organiser_name": "Casey Jones", "organisation": "Choir", "phone": "07700 900123"})),
        )
        .await;
    let b = staff_view(&office.ok("GET", &format!("/api/bookings/{id}"), None).await);
    assert_eq!(
        (b["organiser_name"].as_str(), b["email"].as_str(), b["phone"].as_str()),
        (Some("Casey Jones"), Some(""), Some("07700 900123"))
    );

    // Paused by an admin, as the organiser asked: staff see the request but not who it's from,
    // and can't decide it.
    let pause = |item: String, paused: bool| json!({"q": "Casey Jones", "items": [item], "paused": paused});
    office.ok("POST", "/api/data-requests/pause", Some(pause(format!("booking:{id}"), true))).await;
    let b = staff_view(&office.ok("GET", &format!("/api/bookings/{id}"), None).await);
    assert_eq!(b["paused"], true);
    assert_eq!(b["organiser_name"], "Paused at the organiser's request");
    assert_eq!(b["title"], "Paused request");
    assert_eq!((b["phone"].as_str(), b["notes"].as_str()), (Some(""), Some("")));
    assert_eq!(b["token"], "", "nor the status link, which would show them");
    let listed = office.ok("GET", "/api/bookings", None).await;
    assert!(!listed.to_string().contains("Casey"), "{listed}");
    for (method, path, body) in [
        ("POST", format!("/api/bookings/{id}/approve"), json!({})),
        ("POST", format!("/api/bookings/{id}/status"), json!({"status": "declined"})),
        ("PUT", format!("/api/bookings/{id}"), book("X", at(day, "10:00"), at(day, "12:00"))),
    ] {
        let (st, v) = office.call(method, &path, Some(body)).await;
        assert_eq!(st, StatusCode::CONFLICT, "{method} {path}: {v}");
        assert!(v["error"].as_str().unwrap().contains("paused"));
    }
    // The organiser still sees everything, and that it's paused; an admin resumes it.
    let s = public.ok("GET", &base, None).await;
    assert_eq!((s["organiser_name"].as_str(), s["rights"]["paused"].as_bool()), (Some("Casey Jones"), Some(true)));
    office.ok("POST", "/api/data-requests/pause", Some(pause(format!("booking:{id}"), false))).await;
    assert_eq!(staff_view(&office.ok("GET", &format!("/api/bookings/{id}"), None).await)["title"], "Smith wedding");

    // Once approved and still to happen, deleting means cancelling.
    office.ok("POST", &format!("/api/bookings/{id}/approve"), Some(json!({}))).await;
    assert_eq!(public.ok("GET", &base, None).await["rights"], json!({"paused": false, "delete": "cancel"}));
    let (st, v) = public.call("POST", &format!("{base}/delete"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["detail"]["needs_cancel"], true);

    // Cancel and delete: the room record stays, the person is gone, and so is the link.
    public.ok("POST", &format!("{base}/delete"), Some(json!({"cancel": true}))).await;
    assert_eq!(public.call("GET", &base, None).await.0, StatusCode::NOT_FOUND);
    let b = staff_view(&office.ok("GET", &format!("/api/bookings/{id}"), None).await);
    assert_eq!(b["status"], "cancelled");
    assert_eq!(b["anonymised"], true);
    assert_eq!(b["organiser_name"], "Removed");
    assert_eq!(b["title"], format!("Booking #{id}"));
    assert_eq!(b["decided_by"], "");
    assert_eq!((b["room_id"].as_i64(), b["start_at"].as_str()), (Some(hall), Some(format!("{}:00", at(day, "10:00")).as_str())));
    let text = office.ok("GET", "/api/bookings", None).await.to_string();
    for gone in ["Casey", "Choir", "07700", "piano", "Smith"] {
        assert!(!text.contains(gone), "{gone} in {text}");
    }

    // A pending request is cancelled as it's deleted.
    let t2 = public.ok("POST", "/api/public/bookings", Some(book("Party", at(day, "14:00"), at(day, "15:00")))).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    public.ok("POST", &format!("/api/public/bookings/{t2}/delete"), Some(json!({}))).await;
    let all = office.ok("GET", "/api/bookings", None).await;
    let party = all.as_array().unwrap().iter().find(|b| b["start_at"] == format!("{}:00", at(day, "14:00"))).unwrap();
    assert_eq!((party["status"].as_str(), party["organiser_name"].as_str()), (Some("cancelled"), Some("Removed")));

    // Loans: the same, and while the equipment is out the details can't be deleted.
    let loan = public
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({"organiser_name": "Pat", "email": "pat@example.org", "event_name": "Camp", "event_location": "Woods",
                        "pickup_at": at(day + Duration::days(1), "10:00"), "return_at": at(day + Duration::days(2), "10:00"),
                        "items": [{"type_id": mic, "quantity": 2}]})),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let lbase = format!("/api/public/requests/{loan}");
    let lid = office.ok("GET", "/api/loans", None).await[0]["id"].as_i64().unwrap();
    public.ok("PUT", &format!("{lbase}/contact"), Some(json!({"organiser_name": "Pat Lee", "email": "pat@example.org"}))).await;
    office.ok("POST", "/api/data-requests/pause", Some(json!({"q": "Pat Lee", "items": [format!("loan:{lid}")], "paused": true}))).await;
    let listed = office.ok("GET", "/api/loans", None).await;
    assert_eq!(listed[0]["organiser_name"], "Paused at the organiser's request");
    assert!(!listed.to_string().contains("Camp"), "{listed}");
    let l = office.ok("GET", &format!("/api/loans/{lid}"), None).await;
    assert!(!l.to_string().contains("Pat") && !l.to_string().contains(&loan), "{l}");
    assert_eq!(office.call("POST", &format!("/api/loans/{lid}/approve"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    office.ok("POST", "/api/data-requests/pause", Some(json!({"q": "Pat Lee", "items": [format!("loan:{lid}")], "paused": false}))).await;
    office.ok("POST", &format!("/api/loans/{lid}/approve"), Some(json!({}))).await;
    office.ok("POST", &format!("/api/loans/{lid}/status"), Some(json!({"status": "collected"}))).await;
    assert_eq!(public.ok("GET", &lbase, None).await["rights"], json!({"paused": false, "delete": "no"}));
    assert_eq!(public.call("POST", &format!("{lbase}/delete"), Some(json!({"cancel": true}))).await.0, StatusCode::CONFLICT);
    office.ok("POST", &format!("/api/loans/{lid}/status"), Some(json!({"status": "returned"}))).await;
    assert_eq!(public.ok("GET", &lbase, None).await["rights"]["delete"], "now");
    public.ok("POST", &format!("{lbase}/delete"), Some(json!({}))).await;
    assert_eq!(public.call("GET", &lbase, None).await.0, StatusCode::NOT_FOUND);
    let l = office.ok("GET", &format!("/api/loans/{lid}"), None).await;
    assert_eq!((l["loan"]["status"].as_str(), l["loan"]["anonymised"].as_bool()), (Some("returned"), Some(true)));
    assert!(!l.to_string().contains("Pat") && !l.to_string().contains("Camp"), "{l}");
    assert_eq!(l["loan"]["allocations"][0]["quantity"], 2, "the equipment record stays");
}

#[tokio::test]
async fn privacy_notice_settings_and_public_names() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let mut public = admin.same_system();

    // The notice RoomLog writes, from the church's settings.
    let p = admin.ok("GET", "/api/settings/data-protection", None).await;
    assert_eq!((p["retention_months"].as_i64(), p["contact_email"].as_str()), (Some(12), Some("")));
    for (field, value) in
        [("retention_months", json!(0)), ("retention_months", json!(73)), ("audit_months", json!(3)), ("contact_email", json!("nope"))]
    {
        let mut b = p.clone();
        b[field] = value;
        assert_eq!(admin.call("PUT", "/api/settings/data-protection", Some(b)).await.0, StatusCode::BAD_REQUEST, "{field}");
    }
    let mut b = p.clone();
    b["contact_email"] = json!("office@church.example");
    b["retention_months"] = json!(18);
    b["notice_text"] = json!("Registered charity 123456");
    admin.ok("PUT", "/api/settings/data-protection", Some(b)).await;
    let notice = public.ok("GET", "/api/public/privacy", None).await.to_string();
    for expect in ["office@church.example", "18 months", "Registered charity 123456", "ico.org.uk", "stop using your details for a while"] {
        assert!(notice.contains(expect), "{expect} in {notice}");
    }
    let info = public.ok("GET", "/api/public/info", None).await;
    assert_eq!(info["privacy"], json!({"retention_months": 18, "notice_url": "/privacy"}));
    // Only admins change it; single-church servers don't ask for terms.
    admin.ok("POST", "/api/users", Some(json!({"username": "av", "display_name": "AV", "roles": ["av"], "password": "password1"}))).await;
    let mut av = admin.same_system();
    av.login("av", "password1").await;
    assert_eq!(av.call("PUT", "/api/settings/data-protection", Some(p.clone())).await.0, StatusCode::FORBIDDEN);
    let me = admin.ok("GET", "/api/me", None).await;
    assert_eq!((me["hosted"].as_bool(), me["terms_to_accept"].clone()), (Some(false), Value::Null));
    assert_eq!(admin.call("POST", "/api/terms/accept", None).await.0, StatusCode::NOT_FOUND);

    // Group contacts: whether they've been told.
    let g = admin.ok("POST", "/api/groups", Some(json!({"name": "Youth", "contact_name": "Sam", "contact_informed": true}))).await;
    assert_eq!(g["contact_informed"], true);
    let gid = g["id"].as_i64().unwrap();
    admin.ok("PUT", &format!("/api/groups/{gid}"), Some(json!({"name": "Youth", "contact_name": "Sam", "contact_informed": false}))).await;
    assert_eq!(admin.ok("GET", "/api/groups", None).await[0]["contact_informed"], false);

    // Church events of a regular group show as "Booked" unless staff choose otherwise.
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let day = next_sunday() + Duration::days(1);
    let event = |title: &str, group: Option<i64>, start: &str, public_title: Option<bool>| {
        let mut e = json!({"title": title, "room_id": hall, "group_id": group, "start_date": day.to_string(),
                           "start_time": start, "duration_minutes": 60, "recurrence": "none"});
        if let Some(p) = public_title {
            e["public_title"] = json!(p);
        }
        e
    };
    admin.ok("POST", "/api/events", Some(event("Bereavement support", Some(gid), "10:00", None))).await;
    admin.ok("POST", "/api/events", Some(event("Coffee morning", None, "12:00", None))).await;
    admin.ok("POST", "/api/events", Some(event("Choir", Some(gid), "14:00", Some(true)))).await;
    let cal = public.ok("GET", &format!("/api/public/availability?from={day}&days=1"), None).await.to_string();
    assert!(!cal.contains("Bereavement"), "{cal}");
    assert!(cal.contains("Coffee morning") && cal.contains("Choir") && cal.contains("Booked"), "{cal}");
    let events = admin.ok("GET", "/api/events", None).await;
    let flag = |t: &str| events.as_array().unwrap().iter().find(|e| e["title"] == t).unwrap()["public_title"].clone();
    assert_eq!((flag("Bereavement support"), flag("Coffee morning")), (json!(false), json!(true)));
}

/// A single-church system whose database the test can also reach directly.
fn system_with_store(require_admin_2fa: bool) -> (Client, std::sync::Arc<crate::tenancy::Store>) {
    let conn = db::open(":memory:").unwrap();
    auth::create_user(&conn, "admin", "Admin", "correct horse", &[Role::Admin]).unwrap();
    let state = api::AppState::new(conn, true).with_require_admin_2fa(require_admin_2fa);
    let store = state.store.clone();
    (Client { app: app(state), cookie: None, host: None }, store)
}

fn sql(store: &crate::tenancy::Store, statement: &str) {
    let crate::tenancy::Store::Single(db) = store else { panic!("single mode") };
    db.conn().execute_batch(statement).unwrap();
}

#[tokio::test]
async fn two_factor_sign_in_devices_and_the_activity_log() {
    let (mut admin, store) = system_with_store(false);
    admin.login_admin().await;

    // Security headers on pages and the API; HSTS when cookies are secure.
    for path in ["/", "/api/me"] {
        let (_, h, _) = admin.call_with("GET", path, None, &[]).await;
        assert!(h["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"), "{path}");
        assert_eq!(h["referrer-policy"], "no-referrer");
        assert!(h.contains_key("strict-transport-security"));
    }

    // Set up two-factor sign-in: the first code from the app turns it on.
    let s = admin.ok("POST", "/api/me/2fa/setup", None).await;
    let secret = s["secret"].as_str().unwrap().to_string();
    assert!(s["uri"].as_str().unwrap().starts_with("otpauth://totp/") && s["qr_svg"].as_str().unwrap().contains("<svg"));
    assert_eq!(admin.call("POST", "/api/me/2fa/confirm", Some(json!({"code": "000000"}))).await.0, StatusCode::BAD_REQUEST);
    let r = admin.ok("POST", "/api/me/2fa/confirm", Some(json!({"code": crate::totp::current_code(&secret, 0)}))).await;
    let codes: Vec<String> = r["recovery_codes"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect();
    assert_eq!(codes.len(), 10);
    assert_eq!(admin.ok("GET", "/api/me", None).await["two_factor"], true);

    // Logging in now needs a code too, used once only.
    admin.ok("POST", "/api/logout", None).await;
    let login = |code: &str| json!({"username": "admin", "password": "correct horse", "code": code});
    let (st, v) = admin.call("POST", "/api/login", Some(login(""))).await;
    assert_eq!((st, v["detail"]["needs_code"].as_bool()), (StatusCode::UNAUTHORIZED, Some(true)));
    let (st, _) = admin.call("POST", "/api/login", Some(login(&crate::totp::current_code(&secret, 0)))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "the code that turned it on was just used");
    admin.ok("POST", "/api/login", Some(login(&crate::totp::current_code(&secret, 1)))).await;
    // A recovery code works once.
    let mut phone = admin.same_system();
    let v = phone.ok("POST", "/api/login", Some(login(&codes[0].to_lowercase()))).await;
    assert_eq!(v["recovery_codes_left"], 9);
    assert_eq!(phone.call("POST", "/api/login", Some(login(&codes[0]))).await.0, StatusCode::UNAUTHORIZED);

    // Devices: both sessions are listed; log the other one out.
    let list = admin.ok("GET", "/api/me/sessions", None).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list.as_array().unwrap().iter().filter(|s| s["this_device"] == true).count(), 1);
    admin.ok("POST", "/api/me/sessions/others", None).await;
    assert_eq!(phone.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);

    // A week unused, and the session ends.
    sql(&store, "UPDATE sessions SET last_seen_at = '2000-01-01T00:00:00'");
    assert_eq!(admin.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    admin.ok("POST", "/api/login", Some(login(&codes[1]))).await;

    // An admin can turn another account's two-factor sign-in off (lost phone).
    admin.ok("POST", "/api/users", Some(json!({"username": "sam", "display_name": "Sam", "roles": ["av"], "password": "password1"}))).await;
    let mut sam = admin.same_system();
    sam.login("sam", "password1").await;
    let s = sam.ok("POST", "/api/me/2fa/setup", None).await;
    sam.ok("POST", "/api/me/2fa/confirm", Some(json!({"code": crate::totp::current_code(s["secret"].as_str().unwrap(), 0)}))).await;
    let users = admin.ok("GET", "/api/users", None).await;
    let sam_row = users.as_array().unwrap().iter().find(|u| u["username"] == "sam").unwrap().clone();
    assert_eq!(sam_row["two_factor"], true);
    let mut body = sam_row.clone();
    body["reset_2fa"] = json!(true);
    admin.ok("PUT", &format!("/api/users/{}", sam_row["id"]), Some(body)).await;
    assert_eq!(sam.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED, "logged out");
    sam.login("sam", "password1").await;
    assert_eq!(sam.ok("GET", "/api/me", None).await["two_factor"], false);

    // The activity log has it all, with shortened addresses and nobody's details; admins only.
    let log = admin.ok("GET", "/api/audit", None).await;
    let actions: Vec<&str> = log.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for a in ["login", "login failed", "logout", "two-factor sign-in on", "account created", "account changed", "logged out other devices"]
    {
        assert!(actions.contains(&a), "{a} in {actions:?}");
    }
    assert!(log.to_string().contains("two-factor sign-in turned off"));
    assert!(!log.to_string().contains("correct horse") && !log.to_string().contains("password1"));
    assert_eq!(sam.call("GET", "/api/audit", None).await.0, StatusCode::FORBIDDEN);
    let mine = sam.ok("GET", "/api/me/data", None).await;
    assert!(mine["activity"].as_array().is_some_and(|a| !a.is_empty()), "the account's own download includes its activity");
}

#[tokio::test]
async fn admins_can_be_required_to_use_two_factor() {
    let (mut admin, _store) = system_with_store(true);
    admin.login_admin().await;
    let me = admin.ok("GET", "/api/me", None).await;
    assert_eq!(me["must_set_up_2fa"], true);
    let (st, v) = admin.call("GET", "/api/rooms", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let s = admin.ok("POST", "/api/me/2fa/setup", None).await;
    admin.ok("POST", "/api/me/2fa/confirm", Some(json!({"code": crate::totp::current_code(s["secret"].as_str().unwrap(), 0)}))).await;
    admin.ok("GET", "/api/rooms", None).await;
    assert_eq!(admin.call("POST", "/api/me/2fa/off", Some(json!({"password": "correct horse"}))).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn sessions_are_kept_hashed_and_sensitive_changes_need_more_than_a_session() {
    use sha2::{Digest, Sha256};
    let (mut admin, store) = system_with_store(false);
    admin.login_admin().await;

    // The database keeps a hash of the session token, and the hash doesn't log anyone in.
    let token = admin.cookie.as_ref().unwrap().split_once('=').unwrap().1.to_string();
    let crate::tenancy::Store::Single(db) = &*store else { panic!("single mode") };
    let stored: Vec<String> =
        db.conn().prepare("SELECT token FROM sessions").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let hashed: String = Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(stored, vec![hashed.clone()]);
    let mut thief = admin.same_system();
    thief.cookie = Some(format!("roomlog_session={hashed}"));
    assert_eq!(thief.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(admin.ok("GET", "/api/me/sessions", None).await[0]["this_device"], true);

    // With two-factor sign-in on, the password alone can't make new recovery codes or turn it off.
    let s = admin.ok("POST", "/api/me/2fa/setup", None).await;
    let secret = s["secret"].as_str().unwrap().to_string();
    let r = admin.ok("POST", "/api/me/2fa/confirm", Some(json!({"code": crate::totp::current_code(&secret, 0)}))).await;
    let codes: Vec<String> = r["recovery_codes"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect();
    let with = |code: &str| json!({"password": "correct horse", "code": code});
    for path in ["/api/me/2fa/recovery", "/api/me/2fa/off"] {
        assert_eq!(admin.call("POST", path, Some(json!({"password": "correct horse"}))).await.0, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(admin.call("POST", path, Some(with("000000"))).await.0, StatusCode::BAD_REQUEST, "{path}");
    }
    // A recovery code will do (a lost phone), and so will the app's next code.
    let fresh = admin.ok("POST", "/api/me/2fa/recovery", Some(with(&codes[0]))).await;
    assert_eq!(fresh["recovery_codes"].as_array().unwrap().len(), 10);
    admin.ok("POST", "/api/me/2fa/off", Some(with(&crate::totp::current_code(&secret, 1)))).await;
    assert_eq!(admin.ok("GET", "/api/me", None).await["two_factor"], false);

    // Wrong passwords when asked to confirm count like failed logins: once the budget is used
    // up, even the right password waits, and nothing happens.
    let mut limited = false;
    for _ in 0..12 {
        let (st, _) = admin.call("POST", "/api/me/delete", Some(json!({"password": "wrong guess"}))).await;
        if st == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    assert!(limited, "guessing is limited");
    assert_eq!(admin.call("POST", "/api/me/delete", Some(json!({"password": "correct horse"}))).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(auth::user_count(&db.conn()).unwrap(), 1, "the account is still there");
    let log = admin.ok("GET", "/api/audit", None).await.to_string();
    assert!(log.contains("confirmation failed") && log.contains("wrong two-factor code"), "{log}");
}

#[test]
fn the_daily_clean_up_removes_details_after_the_retention_period() {
    let mut conn = db::open(":memory:").unwrap();
    let ago = |months: i64| {
        let t = api::now(&conn) - Duration::days(months * 31);
        (db::fmt_dt(t), t.date().format("%Y-%m-%d").to_string())
    };
    let (old, old_day) = ago(13);
    let (recent, recent_day) = ago(11);
    let (ancient, _) = ago(30);
    let booking = |id: i64, status: &str, start: &str, decided: &str, hold: &str| {
        format!(
            "INSERT INTO bookings(id, token, status, room_id, title, organiser_name, email, start_date, start_time,
                                  duration_minutes, recurrence, decided_at, created_at, updated_at, hold_reason)
             VALUES ({id}, 't{id}', '{status}', 1, 'Event {id}', 'Person {id}', 'p{id}@example.org', '{start}', '10:00', 60,
                     'none', '{decided}', '{decided}', '{decided}', '{hold}');"
        )
    };
    let loan = |id: i64, status: &str, ret: &str, updated: &str| {
        format!(
            "INSERT INTO loans(id, token, status, organiser_name, email, event_name, pickup_at, return_at, created_at, updated_at)
             VALUES ({id}, 'l{id}', '{status}', 'Borrower {id}', 'b{id}@example.org', 'Camp {id}', '{ret}', '{ret}', '{updated}', '{updated}');"
        )
    };
    conn.execute_batch(&[
        "INSERT INTO rooms(id, name) VALUES (1, 'Hall');".to_string(),
        booking(1, "declined", &recent_day, &old, ""),   // declined 13 months ago: goes
        booking(2, "declined", &recent_day, &recent, ""), // declined 11 months ago: stays
        booking(3, "approved", &old_day, &old, ""),      // happened 13 months ago: goes
        booking(4, "approved", &old_day, &old, "Insurance claim"), // held: stays
        booking(5, "pending", &old_day, &old, ""),       // never decided, date long past: goes
        loan(1, "returned", &old, &old),
        loan(2, "collected", &ancient, &ancient),        // equipment still out: stays
        loan(3, "returned", &recent, &recent),
        format!("INSERT INTO events(id, title, room_id, start_date, start_time, duration_minutes, recurrence)
                 VALUES (9, 'Event 3', 1, '{old_day}', '10:00', 60, 'none'); UPDATE bookings SET event_id = 9 WHERE id = 3;"),
        "INSERT INTO users(id, username, display_name, password_hash, roles, created_at) VALUES (1, 'a', 'A', 'x', 'admin', '2020-01-01T00:00:00');".into(),
        "INSERT INTO sessions(token, user_id, expires_at) VALUES ('expired', 1, '2001-01-01T00:00:00'), ('live', 1, '2999-01-01T00:00:00');".into(),
        format!("INSERT INTO audit_log(at, action) VALUES ('{ancient}', 'old'), ('{recent}', 'recent');"),
    ].concat())
    .unwrap();

    let s = crate::maintenance::run(&mut conn).unwrap();
    assert_eq!((s.bookings, s.loans, s.sessions), (3, 1, 1), "{s:?}");
    let names = |table: &str| -> Vec<String> {
        let mut stmt = conn.prepare(&format!("SELECT organiser_name FROM {table} ORDER BY id")).unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(names("bookings"), ["Removed", "Person 2", "Removed", "Person 4", "Removed"]);
    assert_eq!(names("loans"), ["Removed", "Borrower 2", "Borrower 3"]);
    let one = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!(one("SELECT title FROM events WHERE id = 9"), "Booking #3", "the room record stays, without the name");
    assert_eq!(one("SELECT group_concat(action) FROM audit_log WHERE action <> 'retention clean-up'"), "recent");
    assert!(one("SELECT detail FROM audit_log WHERE action = 'retention clean-up'").contains("3 room bookings and 1 loans"));
    // Nothing more to do: nothing is written.
    let changes_before = conn.total_changes();
    assert_eq!(crate::maintenance::run(&mut conn).unwrap(), crate::maintenance::Summary::default());
    assert_eq!(conn.total_changes(), changes_before);

    // A shorter setting removes more.
    db::set_setting(&conn, "retention_months", "6").unwrap();
    assert_eq!(crate::maintenance::run(&mut conn).unwrap().bookings, 1);
}

#[tokio::test]
async fn admins_answer_data_requests_for_people_without_a_link() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 4}))).await;
    let mut public = admin.same_system();
    let day = next_sunday() + Duration::days(2);
    public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(json!({"room_id": hall, "title": "Choir", "organiser_name": "Sam Jones",
            "email": "sam@example.org", "phone": "07700 900123", "start_at": at(day, "10:00"), "end_at": at(day, "11:00")})),
        )
        .await;
    public
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({"organiser_name": "Sam Jones", "phone": "+44 7700 900123", "event_name": "Camp",
            "pickup_at": at(day + Duration::days(1), "10:00"), "return_at": at(day + Duration::days(2), "10:00"),
            "items": [{"type_id": mic, "quantity": 1}]})),
        )
        .await;
    admin.ok("POST", "/api/groups", Some(json!({"name": "Youth", "contact_name": "Sam Jones", "contact_email": "SAM@example.org"}))).await;
    admin.ok("PATCH", "/api/bookings/1", Some(json!({"admin_notes": "Sam asked for the piano"}))).await;

    // Found by email (any case), and by phone written another way.
    let found = admin.ok("GET", "/api/data-requests?q=sam@example.org", None).await;
    let kinds: Vec<&str> = found.as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["booking", "group"]);
    let found = admin.ok("GET", "/api/data-requests?q=07700%20900%20123", None).await;
    let kinds: Vec<&str> = found.as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["booking", "loan"]);
    assert_eq!(admin.call("GET", "/api/data-requests?q=sa", None).await.0, StatusCode::BAD_REQUEST);

    // A copy of what Sam gave and what was decided; staff's private notes stay out.
    let (st, _, file) = admin.call_with("POST", "/api/data-requests/export", Some(json!({"q": "Sam Jones"})), &[]).await;
    assert_eq!(st, StatusCode::OK);
    let text = file.to_string();
    assert!(text.contains("sam@example.org") && text.contains("Camp"), "{text}");
    assert!(!text.contains("Sam asked for the piano") && !text.contains("staff_notes"), "{text}");
    assert_eq!(file["records"].as_array().unwrap().len(), 3);

    // Hold one past the retention period; pause another; then erase.
    admin.ok("POST", "/api/data-requests/hold", Some(json!({"q": "Sam Jones", "items": ["booking:1"], "reason": "Complaint"}))).await;
    admin.ok("POST", "/api/data-requests/pause", Some(json!({"q": "Sam Jones", "items": ["loan:1"], "paused": true}))).await;
    let found = admin.ok("GET", "/api/data-requests?q=Sam%20Jones", None).await;
    assert_eq!(found[0]["held"], "Complaint");
    assert_eq!(found[1]["paused"], true);
    let r = admin.ok("POST", "/api/data-requests/erase", Some(json!({"q": "Sam Jones"}))).await;
    assert_eq!(r["erased"], 3);
    assert_eq!(admin.ok("GET", "/api/data-requests?q=Sam%20Jones", None).await, json!([]));
    assert_eq!(admin.ok("GET", "/api/groups", None).await[0]["contact_name"], "");
    assert_eq!(admin.ok("GET", "/api/bookings/1", None).await["booking"]["organiser_name"], "Removed");
    let log = admin.ok("GET", "/api/audit", None).await.to_string();
    assert!(log.contains("data request: erased") && !log.contains("Sam"), "the log says what, not who: {log}");

    // Admins only, and never the last admin's account.
    admin.ok("POST", "/api/users", Some(json!({"username": "av", "display_name": "AV", "roles": ["av"], "password": "password1"}))).await;
    let mut av = admin.same_system();
    av.login("av", "password1").await;
    assert_eq!(av.call("GET", "/api/data-requests?q=Admin", None).await.0, StatusCode::FORBIDDEN);
    let (st, _) = admin.call("POST", "/api/data-requests/erase", Some(json!({"q": "Admin"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "includes their own account");
}

#[tokio::test]
async fn staff_see_contact_details_only_for_their_role() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 4}))).await;
    for (u, r) in [("office", "bookings"), ("sound", "av")] {
        admin.ok("POST", "/api/users", Some(json!({"username": u, "display_name": u, "roles": [r], "password": "password1"}))).await;
    }
    let (mut office, mut sound) = (admin.same_system(), admin.same_system());
    office.login("office", "password1").await;
    sound.login("sound", "password1").await;
    let g = admin
        .ok(
            "POST",
            "/api/groups",
            Some(json!({"name": "Youth", "contact_name": "Sam", "contact_phone": "0700 111", "contact_email": "sam@example.org"})),
        )
        .await;
    let mut public = admin.same_system();
    let day = next_sunday() + Duration::days(2);
    public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(json!({"room_id": hall, "title": "Talk", "organiser_name": "Kim", "organisation": "Club",
            "email": "kim@example.org", "start_at": at(day, "10:00"), "end_at": at(day, "11:00")})),
        )
        .await;
    public
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({"organiser_name": "Pat", "email": "pat@example.org", "event_name": "Camp",
            "pickup_at": at(day + Duration::days(1), "10:00"), "return_at": at(day + Duration::days(2), "10:00"),
            "items": [{"type_id": mic, "quantity": 1}]})),
        )
        .await;

    // Room bookings: the office sees how to reach the organiser; the AV team sees who it is.
    assert_eq!(office.ok("GET", "/api/bookings/1", None).await["booking"]["email"], "kim@example.org");
    let b = sound.ok("GET", "/api/bookings/1", None).await;
    assert_eq!((b["booking"]["organiser_name"].as_str(), b["booking"]["email"].as_str()), (Some("Kim"), Some("")));
    assert!(!sound.ok("GET", "/api/bookings", None).await.to_string().contains("kim@example.org"));
    // Loans: the other way round.
    assert_eq!(sound.ok("GET", "/api/loans/1", None).await["loan"]["email"], "pat@example.org");
    assert_eq!(office.ok("GET", "/api/loans/1", None).await["loan"]["email"], "");
    // Group contacts: the AV team (who ask them to manage with less) and admins.
    assert_eq!(sound.ok("GET", "/api/groups", None).await[0]["contact_phone"], "0700 111");
    let groups = office.ok("GET", "/api/groups", None).await;
    assert_eq!((groups[0]["contact_name"].as_str(), groups[0]["contact_phone"].as_str()), (Some("Sam"), Some("")));
    assert!(!office.ok("GET", &format!("/api/schedule?from={day}"), None).await.to_string().contains("0700 111"));
    // Saving a group without seeing its phone and email keeps them.
    let mut edit = groups[0].clone();
    edit["notes"] = json!("Meets on Fridays");
    office.ok("PUT", &format!("/api/groups/{}", g["id"]), Some(edit)).await;
    assert_eq!(admin.ok("GET", "/api/groups", None).await[0]["contact_email"], "sam@example.org");
}

#[tokio::test]
async fn hosted_churches_can_close_themselves() {
    let (app, store, dir) = multi_server("close");
    let mut grace = client_at(&app, "grace.roomlog.test");
    grace.login("admin", "correct horse").await;
    let (st, _) = grace.call("POST", "/api/church/close", Some(json!({"password": "correct horse", "name": "Wrong"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let r = grace.ok("POST", "/api/church/close", Some(json!({"password": "correct horse", "name": "grace church"}))).await;
    assert!(r["delete_after"].as_str().is_some());
    // Closed at once: nobody can use it.
    assert_eq!(grace.call("GET", "/api/public/info", None).await.0, StatusCode::FORBIDDEN);
    let m = store.multi().unwrap();
    let id = m.find("grace").unwrap().unwrap().id;
    assert!(m.closing(id).unwrap().is_some());
    // Resuming (the operator) keeps it.
    m.set_status("grace", "active").unwrap();
    assert!(m.closing(id).unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restoring_an_older_copy_doesnt_bring_erased_data_back() {
    let dir = std::env::temp_dir().join(format!("roomlog-journal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let live = db::open(dir.join("live.db").to_str().unwrap()).unwrap();
    live.execute_batch(
        "INSERT INTO rooms(id, name) VALUES (1, 'Hall');
         INSERT INTO bookings(id, token, status, room_id, title, organiser_name, email, start_date, start_time,
                              duration_minutes, recurrence, created_at, updated_at)
         VALUES (1, 'tok1', 'declined', 1, 'Smith wedding', 'Casey', 'c@example.org', '2026-01-01', '10:00', 60, 'none',
                 '2025-12-01T10:00:00', '2025-12-01T10:00:00'),
                (2, 'tok2', 'declined', 1, 'Party', 'Robin', 'r@example.org', '2026-01-02', '10:00', 60, 'none',
                 '2025-12-02T10:00:00', '2025-12-02T10:00:00');
         INSERT INTO groups(id, name, contact_name, contact_phone) VALUES (1, 'Youth', 'Sam', '0700');",
    )
    .unwrap();
    // Yesterday's copy, made before anything was erased.
    let old_path = dir.join("old.db");
    live.execute("VACUUM INTO ?1", [old_path.to_str().unwrap()]).unwrap();

    // Since then: Casey deleted their details, Robin's request was deleted (and its id 2 reused
    // by a new request), and the group contact asked to be removed.
    crate::privacy::journal(&live, "bookings", 1).unwrap();
    crate::privacy::depersonalise_booking(&live, 1).unwrap();
    crate::privacy::forget_booking(&live, 2).unwrap();
    live.execute_batch(
        "INSERT INTO bookings(id, token, status, room_id, title, organiser_name, email, start_date, start_time,
                              duration_minutes, recurrence, created_at, updated_at)
         VALUES (2, 'tok3', 'pending', 1, 'New', 'Kim', 'k@example.org', '2026-02-01', '10:00', 60, 'none',
                 '2026-01-15T10:00:00', '2026-01-15T10:00:00');",
    )
    .unwrap();
    crate::privacy::note_erasure(&live, "clear-group-contact", 1).unwrap();
    crate::privacy::clear_group_contact(&live, 1).unwrap();

    // Restoring yesterday's copy: everything erased since is erased again.
    let old = db::open(old_path.to_str().unwrap()).unwrap();
    assert_eq!(crate::privacy::apply_journal(&old, &live).unwrap(), 3);
    let text = |c: &rusqlite::Connection, sql: &str| c.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!(text(&old, "SELECT organiser_name || '|' || email || '|' || title FROM bookings WHERE id = 1"), "Removed||Booking #1");
    assert_eq!(old.query_row("SELECT COUNT(*) FROM bookings WHERE id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(text(&old, "SELECT contact_name || contact_phone FROM groups WHERE id = 1"), "");
    // Applying it again changes nothing; and the new request that reused id 2 is never touched.
    assert_eq!(crate::privacy::apply_journal(&old, &live).unwrap(), 0);
    assert_eq!(crate::privacy::apply_journal(&live, &live).unwrap(), 0);
    assert_eq!(text(&live, "SELECT organiser_name FROM bookings WHERE id = 2"), "Kim");
    drop((old, live));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn staff_manage_their_own_account() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let room = admin.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    for (u, n) in [("olive", "Olive Office"), ("sam", "Sam Sound")] {
        admin
            .ok("POST", "/api/users", Some(json!({"username": u, "display_name": n, "roles": ["bookings"], "password": "password1"})))
            .await;
    }
    let mut olive = admin.same_system();
    olive.login("olive", "password1").await;

    // Correct their own name and email.
    olive.ok("PUT", "/api/me", Some(json!({"display_name": "Olive Smith", "email": "olive@church.example"}))).await;
    let me = olive.ok("GET", "/api/me", None).await;
    assert_eq!((me["display_name"].as_str(), me["email"].as_str()), (Some("Olive Smith"), Some("olive@church.example")));
    assert_eq!(olive.call("PUT", "/api/me", Some(json!({"display_name": " "}))).await.0, StatusCode::BAD_REQUEST);

    // Olive decides a request. There's no self-service pause (an admin can turn a login off).
    let day = next_sunday() + Duration::days(3);
    let mut public = admin.same_system();
    public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(json!({"room_id": room, "title": "Talk", "organiser_name": "Kim", "email": "k@example.org",
                        "start_at": at(day, "10:00"), "end_at": at(day, "11:00")})),
        )
        .await;
    let id = olive.ok("GET", "/api/bookings", None).await[0]["id"].as_i64().unwrap();
    olive.ok("POST", &format!("/api/bookings/{id}/status"), Some(json!({"status": "declined"}))).await;
    assert_eq!(olive.call("POST", "/api/me/pause", Some(json!({"password": "password1"}))).await.0, StatusCode::NOT_FOUND);

    // She deletes her account.
    assert_eq!(olive.call("POST", "/api/me/delete", Some(json!({"password": "wrong"}))).await.0, StatusCode::BAD_REQUEST);
    olive.ok("POST", "/api/me/delete", Some(json!({"password": "password1"}))).await;
    assert_eq!(olive.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        olive.call("POST", "/api/login", Some(json!({"username": "olive", "password": "password1"}))).await.0,
        StatusCode::UNAUTHORIZED
    );
    let b = admin.ok("GET", &format!("/api/bookings/{id}"), None).await;
    assert_eq!(b["booking"]["decided_by"], "Former staff member", "her name goes from what she decided");
    assert!(!admin.ok("GET", "/api/users", None).await.to_string().contains("olive"));

    // The last admin can't.
    let (st, v) = admin.call("POST", "/api/me/delete", Some(json!({"password": "correct horse"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(admin.ok("GET", "/api/me", None).await["username"], "admin", "still logged in");
}

#[test]
fn check_file_accepts_usable_databases_and_rejects_the_rest() {
    let dir = std::env::temp_dir().join(format!("roomlog-checkfile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| dir.join(name);
    let err = |name: &str| db::check_file(&file(name)).unwrap_err();

    // A current database, with counts.
    {
        let conn = db::open(file("good.db").to_str().unwrap()).unwrap();
        conn.execute("INSERT INTO rooms(name) VALUES ('Main Hall'), ('Chapel')", []).unwrap();
    }
    let check = db::check_file(&file("good.db")).unwrap();
    assert_eq!(check.version, db::schema_version());
    assert_eq!(check.counts.0.iter().find(|(t, _)| *t == "rooms"), Some(&("rooms", 2)));
    assert!(check.counts.to_string().contains("2 rooms"));

    // An older release's file is fine (it's upgraded when opened) and isn't changed by checking.
    drop(db::open_at_version(file("old.db").to_str().unwrap(), 0).unwrap());
    assert_eq!(db::check_file(&file("old.db")).unwrap().version, 0);
    assert_eq!(db::check_file(&file("old.db")).unwrap().version, 0);

    assert!(err("missing.db").contains("doesn't exist"));

    std::fs::write(file("junk.db"), b"not a database at all, just some text that is long enough").unwrap();
    assert!(err("junk.db").contains("isn't a RoomLog database"), "{}", err("junk.db"));

    // Some other SQLite database.
    rusqlite::Connection::open(file("other.db")).unwrap().execute_batch("CREATE TABLE notes(x)").unwrap();
    assert!(err("other.db").contains("no settings table"), "{}", err("other.db"));

    // From a newer RoomLog.
    {
        let conn = db::open(file("newer.db").to_str().unwrap()).unwrap();
        conn.pragma_update(None, "user_version", db::schema_version() as i64 + 1).unwrap();
    }
    assert!(err("newer.db").contains("newer RoomLog"), "{}", err("newer.db"));

    // Damaged: overwrite part of a table's pages.
    {
        let conn = db::open(file("damaged.db").to_str().unwrap()).unwrap();
        conn.execute_batch("PRAGMA journal_mode = DELETE").unwrap();
        for i in 0..2000 {
            conn.execute("INSERT INTO rooms(name) VALUES (?1)", [format!("Room number {i} with a longish name")]).unwrap();
        }
    }
    let mut bytes = std::fs::read(file("damaged.db")).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid..mid + 4096].fill(0xA5);
    std::fs::write(file("damaged.db"), bytes).unwrap();
    let e = err("damaged.db");
    assert!(e.contains("damaged") || e.contains("malformed"), "{e}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn calendar_shows_events_pending_requests_and_clashes() {
    let mut admin = Client::new();
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let lounge = admin.ok("POST", "/api/rooms", Some(json!({"name": "Lounge"}))).await["id"].as_i64().unwrap();
    let office = admin.ok("POST", "/api/rooms", Some(json!({"name": "Office", "bookable": false}))).await["id"].as_i64().unwrap();
    let sunday = next_sunday();
    let service = admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Sunday Service", "room_id": hall, "start_date": sunday.to_string(),
                        "start_time": "09:00", "duration_minutes": 180, "recurrence": "weekly"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    // Staff cancel next week's service; it stays on the calendar, marked.
    let next = sunday + Duration::days(7);
    admin.ok("POST", "/api/overrides", Some(json!({"event_id": service, "occurrence_start": at(next, "09:00"), "note": "Away day"}))).await;

    let mut public = admin.same_system();
    let request = |room: i64, title: &str, start: String, end: String| {
        json!({"room_id": room, "title": title, "organiser_name": "Casey", "email": "c@example.org",
               "start_at": start, "end_at": end})
    };
    // Overlaps the service (entered by staff: a public request for a taken
    // date would join the waitlist); two requests competing for the lounge; one free.
    admin.ok("POST", "/api/bookings", Some(request(hall, "Clashing", at(sunday, "11:00"), at(sunday, "13:00")))).await;
    for (room, title, s, e) in [(lounge, "First", "14:00", "16:00"), (lounge, "Second", "15:00", "17:00"), (hall, "Free", "13:00", "14:00")]
    {
        public.ok("POST", "/api/public/bookings", Some(request(room, title, at(sunday, s), at(sunday, e)))).await;
    }

    let (s, _) = public.call("GET", "/api/calendar", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "the staff calendar needs a login");

    let cal = admin.ok("GET", &format!("/api/calendar?from={sunday}&days=14"), None).await;
    assert_eq!(cal["days"], 14);
    assert!(cal["now"].is_string());
    let rooms = cal["rooms"].as_array().unwrap();
    assert_eq!(rooms.len(), 3, "every room, store rooms and offices too");
    assert!(rooms.iter().any(|r| r["id"] == office && r["bookable"] == false));

    let events = cal["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "two Sundays of the service: {events:?}");
    assert_eq!(events[0]["cancelled"], false);
    assert_eq!(events[1]["cancelled"], true);
    assert_eq!(events[1]["cancel_note"], "Away day");
    assert!(events[1]["cancel_override_id"].is_i64());

    let pending = cal["pending"].as_array().unwrap();
    let flags = |title: &str| {
        let p = pending.iter().find(|p| p["title"] == title).unwrap();
        (p["clash"].as_bool().unwrap(), p["competing"].as_bool().unwrap())
    };
    assert_eq!(pending.len(), 4);
    assert_eq!(flags("Clashing"), (true, false));
    assert_eq!(flags("First"), (false, true));
    assert_eq!(flags("Second"), (false, true));
    assert_eq!(flags("Free"), (false, false), "back-to-back with the service isn't a clash");
    assert_eq!(pending[0]["organiser"], "Casey");

    // Once approved, a request is a church event linked to its booking.
    let free = admin.ok("GET", "/api/bookings?status=pending", None).await;
    let free = free.as_array().unwrap().iter().find(|b| b["title"] == "Free").unwrap()["id"].as_i64().unwrap();
    admin.ok("POST", &format!("/api/bookings/{free}/approve"), Some(json!({}))).await;
    let cal = admin.ok("GET", &format!("/api/calendar?from={sunday}&days=1"), None).await;
    assert_eq!(cal["pending"].as_array().unwrap().len(), 3);
    let booked = cal["events"].as_array().unwrap().iter().find(|e| e["title"] == "Free").unwrap().clone();
    assert_eq!(booked["booking_id"], free);

    // The public availability carries the church's clock for the "now" line.
    let avail = public.ok("GET", &format!("/api/public/availability?from={sunday}"), None).await;
    assert!(avail["now"].is_string());
}

#[tokio::test]
async fn calendar_feed_is_secret_ics_with_public_titles_only() {
    let mut admin = Client::new();
    admin.login_admin().await;
    admin.ok("PUT", "/api/settings", Some(json!({"church_name": "Grace Church", "buffer_hours": 12, "time_zone": "UTC"}))).await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let office = admin.ok("POST", "/api/rooms", Some(json!({"name": "Office", "bookable": false}))).await["id"].as_i64().unwrap();
    let group = admin.ok("POST", "/api/groups", Some(json!({"name": "Youth", "contact_name": "Sam"}))).await["id"].as_i64().unwrap();
    let sunday = next_sunday();
    let service = admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Sunday Service", "room_id": hall, "start_date": sunday.to_string(),
                        "start_time": "09:00", "duration_minutes": 120, "recurrence": "weekly",
                        "notes": "Private staff note xyz"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let cancelled = sunday + Duration::days(7);
    admin
        .ok("POST", "/api/overrides", Some(json!({"event_id": service, "occurrence_start": at(cancelled, "09:00"), "note": "Away day"})))
        .await;
    // A regular group's event stays "Booked", and a non-bookable room is left out.
    let day = sunday + Duration::days(1);
    admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Bereavement support", "room_id": hall, "group_id": group, "start_date": day.to_string(),
                        "start_time": "10:00", "duration_minutes": 60, "recurrence": "none"})),
        )
        .await;
    admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Office internal", "room_id": office, "start_date": day.to_string(),
                        "start_time": "12:00", "duration_minutes": 60, "recurrence": "none"})),
        )
        .await;
    // An approved external booking whose organiser did not opt to show its name.
    let mut public = admin.same_system();
    public
        .ok(
            "POST",
            "/api/public/bookings",
            Some(json!({"room_id": hall, "title": "Secret Wedding", "organiser_name": "Casey Secret",
                        "email": "casey@example.org", "start_at": at(day, "14:00"), "end_at": at(day, "16:00")})),
        )
        .await;
    let pending = admin.ok("GET", "/api/bookings?status=pending", None).await;
    let wedding = pending.as_array().unwrap().iter().find(|b| b["title"] == "Secret Wedding").unwrap()["id"].as_i64().unwrap();
    admin.ok("POST", &format!("/api/bookings/{wedding}/approve"), Some(json!({}))).await;

    // No feed until an admin creates the link; non-admins cannot create one.
    let info = admin.ok("GET", "/api/calendar-feed", None).await;
    assert_eq!(info, json!({"enabled": false, "path": null}), "{info}");
    assert_eq!(public.call("GET", "/api/calendar-feed", None).await.0, StatusCode::UNAUTHORIZED);
    admin.ok("POST", "/api/users", Some(json!({"username": "av", "display_name": "AV", "roles": ["av"], "password": "password1"}))).await;
    let mut av = admin.same_system();
    av.login("av", "password1").await;
    assert_eq!(av.call("POST", "/api/calendar-feed/rotate", Some(json!({}))).await.0, StatusCode::FORBIDDEN);

    let created = admin.ok("POST", "/api/calendar-feed/rotate", Some(json!({}))).await;
    assert_eq!(created["enabled"], true, "{created}");
    let path = created["path"].as_str().unwrap().to_string();
    assert!(path.starts_with("/calendar/") && path.ends_with(".ics"), "{path}");
    assert!(path.len() > "/calendar/.ics".len() + 20, "the link is unguessable: {path}");

    // Anyone with the link can fetch it, without logging in.
    let (s, headers, body) = public.call_text("GET", &path, &[]).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(headers[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/calendar"), "{headers:?}");
    assert!(headers[header::CACHE_CONTROL].to_str().unwrap().contains("private"), "{headers:?}");
    let etag = headers[header::ETAG].to_str().unwrap().to_string();
    assert!(body.starts_with("BEGIN:VCALENDAR\r\n"), "{body}");
    for expect in [
        "VERSION:2.0",
        "X-WR-CALNAME:Grace Church",
        "REFRESH-INTERVAL;VALUE=DURATION:PT1H",
        "SUMMARY:Sunday Service — Main Hall",
        "LOCATION:Main Hall",
        "SUMMARY:Booked — Main Hall",
        &format!("DTSTART:{}T090000Z", sunday.format("%Y%m%d")),
        &format!("DTSTART:{}T090000Z", (sunday + Duration::days(14)).format("%Y%m%d")),
    ] {
        assert!(body.contains(expect), "{expect} in {body}");
    }
    for hidden in
        ["Bereavement", "Secret Wedding", "Casey Secret", "casey@example.org", "Office internal", "Private staff note xyz", "Away day"]
    {
        assert!(!body.contains(hidden), "{hidden} must not leak into the feed: {body}");
    }
    assert!(!body.contains(&format!("DTSTART:{}T090000Z", cancelled.format("%Y%m%d"))), "the cancelled date is left out: {body}");
    assert!(body.split("\r\n").all(|l| l.len() <= 75), "lines are folded to 75 octets: {body}");

    // UIDs are stable across fetches, and the ETag is honoured.
    let uids = |b: &str| b.lines().filter(|l| l.starts_with("UID:")).map(str::to_string).collect::<Vec<_>>();
    let (s, _, again) = public.call_text("GET", &path, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(uids(&body), uids(&again));
    assert_eq!(public.call_text("GET", &path, &[("if-none-match", &etag)]).await.0, StatusCode::NOT_MODIFIED);
    assert_eq!(
        public.call_text("GET", &path, &[("if-none-match", &format!("\"other\", W/{etag}"))]).await.0,
        StatusCode::NOT_MODIFIED,
        "a list with a weak copy of the tag matches too"
    );

    // Moving the service to another time changes the ETag but keeps each
    // date's UID, so subscribers' apps update the entry instead of adding one.
    let fortnight = sunday + Duration::days(14);
    let uid_on = |b: &str, date: chrono::NaiveDate| {
        let mark = format!("DTSTART:{}T", date.format("%Y%m%d"));
        let event = b.split("BEGIN:VEVENT").find(|e| e.contains(&mark) && e.contains("Sunday Service")).unwrap().to_string();
        event.lines().find(|l| l.starts_with("UID:")).unwrap().to_string()
    };
    admin
        .ok(
            "PUT",
            &format!("/api/events/{service}"),
            Some(json!({"title": "Sunday Service", "room_id": hall, "start_date": sunday.to_string(),
                        "start_time": "10:30", "duration_minutes": 120, "recurrence": "weekly",
                        "notes": "Private staff note xyz"})),
        )
        .await;
    let (s, headers, moved) = public.call_text("GET", &path, &[("if-none-match", &etag)]).await;
    assert_eq!(s, StatusCode::OK, "the calendar changed, so the old ETag no longer matches");
    assert_ne!(headers[header::ETAG].to_str().unwrap(), etag);
    assert!(moved.contains(&format!("DTSTART:{}T103000Z", fortnight.format("%Y%m%d"))), "{moved}");
    assert_eq!(uid_on(&moved, fortnight), uid_on(&body, fortnight));

    // A wrong link is a plain 404, and replacing the link kills the old one.
    assert_eq!(public.call_text("GET", "/calendar/not-the-token.ics", &[]).await.0, StatusCode::NOT_FOUND);
    let replaced = admin.ok("POST", "/api/calendar-feed/rotate", Some(json!({}))).await;
    let new_path = replaced["path"].as_str().unwrap().to_string();
    assert_ne!(new_path, path);
    assert_eq!(public.call_text("GET", &path, &[]).await.0, StatusCode::NOT_FOUND);
    assert_eq!(public.call_text("GET", &new_path, &[]).await.0, StatusCode::OK);

    // Turning it off kills the link too.
    let off = admin.ok("POST", "/api/calendar-feed/disable", Some(json!({}))).await;
    assert_eq!(off, json!({"enabled": false, "path": null}), "{off}");
    assert_eq!(public.call_text("GET", &new_path, &[]).await.0, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------- WhatsApp

mod whatsapp_flows {
    use std::sync::{Arc, Mutex};

    use axum::Json;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use hmac::{Hmac, KeyInit, Mac};
    use serde_json::{Value, json};
    use sha2::Sha256;

    use super::{Client, at, next_sunday};
    use crate::auth::{self, Role};
    use crate::tenancy::{ChurchDb, Store};
    use crate::whatsapp::{self, Helper, Providers};
    use crate::{api, app, db};

    const SECRET: &str = "test-webhook-secret-123";

    /// Stands in for the WhatsApp helper: records what RoomLog sends.
    #[derive(Clone, Default)]
    struct FakeHelper {
        sent: Arc<Mutex<Vec<Value>>>,
        /// Answer every send with this status instead of 200.
        fail_with: Arc<Mutex<Option<u16>>>,
    }

    async fn fake_send(State(f): State<FakeHelper>, Json(mut body): Json<Value>) -> (StatusCode, Json<Value>) {
        if let Some(code) = *f.fail_with.lock().unwrap() {
            return (StatusCode::from_u16(code).unwrap(), Json(json!({ "error": "+44 is not on WhatsApp" })));
        }
        let mut sent = f.sent.lock().unwrap();
        let id = format!("MSG{}", sent.len() + 1);
        body["id"] = json!(id);
        let to = body["to"].as_str().unwrap().trim_start_matches('+').to_string();
        sent.push(body);
        (StatusCode::OK, Json(json!({ "id": id, "to": format!("{to}@s.whatsapp.net") })))
    }

    struct System {
        admin: Client,
        db: Arc<ChurchDb>,
        providers: Arc<Providers>,
        fake: FakeHelper,
    }

    impl System {
        async fn new() -> System {
            whatsapp::ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
            let fake = FakeHelper::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let router =
                axum::Router::new().route("/send/text", post(fake_send)).route("/send/poll", post(fake_send)).with_state(fake.clone());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

            let conn = db::open(":memory:").unwrap();
            auth::create_user(&conn, "admin", "Admin", "correct horse", &[Role::Admin]).unwrap();
            let db = Arc::new(ChurchDb::new("", conn));
            let helper = Arc::new(Helper::new(&url, "token", SECRET));
            let providers = Arc::new(Providers::new(Some(helper), "http://127.0.0.1:1".into()));
            let state = api::AppState::with_store(Store::Single(db.clone()), false).with_whatsapp_providers(providers.clone());
            let mut admin = Client { app: app(state), cookie: None, host: None };
            admin.login_admin().await;
            admin
                .ok(
                    "PUT",
                    "/api/whatsapp/settings",
                    Some(json!({"enabled": true, "notify_bookings": true, "notify_loans": true, "organiser_updates": true,
                                "country_code": "44", "public_url": "https://rooms.example.org/"})),
                )
                .await;
            System { admin, db, providers, fake }
        }

        async fn user(&mut self, username: &str, name: &str, role: &str, phone: &str, whatsapp: bool) -> i64 {
            self.admin
                .ok(
                    "POST",
                    "/api/users",
                    Some(json!({"username": username, "display_name": name, "roles": [role], "password": "password1",
                                "phone": phone, "whatsapp": whatsapp})),
                )
                .await["id"]
                .as_i64()
                .unwrap()
        }

        /// Runs the sender once; returns what reached WhatsApp this time.
        async fn deliver(&self) -> Vec<Value> {
            let before = self.fake.sent.lock().unwrap().len();
            let (db, providers) = (self.db.clone(), self.providers.clone());
            tokio::task::spawn_blocking(move || whatsapp::send_due(&db, &providers)).await.unwrap();
            self.fake.sent.lock().unwrap()[before..].to_vec()
        }

        /// The helper telling RoomLog something, signed like the real one.
        async fn event(&mut self, ev: Value, secret: &str) -> StatusCode {
            let ts = chrono::Utc::now().timestamp().to_string();
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(format!("{ts}.{ev}").as_bytes());
            let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let sig = format!("sha256={sig}");
            let mut anon = self.admin.same_system();
            let (s, _, _) = anon
                .call_with("POST", "/api/whatsapp/events", Some(ev), &[("x-roomlog-timestamp", &ts), ("x-roomlog-signature", &sig)])
                .await;
            s
        }

        async fn vote(&mut self, poll_id: &str, choice: &str) {
            self.vote_ref(poll_id, "", choice).await;
        }

        async fn vote_ref(&mut self, poll_id: &str, reference: &str, choice: &str) {
            let ev = json!({"type": "poll_vote", "poll_id": poll_id, "ref": reference, "options": [choice], "is_group": false,
                            "sender_name": "Sam"});
            assert_eq!(self.event(ev, SECRET).await, StatusCode::OK);
        }

        /// As if the polls so far went out long ago: anything that touches a request after
        /// this counts as a change (times are only kept to the second).
        fn age_polls(&self) {
            self.db
                .conn()
                .execute_batch(
                    "UPDATE bookings SET updated_at = '2000-01-01T00:00:00';
                     UPDATE loans SET updated_at = '2000-01-01T00:00:00';
                     UPDATE whatsapp_outbox SET target_version = substr(target_version, 1, instr(target_version, '|'))
                                                                 || '2000-01-01T00:00:00'
                     WHERE target_version <> '';",
                )
                .unwrap();
        }

        fn answer(&self, poll_id: &str) -> String {
            self.db.conn().query_row("SELECT answer FROM whatsapp_outbox WHERE message_id = ?1", [poll_id], |r| r.get(0)).unwrap()
        }
    }

    fn polls(sent: &[Value]) -> Vec<&Value> {
        sent.iter().filter(|m| m.get("question").is_some()).collect()
    }

    fn texts_to<'a>(sent: &'a [Value], phone: &str) -> Vec<&'a str> {
        sent.iter().filter(|m| m["to"] == phone && m.get("text").is_some()).map(|m| m["text"].as_str().unwrap()).collect()
    }

    #[tokio::test]
    async fn bookings_are_approved_by_a_vote_and_the_organiser_hears() {
        let mut sys = System::new().await;
        sys.user("office", "Olive Office", "bookings", "07700 900111", true).await;
        sys.user("quiet", "Quinn Quiet", "bookings", "+44 7700 900333", false).await;
        sys.user("sound", "Sam Sound", "av", "+44 7700 900444", true).await;
        let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let tuesday = next_sunday() + chrono::Duration::days(2);

        let mut public = sys.admin.same_system();
        let info = public.ok("GET", "/api/public/info", None).await;
        assert_eq!(info["whatsapp"], true, "the forms offer updates");
        let created = public
            .ok(
                "POST",
                "/api/public/bookings",
                Some(json!({"room_id": hall, "title": "Choir practice", "organiser_name": "Casey", "phone": "07700 900999",
                            "whatsapp_updates": true, "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})),
            )
            .await;
        let token = created["token"].as_str().unwrap().to_string();

        // Only the opted-in bookings staff member hears: a summary with a link, then a poll.
        let sent = sys.deliver().await;
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent.iter().all(|m| m["to"] == "+447700900111"));
        let text = texts_to(&sent, "+447700900111")[0];
        assert!(text.contains("New room booking request #1") && text.contains("Choir practice"), "{text}");
        assert!(text.contains("https://rooms.example.org/admin/bookings/1"), "{text}");
        let poll = polls(&sent)[0];
        assert_eq!(poll["options"], json!(["Approve", "Decline"]));
        assert_eq!(poll["ref"], "outbox:2", "our own reference: the outbox row");
        let poll_id = poll["id"].as_str().unwrap().to_string();

        // Unsigned or wrongly signed events are ignored.
        let ev = json!({"type": "poll_vote", "poll_id": poll_id, "options": ["Approve"]});
        assert_eq!(sys.event(ev, "not-the-secret-at-all").await, StatusCode::UNAUTHORIZED);
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "pending");

        sys.vote(&poll_id, "Approve").await;
        let b = sys.admin.ok("GET", "/api/bookings/1", None).await;
        assert_eq!(b["booking"]["status"], "approved");
        assert_eq!(b["booking"]["decided_by"], "Olive Office (WhatsApp)");
        assert!(b["booking"]["event_id"].is_i64(), "approving made the church event, as in the app");

        // The organiser asked for updates; the voter gets a confirmation.
        let sent = sys.deliver().await;
        let update = texts_to(&sent, "+447700900999");
        assert_eq!(update.len(), 1, "{sent:?}");
        assert!(update[0].contains("is approved") && update[0].contains(&format!("https://rooms.example.org/booking/{token}")));
        assert!(texts_to(&sent, "+447700900111")[0].starts_with("✅ Approved booking #1"));

        // The helper delivers each vote until RoomLog confirms it, so the same vote can
        // arrive twice: the second time it is ignored without messaging anyone.
        sys.vote(&poll_id, "Approve").await;
        let sent = sys.deliver().await;
        assert!(sent.is_empty(), "a repeated vote sends nothing: {sent:?}");

        // Voting again changes nothing.
        sys.vote(&poll_id, "Decline").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "approved");
        let sent = sys.deliver().await;
        assert!(texts_to(&sent, "+447700900111")[0].contains("already approved by Olive Office (WhatsApp)"), "{sent:?}");
    }

    #[tokio::test]
    async fn waitlisted_organisers_hear_when_the_slot_is_offered() {
        let mut sys = System::new().await;
        let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let tuesday = next_sunday() + chrono::Duration::days(2);
        let slot = json!({"room_id": hall, "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")});
        let mut booking = slot.clone();
        booking.as_object_mut().unwrap().extend(json!({"title": "Quiz", "organiser_name": "Quinn"}).as_object().unwrap().clone());
        let id = sys.admin.ok("POST", "/api/bookings", Some(booking)).await["id"].as_i64().unwrap();
        sys.admin.ok("POST", &format!("/api/bookings/{id}/approve"), Some(json!({}))).await;

        let mut public = sys.admin.same_system();
        let mut place = slot.clone();
        place.as_object_mut().unwrap().extend(
            json!({"title": "Choir", "organiser_name": "Casey", "email": "casey@example.org", "phone": "07700 900999", "whatsapp_updates": true})
                .as_object()
                .unwrap()
                .clone(),
        );
        let token = public.ok("POST", "/api/public/bookings", Some(place)).await["waitlist"]["token"].as_str().unwrap().to_string();
        assert!(sys.deliver().await.is_empty(), "joining the waitlist sends nothing, to the office or to them");

        sys.admin.ok("POST", &format!("/api/bookings/{id}/status"), Some(json!({"status": "cancelled"}))).await;
        let sent = sys.deliver().await;
        let to_casey = texts_to(&sent, "+447700900999");
        assert_eq!(to_casey.len(), 1, "{sent:?}");
        assert!(to_casey[0].contains("is free") && to_casey[0].contains("Main Hall"), "{}", to_casey[0]);
        assert!(to_casey[0].contains(&format!("https://rooms.example.org/waitlist/{token}")), "{}", to_casey[0]);

        // Staff taking them off is a decision too.
        let entry = sys.admin.ok("GET", "/api/waitlist", None).await["entries"][0]["id"].as_i64().unwrap();
        sys.admin.ok("DELETE", &format!("/api/waitlist/{entry}"), None).await;
        let sent = sys.deliver().await;
        assert!(texts_to(&sent, "+447700900999")[0].contains("taken off the waitlist"), "{sent:?}");
    }

    #[tokio::test]
    async fn answers_that_werent_offered_are_ignored() {
        let mut sys = System::new().await;
        sys.user("office", "Olive Office", "bookings", "07700 900111", true).await;
        let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let tuesday = next_sunday() + chrono::Duration::days(2);
        let mut public = sys.admin.same_system();
        public
            .ok(
                "POST",
                "/api/public/bookings",
                Some(json!({"room_id": hall, "title": "Choir practice", "organiser_name": "Casey", "email": "c@example.org",
                            "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})),
            )
            .await;
        let sent = sys.deliver().await;
        let poll_id = polls(&sent)[0]["id"].as_str().unwrap().to_string();

        // Not one of the poll's options: nothing is decided, recorded or replied.
        sys.vote(&poll_id, "Maybe").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "pending");
        assert_eq!(sys.answer(&poll_id), "");
        assert!(sys.deliver().await.is_empty(), "no reply to an answer that wasn't offered");

        // A real option still works afterwards.
        sys.vote(&poll_id, "Approve").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "approved");
        assert_eq!(sys.answer(&poll_id), "Approve");
        sys.deliver().await;

        // Once decided, a stray answer still gets no "already approved" reply.
        sys.vote(&poll_id, "Maybe").await;
        assert!(sys.deliver().await.is_empty(), "no reply to an answer that wasn't offered");
    }

    #[tokio::test]
    async fn old_polls_cant_decide_a_changed_or_replaced_request() {
        let mut sys = System::new().await;
        sys.user("office", "Olive Office", "bookings", "+447700900111", true).await;
        let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let tuesday = next_sunday() + chrono::Duration::days(2);
        let mut public = sys.admin.same_system();
        let request = |title: &str| {
            json!({"room_id": hall, "title": title, "organiser_name": "Casey", "email": "c@example.org",
                   "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})
        };
        let poll_for = |sent: &[Value]| polls(sent)[0]["id"].as_str().unwrap().to_string();

        // Spam comes in and is deleted; SQLite gives the next request the same id.
        public.ok("POST", "/api/public/bookings", Some(request("Spam"))).await;
        let spam_poll = poll_for(&sys.deliver().await);
        sys.admin.ok("DELETE", "/api/bookings/1", None).await;
        public.ok("POST", "/api/public/bookings", Some(request("Real"))).await;
        let real: i64 = sys.db.conn().query_row("SELECT id FROM bookings WHERE title = 'Real'", [], |r| r.get(0)).unwrap();
        assert_eq!(real, 1, "the id was reused");
        let real_poll = poll_for(&sys.deliver().await);

        // Declining the spam poll must not decline the real request that now has its id.
        sys.vote(&spam_poll, "Decline").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "pending");
        let sent = sys.deliver().await;
        assert!(texts_to(&sent, "+447700900111")[0].contains("has been deleted"), "{sent:?}");

        // Declined and moved back to pending since the poll went out: the poll is stale.
        sys.age_polls();
        sys.admin.ok("POST", "/api/bookings/1/status", Some(json!({"status": "declined"}))).await;
        sys.admin.ok("POST", "/api/bookings/1/status", Some(json!({"status": "pending"}))).await;
        sys.vote(&real_poll, "Approve").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "pending");
        let sent = sys.deliver().await;
        assert!(texts_to(&sent, "+447700900111")[0].contains("has changed since this poll was sent"), "{sent:?}");

        // Changing the vote later doesn't rewrite the answer on record.
        sys.vote(&real_poll, "Decline").await;
        assert_eq!(sys.answer(&real_poll), "Approve");
    }

    /// RoomLog can give up waiting just as a poll goes out (or stop before noting its id),
    /// so it never learns the poll's message id. The vote still counts, found by our reference.
    #[tokio::test]
    async fn a_vote_counts_even_if_roomlog_missed_the_polls_id() {
        let mut sys = System::new().await;
        sys.user("office", "Olive Office", "bookings", "+447700900111", true).await;
        let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let tuesday = next_sunday() + chrono::Duration::days(2);
        let mut public = sys.admin.same_system();
        public
            .ok(
                "POST",
                "/api/public/bookings",
                Some(json!({"room_id": hall, "title": "Choir", "organiser_name": "Casey", "email": "c@example.org",
                            "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})),
            )
            .await;
        let sent = sys.deliver().await;
        let reference = polls(&sent)[0]["ref"].as_str().unwrap().to_string();
        // As if the send timed out on RoomLog's side: still pending, no message id.
        sys.db
            .conn()
            .execute("UPDATE whatsapp_outbox SET status = 'pending', message_id = NULL, next_attempt_at = '2999-01-01T00:00:00' WHERE options IS NOT NULL", [])
            .unwrap();
        sys.vote_ref("A-POLL-ROOMLOG-NEVER-HEARD-OF", &reference, "Approve").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "approved");
        // Answered, so it isn't sent a second time.
        let status: String =
            sys.db.conn().query_row("SELECT status FROM whatsapp_outbox WHERE options IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(status, "sent");
    }

    #[tokio::test]
    async fn clashing_requests_and_people_who_lost_the_role_cant_approve() {
        let mut sys = System::new().await;
        let office = sys.user("office", "Olive Office", "bookings", "+447700900111", true).await;
        let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let sunday = next_sunday();
        sys.admin
            .ok(
                "POST",
                "/api/events",
                Some(json!({"title": "Sunday Service", "room_id": hall, "start_date": sunday.to_string(), "start_time": "09:00",
                            "duration_minutes": 180, "recurrence": "weekly"})),
            )
            .await;
        let mut public = sys.admin.same_system();
        let request = |title: &str, start: String, end: String| json!({"room_id": hall, "title": title, "organiser_name": "Casey", "email": "c@example.org", "start_at": start, "end_at": end});
        // A single date that's taken joins the waitlist: nothing for the office to decide.
        let waits = public.ok("POST", "/api/public/bookings", Some(request("Waits", at(sunday, "10:00"), at(sunday, "11:00")))).await;
        assert!(waits["waitlist"]["token"].is_string(), "{waits}");
        assert!(sys.deliver().await.is_empty());
        // A repeating request that clashes: a message to decide in RoomLog, but no poll.
        let mut weekly = request("Clash", at(sunday, "10:00"), at(sunday, "11:00"));
        weekly["recurrence"] = json!("weekly");
        weekly["until"] = json!((sunday + chrono::Duration::days(7)).to_string());
        public.ok("POST", "/api/public/bookings", Some(weekly)).await;
        let sent = sys.deliver().await;
        assert_eq!(sent.len(), 1);
        assert!(sent[0]["text"].as_str().unwrap().contains("2 dates clash"));

        public.ok("POST", "/api/public/bookings", Some(request("Fine", at(sunday, "14:00"), at(sunday, "15:00")))).await;
        let sent = sys.deliver().await;
        let poll_id = polls(&sent)[0]["id"].as_str().unwrap().to_string();
        // Olive moves to the AV team before voting.
        sys.admin
            .ok(
                "PUT",
                &format!("/api/users/{office}"),
                Some(json!({"username": "office", "display_name": "Olive Office",
                                                                     "roles": ["av"], "phone": "+447700900111", "whatsapp": true})),
            )
            .await;
        sys.vote(&poll_id, "Approve").await;
        assert_eq!(sys.admin.ok("GET", "/api/bookings/2", None).await["booking"]["status"], "pending");
        let sent = sys.deliver().await;
        assert!(sent[0]["text"].as_str().unwrap().contains("can't decide this"), "{sent:?}");
    }

    #[tokio::test]
    async fn loans_are_approved_by_a_vote_and_groups_answer_asks() {
        let mut sys = System::new().await;
        sys.user("sound", "Sam Sound", "av", "+447700900444", true).await;
        let a = &mut sys.admin;
        let hall = a.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
        let mic = a.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
        a.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 6}))).await;
        let group = a
            .ok("POST", "/api/groups", Some(json!({"name": "Sunday Team", "contact_name": "Sam", "contact_phone": "07700 900222"})))
            .await["id"]
            .as_i64()
            .unwrap();
        let sunday = next_sunday();
        let event = a
            .ok(
                "POST",
                "/api/events",
                Some(json!({"title": "Morning Service", "room_id": hall, "group_id": group, "start_date": sunday.to_string(),
                            "start_time": "09:00", "duration_minutes": 180, "recurrence": "weekly",
                            "needs": [{"type_id": mic, "quantity": 5}]})),
            )
            .await["id"]
            .as_i64()
            .unwrap();
        let sat = sunday - chrono::Duration::days(1);
        let loan = |n: i64| {
            json!({"organiser_name": "Pat", "email": "p@example.org", "event_name": "Camp", "pickup_at": at(sat, "10:00"),
                   "return_at": at(sunday, "20:00"), "items": [{"type_id": mic, "quantity": n}]})
        };
        let mut public = sys.admin.same_system();

        // One mic can be spared: AV staff get a poll and approve it from WhatsApp.
        public.ok("POST", "/api/public/requests", Some(loan(1))).await;
        let sent = sys.deliver().await;
        assert!(sent[0]["text"].as_str().unwrap().contains("Everything can be lent"));
        let poll_id = polls(&sent)[0]["id"].as_str().unwrap().to_string();
        sys.vote(&poll_id, "Approve").await;
        let l = sys.admin.ok("GET", "/api/loans/1", None).await;
        assert_eq!(l["loan"]["status"], "approved");
        assert_eq!(l["loan"]["decided_by"], "Sam Sound (WhatsApp)");
        assert_eq!(l["loan"]["allocations"][0]["quantity"], 1, "the engine's suggestion was reserved");
        sys.deliver().await;

        // Two more can't be spared: no poll, and the AV team asks the Sunday Team.
        public.ok("POST", "/api/public/requests", Some(loan(2))).await;
        let sent = sys.deliver().await;
        assert_eq!(sent.len(), 1);
        assert!(sent[0]["text"].as_str().unwrap().contains("Not everything is available"));
        let start = format!("{}T09:00:00", sunday.format("%Y-%m-%d"));
        sys.admin
            .ok(
                "POST",
                "/api/loans/2/whatsapp-ask",
                Some(json!({"group_id": group, "message": "Hi Sam, could you manage with 3 mics on Sunday?",
                            "asks": [{"event_id": event, "occurrence_start": start, "type_id": mic, "kind_id": null, "reduce_to": 3}]})),
            )
            .await;
        let sent = sys.deliver().await;
        assert_eq!(texts_to(&sent, "+447700900222"), ["Hi Sam, could you manage with 3 mics on Sunday?"]);
        let ask = polls(&sent)[0];
        assert_eq!(ask["to"], "+447700900222");
        assert_eq!(ask["options"], json!(["Yes, that's fine", "No, sorry"]));
        let ask_id = ask["id"].as_str().unwrap().to_string();

        sys.vote(&ask_id, "Yes, that's fine").await;
        let l = sys.admin.ok("GET", "/api/loans/2", None).await;
        assert_eq!(l["agreed_overrides"].as_array().unwrap().len(), 1);
        assert_eq!(l["agreed_overrides"][0]["quantity"], 3);
        assert_eq!(l["evaluation"]["fully_available"], true, "with the reduction, the request fits");
        let sent = sys.deliver().await;
        assert_eq!(texts_to(&sent, "+447700900222"), ["Thank you! We've noted that."]);
        assert!(texts_to(&sent, "+447700900444")[0].contains("Sunday Team agreed"));
        let asks = sys.admin.ok("GET", "/api/loans/2/whatsapp-ask", None).await;
        assert_eq!(asks[0]["answer"], "Yes, that's fine");

        // Changing their mind later doesn't silently undo it.
        sys.vote(&ask_id, "No, sorry").await;
        assert_eq!(sys.admin.ok("GET", "/api/loans/2", None).await["agreed_overrides"].as_array().unwrap().len(), 1);
        let sent = sys.deliver().await;
        assert!(texts_to(&sent, "+447700900222")[0].contains("already have your earlier answer"));
    }

    #[tokio::test]
    async fn failed_messages_are_retried_then_given_up() {
        let mut sys = System::new().await;
        // Staff can add their own number and opt in.
        let me = sys.admin.ok("PUT", "/api/me/whatsapp", Some(json!({"phone": "07700 900555", "whatsapp": true}))).await;
        assert_eq!(me["phone"], "+447700900555");
        assert_eq!(sys.admin.ok("GET", "/api/me", None).await["whatsapp"], true);
        let (s, _) = sys.admin.call("PUT", "/api/me/whatsapp", Some(json!({"phone": "not a number", "whatsapp": true}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        *sys.fake.fail_with.lock().unwrap() = Some(503);
        sys.admin.ok("POST", "/api/whatsapp/test", None).await;
        assert!(sys.deliver().await.is_empty());
        let o = sys.admin.ok("GET", "/api/whatsapp", None).await;
        assert_eq!((o["pending"].as_i64(), o["failed"].as_i64()), (Some(1), Some(0)), "kept for later: {o}");
        assert_eq!(o["recent"][0]["attempts"], 1);

        // A number WhatsApp doesn't know will never work.
        *sys.fake.fail_with.lock().unwrap() = Some(400);
        sys.db.conn().execute("UPDATE whatsapp_outbox SET next_attempt_at = '2000-01-01T00:00:00'", []).unwrap();
        sys.deliver().await;
        let o = sys.admin.ok("GET", "/api/whatsapp", None).await;
        assert_eq!(o["failed"], 1);
        assert!(o["recent"][0]["last_error"].as_str().unwrap().contains("not on WhatsApp"));

        *sys.fake.fail_with.lock().unwrap() = None;
        assert_eq!(sys.admin.ok("POST", "/api/whatsapp/retry", Some(json!({}))).await["retrying"], 1);
        let sent = sys.deliver().await;
        assert!(sent[0]["text"].as_str().unwrap().contains("WhatsApp messages are working"));

        // The helper reporting a lost link shows up in Settings, until it reconnects.
        assert_eq!(sys.event(json!({"type": "logged_out", "reason": "unlinked"}), SECRET).await, StatusCode::OK);
        assert!(sys.admin.ok("GET", "/api/whatsapp", None).await["problem"].as_str().unwrap().contains("unlinked"));
        assert_eq!(sys.event(json!({"type": "connected", "phone": "447700900000"}), SECRET).await, StatusCode::OK);
        assert_eq!(sys.admin.ok("GET", "/api/whatsapp", None).await["problem"], "");
    }

    #[tokio::test]
    async fn without_a_helper_whatsapp_is_off_and_nothing_queues() {
        let mut c = Client::new();
        c.login_admin().await;
        let o = c.ok("GET", "/api/whatsapp", None).await;
        // The Business Platform can always be set up (per-church credentials),
        // but this server has no unofficial helper and nothing is on.
        assert_eq!(o["available"], true);
        assert_eq!(o["unofficial_available"], false);
        assert_eq!(o["enabled"], false);
        let (s, _) = c
            .call(
                "PUT",
                "/api/whatsapp/settings",
                Some(json!({"enabled": true, "notify_bookings": true, "notify_loans": true, "organiser_updates": true,
                            "country_code": "", "public_url": ""})),
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(c.ok("GET", "/api/public/info", None).await["whatsapp"], false);
        let (s, _) = c.call("POST", "/api/whatsapp/events", Some(json!({"type": "connected"}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // No Business credentials either: Meta webhooks have nowhere to go.
        let (s, _) = c.call("POST", "/api/whatsapp/business/events", Some(json!({"object": "whatsapp_business_account"}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = c.call("GET", "/api/whatsapp/business/events?hub.mode=subscribe&hub.verify_token=x&hub.challenge=42", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // Choosing the unofficial helper explicitly is refused without one…
        let (s, v) = c
            .call(
                "PUT",
                "/api/whatsapp/settings",
                Some(json!({"enabled": true, "provider": "unofficial", "notify_bookings": true, "notify_loans": true,
                            "organiser_updates": true, "country_code": "", "public_url": ""})),
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
        // …and Business without its secrets can't be turned on either.
        let (s, v) = c
            .call(
                "PUT",
                "/api/whatsapp/settings",
                Some(json!({"enabled": true, "provider": "business", "notify_bookings": true, "notify_loans": true,
                            "organiser_updates": true, "country_code": "", "public_url": "",
                            "business_phone_number_id": "123456789"})),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    }

    /// The official provider end to end: templates outside the 24-hour
    /// window, a button tap approving, then free-form text inside the window
    /// the tap opened. No unofficial helper on this server at all.
    mod business_flows {
        use std::sync::{Arc, Mutex};

        use axum::Json;
        use axum::extract::{Path, State};
        use axum::http::StatusCode;
        use axum::routing::{get, post};
        use hmac::{Hmac, KeyInit, Mac};
        use serde_json::{Value, json};
        use sha2::Sha256;

        use super::super::{Client, at, next_sunday};
        use crate::auth::{self, Role};
        use crate::tenancy::{ChurchDb, Store};
        use crate::whatsapp::{self, Providers};
        use crate::{api, app, db};

        const APP_SECRET: &str = "test-app-secret";
        const PHONE_ID: &str = "123456789012";

        #[derive(Clone, Default)]
        struct FakeBusiness {
            sent: Arc<Mutex<Vec<Value>>>,
            /// Refuse free-form sends as "outside the 24-hour window" (131047).
            reject_freeform: Arc<Mutex<bool>>,
        }

        async fn fake_messages(
            State(f): State<FakeBusiness>,
            Path((_v, phone)): Path<(String, String)>,
            Json(mut body): Json<Value>,
        ) -> (StatusCode, Json<Value>) {
            if *f.reject_freeform.lock().unwrap() && body["type"] != "template" {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": { "code": 131047, "message": "Re-engagement message" } })));
            }
            let mut sent = f.sent.lock().unwrap();
            let id = format!("wamid.{}", sent.len() + 1);
            body["_phone_id"] = json!(phone);
            sent.push(body);
            (StatusCode::OK, Json(json!({ "messages": [{ "id": id }], "contacts": [{ "wa_id": "447700900111" }] })))
        }

        async fn fake_phone(Path((_v, _p)): Path<(String, String)>) -> Json<Value> {
            Json(json!({ "display_phone_number": "+44 7700 900000", "verified_name": "Grace Church", "quality_rating": "GREEN" }))
        }

        struct BizSystem {
            admin: Client,
            db: Arc<ChurchDb>,
            providers: Arc<Providers>,
            fake: FakeBusiness,
        }

        impl BizSystem {
            async fn new() -> BizSystem {
                let fake = FakeBusiness::default();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let base = format!("http://{}", listener.local_addr().unwrap());
                let router = axum::Router::new()
                    .route("/{version}/{phone}/messages", post(fake_messages))
                    .route("/{version}/{phone}", get(fake_phone))
                    .with_state(fake.clone());
                tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

                let conn = db::open(":memory:").unwrap();
                auth::create_user(&conn, "admin", "Admin", "correct horse", &[Role::Admin]).unwrap();
                let db = Arc::new(ChurchDb::new("", conn));
                let providers = Arc::new(Providers::new(None, base));
                let state = api::AppState::with_store(Store::Single(db.clone()), false).with_whatsapp_providers(providers.clone());
                let mut admin = Client { app: app(state), cookie: None, host: None };
                admin.login_admin().await;
                let saved = admin
                    .ok(
                        "PUT",
                        "/api/whatsapp/settings",
                        Some(json!({"enabled": true, "provider": "business", "notify_bookings": true, "notify_loans": true,
                                    "organiser_updates": true, "country_code": "44", "public_url": "https://rooms.example.org/",
                                    "business_phone_number_id": PHONE_ID, "business_access_token": "test-access-token",
                                    "business_app_secret": APP_SECRET, "business_verify_token": "verify-me-please"})),
                    )
                    .await;
                // Secrets come back only as "set", never as values.
                assert_eq!(saved["business_access_token_set"], true);
                assert!(saved.get("business_access_token").is_none(), "{saved}");
                BizSystem { admin, db, providers, fake }
            }

            async fn deliver(&self) -> Vec<Value> {
                let before = self.fake.sent.lock().unwrap().len();
                let (db, providers) = (self.db.clone(), self.providers.clone());
                tokio::task::spawn_blocking(move || whatsapp::send_due(&db, &providers)).await.unwrap();
                self.fake.sent.lock().unwrap()[before..].to_vec()
            }

            /// Meta telling RoomLog something, signed like Meta does.
            async fn meta(&mut self, ev: Value, secret: &str) -> StatusCode {
                let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
                mac.update(ev.to_string().as_bytes());
                let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
                let sig = format!("sha256={sig}");
                let mut anon = self.admin.same_system();
                let (s, _, _) = anon.call_with("POST", "/api/whatsapp/business/events", Some(ev), &[("x-hub-signature-256", &sig)]).await;
                s
            }

            fn tap(&self, payload: &str, from: &str) -> Value {
                json!({"object": "whatsapp_business_account", "entry": [{"changes": [{"field": "messages", "value": {
                    "metadata": {"phone_number_id": PHONE_ID},
                    "contacts": [{"wa_id": from, "profile": {"name": "Olive"}}],
                    "messages": [{"from": from, "id": "wamid.in", "type": "button", "button": {"payload": payload, "text": "Approve"}}]
                }}]}]})
            }
        }

        #[tokio::test]
        async fn business_templates_buttons_and_the_window() {
            let mut sys = BizSystem::new().await;

            // Meta's verification handshake.
            let mut anon = sys.admin.same_system();
            let (s, _) = anon
                .call("GET", "/api/whatsapp/business/events?hub.mode=subscribe&hub.verify_token=verify-me-please&hub.challenge=42", None)
                .await;
            assert_eq!(s, StatusCode::OK);
            let (s, _) =
                anon.call("GET", "/api/whatsapp/business/events?hub.mode=subscribe&hub.verify_token=wrong&hub.challenge=42", None).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED);

            let o = sys.admin.ok("GET", "/api/whatsapp", None).await;
            assert_eq!(o["provider"], "business", "{o}");
            assert_eq!(o["business"]["verified_name"], "Grace Church");

            sys.admin
                .ok(
                    "POST",
                    "/api/users",
                    Some(json!({"username": "office", "display_name": "Olive Office", "roles": ["bookings"],
                                "password": "password1", "phone": "+447700900111", "whatsapp": true})),
                )
                .await;
            let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
            let tuesday = next_sunday() + chrono::Duration::days(2);
            let mut public = sys.admin.same_system();
            public
                .ok(
                    "POST",
                    "/api/public/bookings",
                    Some(json!({"room_id": hall, "title": "Choir practice", "organiser_name": "Casey", "phone": "07700 900999",
                                "whatsapp_updates": true, "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})),
                )
                .await;

            // Nobody has messaged the church number, so both messages must be
            // templates: a notification, then an approval with quick replies.
            let sent = sys.deliver().await;
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert!(sent.iter().all(|m| m["type"] == "template" && m["to"] == "447700900111"), "{sent:?}");
            assert_eq!(sent[0]["template"]["name"], "roomlog_notification");
            assert!(sent[0]["template"]["components"][0]["parameters"][0]["text"].as_str().unwrap().contains("Choir practice"));
            assert_eq!(sent[1]["template"]["name"], "roomlog_approval_request");
            let buttons = sent[1]["template"]["components"].as_array().unwrap();
            assert_eq!(buttons[1]["parameters"][0]["payload"], "outbox:2:0");
            assert_eq!(buttons[2]["parameters"][0]["payload"], "outbox:2:1");

            // A badly signed tap is ignored, and so is one from another number.
            assert_eq!(sys.meta(sys.tap("outbox:2:0", "447700900111"), "not-the-secret").await, StatusCode::UNAUTHORIZED);
            assert_eq!(sys.meta(sys.tap("outbox:2:0", "447700900222"), APP_SECRET).await, StatusCode::OK);
            assert_eq!(sys.admin.ok("GET", "/api/bookings/1", None).await["booking"]["status"], "pending");

            // Olive's own tap approves, exactly as an unofficial poll vote does.
            assert_eq!(sys.meta(sys.tap("outbox:2:0", "447700900111"), APP_SECRET).await, StatusCode::OK);
            let b = sys.admin.ok("GET", "/api/bookings/1", None).await;
            assert_eq!(b["booking"]["status"], "approved");
            assert_eq!(b["booking"]["decided_by"], "Olive Office (WhatsApp)");

            // Her tap opened the 24-hour window, so her confirmation is a
            // free-form text; the organiser hasn't written, so theirs is a
            // template again.
            let sent = sys.deliver().await;
            assert_eq!(sent.len(), 2, "{sent:?}");
            let to_olive = sent.iter().filter(|m| m["to"] == "447700900111").collect::<Vec<_>>();
            let to_casey = sent.iter().filter(|m| m["to"] == "447700900999").collect::<Vec<_>>();
            assert_eq!(to_olive[0]["type"], "text");
            assert!(to_olive[0]["text"]["body"].as_str().unwrap().starts_with("✅ Approved booking #1"));
            assert_eq!(to_casey[0]["type"], "template");
            assert!(to_casey[0]["template"]["components"][0]["parameters"][0]["text"].as_str().unwrap().contains("is approved"));

            // Inside the window, a new request's approval arrives as reply
            // buttons on a free-form interactive message, not a template.
            public
                .ok(
                    "POST",
                    "/api/public/bookings",
                    Some(json!({"room_id": hall, "title": "Band practice", "organiser_name": "Casey", "email": "c@example.org",
                                "start_at": at(tuesday + chrono::Duration::days(1), "19:00"),
                                "end_at": at(tuesday + chrono::Duration::days(1), "21:00")})),
                )
                .await;
            let sent = sys.deliver().await;
            let interactive = sent.iter().find(|m| m["type"] == "interactive").expect("reply buttons in-window");
            assert_eq!(interactive["interactive"]["action"]["buttons"][0]["reply"]["title"], "Approve");
            assert!(interactive["interactive"]["action"]["buttons"][0]["reply"]["id"].as_str().unwrap().starts_with("outbox:"));

            // If Meta says the window RoomLog believed in is closed (131047),
            // the window is forgotten and the retry uses a template.
            sys.admin.ok("PUT", "/api/me/whatsapp", Some(json!({"phone": "+447700900111", "whatsapp": true}))).await;
            *sys.fake.reject_freeform.lock().unwrap() = true;
            sys.admin.ok("POST", "/api/whatsapp/test", None).await;
            assert!(sys.deliver().await.is_empty(), "the free-form test was refused");
            sys.db
                .conn()
                .execute("UPDATE whatsapp_outbox SET next_attempt_at = '2000-01-01T00:00:00' WHERE status = 'pending'", [])
                .unwrap();
            let sent = sys.deliver().await;
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert_eq!(sent[0]["type"], "template");
            assert_eq!(sent[0]["template"]["name"], "roomlog_notification");
        }

        /// Meta accepting a message, then reporting it undelivered, shows it
        /// as failed (retryable from Settings), unless it was clearly
        /// delivered because it has been answered.
        #[tokio::test]
        async fn business_delivery_failures_show_as_failed() {
            let mut sys = BizSystem::new().await;
            sys.admin
                .ok(
                    "POST",
                    "/api/users",
                    Some(json!({"username": "office", "display_name": "Olive Office", "roles": ["bookings"],
                                "password": "password1", "phone": "+447700900111", "whatsapp": true})),
                )
                .await;
            let hall = sys.admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
            let tuesday = next_sunday() + chrono::Duration::days(2);
            let mut public = sys.admin.same_system();
            public
                .ok(
                    "POST",
                    "/api/public/bookings",
                    Some(json!({"room_id": hall, "title": "Choir practice", "organiser_name": "Casey", "email": "c@example.org",
                                "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})),
                )
                .await;
            // wamid.1: the notification; wamid.2: the approval buttons, then tapped.
            assert_eq!(sys.deliver().await.len(), 2);
            assert_eq!(sys.meta(sys.tap("outbox:2:0", "447700900111"), APP_SECRET).await, StatusCode::OK);

            let failed = |id: &str| {
                json!({"object": "whatsapp_business_account", "entry": [{"changes": [{"field": "messages", "value": {
                    "metadata": {"phone_number_id": PHONE_ID},
                    "statuses": [{"id": id, "status": "failed", "errors": [{"code": 131026, "title": "Message undeliverable"}]}]
                }}]}]})
            };
            assert_eq!(sys.meta(failed("wamid.1"), APP_SECRET).await, StatusCode::OK);
            assert_eq!(sys.meta(failed("wamid.2"), APP_SECRET).await, StatusCode::OK);
            let row = |id: i64| -> (String, String) {
                sys.db
                    .conn()
                    .query_row("SELECT status, last_error FROM whatsapp_outbox WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
            };
            let (status, error) = row(1);
            assert_eq!(status, "failed");
            assert!(error.contains("131026"), "{error}");
            assert_eq!(row(2).0, "sent", "an answered message was delivered");
            let o = sys.admin.ok("GET", "/api/whatsapp", None).await;
            assert_eq!(o["failed"], 1, "{o}");
            assert_eq!(sys.admin.ok("POST", "/api/whatsapp/retry", Some(json!({}))).await["retrying"], 1);
        }

        /// Hosted (many churches, no helper): Grace sets up its own Meta
        /// credentials and sends through them; Hope, which never set
        /// anything up, queues and sends nothing.
        #[tokio::test]
        async fn business_works_per_church_when_hosted() {
            let fake = FakeBusiness::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let router = axum::Router::new().route("/{version}/{phone}/messages", post(fake_messages)).with_state(fake.clone());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let providers = Arc::new(Providers::new(None, base));

            let (app, store, dir) = super::super::multi_server("wa-business");
            let mut grace = super::super::client_at(&app, "grace.roomlog.test");
            grace.login_admin().await;
            grace
                .ok(
                    "PUT",
                    "/api/whatsapp/settings",
                    Some(json!({"enabled": true, "provider": "business", "notify_bookings": true, "notify_loans": true,
                                "organiser_updates": true, "country_code": "44", "public_url": "https://grace.roomlog.test/",
                                "business_phone_number_id": PHONE_ID, "business_access_token": "grace-token",
                                "business_app_secret": APP_SECRET, "business_verify_token": "verify-me-please"})),
                )
                .await;
            grace
                .ok(
                    "POST",
                    "/api/users",
                    Some(json!({"username": "office", "display_name": "Olive Office", "roles": ["bookings"],
                                "password": "password1", "phone": "+447700900111", "whatsapp": true})),
                )
                .await;
            let hall = grace.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
            let tuesday = next_sunday() + chrono::Duration::days(2);
            let mut public = grace.same_system();
            public
                .ok(
                    "POST",
                    "/api/public/bookings",
                    Some(json!({"room_id": hall, "title": "Choir practice", "organiser_name": "Casey", "email": "c@example.org",
                                "start_at": at(tuesday, "19:00"), "end_at": at(tuesday, "21:00")})),
                )
                .await;

            // One sender pass over every hosted church, as `whatsapp::start` does.
            let (store2, providers2) = (store.clone(), providers.clone());
            tokio::task::spawn_blocking(move || {
                for db in store2.all_churches() {
                    whatsapp::send_due(&db, &providers2);
                }
            })
            .await
            .unwrap();

            let sent = fake.sent.lock().unwrap().clone();
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert!(sent.iter().all(|m| m["_phone_id"] == PHONE_ID), "sent through Grace's own number: {sent:?}");
            for db in store.all_churches() {
                let conn = db.conn();
                let (name, queued): (String, i64) = (
                    crate::db::get_settings(&conn).unwrap().church_name,
                    conn.query_row("SELECT COUNT(*) FROM whatsapp_outbox", [], |r| r.get(0)).unwrap(),
                );
                if name == "Hope Chapel" {
                    assert_eq!(queued, 0, "Hope never opted in");
                }
            }
            // The retry pass reopens just the churches it names (by key).
            let grace_key = store
                .all_churches()
                .into_iter()
                .find(|db| crate::db::get_settings(&db.conn()).unwrap().church_name != "Hope Chapel")
                .map(|db| db.key_str().to_string())
                .unwrap();
            let picked = store.churches_by_key(std::slice::from_ref(&grace_key));
            assert_eq!(picked.len(), 1);
            assert_eq!(picked[0].key_str(), grace_key);
            assert!(store.churches_by_key(&[]).is_empty());
            assert!(store.churches_by_key(&["999999".to_string()]).is_empty());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[tokio::test]
async fn bookings_remember_why_they_were_declined() {
    let mut c = Client::new();
    c.login_admin().await;
    let hall = c.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let sunday = next_sunday();
    c.ok(
        "POST",
        "/api/events",
        Some(json!({"title": "Service", "room_id": hall, "group_id": null,
        "start_date": sunday.to_string(), "start_time": "09:00", "duration_minutes": 180, "recurrence": "weekly"})),
    )
    .await;
    let book =
        |title: &str, s: String, e: String| json!({"room_id": hall, "title": title, "organiser_name": "Casey", "start_at": s, "end_at": e});
    c.ok("POST", "/api/bookings", Some(book("Clashing", at(sunday, "10:00"), at(sunday, "11:00")))).await;
    c.ok("POST", "/api/bookings", Some(book("Odd", at(sunday, "15:00"), at(sunday, "16:00")))).await;
    let pending = c.ok("GET", "/api/bookings?status=pending", None).await;
    let find = |t: &str| pending.as_array().unwrap().iter().find(|b| b["title"] == t).unwrap()["id"].as_i64().unwrap();
    let (clashing, odd) = (find("Clashing"), find("Odd"));
    let reason = |c: Value| c["booking"]["decline_reason"].as_str().unwrap().to_string();

    // Staff say why; only known reasons, and only when declining.
    let (s, _) = c.call("POST", &format!("/api/bookings/{odd}/status"), Some(json!({"status": "declined", "reason": "rude"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = c.call("POST", &format!("/api/bookings/{odd}/status"), Some(json!({"status": "cancelled", "reason": "other"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    c.ok("POST", &format!("/api/bookings/{odd}/status"), Some(json!({"status": "declined", "reason": "unsuitable"}))).await;
    assert_eq!(reason(c.ok("GET", &format!("/api/bookings/{odd}"), None).await), "unsuitable");

    // Not said (e.g. a WhatsApp vote): the room was taken if dates clash.
    c.ok("POST", &format!("/api/bookings/{clashing}/status"), Some(json!({"status": "declined"}))).await;
    assert_eq!(reason(c.ok("GET", &format!("/api/bookings/{clashing}"), None).await), "room_taken");

    // Reopening clears it.
    c.ok("POST", &format!("/api/bookings/{clashing}/status"), Some(json!({"status": "pending"}))).await;
    assert_eq!(reason(c.ok("GET", &format!("/api/bookings/{clashing}"), None).await), "");
}

#[tokio::test]
async fn utilisation_is_recorded_and_survives_changes() {
    let mut c = Client::new();
    c.login_admin().await;
    let id = |v: Value| v["id"].as_i64().unwrap();
    let today = Local::now().date_naive();
    let start = today - Duration::days(28);
    let yesterday = today - Duration::days(1);

    // Opening hours: the church's, and a room's own (canonical form saved).
    let (s, _) =
        c.call("PUT", "/api/settings", Some(json!({"church_name": "Grace", "buffer_hours": 12, "opening_hours": "Mon 25-26"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let saved =
        c.ok("PUT", "/api/settings", Some(json!({"church_name": "Grace", "buffer_hours": 12, "opening_hours": "every day 8-22"}))).await;
    assert_eq!(saved["opening_hours"], "Daily 08:00-22:00");
    let hall = id(c.ok("POST", "/api/rooms", Some(json!({"name": "Hall", "capacity": 100}))).await);
    let small = id(c.ok("POST", "/api/rooms", Some(json!({"name": "Room 2", "capacity": 20, "opening_hours": "mon-fri 9-17"}))).await);
    let rooms = c.ok("GET", "/api/rooms", None).await;
    assert!(rooms.as_array().unwrap().iter().any(|r| r["opening_hours"] == "Mon-Fri 09:00-17:00"), "{rooms}");

    let mic = id(c.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await);
    c.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 2}))).await;

    // A weekly group in the Hall for the last four weeks, and an evening in Room 2 (after its hours).
    let weekly = json!({"title": "Youth", "room_id": hall, "group_id": null, "start_date": start.to_string(),
                        "start_time": "10:00", "duration_minutes": 120, "recurrence": "weekly",
                        "needs": [{"type_id": mic, "quantity": 2}]});
    let youth = id(c.ok("POST", "/api/events", Some(weekly.clone())).await);
    let evening = today - Duration::days(3);
    c.ok(
        "POST",
        "/api/events",
        Some(json!({"title": "Prayer", "room_id": small, "group_id": null,
        "start_date": evening.to_string(), "start_time": "18:00", "duration_minutes": 120, "recurrence": "none"})),
    )
    .await;

    let path = format!("/api/reports/rooms?from={start}&to={yesterday}");
    let room = |r: &Value, rid: i64| r["rooms"].as_array().unwrap().iter().find(|x| x["id"] == rid).unwrap().clone();
    let r = c.ok("GET", &path, None).await;
    assert_eq!(r["period"]["includes_reconstructed"], true, "the first run reconstructs history");
    let h = room(&r, hall);
    assert_eq!(h["busy_minutes"], 4 * 120);
    assert_eq!(h["church_minutes"], 4 * 120);
    assert_eq!(h["open_minutes"], 28 * 14 * 60);
    assert_eq!(h["occurrences"], 4);
    let wd = start.weekday().num_days_from_monday() as usize;
    assert_eq!(h["heat_busy"][wd * 24 + 10], 4 * 60);
    assert_eq!(h["heat_open"][wd * 24 + 10], 4 * 60);
    let s2 = room(&r, small);
    assert_eq!((s2["busy_minutes"].as_i64(), s2["out_of_hours_minutes"].as_i64()), (Some(0), Some(120)));
    // Every room for 100+ people (just the Hall) was taken for those 8 hours, over 4 days.
    let big = r["crunch"].as_array().unwrap().iter().find(|x| x["min_capacity"] == 100).unwrap();
    assert_eq!((big["minutes"].as_i64(), big["days"].as_i64()), (Some(4 * 120), Some(4)));

    // Cancelling one past date afterwards corrects its record.
    let second = at(start + Duration::days(7), "10:00:00");
    let ov = id(c.ok("POST", "/api/overrides", Some(json!({"event_id": youth, "occurrence_start": second}))).await);
    let h = room(&c.ok("GET", &path, None).await, hall);
    assert_eq!((h["busy_minutes"].as_i64(), h["cancelled"].as_i64()), (Some(3 * 120), Some(1)));
    c.ok("DELETE", &format!("/api/overrides/{ov}"), None).await;
    assert_eq!(room(&c.ok("GET", &path, None).await, hall)["busy_minutes"], 4 * 120);

    // Moving the group to Room 2, then deleting it, doesn't rewrite where it met.
    let mut moved = weekly.clone();
    moved["room_id"] = json!(small);
    c.ok("PUT", &format!("/api/events/{youth}"), Some(moved)).await;
    let r = c.ok("GET", &path, None).await;
    assert_eq!(room(&r, hall)["busy_minutes"], 4 * 120);
    assert_eq!(room(&r, small)["out_of_hours_minutes"], 120);
    c.ok("DELETE", &format!("/api/events/{youth}"), None).await;
    assert_eq!(room(&c.ok("GET", &path, None).await, hall)["busy_minutes"], 4 * 120);

    // Nor does deleting the room: it stays in the reports under its name.
    c.ok("DELETE", &format!("/api/rooms/{small}"), None).await;
    let gone = room(&c.ok("GET", &path, None).await, small);
    assert_eq!((gone["name"].as_str(), gone["removed"].as_bool()), (Some("Room 2"), Some(true)));

    // The raw record as a spreadsheet.
    let (s, headers, _) = c.call_with("GET", &format!("/api/reports/usage.csv?from={start}&to={yesterday}"), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(headers[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/csv"));

    // Equipment: the group's two mics, at most, used at once; nothing over stock.
    let e = c.ok("GET", &format!("/api/reports/equipment?from={start}&to={yesterday}"), None).await;
    let node = e["nodes"].as_array().unwrap().iter().find(|n| n["key"] == format!("m{mic}")).unwrap().clone();
    assert_eq!((node["stock"].as_i64(), node["peak_used"].as_i64(), node["days_over"].as_i64()), (Some(2), Some(2), Some(0)));
    assert_eq!(e["bucket"], "week");

    // A loan asking for more than is free is remembered as short.
    let sunday = next_sunday();
    c.ok(
        "POST",
        "/api/events",
        Some(json!({"title": "Service", "room_id": hall, "group_id": null,
        "start_date": sunday.to_string(), "start_time": "09:00", "duration_minutes": 180, "recurrence": "weekly",
        "needs": [{"type_id": mic, "quantity": 1}]})),
    )
    .await;
    c.ok(
        "POST",
        "/api/loans",
        Some(json!({"organiser_name": "Pat", "pickup_at": at(sunday, "08:00"), "return_at": at(sunday, "13:00"),
        "items": [{"type_id": mic, "quantity": 2}]})),
    )
    .await;
    let ahead = sunday + Duration::days(7);
    let e = c.ok("GET", &format!("/api/reports/equipment?from={today}&to={ahead}"), None).await;
    assert_eq!(e["loans"]["short_when_asked"], 1);
    let node = e["nodes"].as_array().unwrap().iter().find(|n| n["key"] == format!("m{mic}")).unwrap().clone();
    assert_eq!((node["short_units"].as_i64(), node["short_loans"].as_i64()), (Some(1), Some(1)));

    // Why bookings were declined: said by staff, or worked out from a clash.
    let book =
        |title: &str, s: String, e: String| json!({"room_id": hall, "title": title, "organiser_name": "Casey", "start_at": s, "end_at": e});
    c.ok("POST", "/api/bookings", Some(book("Clashing", at(sunday, "10:00"), at(sunday, "11:00")))).await;
    c.ok("POST", "/api/bookings", Some(book("Odd", at(sunday, "15:00"), at(sunday, "16:00")))).await;
    let pending = c.ok("GET", "/api/bookings?status=pending", None).await;
    let find = |t: &str| pending.as_array().unwrap().iter().find(|b| b["title"] == t).unwrap()["id"].as_i64().unwrap();
    let (clashing, odd) = (find("Clashing"), find("Odd"));
    let (s, _) = c.call("POST", &format!("/api/bookings/{odd}/status"), Some(json!({"status": "declined", "reason": "rude"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    c.ok("POST", &format!("/api/bookings/{odd}/status"), Some(json!({"status": "declined", "reason": "unsuitable"}))).await;
    c.ok("POST", &format!("/api/bookings/{clashing}/status"), Some(json!({"status": "declined"}))).await;
    assert_eq!(c.ok("GET", &format!("/api/bookings/{clashing}"), None).await["booking"]["decline_reason"], "room_taken");
    let r = c.ok("GET", &format!("/api/reports/rooms?from={today}&to={ahead}"), None).await;
    assert_eq!(r["requests"]["declined_reasons"], json!({"room_taken": 1, "unsuitable": 1}));
    assert_eq!(r["requests"]["room_taken_minutes"], 60);

    let (s, _) = c.call("GET", &format!("/api/reports/rooms?from={today}&to={start}"), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "end before start");
}
