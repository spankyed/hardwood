//! A tree built aside: rows given in order, written bottom-up at full fill into extents of their own, outside any
//! write, and planted by one (`docs/design.md`, Staged values: the same three moves stage a subtree).
//!
//! The rows go into leaves as they come, each leaf written once it holds as many as fit, and the branches over the
//! leaves once the last row is in. So what is held in memory is a leaf's rows and what each leaf is to its parent. Its
//! pages go one after another into the extents it is given, a key or a value too long for a cell with them: whatever
//! is written next is counted first, and if what is left of the extent being filled is short of it, the load asks for
//! more ([`Error::NoRoom`]) and is as it was, to be given another extent and asked again. Of each extent it was given,
//! what it filled is its own, from the extent's first page on, and the rest is no part of it.
//!
//! Every page is stamped with one number given when the load begins, which is before the commit that plants it: so
//! no commit takes a page of it for its own, and a commit that plants it says it made the tree and swapped its root
//! (`Db::plant`).

use alloc::vec;
use alloc::vec::Vec;

use hardwood_format::branch::Child;
use hardwood_format::journal::Extents;
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};

use super::{Bytes, Db, Error, Layout, Plan, Planted, Row, Under, Value, common, sizes, takes};
use crate::space::Extent;
use crate::system::File;
use hardwood_format::leaf::Limits;

/// A tree being built aside.
#[derive(Debug)]
pub struct Load {
    layout: Layout,
    stamp: Seq,
    /// The rows not yet written, which fit in one leaf together: under the prefix they share, their cells take
    /// `cells` bytes.
    rows: Vec<Row>,
    prefix: usize,
    cells: usize,
    /// The last key of the leaf written last.
    before: Option<Bytes>,
    /// What each leaf written is to its parent.
    leaves: Vec<(Bytes, Under)>,
    /// What it filled of each extent it was given before the one it is filling.
    filled: Vec<Extent>,
    /// The extent it is filling, and how many of its pages it has filled.
    filling: Option<(Extent, u64)>,
}

impl Load {
    /// A load of a tree of `layout`, its pages stamped `stamp`: a number before that of the commit that is to plant
    /// it, and not none.
    ///
    /// # Errors
    ///
    /// [`Error::FieldUnsound`] for a layout no tree may have.
    ///
    /// # Panics
    ///
    /// If `stamp` is none.
    pub fn new(layout: Layout, stamp: Seq) -> Result<Load, Error> {
        assert!(stamp != Seq::NONE, "a page is stamped with a commit");
        if !layout.is_sound() {
            return Err(Error::FieldUnsound);
        }
        Ok(Load {
            layout,
            stamp,
            rows: Vec::new(),
            prefix: 0,
            cells: 0,
            before: None,
            leaves: Vec::new(),
            filled: Vec::new(),
            filling: None,
        })
    }

    /// Fill `extent` from here on, and say how many pages of the one it was filling it filled: none, if it was given
    /// none before or filled nothing of it, which is then no part of the tree.
    pub fn give(&mut self, extent: Extent) -> u64 {
        assert!(extent.1 > 0, "an extent has a page");
        let was = self.filling.replace((extent, 0));
        match was {
            Some(((first, _), used)) if used > 0 => {
                self.filled.push((first, used));
                used
            }
            _ => 0,
        }
    }

    /// How many pages it has filled of all it was given.
    #[must_use]
    pub fn pages(&self) -> u64 {
        self.filled.iter().map(|(_, pages)| pages).sum::<u64>() + self.filling.map_or(0, |(_, used)| used)
    }

    /// What it filled of each extent it was given, in the order it was given them.
    fn extents(&self) -> Vec<Extent> {
        let filling = self.filling.filter(|(_, used)| *used > 0).map(|((first, _), used)| (first, used));
        self.filled.iter().copied().chain(filling).collect()
    }
}

