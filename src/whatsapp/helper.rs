//! The unofficial WhatsApp helper (`whatsapp-helper/`): a small service next to RoomLog that
//! links one number the way WhatsApp Web does. WhatsApp can ban the number (see the helper's
//! README). Settings: `WHATSAPP_HELPER_URL`, `WHATSAPP_HELPER_TOKEN`, `WHATSAPP_WEBHOOK_SECRET`.

use axum::http::{HeaderMap, header};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::provider::{Event, Kind, LinkedDevice, Outgoing, Provider, Rejected, SendError, Sent, Vote, agent};

/// How far apart the helper's clock and ours may be for a signed event.
const MAX_CLOCK_SKEW_SECS: i64 = 300;

pub struct Helper {
    url: String,
    token: String,
    webhook_secret: String,
    /// For sending: generous, as the helper spaces messages a few seconds apart.
    slow: ureq::Agent,
    /// For status checks from the Settings page, which shouldn't hang.
    quick: ureq::Agent,
}

impl Helper {
    pub fn new(url: &str, token: &str, webhook_secret: &str) -> Helper {
        Helper {
            url: url.trim().trim_end_matches('/').to_string(),
            token: token.to_string(),
            webhook_secret: webhook_secret.to_string(),
            // Longer than the helper can take (a number lookup plus whatsmeow's own ~75s
            // timeout), so RoomLog doesn't give up on a message that is about to go out.
            slow: agent(180, true),
            quick: agent(5, true),
        }
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Vec<u8>), String> {
        let url = format!("{}{path}", self.url);
        let auth = format!("Bearer {}", self.token);
        let agent = if path.starts_with("/send/") { &self.slow } else { &self.quick };
        let resp = match body {
            None if method == "GET" => agent.get(&url).header(header::AUTHORIZATION.as_str(), &auth).call(),
            body => agent
                .post(&url)
                .header(header::AUTHORIZATION.as_str(), &auth)
                .header(header::CONTENT_TYPE.as_str(), "application/json")
                .send(body.cloned().unwrap_or(json!({})).to_string()),
        }
        .map_err(|e| format!("Can't reach the WhatsApp helper at {}: {e}", self.url))?;
        let status = resp.status().as_u16();
        let bytes = resp.into_body().read_to_vec().map_err(|e| e.to_string())?;
        Ok((status, bytes))
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, SendError> {
        let (status, bytes) = self.request(method, path, body).map_err(SendError::Later)?;
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let msg = || v["error"].as_str().map_or_else(|| format!("the helper answered {status}"), String::from);
        match status {
            200..=299 => Ok(v),
            400 => Err(SendError::Never(msg())),
            401 => Err(SendError::Later("the helper refused RoomLog's token: check WHATSAPP_HELPER_TOKEN".into())),
            _ => Err(SendError::Later(msg())),
        }
    }

    /// Checks a webhook call really came from the helper: `X-RoomLog-Signature`
    /// is `sha256=` + hex HMAC-SHA256 of `<X-RoomLog-Timestamp>.<body>`.
    pub fn verify(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> bool {
        let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
        let Ok(ts) = get("x-roomlog-timestamp").parse::<i64>() else { return false };
        if (now_unix - ts).abs() > MAX_CLOCK_SKEW_SECS {
            return false;
        }
        let Some(sig) = get("x-roomlog-signature").strip_prefix("sha256=").and_then(super::from_hex) else { return false };
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(self.webhook_secret.as_bytes()) else { return false };
        mac.update(ts.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        mac.verify_slice(&sig).is_ok()
    }
}

/// Reads one of the helper's events (see its README, "Events").
pub fn parse_event(ev: &Value) -> Event {
    let text = |k: &str| ev[k].as_str().unwrap_or("").to_string();
    match ev["type"].as_str().unwrap_or("") {
        "poll_vote" => Event::Vote(Vote {
            message_id: text("poll_id"),
            reference: text("ref"),
            // An empty list means they took their vote back.
            choice: ev["options"].as_array().and_then(|o| o.first()).and_then(Value::as_str).map(String::from),
            sender_phone: text("sender_phone"),
            sender_name: text("sender_name"),
            in_group: ev["is_group"].as_bool().unwrap_or(false),
            // The helper may not know the number (WhatsApp hides it behind an anonymous id),
            // but a poll goes to one person's private chat, so only they can vote.
            sender_checked: false,
        }),
        "connected" => Event::Connected,
        "logged_out" => Event::LoggedOut,
        "temporary_ban" => Event::TemporaryBan { seconds: ev["expires_in_seconds"].as_i64().unwrap_or(0) },
        _ => Event::Other,
    }
}

impl Provider for Helper {
    fn kind(&self) -> Kind {
        Kind::Helper
    }

    fn send(&self, m: &Outgoing) -> Result<Sent, SendError> {
        let reply = match m.options {
            Some(options) => self.call(
                "POST",
                "/send/poll",
                Some(&json!({ "to": m.to, "question": m.body, "options": options, "ref": m.reference })),
            )?,
            None => self.call("POST", "/send/text", Some(&json!({ "to": m.to, "text": m.body })))?,
        };
        let message_id = reply["id"].as_str().unwrap_or_default().to_string();
        if message_id.is_empty() {
            return Err(SendError::Later("the helper didn't say what it sent".into()));
        }
        Ok(Sent { message_id, chat: reply["to"].as_str().unwrap_or_default().to_string() })
    }

    fn status(&self) -> Result<Value, String> {
        let v = self.call("GET", "/status", None).map_err(SendError::message)?;
        Ok(json!({ "linked": v["linked"], "connected": v["connected"], "logged_in": v["logged_in"], "phone": v["phone"],
                   "waiting_for_scan": v["qr"].is_string() }))
    }

    fn events(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> Result<Vec<Event>, Rejected> {
        if !self.verify(headers, body, now_unix) {
            return Err(Rejected::Unsigned);
        }
        let ev: Value = serde_json::from_slice(body).map_err(|_| Rejected::Malformed("Not JSON".into()))?;
        Ok(vec![parse_event(&ev)])
    }

    fn linked_device(&self) -> Option<&dyn LinkedDevice> {
        Some(self)
    }
}

impl LinkedDevice for Helper {
    fn qr_png(&self) -> Result<Vec<u8>, String> {
        match self.request("GET", "/qr.png", None)? {
            (200, bytes) => Ok(bytes),
            (404, _) => Err("There's no code to scan: the number is already linked, or the helper is still starting".into()),
            (status, _) => Err(format!("the helper answered {status}")),
        }
    }

    fn unlink(&self) -> Result<(), String> {
        self.call("POST", "/logout", None).map(|_| ()).map_err(SendError::message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures() {
        let h = Helper::new("http://127.0.0.1:1", "t", "a-long-enough-secret");
        let body = br#"{"type":"connected"}"#;
        let sign = |ts: i64, secret: &str| {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(format!("{ts}.").as_bytes());
            mac.update(body);
            let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let mut headers = HeaderMap::new();
            headers.insert("x-roomlog-timestamp", ts.to_string().parse().unwrap());
            headers.insert("x-roomlog-signature", format!("sha256={sig}").parse().unwrap());
            headers
        };
        let now = 1_800_000_000;
        assert!(h.verify(&sign(now, "a-long-enough-secret"), body, now));
        assert!(!h.verify(&sign(now, "another-secret-entirely"), body, now), "wrong secret");
        assert!(!h.verify(&sign(now - 3600, "a-long-enough-secret"), body, now), "replayed later");
        assert!(!h.verify(&sign(now, "a-long-enough-secret"), b"{}", now), "body changed");
        assert!(!h.verify(&HeaderMap::new(), body, now), "unsigned");
        assert_eq!(h.events(&sign(now, "a-long-enough-secret"), body, now), Ok(vec![Event::Connected]));
        assert_eq!(h.events(&HeaderMap::new(), body, now), Err(Rejected::Unsigned));
    }

    #[test]
    fn events_are_read() {
        let vote = parse_event(&json!({"type": "poll_vote", "poll_id": "P1", "ref": "outbox:7", "options": ["Approve"],
                                       "sender_phone": "447700900111", "sender_name": "Olive", "is_group": false}));
        assert_eq!(
            vote,
            Event::Vote(Vote {
                message_id: "P1".into(),
                reference: "outbox:7".into(),
                choice: Some("Approve".into()),
                sender_phone: "447700900111".into(),
                sender_name: "Olive".into(),
                in_group: false,
                sender_checked: false,
            })
        );
        let withdrawn = parse_event(&json!({"type": "poll_vote", "poll_id": "P1", "options": []}));
        assert!(matches!(withdrawn, Event::Vote(Vote { choice: None, .. })));
        assert_eq!(parse_event(&json!({"type": "temporary_ban", "expires_in_seconds": 600})), Event::TemporaryBan { seconds: 600 });
        assert_eq!(parse_event(&json!({"type": "reaction", "emoji": "👍"})), Event::Other);
    }
}
