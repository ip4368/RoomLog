//! Meta's official WhatsApp Business Platform, through the Cloud API, under the church's own
//! Meta business account. Settings: `WHATSAPP_CLOUD_*` (see the README, "WhatsApp messages").
//!
//! It differs from the helper in three ways that matter here:
//! * There are no polls. A question is sent with reply buttons, whose hidden payload says
//!   which outbox row and which option it was ("outbox:42|Approve").
//! * A business may only start a conversation with a **template** approved in WhatsApp
//!   Manager. Free-form messages are only allowed within 24 hours of the person last writing
//!   (the "customer service window"). RoomLog knows the window is open when they answered one
//!   of its questions in the last day ([`Outgoing::recently_heard_from`]); otherwise it uses
//!   two templates: one for messages, one for questions with two quick-reply buttons.
//!   Template parameters can't hold line breaks, so messages are flattened to one line.
//! * Meta calls back with its own payloads, signed with the app secret (`X-Hub-Signature-256`),
//!   after checking the webhook with a `GET` carrying our verify token.

use axum::http::{HeaderMap, header};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::provider::{Event, Kind, Outgoing, Provider, Rejected, SendError, Sent, Vote, agent};
use super::truncate;

/// The longest text a template parameter gets from RoomLog (Meta allows 1024 characters
/// for the whole body, including the template's own words).
const MAX_TEMPLATE_PARAM: usize = 900;
/// Limits on interactive (button) messages.
const MAX_BUTTONS: usize = 3;
const MAX_BUTTON_TITLE: usize = 20;
const MAX_BUTTON_ID: usize = 256;
const MAX_INTERACTIVE_BODY: usize = 1024;

/// How to reach the Cloud API, and which templates to use.
#[derive(Clone, Debug)]
pub struct Config {
    /// The business phone number's id (not the number itself).
    pub phone_number_id: String,
    /// A system user's access token with the `whatsapp_business_messaging` permission.
    pub access_token: String,
    /// The Meta app's secret, which signs webhook calls.
    pub app_secret: String,
    /// Our answer to Meta's webhook check, entered with the callback URL in the app dashboard.
    pub verify_token: String,
    /// Template for messages, with one body parameter ({{1}}).
    pub message_template: String,
    /// Template for questions: one body parameter and two quick-reply buttons, the first
    /// meaning yes ("Approve", "Yes, that's fine"), the second no.
    pub question_template: String,
    /// The templates' language code, e.g. "en" or "en_GB".
    pub template_language: String,
    pub api_version: String,
    pub api_url: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            phone_number_id: String::new(),
            access_token: String::new(),
            app_secret: String::new(),
            verify_token: String::new(),
            message_template: "roomlog_message".into(),
            question_template: "roomlog_question".into(),
            template_language: "en".into(),
            api_version: "v23.0".into(),
            api_url: "https://graph.facebook.com".into(),
        }
    }
}

pub struct CloudApi {
    c: Config,
    slow: ureq::Agent,
    quick: ureq::Agent,
}

