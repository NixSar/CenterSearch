//! Finds an entry by the key its indexer gave it.
//!
//! Keys are kept in one sorted list, which costs 12 bytes per entry instead
//! of the 17 or more of a hash table. Indexers mostly report keys in rising
//! order (NTFS reads its file table front to back), so new keys are simply
//! added at the end. Keys arriving out of order wait in a small table and
//! are merged into the list in one pass once there are enough of them.
//! Removed keys are marked and cleared out at the same time.

use std::collections::HashMap;

/// Out-of-order keys held before they are merged into the sorted list.
const RECENT_LIMIT: usize = 65_536;

/// Marks a removed key in the sorted list.
const GONE: u32 = u32::MAX;

#[derive(Debug, Clone, Default)]
pub(crate) struct KeyTable {
    keys: Vec<u64>,
    ids: Vec<u32>,
    /// Keys in `keys` marked as removed.
    gone: usize,
    recent: HashMap<u64, u32>,
}

impl KeyTable {
    /// A table holding `pairs`. `Err` with the first key listed twice.
    pub(crate) fn from_pairs(mut pairs: Vec<(u64, u32)>) -> Result<Self, u64> {
        pairs.sort_unstable();
        if let Some(w) = pairs.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(w[0].0);
        }
        let (keys, ids) = pairs.into_iter().unzip();
        Ok(Self {
            keys,
            ids,
            gone: 0,
            recent: HashMap::new(),
        })
    }

    pub(crate) fn get(&self, key: u64) -> Option<u32> {
        if let Some(&id) = self.recent.get(&key) {
            return Some(id);
        }
        let i = self.keys.binary_search(&key).ok()?;
        (self.ids[i] != GONE).then_some(self.ids[i])
    }

    /// Adds or replaces `key`.
    pub(crate) fn insert(&mut self, key: u64, id: u32) {
        if let Ok(i) = self.keys.binary_search(&key) {
            if self.ids[i] == GONE {
                self.gone -= 1;
            }
            self.ids[i] = id;
        } else if self.keys.last().is_none_or(|&last| last < key) {
            // Keys in `recent` are all below the last listed key, so this one
            // cannot be there.
            self.keys.push(key);
            self.ids.push(id);
        } else {
            self.recent.insert(key, id);
            self.tidy();
        }
    }

    pub(crate) fn remove(&mut self, key: u64) -> Option<u32> {
        if let Some(id) = self.recent.remove(&key) {
            return Some(id);
        }
        let i = self.keys.binary_search(&key).ok()?;
        let id = std::mem::replace(&mut self.ids[i], GONE);
        if id == GONE {
            return None;
        }
        self.gone += 1;
        self.tidy();
        Some(id)
    }

    /// Merges waiting keys in and drops removed ones, once either pile is
    /// large enough to be worth one pass over the list.
    fn tidy(&mut self) {
        if self.recent.len() <= RECENT_LIMIT && self.gone <= RECENT_LIMIT.max(self.keys.len() / 4) {
            return;
        }
        let mut add: Vec<(u64, u32)> = self.recent.drain().collect();
        add.sort_unstable();
        let size = self.keys.len() - self.gone + add.len();
        let (mut keys, mut ids) = (Vec::with_capacity(size), Vec::with_capacity(size));
        let mut add = add.into_iter().peekable();
        for (&key, &id) in self.keys.iter().zip(&self.ids) {
            while let Some(&(k, i)) = add.peek() {
                if k >= key {
                    break;
                }
                keys.push(k);
                ids.push(i);
                add.next();
            }
            if id != GONE {
                keys.push(key);
                ids.push(id);
            }
        }
        for (k, i) in add {
            keys.push(k);
            ids.push(i);
        }
        self.keys = keys;
        self.ids = ids;
        self.gone = 0;
    }

    /// Memory held, in bytes, roughly.
    pub(crate) fn memory_bytes(&self) -> usize {
        self.keys.capacity() * 8 + self.ids.capacity() * 4 + self.recent.capacity() * 13
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_in_any_order_are_found_and_removed() {
        let mut t = KeyTable::default();
        // Rising, then falling keys, enough to force several merges.
        for k in 0..100_000u64 {
            t.insert(k * 2, k as u32);
        }
        for k in (0..100_000u64).rev() {
            t.insert(k * 2 + 1, k as u32 + 1_000_000);
        }
        for k in 0..100_000u64 {
            assert_eq!(t.get(k * 2), Some(k as u32));
            assert_eq!(t.get(k * 2 + 1), Some(k as u32 + 1_000_000));
        }
        for k in 0..150_000u64 {
            assert!(t.remove(k).is_some());
        }
        assert_eq!(t.remove(3), None);
        assert_eq!(t.get(149_999), None);
        assert_eq!(t.get(150_000), Some(75_000));
        // A removed key can come back.
        t.insert(10, 7);
        assert_eq!(t.get(10), Some(7));
        assert_eq!(
            KeyTable::from_pairs(vec![(5, 1), (2, 0), (5, 3)]).err(),
            Some(5)
        );
    }

    #[test]
    fn waiting_keys_and_removals_alone_are_handled() {
        let mut t = KeyTable::default();
        t.insert(100, 1);
        // Out of order: waits in `recent`.
        t.insert(50, 2);
        assert_eq!(t.remove(50), Some(2));
        assert_eq!(t.get(50), None);
        t.insert(50, 3);
        assert_eq!(t.get(50), Some(3));
        // Enough removals alone clear the removed keys out.
        for k in 1_000..200_000u64 {
            t.insert(k, k as u32);
        }
        for k in 1_000..150_000u64 {
            assert_eq!(t.remove(k), Some(k as u32));
        }
        assert!(t.keys.len() < 199_000, "removed keys were not cleared");
        assert_eq!(t.get(149_999), None);
        assert_eq!(t.get(150_000), Some(150_000));
        assert_eq!(t.get(50), Some(3));
        assert_eq!(t.get(100), Some(1));
    }
}
