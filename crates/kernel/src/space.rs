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
//! **What changed.** A commit says what it changed of the space since the commit before, and what changed is kept as
//! it changes: each extent that came to be free or stopped being, and each that came to wait or stopped. An extent
//! that comes and then goes, or goes and then comes, is no change. Reading what changed is as long as what changed,
//! whatever the space is.
//!
//! **Going back.** A commit refused leaves the space as it found it: from a mark, each change is kept with what undoes
//! it, and going back undoes them, the newest first.
//!
//! Nothing here reads the file or knows what a page is. What is free is kept in memory: the file has no place
//! that says it until there is a checkpoint to say it in, which is a later stage's.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// Pages one after another: the first, and how many.
pub type Extent = (u64, u64);

/// The free pages of a file and the pages waiting to be.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Space {
    /// Each free extent, by its first page. No two touch.
    free: BTreeMap<u64, u64>,
    /// The same extents by how long they are.
    sizes: BTreeSet<(u64, u64)>,
    /// What each commit stopped using.
    queued: BTreeMap<u64, Vec<Extent>>,
    /// How many pages wait under each commit.
    queued_pages: BTreeMap<u64, u64>,
    /// What is leased, and the parts of it that are free: held out, and given to nothing meanwhile.
    leased: Vec<Extent>,
    out: Vec<Extent>,
    /// The free extents as a commit says them: what is free and what is held out, joined. No two touch.
    told: BTreeMap<u64, u64>,
    /// What changed since the space was last said.
    changed: Changed,
    /// Since a mark, each change and what undoes it.
    undo: Option<Undo>,
    /// How many extents it has looked at, in a build with checks: [`Space::looked`].
    looked: Looked,
    /// Of those, how many it looked at to make free what waited: [`Space::released`].
    released: Looked,
}

/// A count of the extents a space has looked at: each one an operation reads of its free extents, of those held out,
/// of those a commit says are free, or of those waiting, whether it then changes it or not. It is not what the space
/// is, so two spaces alike but for it are alike.
#[derive(Clone, Default, Debug)]
struct Looked(#[cfg(debug_assertions)] core::cell::Cell<u64>);

impl PartialEq for Looked {
    fn eq(&self, _: &Looked) -> bool {
        true
    }
}

impl Eq for Looked {}

/// What changed of the space since it was last said: what stopped being free and what came to be, and what stopped
/// waiting and what came to.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Changed {
    /// Free extents that were said and are not now.
    pub free_out: BTreeSet<Extent>,
    /// Free extents that are now and were not said.
    pub free_in: BTreeSet<Extent>,
    /// What was said to wait and does not now.
    pub waiting_out: BTreeSet<(u64, Extent)>,
    /// What waits now and was not said to.
    pub waiting_in: BTreeSet<(u64, Extent)>,
}

/// A change since a mark, as what undoes it is found from it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// A free extent came to be.
    Freed(Extent),
    /// A free extent stopped being.
    Unfreed(Extent),
    /// An extent came to be free as a commit says it.
    Told(Extent),
    /// An extent stopped being free as a commit says it.
    Untold(Extent),
    /// An extent came to wait under a commit, at the end of what waits under it.
    Queued(u64),
    /// Everything that waited under a commit stopped waiting.
    Released(u64, Vec<Extent>),
    /// The space was said: what changed before.
    Said(Changed),
}

/// What undoes the changes since a mark: each change, and what was leased and held out at the mark.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Undo {
    steps: Vec<Step>,
    leased: Vec<Extent>,
    out: Vec<Extent>,
}

/// SCRATCH (W27): pages of 4 KiB four to a stretch of 16 KiB, the system's page on Apple silicon.
pub const ALIGN: u64 = 4;

/// Whether two extents share a page: one that only touches the other shares none.
fn overlap((at, held): Extent, (first, pages): Extent) -> bool {
    at < first + pages && first < at + held
}

