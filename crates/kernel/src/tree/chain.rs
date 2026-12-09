//! What a commit says of the file's space, as a chain of pages each a change (`docs/design.md`, What a commit says of
//! the space; the model is `space_log.rs`).
//!
//! A commit writes what it changed of the space, as it was said by the commit before, in pages that name the page
//! before them: one at least, which says the end alone where nothing else changed. Where the chain's pages after its
//! whole have come to as many as the whole was, a commit writes all of the space instead, as a change from nothing,
//! and begins the chain again; the chain before waits under it, as any page a commit stops using. A writer in another
//! process follows the newest commit under the writer lock by reading back from its newest page, each page held to
//! what the page after it names, to a page of exactly the commit it has the space of, and doing what each page after
//! it says; reaching the chain's first page instead, it does all of it from nothing.

use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;

use hardwood_format::branch::Child;
use hardwood_format::hash::Blake3;
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;
use hardwood_format::space::{self, Before, Change};
use hardwood_format::{Malformed, PageNumber};

use super::{Db, Error, FULL, own};

use crate::space::{Extent, Space};
use crate::system::File;

/// How many rounds of taking pages a commit's chain is given to find as many as its change needs. A round takes what
/// the change then needs. A page taken from what is free changes one free extent at most, said as one gone and one
/// come, 32 bytes, and one from the end of the file changes the end alone; a page of 4 KiB or more says over a hundred
/// such, so each round needs at most a hundredth as many more pages as the one before took, and any change is found in
/// a handful of rounds.
pub(super) const ROUNDS: usize = 64;

/// What a commit said of the file's space, and the chain it said it in.
#[derive(Clone, Debug, Default)]
pub(super) struct Said {
    /// The commit.
    pub(super) seq: Seq,
    /// How many pages had been given out.
    end: u64,
    /// The free extents, in the order they lie in.
    free: Vec<Extent>,
    /// The waiting extents, in order of commit and then of place.
    waiting: Vec<(u64, Extent)>,
    /// The dropped subtrees, in the order they were dropped.
    dropped: Vec<(u64, Child, u8)>,
    /// The chain's pages, its first first.
    pub(super) chain: Vec<Before>,
    /// How many of the chain's first pages are its whole: the change from nothing it began with.
    whole: usize,
}

/// What is so of the space now, as a commit would say it.
struct Now {
    end: u64,
    free: Vec<Extent>,
    waiting: Vec<(u64, Extent)>,
    dropped: Vec<(u64, Child, u8)>,
}

/// What changed from one saying of the space to another.
#[derive(Default)]
struct Diff {
    free_out: Vec<Extent>,
    free_in: Vec<Extent>,
    waiting_out: Vec<(u64, Extent)>,
    waiting_in: Vec<(u64, Extent)>,
    dropped_out: Vec<(u64, Child, u8)>,
    dropped_in: Vec<(u64, Child, u8)>,
}

/// What is in `before` and not in `after`, and what is in `after` and not in `before`, of two lists in order.
fn sorted_diff<T: Ord + Copy>(before: &[T], after: &[T]) -> (Vec<T>, Vec<T>) {
    let (mut out, mut into) = (Vec::new(), Vec::new());
    let (mut at, mut to) = (0, 0);
    while at < before.len() || to < after.len() {
        match (before.get(at), after.get(to)) {
            (Some(one), Some(other)) if one == other => (at, to) = (at + 1, to + 1),
            (Some(one), Some(other)) if one < other => {
                out.push(*one);
                at += 1;
            }
            (Some(one), None) => {
                out.push(*one);
                at += 1;
            }
            (_, Some(other)) => {
                into.push(*other);
                to += 1;
            }
            (None, None) => unreachable!("one is left"),
        }
    }
    (out, into)
}

/// A dropped subtree as it is told from the rest: the commit that dropped it, and its root's page.
fn which(&(commit, child, _): &(u64, Child, u8)) -> (u64, u64) {
    (commit, child.page.get())
}

