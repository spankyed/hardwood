//! The vacuum: what lies in the file's tail moved into free pages below it, by copy-on-write, in a commit of its own
//! (`docs/design.md`, Giving space back).
//!
//! A step has a ceiling: the lowest page with no more than [`MOVES`] pages that are not free at or past it. Every page,
//! key and value a commit keeps with a page at or past it is read into the write, along with the path to it, and the
//! commit puts its pages below it: so the tail holds nothing the step's commit keeps, and once what it stopped using
//! is free, a checkpoint's cut gives the tail back.
//!
//! What lies past the ceiling is found from the reach each parent says of what is under it (`branch::Entry::reach`),
//! going down only into what reaches the ceiling. The catalog is read whole, being an entry for each tree.

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Bound;

use hardwood_format::catalog;

use super::{Bytes, Db, Error, HIGHEST, Node, Value};
use crate::system::File;

/// How many pages a step of the vacuum moves at most, but for one thing that lies across its ceiling: 1 MiB of 4 KiB
/// pages.
pub const MOVES: u64 = 256;

/// The first page a tree's pages may be: the file's first is its header.
const FIRST: u64 = 1;

impl<F: File> Db<F> {
    /// The ceiling of a step of the vacuum, if one is to be taken: the lowest page with no more than [`MOVES`] pages
    /// ([`Db::set_moves`]) at or past it that are not free, what waits and what is leased among them. None if what is
    /// free below it is fewer than twice as many pages, which is then too little to be worth the step or to hold what
    /// it moves and the paths to it; or if what is leased lies at or past it, which no step moves.
    #[must_use]
    pub fn ceiling(&self) -> Option<u64> {
        let (end, moves) = (self.store.end(), self.moves);
        let (mut used, mut at) = (0, end);
        let mut ceiling = FIRST;
        for (first, pages) in self.space.free().collect::<Vec<_>>().into_iter().rev() {
            let gap = at - (first + pages);
            if used + gap > moves {
                ceiling = at - (moves - used);
                break;
            }
            (used, at) = (used + gap, first);
        }
        if ceiling == FIRST && at > FIRST && used + (at - FIRST) > moves {
            ceiling = at - (moves - used);
        }
        let below: u64 =
            self.space.free().map(|(first, pages)| (first + pages).min(ceiling).saturating_sub(first)).sum();
        let leased = self.space.leased().iter().any(|(first, pages)| first + pages > ceiling);
        (ceiling > FIRST && below >= 2 * moves && !leased).then_some(ceiling)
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
                        moved += spill.len.div_ceil(size);
                        *value = Value::Here(self.spilled(&spill)?);
                        continue;
                    }
                    // Its runs before the first that lies past the ceiling stay; from it on, it is read and written
                    // again with its tail, and its head with it.
                    let mut grown = self.reopened(&spill)?;
                    let from = grown.kept.iter().position(|run| run.page.get() + run.pages > ceiling);
                    let runs = grown.kept.split_off(from.unwrap_or(grown.kept.len()));
                    let pages: u64 = runs.iter().map(|run| run.pages).sum();
                    let mut bytes = vec![0; usize::try_from(pages * size).map_err(|_| super::FULL)?];
                    self.read_runs(&runs, &mut bytes)?;
                    bytes.extend_from_slice(&grown.tail);
                    grown.tail = bytes;
                    moved += 1 + (grown.tail.len() as u64).div_ceil(size);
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
