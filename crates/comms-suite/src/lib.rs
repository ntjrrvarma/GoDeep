//! Integrated Team Communications Suite for GoDeep (`v0.6`–`v0.7`).
//!
//! Guardrail: All communication modules remain completely **dormant** unless
//! explicitly invoked by the user, consuming zero background cycles and zero
//! sockets during active coding.

pub mod chat;
pub mod inbox;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use chat::{matrix_send_url, ChannelMessage, CommsConfig, HuddleSession, MatrixRestClient};
pub use inbox::{
    format_inbox_item_for_agent, triage_priority, InboxCategory, InboxPriority, WorkInboxItem,
    WorkInboxStore,
};

/// Errors emitted by the communications suite.
#[derive(Debug, Error)]
pub enum CommsError {
    #[error("comms suite is dormant; activate Team panel first")]
    Dormant,
    #[error("comms transport error: {0}")]
    Transport(String),
    #[error("comms config error: {0}")]
    Config(String),
}

/// Unique channel identifier (Matrix room ID or local channel name).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChannelId(pub String);

/// Actionable work email / notification item (expanded in v0.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailTriageItem {
    pub message_id: String,
    pub sender: String,
    pub subject: String,
    pub action_required: bool,
}

/// Lifecycle state of the dormant-until-invoked communications runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommsLifecycle {
    Dormant,
    Active,
}

/// Unified communications transport trait.
pub trait CommsTransport {
    fn is_dormant(&self) -> bool {
        true
    }
    fn send_channel_message(&self, channel: &ChannelId, body: &str) -> Result<(), String>;
}

/// Dormant-by-default runtime holding team channels, messages, and active huddles.
///
/// Consumes zero background tasks or network sockets until `activate()` is called.
#[derive(Debug, Default)]
pub struct DormantCommsRuntime {
    state: Option<ActiveCommsState>,
}

#[derive(Debug, Default)]
struct ActiveCommsState {
    config: CommsConfig,
    channels: Vec<ChannelId>,
    messages: Vec<ChannelMessage>,
    active_huddle: Option<HuddleSession>,
}

impl DormantCommsRuntime {
    /// Construct a completely dormant runtime (zero allocations, zero I/O).
    pub const fn dormant() -> Self {
        Self { state: None }
    }

    pub fn lifecycle(&self) -> CommsLifecycle {
        if self.state.is_some() {
            CommsLifecycle::Active
        } else {
            CommsLifecycle::Dormant
        }
    }

    pub fn is_dormant(&self) -> bool {
        self.state.is_none()
    }

    /// Explicitly wake the communications runtime and load optional `.godeep/comms.json`.
    pub fn activate(&mut self, workspace_root: &Path) {
        if self.state.is_some() {
            return;
        }
        let config = load_comms_config(workspace_root).unwrap_or_default();
        let channels = if config.default_rooms.is_empty() {
            vec![ChannelId("#engineering".into()), ChannelId("#releases".into())]
        } else {
            config.default_rooms.iter().cloned().map(ChannelId).collect()
        };
        self.state = Some(ActiveCommsState {
            config,
            channels,
            messages: Vec::new(),
            active_huddle: None,
        });
    }

    /// Return to full dormancy, dropping all channel buffers and huddle state.
    pub fn deactivate(&mut self) {
        self.state = None;
    }

    pub fn config(&self) -> Option<&CommsConfig> {
        self.state.as_ref().map(|s| &s.config)
    }

    pub fn channels(&self) -> &[ChannelId] {
        self.state
            .as_ref()
            .map(|s| s.channels.as_slice())
            .unwrap_or(&[])
    }

    pub fn messages_for(&self, channel: &ChannelId) -> Vec<&ChannelMessage> {
        self.state
            .as_ref()
            .map(|s| s.messages.iter().filter(|m| &m.channel == channel).collect())
            .unwrap_or_default()
    }

    pub fn post_local_message(
        &mut self,
        channel: &ChannelId,
        sender: &str,
        body: &str,
    ) -> Result<ChannelMessage, CommsError> {
        let state = self.state.as_mut().ok_or(CommsError::Dormant)?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let msg = ChannelMessage {
            id: format!("local-{}-{}", ts, state.messages.len() + 1),
            channel: channel.clone(),
            sender: sender.to_string(),
            body: body.to_string(),
            timestamp_unix: ts,
        };
        state.messages.push(msg.clone());
        Ok(msg)
    }

    pub fn start_huddle(&mut self, room_name: &str, host: &str) -> Result<HuddleSession, CommsError> {
        let state = self.state.as_mut().ok_or(CommsError::Dormant)?;
        let session = HuddleSession::start(room_name, state.config.livekit_url.clone(), host);
        state.active_huddle = Some(session.clone());
        Ok(session)
    }

    pub fn leave_huddle(&mut self) {
        if let Some(state) = self.state.as_mut() {
            state.active_huddle = None;
        }
    }

    pub fn active_huddle(&self) -> Option<&HuddleSession> {
        self.state.as_ref().and_then(|s| s.active_huddle.as_ref())
    }
}

impl CommsTransport for DormantCommsRuntime {
    fn is_dormant(&self) -> bool {
        self.state.is_none()
    }

    fn send_channel_message(&self, channel: &ChannelId, body: &str) -> Result<(), String> {
        if self.is_dormant() {
            return Err(CommsError::Dormant.to_string());
        }
        if body.trim().is_empty() || channel.0.trim().is_empty() {
            return Err("channel and message body must be non-empty".into());
        }
        Ok(())
    }
}

/// Load `.godeep/comms.json` from workspace or user home directory.
pub fn load_comms_config(workspace_root: &Path) -> Option<CommsConfig> {
    let mut candidates = vec![workspace_root.join(".godeep").join("comms.json")];
    if let Some(home) = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        candidates.push(home.join(".godeep").join("comms.json"));
    }
    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(cfg) = serde_json::from_str::<CommsConfig>(&raw) {
            return Some(cfg);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comms_runtime_starts_dormant_and_releases_state_on_deactivate() {
        let mut rt = DormantCommsRuntime::dormant();
        assert!(rt.is_dormant());
        assert_eq!(rt.lifecycle(), CommsLifecycle::Dormant);
        assert!(rt
            .post_local_message(&ChannelId("#eng".into()), "me", "hi")
            .is_err());

        rt.activate(Path::new("."));
        assert!(!rt.is_dormant());
        assert_eq!(rt.channels().len(), 2);

        let chan = rt.channels()[0].clone();
        rt.post_local_message(&chan, "rahul", "shipping v0.6")
            .expect("active runtime accepts messages");
        assert_eq!(rt.messages_for(&chan).len(), 1);

        let huddle = rt
            .start_huddle("godeep-standup", "rahul")
            .expect("huddle starts");
        assert!(huddle.join_url().ends_with("/godeep-standup"));
        assert!(rt.active_huddle().is_some());

        rt.deactivate();
        assert!(rt.is_dormant());
        assert!(rt.channels().is_empty());
        assert!(rt.active_huddle().is_none());
    }

    #[test]
    fn builds_encoded_matrix_send_url() {
        let url = matrix_send_url("https://matrix.acme.dev/", "!abc:acme.dev", "txn-1");
        assert_eq!(
            url,
            "https://matrix.acme.dev/_matrix/client/v3/rooms/%21abc%3Aacme.dev/send/m.room.message/txn-1"
        );
    }
}