impl Diff {
    fn between(before: &Said, after: &Now) -> Diff {
        let (free_out, free_in) = sorted_diff(&before.free, &after.free);
        let (waiting_out, waiting_in) = sorted_diff(&before.waiting, &after.waiting);
        let had: BTreeSet<(u64, u64)> = before.dropped.iter().map(which).collect();
        let has: BTreeSet<(u64, u64)> = after.dropped.iter().map(which).collect();
        let dropped_out = before.dropped.iter().filter(|dropped| !has.contains(&which(dropped))).copied().collect();
        let dropped_in = after.dropped.iter().filter(|dropped| !had.contains(&which(dropped))).copied().collect();
        Diff { free_out, free_in, waiting_out, waiting_in, dropped_out, dropped_in }
    }

    fn change(&self, end: u64) -> Change<'_> {
        Change {
            end,
            free_out: &self.free_out,
            free_in: &self.free_in,
            waiting_out: &self.waiting_out,
            waiting_in: &self.waiting_in,
            dropped_out: &self.dropped_out,
            dropped_in: &self.dropped_in,
        }
    }
}

/// A saying of the space being built up from the pages of a chain, one after another.
struct Building {
    end: u64,
    free: BTreeSet<Extent>,
    waiting: BTreeSet<(u64, Extent)>,
    dropped: Vec<(u64, Child, u8)>,
}

impl Building {
    fn from(said: &Said) -> Building {
        Building {
            end: said.end,
            free: said.free.iter().copied().collect(),
            waiting: said.waiting.iter().copied().collect(),
            dropped: said.dropped.clone(),
        }
    }

    /// Do what a page says: what leaves a list was in it, and what joins it was not, or the chain is not one.
    fn apply(&mut self, page: &space::Space<'_>) -> Result<(), Malformed> {
        self.end = page.end;
        for extent in page.free_out() {
            self.free.remove(&extent).then_some(()).ok_or(Malformed::Reserved)?;
        }
        for extent in page.free_in() {
            self.free.insert(extent).then_some(()).ok_or(Malformed::Reserved)?;
        }
        for entry in page.waiting_out() {
            self.waiting.remove(&entry).then_some(()).ok_or(Malformed::Reserved)?;
        }
        for entry in page.waiting_in() {
            self.waiting.insert(entry).then_some(()).ok_or(Malformed::Reserved)?;
        }
        let out: BTreeSet<(u64, u64)> = page.dropped_out().map(|dropped| which(&dropped)).collect();
        let before = self.dropped.len();
        self.dropped.retain(|dropped| !out.contains(&which(dropped)));
        if before - self.dropped.len() != out.len() {
            return Err(Malformed::Reserved);
        }
        let had: BTreeSet<(u64, u64)> = self.dropped.iter().map(which).collect();
        for dropped in page.dropped_in() {
            if had.contains(&which(&dropped)) {
                return Err(Malformed::Reserved);
            }
            self.dropped.push(dropped);
        }
        Ok(())
    }

    /// What it comes to, held to what a commit's space is: its extents within the end, and the free ones none
    /// touching another.
    fn done(self, seq: Seq, chain: Vec<Before>, whole: usize) -> Result<Said, Malformed> {
        let mut after = 1;
        for &(first, pages) in &self.free {
            if first < after || first + pages > self.end {
                return Err(Malformed::Reserved);
            }
            after = first + pages + 1;
        }
        if self.waiting.iter().any(|&(_, (first, pages))| first + pages > self.end) {
            return Err(Malformed::Reserved);
        }
        Ok(Said {
            seq,
            end: self.end,
            free: self.free.into_iter().collect(),
            waiting: self.waiting.into_iter().collect(),
            dropped: self.dropped,
            chain,
            whole,
        })
    }
}

impl<F: File> Db<F> {
    /// What is so of the space now, as a commit says it: what is leased is free by what a commit says, since its
    /// lease is all that keeps it, and may end with no link.
    fn now(&self) -> Now {
        let mut waiting: Vec<(u64, Extent)> = self.space.queued().collect();
        waiting.sort_unstable();
        Now { end: self.store.end(), free: self.space.free_and_out(), waiting, dropped: self.dropped.clone() }
    }

