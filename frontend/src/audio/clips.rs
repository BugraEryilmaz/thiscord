//! Soundboard clips: immutable PCM handed to the device callback through a
//! fixed-capacity SPSC queue. Finished clips return through a second queue so
//! their memory is always released on the control worker, never in the callback.
//! Each queued clip carries its own gain (the player's per-person soundboard level).
//! A clip is only accepted while a mixing slot is free, so every accepted clip
//! starts at the next device callback and "who is playing" stays accurate.
use ringbuf::{HeapCons, HeapProd, HeapRb, traits::*};
use std::sync::Arc;

pub type Clip = Arc<[i16]>;
/// Overlapping sounds mixed at once; a sound requested while all are busy is
/// dropped rather than played late.
const ACTIVE: usize = 4;
/// Hand-off to the callback; never holds more than the free slots.
const QUEUED: usize = ACTIVE;
/// Every clip in flight can be retired before the control worker drains.
const RETIRED: usize = ACTIVE + QUEUED;

/// Per-person soundboard levels are 0–200%; zero is never queued.
pub const MAX_GAIN: f32 = 2.0;

pub struct Sender {
    queue: HeapProd<(Clip, f32)>,
    retired: HeapCons<Clip>,
    /// Accepted clips not yet returned: queued, playing or finished in the callback.
    in_flight: usize,
}

pub(super) struct Player {
    queue: HeapCons<(Clip, f32)>,
    retired: HeapProd<Clip>,
    active: [Option<(Clip, usize, f32)>; ACTIVE],
}

pub(super) fn channel() -> (Sender, Player) {
    let (queue, incoming) = HeapRb::<(Clip, f32)>::new(QUEUED).split();
    let (retired, returned) = HeapRb::<Clip>::new(RETIRED).split();
    (
        Sender {
            queue,
            retired: returned,
            in_flight: 0,
        },
        Player {
            queue: incoming,
            retired,
            active: Default::default(),
        },
    )
}

impl Sender {
    /// Control worker only. Returns true when the clip starts at the next device
    /// callback; false when all mixing slots are busy or nothing is audible.
    pub fn play(&mut self, clip: Clip, gain: f32) -> bool {
        while self.retired.try_pop().is_some() {
            self.in_flight = self.in_flight.saturating_sub(1);
        }
        let accepted = gain.is_finite()
            && gain > 0.0
            && gain <= MAX_GAIN
            && !clip.is_empty()
            && self.in_flight < ACTIVE
            && self.queue.try_push((clip, gain)).is_ok();
        self.in_flight += usize::from(accepted);
        accepted
    }
}

impl Player {
    /// Once per callback: admit queued clips, or retire everything while deafened.
    pub fn begin(&mut self, deafened: bool) {
        for slot in &mut self.active {
            let finished = slot
                .as_ref()
                .is_some_and(|(clip, position, _)| deafened || *position >= clip.len());
            if finished && let Some((clip, _, _)) = slot.take() {
                // RETIRED covers every clip in flight; on overflow keep it parked.
                if let Err(clip) = self.retired.try_push(clip) {
                    let end = clip.len();
                    *slot = Some((clip, end, 0.0));
                }
            }
        }
        for slot in &mut self.active {
            if slot.is_some() {
                continue;
            }
            let Some((clip, gain)) = self.queue.try_pop() else {
                break;
            };
            if deafened {
                if let Err(clip) = self.retired.try_push(clip) {
                    let end = clip.len();
                    *slot = Some((clip, end, 0.0));
                }
            } else {
                *slot = Some((clip, 0, gain));
            }
        }
    }

    pub fn next(&mut self) -> f32 {
        let mut mix = 0.0;
        for (clip, position, gain) in self.active.iter_mut().flatten() {
            if let Some(sample) = clip.get(*position) {
                mix += f32::from(*sample) / 32768.0 * *gain;
                *position += 1;
            }
        }
        mix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_overlap_finish_and_return_to_the_sender() {
        let (mut sender, mut player) = channel();
        let clip: Clip = vec![16_384; 3].into();
        assert!(sender.play(clip.clone(), 1.0));
        assert!(sender.play(clip.clone(), 1.0));
        player.begin(false);
        assert_eq!(Arc::strong_count(&clip), 3);
        let samples: Vec<f32> = (0..4).map(|_| player.next()).collect();
        assert_eq!(samples, [1.0, 1.0, 1.0, 0.0]);
        player.begin(false);
        // Retired clips are still referenced until the sender drains them.
        assert_eq!(Arc::strong_count(&clip), 3);
        assert!(sender.play(clip.clone(), 1.0));
        assert_eq!(Arc::strong_count(&clip), 2);
        assert!(!sender.play(Vec::new().into(), 1.0));
        for gain in [0.0, -1.0, MAX_GAIN + 0.1, f32::NAN] {
            assert!(!sender.play(clip.clone(), gain));
        }
    }

    #[test]
    fn overlap_is_bounded_and_deafen_discards_without_dropping_in_callback() {
        let (mut sender, mut player) = channel();
        let clip: Clip = vec![1_000; 100].into();
        for _ in 0..ACTIVE {
            assert!(sender.play(clip.clone(), 1.0));
        }
        // A fifth sound while four are in flight would start late: dropped.
        assert!(!sender.play(clip.clone(), 1.0));
        player.begin(false);
        assert!(player.next() > 0.0);
        assert!(!sender.play(clip.clone(), 1.0));
        player.begin(true);
        assert_eq!(player.next(), 0.0);
        // All four went through the player; none was dropped in the callback.
        assert_eq!(Arc::strong_count(&clip), 1 + ACTIVE);
        assert!(sender.play(clip.clone(), 1.0));
        assert_eq!(Arc::strong_count(&clip), 2);
        // An accepted clip is mixed at the very next callback.
        player.begin(false);
        assert!(player.next() > 0.0);
    }

    #[test]
    fn a_finished_clip_frees_its_slot_for_the_next_sound() {
        let (mut sender, mut player) = channel();
        let short: Clip = vec![1_000; 1].into();
        let long: Clip = vec![1_000; 100].into();
        assert!(sender.play(short.clone(), 1.0));
        for _ in 1..ACTIVE {
            assert!(sender.play(long.clone(), 1.0));
        }
        player.begin(false);
        player.next();
        player.next();
        // The short clip finished; it is returned at the next callback.
        assert!(!sender.play(long.clone(), 1.0));
        player.begin(false);
        assert!(sender.play(long.clone(), 1.0));
    }

    #[test]
    fn each_clip_keeps_its_own_gain_while_overlapping() {
        let (mut sender, mut player) = channel();
        let clip: Clip = vec![8_192; 2].into();
        assert!(sender.play(clip.clone(), 0.5));
        assert!(sender.play(clip.clone(), 2.0));
        player.begin(false);
        // 0.25 * 0.5 + 0.25 * 2.0
        assert_eq!(player.next(), 0.625);
    }
}
