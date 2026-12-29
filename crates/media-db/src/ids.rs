//! Sets of file numbers, 64 to a word: a word is a group of files
//! ([`crate::blocks::MEMBERS`]).

use crate::blocks::MEMBERS;

/// Groups from here on are in no such set: a number this high is not one
/// the store gave.
pub(crate) const MAX_GROUP: u64 = 1 << 22;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Ids(Vec<u64>);

pub(crate) fn bit(id: u64) -> u64 {
    1 << (id % MEMBERS)
}

impl Ids {
    pub(crate) fn mask(&self, group: u64) -> u64 {
        let at = usize::try_from(group).unwrap_or(usize::MAX);
        self.0.get(at).copied().unwrap_or(0)
    }

    /// Puts the files of a group in the place of those there. A group that
    /// is too high is left out.
    pub(crate) fn set(&mut self, group: u64, mask: u64) {
        if group >= MAX_GROUP {
            return;
        }
        let at = group as usize;
        if at >= self.0.len() {
            if mask == 0 {
                return;
            }
            self.0.resize(at + 1, 0);
        }
        self.0[at] = mask;
    }

    pub(crate) fn insert(&mut self, id: u64) {
        let group = id / MEMBERS;
        self.set(group, self.mask(group) | bit(id));
    }

    pub(crate) fn put(&mut self, id: u64, there: bool) {
        let (group, bit) = (id / MEMBERS, bit(id));
        let mask = self.mask(group);
        self.set(group, if there { mask | bit } else { mask & !bit });
    }

    pub(crate) fn holds(&self, id: u64) -> bool {
        self.mask(id / MEMBERS) & bit(id) != 0
    }

    pub(crate) fn add(&mut self, other: &Self) {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a |= b;
        }
    }

    /// Keeps what is in both.
    pub(crate) fn keep(&mut self, other: &Self) {
        self.0.truncate(other.0.len());
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a &= b;
        }
    }

    pub(crate) fn remove(&mut self, other: &Self) {
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a &= !b;
        }
    }

    pub(crate) fn count(&self) -> u64 {
        self.0.iter().map(|m| u64::from(m.count_ones())).sum()
    }

    /// The groups that hold any, with their files.
    pub(crate) fn groups(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        let groups = self.0.iter().enumerate();
        groups
            .filter(|(_, mask)| **mask != 0)
            .map(|(group, mask)| (group as u64, *mask))
    }
}