    /// Write what the commit `seq`, numbered `number`, changed of the file's space, after everything else it
    /// wrote, and say where its chain now ends.
    ///
    /// Its pages are taken first, one at a time, each the first page of the smallest free extent, or else from the
    /// end of the file: a page that is an extent of its own takes one entry out of what is free. Taking them changes
    /// what is free, so the change is found again with them taken, and more taken while it needs more; what it says
    /// is so with its own pages taken.
    pub(super) fn write_space(&mut self, seq: Seq, number: u64) -> Result<Spill, Error> {
        let said = self.said.take();
        let written = self.write_space_after(seq, number, said.as_ref());
        match written {
            Ok((spill, now)) => {
                self.said = Some(now);
                Ok(spill)
            }
            Err(refused) => {
                self.said = said;
                Err(refused)
            }
        }
    }

    fn write_space_after(&mut self, seq: Seq, number: u64, said: Option<&Said>) -> Result<(Spill, Said), Error> {
        let size = self.store.page_size();
        // The chain is begun again once its pages after its whole are as many as the whole was when it began.
        let again = said.is_none_or(|said| said.chain.len() - said.whole >= said.whole);
        let nothing = Said::default();
        let from = match said {
            Some(said) if !again => said,
            Some(said) => {
                // The chain before waits as any page a commit stops using: a checkpoint a recovery may go back to may
                // name it.
                for before in &said.chain {
                    self.space.queue(number, (before.page.get(), 1));
                }
                &nothing
            }
            None => &nothing,
        };
        // Taking its pages changes what the change says, so it is found again with them taken, and more are taken
        // while it needs more. A page taken changes at most one extent of what is free, a few bytes of a page's change,
        // so each round needs far fewer more than the one before, and the rounds are few. They are counted, and each
        // round's pages too, so that no change to how either ends can keep a commit from ending.
        let mut taken: Vec<u64> = Vec::new();
        let mut found = None;
        for round in 1..=ROUNDS {
            let now = self.now();
            let diff = Diff::between(from, &now);
            let needs = diff.change(now.end).pages(size);
            if taken.len() >= needs {
                found = Some((now, diff));
                self.rounds = self.rounds.max(round);
                break;
            }
            for _ in taken.len()..needs {
                let page = match self.space.take(1) {
                    Some(page) => page,
                    None => own(&mut self.store)?.take(1)?.get(),
                };
                taken.push(page);
            }
        }
        let (now, diff) = found.expect("a commit's chain pages are found in a few rounds");
        let mut chain = match said {
            Some(said) if !again => said.chain.clone(),
            _ => Vec::new(),
        };
        let mut left = Some(diff.change(now.end));
        let mut last = Vec::new();
        for page in taken {
            // Pages taken that the change does not fill say the end alone.
            let part = match left {
                Some(change) => {
                    let (here, rest) = change.split(size);
                    left = rest;
                    here
                }
                None => Change { end: now.end, ..Change::default() },
            };
            let mut bytes = vec![0; size];
            let checksum = space::write(&mut bytes, seq, chain.last().copied(), &part);
            let page = PageNumber::new(page).ok_or(FULL)?;
            own(&mut self.store)?.write_spilled(page, &bytes)?;
            chain.push(Before { page, checksum, stamp: seq });
            last = bytes;
        }
        debug_assert!(left.is_none(), "every part has a page");
        let newest = *chain.last().expect("a commit writes a page at least");
        let spill = Spill { len: (chain.len() * size) as u64, page: newest.page, hash: Blake3::of(&last), head: false };
        let whole = match said {
            Some(said) if !again => said.whole,
            _ => chain.len(),
        };
        let said = Said { seq, end: now.end, free: now.free, waiting: now.waiting, dropped: now.dropped, chain, whole };
        Ok((spill, said))
    }

