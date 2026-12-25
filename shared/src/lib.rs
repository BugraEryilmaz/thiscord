//! Transport contracts shared by the desktop UI and backend.
//! Keep this crate independent of Leptos, Tauri, Axum, and Diesel.

use serde::{Deserialize, Serialize};

pub mod account;
#[path = "../../bots/contracts.rs"]
pub mod bots;
pub mod camera;
pub mod chat;
pub mod diagnostics;
pub mod error;
pub mod frames;
pub mod friends;
pub mod h264;
pub mod huddles;
pub mod ids;
pub mod notifications;
pub mod overlay;
pub mod pagination;
pub mod performance;
pub mod permissions;
pub mod safety;
pub mod screen;
pub mod search;
pub mod soundboard;
pub mod validation;
pub mod video_bridge;
pub mod video_feedback;
pub mod voice_bots;

pub use error::{ApiError, ErrorCode};
pub use ids::AttachmentId;
pub use ids::AvatarId;
pub use ids::GuildIconId;
pub use ids::SoundId;
pub use ids::{
    AccountId, ChannelId, GuildId, InstanceId, InstanceRoleId, RequestId, RoleId, SessionId,
};
pub use ids::{AuditId, CategoryId, InviteId};
pub use ids::{ClientMessageId, MessageId};

/// RFC 3339 on the wire, normalized to UTC. No OS clock is needed in shared code.
pub type Timestamp = chrono::DateTime<chrono::Utc>;

pub const HEALTH_PATH: &str = "/api/v1/health";
pub const READY_PATH: &str = "/api/v1/ready";
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// Process liveness only; this does not report database readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: HealthStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
}

/// Returned only after the database and foundational schema have been queried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessResponse {
    pub status: ReadinessStatus,
    pub instance_id: InstanceId,
    pub checked_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
}

pub mod admin;
pub mod audio;
pub mod rtp_red;
pub mod update;
pub mod voice;
pub mod voice_message;

pub mod remote_audio;
