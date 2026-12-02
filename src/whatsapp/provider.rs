//! How RoomLog reaches WhatsApp. Today that's [`Helper`]: the unofficial helper in
//! `whatsapp-helper/`, which links a number the way WhatsApp Web does. It's free, but breaks
//! WhatsApp's terms, and the number can be banned.
//!
//! Everything else (who gets what, the outbox, what a vote does) is in the parent module and
//! doesn't depend on the provider: a provider only sends messages and turns what WhatsApp
//! tells it into [`Event`]s.

use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::Value;

pub use super::helper::Helper;

/// Which way messages go.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Helper,
}

impl Kind {
    pub fn describe(self) -> &'static str {
        match self {
            Kind::Helper => "the WhatsApp helper (unofficial)",
        }
    }
}

/// One message to send.
pub struct Outgoing<'a> {
    /// International form, e.g. "+447700900123".
    pub to: &'a str,
    pub body: &'a str,
    /// Makes it a question to answer with one of these (a poll).
    pub options: Option<&'a [String]>,
    /// Our own reference ("outbox:<id>"), handed back with any answer.
    pub reference: &'a str,
}

/// What was sent: WhatsApp's message id, and the chat it went to.
#[derive(Debug, PartialEq)]
pub struct Sent {
    pub message_id: String,
    pub chat: String,
}

/// Why a message didn't go.
#[derive(Debug, PartialEq)]
pub enum SendError {
    /// Worth trying again (the helper is down, or not connected right now).
    Later(String),
    /// Will never work (e.g. the number isn't on WhatsApp).
    Never(String),
}

impl SendError {
    pub fn message(self) -> String {
        match self {
            SendError::Later(m) | SendError::Never(m) => m,
        }
    }
}

/// Someone answered one of our questions.
#[derive(Debug, PartialEq, Default)]
pub struct Vote {
    /// WhatsApp's id of the question message.
    pub message_id: String,
    /// Our reference, if WhatsApp handed it back ("outbox:<id>").
    pub reference: String,
    /// The option chosen; `None` if they took their vote back.
    pub choice: Option<String>,
    /// Digits only, or empty if WhatsApp hid the number.
    pub sender_phone: String,
    /// The name they chose in WhatsApp: not proof of who they are.
    pub sender_name: String,
    pub in_group: bool,
}

/// What WhatsApp told RoomLog.
#[derive(Debug, PartialEq)]
pub enum Event {
    Vote(Vote),
    /// The link to WhatsApp works (again).
    Connected,
    /// The number was unlinked or banned.
    LoggedOut,
    /// WhatsApp blocked the number for a while.
    TemporaryBan { seconds: i64 },
    /// Nothing for RoomLog to act on (text replies, reactions).
    Other,
}

/// Why an incoming webhook call was refused.
#[derive(Debug, PartialEq)]
pub enum Rejected {
    /// Missing or wrong signature: not from our helper.
    Unsigned,
    /// Signed, but not something we understand. Retrying won't help.
    Malformed(String),
}

/// A way of reaching WhatsApp. Calls block, so run them off the async runtime.
pub trait Provider: Send + Sync {
    fn kind(&self) -> Kind;

    fn send(&self, m: &Outgoing) -> Result<Sent, SendError>;

    /// The connection's state for Settings → WhatsApp: always `linked`, `connected`,
    /// `logged_in` and `phone`, plus whatever else the provider knows.
    fn status(&self) -> Result<Value, String>;

    /// Checks an incoming webhook call came from WhatsApp (or the helper) and reads it.
    fn events(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> Result<Vec<Event>, Rejected>;

    /// Linking a number by scanning a code, if this provider works that way.
    fn linked_device(&self) -> Option<&dyn LinkedDevice> {
        None
    }
}

/// A number linked like WhatsApp Web: by scanning a code on the phone, and unlinked again.
pub trait LinkedDevice {
    /// The current code to scan, as a PNG.
    fn qr_png(&self) -> Result<Vec<u8>, String>;
    fn unlink(&self) -> Result<(), String>;
}

/// An HTTP client that answers errors as responses and gives up after `secs`. `direct`: never
/// use a proxy from the environment (for the helper next to RoomLog, which a proxy couldn't
/// reach; Docker often sets one).
pub(super) fn agent(secs: u64, direct: bool) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(secs))).http_status_as_error(false);
    if direct {
        config = config.proxy(None);
    }
    ureq::Agent::new_with_config(config.build())
}

/// Reads a setting from the environment, trimmed; `None` if unset or blank.
fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The provider the environment sets up, if any.
pub fn from_env() -> Result<Option<Arc<dyn Provider>>, String> {
    from_vars(var)
}

/// [`from_env`], reading settings with `var` (so tests needn't touch the environment).
pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Arc<dyn Provider>>, String> {
    let Some(url) = var("WHATSAPP_HELPER_URL") else { return Ok(None) };
    let token = var("WHATSAPP_HELPER_TOKEN").ok_or("Set WHATSAPP_HELPER_TOKEN to the helper's WA_TOKEN")?;
    let webhook_secret = var("WHATSAPP_WEBHOOK_SECRET").ok_or("Set WHATSAPP_WEBHOOK_SECRET to the helper's WA_WEBHOOK_SECRET")?;
    if webhook_secret.len() < 16 {
        return Err("WHATSAPP_WEBHOOK_SECRET must be at least 16 characters".into());
    }
    Ok(Some(Arc::new(Helper::new(&url, &token, &webhook_secret))))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn pick(vars: &[(&str, &str)]) -> Result<Option<Kind>, String> {
        let vars: HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        from_vars(|k| vars.get(k).cloned()).map(|p| p.map(|p| p.kind()))
    }

    const HELPER: [(&str, &str); 3] = [
        ("WHATSAPP_HELPER_URL", "http://whatsapp:8090"),
        ("WHATSAPP_HELPER_TOKEN", "token"),
        ("WHATSAPP_WEBHOOK_SECRET", "a-long-enough-secret"),
    ];

    #[test]
    fn the_helper_is_used_when_set_up() {
        assert_eq!(pick(&[]), Ok(None));
        assert_eq!(pick(&HELPER), Ok(Some(Kind::Helper)));
        assert!(pick(&HELPER[..2]).unwrap_err().contains("WHATSAPP_WEBHOOK_SECRET"));
        let mut weak = HELPER.to_vec();
        weak[2] = ("WHATSAPP_WEBHOOK_SECRET", "short");
        assert!(pick(&weak).unwrap_err().contains("at least 16"));
    }
}