impl Space {
    /// A file with nothing free and nothing waiting.
    #[must_use]
    pub fn new() -> Space {
        Space::default()
    }

    /// That `extents` more were looked at.
    #[allow(clippy::unused_self, reason = "a build with checks counts them")]
    fn look(&self, extents: u64) {
        #[cfg(debug_assertions)]
        self.looked.0.set(self.looked.0.get() + extents);
        let _ = extents;
    }

    /// How many extents it has looked at since it was made: each one an operation read of what is free, held out, said
    /// to be free or waiting. Counted in a build with checks, for `cost.run-by-what-it-changed`.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    #[must_use]
    pub fn looked(&self) -> u64 {
        self.looked.0.get()
    }

    /// Of what [`Space::looked`] counts, the extents it made free that waited, each once, as the oldest commit held
    /// passes the commit that stopped using it: what a commit looks at for what commits before it stopped using.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    #[must_use]
    pub fn released(&self) -> u64 {
        self.released.0.get()
    }

    /// Carry on the counts of what `before` looked at, as a space built in its place.
    pub fn counted_as(&mut self, before: &Space) {
        self.looked = before.looked.clone();
        self.released = before.released.clone();
    }

    /// What `check` answers, what it looks at not counted: a check's reading of the space is not an operation's.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn unlooked<T>(&self, check: impl FnOnce() -> T) -> T {
        let looked = self.looked.0.get();
        let answer = check();
        self.looked.0.set(looked);
        answer
    }

    fn step(&mut self, step: Step) {
        if let Some(undo) = &mut self.undo {
            undo.steps.push(step);
        }
    }

    fn insert(&mut self, first: u64, pages: u64) {
        self.free.insert(first, pages);
        self.sizes.insert((pages, first));
        self.step(Step::Freed((first, pages)));
    }

    fn remove(&mut self, first: u64, pages: u64) {
        self.free.remove(&first);
        self.sizes.remove(&(pages, first));
        self.step(Step::Unfreed((first, pages)));
    }

    /// An extent is free as a commit says it, or stops being: what was said of it is what changed, undone.
    fn tell(&mut self, extent: Extent, free: bool) {
        let (to, from) = if free {
            self.told.insert(extent.0, extent.1);
            (&mut self.changed.free_in, &mut self.changed.free_out)
        } else {
            self.told.remove(&extent.0);
            (&mut self.changed.free_out, &mut self.changed.free_in)
        };
        if !from.remove(&extent) {
            to.insert(extent);
        }
        self.step(if free { Step::Told(extent) } else { Step::Untold(extent) });
    }

    /// Pages are free as a commit says it, joined to those on either side. They were not.
    fn tell_given(&mut self, (mut first, mut pages): Extent) {
        self.look(2);
        debug_assert!(
            self.told.range(..first + pages).next_back().is_none_or(|(&at, &held)| at + held <= first),
            "pages {first}..{} are told free, and some of them are",
            first + pages
        );
        if let Some((&before, &held)) = self.told.range(..first).next_back()
            && before + held == first
        {
            self.tell((before, held), false);
            (first, pages) = (before, held + pages);
        }
        if let Some(&held) = self.told.get(&(first + pages)) {
            self.tell((first + pages, held), false);
            pages += held;
        }
        self.tell((first, pages), true);
    }

    /// Pages are no longer free as a commit says it. They were.
    fn tell_taken(&mut self, (first, pages): Extent) {
        if pages == 0 {
            return;
        }
        self.look(1);
        let (at, held) = self.told.range(..=first).next_back().map(|(&at, &held)| (at, held)).expect("it was told");
        debug_assert!(first + pages <= at + held, "pages {first}..{} are taken, and not all were free", first + pages);
        self.tell((at, held), false);
        if at < first {
            self.tell((at, first - at), true);
        }
        if first + pages < at + held {
            self.tell((first + pages, at + held - first - pages), true);
        }
    }

    /// Make pages free, joined to the free pages on either side of them. They are pages that were not free, nor held
    /// out.
    pub fn give(&mut self, extent: Extent) {
        if extent.1 == 0 {
            return;
        }
        self.join(extent);
        self.tell_given(extent);
    }

    /// Make pages free as [`Space::give`] does, and nothing more: what they are as a commit says it is as it was.
    fn join(&mut self, (mut first, mut pages): Extent) {
        if pages == 0 {
            return;
        }
        self.look(2);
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
        self.look(1);
        // SCRATCH (W27), never to merge: the smallest extent with an aligned start of ALIGN pages that holds the run,
        // the run from there, and what is before and after it left free; else the smallest that holds it, as before.
        let aligned = self
            .sizes
            .range((pages, 0)..)
            .find(|&&(held, first)| first.next_multiple_of(ALIGN) + pages <= first + held)
            .copied();
        let (held, first, at) = match aligned {
            Some((held, first)) => (held, first, first.next_multiple_of(ALIGN)),
            None => {
                let &(held, first) = self.sizes.range((pages, 0)..).next()?;
                (held, first, first)
            }
        };
        self.remove(first, held);
        if at > first {
            self.insert(first, at - first);
        }
        if first + held > at + pages {
            self.insert(at + pages, first + held - at - pages);
        }
        self.tell_taken((at, pages));
        Some(at)
    }

    /// Take the one page `page` if a free extent begins there, and say whether one did: the page past the last a
    /// commit writes, which is in use, so the page past it is free only as the first of an extent (W3b).
    pub fn take_head(&mut self, page: u64) -> bool {
        self.look(1);
        let Some(&held) = self.free.get(&page) else { return false };
        self.remove(page, held);
        if held > 1 {
            self.insert(page + 1, held - 1);
        }
        self.tell_taken((page, 1));
        true
    }

    /// Take `pages` pages one after another from the lowest free extent that holds them, and say which is the first: or
    /// nothing, if no extent holds them.
    pub fn take_lowest(&mut self, pages: u64) -> Option<u64> {
        let (first, held) = self.free().find(|&(_, held)| held >= pages)?;
        self.remove(first, held);
        if held > pages {
            self.insert(first + pages, held - pages);
        }
        self.tell_taken((first, pages));
        Some(first)
    }

    /// Take the largest free extent, whole, the lowest of those that are as large: or nothing, if nothing is free.
    pub fn take_largest(&mut self) -> Option<Extent> {
        self.look(2);
        let &(pages, _) = self.sizes.iter().next_back()?;
        let &(_, first) = self.sizes.range((pages, 0)..).next()?;
        self.remove(first, pages);
        self.tell_taken((first, pages));
        Some((first, pages))
    }

    /// Hold out what is free of these extents, or comes to be, and let back what was held out before: none of it is
    /// given out.
    pub fn hold_out(&mut self, leased: &[Extent]) {
        // A lease of no pages holds nothing out.
        self.leased = leased.iter().filter(|(_, pages)| *pages > 0).copied().collect();
        self.hold_out_again();
    }

    fn hold_out_again(&mut self) {
        for extent in core::mem::take(&mut self.out) {
            self.join(extent);
        }
        for (first, pages) in self.leased.clone() {
            let end = first + pages;
            let over: Vec<Extent> = self.free().filter(|&extent| overlap(extent, (first, pages))).collect();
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
        self.look(out.len() as u64);
        for (at, held) in out {
            if overlap((at, held), (first, pages)) {
                // What of it is this extent is no longer free as a commit says it.
                let (from, to) = (first.max(at), end.min(at + held));
                self.tell_taken((from, to - from));
                // What of it is not this extent is free, held out again below if it is leased yet.
                // A piece of no pages is joined as nothing.
                self.join((at, first.saturating_sub(at).min(held)));
                self.join((end.max(at), (at + held).saturating_sub(end.max(at))));
            } else {
                self.out.push((at, held));
            }
        }
        self.hold_out_again();
    }

    /// The free extents, with what is held out among them: what a commit says is free.
    #[must_use]
    pub fn free_and_out(&self) -> Vec<Extent> {
        self.told().collect()
    }

    /// The free extents, with what is held out among them, in the order they lie in: what a commit says is free.
    pub fn told(&self) -> impl Iterator<Item = Extent> + '_ {
        self.told.iter().map(|(&first, &pages)| {
            self.look(1);
            (first, pages)
        })
    }

    /// Hold the space to what it is said to be, for a check to ask after each change: no extent of no pages, free,
    /// held out, waiting or told; the free extents and the told ones each none touching another; the free extents the
    /// same by where they are and by how long; and the pages waiting under each commit counted as they are.
    ///
    /// # Panics
    ///
    /// Where it is not.
    #[doc(hidden)]
    pub fn assert_whole(&self) {
        let lists = [
            // Read from the maps, and not counted as looked at: this is a check, not an operation.
            ("free", self.free.iter().map(|(&first, &pages)| (first, pages)).collect::<Vec<_>>()),
            ("held out", self.out.clone()),
            ("told", self.told.iter().map(|(&first, &pages)| (first, pages)).collect()),
        ];
        for (what, extents) in &lists {
            assert!(extents.iter().all(|(_, pages)| *pages > 0), "an extent of no pages {what}: {extents:?}");
        }
        for (what, extents) in [&lists[0], &lists[2]] {
            assert!(extents.windows(2).all(|two| two[0].0 + two[0].1 < two[1].0), "{what} extents touch: {extents:?}");
        }
        let sizes: BTreeSet<(u64, u64)> = self.free.iter().map(|(&first, &pages)| (pages, first)).collect();
        assert_eq!(self.sizes, sizes, "the free extents by how long are those by where");
        for (commit, extents) in &self.queued {
            assert!(extents.iter().all(|(_, pages)| *pages > 0), "an extent of no pages waits: {extents:?}");
            let pages: u64 = extents.iter().map(|(_, pages)| pages).sum();
            assert_eq!(self.queued_pages.get(commit), Some(&pages), "the pages waiting under {commit}");
        }
        assert_eq!(self.queued_pages.len(), self.queued.len(), "a count of pages waiting under no commit");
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
        self.look(1);
        self.sizes.range((pages, 0)..).next().map(|&(_, first)| first)
    }

    /// What waits under a commit comes to, or stops: what was said of it is what changed, undone.
    fn wait(&mut self, entry: (u64, Extent), waits: bool) {
        let (to, from) = if waits {
            *self.queued_pages.entry(entry.0).or_default() += entry.1.1;
            (&mut self.changed.waiting_in, &mut self.changed.waiting_out)
        } else {
            (&mut self.changed.waiting_out, &mut self.changed.waiting_in)
        };
        if !from.remove(&entry) {
            to.insert(entry);
        }
    }

    /// Have pages wait that `commit` stopped using.
    pub fn queue(&mut self, commit: u64, extent: Extent) {
        if extent.1 > 0 {
            self.queued.entry(commit).or_default().push(extent);
            self.wait((commit, extent), true);
            self.step(Step::Queued(commit));
        }
    }

    /// Make free what every commit up to `oldest` stopped using, `oldest` being the oldest commit anything holds.
    pub fn release(&mut self, oldest: u64) {
        while let Some(entry) = self.queued.first_entry().filter(|entry| *entry.key() <= oldest) {
            let (commit, extents) = entry.remove_entry();
            self.look(extents.len() as u64);
            #[cfg(debug_assertions)]
            self.released.0.set(self.released.0.get() + extents.len() as u64);
            self.queued_pages.remove(&commit);
            for &extent in &extents {
                self.wait((commit, extent), false);
            }
            self.step(Step::Released(commit, extents.clone()));
            for extent in extents {
                self.give(extent);
            }
            // A replay releases what waited in its checkpoint, and some of that is free by the newest commit and leased.
            if !self.leased.is_empty() {
                self.hold_out_again();
            }
        }
    }

    /// The free extents, in the order they lie in.
    pub fn free(&self) -> impl Iterator<Item = Extent> + '_ {
        self.free.iter().map(|(&first, &pages)| {
            self.look(1);
            (first, pages)
        })
    }

    /// What is waiting: the commit that stopped using it, and the pages.
    pub fn queued(&self) -> impl Iterator<Item = (u64, Extent)> + '_ {
        self.queued.iter().flat_map(move |(&commit, extents)| {
            extents.iter().map(move |&extent| {
                self.look(1);
                (commit, extent)
            })
        })
    }

    /// How many pages wait under the commits up to `oldest`, or under any if none is named. It sums one count for
    /// each commit that has pages waiting: its cost is in those commits, which the commits between checkpoints
    /// bound, and not in the extents or the pages.
    #[must_use]
    pub fn waiting(&self, oldest: Option<u64>) -> u64 {
        match oldest {
            Some(oldest) => self.queued_pages.range(..=oldest).inspect(|_| self.look(1)).map(|(_, pages)| pages).sum(),
            None => self.queued_pages.values().inspect(|_| self.look(1)).sum(),
        }
    }

    /// How many pages are free.
    #[must_use]
    pub fn free_pages(&self) -> u64 {
        self.free.values().inspect(|_| self.look(1)).sum()
    }

    /// What changed since the space was last said.
    #[must_use]
    pub fn changed(&self) -> &Changed {
        &self.changed
    }

    /// What the space was when it was last said: what is so now, with what changed since undone.
    #[must_use]
    pub fn as_said(&self) -> (BTreeSet<Extent>, BTreeSet<(u64, Extent)>) {
        let mut free: BTreeSet<Extent> = self.told().collect();
        let mut waiting: BTreeSet<(u64, Extent)> = self.queued().collect();
        for extent in &self.changed.free_in {
            free.remove(extent);
        }
        free.extend(self.changed.free_out.iter().copied());
        for entry in &self.changed.waiting_in {
            waiting.remove(entry);
        }
        waiting.extend(self.changed.waiting_out.iter().copied());
        (free, waiting)
    }

    /// Whether `extent` is free as a commit says it, whole: an extent of [`Space::told`].
    #[must_use]
    pub fn is_told(&self, (first, pages): Extent) -> bool {
        self.look(1);
        self.told.get(&first) == Some(&pages)
    }

    /// The extents free as a commit says it that begin before `page`, the nearest first.
    pub fn told_before(&self, page: u64) -> impl Iterator<Item = Extent> + '_ {
        self.told.range(..page).rev().inspect(|_| self.look(1)).map(|(&first, &pages)| (first, pages))
    }

    /// The extents free as a commit says it that begin at `page` or after, the nearest first.
    pub fn told_from(&self, page: u64) -> impl Iterator<Item = Extent> + '_ {
        self.told.range(page..).inspect(|_| self.look(1)).map(|(&first, &pages)| (first, pages))
    }

    /// What waits under `commit`, each looked at.
    pub fn waiting_under(&self, commit: u64) -> impl Iterator<Item = Extent> + '_ {
        self.queued.get(&commit).into_iter().flatten().inspect(|_| self.look(1)).copied()
    }

    /// Have the space be as it was last said, with `changed` done, as a process that follows another's commits reads
    /// it from their chain (W7): what changed since it was said is undone first, as [`Space::as_said`] has it, and then
    /// what `changed` says is done. What it says stopped being free was, as a commit said it, an extent of
    /// [`Space::told`] whole; what came to be was not, and touches none that is after; what stopped waiting waited, and
    /// what came to did not. Whoever read it held it to that. Each is done where it is: an extent that stopped being
    /// free leaves what is free and what is held out where it lay, and one that came to be is free, with what is leased
    /// of it held out. So it is as long as what changed on either side and the leases, and not as what is free. The
    /// space is then said.
    ///
    /// # Panics
    ///
    /// With a mark kept: a follower has no write open.
    pub fn follow(&mut self, changed: &Changed) {
        assert!(self.undo.is_none(), "a space is followed with no mark kept");
        let since = core::mem::take(&mut self.changed);
        let undone = Changed {
            free_out: since.free_in,
            free_in: since.free_out,
            waiting_out: since.waiting_in,
            waiting_in: since.waiting_out,
        };
        self.change(&undone);
        self.change(changed);
        self.said();
    }

    /// Do what `changed` says, held to it as [`Space::follow`] says.
    fn change(&mut self, changed: &Changed) {
        for &(first, pages) in &changed.free_out {
            #[cfg(debug_assertions)]
            debug_assert!(
                self.unlooked(|| self.is_told((first, pages))),
                "{first}..{} was free as a commit says it",
                first + pages
            );
            self.look(1);
            self.tell((first, pages), false);
            // Its pages are free, or held out, and every extent of either that has one lies within it: none touches
            // another extent free as a commit says it.
            let free: Vec<Extent> = self.free.range(first..first + pages).map(|(&at, &held)| (at, held)).collect();
            self.look(free.len() as u64);
            for (at, held) in free {
                self.remove(at, held);
            }
            self.look(self.out.len() as u64);
            self.out.retain(|&extent| !overlap(extent, (first, pages)));
        }
        // What stops waiting under a commit is taken from what waits under it at once, each of that looked at once:
        // a release takes all of it, and an entry at a time would look at what waits under it again for each.
        let mut leaving: BTreeMap<u64, BTreeSet<Extent>> = BTreeMap::new();
        for &(commit, extent) in &changed.waiting_out {
            leaving.entry(commit).or_default().insert(extent);
        }
        for (commit, extents) in leaving {
            let under = self.queued.get_mut(&commit).expect("what stopped waiting waited");
            let had = under.len();
            under.retain(|extent| !extents.contains(extent));
            assert_eq!(had - under.len(), extents.len(), "what stopped waiting waited");
            let left = under.is_empty();
            self.look(had as u64);
            if left {
                self.queued.remove(&commit);
            }
            let pages = self.queued_pages.get_mut(&commit).expect("what waited is counted");
            *pages -= extents.iter().map(|&(_, pages)| pages).sum::<u64>();
            if *pages == 0 {
                self.queued_pages.remove(&commit);
            }
            for extent in extents {
                self.wait((commit, extent), false);
            }
        }
        for &extent in &changed.free_in {
            self.look(1);
            self.tell(extent, true);
            self.join(extent);
            self.hold_out_of(extent);
        }
        for &(commit, extent) in &changed.waiting_in {
            self.queue(commit, extent);
        }
    }

    /// Hold out what is leased of `extent`, which is free: what [`Space::hold_out`] does, for it alone.
    fn hold_out_of(&mut self, (first, pages): Extent) {
        self.look(self.leased.len() as u64);
        for (at, held) in self.leased.clone() {
            let (from, to) = (first.max(at), (first + pages).min(at + held));
            if from >= to {
                continue;
            }
            let over: Vec<Extent> = self
                .free
                .range(..to)
                .rev()
                .take_while(|&(&at, &held)| at + held > from)
                .map(|(&at, &held)| (at, held))
                .collect();
            self.look(over.len() as u64);
            for (at, held) in over {
                self.remove(at, held);
                let (from, to) = (from.max(at), to.min(at + held));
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

    /// What is so now is said: nothing has changed since.
    pub fn said(&mut self) {
        let changed = core::mem::take(&mut self.changed);
        self.step(Step::Said(changed));
    }

    /// Keep what undoes each change from here, for [`Space::back`]. Marks do not nest: one is taken with none kept.
    pub fn mark(&mut self) {
        assert!(self.undo.is_none(), "a mark is taken with none kept");
        self.undo = Some(Undo { steps: Vec::new(), leased: self.leased.clone(), out: self.out.clone() });
    }

    /// Whether a mark is kept: whether [`Space::back`] goes back to anything.
    #[must_use]
    pub fn is_marked(&self) -> bool {
        self.undo.is_some()
    }

    /// Keep what changed since the mark, and no longer what undoes it.
    pub fn keep(&mut self) {
        self.undo = None;
    }

    /// Have the space be as it was at the mark, and keep nothing more. With no mark, nothing changes.
    pub fn back(&mut self) {
        let Some(Undo { steps, leased, out }) = self.undo.take() else {
            return;
        };
        for step in steps.into_iter().rev() {
            match step {
                Step::Freed((first, pages)) => self.remove(first, pages),
                Step::Unfreed((first, pages)) => self.insert(first, pages),
                Step::Told(extent) => self.tell(extent, false),
                Step::Untold(extent) => self.tell(extent, true),
                Step::Queued(commit) => {
                    let under = self.queued.get_mut(&commit).expect("what was queued waits");
                    let extent = under.pop().expect("what was queued waits");
                    if under.is_empty() {
                        self.queued.remove(&commit);
                    }
                    self.wait((commit, extent), false);
                    let pages = self.queued_pages.get_mut(&commit).expect("what was queued is counted");
                    *pages -= extent.1;
                    if *pages == 0 {
                        self.queued_pages.remove(&commit);
                    }
                }
                Step::Released(commit, extents) => {
                    for &extent in &extents {
                        self.wait((commit, extent), true);
                    }
                    self.queued.insert(commit, extents);
                }
                Step::Said(changed) => self.changed = changed,
            }
        }
        (self.leased, self.out) = (leased, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A space made whole by its own calls, then broken by hand in one way: the check says it is not whole.
    fn broken(by: impl FnOnce(&mut Space)) {
        let mut space = Space::new();
        space.give((0, 4));
        space.give((10, 2));
        space.queue(3, (20, 2));
        space.assert_whole();
        by(&mut space);
        space.assert_whole();
    }

    #[test]
    #[should_panic(expected = "an extent of no pages free")]
    fn a_free_extent_of_no_pages_is_not_whole() {
        broken(|space| space.insert(30, 0));
    }

    #[test]
    #[should_panic(expected = "an extent of no pages held out")]
    fn an_extent_of_no_pages_held_out_is_not_whole() {
        broken(|space| space.out.push((30, 0)));
    }

    #[test]
    #[should_panic(expected = "free extents touch")]
    fn two_free_extents_that_touch_are_not_whole() {
        broken(|space| space.insert(4, 1));
    }

    #[test]
    #[should_panic(expected = "told extents touch")]
    fn two_told_extents_that_touch_are_not_whole() {
        broken(|space| {
            space.told.insert(30, 2);
            space.told.insert(32, 1);
        });
    }

    #[test]
    #[should_panic(expected = "the free extents by how long are those by where")]
    fn a_free_extent_not_found_by_how_long_is_not_whole() {
        broken(|space| {
            space.free.insert(30, 2);
        });
    }

    #[test]
    #[should_panic(expected = "an extent of no pages waits")]
    fn an_extent_of_no_pages_waiting_is_not_whole() {
        broken(|space| space.queued.entry(3).or_default().push((40, 0)));
    }

    #[test]
    #[should_panic(expected = "the pages waiting under 3")]
    fn pages_waiting_miscounted_are_not_whole() {
        broken(|space| space.queued.entry(3).or_default().push((40, 1)));
    }

    #[test]
    #[should_panic(expected = "a count of pages waiting under no commit")]
    fn a_count_under_no_commit_is_not_whole() {
        broken(|space| {
            space.queued_pages.insert(5, 1);
        });
    }
}
