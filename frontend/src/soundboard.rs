//! Pure soundboard helpers for the desktop and browser clients: who is playing
//! a sound right now (rosters light them up), and trimming a picked file to a
//! clip before upload (docs/soundboard.md).
use thiscord_shared::{AccountId, soundboard::MAX_DURATION_MS};

mod bound;
pub use bound::{Bound, bound};

/// Plays started on this device, on a monotonic millisecond clock: when each
/// ends, and until when it is shown (the end, or later for a short sound's
/// minimum display time). At most four clips overlap in the mixer; a few more
/// entries cover clips that just ended but are still held for display.
#[derive(Debug, Default)]
pub struct Activity {
    plays: Vec<Play>,
}

#[derive(Debug, Clone, Copy)]
struct Play {
    account: AccountId,
    end: u64,
    /// Shown until then: at least `end`; a deafen brings it back to `end`.
    shown_until: u64,
}

impl Activity {
    const MAX: usize = 16;
    /// Presentation hold for rosters that refresh every 500 ms (the main
    /// window's voice list): a sound shorter than this stays lit until this long
    /// after it started, so one refresh always sees it. Longer sounds are
    /// unaffected. The 100 ms overlay uses exact timing ([`Activity::active`]).
    pub const SHORT_HOLD_MS: u64 = 500;

    /// `account`'s sound started playing at `now` and lasts `duration` ms.
    pub fn play(&mut self, account: AccountId, now: u64, duration: u64) {
        self.plays.retain(|play| play.shown_until > now);
        if self.plays.len() >= Self::MAX {
            self.plays.remove(0);
        }
        let end = now.saturating_add(duration);
        self.plays.push(Play {
            account,
            end,
            shown_until: end.max(now.saturating_add(Self::SHORT_HOLD_MS)),
        });
    }

    /// Everyone whose sound is playing at `now` (exact timing), sorted and
    /// without repeats.
    pub fn active(&self, now: u64) -> Vec<AccountId> {
        self.matching(|play| play.end > now)
    }

    /// Like [`Activity::active`], but a short sound stays listed for
    /// [`Activity::SHORT_HOLD_MS`] after it started.
    pub fn shown(&self, now: u64) -> Vec<AccountId> {
        self.matching(|play| play.shown_until > now)
    }

    /// What the browser voice list shows: [`Activity::shown`], or nobody while
    /// deafened. Deafening there only mutes the master bus, so a clip keeps
    /// running silently and is heard (and shown) again after undeafening, but
    /// only until it ends (see [`Activity::deafen`]).
    pub fn heard(&mut self, now: u64, deafened: bool) -> Vec<AccountId> {
        if !deafened {
            return self.shown(now);
        }
        self.deafen(now);
        Vec::new()
    }

    /// The listener is deafened at `now`: the minimum display time is dropped
    /// and sounds that already ended are forgotten. Called whenever the output
    /// is muted for deafening, not only when a roster happens to look.
    pub fn deafen(&mut self, now: u64) {
        self.plays.retain(|play| play.end > now);
        for play in &mut self.plays {
            play.shown_until = play.end;
        }
    }

    fn matching(&self, keep: impl Fn(&Play) -> bool) -> Vec<AccountId> {
        let mut active: Vec<_> = self
            .plays
            .iter()
            .filter(|play| keep(play))
            .map(|play| play.account)
            .collect();
        active.sort_unstable();
        active.dedup();
        active
    }

    pub fn clear(&mut self) {
        self.plays.clear();
    }
}

/// Most float samples the trimmer lets the WebView hold while decoding. A
/// WebView decodes into a buffer at the file's own rate and then resamples it
/// into a second one at the `AudioContext`'s rate, so both count: ten stereo
/// minutes decoded at 48 kHz and kept at 48 kHz, about 460 MB at the peak.
pub const MAX_DECODED_SAMPLES: f64 = 2.0 * 600.0 * 2.0 * 48_000.0;

/// Whether a file with this [`Bound`], decoded for a context at `rate`, fits
/// the decode budget: its frames at the file's own rate plus its length at
/// the context's rate, times its channels.
pub fn decodable(bound: Bound, rate: f32) -> bool {
    bound.channels > 0
        && rate > 0.0
        && (bound.frames + bound.seconds * f64::from(rate)) * f64::from(bound.channels)
            <= MAX_DECODED_SAMPLES
}

