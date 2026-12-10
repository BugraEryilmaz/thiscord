//! Per-account, per-device navigation memory (`docs/navigation.md`): the last
//! text channel read in each server. Presentation only: the backend still
//! authorizes every view, so remembered IDs are hints, never access grants.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiscord_shared::{
    ChannelId, GuildId,
    permissions::{Category, Channel, ChannelKind},
};

/// Servers remembered at most; servers you left are dropped first.
pub const SERVER_LIMIT: usize = 256;

/// Saved in `localStorage` under [`storage_key`]. Unknown or broken values
/// load as an empty memory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// The last text channel opened in each server.
    pub channels: BTreeMap<GuildId, ChannelId>,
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
