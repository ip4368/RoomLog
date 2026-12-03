//! The official provider: Meta's WhatsApp Business Platform (Cloud API).
//!
//! Each church registers its own number with Meta and pastes its credentials
//! into Settings → WhatsApp (see docs/whatsapp-business.md). RoomLog sends
//! through the Graph API:
//!
//! * Within 24 hours of the recipient's last message (the "customer service
//!   window"), free-form text and interactive reply buttons are allowed.
//!   RoomLog's polls become reply buttons; a tap comes back on the webhook
//!   with the button id `outbox:<id>:<option index>`.
//! * Outside the window, only pre-approved template messages may be sent,
//!   and Meta charges for them. A poll becomes a utility template with
//!   quick-reply buttons carrying the same `outbox:<id>:<index>` payload; a
//!   plain notification becomes a notification template whose one parameter
//!   is the message text (flattened: template parameters may not contain
//!   newlines).
//!
//! Credentials belong to the church and live in its database; the API base
//! does not (an operator setting), so a church admin on a hosted server
//! cannot make RoomLog call arbitrary addresses.

use std::time::Duration as StdDuration;

use axum::http::{HeaderMap, header};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::provider::{Choice, Event, Outgoing, ProviderKind, Rejected, SendContext, SendError, Sent, WhatsAppProvider};

pub const DEFAULT_API_BASE: &str = "https://graph.facebook.com";
pub const DEFAULT_API_VERSION: &str = "v21.0";
pub const DEFAULT_LANGUAGE: &str = "en_GB";
pub const DEFAULT_TEMPLATE_NOTIFICATION: &str = "roomlog_notification";
pub const DEFAULT_TEMPLATE_APPROVAL: &str = "roomlog_approval_request";
pub const DEFAULT_TEMPLATE_ASK: &str = "roomlog_manage_less_request";

/// A church's Business Platform configuration, as stored in its settings.
/// Secrets are only ever held here long enough to send or check a webhook.
#[derive(Clone, Debug)]
pub struct BusinessConfig {
    pub phone_number_id: String,
    /// For sending; "" while not entered yet (webhooks don't need it).
    pub access_token: String,
    /// Meta signs webhook deliveries with the app secret.
    pub app_secret: String,
    /// Made up by the church and entered in Meta too, for Meta's webhook check.
    pub verify_token: String,
    pub api_version: String,
    /// Template language code, exactly as the templates were created.
    pub language: String,
    pub template_notification: String,
    pub template_approval: String,
    pub template_ask: String,
}

impl BusinessConfig {
    /// The template for a choice message with this purpose.
    fn choice_template(&self, purpose: &str) -> &str {
        if purpose == "ask" {
            &self.template_ask
        } else {
            &self.template_approval
        }
    }
}

pub struct BusinessProvider {
    base: String,
    cfg: BusinessConfig,
    agent: ureq::Agent,
    quick: ureq::Agent,
}

