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
//!
//! What a commit changed is what the space kept of what changed as it changed (`Space::changed`), and not what is
//! found by comparing the space with what the commit before said, which reads all of both. In a build that checks
//! itself, the two are held to be the same at every commit.

use alloc::collections::{BTreeMap, BTreeSet};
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
/// the change then needs. A page taken from what is free is taken from the head of an extent (`Space::take`,
/// `Space::take_head`), so it changes that extent alone and never splits one: said as one gone and one come, 32 bytes.
/// One from the end of the file changes the end alone. So the pages a round takes add at most 32 bytes each to the
/// change, at the head of its lists. What a change takes of pages is its bytes and what each page leaves unfilled at
/// its end; a page within one list leaves the same whatever came before it, so entries added change what is left
/// unfilled only on the pages where one list gives way to the next, five at most, by less than the largest entry each
/// (59 bytes). A round that took `Δ` pages makes the next need at most `⌈(32·Δ + 5·59) / room⌉` more, `room` being what a
/// page holds of the lists (4,042 bytes of a 4 KiB page): no more than `⌈Δ / b⌉` for `b = ⌊(room − 5·59) / 32⌋`, 117.
/// Rounding up never reaches none by itself: what ends it is slack. A round that takes one page leaves at least
/// `room − 32·Δ − 5·59` unfilled, `Δ` being what the round before took, and the next round fits there and takes none, or
/// where `Δ` was over a hundred and six, takes one more page and the round after it none. So a commit whose first round
/// takes `p` pages is found in at most `3 + ⌈log_b p⌉` rounds (`crates/kernel/tests/left.rs`), three for a chain of up
/// to 117 pages. The last round takes no page, and still finds the change: where the chain begins again, it looks at
/// every extent as each round before did, and its looks are counted in that bound. The bound here only makes sure no
/// change to how either ends keeps a commit from ending.
pub(super) const ROUNDS: usize = 64;

/// What a commit said of the file's space, and the chain it said it in. What it said is free and waits is what the
/// space is with what changed since undone (`Space::as_said`).
#[derive(Clone, Debug, Default)]
pub(super) struct Said {
    /// The commit.
    pub(super) seq: Seq,
    /// How many pages had been given out.
    end: u64,
    /// The dropped subtrees, in the order they were dropped.
    dropped: Vec<(u64, Child, u8)>,
    /// The chain's pages, its first first.
    pub(super) chain: Vec<Before>,
    /// How many of the chain's first pages are its whole: the change from nothing it began with.
    whole: usize,
    /// What it said is free and waits, whole: here only to hold what the space kept of what changed to what
    /// comparing finds (`Diff::between`), and no state. A build that does not check itself never computes it.
    #[cfg(debug_assertions)]
    lists: (Vec<Extent>, Vec<(u64, Extent)>),
}

/// What is so of the space now, as a commit would say it, whole.
struct Now {
    free: Vec<Extent>,
    waiting: Vec<(u64, Extent)>,
}

/// What changed from one saying of the space to another.
#[derive(Default, Debug, PartialEq, Eq)]
struct Diff {
    free_out: Vec<Extent>,
    free_in: Vec<Extent>,
    waiting_out: Vec<(u64, Extent)>,
    waiting_in: Vec<(u64, Extent)>,
    dropped_out: Vec<(u64, Child, u8)>,
    dropped_in: Vec<(u64, Child, u8)>,
}

/// What is in `before` and not in `after`, and what is in `after` and not in `before`, of two lists in order.
#[cfg(debug_assertions)]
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

/// A dropped subtree: the commit that dropped it, its root as its parent said it, and its level.
type Dropped = (u64, Child, u8);

/// The dropped subtrees in `before` and not in `after`, and those in `after` and not in `before`, each in its order.
fn dropped_diff(before: &[Dropped], after: &[Dropped]) -> (Vec<Dropped>, Vec<Dropped>) {
    let had: BTreeSet<(u64, u64)> = before.iter().map(which).collect();
    let has: BTreeSet<(u64, u64)> = after.iter().map(which).collect();
    let out = before.iter().filter(|dropped| !has.contains(&which(dropped))).copied().collect();
    let into = after.iter().filter(|dropped| !had.contains(&which(dropped))).copied().collect();
    (out, into)
}

impl Diff {
    /// What changed since `said`, as the space kept it as it changed.
    fn since(said: &Said, space: &Space, dropped: &[(u64, Child, u8)]) -> Diff {
        let changed = space.changed();
        let (dropped_out, dropped_in) = dropped_diff(&said.dropped, dropped);
        Diff {
            free_out: changed.free_out.iter().copied().collect(),
            free_in: changed.free_in.iter().copied().collect(),
            waiting_out: changed.waiting_out.iter().copied().collect(),
            waiting_in: changed.waiting_in.iter().copied().collect(),
            dropped_out,
            dropped_in,
        }
    }