impl CloudApi {
    pub fn new(mut c: Config) -> Result<CloudApi, String> {
        let is = |s: &str, ok: fn(char) -> bool| !s.is_empty() && s.chars().all(ok);
        if !is(&c.phone_number_id, |ch| ch.is_ascii_digit()) {
            return Err("WHATSAPP_CLOUD_PHONE_NUMBER_ID is the number's id (digits), from WhatsApp Manager → API setup".into());
        }
        for (key, name) in [("WHATSAPP_CLOUD_TEMPLATE_MESSAGE", &c.message_template), ("WHATSAPP_CLOUD_TEMPLATE_QUESTION", &c.question_template)] {
            if !is(name, |ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_') {
                return Err(format!("{key} is a template name: lowercase letters, digits and _"));
            }
        }
        if !is(&c.template_language, |ch| ch.is_ascii_alphabetic() || ch == '_') {
            return Err("WHATSAPP_CLOUD_TEMPLATE_LANGUAGE is a language code like en or en_GB".into());
        }
        if !c.api_version.starts_with('v') || !is(&c.api_version[1..], |ch| ch.is_ascii_digit() || ch == '.') {
            return Err("WHATSAPP_CLOUD_API_VERSION is a Graph API version like v23.0".into());
        }
        c.api_url = c.api_url.trim_end_matches('/').to_string();
        if !(c.api_url.starts_with("https://") || c.api_url.starts_with("http://")) {
            return Err("WHATSAPP_CLOUD_API_URL should start with https://".into());
        }
        // Meta is on the internet: go through a proxy from the environment, if there is one.
        // A stand-in on this machine (tests, a mock) is reached directly.
        let host = c.api_url.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("");
        let local = matches!(host, "127.0.0.1" | "localhost");
        Ok(CloudApi { c, slow: agent(60, local), quick: agent(5, local) })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}/{}{path}", self.c.api_url, self.c.api_version, self.c.phone_number_id)
    }

    fn call(&self, agent: &ureq::Agent, url: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        let auth = format!("Bearer {}", self.c.access_token);
        let resp = match body {
            None => agent.get(url).header(header::AUTHORIZATION.as_str(), &auth).call(),
            Some(b) => agent
                .post(url)
                .header(header::AUTHORIZATION.as_str(), &auth)
                .header(header::CONTENT_TYPE.as_str(), "application/json")
                .send(b.to_string()),
        }
        .map_err(|e| format!("Can't reach WhatsApp's Cloud API at {}: {e}", self.c.api_url))?;
        let status = resp.status().as_u16();
        let bytes = resp.into_body().read_to_vec().map_err(|e| e.to_string())?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    /// The request body for one message: free-form inside the customer service window, a
    /// template outside it.
    fn message(&self, m: &Outgoing) -> Result<Value, SendError> {
        let to = m.to.trim_start_matches('+');
        let content = match (m.options, m.recently_heard_from) {
            (None, true) => json!({ "type": "text", "text": { "preview_url": false, "body": m.body } }),
            (Some(options), true) => {
                if options.is_empty() || options.len() > MAX_BUTTONS {
                    return Err(SendError::Never(format!("WhatsApp allows 1 to {MAX_BUTTONS} buttons, not {}", options.len())));
                }
                let buttons = options
                    .iter()
                    .map(|o| Ok(json!({ "type": "reply", "reply": { "id": payload(m.reference, o)?, "title": truncate(o, MAX_BUTTON_TITLE) } })))
                    .collect::<Result<Vec<_>, SendError>>()?;
                json!({ "type": "interactive", "interactive": {
                    "type": "button",
                    "body": { "text": truncate(m.body, MAX_INTERACTIVE_BODY) },
                    "action": { "buttons": buttons },
                } })
            }
            (None, false) => self.template(&self.c.message_template, m.body, Vec::new()),
            (Some(options), false) => {
                if options.len() != 2 {
                    return Err(SendError::Never(format!(
                        "The question template has two buttons, but this question has {} options",
                        options.len()
                    )));
                }
                let buttons = options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        Ok(json!({ "type": "button", "sub_type": "quick_reply", "index": i.to_string(),
                                   "parameters": [{ "type": "payload", "payload": payload(m.reference, o)? }] }))
                    })
                    .collect::<Result<Vec<_>, SendError>>()?;
                self.template(&self.c.question_template, m.body, buttons)
            }
        };
        let mut message = json!({ "messaging_product": "whatsapp", "recipient_type": "individual", "to": to });
        if let (Some(message), Some(content)) = (message.as_object_mut(), content.as_object()) {
            message.extend(content.clone());
        }
        Ok(message)
    }

    fn template(&self, name: &str, body: &str, buttons: Vec<Value>) -> Value {
        let mut components = vec![json!({ "type": "body", "parameters": [{ "type": "text", "text": template_text(body, MAX_TEMPLATE_PARAM) }] })];
        components.extend(buttons);
        json!({ "type": "template", "template": {
            "name": name,
            "language": { "code": self.c.template_language },
            "components": components,
        } })
    }

    /// Checks `X-Hub-Signature-256`: `sha256=` + hex HMAC-SHA256 of the body, keyed with the
    /// app secret. Meta's calls carry no timestamp; repeats are harmless (see [`super::handle_event`]).
    pub fn verify(&self, headers: &HeaderMap, body: &[u8]) -> bool {
        let sig = headers.get("x-hub-signature-256").and_then(|v| v.to_str().ok()).unwrap_or("");
        let Some(sig) = sig.strip_prefix("sha256=").and_then(super::from_hex) else { return false };
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(self.c.app_secret.as_bytes()) else { return false };
        mac.update(body);
        mac.verify_slice(&sig).is_ok()
    }

    /// Reads a webhook call's payload: votes (button presses) and delivery failures for our
    /// number; everything else is [`Event::Other`] or left out.
    pub fn parse(&self, body: &Value) -> Vec<Event> {
        let mut out = Vec::new();
        let changes = body["entry"].as_array().into_iter().flatten().flat_map(|e| e["changes"].as_array().into_iter().flatten());
        for change in changes {
            let v = &change["value"];
            // One Meta app can serve several numbers.
            if change["field"] != "messages" || v["metadata"]["phone_number_id"].as_str() != Some(self.c.phone_number_id.as_str()) {
                continue;
            }
            let name_of = |wa_id: &str| {
                v["contacts"].as_array().into_iter().flatten().find(|c| c["wa_id"] == wa_id).and_then(|c| c["profile"]["name"].as_str())
            };
            for msg in v["messages"].as_array().into_iter().flatten() {
                let payload = match msg["type"].as_str() {
                    Some("interactive") if msg["interactive"]["type"] == "button_reply" => msg["interactive"]["button_reply"]["id"].as_str(),
                    Some("button") => msg["button"]["payload"].as_str(),
                    _ => None,
                };
                let from = msg["from"].as_str().unwrap_or("");
                out.push(match payload.and_then(parse_payload) {
                    Some((reference, choice)) => Event::Vote(Vote {
                        message_id: msg["context"]["id"].as_str().unwrap_or("").to_string(),
                        reference: reference.to_string(),
                        choice: Some(choice.to_string()),
                        sender_phone: from.to_string(),
                        sender_name: name_of(from).unwrap_or("").to_string(),
                        in_group: false,
                        // `from` is who pressed the button, as WhatsApp knows them.
                        sender_checked: true,
                    }),
                    None => Event::Other,
                });
            }
            for st in v["statuses"].as_array().into_iter().flatten() {
                if st["status"] == "failed" {
                    let error = st["errors"].as_array().and_then(|e| e.first()).map_or_else(|| "Not delivered".to_string(), delivery_error);
                    out.push(Event::NotDelivered { message_id: st["id"].as_str().unwrap_or("").to_string(), error });
                } else {
                    out.push(Event::Other);
                }
            }
        }
        out
    }
}