impl BusinessProvider {
    pub fn new(base: &str, cfg: BusinessConfig) -> BusinessProvider {
        let agent = |secs| {
            ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(StdDuration::from_secs(secs)))
                    .http_status_as_error(false)
                    .build(),
            )
        };
        BusinessProvider {
            base: base.trim().trim_end_matches('/').to_string(),
            cfg,
            agent: agent(60),
            quick: agent(5),
        }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}/{}{path}",
            self.base, self.cfg.api_version, self.cfg.phone_number_id
        )
    }

    fn post_messages(&self, payload: &Value) -> Result<Value, SendError> {
        let resp = self
            .agent
            .post(&self.url("/messages"))
            .header(
                header::AUTHORIZATION.as_str(),
                &format!("Bearer {}", self.cfg.access_token),
            )
            .header(header::CONTENT_TYPE.as_str(), "application/json")
            .send(payload.to_string())
            .map_err(|e| SendError::Later(format!("Can't reach the WhatsApp Business API: {e}")))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .into_body()
            .read_to_vec()
            .map_err(|e| SendError::Later(e.to_string()))?;
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if (200..=299).contains(&status) {
            return Ok(v);
        }
        Err(classify_error(status, &v))
    }

    /// The registered number, as Meta reports it.
    fn number_info(&self) -> Result<Value, String> {
        let url = format!(
            "{}?fields=display_phone_number,verified_name,quality_rating,code_verification_status,name_status",
            self.url("")
        );
        let resp = self
            .quick
            .get(&url)
            .header(
                header::AUTHORIZATION.as_str(),
                &format!("Bearer {}", self.cfg.access_token),
            )
            .call()
            .map_err(|e| format!("Can't reach the WhatsApp Business API: {e}"))?;
        let status = resp.status().as_u16();
        let bytes = resp.into_body().read_to_vec().map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if (200..=299).contains(&status) {
            Ok(v)
        } else {
            Err(classify_error(status, &v).message().to_string())
        }
    }

    fn send_payload(&self, payload: Value, to_digits: &str) -> Result<Sent, SendError> {
        let v = self.post_messages(&payload)?;
        let id = v["messages"]
            .as_array()
            .and_then(|m| m.first())
            .and_then(|m| m["id"].as_str())
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            return Err(SendError::Later(
                "the WhatsApp Business API didn't say what it sent".into(),
            ));
        }
        let chat = v["contacts"]
            .as_array()
            .and_then(|c| c.first())
            .and_then(|c| c["wa_id"].as_str())
            .unwrap_or(to_digits)
            .to_string();
        Ok(Sent {
            message_id: id,
            chat,
        })
    }
}

