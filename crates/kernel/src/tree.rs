//! The tree: keys in order under named trees, read at a commit or in the write that is open.
//!
//! A database is a catalog of named trees, and the catalog is a tree like any other whose values are what
//! `format::catalog` says of each. A commit is a catalog's root. Nothing a commit wrote is written over, so a
//! commit is read for as long as it is kept, by going down from its root.
//!
//! **What a write changes is in memory until it commits.** A node is a page in the file, or it is rows or
//! entries in memory. Changing a page's node reads the page into memory and changes that; nothing in the file
//! changes. At commit the changed nodes are written, the lowest first: rows are packed into as many leaves as
//! they need, each leaf is given a page and sealed, and its parent is then written with the leaf's page, its
//! checksum and its stamp, and so on up to a new catalog. So a tree takes its shape when it is written, and a
//! page is given its place when its commit is made.
//!
//! **A commit the system refuses has changed nothing.** The nodes are written from, not taken apart, so the
//! write is as it was and may be committed again. What reached the file is pages nothing refers to.
//!
//! **What every branch entry says of its child** it is given when the child is written: how many keys are under
//! it, and their content hash, which is the sum of [`lift`] over them.
//!
//! **Every way down is held to the tree's height.** The catalog says how many levels a tree has. A page so many
//! levels below the root is a branch and the last is a leaf, and a page of the other kind is an error on that
//! read. So every leaf of a tree is as far down as every other, and a tree is written so: a branch left with one
//! child is still a branch, unless it is the root, which then gives way to its child.
//!
//! What is here so far: trees made with a layout or by what is put into them, dropped, renamed and swapped; put,
//! insert if absent, compare and put, delete, and delete of a range, which cuts out whole pages it does not
//! read; get, scan, count and the names of the trees. A read is of the open write, of the newest commit, or of a
//! commit that is held: nothing is freed yet, so every commit's pages are there, and the kernel reads one only
//! while something holds it all the same, since that is the contract a caller has. No marks yet, and a tree's
//! summaries are named and not yet kept.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Bound;

use hardwood_format::Malformed;
use hardwood_format::branch::{self, Branch, Child};
use hardwood_format::catalog;
pub use hardwood_format::catalog::{Field, Layout};
use hardwood_format::file::Database;
use hardwood_format::hash::Blake3;
use hardwood_format::leaf::{self, Cell, Leaf, Limits, Part, Spill};
use hardwood_format::page::{self, Kind};
use hardwood_format::seq::Seq;

use crate::store::{self, Kept, Store};
use crate::system::File;

/// Bytes: a key, a value or a tree's name.
pub type Bytes = Vec<u8>;

/// The keys from one bound to another.
pub type Range = (Bound<Bytes>, Bound<Bytes>);

/// What a read is of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum At {
    /// The write that is open, with everything it has done so far.
    Writing,
    /// What the newest commit left.
    Newest,
    /// What the commit a handle holds left.
    Held(u64),
}

/// Why something was not done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// It needs a write to be open, and none is.
    NoWrite,
    /// A write is open, and one is open at a time.
    WriteOpen,
    /// The handle it names holds nothing: it was never given, or was let go.
    NoSuchHold,
    /// The tree it names is not there.
    NoSuchTree,
    /// A tree of the name it would give is there already.
    TreeThere,
    /// A field of the layout it would make a tree with is of a width that field may not be.
    FieldUnsound,
    /// The value is too short to hold a field the tree keeps a summary of.
    ValueLacksField,
    /// The tree would be more than 255 levels.
    TooDeep,
    /// The page store refused, or found a page that is not to be believed.
    Store(store::Error),
    /// A page is whole and is not what the tree has there: a leaf where a branch must be, an entry that is not
    /// one, or bytes in pages of their own that are not what their hash says.
    NotTheTree(Malformed),
}

impl From<store::Error> for Error {
    fn from(error: store::Error) -> Error {
        Error::Store(error)
    }
}

impl From<Malformed> for Error {
    fn from(why: Malformed) -> Error {
        Error::NotTheTree(why)
    }
}

/// What the content hash is a sum of: the hash of a key's length, the key and the value, as a number. The
/// length is there so that a byte at the end of a key and the same byte at the start of its value are not one
/// row.
#[must_use]
pub fn lift(key: &[u8], value: &[u8]) -> u128 {
    let mut hash = Blake3::new();
    hash.update(&(key.len() as u64).to_le_bytes());
    hash.update(key);
    hash.update(value);
    u128::from_le_bytes(hash.finish_128())
}

/// A node of a tree: a page in the file, or what a write has made of one.
#[derive(Clone, Debug)]
enum Node {
    /// A page, and what its parent says of it.
    Page(Child),
    /// Keys in order and what is under each.
    Leaf(Vec<(Bytes, Bytes)>),
    /// Separators in order and the node each leads to. The first is the branch's fence.
    Branch(Vec<(Bytes, Node)>),
}

