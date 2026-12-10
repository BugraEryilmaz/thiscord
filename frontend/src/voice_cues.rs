//! Local confirmation cues for your own mute and deafen toggles (docs/audio.md).
//! The WebView renders a cue when it plays it; nothing here runs in an audio callback.
use serde::{Deserialize, Serialize};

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
}