    /// Read a page of a chain, as the page after it names it or, for its newest, as its commit's words do.
    fn chain_page(&mut self, page: PageNumber, held: Result<Before, [u8; 16]>) -> Result<Vec<u8>, Error> {
        let mut bytes = vec![0; self.store.page_size()];
        self.store.read_spilled(page, 0, &mut bytes)?;
        // Held to what names it before anything it says is believed: a page written over is not the page named.
        let whole = match held {
            Ok(named) => {
                let carried = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
                carried == named.checksum && bytes[8..16] == named.stamp.to_bytes()
            }
            Err(hash) => Blake3::of(&bytes) == hash,
        };
        if !whole {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        space::read(&bytes)?;
        Ok(bytes)
    }

    /// Have the file's space be what a commit wrote of it: its free extents, what waits, what was dropped and
    /// not yet read, and how far pages have been given out. What a writer that did not make that commit has
    /// before it builds on it, under the writer lock, so no commit begins the chain again under it.
    ///
    /// # Errors
    ///
    /// [`Error::NotTheTree`] for a chain that is not one, and what the page store refuses. The space is then as it
    /// was. [`Error::Reading`] for a reader's tree, which has no space: refused by its first change to the store.
    pub fn adopt_space(&mut self, spill: Spill) -> Result<(), Error> {
        let end = self.store.end();
        match self.read_chain(spill) {
            Ok(said) => {
                let mut space = Space::new();
                said.free.iter().for_each(|extent| space.give(*extent));
                said.waiting.iter().for_each(|(commit, extent)| space.queue(*commit, *extent));
                own(&mut self.store)?.given_out(said.end)?;
                self.space = space;
                self.dropped = said.dropped.clone();
                self.said = Some(said);
                Ok(())
            }
            Err(refused) => {
                own(&mut self.store)?.given_out(end)?;
                Err(refused)
            }
        }
    }

    /// Read a commit's chain back from its newest page, to the newest page of the commit this process has the space
    /// of, or else to its first, and say what it comes to.
    fn read_chain(&mut self, spill: Spill) -> Result<Said, Error> {
        let size = self.store.page_size() as u64;
        if spill.len == 0 || !spill.len.is_multiple_of(size) {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let count = spill.len / size;
        let has = self.said.as_ref().and_then(|said| Some((said.seq, *said.chain.last()?)));
        // Newest first.
        let mut read: Vec<(Before, Vec<u8>)> = Vec::new();
        let (mut page, mut held) = (spill.page, Err(spill.hash));
        let mut stopped = false;
        loop {
            if read.len() as u64 >= count {
                return Err(Error::NotTheTree(Malformed::Reserved));
            }
            // Pages past the end this process knew of are given out to be read: the commit's end is past them.
            if self.store.end() <= page.get() {
                own(&mut self.store)?.given_out(page.get() + 1)?;
            }
            let bytes = self.chain_page(page, held)?;
            let page_read = space::read(&bytes)?;
            let checksum = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
            let this = Before { page, checksum, stamp: page_read.stamp };
            if has.is_some_and(|(seq, last)| seq == page_read.stamp && last == this) {
                stopped = true;
                break;
            }
            let before = page_read.before;
            read.push((this, bytes));
            match before {
                Some(before) => (page, held) = (before.page, Ok(before)),
                None => break,
            }
        }
        let Some((newest, _)) = read.first().map(|(this, bytes)| (*this, bytes)) else {
            // The commit this process has is the newest: nothing changed.
            return Ok(self.said.clone().expect("it has one"));
        };
        let (mut building, mut chain, whole) = match (stopped, &self.said) {
            (true, Some(said)) => (Building::from(said), said.chain.clone(), said.whole),
            _ => {
                let first = read.last().expect("a page was read").0.stamp;
                let whole = read.iter().filter(|(this, _)| this.stamp == first).count();
                (Building::from(&Said::default()), Vec::new(), whole)
            }
        };
        for (this, bytes) in read.iter().rev() {
            building.apply(&space::read(bytes)?)?;
            chain.push(*this);
        }
        if chain.len() as u64 != count {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        Ok(building.done(newest.stamp, chain, whole)?)
    }

    /// Write again each page of the newest commit's chain stamped after `since` and not after `to`, read back and
    /// held to what the page after it names, whatever this process had believed of it.
    pub(super) fn write_space_again(&mut self, spill: Spill, since: Seq, to: Seq) -> Result<(), Error> {
        let (mut page, mut held) = (spill.page, Err(spill.hash));
        loop {
            let bytes = self.chain_page(page, held)?;
            let read = space::read(&bytes)?;
            // A chain's stamps only grow from its first page to its newest.
            if read.stamp <= since {
                return Ok(());
            }
            if read.stamp <= to {
                own(&mut self.store)?.write_spilled(page, &bytes)?;
            }
            match read.before {
                Some(before) => (page, held) = (before.page, Ok(before)),
                None => return Ok(()),
            }
        }
    }
}
