//! Matrix Client-Server REST chat & LiveKit huddle session helpers (v0.6).

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{ChannelId, CommsError};

/// Configuration for connecting to a Matrix homeserver and optional LiveKit server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommsConfig {
    #[serde(default)]
    pub matrix_homeserver: String,
    #[serde(default)]
    pub matrix_user_id: String,
    #[serde(default)]
    pub matrix_access_token: String,
    #[serde(default)]
    pub default_rooms: Vec<String>,
    #[serde(default)]
    pub livekit_url: String,
}

impl CommsConfig {
    pub fn has_matrix(&self) -> bool {
        !self.matrix_homeserver.trim().is_empty() && !self.matrix_access_token.trim().is_empty()
    }
}

/// A single message in a team channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMessage {
    pub id: String,
    pub channel: ChannelId,
    pub sender: String,
    pub body: String,
    pub timestamp_unix: u64,
}

/// Active voice / screen-share huddle session backed by LiveKit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HuddleSession {
    pub room_name: String,
    pub server_url: String,
    pub participants: Vec<String>,
    pub screen_share_active: bool,
}

impl HuddleSession {
    pub fn start(
        room_name: impl Into<String>,
        server_url: impl Into<String>,
        host: impl Into<String>,
    ) -> Self {
        Self {
            room_name: room_name.into(),
            server_url: server_url.into(),
            participants: vec![host.into()],
            screen_share_active: false,
        }
    }

    /// Build a shareable LiveKit huddle URL for teammates.
    pub fn join_url(&self) -> String {
        let base = if self.server_url.trim().is_empty() {
            "https://meet.livekit.io/rooms"
        } else {
            self.server_url.trim().trim_end_matches('/')
        };
        format!("{base}/{}", self.room_name.trim())
    }
}

/// Build the Matrix v3 `send/m.room.message` endpoint URL.
pub fn matrix_send_url(homeserver: &str, room_id: &str, txn_id: &str) -> String {
    let base = homeserver.trim().trim_end_matches('/');
    let encoded_room = room_id.replace('!', "%21").replace(':', "%3A");
    format!("{base}/_matrix/client/v3/rooms/{encoded_room}/send/m.room.message/{txn_id}")
}

/// Lightweight async Matrix Client-Server REST client.
#[derive(Debug, Clone)]
pub struct MatrixRestClient {
    http: Client,
    homeserver: String,
    access_token: String,
}

impl MatrixRestClient {
    pub fn new(homeserver: impl Into<String>, access_token: impl Into<String>) -> Self {
        Self {
            http: Client::new(),
            homeserver: homeserver.into(),
            access_token: access_token.into(),
        }
    }

    /// Send a plain-text `m.text` message to a Matrix room.
    pub async fn send_text(&self, room_id: &str, body: &str) -> Result<String, CommsError> {
        let txn_id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            .to_string();
        let url = matrix_send_url(&self.homeserver, room_id, &txn_id);
        let resp = self
            .http
            .put(&url)
            .bearer_auth(&self.access_token)
            .json(&json!({
                "msgtype": "m.text",
                "body": body,
            }))
            .send()
            .await
            .map_err(|e| CommsError::Transport(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(CommsError::Transport(format!(
                "Matrix send returned HTTP {}",
                resp.status()
            )));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| CommsError::Transport(e.to_string()))?;
        Ok(val
            .get("event_id")
            .and_then(Value::as_str)
            .unwrap_or(&txn_id)
            .to_string())
    }

    /// Fetch joined room IDs from `/_matrix/client/v3/joined_rooms`.
    pub async fn joined_rooms(&self) -> Result<Vec<String>, CommsError> {
        let base = self.homeserver.trim().trim_end_matches('/');
        let url = format!("{base}/_matrix/client/v3/joined_rooms");
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.access_token)
            .send()
            .await
            .map_err(|e| CommsError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(CommsError::Transport(format!(
                "Matrix joined_rooms returned HTTP {}",
                resp.status()
            )));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| CommsError::Transport(e.to_string()))?;
        let rooms = val
            .get("joined_rooms")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        Ok(rooms)
    }
}