    /// All of the space, as a change from nothing.
    fn whole(now: Now, dropped: &[(u64, Child, u8)]) -> Diff {
        Diff { free_in: now.free, waiting_in: now.waiting, dropped_in: dropped.to_vec(), ..Diff::default() }
    }

    /// What changed from what `before` said to what is so `now`, found by comparing them whole.
    #[cfg(debug_assertions)]
    fn between(before: &Said, now: &Now, dropped: &[(u64, Child, u8)]) -> Diff {
        let (free_out, free_in) = sorted_diff(&before.lists.0, &now.free);
        let (waiting_out, waiting_in) = sorted_diff(&before.lists.1, &now.waiting);
        let (dropped_out, dropped_in) = dropped_diff(&before.dropped, dropped);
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
    /// What `said` said, the space having kept what changed since.
    fn from(said: &Said, space: &Space) -> Building {
        let (free, waiting) = space.as_said();
        #[cfg(debug_assertions)]
        assert!(
            free.iter().eq(&said.lists.0) && waiting.iter().eq(&said.lists.1),
            "what the space was when it was said is what was said"
        );
        Building { end: said.end, free, waiting, dropped: said.dropped.clone() }
    }

    /// Nothing.
    fn empty() -> Building {
        Building { end: 0, free: BTreeSet::new(), waiting: BTreeSet::new(), dropped: Vec::new() }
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
    /// touching another; and what it says is free and waits.
    fn done(self, seq: Seq, chain: Vec<Before>, whole: usize) -> Result<Read, Malformed> {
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
        let (free, waiting): (Vec<Extent>, Vec<(u64, Extent)>) =
            (self.free.into_iter().collect(), self.waiting.into_iter().collect());
        let said = Said {
            seq,
            end: self.end,
            dropped: self.dropped,
            chain,
            whole,
            #[cfg(debug_assertions)]
            lists: (free.clone(), waiting.clone()),
        };
        Ok(Read { said, free, waiting })
    }
}

/// A commit's chain as it is read: what it said, and what it said is free and waits.
struct Read {
    said: Said,
    free: Vec<Extent>,
    waiting: Vec<(u64, Extent)>,
}

impl<F: File> Db<F> {
    /// What is so of the space now, as a commit says it, whole: what is leased is free by what a commit says, since
    /// its lease is all that keeps it, and may end with no link.
    fn now(&self) -> Now {
        let mut waiting: Vec<(u64, Extent)> = self.space.queued().collect();
        waiting.sort_unstable();
        Now { free: self.space.told().collect(), waiting }
    }

    /// Write what the commit `seq`, numbered `number`, changed of the file's space, after everything else it
    /// wrote, and say where its chain now ends.
    ///
    /// Its pages are taken first, one at a time, each the first page of the smallest free extent, or else from the
    /// end of the file: a page that is an extent of its own takes one entry out of what is free. Taking them changes
    /// what is free, so the change is found again with them taken, and more taken while it needs more; what it says
    /// is so with its own pages taken.
    /// Lay out the chain's pages for the commit numbered `number`, into `pages` with the commit's own, to be written
    /// with them in its runs (W3b). Neither is synced or named before the commit's record, so which goes first changes
    /// nothing a crash can see. What the chain says is kept once the pages are written ([`Db::space_written`]).
    pub(super) fn write_space(
        &mut self,
        seq: Seq,
        number: u64,
        pages: &mut BTreeMap<u64, Vec<u8>>,
    ) -> Result<(Spill, Said), Error> {
        let said = self.said.take();
        let written = self.write_space_after(seq, number, said.as_ref(), pages);
        self.said = said;
        written
    }

    /// What the chain says, kept once its pages are written: the next commit's change is from it.
    pub(super) fn space_written(&mut self, now: Said) {
        self.said = Some(now);
        self.space.said();
    }

    fn write_space_after(
        &mut self,
        seq: Seq,
        number: u64,
        said: Option<&Said>,
        pages: &mut BTreeMap<u64, Vec<u8>>,
    ) -> Result<(Spill, Said), Error> {
        let size = self.store.page_size();
        // The chain is begun again once its pages after its whole are as many as the whole was when it began.
        let again = said.is_none_or(|said| said.chain.len() - said.whole >= said.whole);
        #[cfg(debug_assertions)]
        {
            self.begun_again += u64::from(again);
        }
        let from = match said {
            Some(said) if !again => Some(said),
            Some(said) => {
                // The chain before waits as any page a commit stops using: a checkpoint a recovery may go back to may
                // name it.
                for before in &said.chain {
                    self.space.queue(number, (before.page.get(), 1));
                }
                None
            }
            None => None,
        };
        // Taking its pages changes what the change says, so it is found again with them taken, and more are taken
        // while it needs more. A page taken changes at most one extent of what is free, a few bytes of a page's change,
        // so each round needs far fewer more than the one before, and the rounds are few. They are counted, and each
        // round's pages too, so that no change to how either ends can keep a commit from ending.
        let mut taken: Vec<u64> = Vec::new();
        let mut found = None;
        for round in 1..=ROUNDS {
            let end = self.store.end();
            let diff = match from {
                Some(said) => Diff::since(said, &self.space, &self.dropped),
                None => Diff::whole(self.now(), &self.dropped),
            };
            // The space is what it is said to be, beside what it kept of what changed: it is read, not changed.
            #[cfg(debug_assertions)]
            self.space.assert_whole();
            #[cfg(debug_assertions)]
            assert_eq!(
                diff,
                self.space.unlooked(|| Diff::between(from.unwrap_or(&Said::default()), &self.now(), &self.dropped)),
                "what the space kept of what changed is what comparing finds"
            );
            let needs = diff.change(end).pages(size);
            if taken.len() >= needs {
                found = Some((end, diff));
                self.rounds = self.rounds.max(round);
                #[cfg(debug_assertions)]
                {
                    self.chain_rounds.0 = round as u64;
                }
                break;
            }
            #[cfg(debug_assertions)]
            if round == 1 {
                self.chain_rounds.1 = needs as u64;
            }
            for _ in taken.len()..needs {
                // The page past the last the commit writes, or past the chain's last, where a free extent begins there:
                // so the chain goes out in the call that writes the commit's last run (W3b). Else the smallest free
                // extent, and only then the end of the file, which grows the file while pages are free elsewhere
                // (`a_tree_written_over_and_over_stays_the_size_it_was`), though it would be past the last too.
                let past = taken.last().or(pages.keys().next_back()).map(|page| page + 1);
                let page = match past {
                    Some(past) if self.space.take_head(past) => past,
                    _ => match self.space.take(1) {
                        Some(page) => page,
                        None => own(&mut self.store)?.take(1)?.get(),
                    },
                };
                taken.push(page);
            }
        }
        let (end, diff) = found.expect("a commit's chain pages are found in a few rounds");
        let mut chain = match said {
            Some(said) if !again => said.chain.clone(),
            _ => Vec::new(),
        };
        let mut left = Some(diff.change(end));
        let mut last = Vec::new();
        for page in taken {
            // Pages taken that the change does not fill say the end alone.
            let part = match left {
                Some(change) => {
                    let (here, rest) = change.split(size);
                    left = rest;
                    here
                }
                None => Change { end, ..Change::default() },
            };
            let mut bytes = vec![0; size];
            let file = self.store.file();
            let checksum = space::write_by(&mut bytes, seq, chain.last().copied(), &part, |before, input| {
                file.crc32c(before, input)
            });
            pages.insert(page, bytes.clone());
            let page = PageNumber::new(page).ok_or(FULL)?;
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
        let said = Said {
            seq,
            end,
            dropped: self.dropped.clone(),
            chain,
            whole,
            #[cfg(debug_assertions)]
            lists: {
                let now = self.space.unlooked(|| self.now());
                (now.free, now.waiting)
            },
        };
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
            Ok(Read { said, free, waiting }) => {
                let mut space = Space::new();
                free.iter().for_each(|extent| space.give(*extent));
                waiting.iter().for_each(|(commit, extent)| space.queue(*commit, *extent));
                space.said();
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
    fn read_chain(&mut self, spill: Spill) -> Result<Read, Error> {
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
            let said = self.said.clone().expect("it has one");
            let (free, waiting) = self.space.as_said();
            return Ok(Read { said, free: free.into_iter().collect(), waiting: waiting.into_iter().collect() });
        };
        let (mut building, mut chain, whole) = match (stopped, &self.said) {
            (true, Some(said)) => (Building::from(said, &self.space), said.chain.clone(), said.whole),
            _ => {
                let first = read.last().expect("a page was read").0.stamp;
                let whole = read.iter().filter(|(this, _)| this.stamp == first).count();
                (Building::empty(), Vec::new(), whole)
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
