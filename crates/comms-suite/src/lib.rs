//! Future-proof stub for integrated team communications:
//! `matrix-sdk` channels, `livekit` voice/screen-share huddles,
//! and actionable work email triage (`async-imap`, `lettre`, REST).
//!
//! Guardrail: All communication modules remain completely dormant unless
//! explicitly invoked by the user, consuming zero background cycles during
//! active editing.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelId(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HuddleSession {
    pub room_name: String,
    pub participants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailTriageItem {
    pub message_id: String,
    pub sender: String,
    pub subject: String,
    pub action_required: bool,
}

/// Unified communications transport hook for future patches (v0.6–v0.7).
pub trait CommsTransport {
    fn is_dormant(&self) -> bool {
        true
    }
    fn send_channel_message(&self, channel: &ChannelId, body: &str) -> Result<(), String>;
}