/// A tree as a write has it.
#[derive(Clone, Debug)]
struct Tree {
    /// Its root, if it has one, and how many levels it has as it stands: of a root in memory, the level the root
    /// is at, whatever it holds.
    root: Option<Node>,
    height: u8,
    created: Seq,
    /// The commit that last made its root a page that commit did not write.
    swapped: Seq,
    layout: Layout,
}

impl Tree {
    fn new(created: Seq, layout: Layout) -> Tree {
        Tree { root: None, height: 0, created, swapped: Seq::NONE, layout }
    }

    /// Whether `value` holds every field the tree keeps a summary of.
    fn takes(&self, value: &[u8]) -> bool {
        let holds = |field: Field| usize::from(field.at) + usize::from(field.width) <= value.len();
        [self.layout.sum, self.layout.least_and_greatest].into_iter().flatten().all(holds)
    }
}

/// A write that is open.
#[derive(Clone, Debug)]
struct Write {
    /// The trees it has touched, and those it has taken away, which are `None`. The rest are as the commit it
    /// began from has them.
    trees: BTreeMap<Bytes, Option<Tree>>,
}

/// A commit: the root of its catalog, if it has any tree, and how many levels the catalog has. Its number is its
/// place among the commits.
#[derive(Clone, Copy, Debug)]
struct Commit {
    catalog: Option<Child>,
    height: u8,
}

/// A database: its commits and the write that is open, over a page store.
#[derive(Debug)]
pub struct Db<F: File> {
    store: Store<F>,
    kept: Kept,
    commits: Vec<Commit>,
    /// What each handle holds: the commit's place among the commits.
    held: BTreeMap<u64, usize>,
    /// How many handles have been given.
    handles: u64,
    write: Option<Write>,
}

/// How many pages a database keeps in memory.
const KEEPS: usize = 256;

/// The first commit's epoch. Sessions and their epochs arrive with the journal.
const EPOCH: u32 = 1;

fn common(one: &[u8], other: &[u8]) -> usize {
    one.iter().zip(other).take_while(|(one, other)| one == other).count()
}

fn after_start(range: &Range, key: &[u8]) -> bool {
    match &range.0 {
        Bound::Included(start) => key >= start.as_slice(),
        Bound::Excluded(start) => key > start.as_slice(),
        Bound::Unbounded => true,
    }
}

fn before_end(range: &Range, key: &[u8]) -> bool {
    match &range.1 {
        Bound::Included(end) => key <= end.as_slice(),
        Bound::Excluded(end) => key < end.as_slice(),
        Bound::Unbounded => true,
    }
}

/// Whether every key from `low` up to but not `high` is in `range`: `high` of `None` is no upper end.
fn covers(range: &Range, low: &[u8], high: Option<&[u8]>) -> bool {
    let from = after_start(range, low);
    let to = match (&range.1, high) {
        (Bound::Unbounded, _) => true,
        (_, None) => false,
        (Bound::Included(end) | Bound::Excluded(end), Some(high)) => high <= end.as_slice(),
    };
    from && to
}

/// Whether no key from `low` up to but not `high` is in `range`.
fn misses(range: &Range, low: &[u8], high: Option<&[u8]>) -> bool {
    let below = match &range.0 {
        Bound::Included(start) | Bound::Excluded(start) => high.is_some_and(|high| high <= start.as_slice()),
        Bound::Unbounded => false,
    };
    let above = match &range.1 {
        Bound::Included(end) => low > end.as_slice(),
        Bound::Excluded(end) => low >= end.as_slice(),
        Bound::Unbounded => false,
    };
    below || above
}

impl<F: File> Db<F> {
    /// Make a database in a file that holds none.
    ///
    /// # Errors
    ///
    /// What [`Store::create`] refuses.
    pub fn create(file: F, page_size: u32, database: Database) -> Result<Db<F>, Error> {
        let store = Store::create(file, page_size, database)?;
        let none = Commit { catalog: None, height: 0 };
        Ok(Db { store, kept: Kept::new(KEEPS), commits: vec![none], held: BTreeMap::new(), handles: 0, write: None })
    }

    /// The page store, for a check to look at.
    #[must_use]
    pub fn store(&self) -> &Store<F> {
        &self.store
    }

    /// The page store, for a check to say what the system refuses next.
    pub fn store_mut(&mut self) -> &mut Store<F> {
        &mut self.store
    }

    /// The number of the newest commit.
    #[must_use]
    pub fn newest(&self) -> u64 {
        self.commits.len() as u64 - 1
    }

    /// Begin a write.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if one is open.
    pub fn begin(&mut self) -> Result<(), Error> {
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        self.write = Some(Write { trees: BTreeMap::new() });
        Ok(())
    }

    /// Hold the newest commit, so that what it left can be read after later ones, and say the handle that holds
    /// it: one more than the last given, the first being 1.
    pub fn hold(&mut self) -> u64 {
        self.handles += 1;
        self.held.insert(self.handles, self.commits.len() - 1);
        self.handles
    }

