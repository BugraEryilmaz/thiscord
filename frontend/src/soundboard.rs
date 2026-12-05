//! Pure soundboard helpers for the desktop and browser clients: who is playing
//! a sound right now (rosters light them up), and trimming a picked file to a
//! clip before upload (docs/soundboard.md).
use thiscord_shared::{AccountId, soundboard::MAX_DURATION_MS};

mod bound;
pub use bound::longest_seconds;

/// Plays started on this device, by start and end time on a monotonic
/// millisecond clock. At most four clips overlap in the mixer; a few more
/// entries cover clips that just ended but are still held for display.
#[derive(Debug, Default)]
pub struct Activity {
    plays: Vec<(AccountId, u64, u64)>,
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
        self.plays
            .retain(|&(_, start, end)| Self::held(start, end) > now);
        if self.plays.len() >= Self::MAX {
            self.plays.remove(0);
        }
        self.plays
            .push((account, now, now.saturating_add(duration)));
    }

    fn held(start: u64, end: u64) -> u64 {
        end.max(start.saturating_add(Self::SHORT_HOLD_MS))
    }

    /// Everyone whose sound is playing at `now` (exact timing), sorted and
    /// without repeats.
    pub fn active(&self, now: u64) -> Vec<AccountId> {
        self.matching(|_, end| end > now)
    }

    /// Like [`Activity::active`], but a short sound stays listed for
    /// [`Activity::SHORT_HOLD_MS`] after it started.
    pub fn shown(&self, now: u64) -> Vec<AccountId> {
        self.matching(|start, end| Self::held(start, end) > now)
    }

    /// Only the minimum display time: sounds shorter than
    /// [`Activity::SHORT_HOLD_MS`], until that long after they started. The
    /// desktop adds this to what its mixer reports playing.
    pub fn held_short(&self, now: u64) -> Vec<AccountId> {
        self.matching(|start, end| {
            end - start < Self::SHORT_HOLD_MS && start + Self::SHORT_HOLD_MS > now
        })
    }

    /// What the browser voice list shows: [`Activity::shown`], or nobody while
    /// deafened. Deafening there only mutes the master bus, so a clip keeps
    /// running silently and is heard (and shown) again after undeafening, but
    /// only until it ends: deafening drops the minimum display time, and a
    /// sound that ended while deafened is forgotten.
    pub fn heard(&mut self, now: u64, deafened: bool) -> Vec<AccountId> {
        if !deafened {
            return self.shown(now);
        }
        self.plays.retain(|&(_, _, end)| end > now);
        for (_, start, end) in &mut self.plays {
            *start = (*start).min(end.saturating_sub(Self::SHORT_HOLD_MS));
        }
        Vec::new()
    }

    fn matching(&self, keep: impl Fn(u64, u64) -> bool) -> Vec<AccountId> {
        let mut active: Vec<_> = self
            .plays
            .iter()
            .filter(|&&(_, start, end)| keep(start, end))
            .map(|(account, _, _)| *account)
            .collect();
        active.sort_unstable();
        active.dedup();
        active
    }

    pub fn clear(&mut self) {
        self.plays.clear();
    }
}

/// Most audio the trimmer lets the WebView decode, in channel-seconds: ten
/// stereo minutes, about 230 MB of 48 kHz float PCM.
pub const MAX_DECODED_CHANNEL_SECONDS: f64 = 1200.0;

/// Whether a recording of `seconds` with `channels` fits the decode budget.
pub fn decodable(seconds: f64, channels: u16) -> bool {
    channels > 0 && seconds * f64::from(channels) <= MAX_DECODED_CHANNEL_SECONDS
}

/// Channel count from a WAV, FLAC, Ogg Vorbis/Opus or MP3 header, without
/// decoding; `None` for anything else. MP3 never carries more than two.
pub fn channels(bytes: &[u8]) -> Option<u16> {
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        let mut at = 12usize;
        while let Some(header) = bytes.get(at..at.checked_add(8)?) {
            let size = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
            if &header[..4] == b"fmt " {
                let format = bytes.get(at + 8..at + 12)?;
                return Some(u16::from_le_bytes([format[2], format[3]]));
            }
            at = at
                .checked_add(8)?
                .checked_add(size)?
                .checked_add(size & 1)?;
        }
        return None;
    }
    if bytes.starts_with(b"fLaC") {
        // STREAMINFO is always the first block: channels - 1 in bits 3..1 of byte 12.
        let info = bytes.get(8..42)?;
        return Some(u16::from((info[12] >> 1) & 0x07) + 1);
    }
    if bytes.starts_with(b"OggS") {
        let head = &bytes[..bytes.len().min(4096)];
        let find = |magic: &[u8]| head.windows(magic.len()).position(|w| w == magic);
        if let Some(at) = find(b"\x01vorbis") {
            return head.get(at + 11).map(|c| u16::from(*c));
        }
        return find(b"OpusHead").and_then(|at| head.get(at + 9).map(|c| u16::from(*c)));
    }
    let mp3 = bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0);
    mp3.then_some(2)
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

    /// Ends the clip at `end`, kept between `MIN_CLIP_MS` (where the file allows)
    /// and `MAX_DURATION_MS` after its start.
    pub fn ending_at(self, end: u32, duration: u32) -> Self {
        let longest = (self.start + MAX_DURATION_MS).min(duration);
        let shortest = (self.start + MIN_CLIP_MS).min(longest);
        Self {
            start: self.start,
            end: end.clamp(shortest, longest),
        }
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

/// `1.5 s` style label for a millisecond position.
pub fn seconds(ms: u32) -> String {
    format!("{:.1} s", f64::from(ms) / 1000.0)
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
        // The desktop's minimum display time covers only the short sound.
        activity.play(id(3), 2_400, 300);
        assert_eq!(activity.held_short(2_500), vec![id(3)]);
        assert_eq!(activity.held_short(2_900), vec![]);
    }

    #[test]
    fn channel_counts_are_read_from_headers_without_decoding() {
        let mut wav = b"RIFF\0\0\0\0WAVEJUNK\x03\0\0\0abc\0fmt \x10\0\0\0\x01\0\x06\0".to_vec();
        wav.extend([0; 12]);
        assert_eq!(channels(&wav), Some(6));
        let mut flac = b"fLaC\0\0\0\x22".to_vec();
        let mut info = [0u8; 34];
        info[12] = 0b0000_0010; // two channels
        flac.extend(info);
        assert_eq!(channels(&flac), Some(2));
        let mut ogg = b"OggS".to_vec();
        ogg.extend([0; 24]);
        ogg.extend(b"\x01vorbis\0\0\0\0\x01");
        assert_eq!(channels(&ogg), Some(1));
        assert_eq!(channels(b"ID3\x04"), Some(2));
        assert_eq!(channels(b"\xff\xfb\x90"), Some(2));
        assert_eq!(channels(b"ftypM4A "), None);
        assert_eq!(channels(b"RIFF\0\0\0\0WAVEfmt \xff\xff\xff\xff"), None);
        // Ten stereo minutes is the budget; a 10-minute 6-channel file is not.
        assert!(decodable(600.0, 2));
        assert!(decodable(1200.0, 1));
        assert!(!decodable(600.0, 6));
        assert!(!decodable(1.0, 0));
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
        assert_eq!(seconds(3_040), "3.0 s");
    }
}