impl<F: File> Db<F> {
    /// Put a row after those put before it into a tree being built aside. A leaf it fills is written.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfOrder`] for a key that is not past the last one put; [`Error::ValueLacksField`] for a value too
    /// short for a field the tree keeps a summary of; [`Error::NoRoom`] if a leaf is to be written and what the load
    /// is filling has too little room left; and what the store refuses. The load is then as it was: what a store that
    /// refused wrote of a leaf is in pages the leaf is written into again.
    pub fn load_row(&mut self, load: &mut Load, key: &[u8], value: &[u8]) -> Result<(), Error> {
        let last = load.rows.last().map(|(key, _)| key).or(load.before.as_ref());
        if last.is_some_and(|last| last.as_slice() >= key) {
            return Err(Error::OutOfOrder);
        }
        if !takes(load.layout, value.len() as u64) {
            return Err(Error::ValueLacksField);
        }
        let (size, limits) = (self.store.page_size(), Limits::of(self.store.page_size()));
        let row: Row = (key.to_vec(), Value::Here(value.to_vec()));
        let cell = |row: &Row, prefix: usize| 7 + sizes(&row.0, Some(&row.1), prefix, limits);
        if let Some(first) = load.rows.first() {
            // Rows in order share no more with the first than the row before did.
            let prefix = common(&first.0, key).min(load.prefix);
            let cells = match prefix == load.prefix {
                true => load.cells,
                false => load.rows.iter().map(|row| cell(row, prefix)).sum(),
            };
            if 18 + prefix + cells + cell(&row, prefix) <= size {
                load.cells = cells + cell(&row, prefix);
                load.prefix = prefix;
                load.rows.push(row);
                return Ok(());
            }
            self.write_leaf(load)?;
        }
        load.prefix = key.len().min(limits.prefix);
        load.cells = cell(&row, load.prefix);
        load.rows.push(row);
        Ok(())
    }

    /// Write the branches over what was put into a tree being built aside, and say what is to be planted: none, if
    /// nothing was put. The pages are written and not synced.
    ///
    /// # Errors
    ///
    /// [`Error::NoRoom`] if what the load is filling has too little room left for the last leaf or for the branches,
    /// [`Error::TooDeep`], and what the store refuses. The load is then as [`Db::load_row`] leaves it.
    pub fn loaded(&mut self, load: &mut Load) -> Result<Option<Planted>, Error> {
        if !load.rows.is_empty() {
            self.write_leaf(load)?;
        }
        if load.leaves.is_empty() {
            return Ok(None);
        }
        let (stamp, layout, leaves) = (load.stamp, load.layout, core::mem::take(&mut load.leaves));
        let branches = |db: &mut Self| {
            let (mut top, mut height) = (leaves.clone(), 1u8);
            while top.len() > 1 {
                top = db.write_branches(&top, stamp, layout, true)?;
                height = height.checked_add(1).ok_or(Error::TooDeep)?;
            }
            Ok((top, height))
        };
        let written = self
            .pages_written(&branches)
            .and_then(|pages| self.room(load, pages))
            .and_then(|()| self.filled(load, branches));
        let (mut top, height) = match written {
            Ok(written) => written,
            Err(refused) => {
                load.leaves = leaves;
                return Err(refused);
            }
        };
        let (_, root) = top.pop().expect("a tree with a leaf has a root");
        let mut extents = Vec::new();
        for (first, pages) in load.extents() {
            extents.extend_from_slice(&Extents::one(PageNumber::new(first).ok_or(Malformed::Reserved)?, pages));
        }
        Ok(Some(Planted { root: root.child, height, layout, summary: root.summary, extents }))
    }

