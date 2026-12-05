//! Which pages of the file hold nothing anyone can read, and which will once nobody holds what they were.
//!
//! **Free extents.** A run of free pages is one extent, whatever freed its pages and in whatever order: giving
//! pages back joins them to the free pages on either side. Extents are found by where they are, to be joined,
//! and by how long they are, so that the smallest that holds a run is found without looking at the others.
//!
//! **The queue.** A page a commit stops using is still what the commit before it reads, and every commit before
//! that back to the one that wrote it. So it waits, under the number of the commit that stopped using it, and is
//! free once nothing holds a commit before that one. That is the whole rule: [`Space::release`] is told the oldest
//! commit anything holds.
//!
//! Nothing here reads the file or knows what a page is. What is free is kept in memory: the file has no place
//! that says it until there is a checkpoint to say it in, which is a later stage's.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// Pages one after another: the first, and how many.
pub type Extent = (u64, u64);

/// The free pages of a file and the pages waiting to be.
#[derive(Clone, Default, Debug)]
pub struct Space {
    /// Each free extent, by its first page. No two touch.
    free: BTreeMap<u64, u64>,
    /// The same extents by how long they are.
    sizes: BTreeSet<(u64, u64)>,
    /// What each commit stopped using.
    queued: BTreeMap<u64, Vec<Extent>>,
    /// What is leased, and the parts of it that are free: held out, and given to nothing meanwhile.
    leased: Vec<Extent>,
    out: Vec<Extent>,
    /// The page from which on what is free is held out as what is leased is: a vacuum's ceiling, while its commit is made.
    ceiling: Option<u64>,
}

impl Space {
    /// A file with nothing free and nothing waiting.
    #[must_use]
    pub fn new() -> Space {
        Space::default()
    }

    fn insert(&mut self, first: u64, pages: u64) {
        self.free.insert(first, pages);
        self.sizes.insert((pages, first));
    }

    fn remove(&mut self, first: u64, pages: u64) {
        self.free.remove(&first);
        self.sizes.remove(&(pages, first));
    }

    /// Make pages free, joined to the free pages on either side of them. They are pages that were not free.
    pub fn give(&mut self, (mut first, mut pages): Extent) {
        if pages == 0 {
            return;
        }
        debug_assert!(
            self.free.range(..first + pages).next_back().is_none_or(|(&at, &held)| at + held <= first),
            "pages {first}..{} are given, and some of them are free",
            first + pages
        );
        if let Some((&before, &held)) = self.free.range(..first).next_back()
            && before + held == first
        {
            self.remove(before, held);
            (first, pages) = (before, held + pages);
        }
        if let Some(&held) = self.free.get(&(first + pages)) {
            self.remove(first + pages, held);
            pages += held;
        }
        self.insert(first, pages);
    }

    /// Take `pages` pages one after another from the smallest free extent that holds them, the lowest of those
    /// that are as small, and say which is the first: or nothing, if no extent holds them.
    pub fn take(&mut self, pages: u64) -> Option<u64> {
        let &(held, first) = self.sizes.range((pages, 0)..).next()?;
        self.remove(first, held);
        if held > pages {
            self.insert(first + pages, held - pages);
        }
        Some(first)
    }

    /// Take `pages` pages one after another from the lowest free extent that holds them, and say which is the first: or
    /// nothing, if no extent holds them.
    pub fn take_lowest(&mut self, pages: u64) -> Option<u64> {
        let (first, held) = self.free().find(|&(_, held)| held >= pages)?;
        self.remove(first, held);
        if held > pages {
            self.insert(first + pages, held - pages);
        }
        Some(first)
    }

    /// Take the largest free extent, whole, the lowest of those that are as large: or nothing, if nothing is free.
    pub fn take_largest(&mut self) -> Option<Extent> {
        let &(pages, _) = self.sizes.iter().next_back()?;
        let &(_, first) = self.sizes.range((pages, 0)..).next()?;
        self.remove(first, pages);
        Some((first, pages))
    }

    /// Hold out what is free of these extents, or comes to be, and let back what was held out before: none of it is
    /// given out.
    pub fn hold_out(&mut self, leased: &[Extent]) {
        self.leased = leased.to_vec();
        self.hold_out_again();
    }