    /// Let go of what a handle holds.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchHold`] if it holds nothing.
    pub fn let_go(&mut self, handle: u64) -> Result<(), Error> {
        self.held.remove(&handle).map(|_| ()).ok_or(Error::NoSuchHold)
    }

    /// Give up the write that is open, and everything it did.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`] if none is open.
    pub fn abort(&mut self) -> Result<(), Error> {
        self.write.take().map(|_| ()).ok_or(Error::NoWrite)
    }

    fn commit_at(&self, at: At) -> Result<Commit, Error> {
        let newest = self.commits[self.commits.len() - 1];
        match at {
            At::Writing if self.write.is_some() => Ok(newest),
            At::Writing => Err(Error::NoWrite),
            At::Newest => Ok(newest),
            At::Held(handle) => self.held.get(&handle).map(|at| self.commits[*at]).ok_or(Error::NoSuchHold),
        }
    }

    /// Bytes that lie in pages of their own, held to their hash.
    fn spilled(&mut self, spill: &Spill) -> Result<Bytes, Error> {
        let len = usize::try_from(spill.len).map_err(|_| Malformed::OverLimit)?;
        let mut bytes = vec![0; len];
        self.store.read_spilled(spill.page, 0, &mut bytes)?;
        if Blake3::of(&bytes) == spill.hash { Ok(bytes) } else { Err(Error::NotTheTree(Malformed::Reserved)) }
    }

    fn whole(&mut self, prefix: &[u8], part: &Part<'_>) -> Result<Bytes, Error> {
        let mut bytes = [prefix, part.here].concat();
        if let Some(rest) = &part.rest {
            bytes.extend(self.spilled(rest)?);
        }
        Ok(bytes)
    }

