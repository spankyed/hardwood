//! The vacuum: what lies in the file's tail moved into free pages below it, by copy-on-write, in a commit of its own
//! (`docs/design.md`, Giving space back).
//!
//! A step has a ceiling: the lowest page with no more than [`MOVES`] pages that are not free at or past it, and twice as
//! many free below it. Every page, key and value a commit keeps with a page at or past it is read into the write, along
//! with the path to it, and the commit puts its pages below it: so the tail holds nothing the step's commit keeps, and
//! once what it stopped using is free, a checkpoint's cut gives the tail back.
//!
//! What lies past the ceiling is found from the reach each parent says of what is under it (`branch::Entry::reach`),
//! going down only into what reaches the ceiling. The catalog is read whole, being an entry for each tree.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ops::Bound;

use hardwood_format::catalog;
use hardwood_format::seq::Seq;

use super::{Bytes, Db, Error, HIGHEST, Node, Value, key};
use crate::system::File;

/// How many pages a step of the vacuum moves at most, but for one thing that lies across its ceiling: 1 MiB of 4 KiB
/// pages.
pub const MOVES: u64 = 256;

/// How many steps of the vacuum that move nothing a process takes one after another while the file ends where it did
/// ([`Db::tail`]): what it takes for what waits in the tail to come free, with a checkpoint taken between each. The first
/// is a commit newer than the newest, which the checkpoint after it lets the second free what that one and those before
/// it stopped using; the first stopped using the newest's space record, which the third frees. Each leaves its own
/// space record waiting in turn, but where the file holds it: below the tail, or the lowest of it, and a cut then gives
/// back what is past it.
pub const TAIL_STEPS: u8 = 3;

/// The first page a tree's pages may be: the file's first is its header.
const FIRST: u64 = 1;

impl<F: File> Db<F> {
    /// The ceiling of a step of the vacuum, if one is to be taken: the lowest page with no more than [`MOVES`] pages
    /// ([`Db::set_moves`]) at or past it that are not free, what waits and what is leased among them, and at least twice
    /// as many free below it, to hold what is moved and the paths to it. None if nothing lies at or past it to be moved,
    /// or it would leave fewer than [`MOVES`] pages past it to be cut off before the file ends ([`Db::file_end`]), which is
    /// then not worth the step; or if what is leased lies at or past it, which no step moves.
    ///
    /// Where the commit of a step found no room below its ceiling, and the file ends where it did, the next ceiling is
    /// past what that step moved whole across its own, or if nothing lay across it, no more than half as many pages lie
    /// past the next: what lies across a ceiling is moved whole, and free pages below it may be too broken up to hold a
    /// run, which only the commit knows. Each such step moves less than the one before, and once none is to be taken,
    /// none is until the file's end moves.
    ///
    /// Of each page, the more pages lie past it the fewer are free past it and the more are free below it, so every page
    /// past the ceiling holds to both, and it is found by halving.
    #[must_use]
    pub fn ceiling(&self) -> Option<u64> {
        let (end, moves) = (self.store.end(), self.moves);
        let (floor, most) = match self.no_room {
            Some((at, floor, most)) if at == end => (floor, most),
            _ => (FIRST, moves),
        };
        let all: u64 = self.space.free().map(|(_, pages)| pages).sum();
        let below = |page: u64| all - self.free_past(page);
        let holds = |page: u64| self.used_past(page) <= most && below(page) >= 2 * self.used_past(page);
        let (mut low, mut high) = (floor.min(end), end);
        while low < high {
            let mid = low + (high - low) / 2;
            if holds(mid) { high = mid } else { low = mid + 1 }
        }
        let ceiling = low;
        let leased = self.space.leased().iter().any(|(first, pages)| first + pages > ceiling);
        let cut = self.file_end().saturating_sub(ceiling) >= moves;
        (ceiling > FIRST && self.used_past(ceiling) > 0 && cut && !leased).then_some(ceiling)
    }

    /// Where the file ends: where pages have been given out to, or where it was cut short since, if that is before. What
    /// lies between is free, and given back already.
    #[must_use]
    pub fn file_end(&self) -> u64 {
        self.store.end().min(self.store.room())
    }

    /// How many free pages lie at or past `page`.
    fn free_past(&self, page: u64) -> u64 {
        self.space.free().map(|(first, pages)| (first + pages).saturating_sub(page.max(first))).sum()
    }

