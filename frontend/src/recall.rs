//! Per-account, per-device navigation memory (`docs/navigation.md`): the last
//! text channel read in each server, the last place open and how often each
//! server and conversation is used (their list order). Presentation only: the backend still
//! authorizes every view, so remembered IDs are hints, never access grants.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiscord_shared::{
    ChannelId, GuildId,
    ids::ConversationId,
    permissions::{Category, Channel, ChannelKind},
};

/// Servers remembered at most; servers you left are dropped first.
pub const SERVER_LIMIT: usize = 256;
/// Items with usage counts at most (servers or conversations).
pub const USAGE_LIMIT: usize = 512;
/// When one count reaches this, every count halves, so old habits fade.
pub const USAGE_CAP: u32 = 200;

/// Saved in `localStorage` under [`storage_key`]. Unknown or broken values
/// load as an empty memory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// The last text channel opened in each server.
    pub channels: BTreeMap<GuildId, ChannelId>,
    /// Where the account was last, reopened at launch.
    #[serde(deserialize_with = "lenient")]
    pub last: Option<Place>,
    /// How often each server was opened: the server rail's order.
    #[serde(deserialize_with = "lenient_default")]
    pub servers: Usage<GuildId>,
    /// How often each conversation was opened or written in.
    #[serde(deserialize_with = "lenient_default")]
    pub conversations: Usage<ConversationId>,
}

fn lenient_default<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    lenient(deserializer).map(Option::unwrap_or_default)
}

/// One item's use on this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Uses, halved for every item whenever one reaches [`USAGE_CAP`].
    pub uses: u32,
    /// When this device first saw the item; breaks ties between equal uses.
    pub seen: u64,
}

/// Bounded usage counts for ordering items by how much they are used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, bound = "K: Ord + Serialize + serde::de::DeserializeOwned")]
pub struct Usage<K> {
    pub entries: BTreeMap<K, Entry>,
    /// The next `seen` value.
    pub next: u64,
}
impl<K> Default for Usage<K> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            next: 0,
        }
    }
}
impl<K: Ord + Copy> Usage<K> {
    /// Notes items this device has not seen yet, in the given order (pass
    /// them sorted by name: that order breaks ties). Returns whether it changed.
    pub fn see(&mut self, items: impl IntoIterator<Item = K>) -> bool {
        let mut changed = false;
        for item in items {
            if !self.entries.contains_key(&item) {
                self.entries.insert(
                    item,
                    Entry {
                        uses: 0,
                        seen: self.next,
                    },
                );
                self.next += 1;
                changed = true;
            }
        }
        self.bound();
        changed
    }

    /// Counts one use of `item`.
    pub fn record(&mut self, item: K) {
        let seen = self.next;
        let entry = self.entries.entry(item).or_insert(Entry { uses: 0, seen });
        if entry.seen == seen {
            self.next += 1;
        }
        entry.uses = entry.uses.saturating_add(1);
        if entry.uses >= USAGE_CAP {
            for entry in self.entries.values_mut() {
                entry.uses /= 2;
            }
        }
        self.bound();
    }

    /// Forgets items no longer listed (servers left, friends removed).
    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) -> bool {
        let before = self.entries.len();
        self.entries.retain(|item, _| keep(item));
        before != self.entries.len()
    }

    /// Bounded: drops the least used, most recently seen items first.
    fn bound(&mut self) {
        while self.entries.len() > USAGE_LIMIT {
            let Some(item) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| (e.uses, std::cmp::Reverse(e.seen)))
                .map(|(item, _)| *item)
            else {
                return;
            };
            self.entries.remove(&item);
        }
    }

    /// `items` most used first; equal use keeps the order first seen, then
    /// the given order. Items never seen go last.
    pub fn order(&self, items: &[K]) -> Vec<K> {
        let mut ordered = items.to_vec();
        ordered.sort_by_key(|item| {
            let entry = self.entries.get(item);
            (
                std::cmp::Reverse(entry.map_or(0, |e| e.uses)),
                entry.map_or(u64::MAX, |e| e.seen),
            )
        });
        ordered
    }
}

