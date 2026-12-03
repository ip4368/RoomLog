//! The adapter between RoomLog and a way of sending WhatsApp messages.
//!
//! RoomLog itself only knows about [`Outgoing`] messages in its outbox and
//! answers coming back. Each provider translates those to one WhatsApp
//! reality:
//!
//! * [`Unofficial`](ProviderKind::Unofficial): the local helper
//!   (`whatsapp-helper/`), which links a number the way WhatsApp Web does.
//!   Free, can send native polls at any time, but against WhatsApp's terms
//!   and the number can be banned. One server process has at most one such
//!   number, so a server operator configures it (environment) and it is only
//!   offered when hosting a single church.
//! * [`Business`](ProviderKind::Business): Meta's official WhatsApp Business
//!   Platform (Cloud API). Each church brings its own Meta app credentials,
//!   so it works self-hosted, hosted for many churches, and in a cluster.
//!   There are no polls, and free-form messages are only allowed within 24
//!   hours of the recipient's last message; outside that window only
//!   pre-approved template messages may be sent, and Meta charges for them.
//!   The provider maps polls to reply buttons (in-window) or template
//!   quick-reply buttons (out of window) so approvals work the same.
//!
//! Nothing outside this module tree should know which is in use: queueing,
//! retries, vote handling, webhooks and the Settings page all go through
//! [`WhatsAppProvider`]. What only one provider can do is an optional
//! capability on the trait (e.g. [`LinkedDevice`]), not a branch on the kind.

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Which WhatsApp connection a church uses. Stored per church in the
/// `whatsapp_provider` setting; empty means "not chosen yet" (see
/// `super::effective_provider` for the backward-compatible default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Unofficial,
    Business,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Unofficial => "unofficial",
            ProviderKind::Business => "business",
        }
    }

    pub fn parse(s: &str) -> Option<ProviderKind> {
        match s {
            "unofficial" => Some(ProviderKind::Unofficial),
            "business" => Some(ProviderKind::Business),
            _ => None,
        }
    }

    pub const ALL: [ProviderKind; 2] = [ProviderKind::Unofficial, ProviderKind::Business];
}

/// One message waiting in the outbox, as a provider needs to see it.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub id: i64,
    /// International form, e.g. "+447700900123".
    pub to: String,
    pub body: String,
    /// Some: a choice to offer (a poll on unofficial, reply buttons on
    /// Business). At most 3 options can be shown as Business reply buttons;
    /// RoomLog only ever sends 2.
    pub options: Option<Vec<String>>,
    /// What the choice decides: "booking", "loan" or "ask" ("" for plain
    /// notifications). The Business provider picks a template from this.
    pub purpose: String,
}

/// A message was accepted for sending.
#[derive(Debug)]
pub struct Sent {
    /// The provider's message id (WhatsApp message id / `wamid.…`).
    pub message_id: String,
    /// The chat/recipient it went to, in the provider's own form.
    pub chat: String,
}

/// Why a message didn't go.
#[derive(Debug, PartialEq)]
pub enum SendError {
    /// Worth trying again (down, rate limited, credentials to fix, …).
    Later(String),
    /// Will never work as-is (e.g. the number isn't on WhatsApp).
    Never(String),
    /// Business only: Meta says the 24-hour window is closed although we
    /// thought it open. The caller forgets the window and retries, which
    /// will choose a template message instead.
    WindowClosed(String),
}

impl SendError {
    pub fn message(&self) -> &str {
        match self {
            SendError::Later(m) | SendError::Never(m) | SendError::WindowClosed(m) => m,
        }
    }
}

/// Context the shared sender works out from the church's database, so
/// providers stay free of SQL.
#[derive(Debug, Clone, Copy)]
pub struct SendContext {
    /// Business: the recipient messaged us within the last 24 hours, so
    /// free-form text and reply buttons are allowed. Ignored by unofficial.
    pub in_window: bool,
}

