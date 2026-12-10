//! The server's own record of recent voice connections of people, for the
//! admin panel and diagnostic reports (`docs/diagnostic-reports.md`). One
//! record per media connection, keyed by its Join request ID: a signaling
//! reattach hands the record to the new socket, and the media connection's
//! end (its last socket's end) closes it. Bounded and process-local; never
//! addresses, tokens or SDP.
use std::{collections::VecDeque, sync::Mutex, time::Instant};
use thiscord_shared::{
    AccountId, RequestId, Timestamp,
    admin::NetworkMetrics,
    diagnostics::{Range, VoiceConnection},
    voice::Participant,
};

const CAPACITY: usize = 200;

struct Entry {
    record: VoiceConnection,
    started: Instant,
    offered: Option<Instant>,
}

/// Oldest first.
struct Recent {
    entries: VecDeque<Entry>,
    capacity: usize,
}

static RECENT: Mutex<Recent> = Mutex::new(Recent::new(CAPACITY));

/// Short critical sections only; a panic elsewhere must not stop recording.
fn with<R>(f: impl FnOnce(&mut Recent) -> R) -> R {
    f(&mut RECENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()))
}

fn millis(since: Instant) -> u32 {
    since.elapsed().as_millis().try_into().unwrap_or(u32::MAX)
}

impl Recent {
    const fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            capacity,
        }
    }
    fn start(&mut self, record: VoiceConnection) {
        if self.entries.len() >= self.capacity {
            // The oldest ended record first, then the oldest still open.
            let oldest = self
                .entries
                .iter()
                .position(|e| e.record.ended_at.is_some())
                .unwrap_or(0);
            self.entries.remove(oldest);
        }
        self.entries.push_back(Entry {
            record,
            started: Instant::now(),
            offered: None,
        });
    }
    fn entry(&mut self, id: RequestId) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .rev()
            .find(|e| e.record.request_id == id && e.record.ended_at.is_none())
    }
    fn update(&mut self, id: RequestId, f: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self.entry(id) {
            f(entry);
        }
    }
    fn snapshot(&self) -> Vec<VoiceConnection> {
        self.entries
            .iter()
            .rev()
            .map(|e| e.record.clone())
            .collect()
    }
    fn for_account(
        &self,
        account: AccountId,
        since: Timestamp,
        until: Timestamp,
    ) -> Vec<VoiceConnection> {
        self.entries
            .iter()
            .rev()
            .map(|e| &e.record)
            .filter(|r| {
                r.account_id == account
                    && r.started_at <= until
                    && r.ended_at.is_none_or(|at| at >= since)
            })
            .cloned()
            .collect()
    }
}

fn observe(entry: &mut Entry, network: &NetworkMetrics) {
    let record = &mut entry.record;
    Range::observe(&mut record.round_trip_ms, network.round_trip_ms);
    Range::observe(&mut record.jitter_ms, network.microphone_jitter_ms);
    if let Some(received) = network.microphone_packets_received {
        record.packets_received = Some(received);
    }
    if let Some(lost) = network.microphone_packets_lost {
        record.packets_lost = Some(lost);
    }
}

/// The record of one media connection, held by whichever signaling socket
/// currently serves it (`logging::Socket::media`). Not `Clone`: a reattach
/// moves it, and only the socket holding it at the end closes the record.
pub(super) struct Media(RequestId);

impl Media {
    pub fn end(self, reason: &str, stage: &str) {
        with(|recent| end(recent, self.0, reason, stage));
    }
}

fn end(recent: &mut Recent, id: RequestId, reason: &str, stage: &str) {
    recent.update(id, |entry| {
        entry.record.ended_at = Some(chrono::Utc::now());
        entry.record.end_reason = Some(reason.to_owned());
        entry.record.end_stage = Some(stage.to_owned());
    });
}

fn record(id: RequestId, participant: &Participant) -> VoiceConnection {
    VoiceConnection {
        request_id: id,
        account_id: participant.account_id,
        username: participant.username.clone(),
        display_name: participant.display_name().to_owned(),
        started_at: chrono::Utc::now(),
        ended_at: None,
        answer_ms: None,
        connected_ms: None,
        end_reason: None,
        end_stage: None,
        ice_restarts: 0,
        round_trip_ms: None,
        jitter_ms: None,
        packets_received: None,
        packets_lost: None,
    }
}

/// Starts the record of an authorized join. `None` for bots and synthetic
/// participants, which are never recorded.
pub(super) fn start(id: RequestId, participant: &Participant, human: bool) -> Option<Media> {
    if !human || participant.test_bot {
        return None;
    }
    let record = record(id, participant);
    with(|recent| recent.start(record));
    Some(Media(id))
}
pub(super) fn offer_sent(id: RequestId) {
    with(|recent| recent.update(id, |e| e.offered = Some(Instant::now())));
}
pub(super) fn answer_received(id: RequestId) {
    with(|recent| {
        recent.update(id, |e| {
            if let Some(offered) = e.offered.take() {
                e.record.answer_ms = Some(millis(offered));
            }
        })
    });
}
/// Media connected; later reconnections (after an ICE restart) keep the first.
pub(super) fn connected(id: RequestId) {
    with(|recent| {
        recent.update(id, |e| {
            if e.record.connected_ms.is_none() {
                e.record.connected_ms = Some(millis(e.started));
            }
        })
    });
}
pub(super) fn ice_restart(id: RequestId) {
    with(|recent| {
        recent.update(id, |e| {
            e.record.ice_restarts = e.record.ice_restarts.saturating_add(1)
        })
    });
}
/// One periodic network sample of the connection (`diagnostics::network`).
pub(super) fn sample(id: RequestId, network: &NetworkMetrics) {
    with(|recent| recent.update(id, |e| observe(e, network)));
}

