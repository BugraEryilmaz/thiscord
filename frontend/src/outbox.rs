//! When a chat or friends socket writer must send something next. Writers sleep
//! until this says so or until something they watch changes, instead of polling:
//! an idle client wakes only for heartbeats. Times are monotonic milliseconds.

/// Heartbeat interval; servers and readers both expect traffic well within 25 s.
pub const PING_MS: f64 = 10_000.0;
/// Guild typing is sent at most this often while the user keeps typing.
pub const TYPING_MS: f64 = 1_000.0;
/// Private typing expires on the server and is renewed at this interval.
pub const TYPING_RENEW_MS: f64 = 2_000.0;
/// Opening another server first clears the current one. Leaving is announced
/// only if nothing else opens within this time.
pub const LEAVE_MS: f64 = 150.0;
/// The server closes a socket after more than 30 frames in 10 seconds. A burst
/// and this refill stay below it, heartbeats included, and a selection made
/// after the burst waits for one refill at most.
const BURST: f64 = 8.0;
const REFILL_MS: f64 = 550.0;

/// What a writer does now, or how long nothing is due.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step<T> {
    Send(T),
    Wait(f64),
}

/// Limits frames to what the server accepts, however fast selections change.
struct Budget {
    left: f64,
    at: f64,
}
impl Budget {
    fn new(now: f64) -> Self {
        Self {
            left: BURST,
            at: now,
        }
    }
    /// Milliseconds until another frame may be sent (0 when it may go now).
    fn wait(&mut self, now: f64) -> f64 {
        self.left = (self.left + (now - self.at) / REFILL_MS).min(BURST);
        self.at = now;
        ((1.0 - self.left) * REFILL_MS).max(0.0)
    }
    fn spend(&mut self) {
        self.left -= 1.0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatFrame {
    Subscribe,
    Typing,
    Ping,
}

/// Schedule of one chat socket; `S` identifies a subscription.
pub struct ChatOutbox<S> {
    sent: Option<S>,
    wanted: Option<(S, f64)>,
    pinged: f64,
    typed: f64,
    budget: Budget,
}
impl<S: Copy + PartialEq> ChatOutbox<S> {
    /// `initial` is what the server assumes before the first frame: nothing open.
    pub fn new(now: f64, initial: S) -> Self {
        Self {
            sent: Some(initial),
            wanted: None,
            pinged: now,
            typed: f64::NEG_INFINITY,
            budget: Budget::new(now),
        }
    }
    /// `leaving` marks a `wanted` with no server open; `typing` an unsent
    /// keystroke in the open channel. A returned `Send` counts as sent.
    pub fn next(&mut self, now: f64, wanted: S, leaving: bool, typing: bool) -> Step<ChatFrame> {
        let since = match self.wanted {
            Some((previous, since)) if previous == wanted => since,
            _ => {
                self.wanted = Some((wanted, now));
                now
            }
        };
        let due = if leaving { since + LEAVE_MS } else { now };
        let subscribe = (self.sent != Some(wanted)).then_some(due);
        let typing = (typing && subscribe.is_none()).then_some(self.typed + TYPING_MS);
        let mut wait = self.pinged + PING_MS - now;
        for (due, frame) in [
            (subscribe, ChatFrame::Subscribe),
            (typing, ChatFrame::Typing),
            (Some(self.pinged + PING_MS), ChatFrame::Ping),
        ] {
            let Some(due) = due else { continue };
            // Heartbeats are rare: the budget leaves room for them.
            let blocked = if frame == ChatFrame::Ping {
                0.0
            } else {
                self.budget.wait(now)
            };
            let left = (due - now).max(blocked);
            if left > 0.0 {
                wait = wait.min(left);
                continue;
            }
            if frame != ChatFrame::Ping {
                self.budget.spend();
            }
            match frame {
                ChatFrame::Subscribe => self.sent = Some(wanted),
                ChatFrame::Typing => self.typed = now,
                ChatFrame::Ping => self.pinged = now,
            }
            return Step::Send(frame);
        }
        Step::Wait(wait.max(1.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendsFrame {
    Select,
    Typing(bool),
    Activity,
    Ping,
}

/// Schedule of one friends socket; `S` is the open conversation and page.
pub struct FriendsOutbox<S> {
    sent: Option<S>,
    typing: bool,
    typed: f64,
    pinged: f64,
    budget: Budget,
}
impl<S: PartialEq> FriendsOutbox<S> {
    /// `initial` is what the server assumes before the first frame: nothing open.
    pub fn new(now: f64, initial: S) -> Self {
        Self {
            sent: Some(initial),
            typing: false,
            typed: now,
            pinged: now,
            budget: Budget::new(now),
        }
    }
    /// `typing_left` is how long the user still counts as typing (0 or less:
    /// not typing); `activity` whether a changed activity waits to be shared.
    pub fn next(
        &mut self,
        now: f64,
        wanted: S,
        typing_left: f64,
        activity: bool,
    ) -> Step<FriendsFrame> {
        let typing = typing_left > 0.0;
        let ping = self.pinged + PING_MS;
        let blocked = self.budget.wait(now);
        let frame = if blocked <= 0.0 && self.sent.as_ref() != Some(&wanted) {
            self.sent = Some(wanted);
            self.typing = false;
            FriendsFrame::Select
        } else if blocked <= 0.0
            && (self.typing != typing || (typing && now - self.typed >= TYPING_RENEW_MS))
        {
            self.typing = typing;
            self.typed = now;
            FriendsFrame::Typing(typing)
        } else if blocked <= 0.0 && activity {
            FriendsFrame::Activity
        } else if now >= ping {
            self.pinged = now;
            FriendsFrame::Ping
        } else {
            let mut wait = ping - now;
            if blocked > 0.0 {
                wait = wait.min(blocked);
            } else if typing {
                wait = wait
                    .min(typing_left)
                    .min(self.typed + TYPING_RENEW_MS - now);
            }
            return Step::Wait(wait.max(1.0));
        };
        if frame != FriendsFrame::Ping {
            self.budget.spend();
        }
        Step::Send(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a chat writer until `end`, waking only when the outbox asks to or
    /// at the given moments; returns sent frames and the number of wakeups.
    fn run(
        outbox: &mut ChatOutbox<u32>,
        end: f64,
        wakes: &[f64],
        wanted: impl Fn(f64) -> (u32, bool),
        mut typing: impl FnMut(f64) -> bool,
    ) -> (Vec<(f64, ChatFrame)>, usize) {
        let (mut now, mut frames, mut wakeups) = (0.0, vec![], 0);
        while now < end {
            wakeups += 1;
            let (id, leaving) = wanted(now);
            match outbox.next(now, id, leaving, typing(now)) {
                Step::Send(frame) => frames.push((now, frame)),
                Step::Wait(ms) => {
                    let due = now + ms;
                    now = wakes
                        .iter()
                        .copied()
                        .filter(|at| *at > now && *at < due)
                        .fold(due, f64::min);
                }
            }
        }
        (frames, wakeups)
    }

    #[test]
    fn an_idle_minute_wakes_only_for_heartbeats() {
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, wakeups) = run(&mut outbox, 60_000.0, &[], |_| (1, false), |_| false);
        assert_eq!(frames[0], (0.0, ChatFrame::Subscribe));
        assert_eq!(
            frames[1..].iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            [10_000.0, 20_000.0, 30_000.0, 40_000.0, 50_000.0]
        );
        assert!(frames[1..].iter().all(|(_, f)| *f == ChatFrame::Ping));
        // One wakeup per frame plus one to compute each sleep.
        assert!(wakeups <= 12, "{wakeups} wakeups");
    }

    #[test]
    fn a_new_channel_is_requested_the_moment_it_opens() {
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, _) = run(
            &mut outbox,
            2_000.0,
            &[1_234.0],
            |now| (if now < 1_234.0 { 1 } else { 2 }, false),
            |_| false,
        );
        assert_eq!(
            frames,
            [(0.0, ChatFrame::Subscribe), (1_234.0, ChatFrame::Subscribe)]
        );
    }

    #[test]
    fn switching_servers_skips_the_empty_state_but_leaving_is_sent() {
        // Server 1, nothing for 80 ms, then server 2.
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, _) = run(
            &mut outbox,
            3_000.0,
            &[1_000.0, 1_080.0],
            |now| match now {
                n if n < 1_000.0 => (1, false),
                n if n < 1_080.0 => (0, true),
                _ => (2, false),
            },
            |_| false,
        );
        assert_eq!(
            frames,
            [(0.0, ChatFrame::Subscribe), (1_080.0, ChatFrame::Subscribe)]
        );
        // A socket that starts with no server open has nothing to say.
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, _) = run(&mut outbox, 9_000.0, &[], |_| (0, true), |_| false);
        assert_eq!(frames, []);
        // Going home and staying there does unsubscribe.
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, _) = run(
            &mut outbox,
            3_000.0,
            &[1_000.0],
            |now| if now < 1_000.0 { (1, false) } else { (0, true) },
            |_| false,
        );
        assert_eq!(frames[1], (1_000.0 + LEAVE_MS, ChatFrame::Subscribe));
    }

    #[test]
    fn rapid_switching_stays_under_the_server_frame_limit() {
        // A new channel every 50 ms for 30 s: far beyond the server's limit.
        let wakes: Vec<f64> = (0..600).map(|i| f64::from(i) * 50.0).collect();
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, _) = run(
            &mut outbox,
            45_000.0,
            &wakes,
            |now| ((now.min(29_950.0) / 50.0) as u32 + 1, false),
            |_| false,
        );
        for (at, _) in &frames {
            let window = frames
                .iter()
                .filter(|(other, _)| (*at..*at + 10_000.0).contains(other))
                .count();
            assert!(window <= 30, "{window} frames within 10 s");
        }
        // However long the user keeps switching, no request waits long.
        for pair in frames.windows(2).filter(|p| p[1].0 < 30_000.0) {
            assert!(pair[1].0 - pair[0].0 <= REFILL_MS + 50.0, "{pair:?}");
        }
        // The channel finally left open is the last one requested.
        assert_eq!(outbox.sent, Some(600));
    }

    #[test]
    fn typing_is_immediate_then_once_per_second_and_heartbeats_continue() {
        let wakes: Vec<f64> = (0..250).map(|i| f64::from(i) * 100.0).collect();
        let mut outbox = ChatOutbox::new(0.0, 0);
        let (frames, _) = run(
            &mut outbox,
            25_000.0,
            &wakes,
            |_| (1, false),
            |now| now >= 500.0,
        );
        let typed: Vec<f64> = frames
            .iter()
            .filter(|(_, f)| *f == ChatFrame::Typing)
            .map(|(at, _)| *at)
            .collect();
        assert_eq!(typed[..3], [500.0, 1_500.0, 2_500.0]);
        assert_eq!(
            frames.iter().filter(|(_, f)| *f == ChatFrame::Ping).count(),
            2
        );
    }

    #[test]
    fn friends_select_typing_and_activity_follow_their_deadlines() {
        // The list alone needs no request, a conversation open at launch does.
        let mut outbox = FriendsOutbox::new(0.0, 1);
        assert_eq!(outbox.next(0.0, 1, 0.0, false), Step::Wait(PING_MS));
        let mut outbox = FriendsOutbox::new(0.0, 0);
        assert_eq!(
            outbox.next(0.0, 1, 0.0, true),
            Step::Send(FriendsFrame::Select)
        );
        assert_eq!(
            outbox.next(0.0, 1, 0.0, true),
            Step::Send(FriendsFrame::Activity)
        );
        assert_eq!(outbox.next(0.0, 1, 0.0, false), Step::Wait(PING_MS));
        // One keystroke at 1 s counts as typing for 2.5 s: sent, renewed, ended.
        let left = |now: f64| 3_500.0 - now;
        assert_eq!(
            outbox.next(1_000.0, 1, left(1_000.0), false),
            Step::Send(FriendsFrame::Typing(true))
        );
        assert_eq!(
            outbox.next(1_000.0, 1, left(1_000.0), false),
            Step::Wait(TYPING_RENEW_MS)
        );
        assert_eq!(
            outbox.next(3_000.0, 1, left(3_000.0), false),
            Step::Send(FriendsFrame::Typing(true))
        );
        assert_eq!(
            outbox.next(3_000.0, 1, left(3_000.0), false),
            Step::Wait(500.0)
        );
        assert_eq!(
            outbox.next(3_500.0, 1, left(3_500.0), false),
            Step::Send(FriendsFrame::Typing(false))
        );
        // A new conversation starts without a typing state of its own.
        assert_eq!(
            outbox.next(3_600.0, 2, 0.0, false),
            Step::Send(FriendsFrame::Select)
        );
        assert_eq!(outbox.next(3_600.0, 2, 0.0, false), Step::Wait(6_400.0));
        assert_eq!(
            outbox.next(10_000.0, 2, 0.0, false),
            Step::Send(FriendsFrame::Ping)
        );
    }
}
