//! Local confirmation cues for your own mute, deafen and voice joins (docs/audio.md).
//! The WebView renders a cue when it plays it; nothing here runs in an audio callback.
use serde::{Deserialize, Serialize};
use thiscord_shared::{ChannelId, notifications::Target, voice::VoiceStatus};

/// Native event telling the main window your own controls changed (button,
/// global shortcut, overlay), so it plays one cue per toggle.
pub const TOGGLED_EVENT: &str = "audio-toggled";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Controls {
    pub muted: bool,
    pub deafened: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toggled {
    pub before: Controls,
    pub after: Controls,
}

/// Two-note pairs: falling for off, rising for on. Mute/unmute are short, high
/// plucks; deafen/undeafen are lower, longer and hollow (odd harmonics), so the
/// four differ from each other, from the smooth join/leave sweeps and from the
/// pure-sine huddle pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfCue {
    Mute,
    Unmute,
    Deafen,
    Undeafen,
}

/// Same peak as the notification palette.
pub const PEAK: f32 = 0.12;

#[derive(Clone, Copy)]
struct Note {
    start_ms: usize,
    length_ms: usize,
    hz: f32,
}

impl SelfCue {
    pub const ALL: [Self; 4] = [Self::Mute, Self::Unmute, Self::Deafen, Self::Undeafen];

    /// The cue for a change of your own controls; `None` when neither changed.
    /// A deafen change wins, so Unmute while deafened (which also undeafens)
    /// sounds like Undeafen.
    pub fn for_change(before: Controls, after: Controls) -> Option<Self> {
        match (before.deafened, after.deafened) {
            (false, true) => Some(Self::Deafen),
            (true, false) => Some(Self::Undeafen),
            _ => match (before.muted, after.muted) {
                (false, true) => Some(Self::Mute),
                (true, false) => Some(Self::Unmute),
                _ => None,
            },
        }
    }

    fn hollow(self) -> bool {
        matches!(self, Self::Deafen | Self::Undeafen)
    }

    fn notes(self) -> [Note; 2] {
        let (high, low, length, second) = if self.hollow() {
            (392.0, 247.0, 110, 130)
        } else {
            (740.0, 494.0, 70, 85)
        };
        let (first, last) = match self {
            Self::Mute | Self::Deafen => (high, low),
            Self::Unmute | Self::Undeafen => (low, high),
        };
        [
            Note {
                start_ms: 0,
                length_ms: length,
                hz: first,
            },
            Note {
                start_ms: second,
                length_ms: length,
                hz: last,
            },
        ]
    }

    pub fn duration_ms(self) -> usize {
        let [_, last] = self.notes();
        last.start_ms + last.length_ms
    }

    /// Mono PCM at `sample_rate`, bounded by [`PEAK`], silent at each note's edges.
    pub fn render(self, sample_rate: u32) -> Vec<f32> {
        let rate = sample_rate as usize;
        let mut samples = vec![0.0; self.duration_ms() * rate / 1000];
        for note in self.notes() {
            let start = note.start_ms * rate / 1000;
            let end = (note.start_ms + note.length_ms) * rate / 1000;
            let length = end - start;
            for (n, sample) in samples[start..end].iter_mut().enumerate() {
                if n == 0 || n + 1 == length {
                    continue;
                }
                let t = n as f32 / sample_rate as f32;
                let phase = std::f32::consts::TAU * note.hz * t;
                let attack = (t / 0.005).min(1.0);
                let release = ((length - 1 - n) as f32 / sample_rate as f32 / 0.015).min(1.0);
                let edge = (std::f32::consts::FRAC_PI_2 * attack.min(release))
                    .sin()
                    .powi(2);
                let progress = n as f32 / (length - 1) as f32;
                let (wave, decay) = if self.hollow() {
                    // Odd harmonics, normalised to a peak below 1.
                    (
                        0.8 * (phase.sin() + (phase * 3.0).sin() / 3.0 + (phase * 5.0).sin() / 5.0),
                        (-1.5 * progress).exp(),
                    )
                } else {
                    (
                        0.8 * phase.sin() + 0.2 * (phase * 2.0).sin(),
                        (-4.0 * progress).exp(),
                    )
                };
                *sample = PEAK * edge * decay * wave.clamp(-1.0, 1.0);
            }
        }
        samples
    }
}