    /// How many pages at or past `page` are not free.
    pub(super) fn used_past(&self, page: u64) -> u64 {
        let end = self.store.end();
        end.saturating_sub(page) - self.free_past(page)
    }

    /// Take a step of the vacuum in the write that is open: read into it what of the newest commit lies at or past the
    /// ceiling ([`Db::ceiling`]), have its commit put every page below the ceiling, and say it maintains, changing
    /// nothing a key holds. It answers how many pages it read to be written again, none if no step is to be taken.
    ///
    /// A value in pages of its own is read whole if any of it lies past the ceiling; one with a head, from its first
    /// run that does on.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what the tree refuses as it is read. Its commit is refused with [`Error::NoRoom`] if what
    /// is free below the ceiling does not hold it.
    pub fn vacuum(&mut self) -> Result<u64, Error> {
        if self.write.is_none() {
            return Err(Error::NoWrite);
        }
        let Some(ceiling) = self.ceiling() else { return Ok(0) };
        let newest = self.commits[self.commits.len() - 1];
        let Some(root) = newest.catalog else { return Ok(0) };
        // What the write spills as it reads is below the ceiling too.
        self.set_ceiling(Some(ceiling));
        self.across = None;
        // The catalog's own pages, read here to be counted, and again by the commit, which moves them.
        let mut moved = self.vacuum_node(&mut Node::Page(root), newest.height, ceiling)?;
        let mut entries: Vec<(Bytes, Bytes)> = Vec::new();
        let all = (Bound::Unbounded, Bound::Unbounded);
        self.walk(&Node::Page(root), newest.height, &all, false, &mut |name, entry| {
            entries.push((name.to_vec(), entry.to_vec()));
            true
        })?;
        for (name, entry) in entries {
            if catalog::Entry::read(&entry)?.reach.get() < ceiling {
                continue;
            }
            self.changing(&name, false, |db, held| {
                let height = held.height;
                if let Some(root) = &mut held.root {
                    moved += db.vacuum_node(root, height, ceiling)?;
                }
                Ok(())
            })?;
        }
        if moved == 0 {
            self.set_ceiling(None);
            return Ok(0);
        }
        self.maintains()?;
        let across = self.across.take();
        if let Some(write) = &mut self.write {
            write.across = across;
        }
        Ok(moved)
    }

    /// Read into memory what under `node` reaches `ceiling`, and each value in pages of its own that lies there:
    /// written again by the commit, below the ceiling. It answers how many pages it read to be written again, and of the
    /// catalog's root, which says nothing of how far it reaches, the root only if it lies past the ceiling itself.
    pub(super) fn vacuum_node(&mut self, node: &mut Node, level: u8, ceiling: u64) -> Result<u64, Error> {
        let size = self.store.page_size() as u64;
        match node {
            Node::Page(under) if under.reach.get() < ceiling => Ok(0),
            Node::Page(under) => {
                let own = u64::from(under.reach != HIGHEST || under.page.get() >= ceiling);
                let child = under.child;
                *node = self.load(&child, level)?;
                Ok(own + self.vacuum_node(node, level, ceiling)?)
            }
            Node::Leaf(rows, _) => {
                let mut moved = 0;
                for (_, value) in Rc::make_mut(rows).iter_mut() {
                    let Value::There(spill) = *value else { continue };
                    if self.reach_of(&spill)? < ceiling {
                        continue;
                    }
                    if !spill.head {
                        if spill.page.get() < ceiling {
                            self.across = Some(spill.page.get() + spill.len.div_ceil(size));
                        }
                        moved += spill.len.div_ceil(size);
                        *value = Value::Here(self.spilled(&spill)?);
                        continue;
                    }
                    // Each run that lies past the ceiling is copied below it as the commit writes it, and the head
                    // written again to list it there, with its last page if that is not full.
                    let mut grown = self.reopened(&spill)?;
                    grown.moving =
                        grown.kept.iter().filter(|run| run.page.get() + run.pages > ceiling).copied().collect();
                    let pages: u64 = grown.moving.iter().map(|run| run.pages).sum();
                    if let Some(run) = grown.moving.iter().find(|run| run.page.get() < ceiling) {
                        self.across = Some(run.page.get() + run.pages);
                    }
                    moved += 1 + pages + (grown.tail.len() as u64).div_ceil(size);
                    *value = Value::Grown(Rc::new(grown));
                }
                Ok(moved)
            }
            Node::Branch(entries, _) => {
                let mut moved = 0;
                for (_, child) in Rc::make_mut(entries).iter_mut() {
                    moved += self.vacuum_node(child, level - 1, ceiling)?;
                }
                Ok(moved)
            }
        }
    }

