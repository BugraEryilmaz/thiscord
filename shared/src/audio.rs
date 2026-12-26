//! Native audio control contracts; PCM never crosses the WebView bridge.
use serde::{Deserialize, Serialize};

fn is_true(value: &bool) -> bool {
    *value
}
fn is_false(value: &bool) -> bool {
    !value
}

/// Local self controls; deafen suppresses transmission without changing manual mute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioToggle {
    Mute,
    Deafen,
}
impl AudioToggle {
    /// Deafen flips only `deafened`, so undeafening restores the manual mute
    /// choice. Mute while deafened means "let me talk": it undeafens and unmutes,
    /// even if you had muted before deafening.
    pub fn apply(self, settings: &mut AudioSettings) {
        match self {
            Self::Mute if settings.deafened => {
                settings.deafened = false;
                settings.muted = false;
            }
            Self::Mute => settings.muted = !settings.muted,
            Self::Deafen => settings.deafened = !settings.deafened,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioShortcuts {
    /// Empty strings disable individual shortcuts. Native registration validates keys.
    pub mute: String,
    pub deafen: String,
    /// Overlay shortcuts are disabled by default so upgrading never claims new
    /// global keys. Empty values are omitted, keeping older desktops compatible.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub overlay_visibility: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub overlay_corner: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub overlay_unlock: String,
    /// Splits the current voice channel into its huddles or brings everyone
    /// back (docs/huddles.md). Off by default, like the overlay shortcuts.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub huddles: String,
    /// Held to talk in push-to-talk mode; empty leaves only the hold button.
    /// Omitted while default so older desktops (which deny unknown fields and
    /// always use the default) accept remote edits.
    #[serde(skip_serializing_if = "is_default_push_to_talk")]
    pub push_to_talk: String,
}
fn is_default_push_to_talk(value: &String) -> bool {
    value == AudioShortcuts::DEFAULT_PUSH_TO_TALK
}
impl Default for AudioShortcuts {
    fn default() -> Self {
        Self {
            mute: "Control+Shift+M".into(),
            deafen: "Control+Shift+D".into(),
            overlay_visibility: String::new(),
            overlay_corner: String::new(),
            overlay_unlock: String::new(),
            huddles: String::new(),
            push_to_talk: Self::DEFAULT_PUSH_TO_TALK.into(),
        }
    }
}

/// What a global shortcut triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    Audio(AudioToggle),
    Overlay(crate::overlay::OverlayAction),
    /// Split or regroup the connected voice channel's huddles.
    Huddles,
}
impl AudioShortcuts {
    pub const MAX_LEN: usize = 128;
    pub const DEFAULT_PUSH_TO_TALK: &str = "Control+Shift+Space";
    pub fn bindings(&self) -> [(&str, ShortcutAction); 6] {
        use crate::overlay::OverlayAction;
        [
            (&self.mute, ShortcutAction::Audio(AudioToggle::Mute)),
            (&self.deafen, ShortcutAction::Audio(AudioToggle::Deafen)),
            (
                &self.overlay_visibility,
                ShortcutAction::Overlay(OverlayAction::ToggleVisibility),
            ),
            (
                &self.overlay_corner,
                ShortcutAction::Overlay(OverlayAction::NextCorner),
            ),
            (
                &self.overlay_unlock,
                ShortcutAction::Overlay(OverlayAction::ToggleUnlock),
            ),
            (&self.huddles, ShortcutAction::Huddles),
        ]
    }
    pub fn too_long(&self) -> bool {
        self.push_to_talk.len() > Self::MAX_LEN
            || self
                .bindings()
                .iter()
                .any(|(value, _)| value.len() > Self::MAX_LEN)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AudioShortcutStatus {
    pub shortcuts: AudioShortcuts,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransmitMode {
    #[default]
    VoiceActivity,
    PushToTalk,
}

/// The enable switch is separate so disabling processing preserves the selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseSuppressionModel {
    #[default]
    Sonora,
    DeepFilterNet3,
    /// RNNoise through the pure-Rust nnnoiseless port.
    Rnnoise,
    /// GTCRN streaming model; processed at 16 kHz, so output is limited to 8 kHz.
    Gtcrn,
}

/// Shared across models. Sonora maps these to its fixed levels; neural models
/// limit attenuation by mixing back part of the unprocessed signal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseSuppressionStrength {
    Light,
    Balanced,
    #[default]
    Strong,
    Maximum,
}
impl NoiseSuppressionStrength {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How received voice waits, fills gaps and catches up after an interruption. One
/// packet is 20 ms of sound; every limit applies to each speaker separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlayoutSettings {
    /// Packets kept while they wait to be played. Only beyond this does the
    /// oldest one go.
    pub max_packets: u8,
    /// Always play at least this many packets late; 0 follows the connection.
    pub min_packets: u8,
    /// After an interruption, stay late enough to bridge another one like it...
    pub stay_behind: bool,
    /// ...by at most this many packets...
    pub stay_behind_packets: u8,
    /// ...until none came for this long.
    pub stay_behind_minutes: u8,
    /// Shorten pauses while playback is behind...
    pub skip_pauses: bool,
    /// ...by more packets than this.
    pub skip_pauses_above: u8,
    /// Also play faster once more packets than this are waiting...
    pub speed_up_above: u8,
    /// ...until no more than this many are.
    pub speed_up_until: u8,
    /// Speed while catching up, without changing the pitch. 100 never speeds up.
    pub speed_percent: u8,
    /// Fill up to 60 ms of missing sound with a guess. Otherwise it is silent.
    pub guess_gaps: bool,
    /// Speech that arrives after its gap was filled is still played, instead of
    /// counting as over.
    pub replay_guessed: bool,
}
impl Default for PlayoutSettings {
    fn default() -> Self {
        Self {
            max_packets: 25,
            min_packets: 0,
            stay_behind: false,
            stay_behind_packets: 20,
            stay_behind_minutes: 10,
            skip_pauses: true,
            skip_pauses_above: 2,
            speed_up_above: 18,
            speed_up_until: 12,
            speed_percent: 120,
            guess_gaps: true,
            replay_guessed: false,
        }
    }
}
impl PlayoutSettings {
    pub const MIN_PACKETS: u8 = 12;
    pub const MAX_PACKETS: u8 = 50;
    pub const MAX_SPEED_PERCENT: u8 = 150;
    pub const MAX_STAY_MINUTES: u8 = 60;
    /// Room the buffer needs beyond the packets it always holds.
    pub const SPARE_PACKETS: u8 = 5;

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
    fn valid(&self) -> bool {
        (Self::MIN_PACKETS..=Self::MAX_PACKETS).contains(&self.max_packets)
            && self.min_packets <= self.max_packets - Self::SPARE_PACKETS
            && (1..=Self::MAX_PACKETS).contains(&self.stay_behind_packets)
            && (1..=Self::MAX_STAY_MINUTES).contains(&self.stay_behind_minutes)
            && (1..=Self::MAX_PACKETS).contains(&self.skip_pauses_above)
            && self.speed_up_above <= Self::MAX_PACKETS
            && self.speed_up_until <= self.speed_up_above
            && (100..=Self::MAX_SPEED_PERCENT).contains(&self.speed_percent)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSettings {
    pub input: Option<String>,
    pub output: Option<String>,
    pub output_volume: f32,
    /// Fixed microphone amplitude multiplier, after denoising and before activation/AGC.
    pub input_gain: f32,
    pub activation_threshold: f32,
    pub mode: TransmitMode,
    pub global_push_to_talk: bool,
    pub noise_suppression: bool,
    pub noise_suppression_model: NoiseSuppressionModel,
    #[serde(skip_serializing_if = "NoiseSuppressionStrength::is_default")]
    pub noise_suppression_strength: NoiseSuppressionStrength,
    pub automatic_gain: bool,
    /// Adapt the Opus loss hint from authenticated microphone uplink RTCP reports.
    #[serde(skip_serializing_if = "is_false")]
    pub adaptive_fec: bool,
    /// Experimental Opus DRED encoding and bounded receive recovery; native only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deep_redundancy: bool,
    /// Automatic microphone bitrate/loss protection and receive-side DRED from
    /// measured network conditions. Default on; only `false` is serialized.
    #[serde(skip_serializing_if = "is_true")]
    pub network_adaptation: bool,
    /// Only a changed value is serialized, so older clients keep their shape.
    #[serde(skip_serializing_if = "PlayoutSettings::is_default")]
    pub playout: PlayoutSettings,
    pub echo_cancellation: bool,
    /// Experimental residual estimator, independent of the noise suppressor.
    pub neural_echo: bool,
    /// Optional bounded RFC 2198 microphone redundancy.
    #[serde(skip_serializing_if = "is_false")]
    pub packet_redundancy: bool,
    /// Optional local override; None uses the bundled model. Exposed only to instance admins during explicit remote audio support.
    pub neural_echo_model: Option<String>,
    pub muted: bool,
    pub deafened: bool,
}
impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input: None,
            output: None,
            output_volume: 1.0,
            input_gain: 1.0,
            activation_threshold: 0.015,
            mode: TransmitMode::VoiceActivity,
            global_push_to_talk: false,
            noise_suppression: false,
            noise_suppression_model: NoiseSuppressionModel::Sonora,
            noise_suppression_strength: NoiseSuppressionStrength::Strong,
            automatic_gain: false,
            adaptive_fec: false,
            deep_redundancy: false,
            network_adaptation: true,
            playout: PlayoutSettings::default(),
            echo_cancellation: false,
            neural_echo: false,
            packet_redundancy: false,
            neural_echo_model: None,
            muted: false,
            deafened: false,
        }
    }
}
impl AudioSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.output_volume.is_finite()
            || !(0.0..=2.0).contains(&self.output_volume)
            || !self.input_gain.is_finite()
            || !(1.0..=10.0).contains(&self.input_gain)
            || !self.activation_threshold.is_finite()
            || !(0.001..=0.5).contains(&self.activation_threshold)
            || !self.playout.valid()
            || self
                .input
                .iter()
                .chain(self.output.iter())
                .any(|s| s.len() > 2048)
            || self
                .neural_echo_model
                .as_ref()
                .is_some_and(|s| s.trim().is_empty() || s.len() > 4096 || s.contains('\0'))
        {
            return Err("Invalid audio settings");
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub input: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamLevel {
    /// Recent decoded voice activity before local playback gain.
    #[serde(default)]
    pub speaking: bool,
    pub id: String,
    #[serde(default)]
    pub target: Option<SpeakerVolumeTarget>,
    pub label: String,
    pub volume: f32,
}
/// Stable local preference identity; slots and display names can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpeakerVolumeTarget {
    pub guild_id: crate::GuildId,
    pub account_id: crate::AccountId,
    /// Local playback preference, independent of the account's microphone.
    #[serde(default)]
    pub shared_audio: bool,
}
/// Local, numeric diagnostics only; never includes PCM or recorded speech.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EchoDiagnostics {
    pub reference_level: f32,
    /// AEC's linear-filter estimate, not total audible echo attenuation.
    pub filter_reduction_db: Option<f32>,
    pub estimated_delay_ms: Option<i32>,
    /// Percentage of mono input samples at full scale in the last completed second.
    pub clipped_input_percent: f32,
    pub automatic_gain: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStatus {
    #[serde(default)]
    pub ui_performance: Option<crate::performance::UiPerformanceReport>,
    #[serde(default)]
    pub quality: Option<AudioQuality>,
    /// Local diagnostic recording state only; audio bytes never cross IPC.
    #[serde(default)]
    pub recording: Option<AudioRecordingStatus>,
    pub running: bool,
    pub input_level: f32,
    /// Microphone peak before echo/noise processing. No PCM crosses IPC.
    #[serde(default)]
    pub raw_input_level: f32,
    /// Adaptation restarts caused by lost capture or playback-reference blocks.
    #[serde(default)]
    pub processing_resets: u64,
    #[serde(default)]
    pub echo: Option<EchoDiagnostics>,
    pub transmitting: bool,
    pub message: String,
    pub streams: Vec<StreamLevel>,
    /// Legacy sum of capture/reference queue sample drops. Prefer quality metrics.
    pub dropped_samples: u64,
    /// Legacy name: per-stream playback starvation samples, never device xruns.
    pub underrun_samples: u64,
    /// People whose soundboard sound is playing on this device right now, so
    /// rosters can show who pressed it. Absent from older desktops.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub soundboard: Vec<crate::AccountId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioRecordingStatus {
    pub active: bool,
    pub saving: bool,
    pub elapsed_ms: u64,
    pub directory: String,
    pub dropped_blocks: u64,
    pub error: Option<String>,
}

#[cfg(test)]
mod control_tests {
    use super::*;

    #[test]
    fn deep_redundancy_false_preserves_legacy_settings_wire_shape() {
        let old: AudioSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.deep_redundancy);
        let value = serde_json::to_value(&old).unwrap();
        assert!(value.get("deep_redundancy").is_none());
        let enabled = AudioSettings {
            deep_redundancy: true,
            ..old
        };
        let value = serde_json::to_value(&enabled).unwrap();
        assert_eq!(value["deep_redundancy"], true);
        assert!(
            serde_json::from_value::<AudioSettings>(value)
                .unwrap()
                .deep_redundancy
        );
    }

    #[test]
    fn default_suppression_strength_preserves_legacy_settings_wire_shape() {
        let old: AudioSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            old.noise_suppression_strength,
            NoiseSuppressionStrength::Strong
        );
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("noise_suppression_strength")
                .is_none()
        );
        for (strength, name) in [
            (NoiseSuppressionStrength::Light, "light"),
            (NoiseSuppressionStrength::Balanced, "balanced"),
            (NoiseSuppressionStrength::Maximum, "maximum"),
        ] {
            let selected = AudioSettings {
                noise_suppression_strength: strength,
                ..old.clone()
            };
            let value = serde_json::to_value(&selected).unwrap();
            assert_eq!(value["noise_suppression_strength"], name);
            assert_eq!(
                serde_json::from_value::<AudioSettings>(value).unwrap(),
                selected
            );
        }
        assert!(
            serde_json::from_value::<AudioSettings>(
                serde_json::json!({"noise_suppression_strength":"extreme"})
            )
            .is_err()
        );
    }

    #[test]
    fn network_adaptation_defaults_on_and_only_opt_out_is_serialized() {
        let old: AudioSettings = serde_json::from_str("{}").unwrap();
        assert!(old.network_adaptation);
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("network_adaptation")
                .is_none()
        );
        let disabled = AudioSettings {
            network_adaptation: false,
            ..old
        };
        let value = serde_json::to_value(&disabled).unwrap();
        assert_eq!(value["network_adaptation"], false);
        assert_eq!(
            serde_json::from_value::<AudioSettings>(value).unwrap(),
            disabled
        );
        let quality: AudioQuality = serde_json::from_str("{}").unwrap();
        assert!(quality.network.is_none());
        assert_eq!(
            serde_json::to_value(NetworkLevel::Severe).unwrap(),
            "severe"
        );
    }

    #[test]
    fn playout_defaults_stay_off_the_wire_and_changes_round_trip_within_bounds() {
        let old: AudioSettings = serde_json::from_str("{}").unwrap();
        let default = PlayoutSettings {
            max_packets: 25,
            min_packets: 0,
            stay_behind: false,
            stay_behind_packets: 20,
            stay_behind_minutes: 10,
            skip_pauses: true,
            skip_pauses_above: 2,
            speed_up_above: 18,
            speed_up_until: 12,
            speed_percent: 120,
            guess_gaps: true,
            replay_guessed: false,
        };
        assert_eq!(old.playout, default);
        assert!(old.validate().is_ok());
        assert!(serde_json::to_value(&old).unwrap().get("playout").is_none());
        let changed = AudioSettings {
            playout: PlayoutSettings {
                max_packets: 40,
                ..default
            },
            ..old.clone()
        };
        let value = serde_json::to_value(&changed).unwrap();
        assert_eq!(value["playout"]["max_packets"], 40);
        assert_eq!(
            serde_json::from_value::<AudioSettings>(value).unwrap(),
            changed
        );
        let partial: AudioSettings =
            serde_json::from_value(serde_json::json!({"playout":{"speed_percent":100}})).unwrap();
        assert_eq!(partial.playout.max_packets, 25);
        for playout in [
            PlayoutSettings {
                max_packets: 11,
                ..default
            },
            PlayoutSettings {
                max_packets: 51,
                ..default
            },
            PlayoutSettings {
                min_packets: 21,
                ..default
            },
            PlayoutSettings {
                stay_behind_packets: 0,
                ..default
            },
            PlayoutSettings {
                stay_behind_minutes: 61,
                ..default
            },
            PlayoutSettings {
                skip_pauses_above: 0,
                ..default
            },
            PlayoutSettings {
                speed_up_until: 19,
                ..default
            },
            PlayoutSettings {
                speed_percent: 99,
                ..default
            },
            PlayoutSettings {
                speed_percent: 151,
                ..default
            },
        ] {
            let settings = AudioSettings {
                playout,
                ..old.clone()
            };
            assert!(settings.validate().is_err(), "{playout:?}");
        }
    }

    #[test]
    fn packet_redundancy_is_opt_in_and_round_trips() {
        let old: AudioSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.packet_redundancy);
        assert!(!old.adaptive_fec);
        let legacy_wire = serde_json::to_value(&old).unwrap();
        assert!(legacy_wire.get("packet_redundancy").is_none());
        assert!(legacy_wire.get("adaptive_fec").is_none());
        let enabled = AudioSettings {
            packet_redundancy: true,
            adaptive_fec: true,
            ..old
        };
        let restored: AudioSettings =
            serde_json::from_value(serde_json::to_value(&enabled).unwrap()).unwrap();
        assert_eq!(enabled, restored);
        restored.validate().unwrap();
    }

    #[test]
    fn microphone_gain_defaults_round_trips_and_rejects_invalid_values() {
        let mut legacy = serde_json::to_value(AudioSettings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("input_gain");
        let mut settings: AudioSettings = serde_json::from_value(legacy).unwrap();
        assert_eq!(settings.input_gain, 1.0);
        for gain in [1.0, 2.5, 10.0] {
            settings.input_gain = gain;
            settings.validate().unwrap();
            let decoded: AudioSettings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(decoded, settings);
        }
        for gain in [0.0, 0.99, 10.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            settings.input_gain = gain;
            assert!(settings.validate().is_err());
        }
    }

    #[test]
    fn quality_is_backward_compatible_optional_and_contains_only_numeric_metadata() {
        let legacy = serde_json::json!({"running":false,"input_level":0.0,"transmitting":false,"message":"","streams":[],"dropped_samples":0,"underrun_samples":0});
        let mut status: AudioStatus = serde_json::from_value(legacy).unwrap();
        assert!(status.quality.is_none());
        status.quality = Some(AudioQuality::default());
        let value = serde_json::to_value(&status).unwrap();
        assert!(value["quality"]["end_to_end_loss_percent"].is_null());
        let again: AudioStatus = serde_json::from_value(value).unwrap();
        assert!(again.quality.unwrap().sfu_hop_rtt_ms.is_none());
        let partial: AudioQuality = serde_json::from_str(
            r#"{"metrics":{"recent":{"received_packets":3}},"future_field":42}"#,
        )
        .unwrap();
        assert_eq!(partial.metrics.recent.received_packets, 3);
        let text = format!("{:?}", AudioQuality::default());
        for forbidden in [
            "account_id",
            "payload",
            "credential",
            "token",
            "sdp",
            "model_path",
        ] {
            assert!(!text.contains(forbidden));
        }
    }

    #[test]
    fn deafen_round_trip_preserves_manual_mute() {
        let mut settings = AudioSettings::default();
        AudioToggle::Mute.apply(&mut settings);
        AudioToggle::Deafen.apply(&mut settings);
        assert!(settings.muted && settings.deafened);
        AudioToggle::Deafen.apply(&mut settings);
        assert!(settings.muted && !settings.deafened);
        AudioToggle::Mute.apply(&mut settings);
        AudioToggle::Deafen.apply(&mut settings);
        assert!(!settings.muted && settings.deafened);
    }

    #[test]
    fn unmuting_while_deafened_undeafens_and_unmutes() {
        for manually_muted in [false, true] {
            let mut settings = AudioSettings {
                muted: manually_muted,
                deafened: true,
                ..AudioSettings::default()
            };
            AudioToggle::Mute.apply(&mut settings);
            assert!(!settings.muted && !settings.deafened);
            // A later mute is an ordinary manual mute again.
            AudioToggle::Mute.apply(&mut settings);
            assert!(settings.muted && !settings.deafened);
        }
    }

    #[test]
    fn shortcut_defaults_and_toggle_wire_values_are_stable() {
        let old: AudioSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.muted && !old.deafened);
        assert!(!old.adaptive_fec);
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("adaptive_fec")
                .is_none()
        );
        let enabled = AudioSettings {
            adaptive_fec: true,
            ..old
        };
        assert_eq!(
            serde_json::from_str::<AudioSettings>(&serde_json::to_string(&enabled).unwrap())
                .unwrap(),
            enabled
        );
        let defaults: AudioShortcuts = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults, AudioShortcuts::default());
        assert_eq!(defaults.push_to_talk, "Control+Shift+Space");
        // The default push-to-talk key stays off the wire for older desktops.
        assert!(
            serde_json::to_value(&defaults)
                .unwrap()
                .get("push_to_talk")
                .is_none()
        );
        let custom = AudioShortcuts {
            push_to_talk: "F8".into(),
            ..defaults
        };
        let wire = serde_json::to_value(&custom).unwrap();
        assert_eq!(wire["push_to_talk"], "F8");
        assert_eq!(
            serde_json::from_value::<AudioShortcuts>(wire).unwrap(),
            custom
        );
        let disabled = AudioShortcuts {
            push_to_talk: String::new(),
            ..AudioShortcuts::default()
        };
        let wire = serde_json::to_value(&disabled).unwrap();
        assert_eq!(wire["push_to_talk"], "");
        assert_eq!(
            serde_json::from_value::<AudioShortcuts>(wire).unwrap(),
            disabled
        );
        assert_eq!(
            serde_json::to_string(&AudioToggle::Mute).unwrap(),
            "\"mute\""
        );
        assert_eq!(
            serde_json::to_string(&AudioToggle::Deafen).unwrap(),
            "\"deafen\""
        );
    }
}