    /// The node a page is, read into memory. A page `level` levels above nothing is a leaf at one and a branch
    /// above that, or it is not the tree's.
    fn load(&mut self, child: &Child, level: u8) -> Result<Node, Error> {
        let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
        match (page::Header::read(&bytes)?.kind, level) {
            (Kind::Leaf, 1) => {
                let leaf = Leaf::open(&bytes)?;
                let mut rows = Vec::with_capacity(leaf.len());
                for cell in leaf.cells() {
                    let cell = cell?;
                    rows.push((self.whole(leaf.prefix(), &cell.key)?, self.whole(&[], &cell.value)?));
                }
                Ok(Node::Leaf(rows))
            }
            (Kind::Branch, 2..) => {
                let branch = Branch::open(&bytes)?;
                let mut entries = Vec::with_capacity(branch.len());
                for entry in branch.entries() {
                    let entry = entry?;
                    entries.push((self.whole(branch.prefix(), &entry.key)?, Node::Page(entry.child)));
                }
                Ok(Node::Branch(entries))
            }
            (Kind::Leaf, _) => Err(Error::NotTheTree(Malformed::NotA(Kind::Branch))),
            (Kind::Branch, _) => Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
    }

    /// Which entry of a branch a key is under: the last whose separator is not past it, and the first if none.
    fn under(entries: &[(Bytes, Node)], key: &[u8]) -> usize {
        entries.iter().skip(1).take_while(|(separator, _)| separator.as_slice() <= key).count()
    }

    fn get_in(&mut self, node: &Node, level: u8, key: &[u8]) -> Result<Option<Bytes>, Error> {
        match node {
            Node::Page(child) => {
                let node = self.load(child, level)?;
                self.get_in(&node, level, key)
            }
            Node::Leaf(rows) => {
                Ok(rows.binary_search_by(|(held, _)| held.as_slice().cmp(key)).ok().map(|at| rows[at].1.clone()))
            }
            Node::Branch(entries) if entries.is_empty() => Ok(None),
            Node::Branch(entries) => self.get_in(&entries[Self::under(entries, key)].1, level - 1, key),
        }
    }

    /// Every row of `node` that is in `range`, in order or backward, until `each` says to stop. Whether it went
    /// on to the end.
    fn walk(
        &mut self,
        node: &Node,
        level: u8,
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<bool, Error> {
        match node {
            Node::Page(child) => {
                let node = self.load(child, level)?;
                self.walk(&node, level, range, backward, each)
            }
            Node::Leaf(rows) => {
                let within = |(key, _): &&(Bytes, Bytes)| after_start(range, key) && before_end(range, key);
                let mut go = |row: &(Bytes, Bytes)| each(&row.0, &row.1);
                let stopped = if backward {
                    rows.iter().rev().filter(within).any(|row| !go(row))
                } else {
                    rows.iter().filter(within).any(|row| !go(row))
                };
                Ok(!stopped)
            }
            Node::Branch(entries) => {
                let order: Vec<usize> =
                    if backward { (0..entries.len()).rev().collect() } else { (0..entries.len()).collect() };
                for at in order {
                    // The first entry covers from wherever the branch does, which is no higher than no key.
                    let low: &[u8] = if at == 0 { &[] } else { &entries[at].0 };
                    let high = entries.get(at + 1).map(|(separator, _)| separator.as_slice());
                    if misses(range, low, high) {
                        continue;
                    }
                    if !self.walk(&entries[at].1, level - 1, range, backward, each)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    /// How many keys of `node` are in `range`, where the node covers from `low` up to but not `high`.
    fn count_in(
        &mut self,
        node: &Node,
        level: u8,
        range: &Range,
        low: &[u8],
        high: Option<&[u8]>,
        leftmost: bool,
    ) -> Result<u64, Error> {
        // A page all of whose keys are in the range is counted by what its parent says of it, and not read. The
        // leftmost may hold keys below its separator, so it is counted so only from no lower end.
        let all = covers(range, low, high) && (!leftmost || matches!(range.0, Bound::Unbounded));
        match node {
            Node::Page(child) if all => Ok(child.count),
            Node::Page(child) => {
                let node = self.load(child, level)?;
                self.count_in(&node, level, range, low, high, leftmost)
            }
            Node::Leaf(rows) => {
                Ok(rows.iter().filter(|(key, _)| after_start(range, key) && before_end(range, key)).count() as u64)
            }
            Node::Branch(entries) => {
                let mut count = 0;
                for (at, (separator, child)) in entries.iter().enumerate() {
                    let below = if at == 0 { low } else { separator.as_slice() };
                    let above = entries.get(at + 1).map(|(separator, _)| separator.as_slice()).or(high);
                    let first = leftmost && at == 0;
                    if !first && misses(range, below, above) {
                        continue;
                    }
                    count += self.count_in(child, level - 1, range, below, above, first)?;
                }
                Ok(count)
            }
        }
    }

    /// The tree a commit has under a name, from the commit's catalog.
    fn committed(&mut self, commit: Commit, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let Some(catalog) = commit.catalog else { return Ok(None) };
        let Some(bytes) = self.get_in(&Node::Page(catalog), commit.height, tree)? else { return Ok(None) };
        let entry = catalog::Entry::read(&bytes)?;
        let root = entry.root.map(|(page, checksum, stamp)| {
            Node::Page(Child { page, checksum, stamp, interval: entry.swapped, count: entry.count, hash: entry.hash })
        });
        Ok(Some(Tree {
            root,
            height: entry.height,
            created: entry.created,
            swapped: entry.swapped,
            layout: entry.layout,
        }))
    }

    /// Read the tree a read at `at` sees: `read` is given the tree, or nothing if it is not there. A tree the
    /// open write has touched is taken out of the write while it is read and put back.
    fn reading<T>(
        &mut self,
        at: At,
        tree: &[u8],
        read: impl FnOnce(&mut Self, Option<&Tree>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let commit = self.commit_at(at)?;
        let touched = self.write.as_mut().filter(|_| at == At::Writing).and_then(|write| write.trees.remove(tree));
        match touched {
            Some(touched) => {
                let answered = read(self, touched.as_ref());
                if let Some(write) = &mut self.write {
                    write.trees.insert(tree.to_vec(), touched);
                }
                answered
            }
            None => {
                let committed = self.committed(commit, tree)?;
                read(self, committed.as_ref())
            }
        }
    }

    /// The names of the trees there are, in order.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], [`Error::NoSuchHold`], and what reading a page can answer.
    pub fn trees(&mut self, at: At) -> Result<Vec<Bytes>, Error> {
        let commit = self.commit_at(at)?;
        let mut names: Vec<Bytes> = Vec::new();
        if let Some(catalog) = commit.catalog {
            let all = (Bound::Unbounded, Bound::Unbounded);
            self.walk(&Node::Page(catalog), commit.height, &all, false, &mut |name, _| {
                names.push(name.to_vec());
                true
            })?;
        }
        if let Some(write) = self.write.as_ref().filter(|_| at == At::Writing) {
            names.retain(|name| !write.trees.contains_key(name));
            names.extend(write.trees.iter().filter(|(_, tree)| tree.is_some()).map(|(name, _)| name.clone()));
            names.sort();
        }
        Ok(names)
    }

    /// The value under a key.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn get(&mut self, at: At, tree: &[u8], key: &[u8]) -> Result<Option<Bytes>, Error> {
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.get_in(root, height, key),
                None => Ok(None),
            }
        })
    }

    /// The keys of a range and what is under them, in order from its start or backward from its end, and no more
    /// than `limit` of them.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn scan(
        &mut self,
        at: At,
        tree: &[u8],
        range: &Range,
        backward: bool,
        limit: usize,
    ) -> Result<Vec<(Bytes, Bytes)>, Error> {
        self.reading(at, tree, |db, tree| {
            let mut rows = Vec::new();
            let root = tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height)));
            if let (Some((root, height)), true) = (root, limit > 0) {
                db.walk(root, height, range, backward, &mut |key, value| {
                    rows.push((key.to_vec(), value.to_vec()));
                    rows.len() < limit
                })?;
            }
            Ok(rows)
        })
    }

    /// How many keys a range holds.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn count(&mut self, at: At, tree: &[u8], range: &Range) -> Result<u64, Error> {
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.count_in(root, height, range, &[], None, true),
                None => Ok(0),
            }
        })
    }

    /// A node of `level` levels that holds nothing.
    fn nothing(level: u8) -> Node {
        match level {
            0 | 1 => Node::Leaf(Vec::new()),
            _ => Node::Branch(vec![(Vec::new(), Self::nothing(level - 1))]),
        }
    }

    /// Change a node that is in memory, reading it there first if it is a page. Whether the key was there.
    fn change(&mut self, node: &mut Node, level: u8, key: &[u8], value: Option<&[u8]>) -> Result<bool, Error> {
        if let Node::Page(child) = node {
            *node = self.load(child, level)?;
        }
        match node {
            Node::Page(_) => unreachable!("it was read into memory"),
            Node::Leaf(rows) => {
                let found = rows.binary_search_by(|(held, _)| held.as_slice().cmp(key));
                match (found, value) {
                    (Ok(at), Some(value)) => rows[at].1 = value.to_vec(),
                    (Ok(at), None) => drop(rows.remove(at)),
                    (Err(at), Some(value)) => rows.insert(at, (key.to_vec(), value.to_vec())),
                    (Err(_), None) => {}
                }
                Ok(found.is_ok())
            }
            Node::Branch(entries) => {
                if entries.is_empty() {
                    // Everything under it was cut out. What is put goes into a way down made for it.
                    entries.push((Vec::new(), Self::nothing(level - 1)));
                }
                let at = Self::under(entries, key);
                self.change(&mut entries[at].1, level - 1, key, value)
            }
        }
    }

    /// Take every key of `range` out of a node that is in memory, and say how many there were. A page all of
    /// whose keys are in the range goes whole, counted by what its parent says of it and not read.
    fn cut(
        &mut self,
        node: &mut Node,
        level: u8,
        range: &Range,
        low: &[u8],
        high: Option<&[u8]>,
        leftmost: bool,
    ) -> Result<u64, Error> {
        if let Node::Page(child) = node {
            *node = self.load(child, level)?;
        }
        match node {
            Node::Page(_) => unreachable!("it was read into memory"),
            Node::Leaf(rows) => {
                let before = rows.len();
                rows.retain(|(key, _)| !(after_start(range, key) && before_end(range, key)));
                Ok((before - rows.len()) as u64)
            }
            Node::Branch(entries) => {
                let (mut gone, mut at) = (0, 0);
                // The first entry stays the first while it is there, so what is leftmost is found again each time.
                let mut is_first = leftmost;
                while at < entries.len() {
                    let below = if at == 0 { low.to_vec() } else { entries[at].0.clone() };
                    let above =
                        entries.get(at + 1).map(|(separator, _)| separator.clone()).or(high.map(<[u8]>::to_vec));
                    let first = is_first && at == 0;
                    let all =
                        covers(range, &below, above.as_deref()) && (!first || matches!(range.0, Bound::Unbounded));
                    match &entries[at].1 {
                        Node::Page(child) if all => {
                            gone += child.count;
                            entries.remove(at);
                            // What comes after is no longer the leftmost of anything, and neither is its page.
                            is_first = false;
                            continue;
                        }
                        _ if !first && misses(range, &below, above.as_deref()) => {}
                        _ => gone += self.cut(&mut entries[at].1, level - 1, range, &below, above.as_deref(), first)?,
                    }
                    at += 1;
                }
                Ok(gone)
            }
        }
    }

    /// Whether the open write has a tree of this name.
    fn there(&mut self, tree: &[u8]) -> Result<bool, Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?;
        match write.trees.get(tree) {
            Some(touched) => Ok(touched.is_some()),
            None => {
                let newest = self.commits[self.commits.len() - 1];
                Ok(self.committed(newest, tree)?.is_some())
            }
        }
    }

    /// The tree as the open write has it, taken out of the write to be changed: it is put back whatever comes of
    /// the change, since a node read into memory is the node it was.
    fn taken(&mut self, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        match write.trees.get(tree) {
            Some(None) => Ok(None),
            Some(Some(_)) => Ok(write.trees.remove(tree).flatten()),
            None => {
                let newest = self.commits[self.commits.len() - 1];
                self.committed(newest, tree)
            }
        }
    }

    fn put_back(&mut self, name: &[u8], tree: Option<Tree>) {
        if let Some(write) = &mut self.write {
            write.trees.insert(name.to_vec(), tree);
        }
    }

    fn making(&self) -> Seq {
        Seq::new(EPOCH, self.commits.len() as u32)
    }

    /// Make a tree that carries the summaries of `layout`.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TreeThere`] if a tree has the name; [`Error::FieldUnsound`] if a field of
    /// the layout is of a width it may not be.
    pub fn create_tree(&mut self, tree: &[u8], layout: Layout) -> Result<(), Error> {
        if self.there(tree)? {
            return Err(Error::TreeThere);
        }
        if !layout.is_sound() {
            return Err(Error::FieldUnsound);
        }
        self.put_back(tree, Some(Tree::new(self.making(), layout)));
        Ok(())
    }

    /// Take a tree away, with everything in it. Whether it was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what reading a page can answer.
    pub fn drop_tree(&mut self, tree: &[u8]) -> Result<bool, Error> {
        let was = self.there(tree)?;
        if was {
            self.put_back(tree, None);
        }
        Ok(was)
    }

    /// Give a tree another name.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::NoSuchTree`] if no tree has the name it has; [`Error::TreeThere`] if a tree
    /// has the name it is to have.
    pub fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), Error> {
        if !self.there(from)? {
            return Err(Error::NoSuchTree);
        }
        if self.there(to)? {
            return Err(Error::TreeThere);
        }
        let moved = self.taken(from)?;
        self.put_back(from, None);
        self.put_back(to, moved);
        Ok(())
    }

    /// Give each of two trees what the other holds, its layout with it.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and [`Error::NoSuchTree`] if either is not there.
    pub fn swap(&mut self, one: &[u8], other: &[u8]) -> Result<(), Error> {
        if !self.there(one)? || !self.there(other)? {
            return Err(Error::NoSuchTree);
        }
        if one != other {
            // Taking the first out of the write changes the write, so if the second cannot be read the first
            // goes back as it was.
            let held = self.taken(one)?;
            match self.taken(other) {
                Ok(others) => {
                    self.put_back(one, others);
                    self.put_back(other, held);
                }
                Err(refused) => {
                    self.put_back(one, held);
                    return Err(refused);
                }
            }
        }
        Ok(())
    }

    /// Put a value under a key, over whatever is there. Whether the key was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::ValueLacksField`] if the value is too short for a field the tree keeps a
    /// summary of; and what reading a page can answer. The write is then as it was.
    pub fn put(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        // A tree is made by what is put into it, and only once the put is done.
        let (mut held, made) = match self.taken(tree)? {
            Some(held) => (held, false),
            None => (Tree::new(self.making(), Layout::default()), true),
        };
        if !held.takes(value) {
            self.put_back(tree, Some(held));
            return Err(Error::ValueLacksField);
        }
        if held.root.is_none() {
            (held.root, held.height) = (Some(Node::Leaf(Vec::new())), 1);
        }
        let height = held.height;
        let was = match &mut held.root {
            Some(root) => self.change(root, height, key, Some(value)),
            None => Ok(false),
        };
        if was.is_ok() || !made {
            self.put_back(tree, Some(held));
        }
        was
    }

    /// If what is under a key is `expected`, make it `new`: for each, `None` is the key not being there. Whether
    /// anything was done. A key that is not there and is not wanted makes no tree.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn compare_and_put(
        &mut self,
        tree: &[u8],
        key: &[u8],
        expected: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<bool, Error> {
        if self.get(At::Writing, tree, key)?.as_deref() != expected {
            return Ok(false);
        }
        match new {
            Some(new) => self.put(tree, key, new)?,
            None => self.delete(tree, key)?,
        };
        Ok(true)
    }

    /// Put a value under a key that is not there, and leave one that is. Whether it was put.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn insert_if_absent(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        self.compare_and_put(tree, key, None, Some(value))
    }

    /// Take a key away. Whether it was there.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn delete(&mut self, tree: &[u8], key: &[u8]) -> Result<bool, Error> {
        let Some(mut held) = self.taken(tree)? else { return Ok(false) };
        let height = held.height;
        let was = match &mut held.root {
            Some(root) => self.change(root, height, key, None),
            None => Ok(false),
        };
        self.put_back(tree, Some(held));
        was
    }

    /// Take every key of a range away, and say how many there were.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn delete_range(&mut self, tree: &[u8], range: &Range) -> Result<u64, Error> {
        let Some(mut held) = self.taken(tree)? else { return Ok(0) };
        let height = held.height;
        let everything = matches!(range, (Bound::Unbounded, Bound::Unbounded));
        let gone = match &mut held.root {
            // All of a tree goes without a page of it read.
            Some(Node::Page(child)) if everything => {
                let gone = child.count;
                held.root = None;
                held.height = 0;
                Ok(gone)
            }
            Some(root) => {
                // A cut takes pages out as it goes and reads others. If one cannot be read, what it has taken
                // out so far must not stay out: it is made of a copy, which is the tree only once it is done.
                let mut cut = root.clone();
                let gone = self.cut(&mut cut, height, range, &[], None, true);
                if gone.is_ok() {
                    *root = cut;
                }
                gone
            }
            None => Ok(0),
        };
        self.put_back(tree, Some(held));
        gone
    }

    /// Bytes too long for a cell, written to pages of their own.
    fn spill(&mut self, bytes: &[u8]) -> Result<Spill, Error> {
        let pages = (bytes.len() as u64).div_ceil(self.store.page_size() as u64);
        let page = self.store.take(pages)?;
        self.store.write_spilled(page, bytes)?;
        Ok(Spill { len: bytes.len() as u64, page, hash: Blake3::of(bytes) })
    }

    /// A key as a cell or an entry has one, after a prefix of `prefix` bytes: what does not fit is written to
    /// pages of its own.
    fn key_part<'k>(&mut self, key: &'k [u8], prefix: usize, limits: Limits) -> Result<Part<'k>, Error> {
        let rest = &key[prefix..];
        if rest.len() <= limits.key {
            return Ok(Part::whole(rest));
        }
        Ok(Part { here: &rest[..limits.key], rest: Some(self.spill(&rest[limits.key..])?) })
    }

    /// How many bytes a key takes in a page after a prefix of `prefix` bytes, and a value.
    fn sizes(key: &[u8], value: Option<&[u8]>, prefix: usize, limits: Limits) -> usize {
        let key = key.len() - prefix;
        let key = key.min(limits.key) + if key > limits.key { Spill::BYTES } else { 0 };
        key + value.map_or(0, |value| if value.len() > limits.value { Spill::BYTES } else { value.len() })
    }

    /// Write rows as leaves, as many as they need, and say what each is to its parent. `fence` is the separator
    /// the parent has for the first.
    fn write_leaves(&mut self, rows: &[(Bytes, Bytes)], fence: &[u8], seq: Seq) -> Result<Vec<(Bytes, Child)>, Error> {
        let size = self.store.page_size();
        let limits = Limits::of(size);
        let mut written = Vec::new();
        let mut from = 0;
        while from < rows.len() {
            // As many rows as fit, under the prefix they would then share.
            let (mut to, mut prefix) = (from + 1, rows[from].0.len().min(limits.prefix));
            loop {
                let fits = |to: usize, prefix: usize| {
                    let cell = |(key, value): &(Bytes, Bytes)| 7 + Self::sizes(key, Some(value), prefix, limits);
                    18 + prefix + rows[from..to].iter().map(cell).sum::<usize>() <= size
                };
                if to == rows.len() {
                    break;
                }
                let shared = common(&rows[from].0, &rows[to].0).min(limits.prefix);
                if !fits(to + 1, shared) {
                    break;
                }
                (to, prefix) = (to + 1, shared);
            }
            let mut page = vec![0; size];
            let (mut count, mut hash) = (0, 0u128);
            {
                let mut cells = Vec::with_capacity(to - from);
                for (key, value) in &rows[from..to] {
                    let key_part = self.key_part(key, prefix, limits)?;
                    let value_part = if value.len() > limits.value {
                        Part { here: &[], rest: Some(self.spill(value)?) }
                    } else {
                        Part::whole(value)
                    };
                    cells.push(Cell { key: key_part, value: value_part });
                    count += 1;
                    hash = hash.wrapping_add(lift(key, value));
                }
                let mut writer =
                    leaf::Writer::new(&mut page, seq, &rows[from].0[..prefix]).map_err(|_| Malformed::OverLimit)?;
                for cell in &cells {
                    writer.push(cell).map_err(|_| Malformed::OverLimit)?;
                }
                writer.finish();
            }
            let number = self.store.take(1)?;
            self.store.write(number, &page)?;
            let checksum = page::checksum(&page)?;
            let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
            // The shortest key that is past every key of the leaf before and not past any of this one.
            let separator = match from {
                0 => fence.to_vec(),
                _ => rows[from].0[..common(&rows[from - 1].0, &rows[from].0) + 1].to_vec(),
            };
            written.push((separator, child));
            from = to;
        }
        Ok(written)
    }

    /// Write entries as branches, as many as they need, and say what each is to its parent.
    fn write_branches(&mut self, entries: &[(Bytes, Child)], seq: Seq) -> Result<Vec<(Bytes, Child)>, Error> {
        let size = self.store.page_size();
        let limits = Limits::of(size);
        let mut written = Vec::new();
        let mut from = 0;
        while from < entries.len() {
            let (mut to, mut prefix) = (from + 1, entries[from].0.len().min(limits.prefix));
            loop {
                let fits = |to: usize, prefix: usize| {
                    let entry = |(key, _): &(Bytes, Child)| 5 + Child::BYTES + Self::sizes(key, None, prefix, limits);
                    20 + prefix + entries[from..to].iter().map(entry).sum::<usize>() <= size
                };
                if to == entries.len() {
                    break;
                }
                let shared = common(&entries[from].0, &entries[to].0).min(prefix);
                if !fits(to + 1, shared) {
                    break;
                }
                (to, prefix) = (to + 1, shared);
            }
            let mut page = vec![0; size];
            let (mut count, mut hash) = (0u64, 0u128);
            {
                let mut parts = Vec::with_capacity(to - from);
                for (separator, child) in &entries[from..to] {
                    parts.push(self.key_part(separator, prefix, limits)?);
                    count += child.count;
                    hash = hash.wrapping_add(u128::from_le_bytes(child.hash));
                }
                let mut writer = branch::Writer::new(&mut page, seq, &entries[from].0[..prefix], 0)
                    .map_err(|_| Malformed::OverLimit)?;
                for (key, (_, child)) in parts.iter().zip(&entries[from..to]) {
                    let entry = branch::Entry { key: *key, child: *child, summary: &[] };
                    writer.push(&entry).map_err(|_| Malformed::OverLimit)?;
                }
                writer.finish();
            }
            let number = self.store.take(1)?;
            self.store.write(number, &page)?;
            let checksum = page::checksum(&page)?;
            let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
            written.push((entries[from].0.clone(), child));
            from = to;
        }
        Ok(written)
    }

    /// What a branch in memory comes to a level down: what each of its children is to it, once written.
    fn write_below(
        &mut self,
        entries: &[(Bytes, Node)],
        level: u8,
        fence: &[u8],
        seq: Seq,
    ) -> Result<Vec<(Bytes, Child)>, Error> {
        let mut below = Vec::new();
        for (separator, child) in entries {
            // The first thing written is under the fence, whatever separator its entry had: what was first may
            // hold nothing now.
            let fence = if below.is_empty() { fence } else { separator.as_slice() };
            below.extend(self.write_out(child, level - 1, fence, seq)?);
        }
        Ok(below)
    }

    /// Write what of a node is in memory, the lowest first, and say what it is to its parent: nothing, if it
    /// holds nothing; more than one thing, if it needed more than one page. What it says is of pages at the
    /// node's own level: a branch left with one child is written as a branch of one.
    fn write_out(&mut self, node: &Node, level: u8, fence: &[u8], seq: Seq) -> Result<Vec<(Bytes, Child)>, Error> {
        match node {
            Node::Page(child) => Ok(vec![(fence.to_vec(), *child)]),
            Node::Leaf(rows) => self.write_leaves(rows, fence, seq),
            Node::Branch(entries) => {
                let below = self.write_below(entries, level, fence, seq)?;
                if below.is_empty() { Ok(below) } else { self.write_branches(&below, seq) }
            }
        }
    }

    /// Write a tree, and say what its root is, how many levels it has, and whether its root is a page this
    /// commit did not write: nothing and none if it holds nothing.
    fn write_tree(&mut self, root: &Node, height: u8, seq: Seq) -> Result<(Option<Child>, u8, bool), Error> {
        // A root that is a branch is written as what is under it, so that one left with a single child gives way
        // to the child, and that one to its own, down to a root with more than one or to a leaf.
        let (mut top, mut level) = match root {
            Node::Branch(entries) => (self.write_below(entries, height, &[], seq)?, height - 1),
            root => (self.write_out(root, height, &[], seq)?, height),
        };
        let mut gave_way = false;
        while top.len() == 1 && level > 1 && matches!(root, Node::Branch(_)) {
            let Node::Branch(entries) = self.load(&top[0].1, level)? else { break };
            if entries.len() != 1 {
                break;
            }
            let Some((_, Node::Page(child))) = entries.into_iter().next() else { break };
            (top, level, gave_way) = (vec![(Vec::new(), child)], level - 1, true);
        }
        while top.len() > 1 {
            top = self.write_branches(&top, seq)?;
            level = level.checked_add(1).ok_or(Error::TooDeep)?;
        }
        Ok(match top.pop() {
            Some((_, child)) => (Some(child), level, gave_way && child.stamp != seq),
            None => (None, 0, false),
        })
    }

    /// Commit the write that is open, and say the commit's number.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TooDeep`]; and what the page store can answer, with the write then as it
    /// was, to be committed again or given up.
    pub fn commit(&mut self) -> Result<u64, Error> {
        let write = self.write.take().ok_or(Error::NoWrite)?;
        let committed = self.commit_of(&write);
        if committed.is_err() {
            self.write = Some(write);
        }
        committed
    }

    fn commit_of(&mut self, write: &Write) -> Result<u64, Error> {
        let before = self.commits[self.commits.len() - 1];
        let seq = self.making();
        let mut catalog = before.catalog.map(Node::Page).unwrap_or(Node::Leaf(Vec::new()));
        let height = before.height.max(1);
        for (name, tree) in &write.trees {
            let Some(tree) = tree else {
                self.change(&mut catalog, height, name, None)?;
                continue;
            };
            let (root, levels, gave_way) = match &tree.root {
                Some(root) => self.write_tree(root, tree.height, seq)?,
                None => (None, 0, false),
            };
            let summary = [0; catalog::SUMMARY];
            let entry = catalog::Entry {
                root: root.map(|child| (child.page, child.checksum, child.stamp)),
                swapped: if gave_way { seq } else { tree.swapped },
                height: levels,
                count: root.map_or(0, |child| child.count),
                hash: root.map_or([0; 16], |child| child.hash),
                created: tree.created,
                layout: tree.layout,
                summary: &summary[..tree.layout.summary()],
            };
            let mut bytes = [0; catalog::Entry::MOST];
            let len = entry.write(&mut bytes)?;
            self.change(&mut catalog, height, name, Some(&bytes[..len]))?;
        }
        let (catalog, height, _) = self.write_tree(&catalog, height, seq)?;
        self.commits.push(Commit { catalog, height });
        Ok(self.newest())
    }
}