impl Provider for CloudApi {
    fn kind(&self) -> Kind {
        Kind::Cloud
    }

    fn send(&self, m: &Outgoing) -> Result<Sent, SendError> {
        let message = self.message(m)?;
        let (status, v) = self.call(&self.slow, &self.url("/messages"), Some(&message)).map_err(SendError::Later)?;
        if !(200..300).contains(&status) {
            return Err(classify(status, &v));
        }
        let message_id = v["messages"][0]["id"].as_str().unwrap_or_default().to_string();
        if message_id.is_empty() {
            return Err(SendError::Later("WhatsApp didn't say what it sent".into()));
        }
        let chat = v["contacts"][0]["wa_id"].as_str().unwrap_or(m.to.trim_start_matches('+')).to_string();
        Ok(Sent { message_id, chat })
    }

    fn status(&self) -> Result<Value, String> {
        let url = format!("{}?fields=display_phone_number,verified_name,quality_rating", self.url(""));
        let (status, v) = self.call(&self.quick, &url, None)?;
        if !(200..300).contains(&status) {
            return Err(classify(status, &v).message());
        }
        let phone: String = v["display_phone_number"].as_str().unwrap_or("").chars().filter(char::is_ascii_digit).collect();
        Ok(json!({ "linked": true, "connected": true, "logged_in": true, "phone": phone,
                   "verified_name": v["verified_name"], "quality_rating": v["quality_rating"] }))
    }

