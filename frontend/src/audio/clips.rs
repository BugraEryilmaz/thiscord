//! Soundboard clips: immutable PCM handed to the device callback through a
//! fixed-capacity SPSC queue. Finished clips return through a second queue so
//! their memory is always released on the control worker, never in the callback.
//! Each queued clip carries its own gain (the player's per-person soundboard level).
//! A clip is only accepted while a mixing slot is free, so every accepted clip
//! starts at the next device callback. The callback also publishes which clip
//! each slot is mixing and which clips it started recently ([`Playing`]), so
//! "who is playing" follows the mixer.
use ringbuf::{HeapCons, HeapProd, HeapRb, traits::*};
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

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

/// Clips started recently, for readers that poll less often than a short clip
/// lasts. Overlapping plays are rate-limited, so this covers several polls.
const RECENT: usize = 16;

/// What the device callback publishes, with plain atomic stores (no locks,
/// allocation or waiting); anyone may read it. Tags are unique for the process,
/// so a reader holding an older output's slots never mistakes one clip for
/// another; 0 means none.
#[derive(Default)]
pub struct Slots {
    /// The clip each mixing slot is playing.
    mixing: [AtomicU64; ACTIVE],
    /// Clips the callback actually started (admitted while not deafened), most
    /// recent last, cleared when the listener deafens or the output closes.
    started: [AtomicU64; RECENT],
    next: AtomicUsize,
}
pub type Playing = Arc<Slots>;

/// Handed to `Command::Soundboard`'s `started` once a clip is accepted: its
/// tag, and the slots that show it while the mixer plays it.
pub struct Started {
    pub tag: u64,
    pub playing: Playing,
}

/// Tags of the clips being mixed right now.
pub fn tags(playing: &Playing) -> Vec<u64> {
    playing
        .mixing
        .iter()
        .map(|slot| slot.load(Ordering::Acquire))
        .filter(|tag| *tag != 0)
        .collect()
}

/// Whether the mixer started the clip `tag` (it may have ended since), and the
/// listener has not deafened and the output not closed since.
pub fn started(playing: &Playing, tag: u64) -> bool {
    tag != 0
        && playing
            .started
            .iter()
            .any(|slot| slot.load(Ordering::Acquire) == tag)
}

impl Slots {
    fn forget(&self) {
        for slot in self.mixing.iter().chain(&self.started) {
            slot.store(0, Ordering::Release);
        }
    }
}

pub struct Sender {
    queue: HeapProd<(Clip, f32, u64)>,
    retired: HeapCons<Clip>,
    /// Accepted clips not yet returned: queued, playing or finished in the callback.
    in_flight: usize,
    playing: Playing,
}

pub(super) struct Player {
    queue: HeapCons<(Clip, f32, u64)>,
    retired: HeapProd<Clip>,
    active: [Option<(Clip, usize, f32)>; ACTIVE],
    playing: Playing,
    deafened: bool,
}

pub(super) fn channel() -> (Sender, Player) {
    let (queue, incoming) = HeapRb::<(Clip, f32, u64)>::new(QUEUED).split();
    let (retired, returned) = HeapRb::<Clip>::new(RETIRED).split();
    let playing: Playing = Arc::new(Default::default());
    (
        Sender {
            queue,
            retired: returned,
            in_flight: 0,
            playing: playing.clone(),
        },
        Player {
            queue: incoming,
            retired,
            active: Default::default(),
            playing,
            deafened: false,
        },
    )
}

impl Sender {
    /// Control worker only. Returns the clip's tag when it starts at the next
    /// device callback; `None` when all mixing slots are busy or nothing is
    /// audible.
    pub fn play(&mut self, clip: Clip, gain: f32) -> Option<u64> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        while self.retired.try_pop().is_some() {
            self.in_flight = self.in_flight.saturating_sub(1);
        }
        let tag = NEXT.fetch_add(1, Ordering::Relaxed);
        let accepted = gain.is_finite()
            && gain > 0.0
            && gain <= MAX_GAIN
            && !clip.is_empty()
            && self.in_flight < ACTIVE
            && self.queue.try_push((clip, gain, tag)).is_ok();
        self.in_flight += usize::from(accepted);
        accepted.then_some(tag)
    }
    /// The slots the device callback publishes for this output.
    pub fn playing(&self) -> Playing {
        self.playing.clone()
    }
}