/// An order fixed for one app session, so lists do not move while in use:
/// the first arrangement decides it; items new to the session go last, in
/// the order they arrive, until the next launch.
#[derive(Clone, Debug)]
pub struct SessionOrder<K> {
    rank: Option<Vec<K>>,
}
impl<K> Default for SessionOrder<K> {
    fn default() -> Self {
        Self { rank: None }
    }
}
impl<K: Copy + PartialEq> SessionOrder<K> {
    /// Sorts `items` into the session order; `initial` computes it the first time.
    pub fn arrange<T>(
        &mut self,
        items: &mut [T],
        key: impl Fn(&T) -> K,
        initial: impl FnOnce(&[K]) -> Vec<K>,
    ) {
        let ids: Vec<K> = items.iter().map(&key).collect();
        let rank = self.rank.get_or_insert_with(|| initial(&ids));
        // A server left and rejoined in the same session goes to the end.
        rank.retain(|id| ids.contains(id));
        for id in ids {
            if !rank.contains(&id) {
                rank.push(id);
            }
        }
        items.sort_by_key(|item| rank.iter().position(|id| *id == key(item)));
    }

    #[cfg(test)]
    fn is_frozen(&self) -> bool {
        self.rank.is_some()
    }
}

/// The conversation list: unread first, as messages arrive, each group in
/// the session order.
pub fn unread_first<K: Copy>(ordered: &[K], unread: impl Fn(&K) -> bool) -> Vec<K> {
    let (mut first, rest): (Vec<K>, Vec<K>) = ordered.iter().partition(|item| unread(item));
    first.extend(rest);
    first
}

/// A value a newer or older client wrote differently loads as `None`
/// instead of discarding the rest of the memory.
fn lenient<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)
        .ok()
        .and_then(|value| serde_json::from_value(value).ok()))
}

/// A place the app can reopen at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Place {
    Home,
    /// A server, at its remembered channel.
    Server {
        guild: GuildId,
    },
    /// A direct message or group conversation.
    Conversation {
        conversation: ConversationId,
    },
}

/// Where launch reopens: the last place while it is still listed for this
/// account, otherwise Home, silently.
pub fn restore(
    last: Option<Place>,
    server_listed: impl Fn(GuildId) -> bool,
    conversation_listed: impl Fn(ConversationId) -> bool,
) -> Place {
    match last {
        Some(Place::Server { guild }) if server_listed(guild) => Place::Server { guild },
        Some(Place::Conversation { conversation }) if conversation_listed(conversation) => {
            Place::Conversation { conversation }
        }
        _ => Place::Home,
    }
}

pub fn storage_key(account: thiscord_shared::AccountId) -> String {
    format!("thiscord.navigation.v1.{account}")
}

impl Memory {
    pub fn load(text: Option<&str>) -> Self {
        text.and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default()
    }

    /// Remembers a text channel; returns whether anything changed.
    pub fn remember_channel(&mut self, guild: GuildId, channel: ChannelId) -> bool {
        if self.channels.get(&guild) == Some(&channel) {
            return false;
        }
        self.channels.insert(guild, channel);
        if self.channels.len() > SERVER_LIMIT {
            // Bounded: drop an arbitrary other server (IDs carry no recency).
            if let Some(other) = self.channels.keys().find(|g| **g != guild).copied() {
                self.channels.remove(&other);
            }
        }
        true
    }

    /// Drops servers that are no longer joined; returns whether anything changed.
    pub fn retain_servers(&mut self, joined: &BTreeSet<GuildId>) -> bool {
        let before = self.channels.len();
        self.channels.retain(|guild, _| joined.contains(guild));
        before != self.channels.len()
    }
}