impl WhatsAppProvider for BusinessProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Business
    }

    fn send(&self, msg: &Outgoing, _reference: &str, ctx: SendContext) -> Result<Sent, SendError> {
        let to = to_wa_id(&msg.to);
        if to.is_empty() {
            return Err(SendError::Never(format!(
                "\"{}\" isn't a phone number",
                msg.to
            )));
        }
        let payload = match &msg.options {
            Some(options) if ctx.in_window => interactive_payload(&to, msg, options)?,
            Some(options) => template_choice_payload(&to, msg, options, &self.cfg),
            None if ctx.in_window => json!({
                "messaging_product": "whatsapp",
                "recipient_type": "individual",
                "to": to,
                "type": "text",
                "text": { "body": msg.body, "preview_url": true },
            }),
            None => json!({
                "messaging_product": "whatsapp",
                "recipient_type": "individual",
                "to": to,
                "type": "template",
                "template": {
                    "name": self.cfg.template_notification,
                    "language": { "code": self.cfg.language },
                    "components": [{
                        "type": "body",
                        "parameters": [{ "type": "text", "text": sanitize_param(&msg.body) }],
                    }],
                },
            }),
        };
        self.send_payload(payload, &to)
    }

    fn status(&self) -> Result<Value, String> {
        let v = self.number_info()?;
        Ok(json!({ "display_phone_number": v["display_phone_number"], "verified_name": v["verified_name"],
                   "quality_rating": v["quality_rating"], "name_status": v["name_status"] }))
    }

    /// Only deliveries signed with the church's app secret, and only about
    /// its own number (one Meta app can serve several numbers), count.
    fn events(&self, headers: &HeaderMap, body: &[u8], _now_unix: i64) -> Result<Vec<Event>, Rejected> {
        if !verify_signature(&self.cfg.app_secret, headers, body) {
            return Err(Rejected::BadSignature);
        }
        let root: Value = serde_json::from_slice(body).map_err(|_| Rejected::Malformed("Not JSON".into()))?;
        let ours = |id: &str| id == self.cfg.phone_number_id;
        let mut out = Vec::new();
        for inbound in parse_events(&root) {
            match inbound {
                Inbound::InboundMessage { from, phone_number_id, .. } if ours(&phone_number_id) => {
                    out.push(Event::Inbound { from });
                }
                Inbound::Choice { payload, from, sender_name, phone_number_id } if ours(&phone_number_id) => {
                    // Taps carry the outbox row and option index we gave the button.
                    if let Some((row, index)) = parse_button_id(&payload) {
                        out.push(Event::Answer {
                            message_id: String::new(),
                            row: Some(row),
                            choice: Choice::Index(index),
                            from: Some(from),
                            sender_name,
                        });
                    }
                }
                Inbound::DeliveryFailed { message_id, error } if !message_id.is_empty() => {
                    out.push(Event::NotDelivered { message_id, error });
                }
                Inbound::InboundMessage { .. } | Inbound::Choice { .. } => {
                    tracing::warn!("ignored a Business webhook event for another number");
                }
                Inbound::DeliveryFailed { .. } => {}
            }
        }
        Ok(out)
    }

    fn confirm_subscription(&self, mode: &str, token: &str, challenge: &str) -> Option<String> {
        let ok = mode == "subscribe" && !self.cfg.verify_token.is_empty() && constant_time_eq(token, &self.cfg.verify_token);
        ok.then(|| challenge.to_string())
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Reply buttons are labelled with the option text (at most 20 characters on
/// WhatsApp) and identified by outbox row + option index, so a tap maps back
/// to the exact stored option even if its label had to be shortened.
pub fn button_id(outbox_id: i64, index: usize) -> String {
    format!("outbox:{outbox_id}:{index}")
}

/// Parses a button id/payload back into (outbox row, option index).
pub fn parse_button_id(s: &str) -> Option<(i64, usize)> {
    let mut parts = s.strip_prefix("outbox:")?.splitn(2, ':');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn interactive_payload(to: &str, msg: &Outgoing, options: &[String]) -> Result<Value, SendError> {
    if options.len() > 3 {
        return Err(SendError::Never(
            "WhatsApp allows at most 3 reply buttons".into(),
        ));
    }
    let buttons: Vec<Value> = options
        .iter()
        .enumerate()
        .map(|(i, o)| json!({ "type": "reply", "reply": { "id": button_id(msg.id, i), "title": truncate_chars(o, 20) } }))
        .collect();
    Ok(json!({
        "messaging_product": "whatsapp",
        "recipient_type": "individual",
        "to": to,
        "type": "interactive",
        "interactive": {
            "type": "button",
            "body": { "text": truncate_chars(&msg.body, 1024) },
            "action": { "buttons": buttons },
        },
    }))
}

fn template_choice_payload(
    to: &str,
    msg: &Outgoing,
    options: &[String],
    cfg: &BusinessConfig,
) -> Value {
    let mut components = vec![json!({
        "type": "body",
        "parameters": [{ "type": "text", "text": sanitize_param(&msg.body) }],
    })];
    for i in 0..options.len() {
        components.push(json!({
            "type": "button",
            "sub_type": "quick_reply",
            // Meta documents the button position as a string.
            "index": i.to_string(),
            "parameters": [{ "type": "payload", "payload": button_id(msg.id, i) }],
        }));
    }
    json!({
        "messaging_product": "whatsapp",
        "recipient_type": "individual",
        "to": to,
        "type": "template",
        "template": {
            "name": cfg.choice_template(&msg.purpose),
            "language": { "code": cfg.language },
            "components": components,
        },
    })
}

/// Meta wants recipients as international digits without "+".
pub fn to_wa_id(phone: &str) -> String {
    phone.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Template parameters may not contain newlines, tabs or long space runs.
/// Lines become one readable sentence-ish string.
pub fn sanitize_param(s: &str) -> String {
    let joined = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" — ");
    let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    let out = truncate_chars(&collapsed, 1000);
    if out.is_empty() {
        "RoomLog update".to_string()
    } else {
        out
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect()
}

/// Turns a Graph API error into retry-or-not, with a message an admin can act
/// on. Codes: https://developers.facebook.com/docs/whatsapp/cloud-api/support/error-codes
pub fn classify_error(status: u16, v: &Value) -> SendError {
    let code = v["error"]["code"].as_i64().unwrap_or(0);
    let message = v["error"]["message"].as_str().unwrap_or_default();
    let detail = if message.is_empty() {
        format!("the WhatsApp Business API answered {status}")
    } else if code != 0 {
        format!("WhatsApp Business API error {code}: {message}")
    } else {
        message.to_string()
    };
    let hint = match code {
        190 | 102 | 104 => " — check the access token under Settings → WhatsApp",
        132_000..=132_999 => {
            " — check the template name, language and approval in Meta's WhatsApp Manager"
        }
        131_030 => " — in a Meta test app, recipients must be added to the allowed list first",
        _ => "",
    };
    let text = format!("{detail}{hint}");
    match code {
        // Outside the 24-hour window: the caller retries with a template.
        131_047 => SendError::WindowClosed(text),
        // Auth, rate limits and template approval can all be fixed by an
        // admin while the message waits (retries run for a day).
        190 | 102 | 104 | 80007 | 130_429 | 131_056 => SendError::Later(text),
        132_000..=132_999 => SendError::Later(text),
        _ if status >= 500 || status == 429 => SendError::Later(text),
        _ => SendError::Never(text),
    }
}

/// Checks `X-Hub-Signature-256` on a Meta webhook call
/// (`sha256=` + hex HMAC-SHA256 of the raw body, keyed with the app secret).
pub fn verify_signature(app_secret: &str, headers: &HeaderMap, body: &[u8]) -> bool {
    if app_secret.is_empty() {
        return false;
    }
    let Some(sig) = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("sha256="))
        .and_then(from_hex)
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(app_secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// One thing RoomLog needs to know from a Meta webhook delivery.
#[derive(Debug, PartialEq)]
pub enum Inbound {
    /// Any inbound message from a person: their 24-hour window is open.
    InboundMessage {
        from: String,
        sender_name: String,
        phone_number_id: String,
    },
    /// A reply-button tap (interactive or template quick reply).
    Choice {
        payload: String,
        from: String,
        sender_name: String,
        phone_number_id: String,
    },
    /// A message we sent failed to be delivered.
    DeliveryFailed { message_id: String, error: String },
}

/// Flattens a webhook payload (`entry[].changes[].value…`) into RoomLog
/// terms. Unknown shapes are ignored, never an error: Meta retries any
/// non-200 answer, and a shape we don't use must not loop for ever.
pub fn parse_events(root: &Value) -> Vec<Inbound> {
    let mut out = Vec::new();
    let Some(entries) = root["entry"].as_array() else {
        return out;
    };
    for entry in entries {
        let Some(changes) = entry["changes"].as_array() else {
            continue;
        };
        for change in changes {
            let value = &change["value"];
            let phone_number_id = value["metadata"]["phone_number_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let name_of = |wa_id: &str| -> String {
                value["contacts"]
                    .as_array()
                    .and_then(|cs| cs.iter().find(|c| c["wa_id"].as_str() == Some(wa_id)))
                    .and_then(|c| c["profile"]["name"].as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            if let Some(messages) = value["messages"].as_array() {
                for m in messages {
                    let from = m["from"].as_str().unwrap_or_default().to_string();
                    if from.is_empty() {
                        continue;
                    }
                    let sender_name = name_of(&from);
                    out.push(Inbound::InboundMessage {
                        from: from.clone(),
                        sender_name: sender_name.clone(),
                        phone_number_id: phone_number_id.clone(),
                    });
                    let payload = match m["type"].as_str() {
                        Some("interactive") => m["interactive"]["button_reply"]["id"]
                            .as_str()
                            .map(str::to_string),
                        Some("button") => m["button"]["payload"].as_str().map(str::to_string),
                        _ => None,
                    };
                    if let Some(payload) = payload {
                        out.push(Inbound::Choice {
                            payload,
                            from,
                            sender_name,
                            phone_number_id: phone_number_id.clone(),
                        });
                    }
                }
            }
            if let Some(statuses) = value["statuses"].as_array() {
                for s in statuses {
                    if s["status"].as_str() == Some("failed") {
                        let err = s["errors"].as_array().and_then(|e| e.first());
                        let title = err
                            .and_then(|e| e["title"].as_str())
                            .unwrap_or("delivery failed");
                        let code = err.and_then(|e| e["code"].as_i64()).unwrap_or_default();
                        out.push(Inbound::DeliveryFailed {
                            message_id: s["id"].as_str().unwrap_or_default().to_string(),
                            error: if code != 0 {
                                format!("WhatsApp error {code}: {title}")
                            } else {
                                title.to_string()
                            },
                        });
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_ids_round_trip() {
        assert_eq!(parse_button_id(&button_id(42, 1)), Some((42, 1)));
        assert_eq!(parse_button_id("outbox:42"), None);
        assert_eq!(parse_button_id("Approve"), None);
    }

    #[test]
    fn choice_templates_and_buttons_follow_the_purpose() {
        let cfg = BusinessConfig {
            phone_number_id: "1".into(),
            access_token: "t".into(),
            app_secret: "s".into(),
            verify_token: "v".into(),
            api_version: "v21.0".into(),
            language: "en_GB".into(),
            template_notification: "n".into(),
            template_approval: "a".into(),
            template_ask: "ask_t".into(),
        };
        let msg = Outgoing {
            id: 5,
            to: "+447700900123".into(),
            body: "Could you manage with less?".into(),
            options: Some(vec!["Yes, that's fine".into(), "No, sorry".into()]),
            purpose: "ask".into(),
        };
        let payload = template_choice_payload("447700900123", &msg, msg.options.as_ref().unwrap(), &cfg);
        assert_eq!(payload["template"]["name"], "ask_t");
        assert_eq!(payload["template"]["components"][1]["parameters"][0]["payload"], "outbox:5:0");
        assert_eq!(payload["template"]["components"][1]["index"], "0");
        assert_eq!(payload["template"]["components"][2]["index"], "1");
        assert_eq!(payload["template"]["components"][2]["parameters"][0]["payload"], "outbox:5:1");
        let booking = Outgoing { purpose: "booking".into(), ..msg.clone() };
        let payload = template_choice_payload("447700900123", &booking, booking.options.as_ref().unwrap(), &cfg);
        assert_eq!(payload["template"]["name"], "a");
        // In-window, the same choice is reply buttons capped at 20 characters.
        let payload = interactive_payload("447700900123", &msg, msg.options.as_ref().unwrap()).unwrap();
        assert_eq!(payload["interactive"]["action"]["buttons"][1]["reply"]["id"], "outbox:5:1");
        assert_eq!(payload["interactive"]["action"]["buttons"][1]["reply"]["title"], "No, sorry");
    }

    #[test]
    fn template_parameters_are_flattened() {
        assert_eq!(
            sanitize_param("Line one\n\nLine  two\tend"),
            "Line one — Line two end"
        );
        assert_eq!(sanitize_param("  \n "), "RoomLog update");
    }

    #[test]
    fn errors_are_classified() {
        let window = json!({"error": {"code": 131047, "message": "Re-engagement message"}});
        assert!(matches!(
            classify_error(400, &window),
            SendError::WindowClosed(_)
        ));
        let auth = json!({"error": {"code": 190, "message": "bad token"}});
        assert!(matches!(classify_error(401, &auth), SendError::Later(_)));
        let template = json!({"error": {"code": 132001, "message": "template does not exist"}});
        assert!(matches!(
            classify_error(400, &template),
            SendError::Later(_)
        ));
        let bad_number = json!({"error": {"code": 131026, "message": "undeliverable"}});
        assert!(matches!(
            classify_error(400, &bad_number),
            SendError::Never(_)
        ));
        assert!(matches!(
            classify_error(500, &json!({})),
            SendError::Later(_)
        ));
    }

    #[test]
    fn webhook_events_are_parsed() {
        let body = json!({
            "object": "whatsapp_business_account",
            "entry": [{"changes": [{"field": "messages", "value": {
                "metadata": {"phone_number_id": "12345"},
                "contacts": [{"wa_id": "447700900111", "profile": {"name": "Olive"}}],
                "messages": [{
                    "from": "447700900111", "id": "wamid.1", "type": "interactive",
                    "interactive": {"type": "button_reply", "button_reply": {"id": "outbox:7:0", "title": "Approve"}}
                }],
                "statuses": [{"id": "wamid.0", "status": "failed", "errors": [{"code": 131026, "title": "Undeliverable"}]}]
            }}]}]
        });
        assert_eq!(
            parse_events(&body),
            vec![
                Inbound::InboundMessage {
                    from: "447700900111".into(),
                    sender_name: "Olive".into(),
                    phone_number_id: "12345".into()
                },
                Inbound::Choice {
                    payload: "outbox:7:0".into(),
                    from: "447700900111".into(),
                    sender_name: "Olive".into(),
                    phone_number_id: "12345".into()
                },
                Inbound::DeliveryFailed {
                    message_id: "wamid.0".into(),
                    error: "WhatsApp error 131026: Undeliverable".into()
                },
            ]
        );
        let template = json!({"entry": [{"changes": [{"value": {
            "metadata": {"phone_number_id": "1"},
            "messages": [{"from": "44", "type": "button", "button": {"payload": "outbox:9:1", "text": "Decline"}}]
        }}]}]});
        assert!(
            matches!(parse_events(&template)[1], Inbound::Choice { ref payload, .. } if payload == "outbox:9:1")
        );
    }

    #[test]
    fn webhooks_only_count_for_the_churchs_own_number() {
        let cfg = BusinessConfig {
            phone_number_id: "12345".into(),
            access_token: String::new(),
            app_secret: "app-secret".into(),
            verify_token: "verify-me".into(),
            api_version: "v21.0".into(),
            language: "en_GB".into(),
            template_notification: "n".into(),
            template_approval: "a".into(),
            template_ask: "ask_t".into(),
        };
        let p = BusinessProvider::new("http://127.0.0.1:1", cfg);
        let delivery = |phone_number_id: &str| {
            json!({"entry": [{"changes": [{"value": {
                "metadata": {"phone_number_id": phone_number_id},
                "messages": [{"from": "447700900111", "type": "button", "button": {"payload": "outbox:9:1"}}]
            }}]}]})
            .to_string()
        };
        let signed = |body: &str| {
            let mut mac = Hmac::<Sha256>::new_from_slice(b"app-secret").unwrap();
            mac.update(body.as_bytes());
            let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let mut headers = HeaderMap::new();
            headers.insert("x-hub-signature-256", format!("sha256={sig}").parse().unwrap());
            headers
        };
        let ours = delivery("12345");
        assert_eq!(
            p.events(&signed(&ours), ours.as_bytes(), 0).unwrap(),
            vec![
                Event::Inbound { from: "447700900111".into() },
                Event::Answer {
                    message_id: String::new(),
                    row: Some(9),
                    choice: Choice::Index(1),
                    from: Some("447700900111".into()),
                    sender_name: String::new()
                },
            ]
        );
        let theirs = delivery("99999");
        assert_eq!(p.events(&signed(&theirs), theirs.as_bytes(), 0).unwrap(), vec![]);
        assert_eq!(p.events(&HeaderMap::new(), ours.as_bytes(), 0), Err(Rejected::BadSignature));
        assert_eq!(p.confirm_subscription("subscribe", "verify-me", "42"), Some("42".into()));
        assert_eq!(p.confirm_subscription("subscribe", "wrong", "42"), None);
        assert_eq!(p.confirm_subscription("unsubscribe", "verify-me", "42"), None);
    }

    #[test]
    fn signatures_are_checked() {
        let body = br#"{"object":"whatsapp_business_account"}"#;
        let sign = |secret: &str| {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(body);
            let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-hub-signature-256",
                format!("sha256={sig}").parse().unwrap(),
            );
            headers
        };
        assert!(verify_signature("app-secret", &sign("app-secret"), body));
        assert!(!verify_signature("app-secret", &sign("other-secret"), body));
        assert!(!verify_signature("", &sign(""), body));
        assert!(!verify_signature("app-secret", &HeaderMap::new(), body));
    }
}
