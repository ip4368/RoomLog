//! The unofficial provider: RoomLog's local WhatsApp helper
//! (`whatsapp-helper/`), a small service that links one WhatsApp number the
//! way WhatsApp Web does (whatsmeow).
//!
//! This is not an official integration: WhatsApp can ban the number (see the
//! helper's README). It is configured by the server operator, not per church
//! (`WHATSAPP_HELPER_URL`, `WHATSAPP_HELPER_TOKEN`,
//! `WHATSAPP_WEBHOOK_SECRET`), because one linked number can only serve one
//! church — one banned number must not take out many churches, and church
//! admins must not be able to point the server at arbitrary addresses. It is
//! therefore only offered when RoomLog hosts a single church.

use std::time::Duration as StdDuration;

use axum::http::{HeaderMap, header};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::provider::{Choice, Event, LinkedDevice, Outgoing, ProviderKind, Rejected, SendContext, SendError, Sent, WhatsAppProvider};

/// How far apart the helper's clock and ours may be for a signed event.
const MAX_CLOCK_SKEW_SECS: i64 = 300;

/// How to reach the WhatsApp helper. From the environment:
/// `WHATSAPP_HELPER_URL`, `WHATSAPP_HELPER_TOKEN`, `WHATSAPP_WEBHOOK_SECRET`.
pub struct Helper {
    url: String,
    token: String,
    webhook_secret: String,
    /// For sending: generous, as the helper spaces messages a few seconds apart.
    agent: ureq::Agent,
    /// For status checks from the Settings page, which shouldn't hang.
    quick: ureq::Agent,
}