/// The channel to open with a server: the remembered text channel while it is
/// still listed (ViewGuild lists only channels you can view), else the first
/// text channel in sidebar order. `None` leaves the empty server view.
pub fn opening_channel<'a>(
    channels: &'a [Channel],
    categories: &[Category],
    pinned: &BTreeSet<ChannelId>,
    remembered: Option<ChannelId>,
) -> Option<&'a Channel> {
    let text = |c: &&Channel| c.kind == ChannelKind::Text;
    remembered
        .and_then(|id| channels.iter().filter(text).find(|c| c.id == id))
        .or_else(|| {
            crate::keyboard::channel_order(channels, categories, pinned)
                .into_iter()
                .find(text)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id<T: std::str::FromStr>(n: u32) -> T
    where
        T::Err: std::fmt::Debug,
    {
        format!("00000000-0000-0000-0000-{n:012}").parse().unwrap()
    }
    fn channel(n: u32, kind: ChannelKind, position: i32) -> Channel {
        Channel {
            id: id(n),
            name: format!("c{n}"),
            kind,
            category_id: None,
            position,
        }
    }

    #[test]
    fn opens_remembered_text_channel_while_listed_else_first_text_channel() {
        let channels = vec![
            channel(1, ChannelKind::Voice, 0),
            channel(2, ChannelKind::Text, 2),
            channel(3, ChannelKind::Text, 1),
        ];
        let none = BTreeSet::new();
        let open = |remembered| opening_channel(&channels, &[], &none, remembered).map(|c| c.id);
        assert_eq!(open(Some(id(2))), Some(id(2)));
        // No memory, a deleted/hidden channel or a voice channel: first text
        // channel in sidebar order (position 1 before 2), never a voice room.
        assert_eq!(open(None), Some(id(3)));
        assert_eq!(open(Some(id(9))), Some(id(3)));
        assert_eq!(open(Some(id(1))), Some(id(3)));
        // Pinned channels sort first in the sidebar, so they open first too.
        let pinned = BTreeSet::from([id(2)]);
        assert_eq!(
            opening_channel(&channels, &[], &pinned, None).map(|c| c.id),
            Some(id(2))
        );
        // Only voice channels: the empty view stays.
        let voice = vec![channel(1, ChannelKind::Voice, 0)];
        assert!(opening_channel(&voice, &[], &none, Some(id(1))).is_none());
    }

    #[test]
    fn restore_reopens_only_places_still_listed() {
        let (server, conversation) = (
            Place::Server { guild: id(1) },
            Place::Conversation {
                conversation: id(2),
            },
        );
        fn yes<T>(_: T) -> bool {
            true
        }
        fn no<T>(_: T) -> bool {
            false
        }
        assert_eq!(restore(Some(server), yes, no), server);
        assert_eq!(restore(Some(server), no, yes), Place::Home);
        assert_eq!(restore(Some(conversation), no, yes), conversation);
        assert_eq!(restore(Some(conversation), yes, no), Place::Home);
        assert_eq!(restore(Some(Place::Home), yes, yes), Place::Home);
        assert_eq!(restore(None, yes, yes), Place::Home);
        // Stored as tagged JSON; an unknown kind forgets only the place.
        let memory = Memory {
            last: Some(conversation),
            ..Default::default()
        };
        let text = serde_json::to_string(&memory).unwrap();
        assert!(text.contains(r#""kind":"conversation""#));
        assert_eq!(Memory::load(Some(&text)), memory);
        let other = Memory::load(Some(&format!(
            r#"{{"channels":{{"{}":"{}"}},"last":{{"kind":"elsewhere"}}}}"#,
            id::<GuildId>(1),
            id::<ChannelId>(3)
        )));
        assert_eq!(other.last, None);
        assert_eq!(other.channels.get(&id(1)), Some(&id(3)));
    }

    #[test]
    fn usage_orders_by_use_then_first_seen_then_given_order() {
        let mut usage = Usage::<GuildId>::default();
        // Seen in name order: 3, 1, 2.
        assert!(usage.see([id(3), id(1), id(2)]));
        assert!(!usage.see([id(1)]));
        assert_eq!(usage.order(&[id(1), id(2), id(3)]), [id(3), id(1), id(2)]);
        usage.record(id(2));
        usage.record(id(2));
        usage.record(id(1));
        assert_eq!(usage.order(&[id(1), id(2), id(3)]), [id(2), id(1), id(3)]);
        // Never seen: last, in the given order.
        assert_eq!(
            usage.order(&[id(9), id(8), id(3), id(2)]),
            [id(2), id(3), id(9), id(8)]
        );
        // Leaving forgets the server.
        assert!(usage.retain(|g| *g != id(2)));
        assert_eq!(usage.order(&[id(1), id(2)]), [id(1), id(2)]);
        assert!(!usage.entries.contains_key(&id(2)));
    }

    #[test]
    fn usage_fades_old_habits_and_stays_bounded() {
        let mut usage = Usage::<GuildId>::default();
        for _ in 0..150 {
            usage.record(id(1));
        }
        for _ in 0..60 {
            usage.record(id(2));
        }
        assert_eq!(usage.order(&[id(1), id(2)]), [id(1), id(2)]);
        // When a count reaches the cap every count halves, so a new favourite
        // overtakes sooner than the old total would allow.
        for _ in 0..140 {
            usage.record(id(2));
        }
        assert_eq!(usage.entries[&id(1)].uses, 75);
        assert_eq!(usage.entries[&id(2)].uses, USAGE_CAP / 2);
        assert_eq!(usage.order(&[id(1), id(2)]), [id(2), id(1)]);
        for n in 0..(USAGE_LIMIT as u32 + 20) {
            usage.see([id(100 + n)]);
        }
        assert_eq!(usage.entries.len(), USAGE_LIMIT);
        assert!(usage.entries.contains_key(&id(1)) && usage.entries.contains_key(&id(2)));
    }

    #[test]
    fn session_order_freezes_until_next_launch_and_appends_new_items() {
        let mut usage = Usage::<GuildId>::default();
        usage.see([id(1), id(2), id(3)]);
        usage.record(id(3));
        let mut session = SessionOrder::default();
        assert!(!session.is_frozen());
        let mut rail = vec![id(1), id(2), id(3)];
        session.arrange(&mut rail, |g| *g, |ids| usage.order(ids));
        assert_eq!(rail, [id(3), id(1), id(2)]);
        assert!(session.is_frozen());
        // Using another server a lot does not move it during the session.
        for _ in 0..5 {
            usage.record(id(2));
        }
        // A server joined mid-session goes last; one left disappears.
        let mut rail = vec![id(4), id(1), id(2), id(3)];
        session.arrange(&mut rail, |g| *g, |_| unreachable!("frozen"));
        assert_eq!(rail, [id(3), id(1), id(2), id(4)]);
        let mut rail = vec![id(1), id(2), id(4)];
        session.arrange(&mut rail, |g| *g, |_| unreachable!("frozen"));
        assert_eq!(rail, [id(1), id(2), id(4)]);
        // Rejoining it in the same session puts it at the end.
        let mut rail = vec![id(3), id(1), id(2), id(4)];
        session.arrange(&mut rail, |g| *g, |_| unreachable!("frozen"));
        assert_eq!(rail, [id(1), id(2), id(4), id(3)]);
        // The next launch uses the counts.
        let mut next = SessionOrder::default();
        let mut rail = vec![id(1), id(2), id(3)];
        next.arrange(&mut rail, |g| *g, |ids| usage.order(ids));
        assert_eq!(rail, [id(2), id(3), id(1)]);
    }

    #[test]
    fn conversations_list_unread_first_then_frozen_popularity() {
        let mut usage = Usage::<ConversationId>::default();
        // By title: 1, 2, 3, 4. Conversation 3 is used most, then 4.
        for _ in 0..3 {
            usage.record(id(3));
        }
        usage.record(id(4));
        let mut session = SessionOrder::default();
        let mut ids = vec![id(1), id(2), id(3), id(4)];
        session.arrange(&mut ids, |c| *c, |ids| usage.order(ids));
        assert_eq!(ids, [id(3), id(4), id(1), id(2)]);
        assert_eq!(unread_first(&ids, |_| false), ids);
        // Unread floats to the top live, keeping popularity among unread.
        let unread = [id(2), id(4)];
        assert_eq!(
            unread_first(&ids, |c| unread.contains(c)),
            [id(4), id(2), id(3), id(1)]
        );
        // Popularity stays fixed for the session even as counts change.
        for _ in 0..10 {
            usage.record(id(1));
        }
        let mut again = vec![id(1), id(2), id(3), id(4)];
        session.arrange(&mut again, |c| *c, |_| unreachable!("frozen"));
        assert_eq!(again, ids);
    }

    #[test]
    fn memory_round_trips_is_bounded_and_forgets_left_servers() {
        let mut memory = Memory::default();
        assert!(memory.remember_channel(id(1), id(10)));
        assert!(!memory.remember_channel(id(1), id(10)));
        assert!(memory.remember_channel(id(2), id(20)));
        let text = serde_json::to_string(&memory).unwrap();
        assert_eq!(Memory::load(Some(&text)), memory);
        assert_eq!(Memory::load(Some("not json")), Memory::default());
        assert_eq!(Memory::load(None), Memory::default());
        assert!(memory.retain_servers(&BTreeSet::from([id(2)])));
        assert_eq!(memory.channels.get(&id(1)), None);
        assert_eq!(memory.channels.get(&id(2)), Some(&id(20)));
        for n in 0..(SERVER_LIMIT as u32 + 10) {
            memory.remember_channel(id(100 + n), id(1));
        }
        assert_eq!(memory.channels.len(), SERVER_LIMIT);
        // The server just opened is always kept.
        assert!(
            memory
                .channels
                .contains_key(&id(100 + SERVER_LIMIT as u32 + 9))
        );
    }
}