/// Shortest clip the trimmer allows.
pub const MIN_CLIP_MS: u32 = 300;

/// The part of a picked file that becomes the sound, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub start: u32,
    pub end: u32,
}

impl Selection {
    /// The first five seconds, or the whole file when it is shorter.
    pub fn initial(duration: u32) -> Self {
        Self {
            start: 0,
            end: duration.min(MAX_DURATION_MS),
        }
    }

    pub fn length(self) -> u32 {
        self.end - self.start
    }

    /// Moves the clip to begin at `start`, keeping its length where the file allows.
    pub fn starting_at(self, start: u32, duration: u32) -> Self {
        let length = self.length().min(duration);
        let start = start.min(duration - length);
        Self {
            start,
            end: start + length,
        }
    }

    /// Begins the clip at `start` (the Start slider): it keeps its length until
    /// it meets the end of the file, then shortens, never below `MIN_CLIP_MS`.
    pub fn beginning_at(self, start: u32, duration: u32) -> Self {
        let start = start.min(duration.saturating_sub(MIN_CLIP_MS));
        Self {
            start,
            end: (start + self.length().max(MIN_CLIP_MS)).min(duration),
        }
    }

    /// Where the clip may end: `MIN_CLIP_MS` (where the file allows) to
    /// `MAX_DURATION_MS` after its start. The End slider's own range.
    pub fn end_range(self, duration: u32) -> (u32, u32) {
        let longest = (self.start + MAX_DURATION_MS).min(duration);
        ((self.start + MIN_CLIP_MS).min(longest), longest)
    }

    /// Ends the clip at `end`, kept within [`Selection::end_range`].
    pub fn ending_at(self, end: u32, duration: u32) -> Self {
        let (shortest, longest) = self.end_range(duration);
        Self {
            start: self.start,
            end: end.clamp(shortest, longest),
        }
    }
}

/// A trim slider's next value for a key: arrows move 100 ms, Page Up/Down
/// 1 s, Home/End to the limits, always within `min..=max`. The sliders take
/// any millisecond (so a limit between 100 ms steps, such as the end of a
/// 7.95 s file, is reachable and the value matches the clip), which makes the
/// browser's own arrow step 1 ms; this keeps keyboard steps useful.
pub fn slider_key(key: &str, value: u32, min: u32, max: u32) -> Option<u32> {
    let next = match key {
        "ArrowLeft" | "ArrowDown" => value.saturating_sub(100),
        "ArrowRight" | "ArrowUp" => value.saturating_add(100),
        "PageDown" => value.saturating_sub(1000),
        "PageUp" => value.saturating_add(1000),
        "Home" => min,
        "End" => max,
        _ => return None,
    };
    Some(next.clamp(min, max.max(min)))
}

/// A dragged trim slider's value: the nearest 100 ms step, or a limit when it
/// is closer than half a step (limits may fall between steps).
pub fn slider_snap(value: u32, min: u32, max: u32) -> u32 {
    let max = max.max(min);
    if value <= min.saturating_add(50) {
        return min;
    }
    if value.saturating_add(50) >= max {
        return max;
    }
    ((value + 50) / 100 * 100).clamp(min, max)
}

/// Decimals that show a millisecond position exactly: one on the 100 ms
/// grid, more for a limit between steps (the end of a 7.95 s file).
pub fn decimals(ms: u32) -> u8 {
    if ms.is_multiple_of(100) {
        1
    } else if ms.is_multiple_of(10) {
        2
    } else {
        3
    }
}

/// Peak level of each of `bars` equal slices, for a waveform picture.
pub fn peaks(samples: &[f32], bars: usize) -> Vec<f32> {
    if bars == 0 {
        return vec![];
    }
    (0..bars)
        .map(|bar| {
            let from = samples.len() * bar / bars;
            let to = (samples.len() * (bar + 1) / bars).max(from);
            samples[from..to]
                .iter()
                .fold(0.0_f32, |peak, s| peak.max(s.abs()))
                .min(1.0)
        })
        .collect()
}