    /// Whether a step of the vacuum that moves nothing is to be taken ([`Db::free_the_tail`]): `oldest` being the oldest
    /// commit a reader holds, and `least` the fewest free pages a cut gives back. A page a commit stops using comes free
    /// at the first commit after a checkpoint newer than that one, and a subtree dropped whole is walked by commits, so a
    /// file no longer written keeps them until a commit is made for them. One is to be taken:
    /// - if a subtree dropped whole is yet to be walked, and no page of one has been put off ([`Db::put_off`]): each walks
    ///   some of it, until all of it is;
    /// - or if pages lie in the tail that checkpoints alone are waited for, the newest commit's space record among them,
    ///   which the next commit writes again; the tail being the free pages that would end the file were they free. And
    ///   either a step is due ([`Db::ceiling`]) or the tail would be at least `least` pages; and this process has taken
    ///   fewer than [`TAIL_STEPS`] since it last made any other commit or the file last ended elsewhere.
    ///
    /// No step is to be taken if steps move nothing ([`Db::set_moves`]).
    #[must_use]
    pub fn tail(&self, oldest: Option<Seq>, least: u64) -> bool {
        if self.moves == 0 {
            return false;
        }
        if !self.dropped.is_empty() && self.put_off == 0 {
            return true;
        }
        let (end, ends) = (self.store.end(), self.file_end());
        if self.tail_steps.0 == ends && self.tail_steps.1 >= TAIL_STEPS {
            return false;
        }
        let held = self.held.values().map(|at| self.commits[*at].seq).chain(oldest).min().map_or(u64::MAX, key);
        // What the newest commit says of the space is written again by the next, and the pages it lies in then wait.
        let size = self.store.page_size() as u64;
        let said = self.commits[self.commits.len() - 1].space.map(|said| (said.page.get(), said.len.div_ceil(size)));
        let mut freed = self.space.clone();
        freed.release(held);
        freed.give(said.unwrap_or_default());
        let tail = match freed.free().last() {
            Some((first, pages)) if first + pages == end => first,
            _ => end,
        };
        let waits = self.space.queued().filter(|&(commit, _)| commit <= held).map(|(_, extent)| extent).chain(said);
        waits.into_iter().any(|(first, _)| first >= tail)
            && (ends.saturating_sub(tail) >= least || self.ceiling().is_some())
    }

    /// Have the write that is open, if a step that moves nothing is to be taken ([`Db::tail`]), say it maintains and put its
    /// commit's pages where the file holds them, growing it not at all: and answer whether it does. Its commit is refused
    /// with [`Error::NoRoom`] if what is free does not hold it; no step is then taken until the file's end moves
    /// ([`Db::ceiling`]), as any that moves something would need more.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn free_the_tail(&mut self, oldest: Option<Seq>, least: u64) -> Result<bool, Error> {
        if self.write.is_none() {
            return Err(Error::NoWrite);
        }
        if !self.tail(oldest, least) {
            return Ok(false);
        }
        let ends = self.file_end();
        self.tail_steps = match self.tail_steps {
            (at, taken) if at == ends => (at, taken.saturating_add(1)),
            _ => (ends, 1),
        };
        self.set_ceiling(Some(ends));
        if let Some(write) = &mut self.write {
            write.frees_tail = true;
        }
        self.maintains()?;
        Ok(true)
    }

    fn set_ceiling(&mut self, ceiling: Option<u64>) {
        if let Some(write) = &mut self.write {
            write.ceiling = ceiling;
        }
    }

    /// Take `pages` pages past the end of the file: refused while a step of the vacuum is committed, whose pages are
    /// all to be below its ceiling.
    pub(super) fn past_the_end(&mut self, pages: u64) -> Result<u64, Error> {
        if self.ceiling.is_some() {
            return Err(Error::NoRoom { pages });
        }
        Ok(self.store.take(pages)?.get())
    }
}
