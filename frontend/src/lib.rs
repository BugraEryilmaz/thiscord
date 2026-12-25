pub mod appearance;
pub mod attachments;
#[cfg(all(not(target_arch = "wasm32"), feature = "native-audio"))]
pub mod audio;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "desktop", feature = "scripting-bot")
))]
#[path = "../../bots/src/credentials.rs"]
pub mod bot_credentials;
#[cfg(all(not(target_arch = "wasm32"), feature = "scripting-bot"))]
#[path = "../../bots/src/lib.rs"]
pub mod bots;
pub mod browser_audio;
pub mod browser_call;
pub mod browser_lag;
pub mod browser_video;
pub mod camera_choice;
pub mod changelog;
pub mod chat_history;
pub mod direct_history;
pub mod downloads;
pub mod game_activity;
pub mod groups;
pub mod huddles;
pub mod ice_recovery;
pub mod invites;
pub mod live_edge;
pub mod localization;
pub mod mentions;
pub mod message_links;
pub mod navigation;
pub mod notification_queue;
pub mod notification_sound;
pub mod outbox;
pub mod recall;
pub mod recent;
pub mod rich_chat;
pub mod safety;
#[cfg(all(not(target_arch = "wasm32"), feature = "screen-share"))]
pub mod screen;
pub mod screen_choice;
pub mod session_restore;
pub mod soundboard;
pub mod video_bridge;
pub mod video_feedback;
pub mod voice_clip;
pub mod voice_cues;
pub mod voice_overlay;
#[cfg(not(target_arch = "wasm32"))]
pub mod voice_report;
pub mod web_notifications;
pub mod web_shortcuts;
pub mod window_geometry;
pub mod zoom;

#[cfg(test)]
mod style_tests;

pub mod audio_quality;
pub mod media_layout;
pub mod sidebar;
pub mod stream_ui;
pub mod touch;

#[cfg(all(not(target_arch = "wasm32"), feature = "voice-bot"))]
pub mod bot;

pub mod keyboard;
pub mod markdown;
pub mod member_list;