    fn events(&self, headers: &HeaderMap, body: &[u8], _now_unix: i64) -> Result<Vec<Event>, Rejected> {
        if !self.verify(headers, body) {
            return Err(Rejected::Unsigned);
        }
        let v: Value = serde_json::from_slice(body).map_err(|_| Rejected::Malformed("Not JSON".into()))?;
        if v["object"] != "whatsapp_business_account" {
            return Err(Rejected::Malformed("Not a WhatsApp Business Account webhook".into()));
        }
        Ok(self.parse(&v))
    }

    fn confirm_subscription(&self, mode: &str, token: &str, challenge: &str) -> Option<String> {
        // Only echo what Meta sends (a number), so this can't be used to reflect other content.
        let plain = !challenge.is_empty() && challenge.len() <= 128 && challenge.bytes().all(|b| b.is_ascii_alphanumeric());
        (mode == "subscribe" && plain && same(token, &self.c.verify_token)).then(|| challenge.to_string())
    }

    fn details(&self) -> Value {
        json!({ "message_template": self.c.message_template, "question_template": self.c.question_template,
                "template_language": self.c.template_language })
    }
}

/// A button's hidden payload: our reference and the option it stands for.
fn payload(reference: &str, option: &str) -> Result<String, SendError> {
    let p = format!("{reference}|{option}");
    if p.len() > MAX_BUTTON_ID {
        return Err(SendError::Never("The answer is too long for a WhatsApp button".into()));
    }
    Ok(p)
}

fn parse_payload(p: &str) -> Option<(&str, &str)> {
    let (reference, choice) = p.split_once('|')?;
    (reference.starts_with("outbox:") && !choice.is_empty()).then_some((reference, choice))
}

/// Template parameters can't hold line breaks, tabs or more than four spaces in a row: the
/// message on one line, at most `max` characters, keeping a link at the end whole.
fn template_text(body: &str, max: usize) -> String {
    let (text, link) = match body.rsplit_once('\n') {
        Some((rest, last)) if last.starts_with("https://") || last.starts_with("http://") => (rest, Some(last.trim())),
        _ => (body, None),
    };
    let flat = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    match link {
        Some(link) => {
            let room = max.saturating_sub(link.chars().count() + 1).max(1);
            format!("{} {link}", truncate(&flat, room))
        }
        None => truncate(&flat, max),
    }
}

/// Compares secrets without giving away, by timing, how much of a guess was right.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Meta's error as one line: what it says, its details and its code.
fn error_text(e: &Value) -> String {
    let what = e["error_user_msg"].as_str().or(e["message"].as_str()).or(e["title"].as_str()).unwrap_or("unknown error");
    let details = e["error_data"]["details"].as_str().filter(|d| !d.is_empty() && *d != what);
    let code = e["code"].as_i64().map(|c| format!(" (code {c})")).unwrap_or_default();
    match details {
        Some(d) => format!("{what}: {d}{code}"),
        None => format!("{what}{code}"),
    }
}

/// Whether a refused send is worth trying again. See Meta's "Error codes" for the Cloud API.
fn classify(status: u16, v: &Value) -> SendError {
    let e = &v["error"];
    let text = error_text(e);
    match e["code"].as_i64() {
        // The token expired or lacks permission: an operator can fix that before we give up.
        Some(190) => SendError::Later(format!("WhatsApp refused the access token, check WHATSAPP_CLOUD_ACCESS_TOKEN: {text}")),
        Some(10 | 200..=299) => SendError::Later(format!("RoomLog's access is missing a permission: {text}")),
        // Rate limits, and trouble on Meta's side.
        Some(4 | 80007 | 130429 | 131048 | 131056 | 1 | 2 | 131000 | 131016 | 133004) => SendError::Later(text),
        Some(132001) => SendError::Never(format!(
            "The template isn't in WhatsApp Manager in this language (check WHATSAPP_CLOUD_TEMPLATE_* and its approval): {text}"
        )),
        Some(131047) => SendError::Never(format!("More than 24 hours since they last wrote, so only a template can go: {text}")),
        _ if status == 429 || status >= 500 || status == 401 => SendError::Later(if e.is_null() { format!("WhatsApp answered {status}") } else { text }),
        _ => SendError::Never(if e.is_null() { format!("WhatsApp answered {status}") } else { text }),
    }
}

