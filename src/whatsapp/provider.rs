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
//! retries, vote handling and the Settings message list are shared.

use serde::{Deserialize, Serialize};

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

/// A way of sending WhatsApp messages for one church. Implementations are
/// built per sending pass from that church's settings (plus, for the
/// unofficial provider, the operator's helper), so they hold no state that
/// outlives a pass.
pub trait WhatsAppProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// Sends one outbox message. `reference` is RoomLog's own handle for it
    /// ("outbox:<id>"), echoed back with answers where the provider allows.
    fn send(&self, msg: &Outgoing, reference: &str, ctx: SendContext) -> Result<Sent, SendError>;
}

/// Builds the provider for one church, if its choice is usable on this
/// server. This is the single place that maps a church's stored choice to a
/// concrete provider: the sender, the Settings page and the webhooks all go
/// through the same resolution in `super`.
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