impl Helper {
    pub fn new(url: &str, token: &str, webhook_secret: &str) -> Helper {
        // The helper runs next to RoomLog: never go through an HTTP proxy from
        // the environment (Docker often sets one), which couldn't reach it.
        let agent = |secs| {
            ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(StdDuration::from_secs(secs)))
                    .http_status_as_error(false)
                    .proxy(None)
                    .build(),
            )
        };
        Helper {
            url: url.trim().trim_end_matches('/').to_string(),
            token: token.to_string(),
            webhook_secret: webhook_secret.to_string(),
            // Longer than the helper can take (a number lookup plus whatsmeow's own ~75s
            // timeout), so RoomLog doesn't give up on a message that is about to go out.
            agent: agent(180),
            quick: agent(5),
        }
    }

    /// `None` if `WHATSAPP_HELPER_URL` isn't set.
    pub fn from_env() -> Result<Option<Helper>, String> {
        let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let Some(url) = var("WHATSAPP_HELPER_URL") else { return Ok(None) };
        let token = var("WHATSAPP_HELPER_TOKEN").ok_or("Set WHATSAPP_HELPER_TOKEN to the helper's WA_TOKEN")?;
        let secret = var("WHATSAPP_WEBHOOK_SECRET").ok_or("Set WHATSAPP_WEBHOOK_SECRET to the helper's WA_WEBHOOK_SECRET")?;
        if secret.len() < 16 {
            return Err("WHATSAPP_WEBHOOK_SECRET must be at least 16 characters".into());
        }
        Ok(Some(Helper::new(&url, &token, &secret)))
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Vec<u8>), String> {
        let url = format!("{}{path}", self.url);
        let auth = format!("Bearer {}", self.token);
        let agent = if path.starts_with("/send/") { &self.agent } else { &self.quick };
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

    /// Sends one message. Returns WhatsApp's message id and the chat it went to.
    pub fn send_message(
        &self,
        to_phone: &str,
        body: &str,
        options: Option<&[String]>,
        reference: &str,
    ) -> Result<(String, String), SendError> {
        let reply = match options {
            Some(options) => {
                self.call("POST", "/send/poll", Some(&json!({ "to": to_phone, "question": body, "options": options, "ref": reference })))?
            }
            None => self.call("POST", "/send/text", Some(&json!({ "to": to_phone, "text": body })))?,
        };
        let id = reply["id"].as_str().unwrap_or_default().to_string();
        if id.is_empty() {
            return Err(SendError::Later("the helper didn't say what it sent".into()));
        }
        Ok((id, reply["to"].as_str().unwrap_or_default().to_string()))
    }

    /// Checks a webhook call really came from the helper: `X-RoomLog-Signature`
    /// is `sha256=` + hex HMAC-SHA256 of `<X-RoomLog-Timestamp>.<body>`.
    pub fn verify(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> bool {
        let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
        let Ok(ts) = get("x-roomlog-timestamp").parse::<i64>() else { return false };
        if (now_unix - ts).abs() > MAX_CLOCK_SKEW_SECS {
            return false;
        }
        let Some(sig) = get("x-roomlog-signature").strip_prefix("sha256=").and_then(from_hex) else { return false };
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(self.webhook_secret.as_bytes()) else { return false };
        mac.update(ts.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        mac.verify_slice(&sig).is_ok()
    }
}

impl WhatsAppProvider for Helper {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Unofficial
    }

    fn send(&self, msg: &Outgoing, reference: &str, _ctx: SendContext) -> Result<Sent, SendError> {
        let (message_id, chat) = self.send_message(&msg.to, &msg.body, msg.options.as_deref(), reference)?;
        Ok(Sent { message_id, chat })
    }

    fn status(&self) -> Result<Value, String> {
        let v = self.call("GET", "/status", None).map_err(|e| e.message().to_string())?;
        Ok(json!({ "linked": v["linked"], "connected": v["connected"], "logged_in": v["logged_in"],
                   "phone": v["phone"], "waiting_for_scan": v["qr"].is_string() }))
    }

    fn events(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> Result<Vec<Event>, Rejected> {
        if !self.verify(headers, body, now_unix) {
            return Err(Rejected::BadSignature);
        }
        let ev: Value = serde_json::from_slice(body).map_err(|_| Rejected::Malformed("Not JSON".into()))?;
        Ok(parse_event(&ev).into_iter().collect())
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
        self.call("POST", "/logout", None).map(|_| ()).map_err(|e| e.message().to_string())
    }
}

/// One event from the helper, in RoomLog's terms.
fn parse_event(ev: &Value) -> Option<Event> {
    match ev["type"].as_str().unwrap_or("") {
        "poll_vote" => {
            // We only send polls to people, never into group chats.
            if ev["is_group"].as_bool().unwrap_or(false) {
                return None;
            }
            // An empty choice means they took their vote back: nothing to undo.
            let choice = ev["options"].as_array().and_then(|o| o.first()).and_then(Value::as_str)?;
            Some(Event::Answer {
                message_id: ev["poll_id"].as_str().unwrap_or("").to_string(),
                // Our own reference to the outbox row, handed back by the helper. It finds the poll
                // even if RoomLog never heard the message id back (e.g. it gave up waiting just as the
                // poll went out, and sent another).
                row: ev["ref"].as_str().and_then(|r| r.strip_prefix("outbox:")).and_then(|r| r.parse().ok()),
                choice: Choice::Label(choice.to_string()),
                // The helper doesn't reliably know who voted; the poll went to one person's private chat.
                from: None,
                sender_name: ev["sender_name"].as_str().unwrap_or("").to_string(),
            })
        }
        "connected" => Some(Event::Connected),
        "logged_out" => {
            Some(Event::Problem("The number was unlinked from RoomLog (or banned). Link it again under Settings → WhatsApp.".into()))
        }
        "temporary_ban" => {
            let mins = ev["expires_in_seconds"].as_i64().unwrap_or(0) / 60;
            Some(Event::Problem(format!(
                "WhatsApp temporarily blocked the number{}. Messages will wait until then; consider sending fewer.",
                if mins > 0 { format!(" for about {mins} minutes") } else { String::new() }
            )))
        }
        // Text replies and reactions: nothing to act on yet.
        _ => None,
    }
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_events_are_read() {
        let vote = json!({"type": "poll_vote", "poll_id": "3EB0", "ref": "outbox:7", "options": ["Approve"],
                          "sender_name": "Olive", "is_group": false});
        assert_eq!(
            parse_event(&vote),
            Some(Event::Answer {
                message_id: "3EB0".into(),
                row: Some(7),
                choice: Choice::Label("Approve".into()),
                from: None,
                sender_name: "Olive".into()
            })
        );
        // Retracted votes and group chats are nothing to act on.
        assert_eq!(parse_event(&json!({"type": "poll_vote", "poll_id": "3EB0", "options": []})), None);
        assert_eq!(parse_event(&json!({"type": "poll_vote", "options": ["Approve"], "is_group": true})), None);
        assert_eq!(parse_event(&json!({"type": "connected"})), Some(Event::Connected));
        assert!(matches!(parse_event(&json!({"type": "temporary_ban", "expires_in_seconds": 600})),
                         Some(Event::Problem(p)) if p.contains("about 10 minutes")));
        assert_eq!(parse_event(&json!({"type": "message"})), None);
    }
}
