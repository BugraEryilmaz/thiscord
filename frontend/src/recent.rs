//! The newest messages of the conversations left open most recently, so going
//! back to one shows them at once while the server confirms the current ones.
//! In memory only. Owners clear it with everything else a session has read, on
//! a new connection and when access is lost.
use std::collections::VecDeque;

/// Conversations kept, one page of messages each.
pub const CONVERSATIONS: usize = 8;

pub struct Recent<K, V> {
    entries: VecDeque<(K, V)>,
}
impl<K, V> Default for Recent<K, V> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }
}
impl<K: PartialEq, V> Recent<K, V> {
    /// Remembers what a conversation showed when it closed, forgetting the one
    /// closed longest ago when there are too many.
    pub fn put(&mut self, key: K, value: V) {
        self.take(&key);
        self.entries.push_back((key, value));
        if self.entries.len() > CONVERSATIONS {
            self.entries.pop_front();
        }
    }
    /// Removes and returns a conversation that opens again.
    pub fn take(&mut self, key: &K) -> Option<V> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        self.entries.remove(at).map(|(_, value)| value)
    }
    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.entries.retain(|(key, _)| keep(key));
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_conversations_closed_last_and_returns_each_once() {
        let mut recent = Recent::default();
        for n in 0..CONVERSATIONS + 2 {
            recent.put(n, n * 10);
        }
        assert_eq!(recent.take(&0), None);
        assert_eq!(recent.take(&1), None);
        assert_eq!(recent.take(&2), Some(20));
        assert_eq!(recent.take(&2), None);
        // Closing one again renews it instead of adding a second entry.
        recent.put(3, 31);
        recent.put(100, 0);
        recent.put(101, 0);
        assert_eq!(recent.entries.len(), CONVERSATIONS);
        assert_eq!(recent.take(&4), None);
        assert_eq!(recent.take(&3), Some(31));
        recent.retain(|n| *n >= 100);
        assert_eq!(recent.entries.len(), 2);
        recent.clear();
        assert_eq!(recent.take(&100), None);
    }
}