/// Why WhatsApp couldn't deliver a message it had accepted.
fn delivery_error(e: &Value) -> String {
    match e["code"].as_i64() {
        Some(131047) => "Not delivered: they haven't written to this number in the last 24 hours, so WhatsApp only allows a template".into(),
        Some(131026) => "Not delivered: the number may not be on WhatsApp, or can't receive business messages yet".into(),
        _ => format!("Not delivered: {}", error_text(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api() -> CloudApi {
        CloudApi::new(Config {
            phone_number_id: "106540352242922".into(),
            access_token: "token".into(),
            app_secret: "the-app-secret-0123456789".into(),
            verify_token: "the-verify-token-123".into(),
            ..Config::default()
        })
        .unwrap()
    }

    fn out<'a>(body: &'a str, options: Option<&'a [String]>, window: bool) -> Outgoing<'a> {
        Outgoing { to: "+447700900111", body, options, reference: "outbox:7", recently_heard_from: window }
    }

    #[test]
    fn messages_are_free_form_inside_the_window_and_templates_outside() {
        let api = api();
        let options = vec!["Approve".to_string(), "Decline".to_string()];

        let text = api.message(&out("Hello\nthere", None, true)).unwrap();
        assert_eq!(text["to"], "447700900111");
        assert_eq!(text["type"], "text");
        assert_eq!(text["text"]["body"], "Hello\nthere");

        let buttons = api.message(&out("Approve booking #1?", Some(&options), true)).unwrap();
        assert_eq!(buttons["interactive"]["type"], "button");
        assert_eq!(buttons["interactive"]["action"]["buttons"][1]["reply"], json!({"id": "outbox:7|Decline", "title": "Decline"}));

        let t = api.message(&out("📅 New request #1\nChoir\nhttps://rooms.example.org/admin/bookings/1", None, false)).unwrap();
        assert_eq!(t["type"], "template");
        assert_eq!(t["template"]["name"], "roomlog_message");
        assert_eq!(t["template"]["language"]["code"], "en");
        assert_eq!(
            t["template"]["components"][0]["parameters"][0]["text"],
            "📅 New request #1 · Choir https://rooms.example.org/admin/bookings/1"
        );

        let q = api.message(&out("Approve booking #1?", Some(&options), false)).unwrap();
        assert_eq!(q["template"]["name"], "roomlog_question");
        let components = q["template"]["components"].as_array().unwrap();
        assert_eq!(components[1]["index"], "0");
        assert_eq!(components[1]["parameters"][0]["payload"], "outbox:7|Approve");
        assert_eq!(components[2]["parameters"][0]["payload"], "outbox:7|Decline");

        let three: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert!(matches!(api.message(&out("?", Some(&three), false)), Err(SendError::Never(_))), "the template has two buttons");
    }

    #[test]
    fn template_text_is_one_line_and_keeps_the_link() {
        assert_eq!(template_text("a\n\n  b\tc     d", 100), "a · b c d");
        let long = format!("{}\nhttps://x.org/1", "word ".repeat(100));
        let t = template_text(&long, 40);
        assert!(t.ends_with("… https://x.org/1") && t.chars().count() <= 40, "{t}");
    }

    #[test]
    fn webhooks_are_checked_and_read() {
        let api = api();
        let body = json!({
            "object": "whatsapp_business_account",
            "entry": [{ "id": "WABA", "changes": [{ "field": "messages", "value": {
                "messaging_product": "whatsapp",
                "metadata": { "display_phone_number": "15550000000", "phone_number_id": "106540352242922" },
                "contacts": [{ "profile": { "name": "Olive" }, "wa_id": "447700900111" }],
                "messages": [
                    { "from": "447700900111", "id": "wamid.IN1", "type": "interactive", "context": { "id": "wamid.Q1" },
                      "interactive": { "type": "button_reply", "button_reply": { "id": "outbox:7|Approve", "title": "Approve" } } },
                    { "from": "447700900111", "id": "wamid.IN2", "type": "button", "context": { "id": "wamid.Q2" },
                      "button": { "payload": "outbox:8|No, sorry", "text": "No" } },
                    { "from": "447700900111", "id": "wamid.IN3", "type": "text", "text": { "body": "thanks" } }
                ],
                "statuses": [
                    { "id": "wamid.OUT1", "status": "failed", "recipient_id": "447700900222",
                      "errors": [{ "code": 131047, "title": "Re-engagement message" }] },
                    { "id": "wamid.OUT2", "status": "delivered", "recipient_id": "447700900222" }
                ]
            } }, { "field": "messages", "value": {
                "metadata": { "phone_number_id": "SOMEONE-ELSES-NUMBER" },
                "messages": [{ "from": "1", "type": "button", "button": { "payload": "outbox:1|Approve" } }]
            } }] }]
        })
        .to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(b"the-app-secret-0123456789").unwrap();
        mac.update(body.as_bytes());
        let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let mut headers = HeaderMap::new();
        headers.insert("x-hub-signature-256", format!("sha256={sig}").parse().unwrap());

        assert_eq!(api.events(&HeaderMap::new(), body.as_bytes(), 0), Err(Rejected::Unsigned));
        assert_eq!(api.events(&headers, b"{}", 0), Err(Rejected::Unsigned), "the body was changed");
        let events = api.events(&headers, body.as_bytes(), 0).unwrap();
        assert_eq!(events.len(), 5, "{events:?}");
        assert_eq!(
            events[0],
            Event::Vote(Vote {
                message_id: "wamid.Q1".into(),
                reference: "outbox:7".into(),
                choice: Some("Approve".into()),
                sender_phone: "447700900111".into(),
                sender_name: "Olive".into(),
                in_group: false,
                sender_checked: true,
            })
        );
        assert!(matches!(&events[1], Event::Vote(v) if v.reference == "outbox:8" && v.choice.as_deref() == Some("No, sorry")));
        assert_eq!(events[2], Event::Other);
        assert!(matches!(&events[3], Event::NotDelivered { message_id, error } if message_id == "wamid.OUT1" && error.contains("24 hours")));
        assert_eq!(events[4], Event::Other);
    }

    #[test]
    fn the_webhook_check_needs_our_verify_token() {
        let api = api();
        assert_eq!(api.confirm_subscription("subscribe", "the-verify-token-123", "1158201444"), Some("1158201444".into()));
        assert_eq!(api.confirm_subscription("subscribe", "a-guess", "1158201444"), None);
        assert_eq!(api.confirm_subscription("unsubscribe", "the-verify-token-123", "1158201444"), None);
        assert_eq!(api.confirm_subscription("subscribe", "the-verify-token-123", "<script>"), None);
    }

    #[test]
    fn refusals_are_retried_only_when_that_can_help() {
        let err = |code: i64| json!({ "error": { "message": "x", "code": code } });
        assert!(matches!(classify(400, &err(131026)), SendError::Never(_)));
        assert!(matches!(classify(400, &err(132001)), SendError::Never(m) if m.contains("template")));
        assert!(matches!(classify(400, &err(130429)), SendError::Later(_)));
        assert!(matches!(classify(401, &err(190)), SendError::Later(m) if m.contains("ACCESS_TOKEN")));
        assert!(matches!(classify(503, &Value::Null), SendError::Later(_)));
        assert!(matches!(classify(400, &Value::Null), SendError::Never(_)));
    }

    #[test]
    fn bad_settings_are_refused() {
        let base = || Config { phone_number_id: "1".into(), ..Config::default() };
        assert!(CloudApi::new(Config { phone_number_id: "+44 7700".into(), ..base() }).is_err());
        assert!(CloudApi::new(Config { message_template: "RoomLog Message".into(), ..base() }).is_err());
        assert!(CloudApi::new(Config { api_version: "23".into(), ..base() }).is_err());
        assert!(CloudApi::new(Config { api_url: "graph.facebook.com".into(), ..base() }).is_err());
        assert!(CloudApi::new(base()).is_ok());
    }
}
