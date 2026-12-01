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
//! What is here so far: put, insert if absent, compare and put, delete, get, scan, count and the names of the
//! trees, on trees that are there once something is put into them. A read is of the open write, of the newest
//! commit, or of a commit that is held: nothing is freed yet, so every commit's pages are there, and the kernel
//! reads one only while something holds it all the same, since that is the contract a caller has. No marks and
//! no trees taken away.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Bound;

use hardwood_format::Malformed;
use hardwood_format::branch::{self, Branch, Child};
use hardwood_format::catalog;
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
    root: Option<Node>,
    created: Seq,
}

/// A write that is open.
#[derive(Clone, Debug)]
struct Write {
    /// The trees it has touched. The rest are as the commit it began from has them.
    trees: BTreeMap<Bytes, Tree>,
}

/// A commit: the root of its catalog, if it has any tree. Its number is its place among the commits.
#[derive(Clone, Copy, Debug)]
struct Commit {
    catalog: Option<Child>,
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
        let none = Commit { catalog: None };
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

    /// The node a page is, read into memory.
    fn load(&mut self, child: &Child) -> Result<Node, Error> {
        let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
        match page::Header::read(&bytes)?.kind {
            Kind::Leaf => {
                let leaf = Leaf::open(&bytes)?;
                let mut rows = Vec::with_capacity(leaf.len());
                for cell in leaf.cells() {
                    let cell = cell?;
                    rows.push((self.whole(leaf.prefix(), &cell.key)?, self.whole(&[], &cell.value)?));
                }
                Ok(Node::Leaf(rows))
            }
            Kind::Branch => {
                let branch = Branch::open(&bytes)?;
                let mut entries = Vec::with_capacity(branch.len());
                for entry in branch.entries() {
                    let entry = entry?;
                    entries.push((self.whole(branch.prefix(), &entry.key)?, Node::Page(entry.child)));
                }
                Ok(Node::Branch(entries))
            }
        }
    }

    /// Which entry of a branch a key is under: the last whose separator is not past it, and the first if none.
    fn under(entries: &[(Bytes, Node)], key: &[u8]) -> usize {
        entries.iter().skip(1).take_while(|(separator, _)| separator.as_slice() <= key).count()
    }

    fn get_in(&mut self, node: &Node, key: &[u8]) -> Result<Option<Bytes>, Error> {
        match node {
            Node::Page(child) => {
                let node = self.load(child)?;
                self.get_in(&node, key)
            }
            Node::Leaf(rows) => {
                Ok(rows.binary_search_by(|(held, _)| held.as_slice().cmp(key)).ok().map(|at| rows[at].1.clone()))
            }
            Node::Branch(entries) if entries.is_empty() => Ok(None),
            Node::Branch(entries) => self.get_in(&entries[Self::under(entries, key)].1, key),
        }
    }