/// Numeric local status only. See docs/audio-quality.md for units and scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityCounts {
    pub capture_overflow_samples: u64,
    pub reference_overflow_samples: u64,
    pub input_samples: u64,
    pub input_clipped_samples: u64,
    pub output_samples: u64,
    pub output_clipped_samples: u64,
    pub outgoing_offered_packets: u64,
    pub outgoing_full_packets: u64,
    pub outgoing_expired_packets: u64,
    pub outgoing_invalidated_packets: u64,
    pub outgoing_sent_packets: u64,
    pub outgoing_failed_packets: u64,
    pub incoming_queue_dropped_packets: u64,
    pub received_packets: u64,
    pub duplicate_packets: u64,
    pub reordered_packets: u64,
    pub late_packets: u64,
    pub jitter_overflow_packets: u64,
    pub resync_discarded_packets: u64,
    pub invalid_packets: u64,
    pub sequence_gap_packets: u64,
    pub fec_attempts: u64,
    pub plc_samples: u64,
    pub decoded_samples: u64,
    pub decode_errors: u64,
    pub pcm_overflow_samples: u64,
    pub starvation_samples: u64,
    pub empty_unknown_samples: u64,
    pub intentional_silence_samples: u64,
    pub pcm_discarded_samples: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityTiming {
    pub calls: u64,
    pub deadline_misses: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
    pub max_us: Option<u64>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityMetrics {
    pub total: QualityCounts,
    pub recent: QualityCounts,
    pub window_ms: u64,
    pub capture: QualityTiming,
    pub render: QualityTiming,
    pub encode: QualityTiming,
    pub decode: QualityTiming,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamQuality {
    /// Local reusable slot, not an account or transport identifier.
    pub slot: usize,
    pub metrics: QualityMetrics,
    pub jitter_packets: usize,
    pub pcm_samples: usize,
    pub buffered_playout_ms: f64,
    pub verified_fec_packets: Option<u64>,
    /// RED history blocks selected for playout (not a claim about audible quality).
    pub red_recovered_frames: u64,
    pub dred_attempts: u64,
    pub dred_output_frames: u64,
}
/// Numeric sender-only diagnostics, with no media or participant identifiers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AdaptiveFecDiagnostics {
    pub baseline_loss_percent: u8,
    pub enabled: bool,
    pub effective_loss_percent: u8,
    pub feedback_age_ms: Option<u64>,
    pub adapting: bool,
}
/// Sender uplink classification. Higher levels lower the microphone bitrate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkLevel {
    #[default]
    Good,
    Fair,
    Poor,
    Severe,
}
/// Numeric local diagnostics for automatic network adaptation; no identifiers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkAdaptationDiagnostics {
    pub enabled: bool,
    pub level: NetworkLevel,
    /// Current microphone Opus target, including any DRED budget.
    pub bitrate_bps: u32,
    /// Automatic DRED emission requested for sustained uplink loss.
    pub automatic_dred: bool,
    pub uplink_loss_percent: Option<f64>,
    pub uplink_jitter_ms: Option<f64>,
    /// Round-trip time above the call's recent minimum.
    pub queueing_delay_ms: Option<f64>,
    pub feedback_age_ms: Option<u64>,
    /// Remote microphone streams currently using DRED receive recovery.
    pub dred_receive_streams: u8,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioQuality {
    pub adaptive_fec: Option<AdaptiveFecDiagnostics>,
    pub network: Option<NetworkAdaptationDiagnostics>,
    pub metrics: QualityMetrics,
    pub streams: Vec<StreamQuality>,
    pub capture_blocks: usize,
    pub reference_blocks: usize,
    pub sfu_hop_rtt_ms: Option<f64>,
    pub sfu_hop_received_packets: Option<u64>,
    pub sfu_hop_lost_packets: Option<i64>,
    pub end_to_end_loss_percent: Option<f64>,
    pub end_to_end_latency_ms: Option<f64>,
    pub limiter_reduction_db: Option<f32>,
}