/// Your own voice-join sound: armed by a join this window starts, played once
/// when that room first reports connected. Reconnects, restarts and calls
/// already running when the window loads stay silent, like the server's join
/// notifications for others. Holds the notification target whose voice-join
/// preference applies.
#[derive(Clone, Copy, Debug, Default)]
pub struct SelfJoin {
    pending: Option<(Target, ChannelId)>,
}
impl SelfJoin {
    /// Arms the cue for the room `channel`, replacing any join that never connected.
    pub fn joining(&mut self, target: Target, channel: ChannelId) {
        self.pending = Some((target, channel));
    }
    /// The join failed or you left: nothing to announce.
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    /// Whether this status completes the armed join; disarms when it does.
    pub fn connected(&mut self, status: &VoiceStatus) -> Option<Target> {
        let (target, channel) = self.pending?;
        (status.connected && !status.reconnecting && status.channel_id == Some(channel)).then(
            || {
                self.pending = None;
                target
            },
        )
    }
}

/// Notices talking while self-muted or deafened, from levels the existing
/// status polls already read (no audio-callback work): the raw microphone peak
/// times the microphone boost at or above the voice-activation threshold (at
/// least [`MutedSpeech::FLOOR`]). It shows after about a second in which loud
/// samples are never more than [`MutedSpeech::GAP_MS`] apart, number at least
/// [`MutedSpeech::MIN_LOUD`] and make up at least half of the samples, so
/// clicks and typing do not count. Quiet for
/// [`MutedSpeech::QUIET_MS`], unmuting, or push-to-talk mode (where people
/// talk to the room without holding the key) clears it.
#[derive(Clone, Copy, Debug, Default)]
pub struct MutedSpeech {
    since: f64,
    last_loud: Option<f64>,
    loud: u32,
    samples: u32,
    shown: bool,
}
impl MutedSpeech {
    pub const HOLD_MS: f64 = 1000.0;
    /// One missed 500 ms dock poll (plus poll jitter) between words keeps it.
    pub const GAP_MS: f64 = 1300.0;
    /// At least this many loud samples, so two spikes never show it.
    pub const MIN_LOUD: u32 = 3;
    pub const QUIET_MS: f64 = 1200.0;
    /// Keeps a very low threshold from turning steady room noise into a hint.
    pub const FLOOR: f32 = 0.02;