    /// Every row of `node` that is in `range`, in order or backward, until `each` says to stop. Whether it said
    /// so. `low` and `high` are what the node covers.
    fn walk(
        &mut self,
        node: &Node,
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<bool, Error> {
        match node {
            Node::Page(child) => {
                let node = self.load(child)?;
                self.walk(&node, range, backward, each)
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
                    if !self.walk(&entries[at].1, range, backward, each)? {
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
                let node = self.load(child)?;
                self.count_in(&node, range, low, high, leftmost)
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
                    count += self.count_in(child, range, below, above, first)?;
                }
                Ok(count)
            }
        }
    }

    /// The root a tree has in a commit, from the commit's catalog.
    fn committed(&mut self, commit: Commit, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let Some(catalog) = commit.catalog else { return Ok(None) };
        let Some(bytes) = self.get_in(&Node::Page(catalog), tree)? else { return Ok(None) };
        let entry = catalog::Entry::read(&bytes)?;
        let root = entry.root.map(|(page, checksum, stamp)| {
            Node::Page(Child { page, checksum, stamp, interval: entry.swapped, count: entry.count, hash: entry.hash })
        });
        Ok(Some(Tree { root, created: entry.created }))
    }

    /// Read the tree a read at `at` sees: `read` is given its root, or nothing if the tree is not there or holds
    /// nothing. A tree the open write has touched is taken out of the write while it is read and put back.
    fn reading<T>(
        &mut self,
        at: At,
        tree: &[u8],
        read: impl FnOnce(&mut Self, Option<&Node>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let commit = self.commit_at(at)?;
        let touched = self.write.as_mut().filter(|_| at == At::Writing).and_then(|write| write.trees.remove(tree));
        match touched {
            Some(touched) => {
                let answered = read(self, touched.root.as_ref());
                self.put_back(tree, touched);
                answered
            }
            None => {
                let committed = self.committed(commit, tree)?;
                read(self, committed.and_then(|tree| tree.root).as_ref())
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
            self.walk(&Node::Page(catalog), &all, false, &mut |name, _| {
                names.push(name.to_vec());
                true
            })?;
        }
        if at == At::Writing {
            let touched = self.write.iter().flat_map(|write| write.trees.keys());
            names.extend(touched.cloned());
            names.sort();
            names.dedup();
        }
        Ok(names)
    }

    /// The value under a key.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn get(&mut self, at: At, tree: &[u8], key: &[u8]) -> Result<Option<Bytes>, Error> {
        self.reading(at, tree, |db, root| match root {
            Some(root) => db.get_in(root, key),
            None => Ok(None),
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
        self.reading(at, tree, |db, root| {
            let mut rows = Vec::new();
            if let (Some(root), true) = (root, limit > 0) {
                db.walk(root, range, backward, &mut |key, value| {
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
        self.reading(at, tree, |db, root| match root {
            Some(root) => db.count_in(root, range, &[], None, true),
            None => Ok(0),
        })
    }

    /// Change a node that is in memory, reading it there first if it is a page. Whether the key was there.
    fn change(&mut self, node: &mut Node, key: &[u8], value: Option<&[u8]>) -> Result<bool, Error> {
        if let Node::Page(child) = node {
            *node = self.load(child)?;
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
            Node::Branch(entries) if entries.is_empty() => {
                *node = Node::Leaf(Vec::new());
                self.change(node, key, value)
            }
            Node::Branch(entries) => {
                let at = Self::under(entries, key);
                self.change(&mut entries[at].1, key, value)
            }
        }
    }

    /// The tree as the open write has it, taken out of the write to be changed: it is put back whatever comes of
    /// the change, since a node read into memory is the node it was.
    fn taken(&mut self, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        match write.trees.remove(tree) {
            Some(touched) => Ok(Some(touched)),
            None => {
                let newest = self.commits[self.commits.len() - 1];
                self.committed(newest, tree)
            }
        }
    }

    fn put_back(&mut self, name: &[u8], tree: Tree) {
        if let Some(write) = &mut self.write {
            write.trees.insert(name.to_vec(), tree);
        }
    }

    /// Put a value under a key, over whatever is there. Whether the key was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what reading a page can answer: the write is then as it was.
    pub fn put(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        let created = Seq::new(EPOCH, self.commits.len() as u32);
        let Some(mut held) = self.taken(tree)?.or(Some(Tree { root: None, created })) else { return Ok(false) };
        // A tree is made by what is put into it, and only once the put is done.
        let made = held.root.is_none();
        let mut root = held.root.take().unwrap_or(Node::Leaf(Vec::new()));
        let was = self.change(&mut root, key, Some(value));
        if was.is_ok() || !made {
            held.root = Some(root);
            self.put_back(tree, held);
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
        let was = match &mut held.root {
            Some(root) => self.change(root, key, None),
            None => Ok(false),
        };
        // A tree a delete only looked at is not one the write has touched, unless it had touched it already:
        // putting it back is harmless either way, since it is the tree the commit has.
        self.put_back(tree, held);
        was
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
                    let cells: usize = rows[from..to]
                        .iter()
                        .map(|(key, value)| 7 + Self::sizes(key, Some(value), prefix, limits))
                        .sum();
                    18 + prefix + cells <= size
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
                    let all: usize = entries[from..to]
                        .iter()
                        .map(|(key, _)| 5 + Child::BYTES + Self::sizes(key, None, prefix, limits))
                        .sum();
                    20 + prefix + all <= size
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
                    writer
                        .push(&branch::Entry { key: *key, child: *child, summary: &[] })
                        .map_err(|_| Malformed::OverLimit)?;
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

    /// Write what of a node is in memory, the lowest first, and say what it is to its parent: nothing, if it
    /// holds nothing; more than one thing, if it needed more than one page.
    fn write_out(&mut self, node: &Node, fence: &[u8], seq: Seq) -> Result<Vec<(Bytes, Child)>, Error> {
        match node {
            Node::Page(child) => Ok(vec![(fence.to_vec(), *child)]),
            Node::Leaf(rows) => self.write_leaves(rows, fence, seq),
            Node::Branch(entries) => {
                let mut below = Vec::new();
                for (separator, child) in entries {
                    // The first thing written is under the fence, whatever separator its entry had: what was
                    // first may hold nothing now.
                    let fence = if below.is_empty() { fence } else { separator.as_slice() };
                    below.extend(self.write_out(child, fence, seq)?);
                }
                match below.len() {
                    0 | 1 => Ok(below),
                    _ => self.write_branches(&below, seq),
                }
            }
        }
    }

    /// Write a tree, and say what its root is: nothing if it holds nothing.
    fn write_tree(&mut self, root: &Node, seq: Seq) -> Result<Option<Child>, Error> {
        let mut top = self.write_out(root, &[], seq)?;
        while top.len() > 1 {
            top = self.write_branches(&top, seq)?;
        }
        Ok(top.pop().map(|(_, child)| child))
    }

    /// Commit the write that is open, and say the commit's number.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; and what the page store can answer, with the write then as it was, to be committed
    /// again or given up.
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
        let seq = Seq::new(EPOCH, self.commits.len() as u32);
        let mut catalog = before.catalog.map(Node::Page);
        for (name, tree) in &write.trees {
            let root = match &tree.root {
                Some(root) => self.write_tree(root, seq)?,
                None => None,
            };
            let entry = catalog::Entry {
                root: root.map(|child| (child.page, child.checksum, child.stamp)),
                swapped: Seq::NONE,
                count: root.map_or(0, |child| child.count),
                hash: root.map_or([0; 16], |child| child.hash),
                created: tree.created,
                layout: catalog::Layout::default(),
                summary: &[],
            };
            let mut bytes = [0; catalog::Entry::MOST];
            let len = entry.write(&mut bytes)?;
            let mut node = catalog.take().unwrap_or(Node::Leaf(Vec::new()));
            self.change(&mut node, name, Some(&bytes[..len]))?;
            catalog = Some(node);
        }
        let catalog = match &catalog {
            Some(node) => self.write_tree(node, seq)?,
            None => None,
        };
        self.commits.push(Commit { catalog });
        Ok(self.newest())
    }
}
