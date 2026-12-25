//! Bounded, ID-indexed message history in channel order, independent of the DOM.
use std::collections::{BTreeMap, HashMap};
use thiscord_shared::{AccountId, MessageId, Timestamp, chat::ChatMessage, pagination::PageCursor};

pub const RESIDENT_LIMIT: usize = 500;
/// Rows a full window drops at once while following live messages. Removing the
/// first row moves every row below it, so the browser repaints the whole list;
/// doing that for each message of a busy channel is what a full window cost most.
pub const LIVE_EVICTION: usize = 50;
/// Consecutive messages by one author within this window share a header.
pub const GROUP_WINDOW_SECONDS: i64 = 7 * 60;

/// Whether a message shares the previous message's author header: same known
/// author, sent in order and within [`GROUP_WINDOW_SECONDS`].
pub fn groups_with(
    previous_author: Option<AccountId>,
    previous_at: Timestamp,
    author: Option<AccountId>,
    at: Timestamp,
) -> bool {
    previous_author.is_some()
        && previous_author == author
        && (0..GROUP_WINDOW_SECONDS).contains(&(at - previous_at).num_seconds())
}

struct Entry<T> {
    value: T,
    revision: i32,
    cursor: PageCursor,
}

pub struct MessageCache<T> {
    by_id: HashMap<MessageId, Entry<T>>,
    order: BTreeMap<i64, MessageId>,
    pub older: Option<PageCursor>,
    /// The resident window no longer reaches the live edge. Reload before marking read.
    pub newer: bool,
}