/// Newest first.
pub(crate) fn snapshot() -> Vec<VoiceConnection> {
    with(|recent| recent.snapshot())
}
/// This account's records that overlap `since..=until`: started by `until`
/// and not ended before `since`. Newest first.
pub(crate) fn for_account(
    account: AccountId,
    since: Timestamp,
    until: Timestamp,
) -> Vec<VoiceConnection> {
    with(|recent| recent.for_account(account, since, until))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn participant(account: AccountId) -> Participant {
        serde_json::from_value(serde_json::json!({
            "account_id": account,
            "username": "alice",
            "display_name": "",
            "slot": 0,
            "muted": false,
            "deafened": false,
            "can_speak": true,
        }))
        .unwrap()
    }
    fn id() -> RequestId {
        RequestId::from_uuid(uuid::Uuid::new_v4())
    }

    #[test]
    fn bounded_evicting_ended_records_first() {
        let account = AccountId::from_uuid(uuid::Uuid::new_v4());
        let mut recent = Recent::new(3);
        let ids: Vec<_> = (0..3).map(|_| id()).collect();
        for &id in &ids {
            recent.start(record(id, &participant(account)));
        }
        // The middle one ended: it goes before the older open one.
        end(&mut recent, ids[1], "client_close", "active");
        let newest = id();
        recent.start(record(newest, &participant(account)));
        let kept: Vec<_> = recent.snapshot().iter().map(|r| r.request_id).collect();
        assert_eq!(kept, [newest, ids[2], ids[0]]);
        // Nothing ended: the oldest open record goes.
        let last = id();
        recent.start(record(last, &participant(account)));
        let kept: Vec<_> = recent.snapshot().iter().map(|r| r.request_id).collect();
        assert_eq!(kept, [last, newest, ids[2]]);
        assert_eq!(recent.entries.len(), 3);
        // The display name falls back to the username.
        assert_eq!(recent.snapshot()[0].display_name, "alice");
    }

    #[test]
    fn samples_fold_into_ranges_and_keep_the_latest_counters() {
        let account = AccountId::from_uuid(uuid::Uuid::new_v4());
        let mut recent = Recent::new(4);
        let connection = id();
        recent.start(record(connection, &participant(account)));
        for (rtt, jitter, received) in [
            (Some(20.0), Some(3.0), Some(100)),
            (Some(400.0), None, None),
            (Some(30.0), Some(9.0), Some(350)),
        ] {
            let network = NetworkMetrics {
                round_trip_ms: rtt,
                microphone_jitter_ms: jitter,
                microphone_packets_received: received,
                microphone_packets_lost: received.map(|_| 2),
                ..Default::default()
            };
            recent.update(connection, |e| observe(e, &network));
        }
        let record = &recent.snapshot()[0];
        assert_eq!(
            record.round_trip_ms,
            Some(Range {
                min: 20.0,
                max: 400.0,
                last: 30.0
            })
        );
        assert_eq!(
            record.jitter_ms,
            Some(Range {
                min: 3.0,
                max: 9.0,
                last: 9.0
            })
        );
        assert_eq!(
            (record.packets_received, record.packets_lost),
            (Some(350), Some(2))
        );
        // An ended record no longer changes.
        end(&mut recent, connection, "client_close", "active");
        recent.update(connection, |e| e.record.ice_restarts = 9);
        end(&mut recent, connection, "later", "later");
        let record = &recent.snapshot()[0];
        assert_eq!(record.ice_restarts, 0);
        assert_eq!(record.end_reason.as_deref(), Some("client_close"));
    }

    #[test]
    fn a_reattach_moves_the_record_and_only_the_real_end_closes_it() {
        let account = AccountId::from_uuid(uuid::Uuid::new_v4());
        let join = id();
        // Global path, as `serve` uses it; other tests may record concurrently.
        let mut first = start(join, &participant(account), true);
        assert!(start(id(), &participant(account), false).is_none());
        offer_sent(join);
        answer_received(join);
        connected(join);
        ice_restart(join);
        // The reattached socket takes the record; the old one ends without it.
        let second = first.take();
        assert!(first.is_none());
        let minute = chrono::Duration::seconds(60);
        let now = chrono::Utc::now;
        let open = |account| {
            for_account(account, now() - minute, now() + minute)
                .into_iter()
                .find(|r| r.request_id == join)
                .unwrap()
        };
        let record = open(account);
        assert!(record.ended_at.is_none() && record.end_reason.is_none());
        assert!(record.answer_ms.is_some() && record.connected_ms.is_some());
        assert_eq!(record.ice_restarts, 1);
        second.unwrap().end("client_close", "active");
        let record = open(account);
        assert!(record.ended_at.is_some());
        assert_eq!(
            (record.end_reason.as_deref(), record.end_stage.as_deref()),
            (Some("client_close"), Some("active"))
        );
        // Ended before `since`, or started after `until`: another episode's.
        let later = now() + chrono::Duration::seconds(1);
        for (since, until) in [
            (later, later + minute),
            (now() - minute * 3, now() - minute),
        ] {
            assert!(
                !for_account(account, since, until)
                    .iter()
                    .any(|r| r.request_id == join)
            );
        }
        assert!(snapshot().iter().any(|r| r.request_id == join));
    }
}
