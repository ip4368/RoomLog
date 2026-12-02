//! How RoomLog reaches WhatsApp. The server's operator chooses one of two ways:
//!
//! * [`Helper`]: the unofficial helper in `whatsapp-helper/`, which links a number the way
//!   WhatsApp Web does. It's free, but breaks WhatsApp's terms, and the number can be banned.
//! * [`CloudApi`]: Meta's official WhatsApp Business Platform (Cloud API), under the church's
//!   own Meta business account. Meta charges per template message and only allows messages
//!   that start a conversation as pre-approved templates, but nothing is at risk.
//!
//! Everything else (who gets what, the outbox, what a vote does) is in the parent module and
//! the same for both: a provider only sends messages and turns what WhatsApp tells it into
//! [`Event`]s.

use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::Value;

pub use super::cloud::CloudApi;
pub use super::helper::Helper;

/// Which way messages go.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Helper,
    Cloud,
}

impl Kind {
    pub fn describe(self) -> &'static str {
        match self {
            Kind::Helper => "the WhatsApp helper (unofficial)",
            Kind::Cloud => "the WhatsApp Business Platform (Cloud API)",
        }
    }
}

/// One message to send.
pub struct Outgoing<'a> {
    /// International form, e.g. "+447700900123".
    pub to: &'a str,
    pub body: &'a str,
    /// Makes it a question to answer with one of these (a poll, or buttons).
    pub options: Option<&'a [String]>,
    /// Our own reference ("outbox:<id>"), handed back with any answer.
    pub reference: &'a str,
    /// They answered one of our questions within the last day, so WhatsApp's customer service
    /// window is open and the Cloud API can send them free-form messages.
    pub recently_heard_from: bool,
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
    /// Worth trying again (WhatsApp or the helper is down, rate limits, a fixable setting).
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
    /// `sender_phone` comes from WhatsApp itself and can be trusted to be who answered, so
    /// it must be the number the question went to.
    pub sender_checked: bool,
}

/// What WhatsApp told RoomLog, whichever way it came.
#[derive(Debug, PartialEq)]
pub enum Event {
    Vote(Vote),
    /// The link to WhatsApp works (again).
    Connected,
    /// The number was unlinked or banned (helper only).
    LoggedOut,
    /// WhatsApp blocked the number for a while (helper only).
    TemporaryBan { seconds: i64 },
    /// WhatsApp accepted a message but then couldn't deliver it (Cloud API only).
    NotDelivered { message_id: String, error: String },
    /// Nothing for RoomLog to act on (text replies, reactions, delivery receipts).
    Other,
}

/// Why an incoming webhook call was refused.
#[derive(Debug, PartialEq)]
pub enum Rejected {
    /// Missing or wrong signature: not from our helper or Meta.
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

    /// Answers the check a webhook subscription starts with (`GET` with `hub.mode`,
    /// `hub.verify_token` and `hub.challenge`): the challenge to echo, if the token is ours.
    fn confirm_subscription(&self, _mode: &str, _token: &str, _challenge: &str) -> Option<String> {
        None
    }

    /// Linking a number by scanning a code, if this provider works that way.
    fn linked_device(&self) -> Option<&dyn LinkedDevice> {
        None
    }

