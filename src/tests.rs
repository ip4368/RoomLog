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

    /// A system with WhatsApp (WAHA) enabled against `waha_url`.
    fn whatsapp(waha_url: String) -> Self {
        let conn = db::open(":memory:").unwrap();
        auth::create_user(&conn, "admin", "Admin", "correct horse", &[Role::Admin]).unwrap();
        let cfg = crate::whatsapp::WhatsappConfig {
            base_url: waha_url,
            api_key: "test-key".into(),
            session: "default".into(),
            webhook_secret: "test-secret".into(),
            webhook_url: None,
            proxy: None,
            public_base_url: "https://rooms.example.test".into(),
        };
        Client { app: app(api::AppState::new(conn, false).with_whatsapp(Some(cfg))), cookie: None, host: None }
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
    let fixed = c
        .ok("POST", "/api/equipment", Some(json!({"name": "Installed projector", "lendable": false})))
        .await["id"]
        .as_i64()
        .unwrap();
    c.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 6}))).await;
    c.ok("PUT", "/api/stock", Some(json!({"room_id": youth, "type_id": mic, "quantity": 2}))).await;
    c.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": fixed, "quantity": 1}))).await;
    let group = c
        .ok(
            "POST",
            "/api/groups",
            Some(json!({"name": "Sunday Team", "contact_name": "Sam", "contact_phone": "0400"})),
        )
        .await["id"]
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
        .ok(
            "POST",
            "/api/public/check",
            Some(json!({"pickup_at": pickup, "return_at": ret, "items": [{"type_id": mic, "quantity": 1}]})),
        )
        .await;
    assert_eq!(check["items"][0]["available"], 0);

    // Cancelling releases both the equipment and the group's agreement.
    c.ok("POST", &format!("/api/public/requests/{token}/cancel"), None).await;
    let check = c
        .ok(
            "POST",
            "/api/public/check",
            Some(json!({"pickup_at": pickup, "return_at": ret, "items": [{"type_id": mic, "quantity": 4}]})),
        )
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
    let (s, _) = admin
        .call("POST", "/api/users", Some(json!({"username": "x", "display_name": "X", "roles": [], "password": "long-enough"})))
        .await;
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
    let (s, _) = office
        .call("POST", "/api/me/password", Some(json!({"current_password": "wrong", "new_password": "new-office-pass"})))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    office
        .ok("POST", "/api/me/password", Some(json!({"current_password": "office-pass", "new_password": "new-office-pass"})))
        .await;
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
        .call(
            "PUT",
            &format!("/api/users/{admin_id}"),
            Some(json!({"username": "admin", "display_name": "Admin", "roles": ["av"]})),
        )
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
        admin
            .ok("POST", "/api/users", Some(json!({"username": u, "display_name": n, "roles": [r], "password": "password1"})))
            .await;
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
    let (s, _) = public
        .call("POST", "/api/public/bookings", Some(request(store, "X", at(tuesday, "19:00"), at(tuesday, "21:00"), json!({}))))
        .await;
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
        .ok("POST", &format!("/api/bookings/{choir_id}/approve"), Some(json!({"create_group": true, "message": "See you then"})))
        .await;
    let choir_event = approved["event_id"].as_i64().unwrap();
    let detail = office.ok("GET", &format!("/api/bookings/{choir_id}"), None).await;
    assert_eq!(detail["booking"]["status"], "approved");
    assert_eq!(detail["booking"]["decided_by"], "Olive Office");
    let groups = office.ok("GET", "/api/groups", None).await;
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
            Some(request(hall, "Youth band", at(week3, "20:00"), at(week3, "21:30"),
                         json!({"recurrence": "weekly", "until": (week3 + Duration::days(14)).to_string()}))),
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
            Some(request(hall, "Wedding", at(saturday, "10:00"), at(saturday, "16:00"),
                         json!({"needs": [{"type_id": mic, "quantity": 4}]}))),
        )
        .await;
    let pending = office.ok("GET", "/api/bookings?status=pending", None).await;
    let wedding = pending.as_array().unwrap().iter().find(|b| b["title"] == "Wedding").unwrap()["id"].as_i64().unwrap();
    let detail = office.ok("GET", &format!("/api/bookings/{wedding}"), None).await;
    assert_eq!(detail["equipment_impact"][0]["loan_id"], loan);
    assert_eq!(detail["equipment_impact"][0]["short_by"], 2);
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
    c.ok("PUT", &format!("/api/events/{event}"), Some(json!({
        "title": "Service", "room_id": hall, "group_id": null,
        "start_date": sunday.to_string(), "start_time": "09:00", "duration_minutes": 180,
        "recurrence": "weekly", "needs": [{"kind_id": spare, "quantity": 0}, {"kind_id": vocal, "quantity": 1}]
    }))).await;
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
        .call("POST", "/api/public/bookings/check", Some(booking(json!([{"kind_id": vocal, "quantity": 2}, {"type_id": e835, "quantity": 2}]))))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = c
        .call("POST", "/api/public/bookings/check", Some(booking(json!([{"kind_id": vocal, "quantity": 4}, {"type_id": e835, "quantity": 2}]))))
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
    let request = |items: Value| json!({"organiser_name": "Pat", "email": "p@example.org", "pickup_at": pickup, "return_at": ret, "items": items});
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
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "loan and booking requests share a budget");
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
        })
    };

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
    assert_eq!(church.ok("GET", "/api/me", None).await["display_name"], "Pat Vicar");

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
    let resp = c
        .app
        .clone()
        .oneshot(Request::builder().uri("/api/export").header(header::COOKIE, c.cookie.clone().unwrap()).body(Body::empty()).unwrap())
        .await
        .unwrap();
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
    drop(conn);
    remove_db(&path);

    // Only admins.
    c.ok("POST", "/api/users", Some(json!({"username": "av", "display_name": "AV", "password": "long enough", "roles": ["av"], "active": true}))).await;
    let mut av = c.same_system();
    av.login("av", "long enough").await;
    assert_eq!(av.call("GET", "/api/export", None).await.0, StatusCode::FORBIDDEN);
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
    admin
        .ok("POST", "/api/overrides", Some(json!({"event_id": service, "occurrence_start": at(next, "09:00"), "note": "Away day"})))
        .await;

    let mut public = admin.same_system();
    let request = |room: i64, title: &str, start: String, end: String| {
        json!({"room_id": room, "title": title, "organiser_name": "Casey", "email": "c@example.org",
               "start_at": start, "end_at": end})
    };
    // Overlaps the service; two requests competing for the lounge; one free.
    for (room, title, s, e) in [
        (hall, "Clashing", "11:00", "13:00"),
        (lounge, "First", "14:00", "16:00"),
        (lounge, "Second", "15:00", "17:00"),
        (hall, "Free", "13:00", "14:00"),
    ] {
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

// ------------------------------------------------------------------ whatsapp

/// A mock WAHA: answers `POST /api/sendText` with a fresh message id and
/// records every request body.
fn mock_waha() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let counter = std::sync::Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = 0;
            loop {
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = p + 4;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let len: usize = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                .unwrap_or(0);
            while buf.len() < header_end + len {
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }
            seen2.lock().unwrap().push(format!("{head}\n{}", String::from_utf8_lossy(&buf[header_end..])));
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            let body = if head.contains("/api/sendText") {
                format!("{{\"id\":\"true_447700900456@c.us_TESTMSG{n}\"}}")
            } else if head.contains("/api/sessions/default") {
                "{\"name\":\"default\",\"status\":\"WORKING\"}".to_string()
            } else {
                "{}".to_string()
            };
            let resp = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn whatsapp_staff_alert_and_equipment_ask_yes_and_no() {
    let (waha_url, sent) = mock_waha();
    let mut admin = Client::whatsapp(waha_url);
    admin.login_admin().await;

    // An AV volunteer with an international phone gets alerts.
    let av = admin
        .ok(
            "POST",
            "/api/users",
            Some(json!({"username": "avlead", "display_name": "AV Lead", "email": "",
                        "phone": "+44 7700 900123", "password": "correct horse battery", "roles": ["av"], "active": true})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let users = admin.ok("GET", "/api/users", None).await;
    assert_eq!(users.as_array().unwrap().iter().find(|u| u["id"] == av).unwrap()["phone"], "+44 7700 900123");
    // A local-format phone is rejected for WhatsApp use.
    let (s, _) = admin
        .call(
            "POST",
            "/api/users",
            Some(json!({"username": "local", "display_name": "Local", "email": "",
                        "phone": "07700 900123", "password": "correct horse battery", "roles": ["av"], "active": true})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Main Hall"}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 6}))).await;
    let group = admin
        .ok(
            "POST",
            "/api/groups",
            Some(json!({"name": "Sunday Team", "contact_name": "Sam", "contact_phone": "+447700900456"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let sunday = next_sunday();
    let event = admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Morning Service", "room_id": hall, "group_id": group,
                        "start_date": sunday.format("%Y-%m-%d").to_string(), "start_time": "09:00",
                        "duration_minutes": 180, "recurrence": "weekly", "interval_weeks": 1,
                        "needs": [{"type_id": mic, "quantity": 5}]})),
        )
        .await["id"]
        .as_i64()
        .unwrap();

    let sat = sunday - Duration::days(1);
    let mut public = admin.same_system();
    public
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({"organiser_name": "Pat", "email": "pat@example.org", "event_name": "Camp",
                        "pickup_at": at(sat, "10:00"), "return_at": at(sunday, "20:00"),
                        "items": [{"type_id": mic, "quantity": 4}]})),
        )
        .await;

    // The public loan queued exactly one staff alert, to the AV lead.
    let outbox = admin.ok("GET", "/api/whatsapp/outbox", None).await;
    let alerts: Vec<&Value> = outbox.as_array().unwrap().iter().filter(|o| o["kind"] == "staff_alert").collect();
    assert_eq!(alerts.len(), 1, "outbox: {outbox}");
    assert_eq!(alerts[0]["to_phone"], "447700900123");

    let loan_id = admin.ok("GET", "/api/loans?status=pending", None).await[0]["id"].as_i64().unwrap();
    let detail = admin.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    let ask = detail["evaluation"]["items"][0]["resolutions"][0]["asks"][0].clone();
    assert_eq!(ask["event_id"], event);

    // Staff send that ask over WhatsApp; it is queued, then flushed to WAHA.
    let created = admin
        .ok(
            "POST",
            "/api/whatsapp/asks",
            Some(json!({"loan_id": loan_id, "group_id": group, "event_id": ask["event_id"],
                        "occurrence_start": ask["start"], "type_id": mic,
                        "normally": ask["normally"], "reduce_to": ask["reduce_to"]})),
        )
        .await;
    let ask_id = created["id"].as_i64().unwrap();
    admin.ok("POST", "/api/whatsapp/flush", None).await;
    let bodies = sent.lock().unwrap().join("\n");
    assert!(bodies.contains("/api/sendText"), "{bodies}");
    assert!(bodies.contains("X-Api-Key: test-key") || bodies.to_ascii_lowercase().contains("x-api-key: test-key"), "{bodies}");
    assert!(bodies.contains("447700900456@c.us"), "{bodies}");
    let detail = admin.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["whatsapp_enabled"], true);
    assert_eq!(detail["whatsapp_asks"][0]["status"], "pending");
    let wa_id = detail["whatsapp_asks"][0]["wa_message_id"].as_str().unwrap().to_string();
    assert!(wa_id.contains("TESTMSG"), "{wa_id}");

    let webhook = |id: &str, body: &str, reply: Option<&str>| {
        let mut payload = json!({"id": id, "from": "447700900456@c.us", "to": "447700900999@c.us",
                                 "fromMe": false, "body": body});
        if let Some(r) = reply {
            payload["replyTo"] = json!({"id": r});
        }
        json!({"event": "message", "session": "default", "payload": payload})
    };
    let short_id = wa_id.rsplit('_').next().unwrap().to_string();

    // A webhook without the shared secret is refused.
    let (s, _) = public.call("POST", "/api/whatsapp/webhook", Some(webhook("reply-noauth", "YES", Some(&short_id)))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Sam quotes the ask and replies YES: the override is recorded.
    let (s, _, v) = public
        .call_with(
            "POST",
            "/api/whatsapp/webhook",
            Some(webhook("reply-yes-1", "Yes, fine", Some(&short_id))),
            &[("X-RoomLog-WhatsApp-Secret", "test-secret")],
        )
        .await;
    assert!(s.is_success(), "{s}: {v}");
    let detail = admin.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["agreed_overrides"].as_array().unwrap().len(), 1);
    assert_eq!(detail["whatsapp_asks"][0]["status"], "agreed");
    assert_eq!(detail["whatsapp_asks"][0]["id"], ask_id);
    assert_eq!(detail["evaluation"]["fully_available"], true);

    // The same webhook delivered again changes nothing.
    public
        .call_with(
            "POST",
            "/api/whatsapp/webhook",
            Some(webhook("reply-yes-1", "Yes, fine", Some(&short_id))),
            &[("X-RoomLog-WhatsApp-Secret", "test-secret")],
        )
        .await;
    let detail = admin.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["agreed_overrides"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn whatsapp_ask_no_records_no_override() {
    let (waha_url, _sent) = mock_waha();
    let mut admin = Client::whatsapp(waha_url);
    admin.login_admin().await;
    let hall = admin.ok("POST", "/api/rooms", Some(json!({"name": "Hall"}))).await["id"].as_i64().unwrap();
    let mic = admin.ok("POST", "/api/equipment", Some(json!({"name": "SM58"}))).await["id"].as_i64().unwrap();
    admin.ok("PUT", "/api/stock", Some(json!({"room_id": hall, "type_id": mic, "quantity": 2}))).await;
    let group = admin
        .ok("POST", "/api/groups", Some(json!({"name": "Band", "contact_name": "Jo", "contact_phone": "+447700900456"})))
        .await["id"]
        .as_i64()
        .unwrap();
    let sunday = next_sunday();
    admin
        .ok(
            "POST",
            "/api/events",
            Some(json!({"title": "Service", "room_id": hall, "group_id": group,
                        "start_date": sunday.format("%Y-%m-%d").to_string(), "start_time": "09:00",
                        "duration_minutes": 120, "recurrence": "weekly",
                        "needs": [{"type_id": mic, "quantity": 2}]})),
        )
        .await;
    let mut public = admin.same_system();
    public
        .ok(
            "POST",
            "/api/public/requests",
            Some(json!({"organiser_name": "Pat", "email": "p@example.org", "event_name": "Fete",
                        "pickup_at": at(sunday, "08:00"), "return_at": at(sunday, "18:00"),
                        "items": [{"type_id": mic, "quantity": 2}]})),
        )
        .await;
    let loan_id = admin.ok("GET", "/api/loans?status=pending", None).await[0]["id"].as_i64().unwrap();
    let detail = admin.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    let ask = detail["evaluation"]["items"][0]["resolutions"][0]["asks"][0].clone();
    admin
        .ok(
            "POST",
            "/api/whatsapp/asks",
            Some(json!({"loan_id": loan_id, "group_id": group, "event_id": ask["event_id"],
                        "occurrence_start": ask["start"], "type_id": mic,
                        "normally": ask["normally"], "reduce_to": ask["reduce_to"]})),
        )
        .await;
    admin.ok("POST", "/api/whatsapp/flush", None).await;

    // A bare NO from the asked number decides the only pending ask.
    let (s, _, v) = public
        .call_with(
            "POST",
            "/api/whatsapp/webhook",
            Some(json!({"event": "message", "session": "default",
                        "payload": {"id": "reply-no-1", "from": "447700900456@c.us",
                                    "to": "447700900999@c.us", "fromMe": false, "body": "NO"}})),
            &[("X-RoomLog-WhatsApp-Secret", "test-secret")],
        )
        .await;
    assert!(s.is_success(), "{s}: {v}");
    let detail = admin.ok("GET", &format!("/api/loans/{loan_id}"), None).await;
    assert_eq!(detail["whatsapp_asks"][0]["status"], "declined");
    assert_eq!(detail["agreed_overrides"].as_array().unwrap().len(), 0);
    assert_eq!(detail["evaluation"]["fully_available"], false);
}

#[tokio::test]
async fn whatsapp_disabled_by_default() {
    let mut c = Client::new();
    c.login_admin().await;
    let status = c.ok("GET", "/api/whatsapp/status", None).await;
    assert_eq!(status["enabled"], false);
    let (s, _) = c.call("POST", "/api/whatsapp/flush", None).await;
    assert_eq!(s, StatusCode::OK, "flushing with WhatsApp off is a no-op");
}