/// Mono 16-bit PCM WAV, the upload format for a trimmed clip.
pub fn wav(samples: &[f32], rate: u32) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> AccountId {
        serde_json::from_value(serde_json::json!(format!(
            "00000000-0000-0000-0000-{n:012}"
        )))
        .unwrap()
    }

    #[test]
    fn activity_lasts_for_the_clip_and_merges_overlaps() {
        let mut activity = Activity::default();
        activity.play(id(2), 1_000, 1_500);
        activity.play(id(1), 1_200, 800);
        activity.play(id(2), 1_400, 900);
        assert_eq!(activity.active(1_300), vec![id(1), id(2)]);
        assert_eq!(activity.active(2_100), vec![id(2)]);
        assert_eq!(activity.active(2_500), vec![]);
    }

    #[test]
    fn short_sounds_are_held_only_for_slow_rosters() {
        let mut activity = Activity::default();
        activity.play(id(3), 1_000, 300);
        // Exact timing ends with the clip.
        assert_eq!(activity.active(1_299), vec![id(3)]);
        assert_eq!(activity.active(1_300), vec![]);
        // A 500 ms roster refresh at any phase still sees it once.
        assert_eq!(activity.shown(1_499), vec![id(3)]);
        assert_eq!(activity.shown(1_500), vec![]);
        // Long sounds are not extended.
        activity.play(id(4), 2_000, 900);
        assert_eq!(activity.shown(2_900), vec![]);
        // Deafened in the browser: nobody, then the still-running clip again.
        assert_eq!(activity.heard(2_500, true), vec![]);
        assert_eq!(activity.heard(2_500, false), vec![id(4)]);
        // A short sound loses its hold once deafened: shown again only while
        // it still plays, and not at all if it ended meanwhile.
        let mut deafened = Activity::default();
        deafened.play(id(5), 3_000, 200);
        deafened.play(id(6), 3_000, 400);
        assert_eq!(deafened.heard(3_300, true), vec![]);
        assert_eq!(deafened.heard(3_350, false), vec![id(6)]);
        assert_eq!(deafened.heard(3_450, false), vec![]);
        // Deafening between two roster refreshes drops the hold too.
        let mut toggled = Activity::default();
        toggled.play(id(7), 4_000, 100);
        toggled.deafen(4_050);
        assert_eq!(toggled.heard(4_200, false), vec![]);
        // Also near the start of the clock (an audio context's time starts at
        // zero): a clip from 25 to 275 ms, deafened at 100 ms, is not shown
        // again after undeafening at 300 ms, though 25 + 500 is later.
        let mut early = Activity::default();
        early.play(id(8), 25, 250);
        early.deafen(100);
        assert_eq!(early.heard(200, false), vec![id(8)]);
        assert_eq!(early.heard(300, false), vec![]);
    }

    #[test]
    fn slider_keys_step_100_ms_and_reach_limits_between_steps() {
        // End of a 7.95 s file with the clip starting at 3 s.
        let (min, max) = (3_300, 7_950);
        assert_eq!(slider_key("ArrowRight", 7_900, min, max), Some(7_950));
        assert_eq!(slider_key("ArrowLeft", 7_950, min, max), Some(7_850));
        assert_eq!(slider_key("PageUp", 7_000, min, max), Some(7_950));
        assert_eq!(slider_key("PageDown", 3_900, min, max), Some(3_300));
        assert_eq!(slider_key("Home", 5_000, min, max), Some(3_300));
        assert_eq!(slider_key("End", 5_000, min, max), Some(7_950));
        assert_eq!(slider_key("ArrowLeft", 0, 0, 7_650), Some(0));
        assert_eq!(slider_key("Tab", 5_000, min, max), None);
        // Dragging lands on 100 ms steps, or on a limit within half a step.
        assert_eq!(slider_snap(7_930, min, max), 7_950);
        assert_eq!(slider_snap(7_880, min, max), 7_900);
        assert_eq!(slider_snap(3_320, min, max), 3_300);
        assert_eq!(slider_snap(5_049, min, max), 5_000);
        // Shown exactly, so the announced value is the clip's end.
        assert_eq!(
            (decimals(7_900), decimals(7_950), decimals(7_953)),
            (1, 2, 3)
        );
    }

    #[test]
    fn the_decode_budget_counts_the_source_and_the_resampled_buffer() {
        let file = |seconds: f64, rate: f64, channels: u16| Bound {
            seconds,
            frames: seconds * rate,
            channels,
        };
        // Ten stereo minutes at 48 kHz, kept at 48 kHz, is the budget.
        assert!(decodable(file(600.0, 48_000.0, 2), 48_000.0));
        assert!(decodable(file(1200.0, 48_000.0, 1), 48_000.0));
        assert!(decodable(file(600.0, 44_100.0, 2), 48_000.0));
        assert!(!decodable(file(600.0, 48_000.0, 6), 48_000.0));
        // A high-rate file decodes into a larger buffer before resampling:
        // five stereo minutes at 192 kHz is over, two and a half are not.
        assert!(!decodable(file(300.0, 192_000.0, 2), 48_000.0));
        assert!(decodable(file(150.0, 192_000.0, 2), 48_000.0));
        // A context that runs faster keeps more samples per second.
        assert!(decodable(file(300.0, 48_000.0, 2), 96_000.0));
        assert!(!decodable(file(600.0, 48_000.0, 2), 96_000.0));
        assert!(!decodable(file(1.0, 48_000.0, 0), 48_000.0));
        assert!(!decodable(file(1.0, 48_000.0, 1), 0.0));
    }

    #[test]
    fn activity_stays_bounded() {
        let mut activity = Activity::default();
        for n in 0..100 {
            activity.play(id(n), 0, 10_000);
        }
        assert_eq!(activity.active(1).len(), Activity::MAX);
        activity.clear();
        assert!(activity.active(1).is_empty());
    }

    #[test]
    fn selection_keeps_five_seconds_inside_the_file() {
        let long = 30_000;
        let first = Selection::initial(long);
        // The End slider offers exactly the ends the selection allows.
        let from_three = Selection {
            start: 3_000,
            end: 8_000,
        };
        assert_eq!(from_three.end_range(long), (3_300, 8_000));
        assert_eq!(from_three.end_range(6_000), (3_300, 6_000));
        assert_eq!(Selection { start: 0, end: 200 }.end_range(200), (200, 200));
        assert_eq!(
            first,
            Selection {
                start: 0,
                end: 5_000
            }
        );
        // Dragging the clip keeps its length and stops at the end of the file.
        assert_eq!(
            first.starting_at(3_000, long),
            Selection {
                start: 3_000,
                end: 8_000
            }
        );
        assert_eq!(
            first.starting_at(29_000, long),
            Selection {
                start: 25_000,
                end: 30_000
            }
        );
        // The Start slider follows the requested value and shortens the clip at
        // the end of the file instead of snapping back.
        assert_eq!(
            first.beginning_at(3_000, long),
            Selection {
                start: 3_000,
                end: 8_000
            }
        );
        assert_eq!(
            Selection::initial(6_000).beginning_at(2_000, 6_000),
            Selection {
                start: 2_000,
                end: 6_000
            }
        );
        assert_eq!(first.beginning_at(29_900, long).start, long - MIN_CLIP_MS);
        assert_eq!(first.beginning_at(29_900, long).end, long);
        // The end stays within 0.3–5 s after the start.
        let moved = first.starting_at(3_000, long);
        assert_eq!(moved.ending_at(20_000, long).end, 8_000);
        assert_eq!(moved.ending_at(3_100, long).end, 3_000 + MIN_CLIP_MS);
        assert_eq!(moved.ending_at(6_500, long).length(), 3_500);
        // Short files are used whole and cannot grow.
        let short = Selection::initial(1_200);
        assert_eq!(
            short,
            Selection {
                start: 0,
                end: 1_200
            }
        );
        assert_eq!(short.starting_at(900, 1_200), short);
        assert_eq!(short.ending_at(5_000, 1_200).end, 1_200);
        // A file shorter than the minimum still has a valid clip.
        assert_eq!(Selection::initial(200).ending_at(0, 200).end, 200);
    }

    #[test]
    fn peaks_cover_every_sample() {
        let samples = [0.1, -0.9, 0.2, 0.3, -0.4, 0.0];
        assert_eq!(peaks(&samples, 3), vec![0.9, 0.3, 0.4]);
        assert_eq!(peaks(&samples, 0), Vec::<f32>::new());
        assert_eq!(peaks(&[], 2), vec![0.0, 0.0]);
    }

    #[test]
    fn wav_is_mono_16_bit_pcm() {
        let bytes = wav(&[0.0, 1.0, -1.0, 2.0], 48_000);
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            48_000
        );
        assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 1);
        let samples: Vec<i16> = bytes[44..]
            .chunks(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(samples, vec![0, i16::MAX, -i16::MAX, i16::MAX]);
    }
}