    /// Hold a tree built aside to what it says of itself, once its pages are synced: every page read back against the
    /// checksum and the stamp its parent holds, each key or value in pages of its own against its hash, and every page
    /// of every extent it names a page of it, once.
    ///
    /// # Errors
    ///
    /// What a page that is not what its parent says answers, as [`Db::verify`] does, and [`Error::NotTheTree`] if its
    /// pages are not those of its extents.
    pub fn hold_to(&mut self, planted: &Planted) -> Result<(), Error> {
        let mut pages = Vec::new();
        self.pages_under(&planted.root, planted.height, &mut pages)?;
        pages.sort_unstable();
        let mut named: Vec<Extent> = planted.extents().collect();
        named.sort_unstable();
        // Each page once, and in the extents with none of theirs left over.
        let mut at = named.iter().flat_map(|(first, pages)| *first..first + pages);
        let whole = pages.iter().flat_map(|(first, pages)| *first..first + pages).all(|page| at.next() == Some(page));
        if whole && at.next().is_none() { Ok(()) } else { Err(Error::NotTheTree(Malformed::Reserved)) }
    }

    /// The pages of a subtree, each read back and held to its parent, and the runs of what it spills, each held to its
    /// hash.
    fn pages_under(&mut self, child: &Child, level: u8, into: &mut Vec<Extent>) -> Result<(), Error> {
        let (spills, children) = self.parts(child, level)?;
        into.push((child.page.get(), 1));
        for spill in &spills {
            self.spilled(spill)?;
            into.extend(self.extents(spill)?);
        }
        for child in &children {
            self.pages_under(child, level - 1, into)?;
        }
        Ok(())
    }

    /// Write the rows a load holds as one leaf.
    fn write_leaf(&mut self, load: &mut Load) -> Result<(), Error> {
        let fence = match &load.before {
            // The shortest key past every key of the leaf before and not past any of this one.
            Some(before) => load.rows[0].0[..common(before, &load.rows[0].0) + 1].to_vec(),
            None => Vec::new(),
        };
        let (stamp, layout, rows) = (load.stamp, load.layout, core::mem::take(&mut load.rows));
        let leaf = |db: &mut Self| db.write_leaves(&rows, &fence, stamp, layout, true);
        let written =
            self.pages_written(&leaf).and_then(|pages| self.room(load, pages)).and_then(|()| self.filled(load, leaf));
        match written {
            Ok(written) => {
                debug_assert_eq!(written.len(), 1, "rows that fit in a leaf are written as one");
                load.leaves.extend(written);
                load.before = rows.last().map(|(key, _)| key.clone());
                Ok(())
            }
            Err(refused) => {
                load.rows = rows;
                Err(refused)
            }
        }
    }

    /// How many pages one after another `write` writes, counted and not written.
    fn pages_written<T>(&mut self, write: &dyn Fn(&mut Self) -> Result<T, Error>) -> Result<u64, Error> {
        let was = core::mem::replace(&mut self.plan, Plan { counting: true, ..Plan::default() });
        let counted = write(self);
        let plan = core::mem::replace(&mut self.plan, was);
        counted.map(|_| plan.count + plan.values.iter().sum::<u64>())
    }

    /// Whether what a load is filling has room for `pages` more pages one after another.
    fn room(&self, load: &Load, pages: u64) -> Result<(), Error> {
        match load.filling {
            Some(((_, has), used)) if has - used >= pages => Ok(()),
            _ => Err(Error::NoRoom { pages }),
        }
    }

    /// What `write` writes, into what a load is filling, which has room for it.
    fn filled<T>(&mut self, load: &mut Load, write: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        let ((first, has), used) = load.filling.expect("it has room");
        let plan = Plan { runs: vec![(first + used, has - used)], staging: true, ..Plan::default() };
        let was = core::mem::replace(&mut self.plan, plan);
        let written = write(self);
        let plan = core::mem::replace(&mut self.plan, was);
        // What was refused is written again where it was begun.
        if written.is_ok() {
            let left = plan.runs.first().map_or(0, |(_, left)| *left);
            load.filling = Some(((first, has), has - left));
        }
        written
    }
}