    /// For Settings → WhatsApp: anything an admin should know about this provider.
    fn details(&self) -> Value {
        Value::Null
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

/// The provider the environment asks for, if any. `WHATSAPP_PROVIDER` (`helper`, `cloud`
/// or `off`) chooses; without it, whichever is set up is used.
pub fn from_env() -> Result<Option<Arc<dyn Provider>>, String> {
    from_vars(var)
}

/// [`from_env`], reading settings with `var` (so tests needn't touch the environment).
pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Arc<dyn Provider>>, String> {
    let helper_set = var("WHATSAPP_HELPER_URL").is_some();
    let cloud_set = var("WHATSAPP_CLOUD_PHONE_NUMBER_ID").is_some();
    let kind = match var("WHATSAPP_PROVIDER").map(|v| v.to_ascii_lowercase()).as_deref() {
        Some("helper") => Kind::Helper,
        Some("cloud") => Kind::Cloud,
        Some("off" | "none") => return Ok(None),
        Some(other) => return Err(format!("WHATSAPP_PROVIDER is \"{other}\": use helper, cloud or off")),
        None => match (helper_set, cloud_set) {
            (false, false) => return Ok(None),
            (true, false) => Kind::Helper,
            (false, true) => Kind::Cloud,
            (true, true) => {
                return Err("Both WHATSAPP_HELPER_URL and WHATSAPP_CLOUD_PHONE_NUMBER_ID are set: \
                            set WHATSAPP_PROVIDER to helper or cloud"
                    .into());
            }
        },
    };
    let required = |k: &str, hint: &str| var(k).ok_or_else(|| format!("Set {k} ({hint})"));
    let secret = |k: &str, hint: &str| {
        let v = required(k, hint)?;
        if v.len() < 16 { Err(format!("{k} must be at least 16 characters")) } else { Ok(v) }
    };
    Ok(Some(match kind {
        Kind::Helper => {
            let url = required("WHATSAPP_HELPER_URL", "where the WhatsApp helper is, e.g. http://whatsapp:8090")?;
            let token = required("WHATSAPP_HELPER_TOKEN", "the helper's WA_TOKEN")?;
            let webhook_secret = secret("WHATSAPP_WEBHOOK_SECRET", "the helper's WA_WEBHOOK_SECRET")?;
            Arc::new(Helper::new(&url, &token, &webhook_secret))
        }
        Kind::Cloud => {
            let mut c = super::cloud::Config {
                phone_number_id: required("WHATSAPP_CLOUD_PHONE_NUMBER_ID", "the number's id, from WhatsApp Manager → API setup")?,
                access_token: required("WHATSAPP_CLOUD_ACCESS_TOKEN", "a system user's access token with whatsapp_business_messaging")?,
                app_secret: secret("WHATSAPP_CLOUD_APP_SECRET", "the Meta app's secret, from App settings → Basic")?,
                verify_token: secret("WHATSAPP_CLOUD_VERIFY_TOKEN", "a random value you also enter as the webhook's verify token")?,
                ..super::cloud::Config::default()
            };
            if let Some(v) = var("WHATSAPP_CLOUD_TEMPLATE_MESSAGE") {
                c.message_template = v;
            }
            if let Some(v) = var("WHATSAPP_CLOUD_TEMPLATE_QUESTION") {
                c.question_template = v;
            }
            if let Some(v) = var("WHATSAPP_CLOUD_TEMPLATE_LANGUAGE") {
                c.template_language = v;
            }
            if let Some(v) = var("WHATSAPP_CLOUD_API_VERSION") {
                c.api_version = v;
            }
            if let Some(v) = var("WHATSAPP_CLOUD_API_URL") {
                c.api_url = v;
            }
            Arc::new(CloudApi::new(c)?)
        }
    }))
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
    const CLOUD: [(&str, &str); 4] = [
        ("WHATSAPP_CLOUD_PHONE_NUMBER_ID", "106540352242922"),
        ("WHATSAPP_CLOUD_ACCESS_TOKEN", "EAAG-token"),
        ("WHATSAPP_CLOUD_APP_SECRET", "0123456789abcdef0123456789abcdef"),
        ("WHATSAPP_CLOUD_VERIFY_TOKEN", "a-long-verify-token"),
    ];

    #[test]
    fn the_provider_is_whichever_is_set_up_or_chosen() {
        assert_eq!(pick(&[]), Ok(None));
        assert_eq!(pick(&HELPER), Ok(Some(Kind::Helper)));
        assert_eq!(pick(&CLOUD), Ok(Some(Kind::Cloud)));

        let both: Vec<_> = HELPER.iter().chain(CLOUD.iter()).copied().collect();
        assert!(pick(&both).unwrap_err().contains("WHATSAPP_PROVIDER"));
        let mut chosen = both.clone();
        chosen.push(("WHATSAPP_PROVIDER", "Cloud"));
        assert_eq!(pick(&chosen), Ok(Some(Kind::Cloud)));
        let off: Vec<_> = both.iter().copied().chain([("WHATSAPP_PROVIDER", "off")]).collect();
        assert_eq!(pick(&off), Ok(None));
        assert!(pick(&[("WHATSAPP_PROVIDER", "sms")]).is_err());
    }

    #[test]
    fn missing_or_weak_settings_are_refused() {
        assert!(pick(&[("WHATSAPP_PROVIDER", "cloud")]).unwrap_err().contains("WHATSAPP_CLOUD_PHONE_NUMBER_ID"));
        assert!(pick(&HELPER[..2]).unwrap_err().contains("WHATSAPP_WEBHOOK_SECRET"));
        let mut weak = CLOUD.to_vec();
        weak[3] = ("WHATSAPP_CLOUD_VERIFY_TOKEN", "short");
        assert!(pick(&weak).unwrap_err().contains("at least 16"));
        let mut lang = CLOUD.to_vec();
        lang.push(("WHATSAPP_CLOUD_TEMPLATE_LANGUAGE", "en US"));
        assert!(pick(&lang).is_err(), "a language code with a space");
    }
}