    /// Hold out what is free from `ceiling` on, or comes to be, as well as what is leased; or, with none, let it back.
    pub fn hold_out_past(&mut self, ceiling: Option<u64>) {
        self.ceiling = ceiling;
        self.hold_out_again();
    }

    /// What is leased.
    #[must_use]
    pub fn leased(&self) -> &[Extent] {
        &self.leased
    }

    fn hold_out_again(&mut self) {
        for extent in core::mem::take(&mut self.out) {
            self.give(extent);
        }
        let past = self.ceiling.map(|ceiling| (ceiling, u64::MAX - ceiling));
        for (first, pages) in self.leased.clone().into_iter().chain(past) {
            let end = first + pages;
            let over: Vec<Extent> = self.free().filter(|&(at, held)| at < end && first < at + held).collect();
            for (at, held) in over {
                self.remove(at, held);
                let (from, to) = (first.max(at), end.min(at + held));
                if at < from {
                    self.insert(at, from - at);
                }
                if to < at + held {
                    self.insert(to, at + held - to);
                }
                self.out.push((from, to - from));
            }
        }
    }

    /// Take an extent out of what is held out: it is the tree's. What else of what held it out is free, unless something
    /// still leased has it.
    pub fn claim(&mut self, (first, pages): Extent) {
        let end = first + pages;
        let out: Vec<Extent> = core::mem::take(&mut self.out);
        for (at, held) in out {
            if at < end && first < at + held {
                // What of it is not this extent is free, held out again below if it is leased yet.
                [(at, first.saturating_sub(at).min(held)), (end.max(at), (at + held).saturating_sub(end.max(at)))]
                    .into_iter()
                    .filter(|(_, pages)| *pages > 0)
                    .for_each(|extent| self.give(extent));
            } else {
                self.out.push((at, held));
            }
        }
        self.hold_out_again();
    }

    /// The free extents, with what is held out among them, whatever holds it out: what a commit says is free. What is
    /// held out is free and is not among the free extents, which [`Space::give`] holds to.
    #[must_use]
    pub fn free_and_out(&self) -> Vec<Extent> {
        let mut all = self.clone();
        for extent in core::mem::take(&mut all.out) {
            all.give(extent);
        }
        all.free().collect()
    }

    /// How many extents [`Space::free_and_out`] can come to, at most.
    #[must_use]
    pub fn most_free(&self) -> usize {
        self.free.len() + self.out.len()
    }

    /// The first page of the smallest free extent that holds `pages` pages, the lowest of those that are as small, if one
    /// does. It stays free.
    #[must_use]
    pub fn smallest(&self, pages: u64) -> Option<u64> {
        self.sizes.range((pages, 0)..).next().map(|&(_, first)| first)
    }

    /// Have pages wait that `commit` stopped using.
    pub fn queue(&mut self, commit: u64, extent: Extent) {
        if extent.1 > 0 {
            self.queued.entry(commit).or_default().push(extent);
        }
    }

    /// Make free what every commit up to `oldest` stopped using, `oldest` being the oldest commit anything holds.
    pub fn release(&mut self, oldest: u64) {
        while let Some(entry) = self.queued.first_entry().filter(|entry| *entry.key() <= oldest) {
            for extent in entry.remove() {
                self.give(extent);
            }
            // A replay releases what waited in its checkpoint, and some of that is free by the newest commit and leased.
            if !self.leased.is_empty() || self.ceiling.is_some() {
                self.hold_out_again();
            }
        }
    }

    /// The free extents, in the order they lie in.
    pub fn free(&self) -> impl Iterator<Item = Extent> + '_ {
        self.free.iter().map(|(&first, &pages)| (first, pages))
    }

    /// What is waiting: the commit that stopped using it, and the pages.
    pub fn queued(&self) -> impl Iterator<Item = (u64, Extent)> + '_ {
        self.queued.iter().flat_map(|(&commit, extents)| extents.iter().map(move |&extent| (commit, extent)))
    }

    /// How many pages are free.
    #[must_use]
    pub fn free_pages(&self) -> u64 {
        self.free.values().sum()
    }
}