/// What a provider heard back from WhatsApp, in RoomLog's terms.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A person wrote to us. On the Business Platform this opens their
    /// 24-hour window for free-form messages.
    Inbound { from: String },
    /// An answer to a choice RoomLog offered (a poll vote or a button tap).
    Answer {
        /// The provider's id for the message that offered the choice ("" if
        /// it doesn't say).
        message_id: String,
        /// The outbox row, when the provider hands RoomLog's reference back.
        row: Option<i64>,
        choice: Choice,
        /// Who answered, when the provider reliably says so. Then only the
        /// number the choice was sent to may answer it.
        from: Option<String>,
        sender_name: String,
    },
    /// A message the provider accepted was not delivered after all.
    NotDelivered { message_id: String, error: String },
    /// The connection works again: clear any problem shown in Settings.
    Connected,
    /// Something an admin should know about, shown in Settings → WhatsApp.
    Problem(String),
}

/// Which option an answer picked.
#[derive(Debug, PartialEq)]
pub enum Choice {
    /// The option's text, as offered.
    Label(String),
    /// Its position among the options offered.
    Index(usize),
}

/// Why a webhook delivery was refused.
#[derive(Debug, PartialEq)]
pub enum Rejected {
    /// Not signed by whoever this provider trusts.
    BadSignature,
    /// Signed, but unreadable.
    Malformed(String),
}

/// A way of sending WhatsApp messages for one church, and of reading what
/// comes back. Implementations are built per use from the church's settings
/// (plus, for the unofficial provider, the operator's helper), so they hold
/// no state that outlives a pass. Calls block: run them off the async runtime.
pub trait WhatsAppProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// Sends one outbox message. `reference` is RoomLog's own handle for it
    /// ("outbox:<id>"), echoed back with answers where the provider allows.
    fn send(&self, msg: &Outgoing, reference: &str, ctx: SendContext) -> Result<Sent, SendError>;

    /// The connection's state for Settings → WhatsApp, as a JSON object.
    fn status(&self) -> Result<Value, String>;

    /// Checks a webhook delivery really came from this provider and reads it.
    fn events(&self, headers: &HeaderMap, body: &[u8], now_unix: i64) -> Result<Vec<Event>, Rejected>;

    /// Answers the check a webhook subscription starts with (`hub.mode`,
    /// `hub.verify_token`, `hub.challenge`): the challenge to echo back, if
    /// the token is this church's.
    fn confirm_subscription(&self, _mode: &str, _token: &str, _challenge: &str) -> Option<String> {
        None
    }

    /// Linking a number by scanning a code, if this provider works that way.
    fn linked_device(&self) -> Option<&dyn LinkedDevice> {
        None
    }
}

/// A number linked the way WhatsApp Web is: by scanning a code with the
/// phone, and unlinked again from RoomLog.
pub trait LinkedDevice {
    /// The current code to scan, as a PNG.
    fn qr_png(&self) -> Result<Vec<u8>, String>;
    fn unlink(&self) -> Result<(), String>;
}

/// What a church's provider needs from the server. Resolving a church's
/// stored choice to a concrete provider happens in one place
/// (`super::build`), used by the sender, the Settings page and the webhooks.
pub struct Providers {
    /// The operator's unofficial helper, when this server has one.
    pub unofficial: Option<std::sync::Arc<super::unofficial::Helper>>,
    /// Meta Graph API base, e.g. "https://graph.facebook.com". Operator-set
    /// (`WHATSAPP_BUSINESS_API_BASE`), never church-set: in hosted mode a
    /// church admin must not be able to point the server at arbitrary
    /// addresses.
    pub business_base: String,
}

impl Providers {
    pub fn new(
        unofficial: Option<std::sync::Arc<super::unofficial::Helper>>,
        business_base: String,
    ) -> Providers {
        Providers {
            unofficial,
            business_base,
        }
    }

    /// The default Business API base, overridable by the operator (tests, or
    /// a proxy) with `WHATSAPP_BUSINESS_API_BASE`.
    pub fn business_base_from_env() -> String {
        std::env::var("WHATSAPP_BUSINESS_API_BASE")
            .ok()
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| super::business::DEFAULT_API_BASE.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_kinds_round_trip() {
        for k in [ProviderKind::Unofficial, ProviderKind::Business] {
            assert_eq!(ProviderKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(ProviderKind::parse(""), None);
        assert_eq!(ProviderKind::parse("carrier-pigeon"), None);
    }
}