impl<T> Default for MessageCache<T> {
    fn default() -> Self {
        Self {
            by_id: HashMap::new(),
            order: BTreeMap::new(),
            older: None,
            newer: false,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Merge {
    Live { follow: bool },
    Older,
}

impl<T> MessageCache<T> {
    /// Resident rows in channel order, oldest first.
    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
    pub fn ordered(&self) -> impl Iterator<Item = (MessageId, &T)> {
        self.order.values().map(|id| (*id, &self.by_id[id].value))
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.by_id.values().map(|entry| &entry.value)
    }

    pub fn get(&self, id: MessageId) -> Option<&T> {
        self.by_id.get(&id).map(|entry| &entry.value)
    }

    pub fn latest_sequence(&self) -> i64 {
        self.order.last_key_value().map_or(0, |(seq, _)| *seq)
    }

    /// Tells every row whether it shares the header of the row above it
    /// ([`groups_with`]), from its author and time.
    pub fn regroup(
        &self,
        author: impl Fn(&T) -> (Option<AccountId>, Timestamp),
        mut set: impl FnMut(&T, bool),
    ) {
        let mut previous = None;
        for (_, row) in self.ordered() {
            let (id, at) = author(row);
            set(
                row,
                previous.is_some_and(|(author, sent)| groups_with(author, sent, id, at)),
            );
            previous = Some((id, at));
        }
    }

    /// The newest `limit` rows, oldest first, and where the page before them ends.
    pub fn newest(&self, limit: usize) -> (Vec<&T>, Option<PageCursor>) {
        let skip = self.order.len().saturating_sub(limit);
        let mut rows = self.order.values().skip(skip).map(|id| &self.by_id[id]);
        let older = if skip == 0 {
            self.older.clone()
        } else {
            rows.clone().next().map(|entry| entry.cursor.clone())
        };
        (rows.by_ref().map(|entry| &entry.value).collect(), older)
    }

    /// Makes the cache equal to an authoritative page, keeping the rows it still
    /// contains. `update` sees every kept row, whatever its revision.
    pub fn refresh(
        &mut self,
        messages: Vec<ChatMessage>,
        create: impl Fn(ChatMessage) -> T,
        update: impl Fn(&mut T, ChatMessage),
    ) {
        let mut kept = std::mem::take(&mut self.by_id);
        self.order.clear();
        self.newer = false;
        for message in messages {
            let (id, revision) = (message.id, message.revision);
            let cursor = PageCursor::new(message.created_at, id.as_uuid());
            self.order.insert(message.sequence, id);
            let value = match kept.remove(&id) {
                Some(mut entry) => {
                    update(&mut entry.value, message);
                    entry.value
                }
                None => create(message),
            };
            let entry = Entry {
                value,
                revision,
                cursor,
            };
            self.by_id.insert(id, entry);
        }
    }

    /// Newest resident row matching `predicate`.
    pub fn latest_where(&self, mut predicate: impl FnMut(&T) -> bool) -> Option<MessageId> {
        self.order
            .values()
            .rev()
            .find(|id| predicate(&self.by_id[*id].value))
            .copied()
    }

    /// One page/event batch, with O(log n) ordered insertion and O(1) ID lookup.
    /// `T` can be a reference-counted reactive row, released on eviction.
    pub fn merge(
        &mut self,
        messages: impl IntoIterator<Item = ChatMessage>,
        mode: Merge,
        create: impl Fn(ChatMessage) -> T,
        update: impl Fn(&mut T, ChatMessage),
    ) {
        for message in messages {
            if let Some(entry) = self.by_id.get_mut(&message.id) {
                if message.revision > entry.revision {
                    entry.revision = message.revision;
                    update(&mut entry.value, message);
                }
                continue;
            }
            if let Merge::Live { follow } = mode {
                // An edit of an evicted message must not resurrect an isolated row.
                if self
                    .order
                    .first_key_value()
                    .is_some_and(|(seq, _)| message.sequence < *seq)
                {
                    continue;
                }
                if message.sequence > self.latest_sequence()
                    && (self.newer || (!follow && self.by_id.len() == RESIDENT_LIMIT))
                {
                    self.newer = true;
                    continue;
                }
            }
            self.order.insert(message.sequence, message.id);
            self.by_id.insert(
                message.id,
                Entry {
                    revision: message.revision,
                    cursor: PageCursor::new(message.created_at, message.id.as_uuid()),
                    value: create(message),
                },
            );
        }
        let keep = match mode {
            _ if self.by_id.len() <= RESIDENT_LIMIT => return,
            Merge::Older => RESIDENT_LIMIT,
            Merge::Live { .. } => RESIDENT_LIMIT - LIVE_EVICTION,
        };
        while self.by_id.len() > keep {
            let (_, id) = match mode {
                Merge::Older => {
                    self.newer = true;
                    self.order.pop_last().expect("nonempty cache")
                }
                Merge::Live { .. } => self.order.pop_first().expect("nonempty cache"),
            };
            self.by_id.remove(&id);
            if matches!(mode, Merge::Live { .. }) {
                // Evicted rows remain reachable through the existing keyset API.
                self.older = self
                    .order
                    .first_key_value()
                    .map(|(_, id)| self.by_id[id].cursor.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    fn message(sequence: i64) -> ChatMessage {
        let uuid = format!("00000000-0000-0000-0000-{sequence:012x}");
        ChatMessage {
            id: uuid.parse().unwrap(),
            client_id: uuid.parse().unwrap(),
            guild_id: uuid.parse().unwrap(),
            channel_id: uuid.parse().unwrap(),
            author_id: None,
            username: "test".into(),
            display_name: String::new(),
            author_avatar_id: None,
            content: format!("message {sequence}"),
            mentions: vec![],
            attachments: vec![],
            created_at: Timestamp::from_timestamp(sequence, 0).unwrap(),
            edited_at: None,
            deleted: false,
            revision: 1,
            sequence,
            reply: None,
            reactions: vec![],
            pinned: false,
        }
    }

    fn merge(cache: &mut MessageCache<ChatMessage>, messages: Vec<ChatMessage>, mode: Merge) {
        cache.merge(messages, mode, |m| m, |old, m| *old = m);
    }

    #[test]
    fn long_session_is_bounded_and_evicted_history_remains_reachable() {
        let mut cache = MessageCache::default();
        let mut evictions = 0;
        for sequence in 1..=10_000 {
            let before = cache.by_id.len();
            merge(
                &mut cache,
                vec![message(sequence)],
                Merge::Live { follow: true },
            );
            assert!(cache.by_id.len() <= RESIDENT_LIMIT);
            assert_eq!(cache.by_id.len(), cache.order.len());
            evictions += usize::from(cache.by_id.len() < before);
        }
        // Following a busy channel shifts the list once per chunk, not per message.
        assert!(evictions <= 10_000 / LIVE_EVICTION, "{evictions} evictions");
        assert!(cache.by_id.len() >= RESIDENT_LIMIT - LIVE_EVICTION);
        assert_eq!(cache.latest_sequence(), 10_000);
        let oldest = *cache.order.first_key_value().unwrap().0;
        assert_eq!(
            cache.older.as_ref().unwrap().position(),
            (message(oldest).created_at, message(oldest).id.as_uuid())
        );
        assert!(cache.get(message(oldest - 1).id).is_none());
        assert!(!cache.newer);
        // An event for an evicted row must not reintroduce it or displace a resident row.
        let mut edited = message(20);
        edited.revision = 2;
        merge(&mut cache, vec![edited], Merge::Live { follow: true });
        assert!(cache.get(message(20).id).is_none());
        assert_eq!(*cache.order.first_key_value().unwrap().0, oldest);
    }

    #[test]
    fn older_pages_deduplicate_without_regressing_edits_or_tombstones() {
        let mut cache = MessageCache::default();
        let mut deleted = message(3);
        deleted.revision = 3;
        deleted.deleted = true;
        deleted.content.clear();
        merge(
            &mut cache,
            vec![message(4), deleted, message(2)],
            Merge::Older,
        );
        merge(
            &mut cache,
            vec![message(3), message(1), message(2)],
            Merge::Older,
        );
        assert_eq!(
            cache.order.keys().copied().collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        let row = cache.get(message(3).id).unwrap();
        assert!(row.deleted);
        assert!(row.content.is_empty());
        assert_eq!(row.revision, 3);
    }

    #[test]
    fn paging_back_keeps_older_window_and_requires_latest_snapshot() {
        let mut cache = MessageCache::default();
        merge(
            &mut cache,
            (501..=1000).map(message).collect(),
            Merge::Older,
        );
        merge(&mut cache, (451..=500).map(message).collect(), Merge::Older);
        assert_eq!(
            cache.order.first_key_value().map(|(seq, _)| *seq),
            Some(451)
        );
        assert_eq!(cache.latest_sequence(), 950);
        assert!(cache.newer);
        // Live sends cannot append across the evicted gap, even at the window's bottom.
        merge(
            &mut cache,
            vec![message(1001)],
            Merge::Live { follow: true },
        );
        assert_eq!(cache.latest_sequence(), 950);
        // Existing rows still receive edits while detached.
        let mut edit = message(600);
        edit.revision = 2;
        edit.content = "updated".into();
        merge(&mut cache, vec![edit], Merge::Live { follow: false });
        assert_eq!(cache.get(message(600).id).unwrap().content, "updated");
    }

    #[test]
    fn live_traffic_does_not_evict_the_window_being_read() {
        let mut cache = MessageCache::default();
        merge(&mut cache, (1..=500).map(message).collect(), Merge::Older);
        for sequence in 501..=1500 {
            merge(
                &mut cache,
                vec![message(sequence)],
                Merge::Live { follow: false },
            );
        }
        // The rows being read stay resident; newer traffic waits outside.
        assert_eq!(
            cache.ordered().next().map(|(id, _)| id),
            Some(message(1).id)
        );
        assert_eq!(cache.latest_sequence(), 500);
        assert!(cache.newer);
    }

    #[test]
    fn a_page_shown_again_keeps_its_rows_and_becomes_the_current_page() {
        let mut cache = MessageCache::default();
        merge(&mut cache, (1..=120).map(message).collect(), Merge::Older);
        let (rows, older) = cache.newest(50);
        assert_eq!(rows.first().unwrap().sequence, 71);
        assert_eq!(rows.len(), 50);
        let first = message(71);
        assert_eq!(
            older.unwrap().position(),
            (first.created_at, first.id.as_uuid())
        );
        assert!(cache.newest(500).1.is_none());

        // Shown again from that page; meanwhile 80 vanished, 90 changed without
        // a new revision and two messages arrived.
        let mut shown = MessageCache::default();
        merge(&mut shown, (71..=120).map(message).collect(), Merge::Older);
        let created = Cell::new(0);
        let current = (73..=122)
            .filter(|n| *n != 80)
            .map(|n| {
                let mut m = message(n);
                if n == 90 {
                    m.username = "renamed".into();
                }
                m
            })
            .collect();
        shown.refresh(
            current,
            |m| {
                created.set(created.get() + 1);
                m
            },
            |old, m| *old = m,
        );
        assert_eq!(created.get(), 2);
        assert_eq!(shown.ordered().count(), 49);
        assert_eq!(shown.latest_sequence(), 122);
        assert!(shown.get(message(80).id).is_none());
        assert!(shown.get(message(71).id).is_none());
        assert_eq!(shown.get(message(90).id).unwrap().username, "renamed");
    }

    #[test]
    fn eviction_drops_row_state() {
        struct Row(Rc<Cell<usize>>);
        impl Drop for Row {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let dropped = Rc::new(Cell::new(0));
        let mut cache = MessageCache::default();
        // Resident rows stay alive; every evicted one is dropped at once.
        for sequence in 1..=2000 {
            cache.merge(
                [message(sequence)],
                Merge::Live { follow: true },
                |_| Row(dropped.clone()),
                |_, _| {},
            );
        }
        assert_eq!(dropped.get(), 2000 - cache.by_id.len());
        drop(cache);
        assert_eq!(dropped.get(), 2000);
    }

    #[test]
    fn grouping_and_latest_follow_channel_order_not_arrival() {
        let mut cache = MessageCache::default();
        let by = |sequence: i64, author: u8| {
            let mut message = message(sequence);
            message.author_id = Some(
                format!("00000000-0000-0000-0000-{author:012}")
                    .parse()
                    .unwrap(),
            );
            message
        };
        let grouped = |cache: &MessageCache<ChatMessage>| {
            let rows = std::cell::RefCell::new(vec![]);
            cache.regroup(
                |m| (m.author_id, m.created_at),
                |m, follows| rows.borrow_mut().push((m.sequence, follows)),
            );
            rows.into_inner()
        };
        merge(&mut cache, vec![by(5, 1), by(3, 1)], Merge::Older);
        assert_eq!(grouped(&cache), [(3, false), (5, true)]);
        // A row arriving in between regroups the row after it.
        merge(&mut cache, vec![by(4, 2)], Merge::Older);
        assert_eq!(grouped(&cache), [(3, false), (4, false), (5, false)]);
        let order: Vec<_> = cache.ordered().map(|(id, _)| id).collect();
        assert_eq!(order, [3, 4, 5].map(|s| message(s).id));
        assert_eq!(cache.latest_where(|m| m.sequence < 5), Some(message(4).id));
        assert_eq!(cache.latest_where(|_| false), None);
    }

    #[test]
    fn grouping_requires_same_known_author_in_order_within_window() {
        let author = Some("00000000-0000-0000-0000-000000000001".parse().unwrap());
        let other = Some("00000000-0000-0000-0000-000000000002".parse().unwrap());
        let at = Timestamp::from_timestamp(1_000_000, 0).unwrap();
        let later = |seconds: i64| Timestamp::from_timestamp(1_000_000 + seconds, 0).unwrap();
        assert!(groups_with(author, at, author, later(0)));
        assert!(groups_with(
            author,
            at,
            author,
            later(GROUP_WINDOW_SECONDS - 1)
        ));
        assert!(!groups_with(
            author,
            at,
            author,
            later(GROUP_WINDOW_SECONDS)
        ));
        assert!(!groups_with(author, at, author, later(-1)));
        assert!(!groups_with(author, at, other, later(1)));
        // Deleted accounts have no author and never merge.
        assert!(!groups_with(None, at, None, later(1)));
    }
}
