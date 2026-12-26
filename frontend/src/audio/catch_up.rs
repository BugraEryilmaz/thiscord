//! Shortens decoded speech without changing its pitch, so playback that fell
//! behind after an interruption can catch up. Runs on the worker, one packet at
//! a time, and every packet still begins and ends with its own samples: the
//! sound stays continuous whichever packets are shortened.
use super::mixer::FRAME;

/// Shortest repetition removed: 2.5 ms, a pitch of 400 Hz.
const MIN_CUT: usize = 120;
/// Longest cut, 15 ms: a pitch of 67 Hz. The rest of the packet blends over it.
const MAX_CUT: usize = 720;
/// What remains of a packet at least.
pub(super) const MIN_OUTPUT: usize = FRAME - MAX_CUT;
/// Blend over a cut in a pause.
const PAUSE_BLEND: usize = 240;
/// Packets of a pause that play in full: stops within words are this short.
const PAUSE_KEPT: u8 = 3;
/// A pause is this quiet compared with recent speech (-30 dB), or quieter than
/// this in any case (-66 dBFS).
const PAUSE_LEVEL: f32 = 0.0316;
const SILENCE: f32 = 0.0005;
/// How alike two stretches must be before one is removed. Hiss and onsets are
/// not, and play at their normal speed.
const ALIKE: f32 = 0.6;
/// Decimation of the coarse search.
const COARSE: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Allowance {
    /// Samples that may be left out of a pause.
    pub pause: usize,
    /// 1.0 is normal speed.
    pub speed: f32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Removed {
    pub pause: usize,
    pub speed: usize,
}

/// Silence where a guess would be, with short fades so neither edge clicks.
#[derive(Default)]
pub(super) struct Blank(bool);
impl Blank {
    pub fn apply(&mut self, pcm: &mut [f32; FRAME], blank: bool) {
        let before = std::mem::replace(&mut self.0, blank);
        if !before && !blank {
            return;
        }
        let [from, to] = [before, blank].map(|blank| if blank { 0.0 } else { 1.0 });
        for (i, sample) in pcm.iter_mut().enumerate() {
            let weight = ((i + 1) as f32 / PAUSE_BLEND as f32).min(1.0);
            *sample *= from + (to - from) * weight;
        }
    }
}

#[derive(Default)]
pub(super) struct CatchUp {
    /// Recent speech level, falling by about 2 dB per second.
    level: f32,
    quiet: u8,
    /// Samples still to remove at the wanted speed; negative after a long cut.
    owed: f32,
}

impl CatchUp {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Shortens one decoded packet in place. `pcm[..FRAME - removed]` remains.
    pub fn process(&mut self, pcm: &mut [f32; FRAME], allowance: Allowance) -> Removed {
        let rms = (pcm.iter().map(|v| v * v).sum::<f32>() / FRAME as f32).sqrt();
        if !rms.is_finite() {
            return Removed::default();
        }
        self.level = rms.max(self.level * 0.995);
        self.quiet = if rms < SILENCE.max(self.level * PAUSE_LEVEL) {
            self.quiet.saturating_add(1)
        } else {
            0
        };
        if self.quiet > PAUSE_KEPT && allowance.pause >= MIN_CUT {
            let removed = allowance.pause.min(MAX_CUT);
            cut(pcm, removed, PAUSE_BLEND);
            return Removed {
                pause: removed,
                speed: 0,
            };
        }
        if allowance.speed.is_nan() || allowance.speed <= 1.0 {
            self.owed = 0.0;
            return Removed::default();
        }
        // Whole periods are removed, so the speed holds on average. Speech that
        // could not be shortened is made up for within bounds.
        self.owed = (self.owed + FRAME as f32 * (1.0 - 1.0 / allowance.speed)).min(480.0);
        if self.owed <= 0.0 {
            return Removed::default();
        }
        // Nothing repeats in faint noise, and nothing is heard of a cut there.
        let faint = (self.quiet > 0).then_some(PAUSE_BLEND);
        let Some(removed) = period(pcm).or(faint) else {
            return Removed::default();
        };
        self.owed -= removed as f32;
        cut(pcm, removed, removed.min(FRAME - removed));
        Removed {
            pause: 0,
            speed: removed,
        }
    }
}

/// Removes `removed` samples by blending the start of the packet into what
/// follows them.
fn cut(pcm: &mut [f32; FRAME], removed: usize, blend: usize) {
    debug_assert!(removed + blend <= FRAME);
    for i in 0..blend {
        let weight = (i as f32 + 0.5) / blend as f32;
        pcm[i] += (pcm[removed + i] - pcm[i]) * weight;
    }
    pcm.copy_within(removed + blend.., blend);
}

/// The distance after which the start of the packet repeats itself best.
fn period(pcm: &[f32; FRAME]) -> Option<usize> {
    let coarse: [f32; FRAME / COARSE] =
        std::array::from_fn(|i| pcm[i * COARSE..(i + 1) * COARSE].iter().sum());
    let best = |samples: &[f32], lags: std::ops::RangeInclusive<usize>| {
        lags.map(|lag| (lag, likeness(samples, lag)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    };
    let (lag, _) = best(&coarse, MIN_CUT / COARSE..=MAX_CUT / COARSE)?;
    let near = lag * COARSE;
    let (lag, alike) = best(
        pcm,
        near.saturating_sub(COARSE).max(MIN_CUT)..=(near + COARSE).min(MAX_CUT),
    )?;
    (alike >= ALIKE).then_some(lag)
}

/// Normalized correlation of the start of `samples` with itself `lag` later.
fn likeness(samples: &[f32], lag: usize) -> f32 {
    let window = (samples.len() / 2).min(samples.len() - lag);
    let (mut product, mut left, mut right) = (0.0, 1e-9, 1e-9);
    for (a, b) in samples[..window].iter().zip(&samples[lag..]) {
        product += a * b;
        left += a * a;
        right += b * b;
    }
    product / f32::sqrt(left * right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{fixture, mixer::RATE};

    const FAST: Allowance = Allowance {
        pause: 0,
        speed: 1.2,
    };
    const BEHIND: Allowance = Allowance {
        pause: 48_000,
        speed: 1.0,
    };

    fn run(samples: &[f32], allowance: Allowance) -> (Vec<f32>, Removed) {
        let mut catch_up = CatchUp::default();
        let mut output = Vec::new();
        let mut total = Removed::default();
        for frame in samples.as_chunks::<FRAME>().0 {
            let mut pcm = *frame;
            let removed = catch_up.process(&mut pcm, allowance);
            let kept = FRAME - removed.pause - removed.speed;
            assert!(kept >= MIN_OUTPUT);
            assert!(pcm[..kept].iter().all(|v| v.is_finite()));
            output.extend_from_slice(&pcm[..kept]);
            total.pause += removed.pause;
            total.speed += removed.speed;
        }
        (output, total)
    }
    fn tone(hz: f32) -> Vec<f32> {
        (0..RATE as usize * 2)
            .map(|i| {
                let phase = i as f32 * std::f32::consts::TAU * hz / RATE as f32;
                (phase.sin() + 0.5 * (2.0 * phase).sin()) * 0.2
            })
            .collect()
    }
    fn rising_edges(samples: &[f32]) -> usize {
        // Hysteresis, so the harmonic does not count.
        let mut high = false;
        samples
            .iter()
            .filter(|v| {
                let was = high;
                high = if high { **v > -0.1 } else { **v > 0.15 };
                high && !was
            })
            .count()
    }

    #[test]
    fn faster_playback_keeps_the_pitch_and_the_waveform_continuous() {
        for hz in [80.0, 120.0, 217.0, 310.0] {
            let input = tone(hz);
            let (output, removed) = run(&input, FAST);
            let speed = input.len() as f32 / output.len() as f32;
            let pitch = rising_edges(&output) as f32 * RATE as f32 / output.len() as f32;
            let step = |s: &[f32]| {
                s.windows(2)
                    .map(|w| (w[1] - w[0]).abs())
                    .fold(0.0, f32::max)
            };
            println!("{hz} Hz: speed {speed:.3}, pitch {pitch:.1} Hz");
            assert_eq!(removed.pause, 0);
            assert!((1.17..=1.22).contains(&speed), "{hz}: {speed}");
            assert!((pitch / hz - 1.0).abs() < 0.02, "{hz}: {pitch}");
            assert!(step(&output) < step(&input) * 1.3, "{hz}");
        }
    }

    #[test]
    fn speech_plays_about_a_fifth_faster_and_normal_speed_changes_nothing() {
        let speech = fixture::speech();
        let speech = &speech[..speech.len() / FRAME * FRAME];
        let (output, _) = run(speech, FAST);
        let speed = speech.len() as f32 / output.len() as f32;
        println!("speech speed {speed:.3}");
        assert!((1.12..=1.21).contains(&speed), "{speed}");
        let normal = Allowance {
            pause: 0,
            speed: 1.0,
        };
        assert_eq!(run(speech, normal).0, speech);
        assert_eq!(
            run(
                speech,
                Allowance {
                    speed: f32::NAN,
                    ..normal
                }
            )
            .0,
            speech
        );
    }

    #[test]
    fn a_blank_gap_fades_out_and_in_and_leaves_other_sound_alone() {
        let mut blank = Blank::default();
        let frames = [false, true, true, false, false].map(|gap| {
            let mut pcm = [0.5; FRAME];
            blank.apply(&mut pcm, gap);
            pcm
        });
        let heard = frames.concat();
        assert_eq!(heard[..FRAME], [0.5; FRAME]);
        assert_eq!(
            heard[FRAME + PAUSE_BLEND..FRAME * 3],
            [0.0; FRAME * 2 - PAUSE_BLEND]
        );
        assert_eq!(
            heard[FRAME * 3 + PAUSE_BLEND..],
            [0.5; FRAME * 2 - PAUSE_BLEND]
        );
        assert!(heard.windows(2).all(|w| (w[1] - w[0]).abs() < 0.0025));
    }

    #[test]
    fn hiss_is_not_sped_up() {
        let mut seed = 1u32;
        let hiss: Vec<f32> = (0..RATE)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as f32 / 65536.0 * 0.2 - 0.1
            })
            .collect();
        assert_eq!(run(&hiss, FAST).1, Removed::default());
    }

    #[test]
    fn pauses_shorten_after_their_first_60_ms_and_speech_never_does() {
        let mut input = tone(120.0);
        let speech = input.len();
        // 400 ms of faint room noise, then speech again.
        input.extend((0..FRAME * 20).map(|i| (i as f32 * 0.9).sin() * 0.001));
        input.extend(tone(120.0));
        let (output, removed) = run(&input, BEHIND);
        assert_eq!(removed.speed, 0);
        assert_eq!(removed.pause, 17 * MAX_CUT);
        assert_eq!(output.len(), input.len() - removed.pause);
        assert_eq!(output[..speech], input[..speech]);
        assert_eq!(
            output[output.len() - speech..],
            input[input.len() - speech..]
        );
        // A stop within a word is not a pause.
        let mut word = tone(120.0);
        word[FRAME * 10..FRAME * 13].fill(0.0);
        assert_eq!(run(&word, BEHIND).1, Removed::default());
        // No more is left out than playback is behind.
        let silence = [0.0; FRAME * 10];
        let mut catch_up = CatchUp::default();
        for _ in 0..4 {
            let removed = catch_up.process(
                &mut silence[..FRAME].try_into().unwrap(),
                Allowance {
                    pause: 200,
                    speed: 1.0,
                },
            );
            assert!(removed.pause <= 200);
        }
    }
}