impl Player {
    /// Once per callback: admit queued clips, or retire everything while deafened.
    pub fn begin(&mut self, deafened: bool) {
        if deafened && !self.deafened {
            // Nothing heard before deafening is shown as playing any more.
            self.playing.forget();
        }
        self.deafened = deafened;
        for (slot, shown) in self.active.iter_mut().zip(self.playing.mixing.iter()) {
            let finished = slot
                .as_ref()
                .is_some_and(|(clip, position, _)| deafened || *position >= clip.len());
            if finished && let Some((clip, _, _)) = slot.take() {
                shown.store(0, Ordering::Release);
                // RETIRED covers every clip in flight; on overflow keep it parked.
                if let Err(clip) = self.retired.try_push(clip) {
                    let end = clip.len();
                    *slot = Some((clip, end, 0.0));
                }
            }
        }
        for (slot, shown) in self.active.iter_mut().zip(self.playing.mixing.iter()) {
            if slot.is_some() {
                continue;
            }
            let Some((clip, gain, tag)) = self.queue.try_pop() else {
                break;
            };
            if deafened {
                if let Err(clip) = self.retired.try_push(clip) {
                    let end = clip.len();
                    *slot = Some((clip, end, 0.0));
                }
            } else {
                shown.store(tag, Ordering::Release);
                let next = self.playing.next.load(Ordering::Relaxed);
                self.playing.started[next % RECENT].store(tag, Ordering::Release);
                self.playing
                    .next
                    .store(next.wrapping_add(1), Ordering::Relaxed);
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

impl Drop for Player {
    /// A closed output (device change, leaving the call) plays nothing more.
    fn drop(&mut self) {
        self.playing.forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_overlap_finish_and_return_to_the_sender() {
        let (mut sender, mut player) = channel();
        let clip: Clip = vec![16_384; 3].into();
        assert!(sender.play(clip.clone(), 1.0).is_some());
        assert!(sender.play(clip.clone(), 1.0).is_some());
        player.begin(false);
        assert_eq!(Arc::strong_count(&clip), 3);
        let samples: Vec<f32> = (0..4).map(|_| player.next()).collect();
        assert_eq!(samples, [1.0, 1.0, 1.0, 0.0]);
        player.begin(false);
        // Retired clips are still referenced until the sender drains them.
        assert_eq!(Arc::strong_count(&clip), 3);
        assert!(sender.play(clip.clone(), 1.0).is_some());
        assert_eq!(Arc::strong_count(&clip), 2);
        assert!(sender.play(Vec::new().into(), 1.0).is_none());
        for gain in [0.0, -1.0, MAX_GAIN + 0.1, f32::NAN] {
            assert!(sender.play(clip.clone(), gain).is_none());
        }
    }

    #[test]
    fn overlap_is_bounded_and_deafen_discards_without_dropping_in_callback() {
        let (mut sender, mut player) = channel();
        let clip: Clip = vec![1_000; 100].into();
        for _ in 0..ACTIVE {
            assert!(sender.play(clip.clone(), 1.0).is_some());
        }
        // A fifth sound while four are in flight would start late: dropped.
        assert!(sender.play(clip.clone(), 1.0).is_none());
        player.begin(false);
        assert!(player.next() > 0.0);
        assert!(sender.play(clip.clone(), 1.0).is_none());
        player.begin(true);
        assert_eq!(player.next(), 0.0);
        // All four went through the player; none was dropped in the callback.
        assert_eq!(Arc::strong_count(&clip), 1 + ACTIVE);
        assert!(sender.play(clip.clone(), 1.0).is_some());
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
        assert!(sender.play(short.clone(), 1.0).is_some());
        for _ in 1..ACTIVE {
            assert!(sender.play(long.clone(), 1.0).is_some());
        }
        player.begin(false);
        player.next();
        player.next();
        // The short clip finished; it is returned at the next callback.
        assert!(sender.play(long.clone(), 1.0).is_none());
        player.begin(false);
        assert!(sender.play(long.clone(), 1.0).is_some());
    }

    #[test]
    fn each_clip_keeps_its_own_gain_while_overlapping() {
        let (mut sender, mut player) = channel();
        let clip: Clip = vec![8_192; 2].into();
        assert!(sender.play(clip.clone(), 0.5).is_some());
        assert!(sender.play(clip.clone(), 2.0).is_some());
        player.begin(false);
        // 0.25 * 0.5 + 0.25 * 2.0
        assert_eq!(player.next(), 0.625);
    }

    #[test]
    fn slots_show_a_clip_from_its_first_callback_until_it_ends_or_deafens() {
        let (mut sender, mut player) = channel();
        let playing = sender.playing();
        let clip: Clip = vec![1_000; 2].into();
        let first = sender.play(clip.clone(), 1.0).unwrap();
        // Accepted but not yet mixed: nothing shows.
        assert!(tags(&playing).is_empty());
        player.begin(false);
        assert_eq!(tags(&playing), [first]);
        player.next();
        player.next();
        // Played out; cleared at the next callback.
        player.begin(false);
        assert!(tags(&playing).is_empty());
        let second = sender.play(clip.clone(), 1.0).unwrap();
        assert_ne!(first, second);
        player.begin(false);
        assert_eq!(tags(&playing), [second]);
        player.begin(true);
        assert!(tags(&playing).is_empty());
        // A closed output shows nothing.
        let third = sender.play(clip, 1.0).unwrap();
        player.begin(false);
        assert_eq!(tags(&playing), [third]);
        drop(player);
        assert!(tags(&playing).is_empty());
        assert!(!started(&playing, third));
    }

    #[test]
    fn started_clips_are_remembered_until_deafen_and_discarded_ones_never_are() {
        let (mut sender, mut player) = channel();
        let playing = sender.playing();
        let clip: Clip = vec![1_000; 1].into();
        let short = sender.play(clip.clone(), 1.0).unwrap();
        // Accepted is not started.
        assert!(!started(&playing, short));
        player.begin(false);
        player.next();
        player.begin(false);
        // Ended before anyone looked: still known to have started.
        assert!(tags(&playing).is_empty());
        assert!(started(&playing, short));
        // A clip accepted while the listener deafens is discarded unplayed.
        let discarded = sender.play(clip.clone(), 1.0).unwrap();
        player.begin(true);
        assert!(!started(&playing, discarded));
        // Deafening also forgets what was started before.
        assert!(!started(&playing, short));
        player.begin(false);
        let later = sender.play(clip, 1.0).unwrap();
        player.begin(false);
        assert!(started(&playing, later));
        assert!(!started(&playing, 0));
    }
}