    /// Feeds one sample at `now_ms`; returns whether to show "You’re muted".
    pub fn update(
        &mut self,
        now_ms: f64,
        controls: Controls,
        push_to_talk: bool,
        settings_threshold: f32,
        input_gain: f32,
        raw_level: f32,
    ) -> bool {
        if push_to_talk || !(controls.muted || controls.deafened) {
            *self = Self::default();
            return false;
        }
        let limit = if self.shown {
            Self::QUIET_MS
        } else {
            Self::GAP_MS
        };
        if self.last_loud.is_some_and(|last| now_ms - last > limit) {
            *self = Self::default();
        }
        let level = raw_level * input_gain.max(1.0);
        if level.is_finite() && level >= settings_threshold.max(Self::FLOOR) {
            if self.last_loud.is_none() {
                self.since = now_ms;
            }
            self.last_loud = Some(now_ms);
            self.loud += 1;
        }
        if let Some(last) = self.last_loud {
            self.samples += 1;
            self.shown |= last - self.since >= Self::HOLD_MS
                && self.loud >= Self::MIN_LOUD
                && self.loud * 2 >= self.samples;
        }
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controls(muted: bool, deafened: bool) -> Controls {
        Controls { muted, deafened }
    }

    #[test]
    fn every_toggle_maps_to_its_own_cue() {
        use SelfCue::*;
        let cases = [
            ((false, false), (true, false), Some(Mute)),
            ((true, false), (false, false), Some(Unmute)),
            ((false, false), (false, true), Some(Deafen)),
            ((true, false), (true, true), Some(Deafen)),
            ((false, true), (false, false), Some(Undeafen)),
            ((true, true), (true, false), Some(Undeafen)),
            // Unmute while deafened undeafens and unmutes in one step.
            ((true, true), (false, false), Some(Undeafen)),
            ((true, false), (true, false), None),
            ((false, true), (false, true), None),
        ];
        for (before, after, cue) in cases {
            assert_eq!(
                SelfCue::for_change(controls(before.0, before.1), controls(after.0, after.1)),
                cue,
                "{before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn cues_are_bounded_short_and_silent_at_edges() {
        for rate in [8000, 44100, 48000, 96000] {
            for cue in SelfCue::ALL {
                let samples = cue.render(rate);
                assert_eq!(samples.len(), cue.duration_ms() * rate as usize / 1000);
                assert!(cue.duration_ms() <= 300);
                assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= PEAK));
                assert!(samples.iter().any(|s| s.abs() > 0.02));
                for note in cue.notes() {
                    assert_eq!(samples[note.start_ms * rate as usize / 1000], 0.0);
                }
            }
        }
    }

    #[test]
    fn four_cues_differ_in_direction_register_and_timbre() {
        let rate = 48000;
        // Rising crossings per second inside each note's middle 20 ms.
        let pitch = |cue: SelfCue, note: usize| {
            let n = cue.notes()[note];
            let mid = (n.start_ms + n.length_ms / 2) * rate / 1000;
            let window = &cue.render(rate as u32)[mid - 480..mid + 480];
            window
                .windows(2)
                .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
                .count()
                * 50
        };
        for cue in SelfCue::ALL {
            let (first, second) = (pitch(cue, 0), pitch(cue, 1));
            let rising = matches!(cue, SelfCue::Unmute | SelfCue::Undeafen);
            assert_eq!(second > first, rising, "{cue:?}: {first} -> {second} Hz");
        }
        // Deafen sits well below mute.
        assert!(pitch(SelfCue::Deafen, 0) * 3 < pitch(SelfCue::Mute, 0) * 2);
        assert!(SelfCue::Deafen.duration_ms() > SelfCue::Mute.duration_ms());
        // Hollow (odd-harmonic) deafen cues carry far more energy above the
        // fundamental than the mute plucks: compare a crude high-pass energy.
        let brightness = |cue: SelfCue| {
            let samples = cue.render(rate as u32);
            let total: f32 = samples.iter().map(|s| s * s).sum();
            let edges: f32 = samples.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
            edges / total / (pitch(cue, 0) as f32).powi(2)
        };
        assert!(brightness(SelfCue::Deafen) > 1.5 * brightness(SelfCue::Mute));
        for (i, a) in SelfCue::ALL.iter().enumerate() {
            for b in &SelfCue::ALL[i + 1..] {
                assert_ne!(a.render(rate as u32), b.render(rate as u32));
            }
        }
    }

    #[test]
    fn self_join_plays_once_when_the_joined_channel_connects() {
        let a: ChannelId = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        let b: ChannelId = "00000000-0000-0000-0000-000000000002".parse().unwrap();
        let target = Target::Channel {
            guild_id: "00000000-0000-0000-0000-000000000003".parse().unwrap(),
            channel_id: b,
        };
        let status =
            |channel: Option<ChannelId>, connected: bool, reconnecting: bool| VoiceStatus {
                channel_id: channel,
                connected,
                reconnecting,
                ..Default::default()
            };
        let mut join = SelfJoin::default();
        // A call already running when the window loads is not announced.
        assert_eq!(join.connected(&status(Some(a), true, false)), None);
        // Switching from A to B: A's status is still current while B connects.
        join.joining(target, b);
        assert_eq!(join.connected(&status(Some(a), true, false)), None);
        assert_eq!(join.connected(&status(None, false, false)), None);
        assert_eq!(join.connected(&status(Some(b), false, false)), None);
        assert_eq!(join.connected(&status(Some(b), true, false)), Some(target));
        // Reconnects and restarts in the same call stay silent.
        assert_eq!(join.connected(&status(Some(b), false, true)), None);
        assert_eq!(join.connected(&status(Some(b), true, true)), None);
        assert_eq!(join.connected(&status(Some(b), true, false)), None);
        // A failed join never sounds later.
        join.joining(target, a);
        join.cancel();
        assert_eq!(join.connected(&status(Some(a), true, false)), None);
    }

    #[test]
    fn toggled_event_payload_is_stable() {
        let event = Toggled {
            before: controls(true, true),
            after: controls(false, false),
        };
        let json = serde_json::to_value(event).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"before":{"muted":true,"deafened":true},"after":{"muted":false,"deafened":false}})
        );
        assert_eq!(serde_json::from_value::<Toggled>(json).unwrap(), event);
    }

    #[test]
    fn muted_speech_needs_a_second_of_talking_and_clears_after_silence() {
        let muted = controls(true, false);
        let mut detector = MutedSpeech::default();
        let mut feed = |at: f64, controls: Controls, level: f32| {
            detector.update(at, controls, false, 0.015, 1.0, level)
        };
        assert!(!feed(0.0, muted, 0.3));
        assert!(!feed(500.0, muted, 0.3));
        // One quiet poll between words does not restart the second.
        assert!(!feed(750.0, muted, 0.001));
        assert!(feed(1000.0, muted, 0.3));
        assert!(feed(1500.0, muted, 0.001));
        assert!(!feed(2300.0, muted, 0.001), "cleared after silence");
        assert!(!feed(2400.0, muted, 0.3), "a new second starts");
        assert!(!feed(2900.0, muted, 0.3));
        assert!(feed(3400.0, muted, 0.3));
        assert!(
            !feed(3500.0, controls(false, false), 0.3),
            "unmuting clears it"
        );
        assert!(!feed(4600.0, controls(false, true), 0.3));
        assert!(!feed(5100.0, controls(false, true), 0.3));
        assert!(
            feed(5600.0, controls(false, true), 0.3),
            "deafened counts as muted"
        );
        // A long gap (overlay hidden) never joins two separate loud moments.
        assert!(!feed(60_000.0, muted, 0.3));
    }

    #[test]
    fn clicks_typing_and_push_to_talk_do_not_count_as_talking() {
        let muted = controls(true, false);
        // Two separate spikes a second apart, at the dock's 500 ms polls.
        let mut detector = MutedSpeech::default();
        let spikes = [(0.0, 0.3), (500.0, 0.0), (1000.0, 0.3), (1500.0, 0.0)];
        assert!(
            spikes
                .iter()
                .all(|(at, level)| !detector.update(*at, muted, false, 0.015, 1.0, *level))
        );
        // The trade-off for tolerating a missed poll: a steady loud/quiet
        // pattern for two seconds (three loud of five) does count as talking.
        assert!(detector.update(2000.0, muted, false, 0.015, 1.0, 0.3));
        // Keystrokes caught by every third 100 ms overlay sample.
        let mut detector = MutedSpeech::default();
        assert!((0..30).all(|n| {
            let level = if n % 3 == 0 { 0.3 } else { 0.0 };
            !detector.update(f64::from(n) * 100.0, muted, false, 0.015, 1.0, level)
        }));
        // Speech with one missed dock poll still shows it by 1.5 s.
        let mut detector = MutedSpeech::default();
        let speech = [(0.0, 0.3), (500.0, 0.0), (1000.0, 0.3), (1600.0, 0.3)];
        let shown: Vec<bool> = speech
            .iter()
            .map(|(at, level)| detector.update(*at, muted, false, 0.015, 1.0, *level))
            .collect();
        assert_eq!(shown, [false, false, false, true]);
        // Push-to-talk users talk to the room without holding the key.
        let mut detector = MutedSpeech::default();
        assert!((0..30).all(|n| !detector.update(
            f64::from(n) * 100.0,
            muted,
            true,
            0.015,
            1.0,
            0.3
        )));
    }

    #[test]
    fn muted_speech_uses_boost_threshold_and_a_noise_floor() {
        let muted = controls(true, false);
        let held = |threshold: f32, gain: f32, level: f32| {
            let mut detector = MutedSpeech::default();
            [0.0, 500.0, 1000.0]
                .into_iter()
                .map(|at| detector.update(at, muted, false, threshold, gain, level))
                .last()
                .unwrap()
        };
        assert!(held(0.05, 1.0, 0.06));
        assert!(!held(0.05, 1.0, 0.04));
        assert!(held(0.05, 4.0, 0.02), "the boost lifts quiet microphones");
        assert!(!held(0.001, 1.0, 0.01), "room noise below the floor");
        assert!(!held(0.05, 1.0, f32::NAN));
    }
}
