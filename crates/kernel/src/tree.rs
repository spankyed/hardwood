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
//! commit that is held, and of no other: a commit nothing holds has pages that are written over.
//!
//! **What a commit stops using is found when it is made.** A node in memory remembers the page it was read
//! from. A page the write still has as a page is used, with all under it; a page it read into memory is written
//! again somewhere else, so it and what it spilled wait in [`crate::space`]'s queue; and a page it neither has
//! nor read went whole, with everything under it, and is read a few pages a commit by the commits after. Nothing
//! is noted as the write goes, so a write given up or gone back to a mark has nothing to undo.
//!
//! **A commit's pages are counted, then placed, then written.** The smallest free extent that holds them all is
//! found by their count, so a commit is packed once to count and once to write. Where no extent holds them, each
//! key or value that spills into several pages is kept a run of its own, from the smallest extent that holds it,
//! and the pages that go one at a time then fill the largest extents left, largest first.
//! A commit that fails gives back every run it took.
//!
//! **How full a page is.** What needs more than one page is cut so that its last two are as full as each other,
//! and what a write leaves under half a page is joined, when the commit is made, to the node before it under
//! the same branch, unless the two, cut as the write cuts them, would be cut back where they meet. The end of a tree is filled and left alone, so rows put in order fill their pages.
//!
//! **A mark is the write's trees as they were.** A node in memory is shared, and copied only where it is
//! changed, so a mark shares every node with the write until the write changes it: setting one costs a count for
//! each tree touched, and what it then holds is what is changed after it. Going back to a mark is having those
//! trees again.
//!
//! **What a tree sums is kept in every entry over it.** A tree made with a layout keeps the sum of one field and
//! the least and greatest of another, of everything under each page, in the page's entry in its parent, and of
//! the whole tree in the catalog. So a sum, a least and a greatest over a range are had from the entries of the
//! pages that lie wholly in it, as a count is, and a key is found by how many come before it the same way.

use alloc::collections::btree_map::Entry;
use alloc::collections::{BTreeMap, BTreeSet, BinaryHeap};
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::ops::{Bound, RangeBounds};

use hardwood_format::branch::{self, Branch, Child};
use hardwood_format::catalog;
pub use hardwood_format::catalog::{Field, Layout};
use hardwood_format::file::Database;
use hardwood_format::hash::{Blake3, CHUNK, Hash128};
use hardwood_format::head::{self, Head, Run};
use hardwood_format::journal::{Extents, Op, Record};
use hardwood_format::leaf::{self, Cell, Leaf, Limits, Part, Spill};
use hardwood_format::page::{self, Kind};
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};

use crate::space::{Extent, Space};

mod chain;
mod load;

use crate::store::{self, Access, Kept, Store};
use crate::system::File;
use crate::tracked::Ranges;
pub use load::{LOAD_EXTENT, Load};

/// Bytes: a key, a value or a tree's name.
pub type Bytes = Vec<u8>;

/// A key of a page as [`Db::held`] holds it: what its cell holds, and all of it after the page's prefix where it lies
/// in part elsewhere, read once.
struct Held<'a> {
    here: &'a [u8],
    whole: Option<Bytes>,
}

impl Held<'_> {
    /// All of the key after the page's prefix.
    fn bytes(&self) -> &[u8] {
        self.whole.as_deref().unwrap_or(self.here)
    }
}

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
    /// The tree reads through a store readers share, which is never written: a reader's tree takes no write, and is
    /// moved to no other commit.
    Reading,
    /// A write is open, and one is open at a time.
    WriteOpen,
    /// The handle it names holds nothing: it was never given, or was let go.
    NoSuchHold,
    /// The tree keeps no such summary.
    NoSuchSummary,
    /// The tree it names is not there.
    NoSuchTree,
    /// The mark it names was never set, or has been taken away.
    NoSuchMark,
    /// A tree of the name it would give is there already.
    TreeThere,
    /// A field of the layout it would make a tree with is of a width that field may not be.
    FieldUnsound,
    /// The value is too short to hold a field the tree keeps a summary of.
    ValueLacksField,
    /// The tree would be more than 255 levels.
    TooDeep,
    /// A key put into a tree being built aside is not past the key put before it.
    OutOfOrder,
    /// A tree being built aside is to write this many pages one after another, and what it is filling has fewer left:
    /// it is to be given more ([`Load::give`]) and asked again.
    NoRoom {
        /// How many.
        pages: u64,
    },
    /// The feed consumer's cursor is not where it was read: it was lost with what was derived beside it, or another
    /// of the same consumer moved it.
    CursorMoved,
    /// The commit is not one of the history the write builds on: a recovery lost it, or it is not made yet.
    NotInHistory {
        /// Which.
        seq: Seq,
    },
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

/// The longest value that is lifted as it is: no longer than a cell of any page may have one, so that one that lies in
/// pages of its own is always lifted by its hash.
pub const LIFTED: usize = Limits::of(4096).value;

/// What the content hash is a sum of: the hash of a key's length, the key and the value, as a number. The
/// length is there so that a byte at the end of a key and the same byte at the start of its value are not one
/// row. A value longer than [`LIFTED`] is there by its hash, which whoever has where it lies has without reading it.
#[must_use]
pub fn lift(key: &[u8], value: &[u8]) -> u128 {
    if value.len() > LIFTED {
        return lift_hashed(key, &Blake3::of(value));
    }
    let mut hash = Blake3::new();
    hash.update(&(key.len() as u64).to_le_bytes());
    hash.update(key);
    hash.update(value);
    u128::from_le_bytes(hash.finish_128())
}

/// The same of a long value, whose hash this is. The length says that it is, so that no short value is the same row.
fn lift_hashed(key: &[u8], value: &Hash128) -> u128 {
    let mut hash = Blake3::new();
    hash.update(&(key.len() as u64 | 1 << 63).to_le_bytes());
    hash.update(key);
    hash.update(value);
    u128::from_le_bytes(hash.finish_128())
}

/// A row's value, in memory: its bytes, or, of one too long for a cell that the write has not changed, where it lies. It is
/// read there when it is asked for, and carried from leaf to leaf without being read or written. Of one the write has
/// appended to, what of it stays where it lies and what is new.
#[derive(Clone, Debug)]
enum Value {
    Here(Bytes),
    There(Spill),
    Grown(Rc<Grown>),
}

/// A value the write has appended to: the runs of it that stay where they lie, and its bytes after them, which the
/// commit writes as a run of their own, with a head that lists them all (`format::head`).
#[derive(Clone)]
struct Grown {
    /// Whole pages of the value as it was, in order. The first is never written again.
    kept: Vec<Run>,
    /// Its bytes after them: a copy of its last page if that was not full, and what was appended, and any runs that
    /// were merged into them.
    tail: Bytes,
    /// How many bytes it is.
    len: u64,
    /// Its hash as it stands, to be given what is appended next.
    hashing: Blake3,
    /// What it hashes to.
    hash: Hash128,
}

impl core::fmt::Debug for Grown {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Grown")
            .field("kept", &self.kept)
            .field("tail", &self.tail.len())
            .field("len", &self.len)
            .field("hash", &self.hash)
            .finish_non_exhaustive()
    }
}

impl Grown {
    /// Bytes that were nowhere but in memory, to be appended to.
    fn of(bytes: &[u8]) -> Grown {
        let mut hashing = Blake3::new();
        hashing.update(bytes);
        let hash = hashing.finish_128();
        Grown { kept: Vec::new(), tail: bytes.to_vec(), len: bytes.len() as u64, hashing, hash }
    }

    /// `bytes` after it.
    fn push(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
        self.hashing.update(bytes);
        self.len += bytes.len() as u64;
        self.hash = self.hashing.finish_128();
    }

    /// The runs it lies in once its tail lies at `tail`.
    fn runs(&self, tail: PageNumber, size: usize) -> Vec<Run> {
        let mut runs = self.kept.clone();
        runs.push(Run { page: tail, pages: (self.tail.len() as u64).div_ceil(size as u64) });
        runs
    }
}

/// A row in memory.
type Row = (Bytes, Value);

impl Value {
    /// How many bytes of a cell it takes.
    fn in_cell(&self, limits: Limits) -> usize {
        match self {
            Value::Here(bytes) if bytes.len() <= limits.value => bytes.len(),
            _ => Spill::BYTES,
        }
    }

    /// How many bytes it is.
    fn len(&self) -> u64 {
        match self {
            Value::Here(bytes) => bytes.len() as u64,
            Value::There(spill) => spill.len,
            Value::Grown(grown) => grown.len,
        }
    }

    /// How many bytes of it are in memory.
    fn in_memory(&self) -> usize {
        match self {
            Value::Here(bytes) => bytes.len(),
            Value::There(_) => Spill::BYTES,
            Value::Grown(grown) => Spill::BYTES + grown.tail.len() + grown.kept.len() * 12,
        }
    }

    /// What its row adds to the content hash.
    fn lift(&self, key: &[u8]) -> u128 {
        match self {
            Value::Here(bytes) => lift(key, bytes),
            Value::There(spill) => lift_hashed(key, &spill.hash),
            Value::Grown(grown) => lift_hashed(key, &grown.hash),
        }
    }
}

/// What a parent says of a page under it: the facts every entry has, and the summary of everything under the
/// page, as the bytes the entry has, whatever the tree's layout makes of them.
#[derive(Clone, Copy, Debug)]
struct Under {
    child: Child,
    summary: [u8; catalog::SUMMARY],
}

impl core::ops::Deref for Under {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.child
    }
}

impl Under {
    fn new(child: Child, summary: &[u8]) -> Under {
        let mut kept = [0; catalog::SUMMARY];
        kept[..summary.len().min(catalog::SUMMARY)].copy_from_slice(&summary[..summary.len().min(catalog::SUMMARY)]);
        Under { child, summary: kept }
    }
}

/// The summary of some rows: the sum of the field a tree sums, and the least and the greatest of the field it
/// orders by. Of no rows it is nothing, the least above every number and the greatest below.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Summary {
    sum: u128,
    least: u128,
    greatest: u128,
}

impl Summary {
    const NONE: Summary = Summary { sum: 0, least: u128::MAX, greatest: 0 };

    /// A field of a value that holds it: an unsigned number, its first byte the most significant.
    fn field(field: Field, value: &[u8]) -> u128 {
        let bytes = &value[usize::from(field.at)..usize::from(field.at) + usize::from(field.width)];
        bytes.iter().fold(0, |number, byte| (number << 8) | u128::from(*byte))
    }

    /// The summary of one row of a tree of this layout.
    fn of(layout: Layout, value: &[u8]) -> Summary {
        let ordered = layout.least_and_greatest.map(|field| Summary::field(field, value));
        Summary {
            sum: layout.sum.map_or(0, |field| Summary::field(field, value)),
            least: ordered.unwrap_or(u128::MAX),
            greatest: ordered.unwrap_or(0),
        }
    }

    fn with(self, more: Summary) -> Summary {
        Summary {
            sum: self.sum.wrapping_add(more.sum),
            least: self.least.min(more.least),
            greatest: self.greatest.max(more.greatest),
        }
    }

    /// As an entry has it: sixteen bytes of sum if the tree keeps one, then the least and the greatest.
    fn bytes(self, layout: Layout) -> [u8; catalog::SUMMARY] {
        let mut bytes = [0; catalog::SUMMARY];
        let mut at = 0;
        if layout.sum.is_some() {
            bytes[..16].copy_from_slice(&self.sum.to_le_bytes());
            at = 16;
        }
        if layout.least_and_greatest.is_some() {
            bytes[at..at + 16].copy_from_slice(&self.least.to_le_bytes());
            bytes[at + 16..at + 32].copy_from_slice(&self.greatest.to_le_bytes());
        }
        bytes
    }

    /// As an entry had it.
    fn read(layout: Layout, bytes: &[u8; catalog::SUMMARY]) -> Summary {
        let number = |at: usize| {
            let mut sixteen = [0; 16];
            sixteen.copy_from_slice(&bytes[at..at + 16]);
            u128::from_le_bytes(sixteen)
        };
        let at = if layout.sum.is_some() { 16 } else { 0 };
        let ordered = layout.least_and_greatest.map(|_| (number(at), number(at + 16)));
        Summary {
            sum: if layout.sum.is_some() { number(0) } else { 0 },
            least: ordered.map_or(u128::MAX, |(least, _)| least),
            greatest: ordered.map_or(0, |(_, greatest)| greatest),
        }
    }
}

/// A node of a tree: a page in the file, or what a write has made of one.
#[derive(Clone, Debug)]
enum Node {
    /// A page, and what its parent says of it.
    Page(Under),
    /// Keys in order and what is under each, and what they were read from.
    Leaf(Rc<Vec<Row>>, Read),
    /// Separators in order and the node each leads to, and what they were read from. The first is the branch's
    /// fence.
    Branch(Rc<Vec<(Bytes, Node)>>, Read),
}

/// What a node in memory was read from: its pages, none if it was made in memory and more than one if nodes were
/// joined, and the interval stamp its parent's entry had for it. A node made in memory, or come to cover keys another
/// covered without the pages under it saying so, has none, and its entry's interval is the commit's. So has one others
/// were joined to, which covers keys none of them covered alone; it keeps each one's in `parts`, for each page it is
/// written again as to take the newest of those whose keys it covers.
#[derive(Clone, Debug, Default)]
struct Read {
    pages: Vec<PageNumber>,
    interval: Option<Seq>,
    /// Of a node others were joined to, each in order: where it began, as its parent's separator had it, and its
    /// entry's interval, none if it came to cover keys another covered. The node's own interval is then none.
    parts: Vec<(Bytes, Option<Seq>)>,
}

/// Whether two runs of keys, each from its separator to where the next begins, none for the last, have a key in
/// common: each begins before the other ends.
fn meets((low, high): (&Bytes, Option<&Bytes>), (from, to): (&Bytes, Option<&Bytes>)) -> bool {
    let before = |begins: &Bytes, ends: Option<&Bytes>| ends.is_none_or(|ends| begins < ends);
    before(low, to) && before(from, high)
}

impl Read {
    /// What a node read from this page, as its parent says it, was read from.
    fn of(child: &Child) -> Read {
        Read { pages: vec![child.page], interval: Some(child.interval), parts: Vec::new() }
    }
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

    /// Whether a value of `len` bytes holds every field the tree keeps a summary of.
    fn takes(&self, len: u64) -> bool {
        takes(self.layout, len)
    }
}

/// Whether a value of `len` bytes holds every field a tree of `layout` keeps a summary of.
fn takes(layout: Layout, len: u64) -> bool {
    let holds = |field: Field| u64::from(field.at) + u64::from(field.width) <= len;
    [layout.sum, layout.least_and_greatest].into_iter().flatten().all(holds)
}

/// A write that is open.
#[derive(Clone, Debug)]
struct Write {
    /// The sequence number it is to be committed as, which is every page it writes's stamp.
    seq: Seq,
    /// The trees it has touched, and those it has taken away, which are `None`. The rest are as the commit it
    /// began from has them.
    trees: BTreeMap<Bytes, Option<Tree>>,
    /// What it has done, in order: what its journal record says, for replay to do again.
    done: Vec<Done>,
    /// What the write was when each mark was set, the first set first.
    marks: Vec<Mark>,
    /// Every page it has spilled, in the order they were spilled: its own, reached by nothing published.
    spilled: Vec<u64>,
    /// The pages of the commit before that it read into memory and has spilled since, which it has no longer
    /// in memory to say so: what its commit stops using as if it were still reading them.
    read: Vec<u64>,
    /// Pages of the commit before that its spills stopped using as they wrote, and not by changing them.
    passed: Vec<Extent>,
    /// The extents it took for what its record is to name: trees built aside inside it ([`Db::load_inside`]) and values
    /// too long for a record ([`Db::put`]). Its own, as what it spilled is, and the tree's once a plant or a link it
    /// commits names them.
    taken: Vec<Extent>,
    /// Where in `done` each key put or deleted since the newest mark, and since the last thing done that was neither,
    /// was last put or deleted: what a put or a delete of it again takes the place of (design.md, The record).
    latest: BTreeMap<(Bytes, Bytes), usize>,
    /// Of each page the write spilled, as its leaf was when it was last read back, the values in pages of their own it
    /// held: what a spill frees of them once that leaf is in memory and none there holds them now.
    loaded: BTreeMap<u64, Vec<Spill>>,
}

/// What a write was when a mark was set: its trees, and how much it had done, spilled, read and passed.
#[derive(Clone, Default, Debug)]
struct Mark {
    trees: BTreeMap<Bytes, Option<Tree>>,
    done: usize,
    spilled: usize,
    read: usize,
    passed: usize,
}

/// How many pages' worth of nodes a write has in memory before it spills them: 16 MiB of 4 KiB pages.
pub const BOUND: usize = 4096;

/// One thing a write did, as its journal record says it: what replay does again. A delete of a key that is not
/// there, a range delete that took nothing and a drop of a tree that is not there changed nothing, and are not
/// here.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Done {
    /// A value put under a key.
    Put {
        /// The tree.
        tree: Bytes,
        /// The key.
        key: Bytes,
        /// The value.
        value: Bytes,
    },
    /// A key taken away.
    Delete {
        /// The tree.
        tree: Bytes,
        /// The key.
        key: Bytes,
    },
    /// Every key of a range taken away.
    DeleteRange {
        /// The tree.
        tree: Bytes,
        /// The range.
        range: Range,
    },
    /// A tree made.
    Create {
        /// Its name.
        tree: Bytes,
        /// Its layout.
        layout: Layout,
    },
    /// A tree taken away.
    Drop {
        /// Its name.
        tree: Bytes,
    },
    /// A tree given another name.
    Rename {
        /// The name it had.
        from: Bytes,
        /// The name it has.
        to: Bytes,
    },
    /// Two trees given what each other held.
    Swap {
        /// One.
        one: Bytes,
        /// The other.
        other: Bytes,
    },
    /// A value that lies in pages of its own already, put under a key.
    Link {
        /// The tree.
        tree: Bytes,
        /// The key.
        key: Bytes,
        /// Where it lies.
        value: Spill,
    },
    /// Where an epoch ended, put into the epochs tree: what an epoch commit does.
    Ended {
        /// The epoch.
        epoch: u32,
        /// The place of its last commit in the history.
        place: u32,
    },
    /// Bytes put at the end of a key's value.
    Append {
        /// The tree.
        tree: Bytes,
        /// The key.
        key: Bytes,
        /// What was put at the end.
        bytes: Bytes,
    },
    /// A tree built aside, made under a name.
    Plant {
        /// The name.
        tree: Bytes,
        /// The tree.
        planted: Planted,
    },
    /// The write changes how what it writes is stored and not what it means.
    Maintains,
}

/// The extents a write's operation names, each of which it takes out of what is held out: a value's that it links, and
/// those of a tree it plants. Pages of `size` bytes.
#[must_use]
pub fn named(done: &Done, size: u64) -> Vec<Extent> {
    match done {
        Done::Link { value, .. } => vec![(value.page.get(), value.len.div_ceil(size))],
        Done::Plant { planted, .. } => planted.extents().collect(),
        _ => Vec::new(),
    }
}

/// A tree built aside in extents of its own (`load`): its root as the catalog is to hold it, and the extents its pages
/// lie in, each written and synced already, and every page of each a page of it. What a write makes a tree of with
/// [`Db::plant`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Planted {
    /// The root, as a parent would say it. Its interval stamp is its stamp: the commit that plants it says the rest.
    root: Child,
    height: u8,
    layout: Layout,
    summary: [u8; catalog::SUMMARY],
    /// The extents, as an operation carries them ([`Extents`]).
    extents: Bytes,
}

impl Planted {
    /// The tree as a journal record names it, which is with a root.
    fn of(root: &catalog::Entry<'_>, extents: Extents<'_>) -> Planted {
        let (page, checksum, stamp) = root.root.expect("a tree planted has a root");
        let mut summary = [0; catalog::SUMMARY];
        summary[..root.summary.len()].copy_from_slice(root.summary);
        Planted {
            root: Child { page, checksum, stamp, interval: stamp, count: root.count, hash: root.hash },
            height: root.height,
            layout: root.layout,
            summary,
            extents: extents.as_bytes().to_vec(),
        }
    }

    /// What the catalog is to hold of it, with no commit in it.
    fn entry(&self) -> catalog::Entry<'_> {
        catalog::Entry {
            root: Some((self.root.page, self.root.checksum, self.root.stamp)),
            swapped: Seq::NONE,
            height: self.height,
            count: self.root.count,
            hash: self.root.hash,
            created: Seq::NONE,
            layout: self.layout,
            summary: &self.summary[..self.layout.summary()],
        }
    }

    /// The extents its pages lie in, as an operation carries them.
    fn named(&self) -> Extents<'_> {
        Extents::read(&self.extents).expect("a tree planted lies in extents")
    }

    /// The extents its pages lie in: each one's first page and how many pages it is.
    pub fn extents(&self) -> impl Iterator<Item = Extent> + '_ {
        self.named().iter().map(|(first, pages)| (first.get(), pages))
    }

    /// How many keys it holds.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.root.count
    }
}

/// The name of the kernel's own tree of where each epoch ended. A name that begins with a zero byte is the
/// kernel's, and the door refuses one from a caller.
pub const EPOCHS: &[u8] = b"\x00epochs";

/// The name of the kernel's own tree of each feed consumer's cursor: its name, and the last commit it processed, as
/// a sequence number's bytes. A checkpoint keeps the journal for them (`docs/design.md`, Retention).
pub const CURSORS: &[u8] = b"\x00cursors";

impl Done {
    /// What a journal record's operation did, owned: none for an epoch's end, which is no write's.
    #[must_use]
    pub fn of(op: &Op<'_>) -> Option<Done> {
        let owned = |bytes: &[u8]| bytes.to_vec();
        let bound = |bound: Bound<&[u8]>| bound.map(<[u8]>::to_vec);
        Some(match *op {
            Op::Put { tree, key, value } => Done::Put { tree: owned(tree), key: owned(key), value: owned(value) },
            Op::Delete { tree, key } => Done::Delete { tree: owned(tree), key: owned(key) },
            Op::DeleteRange { tree, start, end } => {
                Done::DeleteRange { tree: owned(tree), range: (bound(start), bound(end)) }
            }
            Op::Create { tree, layout } => Done::Create { tree: owned(tree), layout },
            Op::Drop { tree } => Done::Drop { tree: owned(tree) },
            Op::Rename { from, to } => Done::Rename { from: owned(from), to: owned(to) },
            Op::Swap { one, other } => Done::Swap { one: owned(one), other: owned(other) },
            Op::Ended { epoch, place } => Done::Ended { epoch, place },
            Op::Link { tree, key, value } => Done::Link { tree: owned(tree), key: owned(key), value },
            Op::Append { tree, key, bytes } => Done::Append { tree: owned(tree), key: owned(key), bytes: owned(bytes) },
            Op::Plant { tree, root, extents } => {
                Done::Plant { tree: owned(tree), planted: Planted::of(&root, extents) }
            }
            Op::Maintains => Done::Maintains,
        })
    }

    /// As a journal record carries it.
    #[must_use]
    pub fn op(&self) -> Op<'_> {
        fn bound(bound: &Bound<Bytes>) -> Bound<&[u8]> {
            bound.as_ref().map(Vec::as_slice)
        }
        match self {
            Done::Put { tree, key, value } => Op::Put { tree, key, value },
            Done::Delete { tree, key } => Op::Delete { tree, key },
            Done::DeleteRange { tree, range } => Op::DeleteRange { tree, start: bound(&range.0), end: bound(&range.1) },
            Done::Create { tree, layout } => Op::Create { tree, layout: *layout },
            Done::Drop { tree } => Op::Drop { tree },
            Done::Rename { from, to } => Op::Rename { from, to },
            Done::Swap { one, other } => Op::Swap { one, other },
            Done::Ended { epoch, place } => Op::Ended { epoch: *epoch, place: *place },
            Done::Link { tree, key, value } => Op::Link { tree, key, value: *value },
            Done::Append { tree, key, bytes } => Op::Append { tree, key, bytes },
            Done::Plant { tree, planted } => Op::Plant { tree, root: planted.entry(), extents: planted.named() },
            Done::Maintains => Op::Maintains,
        }
    }
}

/// A commit: the root of its catalog, if it has any tree, how many levels the catalog has, and where what it
/// says of the file's space is. Its number is its place among the commits.
#[derive(Clone, Copy, Debug)]
struct Commit {
    /// Its sequence number.
    seq: Seq,
    catalog: Option<Under>,
    height: u8,
    /// The file's space as of the commit, written whole after its trees: none for the database before anything
    /// was committed, whose space is a file of its header page and nothing else.
    space: Option<Spill>,
}

/// Where a commit begins in the file: the root of its catalog as a parent would say it, and how many levels the
/// catalog has. It is for something that reads the file without the kernel, to know where to begin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Root {
    /// The catalog's root: its page, its checksum, its stamp, how many trees it names and their entries' hash.
    pub child: Child,
    /// How many levels the catalog has: one if its root is a leaf.
    pub height: u8,
}

/// A database: its commits and the write that is open, over a page store.
#[derive(Debug)]
pub struct Db<F: File> {
    store: Access<F>,
    kept: Kept,
    commits: Vec<Commit>,
    /// What each handle holds: the commit's place among the commits.
    held: BTreeMap<u64, usize>,
    /// How many handles have been given.
    handles: u64,
    write: Option<Write>,
    /// Which pages are free, and which wait to be.
    space: Space,
    /// Subtrees a commit stopped using whole, which nothing has read since: the commit, the subtree's root as
    /// its parent said it, and its level. Their pages wait as the queue's do, and are put in it as they are read.
    /// Its order is said in the chain: what stays keeps its place and what comes goes at the end, so it is only
    /// pushed, popped from its end, kept in part or replaced whole, and a follower walks the subtrees as the writer did.
    dropped: Vec<(u64, Child, u8)>,
    /// What the newest commit this process has the space of said of it, and the chain it said it in.
    said: Option<chain::Said>,
    /// Where the commit being made is putting its pages.
    plan: Plan,
    /// How many times a read of what was dropped was put off.
    put_off: u64,
    /// The most rounds of taking pages any commit's chain has taken, of the [`chain::ROUNDS`] it is given.
    rounds: usize,
    /// Whether what a write leaves small is joined as it was before a join that the cut gives back was left alone:
    /// the old rule, kept for a check to measure the new one against (`Db::join_as_before`).
    join_as_before: bool,
    /// How many joins by the old rule wrote the two pages they read, which by the new one none may: counted only in
    /// a build with checks.
    joins_cut_back: u64,
    /// How many nodes joins made of more than two: counted only in a build with checks.
    joins_of_more: u64,
    /// How many pages beside a small node a write has read to weigh a join.
    neighbours_read: u64,
    /// The oldest commit held from outside this process, if any is: the checkpoint before the newest, which a
    /// recovery may have to start from.
    floor: Option<Seq>,
    /// How many pages' worth a write has in memory before it spills it.
    bound: usize,
    /// What reads have touched, if they are being tracked.
    tracking: Option<Ranges>,
    /// Whether a write was abandoned and no commit has been followed since.
    abandoned: bool,
    /// How many bytes have been brought into memory, put or read there, since what a write has was last counted.
    brought: usize,
    /// Whether a sync of what a load inside a write filled failed, and no one has been told ([`Db::sync_failed`]).
    sync_failed: bool,
    /// What the count of a commit's pages from its cuts was held to: [`Wholes`].
    #[cfg(debug_assertions)]
    wholes: Wholes,
    /// Whether a build's pages are written a page at a time: [`Db::write_by_page`].
    #[cfg(debug_assertions)]
    by_page: bool,
    /// How many pages its builds have written, and in how many runs: [`Db::runs_written`].
    #[cfg(debug_assertions)]
    runs_written: (u64, u64),
}

/// What a build with debug assertions held the count of each commit's pages from its cuts to: the count of every
/// page built whole, which reads only what is in memory. It is for a check. The whole count covers the commits whose
/// pages are all in memory; for the rest, the pass that writes, which places exactly the pages counted, is what holds
/// the count.
#[cfg(debug_assertions)]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wholes {
    /// Whether each commit is counted whole too.
    pub on: bool,
    /// The commits whose two counts were compared.
    pub compared: u64,
    /// The commits whose whole count needed what only the file had, and so was not made.
    pub skipped: u64,
}

/// Where a commit's pages go. They are counted first, since the smallest free extent that holds them all is
/// found by their count, and then written.
#[derive(Default, Debug)]
struct Plan {
    /// Whether pages are being counted and nothing written.
    counting: bool,
    /// How many pages it has that go one at a time: its leaves and branches, and what spills into one page.
    count: u64,
    /// How many pages each run of more than one has: a key or a value that spills into several.
    values: Vec<u64>,
    /// What is left of the runs the commit was given for its pages that go one at a time, in the order they
    /// are filled.
    runs: Vec<Extent>,
    /// The runs kept for what spills into several pages, each as long as one of them, where the commit was
    /// not given one run for everything.
    kept: Vec<Extent>,
    /// Every run the commit took, from free space or the end of the file: if it fails, they are free.
    taken: Vec<Extent>,
    /// Pages the commit wrote and then had no use for.
    unused: Vec<Extent>,
    /// Pages of the commit before that it stopped using as it wrote, and not by changing them.
    passed: Vec<Extent>,
    /// Whether what is written is a tree built aside, into `runs` and nowhere else.
    staging: bool,
    /// How many pages have been placed, writing.
    placed: u64,
    /// Whether, counting, every page is built as it would be written: how pages were counted before they were counted
    /// from their cuts, kept as what that count is held to, in a build that checks itself.
    whole: bool,
    /// The pages laid out, by where each was placed, to be written once the build is done: a run of them one after
    /// another in one call ([`Db::put_out`]).
    pages: BTreeMap<u64, Vec<u8>>,
    /// How many leaves and branches it placed: each pass places the same ones.
    #[cfg(debug_assertions)]
    nodes: u64,
    /// How many of them it laid out: none, counting from the cuts, and each once otherwise.
    #[cfg(debug_assertions)]
    laid_out: u64,
}

/// What a write's trees have of the commit before it.
#[derive(Default, Debug)]
struct Had {
    /// The pages they still have as pages.
    kept: BTreeSet<u64>,
    /// The pages their nodes in memory were read from.
    read: BTreeSet<u64>,
    /// The first page of each value that lies in pages of its own and is carried on, unchanged, or its head.
    carried: BTreeSet<u64>,
    /// The runs of values the write appended to that stay where they lie: from the first page of each, how many of
    /// its pages do. A run's last page may not, when it was the value's last and was not full.
    runs: BTreeMap<u64, u64>,
    /// The pages the write spilled.
    spilled: BTreeSet<u64>,
}

/// What a commit stops using of the commit before it: pages, and subtrees that went whole, each the root as
/// its parent said it and its level.
#[derive(Default, Debug)]
struct Left {
    freed: Vec<Extent>,
    dropped: Vec<(Child, u8)>,
    /// The pages the write spilled that its trees still reach.
    live: BTreeSet<u64>,
}

/// What a write took of its own that no plant or link it does names, in extents some of which are of no pages.
fn unnamed(write: &Write, size: u64) -> Vec<Extent> {
    let mut planted: Vec<Extent> = write.done.iter().flat_map(|done| named(done, size)).collect();
    planted.sort_unstable();
    // What lies between what is named of each, some of it none.
    let mut left = Vec::new();
    for &(first, pages) in &write.taken {
        let (mut at, end) = (first, first + pages);
        for &(named, many) in &planted {
            left.push((at, named.clamp(at, end) - at));
            at = (named + many).clamp(at, end);
        }
        left.push((at, end - at));
    }
    left
}

/// How many bytes the rows of a leaf are.
fn bytes_of(rows: &[Row]) -> usize {
    rows.iter().map(|(key, value)| key.len() + value.in_memory()).sum()
}

/// How many bytes what is in memory under a node is, itself among it: a leaf its rows, however many, since it is not
/// cut into pages until it is written, and a branch a page of `page`. Rounded leaf by leaf it would be more than was
/// brought in.
fn in_memory(node: &Node, page: usize) -> usize {
    match node {
        Node::Page(_) => 0,
        Node::Leaf(rows, _) => bytes_of(rows),
        Node::Branch(entries, _) => page + entries.iter().map(|(_, child)| in_memory(child, page)).sum::<usize>(),
    }
}

/// What the values of the leaves in memory under `node` hold of pages of their own, as far as a leaf says it: the first
/// page of each that lies in them, or its head, and every page of the runs one appended to keeps.
fn values_held(node: &Node, held: &mut BTreeSet<u64>) {
    match node {
        Node::Page(_) => {}
        Node::Leaf(rows, _) => {
            for (_, value) in rows.iter() {
                match value {
                    Value::Here(_) => {}
                    Value::There(rest) => drop(held.insert(rest.page.get())),
                    Value::Grown(grown) => {
                        held.extend(grown.kept.iter().flat_map(|run| run.page.get()..run.page.get() + run.pages));
                    }
                }
            }
        }
        Node::Branch(entries, _) => entries.iter().for_each(|(_, child)| values_held(child, held)),
    }
}

/// How many bytes a key takes in a page after a prefix of `prefix` bytes, and a value.
fn sizes(key: &[u8], value: Option<&Value>, prefix: usize, limits: Limits) -> usize {
    let key = key.len() - prefix;
    let key = key.min(limits.key) + if key > limits.key { Spill::BYTES } else { 0 };
    key + value.map_or(0, |value| value.in_cell(limits))
}

/// Whether a node in memory holds no row: a leaf with none, or a branch of such nodes. A page holds some.
fn holds_nothing(node: &Node) -> bool {
    match node {
        Node::Page(_) => false,
        Node::Leaf(rows, _) => rows.is_empty(),
        Node::Branch(entries, _) => entries.iter().all(|(_, child)| holds_nothing(child)),
    }
}

/// The entries of a branch in memory that are written: an entry whose node holds nothing is not.
fn written(entries: &[(Bytes, Node)]) -> impl DoubleEndedIterator<Item = &(Bytes, Node)> {
    entries.iter().filter(|(_, child)| !holds_nothing(child))
}

/// The separators a branch in memory is written with: those of its written entries, the first under `fence`, the
/// separator its parent has for it.
fn fenced<'a>(entries: &'a [(Bytes, Node)], fence: &'a Bytes) -> Vec<&'a [u8]> {
    written(entries).enumerate().map(|(at, (key, _))| if at == 0 { fence.as_slice() } else { key.as_slice() }).collect()
}

/// How many bytes of a page a node in memory would take if it were one page, by what it holds itself.
fn weight(node: &Node, size: usize, wide: usize) -> usize {
    let limits = Limits::of(size);
    let shared = |first: &Bytes, last: &Bytes| common(first, last).min(limits.prefix);
    match node {
        Node::Page(_) => 0,
        Node::Leaf(rows, _) => {
            let (Some(first), Some(last)) = (rows.first(), rows.last()) else { return 0 };
            let prefix = shared(&first.0, &last.0);
            let cell = |(key, value): &Row| 7 + sizes(key, Some(value), prefix, limits);
            18 + prefix + rows.iter().map(cell).sum::<usize>()
        }
        Node::Branch(entries, _) => {
            // A branch of entries none of which is written is nothing: it is not small, and nothing beside it
            // is read to be joined to it.
            let (Some(first), Some(last)) = (written(entries).next(), written(entries).next_back()) else { return 0 };
            let prefix = shared(&first.0, &last.0);
            let entry = |(key, _): &(Bytes, Node)| 5 + Child::BYTES + wide + sizes(key, None, prefix, limits);
            20 + prefix + written(entries).map(entry).sum::<usize>()
        }
    }
}

/// A sequence number as the key of what waits for the commit it is: one number, ordered as the numbers are.
fn key(seq: Seq) -> u64 {
    u64::from_le_bytes(seq.to_bytes())
}

/// What is answered when the file can hold no more pages.
const FULL: Error = Error::Store(store::Error::System(crate::system::Fault::Full));

/// How many pages of dropped subtrees a commit reads, to put them and what is under them in the queue.
const WALKS: usize = 64;

/// How many pages a database keeps in memory.
const KEEPS: usize = 256;

/// The first commit's epoch. Sessions and their epochs arrive with the journal.
const EPOCH: u32 = 1;

/// Where a run of things is cut into pages: for each page, the first thing in it, the one after its last, and
/// the prefix they share.
type Cuts = Vec<(usize, usize, usize)>;

/// Where `n` things are cut into pages, as many in each as fit under the prefix they then share, in one pass.
///
/// `key` is a thing's key, `size` how many bytes it takes under a prefix, and `header` what a page takes besides its
/// prefix and its things. The prefix of a run is that of its first key and its last, so it only shortens as the run
/// grows; when it shortens by `d`, a thing whose key lies wholly in the page grows by `d`, and one whose key now goes
/// on in pages of its own grows by what it then takes, once. So the sum is kept as the run grows, and each thing is
/// looked at again at most once. It is the search that sums every run anew ([`cuts_searched`]), held equal to it in
/// a build that checks itself.
fn cuts<'k>(
    n: usize,
    key: impl Fn(usize) -> &'k [u8],
    size: impl Fn(usize, usize) -> usize,
    header: usize,
    page: usize,
    limits: Limits,
) -> Cuts {
    let mut cuts = Vec::new();
    let mut from = 0;
    // Each page takes one thing at least, so there are no more pages than things.
    for _ in 0..n {
        if from == n {
            break;
        }
        let first = key(from);
        let mut prefix = first.len().min(limits.prefix);
        let mut sum = size(from, prefix);
        // The things whose keys lie wholly in the page, the longest on top: the first to go on elsewhere.
        let mut whole = BinaryHeap::new();
        if first.len() - prefix <= limits.key {
            whole.push((first.len(), from));
        }
        let mut to = from + 1;
        for next_at in from + 1..n {
            let next = key(next_at);
            let shared = common(first, next).min(limits.prefix);
            let mut grown = sum;
            if shared < prefix {
                // Each thing goes on in pages of its own at most once: it leaves the heap when it does.
                for _ in 0..whole.len() {
                    match whole.peek() {
                        Some(&(len, at)) if len - shared > limits.key => {
                            whole.pop();
                            grown += size(at, shared) - size(at, prefix);
                        }
                        _ => break,
                    }
                }
                grown += whole.len() * (prefix - shared);
            }
            grown += size(next_at, shared);
            if header + shared + grown > page {
                break;
            }
            if next.len() - shared <= limits.key {
                whole.push((next.len(), next_at));
            }
            (sum, prefix, to) = (grown, shared, next_at + 1);
        }
        cuts.push((from, to, prefix));
        from = to;
    }
    cuts
}

/// Where things are cut into pages by summing every run anew as it grows, which is what [`cuts`] is held to. `fit`
/// is the prefix a run shares if it fits in a page.
#[cfg(debug_assertions)]
fn cuts_searched(n: usize, first: impl Fn(usize) -> usize, fit: impl Fn(usize, usize) -> Option<usize>) -> Cuts {
    let mut cuts = Vec::new();
    let mut from = 0;
    for _ in 0..n {
        if from == n {
            break;
        }
        let (mut to, mut prefix) = (from + 1, first(from));
        for next in from + 1..n {
            let Some(shared) = fit(from, next + 1) else { break };
            (to, prefix) = (next + 1, shared);
        }
        cuts.push((from, to, prefix));
        from = to;
    }
    cuts
}

/// Where `count` rows, each of which `row` gives, are cut into leaves: as many as fit in each, under the prefix they
/// then share ([`cuts`]), and the last two as full as each other unless they end the tree. What `write_leaves` writes,
/// and what a join is weighed by, over the rows of two leaves where they lie: nothing of a row is copied.
fn leaf_cuts<'r>(count: usize, row: impl Fn(usize) -> &'r Row, size: usize, last: bool) -> Cuts {
    let limits = Limits::of(size);
    let cell = |at: usize, prefix: usize| 7 + sizes(&row(at).0, Some(&row(at).1), prefix, limits);
    // The prefix rows share if they fit in a leaf together, which is that of the first and the last.
    let shared = |from: usize, to: usize| common(&row(from).0, &row(to - 1).0).min(limits.prefix);
    let fit = |from: usize, to: usize| {
        let prefix = shared(from, to);
        (18 + prefix + (from..to).map(|at| cell(at, prefix)).sum::<usize>() <= size).then_some(prefix)
    };
    let mut cuts = cuts(count, |at| &row(at).0, cell, 18, size, limits);
    #[cfg(debug_assertions)]
    assert_eq!(
        cuts,
        cuts_searched(count, |at| row(at).0.len().min(limits.prefix), fit),
        "a leaf's rows are cut where the search cuts them"
    );
    if !last {
        evened(&mut cuts, cell, shared, fit);
    }
    cuts
}

/// Where `count` entries, of the separators `key` gives and summaries `wide` bytes wide, are cut into branches, as
/// [`leaf_cuts`] cuts rows. What `write_branches` writes, and what a join is weighed by.
fn branch_cuts<'k>(count: usize, key: impl Fn(usize) -> &'k [u8], wide: usize, size: usize, last: bool) -> Cuts {
    let limits = Limits::of(size);
    let entry = |at: usize, prefix: usize| 5 + Child::BYTES + wide + sizes(key(at), None, prefix, limits);
    // The first separator is a fence, which may be shorter than what the rest share and is never longer.
    let shared = |from: usize, to: usize| common(key(from), key(to - 1)).min(limits.prefix);
    let fit = |from: usize, to: usize| {
        let prefix = shared(from, to);
        (20 + prefix + (from..to).map(|at| entry(at, prefix)).sum::<usize>() <= size).then_some(prefix)
    };
    let mut cuts = cuts(count, &key, entry, 20, size, limits);
    #[cfg(debug_assertions)]
    assert_eq!(
        cuts,
        cuts_searched(count, |at| key(at).len().min(limits.prefix), fit),
        "a branch's entries are cut where the search cuts them"
    );
    if !last {
        evened(&mut cuts, entry, shared, fit);
    }
    cuts
}

/// Cut the things of the last two pages again so that the two are as full as each other, if they then fit.
/// `size` is how many bytes one thing takes under a prefix, `shared` is the prefix a run of them shares, and
/// `fit` is that prefix if the run fits in a page.
fn evened(
    cuts: &mut Cuts,
    size: impl Fn(usize, usize) -> usize,
    shared: impl Fn(usize, usize) -> usize,
    fit: impl Fn(usize, usize) -> Option<usize>,
) {
    let [.., (from, _, _), (_, to, _)] = cuts[..] else { return };
    let prefix = shared(from, to);
    let all: usize = (from..to).map(|at| size(at, prefix)).sum();
    let mut before = 0;
    let half = (from..to).find(|&at| {
        before += size(at, prefix);
        before * 2 >= all
    });
    let Some(cut) = half.map(|at| at + 1).filter(|&cut| cut < to) else { return };
    if let (Some(one), Some(other)) = (fit(from, cut), fit(cut, to)) {
        let pages = cuts.len();
        cuts[pages - 2] = (from, cut, one);
        cuts[pages - 1] = (cut, to, other);
    }
}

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

/// The store, to be changed through: only a tree's own is. One readers share is read and never written, so whatever
/// would write it, or move the tree to another commit, is refused.
fn own<F: File>(store: &mut Access<F>) -> Result<&mut Store<F>, Error> {
    match store {
        Access::Own(store) => Ok(store),
        Access::Shared(_) => Err(Error::Reading),
    }
}

/// What a count from the cuts placed, held to having laid out none of it: how many leaves and branches it placed,
/// which every pass after it places too.
#[cfg(debug_assertions)]
fn laid_out_by_the_cuts(plan: &Plan) -> u64 {
    assert_eq!(plan.laid_out, 0, "counting from the cuts lays out no page");
    plan.nodes
}

/// Hold a pass that wrote to having laid out each leaf and branch once, as many as the count from the cuts placed.
#[cfg(debug_assertions)]
fn laid_out_once(plan: &Plan, nodes: u64) {
    assert_eq!((plan.nodes, plan.laid_out), (nodes, nodes), "each leaf and branch counted is laid out once");
}

impl<F: File> Db<F> {
    /// Make a database in a file that holds none.
    ///
    /// # Errors
    ///
    /// What [`Store::create`] refuses.
    pub fn create(file: F, page_size: u32, database: Database) -> Result<Db<F>, Error> {
        Ok(Db::over(Access::Own(Store::create(file, page_size, database)?)))
    }

    /// The database a file another process made holds, with nothing yet known of what is committed in it: the
    /// commits it has are [followed](Db::follow) as the lock file says them.
    ///
    /// # Errors
    ///
    /// What [`Store::open`] refuses.
    pub fn open(file: F) -> Result<Db<F>, Error> {
        Ok(Db::over(Access::Own(Store::open(file)?)))
    }

    /// A tree to read through a store its hold's readers share ([`Store::reading`]), with nothing yet known of
    /// what is committed: a read follows a commit's root ([`Db::follow_root`]) and reads it. It is never written:
    /// a write begun on it panics at its first change of the store.
    #[must_use]
    pub fn shared(store: Rc<Store<F>>) -> Db<F> {
        Db::over(Access::Shared(store))
    }

    fn over(store: Access<F>) -> Db<F> {
        let none = Commit { seq: Seq::NONE, catalog: None, height: 0, space: None };
        Db {
            store,
            kept: Kept::new(KEEPS),
            commits: vec![none],
            held: BTreeMap::new(),
            handles: 0,
            write: None,
            space: Space::new(),
            dropped: Vec::new(),
            said: None,
            plan: Plan::default(),
            put_off: 0,
            rounds: 0,
            join_as_before: false,
            joins_cut_back: 0,
            joins_of_more: 0,
            neighbours_read: 0,
            floor: None,
            bound: BOUND,
            tracking: None,
            abandoned: false,
            brought: 0,
            sync_failed: false,
            #[cfg(debug_assertions)]
            wholes: Wholes { on: true, compared: 0, skipped: 0 },
            #[cfg(debug_assertions)]
            by_page: false,
            #[cfg(debug_assertions)]
            runs_written: (0, 0),
        }
    }

    /// The page store, for a check to look at.
    #[must_use]
    pub fn store(&self) -> &Store<F> {
        &self.store
    }

    /// What each commit's count from its cuts was held to, so far.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    #[must_use]
    pub fn wholes(&self) -> Wholes {
        self.wholes
    }

    /// Whether each commit is counted whole too, for a check that the build that checks itself asks the system
    /// for what the build that does not asks, and no more.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn count_whole(&mut self, on: bool) {
        self.wholes.on = on;
    }

    /// Whether a build's pages are written a page at a time, as they were before a run of them was one call: for a
    /// check that the file comes to the same bytes either way.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn write_by_page(&mut self, by_page: bool) {
        self.by_page = by_page;
    }

    /// How many pages its builds have written since it was made or opened, and in how many runs of them one after
    /// another in the file, each build's runs counted apart: what it has asked the system to write, in a call for
    /// each run.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    #[must_use]
    pub fn runs_written(&self) -> (u64, u64) {
        self.runs_written
    }

    /// Keep no more than `keeps` pages in memory from now on, for a check that wants what is kept to run short. What
    /// is kept now is forgotten.
    #[doc(hidden)]
    pub fn keep_pages(&mut self, keeps: usize) {
        self.kept = Kept::new(keeps);
    }

    /// The page store, for a check to say what the system refuses next.
    ///
    /// # Panics
    ///
    /// For a reader's tree, whose store readers share and is never written.
    pub fn store_mut(&mut self) -> &mut Store<F> {
        own(&mut self.store).expect("a check changes the store of a tree of its own")
    }

    /// Forget every page kept in memory and believe none, so that the next thing asked reads its pages from the
    /// file and holds each to its checksum, as a database just opened would. What a write has changed is the
    /// write's and is not forgotten. It is for a check: when a database can be opened again, this goes.
    pub fn forget(&mut self) {
        self.kept = Kept::new(KEEPS);
        self.store.forget();
    }

    /// Where the commit a read at `at` is of begins, or nothing if the commit has no tree. The open write has no
    /// root until it is committed: asked of it, this is the commit it began from.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn root(&self, at: At) -> Result<Option<Root>, Error> {
        let commit = self.commit_at(at)?;
        Ok(commit.catalog.map(|under| Root { child: under.child, height: commit.height }))
    }

    /// Which pages are free and which wait to be, for a check to hold to what the file has.
    #[must_use]
    pub fn space(&self) -> &Space {
        &self.space
    }

    /// The subtrees a commit stopped using whole whose pages are not yet in the queue: the commit, the root of
    /// the subtree as its parent said it, and how many levels it has. Every page under one waits as the queue's
    /// pages do.
    pub fn dropped(&self) -> impl Iterator<Item = (u64, Child, u8)> + '_ {
        self.dropped.iter().copied()
    }

    /// How many times a commit, once made, could not read a page of what was dropped and left it for the next:
    /// the one refusal a commit does not answer. Each time, the subtree is still among [`Db::dropped`].
    #[must_use]
    pub fn put_off(&self) -> u64 {
        self.put_off
    }

    /// The most rounds of taking pages a commit's chain has taken to find as many as its change needs, of the 64 it is
    /// given: a check holds the margin by it.
    #[must_use]
    pub fn rounds(&self) -> usize {
        self.rounds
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
    /// [`Error::WriteOpen`] if one is open, and [`Error::Reading`] for a reader's tree.
    ///
    /// # Panics
    ///
    /// If a write was abandoned and no commit has been followed since ([`Db::is_abandoned`]).
    pub fn begin(&mut self) -> Result<(), Error> {
        self.begin_as(Seq::new(EPOCH, self.commits.len() as u32))
    }

    /// Begin a write that is to be committed as `seq`: the number the lock file says is next, where commits
    /// come from more than one process.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if one is open, and [`Error::Reading`] for a reader's tree.
    ///
    /// # Panics
    ///
    /// If a write was abandoned and no commit has been followed since ([`Db::is_abandoned`]).
    pub fn begin_as(&mut self, seq: Seq) -> Result<(), Error> {
        own(&mut self.store)?;
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        // What an abandoned write left of the space may have given out pages the newest commit reaches.
        assert!(!self.abandoned, "a commit is followed after a write is abandoned and before one is begun");
        self.write = Some(Write {
            seq,
            trees: BTreeMap::new(),
            done: Vec::new(),
            marks: Vec::new(),
            spilled: Vec::new(),
            read: Vec::new(),
            passed: Vec::new(),
            taken: Vec::new(),
            latest: BTreeMap::new(),
            loaded: BTreeMap::new(),
        });
        Ok(())
    }

    /// The sequence number of a commit: what the write that is open is to be committed as, asked of it.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn seq(&self, at: At) -> Result<Seq, Error> {
        match (at, &self.write) {
            (At::Writing, Some(write)) => Ok(write.seq),
            _ => Ok(self.commit_at(at)?.seq),
        }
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
        self.held.remove(&handle).ok_or(Error::NoSuchHold)?;
        self.reclaim();
        Ok(())
    }

    /// Give out nothing of these extents, which are leased. What is past the end given out is brought before it, and free:
    /// whatever of it is not leased is given out as any free extent is, and what is leased is free once its lease ends.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if a write is open, and what growing the file refuses.
    pub fn hold_out(&mut self, leased: &[Extent]) -> Result<(), Error> {
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        let (end, to) = (self.store.end(), leased.iter().map(|(first, pages)| first + pages).max().unwrap_or(0));
        if to > end {
            own(&mut self.store)?.given_out(to)?;
            self.space.give((end, to - end));
        }
        self.space.hold_out(leased);
        Ok(())
    }

    /// Where an extent of `pages` pages may be leased: in the smallest free one that holds it, or past the end.
    #[must_use]
    pub fn leasable(&self, pages: u64) -> u64 {
        self.space.smallest(pages).unwrap_or(self.store.end())
    }

    /// Make free what no commit that is held can read.
    fn reclaim(&mut self) {
        self.reclaim_before(self.commits[self.commits.len() - 1].seq);
    }

    /// Make free what no commit that is held can read, `newest` being the newest commit that is published: not
    /// one being made, whose pages are not yet what anyone reads, and whose writer may die before they are.
    fn reclaim_before(&mut self, newest: Seq) {
        // Nothing is held that is newer than the newest commit, so the oldest held is the oldest there is.
        let held = self.held.values().map(|at| self.commits[*at].seq).min();
        let oldest = [held, self.floor, Some(newest)].into_iter().flatten().min().unwrap_or(newest);
        self.space.release(key(oldest));
    }

    /// How many pages wait to be given out again that no reader holds, `oldest` being the oldest commit a reader
    /// holds: what checkpoints alone are waited for.
    #[must_use]
    pub fn waiting(&self, oldest: Option<Seq>) -> u64 {
        let waiting = self.space.waiting(oldest.map(key));
        #[cfg(debug_assertions)]
        assert_eq!(
            waiting,
            self.space
                .queued()
                .filter(|(commit, _)| oldest.is_none_or(|oldest| *commit <= key(oldest)))
                .map(|(_, (_, pages))| pages)
                .sum(),
            "what is kept of what waits is what counting finds"
        );
        waiting
    }

    /// Hold back, from outside this process, every commit from `floor` on: what it reads is not freed. The
    /// checkpoint before the newest, which a recovery may start from, is held so. None holds nothing back.
    pub fn hold_back(&mut self, floor: Option<Seq>) {
        self.floor = floor;
    }

    /// Give up the write that is open, and everything it did.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`] if none is open.
    pub fn abort(&mut self) -> Result<(), Error> {
        let write = self.write.take().ok_or(Error::NoWrite)?;
        // What it spilled and took for its record to name is its own, and nothing else knows of it.
        write.spilled.iter().for_each(|page| self.space.give((*page, 1)));
        write.taken.iter().for_each(|extent| self.space.give(*extent));
        Ok(())
    }

    /// Let go of the write that is open, if one is, wherever in it whoever made it stopped: a panic, the caller's
    /// or the kernel's own, may have left the space half changed, so nothing of it is put back. The next commit
    /// followed is followed whatever its number, and the space is loaded from what it says
    /// ([`Db::is_abandoned`]).
    pub fn abandon(&mut self) {
        // A commit stopped between its mark and its keep leaves the mark. It is let go and nothing is put back by it:
        // the space is loaded again, whole, from what the commit followed next says, before anything is begun.
        self.space.keep();
        self.write = None;
        self.abandoned = true;
    }

    /// Whether a write was abandoned and no commit has been followed since: nothing is built on the space as it is.
    #[must_use]
    pub fn is_abandoned(&self) -> bool {
        self.abandoned
    }

    /// Have a write spill what it has in memory once it has more than `bound` pages' worth there.
    pub fn set_bound(&mut self, bound: usize) {
        self.bound = bound;
    }

    /// Join what a write leaves small as it was joined before a join the write would cut back where it was came to
    /// be left alone: read, joined and written again. The old rule, kept for a check to measure what the new one
    /// writes and how large it leaves a tree against it.
    #[doc(hidden)]
    pub fn join_as_before(&mut self) {
        self.join_as_before = true;
    }

    /// How many joins by the old rule wrote back the two pages they read, in a build with checks: what the new rule
    /// asserts never happens, counted where it does.
    #[doc(hidden)]
    pub fn joins_cut_back(&self) -> u64 {
        self.joins_cut_back
    }

    /// How many pages beside a small node writes have read to weigh a join: what is left of a join the write would
    /// cut back, which is left alone and still read.
    #[doc(hidden)]
    pub fn neighbours_read(&self) -> u64 {
        self.neighbours_read
    }

    /// How many nodes joins made of more than two, in a build with checks.
    #[doc(hidden)]
    pub fn joins_of_more(&self) -> u64 {
        self.joins_of_more
    }

    /// The pages the write that is open has spilled, which are its own: none outside one. For a check to account
    /// for them.
    #[must_use]
    pub fn spilled_pages(&self) -> &[u64] {
        self.write.as_ref().map_or(&[], |write| &write.spilled)
    }

    /// The extents the write that is open took for what its record is to name, trees built aside inside it
    /// ([`Db::load_inside`]) and values too long for a record ([`Db::put`]): its own, as what it spilled is. None
    /// outside one.
    #[must_use]
    pub fn taken(&self) -> &[Extent] {
        self.write.as_ref().map_or(&[], |write| &write.taken)
    }

    /// Take `pages` pages one after another for the write that is open, as its own, for its record to name: from the
    /// lowest free extent that holds them, or the end of the file.
    fn take_own(&mut self, pages: u64) -> Result<u64, Error> {
        if self.write.is_none() {
            return Err(Error::NoWrite);
        }
        let first = match self.space.take_lowest(pages) {
            Some(first) => first,
            None => own(&mut self.store)?.take(pages)?.get(),
        };
        self.write.as_mut().expect("it is open").taken.push((first, pages));
        Ok(first)
    }

    /// Write a value too long for a record into pages of the write's own, sync them and read them back: what it is
    /// linked as, so that its record names where it lies and holds none of it.
    fn staged(&mut self, value: &[u8]) -> Result<Spill, Error> {
        let (size, len) = (self.store.page_size() as u64, value.len() as u64);
        let page = PageNumber::new(self.take_own(len.div_ceil(size))?).ok_or(FULL)?;
        own(&mut self.store)?.write_spilled(page, value)?;
        if let Err(refused) = own(&mut self.store)?.sync() {
            self.sync_failed = true;
            return Err(refused.into());
        }
        let spill = Spill { len, page, hash: Blake3::of(value), head: false };
        // Its last page was written whole, zeros past it, so the hash of what is read back holds all of it.
        self.spilled(&spill)?;
        Ok(spill)
    }

    /// Whether a sync of what a load inside a write filled failed since this was last asked: the session's to end, as
    /// any failed sync of the data file ends it, since the system may have marked pages clean that it did not write.
    pub fn sync_failed(&mut self) -> bool {
        core::mem::take(&mut self.sync_failed)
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
        // A length is what a page says, and memory is not taken on a page's word: the bytes are in the file or
        // they are not.
        let (runs, _) = self.lying(spill)?;
        let mut bytes = vec![0; len];
        self.read_runs(&runs, &mut bytes)?;
        if Blake3::of(&bytes) == spill.hash { Ok(bytes) } else { Err(Error::NotTheTree(Malformed::Reserved)) }
    }

    /// Fill `into` from `runs`, one after another: as many bytes as it is long.
    fn read_runs(&mut self, runs: &[Run], into: &mut [u8]) -> Result<(), Error> {
        let size = self.store.page_size() as u64;
        let mut at = 0;
        for run in runs {
            let take = usize::try_from(run.pages * size).unwrap_or(usize::MAX).min(into.len() - at);
            self.store.read_spilled(run.page, 0, &mut into[at..at + take])?;
            at += take;
        }
        Ok(())
    }

    /// Where a value that lies in pages of its own lies, in runs the file holds: one, or as its head says. Of one with a
    /// head, also its hash as it was before its last chunk, to be given that chunk again.
    fn lying(&mut self, spill: &Spill) -> Result<(Vec<Run>, Option<Blake3>), Error> {
        let size = self.store.page_size() as u64;
        if !spill.head {
            self.store.holds(spill.page, spill.len)?;
            return Ok((vec![Run { page: spill.page, pages: spill.len.div_ceil(size) }], None));
        }
        let page = self.head_of(spill)?;
        let head = Head::read(&page)?;
        let runs: Vec<Run> = head.runs().collect();
        for run in &runs {
            self.store.holds(run.page, run.pages * size)?;
        }
        Ok((runs, Some(head.resumed())))
    }

    /// A value's head, read from the file and held to the value: whole, a head, and of the length and the hash its
    /// cell says. It is read where it lies each time, as the value is: a page kept of its number may be another's.
    fn head_of(&mut self, spill: &Spill) -> Result<Vec<u8>, Error> {
        let size = self.store.page_size();
        self.store.holds(spill.page, size as u64)?;
        let mut page = vec![0; size];
        self.store.read_spilled(spill.page, 0, &mut page)?;
        let head = Head::read(&page)?;
        if (head.len(), head.hash()) != (spill.len, spill.hash) {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        Ok(page)
    }

    /// The pages a value that lies in pages of its own takes: its head, if it has one, and its runs.
    fn extents(&mut self, spill: &Spill) -> Result<Vec<Extent>, Error> {
        let (runs, _) = self.lying(spill)?;
        let head = spill.head.then_some((spill.page.get(), 1));
        Ok(head.into_iter().chain(runs.iter().map(|run| (run.page.get(), run.pages))).collect())
    }

    /// The bytes of a value the write appended to, held to its hash.
    fn grown_bytes(&mut self, grown: &Grown) -> Result<Bytes, Error> {
        let size = self.store.page_size();
        let kept: usize = grown.kept.iter().map(|run| run.pages as usize * size).sum();
        let mut bytes = vec![0; kept];
        self.read_runs(&grown.kept, &mut bytes)?;
        bytes.extend_from_slice(&grown.tail);
        if Blake3::of(&bytes) == grown.hash { Ok(bytes) } else { Err(Error::NotTheTree(Malformed::Reserved)) }
    }

    fn whole(&mut self, prefix: &[u8], part: &Part<'_>) -> Result<Bytes, Error> {
        let mut bytes = [prefix, part.here].concat();
        if let Some(rest) = &part.rest {
            bytes.extend(self.spilled(rest)?);
        }
        Ok(bytes)
    }

    /// A row's value, read where it lies if that is not in memory.
    fn value(&mut self, value: &Value) -> Result<Bytes, Error> {
        match value {
            Value::Here(bytes) => Ok(bytes.clone()),
            Value::There(spill) => self.spilled(spill),
            Value::Grown(grown) => self.grown_bytes(grown),
        }
    }

    /// The summary of a row's value, which is read for it only if the tree keeps one.
    fn summary_of(&mut self, layout: Layout, value: &Value) -> Result<Summary, Error> {
        match value {
            Value::Here(bytes) => Ok(Summary::of(layout, bytes)),
            _ if layout.summary() == 0 => Ok(Summary::NONE),
            value => Ok(Summary::of(layout, &self.value(value)?)),
        }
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
                    let value = match cell.value.rest {
                        // Asked of the file and not read: a length is what a page says.
                        Some(rest) => {
                            let size = self.store.page_size() as u64;
                            self.store.holds(rest.page, if rest.head { size } else { rest.len })?;
                            Value::There(rest)
                        }
                        None => Value::Here(cell.value.here.to_vec()),
                    };
                    let key = self.whole(leaf.prefix(), &cell.key)?;
                    // Keys out of order are a page no writer writes, and no search of it is to be answered.
                    if rows.last().is_some_and(|(before, _): &Row| *before >= key) {
                        return Err(Error::NotTheTree(Malformed::Reserved));
                    }
                    rows.push((key, value));
                }
                self.brought += bytes_of(&rows).max(bytes.len());
                if let Some(write) = self.write.as_mut().filter(|write| write.seq == child.stamp) {
                    let there = rows.iter().filter_map(|(_, value)| match value {
                        Value::There(rest) => Some(*rest),
                        _ => None,
                    });
                    write.loaded.insert(child.page.get(), there.collect());
                }
                Ok(Node::Leaf(Rc::new(rows), Read::of(child)))
            }
            (Kind::Branch, 2..) => {
                let branch = Branch::open(&bytes)?;
                let mut entries: Vec<(Bytes, Node)> = Vec::with_capacity(branch.len());
                for entry in branch.entries() {
                    let entry = entry?;
                    let under = Under::new(entry.child, entry.summary);
                    let separator = self.whole(branch.prefix(), &entry.key)?;
                    // The first is the fence, which a search does not look at; the rest are in order.
                    if entries.len() > 1 && entries[entries.len() - 1].0 >= separator {
                        return Err(Error::NotTheTree(Malformed::Reserved));
                    }
                    entries.push((separator, Node::Page(under)));
                }
                self.brought += bytes.len();
                Ok(Node::Branch(Rc::new(entries), Read::of(child)))
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => Err(Error::NotTheTree(Malformed::NotA(Kind::Branch))),
            (Kind::Branch | Kind::Head | Kind::Space, _) => Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
    }

    /// Which entry of a branch a key is under: the last whose separator is not past it, and the first if none.
    fn under(entries: &[(Bytes, Node)], key: &[u8]) -> usize {
        entries.iter().skip(1).take_while(|(separator, _)| separator.as_slice() <= key).count()
    }

    fn get_in(&mut self, node: &Node, level: u8, key: &[u8]) -> Result<Option<Bytes>, Error> {
        match node {
            Node::Page(child) => self.get_on_page(child, level, key),
            Node::Leaf(rows, _) => {
                let found = rows.binary_search_by(|(held, _)| held.as_slice().cmp(key)).ok();
                found.map(|at| self.value(&rows[at].1)).transpose()
            }
            Node::Branch(entries, _) if entries.is_empty() => Ok(None),
            Node::Branch(entries, _) => self.get_in(&entries[Self::under(entries, key)].1, level - 1, key),
        }
    }

    /// What is under `key` in the page `child` and those under it, each searched in its bytes and not turned into rows:
    /// a branch's separators and a leaf's keys compared where they lie, and only the value found copied out. Each page
    /// is first held to what [`Db::load`] holds it to, so that it is refused exactly where turning it into rows is.
    fn get_on_page(&mut self, child: &Child, level: u8, key: &[u8]) -> Result<Option<Bytes>, Error> {
        let (mut child, mut level) = (*child, level);
        loop {
            let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
            match (page::Header::read(&bytes)?.kind, level) {
                (Kind::Leaf, 1) => {
                    let leaf = Leaf::open(&bytes)?;
                    self.believe_leaf(&leaf)?;
                    let (at, found) =
                        self.search(leaf.len(), |db, nth| db.order(leaf.prefix(), &leaf.cell(nth)?.key, key))?;
                    if !found {
                        return Ok(None);
                    }
                    // Where a value that lies elsewhere lies was held with the leaf.
                    let value = leaf.cell(at)?.value;
                    return match value.rest {
                        Some(rest) => self.spilled(&rest).map(Some),
                        None => Ok(Some(value.here.to_vec())),
                    };
                }
                (Kind::Branch, 2..) => {
                    let branch = Branch::open(&bytes)?;
                    self.believe_branch(&branch)?;
                    if branch.is_empty() {
                        return Ok(None);
                    }
                    // The last entry whose separator is not past the key, and the first if none is: the first's
                    // separator is the branch's fence, and not looked at.
                    let (past, _) = self.search(branch.len() - 1, |db, nth| {
                        let order = db.order(branch.prefix(), &branch.entry(nth + 1)?.key, key)?;
                        Ok(if order == Ordering::Equal { Ordering::Less } else { order })
                    })?;
                    child = branch.entry(past)?.child;
                    level -= 1;
                }
                (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => {
                    return Err(Error::NotTheTree(Malformed::NotA(Kind::Branch)));
                }
                (Kind::Branch | Kind::Head | Kind::Space, _) => {
                    return Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf)));
                }
            }
        }
    }

    /// Hold a leaf to what turning it into rows holds it to, and refuse what that refuses, in its order: each cell to
    /// the page, the pages a value lies in elsewhere to the file, and the rest of a key that lies elsewhere read and
    /// held to its hash. Each key is read once, and kept until the one after it is held to come after it.
    fn believe_leaf(&mut self, leaf: &Leaf<'_>) -> Result<(), Error> {
        let size = self.store.page_size() as u64;
        let mut before: Option<Held<'_>> = None;
        for cell in leaf.cells() {
            let cell = cell?;
            if let Some(rest) = cell.value.rest {
                self.store.holds(rest.page, if rest.head { size } else { rest.len })?;
            }
            let key = self.held(&cell.key)?;
            if before.is_some_and(|before| before.bytes() >= key.bytes()) {
                return Err(Error::NotTheTree(Malformed::Reserved));
            }
            before = Some(key);
        }
        Ok(())
    }

    /// Hold a branch to what turning it into entries holds it to, as [`Db::believe_leaf`] a leaf: each entry to the
    /// page, and the rest of a separator that lies elsewhere read and held to its hash.
    fn believe_branch(&mut self, branch: &Branch<'_>) -> Result<(), Error> {
        let mut before: Option<Held<'_>> = None;
        for (nth, entry) in branch.entries().enumerate() {
            let entry = entry?;
            let key = self.held(&entry.key)?;
            if before.is_some_and(|before| before.bytes() >= key.bytes()) {
                return Err(Error::NotTheTree(Malformed::Reserved));
            }
            // The first is the fence, which a search does not look at.
            before = (nth > 0).then_some(key);
        }
        Ok(())
    }

    /// A key of a page as a hold has it, after the page's prefix: what its cell holds, and all of it if it lies in
    /// part elsewhere, read and held to its hash.
    fn held<'a>(&mut self, key: &Part<'a>) -> Result<Held<'a>, Error> {
        let whole = match &key.rest {
            Some(rest) => Some([key.here, &self.spilled(rest)?].concat()),
            None => None,
        };
        Ok(Held { here: key.here, whole })
    }

    /// Where among `len` things in order a key goes, by `order` of the one with `nth` before it against the key: the
    /// number of those before it, and whether one is it.
    fn search(
        &mut self,
        len: usize,
        mut order: impl FnMut(&mut Self, usize) -> Result<Ordering, Error>,
    ) -> Result<(usize, bool), Error> {
        let (mut low, mut high) = (0, len);
        while low < high {
            let middle = low + (high - low) / 2;
            match order(self, middle)? {
                Ordering::Less => low = middle + 1,
                Ordering::Greater => high = middle,
                Ordering::Equal => return Ok((middle, true)),
            }
        }
        Ok((low, false))
    }

    /// How a key as a page has it, after the page's `prefix`, is ordered against `key`: the bytes past what the cell
    /// holds are read only if all before them are the key's.
    fn order(&mut self, prefix: &[u8], part: &Part<'_>, key: &[u8]) -> Result<Ordering, Error> {
        let mut left = key;
        for held in [prefix, part.here] {
            let common = held.len().min(left.len());
            match held[..common].cmp(&left[..common]) {
                Ordering::Equal if left.len() < held.len() => return Ok(Ordering::Greater),
                Ordering::Equal => left = &left[held.len()..],
                order => return Ok(order),
            }
        }
        match &part.rest {
            None if left.is_empty() => Ok(Ordering::Equal),
            None => Ok(Ordering::Less),
            Some(rest) => Ok(self.spilled(rest)?.as_slice().cmp(left)),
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
            Node::Leaf(rows, _) => {
                for nth in 0..rows.len() {
                    let (key, value) = &rows[if backward { rows.len() - 1 - nth } else { nth }];
                    if !(after_start(range, key) && before_end(range, key)) {
                        continue;
                    }
                    let more = match value {
                        Value::Here(bytes) => each(key, bytes),
                        value => each(key, &self.value(value)?),
                    };
                    if !more {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Node::Branch(entries, _) => {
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
    ) -> Result<u64, Error> {
        // A page all of whose keys are in the range is counted by what its parent says of it, and not read. What
        // a page's keys lie between is what was handed down: no key at all for the leftmost, whatever separator
        // it has, so nothing is asked of the leftmost that is not asked of the rest.
        let all = covers(range, low, high);
        match node {
            Node::Page(child) if all => Ok(child.count),
            Node::Page(child) => {
                let node = self.load(child, level)?;
                self.count_in(&node, level, range, low, high)
            }
            Node::Leaf(rows, _) => {
                Ok(rows.iter().filter(|(key, _)| after_start(range, key) && before_end(range, key)).count() as u64)
            }
            Node::Branch(entries, _) => {
                let mut count = 0;
                for (at, (separator, child)) in entries.iter().enumerate() {
                    let below = if at == 0 { low } else { separator.as_slice() };
                    let above = entries.get(at + 1).map(|(separator, _)| separator.as_slice()).or(high);
                    if misses(range, below, above) {
                        continue;
                    }
                    count += self.count_in(child, level - 1, range, below, above)?;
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
            let child = Child { page, checksum, stamp, interval: entry.swapped, count: entry.count, hash: entry.hash };
            Node::Page(Under::new(child, entry.summary))
        });
        Ok(Some(Tree {
            root,
            height: entry.height,
            created: entry.created,
            swapped: entry.swapped,
            layout: entry.layout,
        }))
    }

    /// The tree the open write has under a name, if it has one: its own if it has touched it, and the newest
    /// commit's if not. It is a copy that shares every node with the write's, so it costs a count, and nothing is
    /// taken out of the write to have it.
    fn fetch(&mut self, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?;
        match write.trees.get(tree) {
            Some(touched) => Ok(touched.clone()),
            None => {
                let newest = self.commits[self.commits.len() - 1];
                self.committed(newest, tree)
            }
        }
    }

    /// Read the tree a read at `at` sees: `read` is given the tree, or nothing if it is not there.
    fn reading<T>(
        &mut self,
        at: At,
        tree: &[u8],
        read: impl FnOnce(&mut Self, Option<&Tree>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Whatever keys it asks of, a read's answer is of the tree being there and of its layout: its name in the
        // catalog, which a make, a drop, a rename and a swap change.
        self.record(|ranges| ranges.name(tree));
        let commit = self.commit_at(at)?;
        let seen = if at == At::Writing { self.fetch(tree)? } else { self.committed(commit, tree)? };
        read(self, seen.as_ref())
    }

    /// The commit that made `tree`, if it is there: what an index is known by (`docs/design.md`, The maintainer). It goes
    /// with the tree when the tree is named again or swapped, and a tree made again, after a drop, is another. A tree
    /// the open write made was made by its commit. A read of it records the name, as every read does.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], [`Error::NoSuchHold`], and what reading a page can answer.
    pub fn made(&mut self, at: At, tree: &[u8]) -> Result<Option<Seq>, Error> {
        self.reading(at, tree, |_, tree| Ok(tree.map(|tree| tree.created)))
    }

    /// The names of the trees there are, in order.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], [`Error::NoSuchHold`], and what reading a page can answer.
    pub fn trees(&mut self, at: At) -> Result<Vec<Bytes>, Error> {
        self.record(|read| read.names((Bound::Unbounded, Bound::Unbounded)));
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
        self.record(|read| read.key(tree, key));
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
        .inspect(|rows| {
            // What it passed over: to the last key it read if it stopped there, and the whole range if it did not.
            if limit == 0 {
                return;
            }
            let read = match (rows.len() < limit, rows.last(), backward) {
                (false, Some((last, _)), false) => (range.0.clone(), Bound::Included(last.clone())),
                (false, Some((last, _)), true) => (Bound::Included(last.clone()), range.1.clone()),
                _ => range.clone(),
            };
            self.record(|ranges| ranges.range(tree, read));
        })
    }

    /// How many keys a range holds.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn count(&mut self, at: At, tree: &[u8], range: &Range) -> Result<u64, Error> {
        self.record(|read| read.range(tree, range.clone()));
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.count_in(root, height, range, &[], None),
                None => Ok(0),
            }
        })
    }

    /// How many keys are under a node, by what is in memory and what each page's parent says.
    fn count_of(node: &Node) -> u64 {
        match node {
            Node::Page(under) => under.count,
            Node::Leaf(rows, _) => rows.len() as u64,
            Node::Branch(entries, _) => entries.iter().map(|(_, child)| Self::count_of(child)).sum(),
        }
    }

    /// The content hash of what is under a node, the same way.
    fn hash_of(node: &Node) -> u128 {
        match node {
            Node::Page(under) => u128::from_le_bytes(under.hash),
            Node::Leaf(rows, _) => rows.iter().fold(0, |hash, (key, value)| hash.wrapping_add(value.lift(key))),
            Node::Branch(entries, _) => {
                entries.iter().fold(0, |hash, (_, child)| hash.wrapping_add(Self::hash_of(child)))
            }
        }
    }

    /// The row of `node` with `n` rows before it.
    fn select_in(&mut self, node: &Node, level: u8, mut n: u64) -> Result<Option<(Bytes, Bytes)>, Error> {
        match node {
            Node::Page(under) if n >= under.count => Ok(None),
            Node::Page(under) => {
                let node = self.load(under, level)?;
                self.select_in(&node, level, n)
            }
            Node::Leaf(rows, _) => match usize::try_from(n).ok().and_then(|n| rows.get(n)) {
                Some((key, value)) => Ok(Some((key.clone(), self.value(value)?))),
                None => Ok(None),
            },
            Node::Branch(entries, _) => {
                for (_, child) in entries.iter() {
                    let under = Self::count_of(child);
                    if n < under {
                        return self.select_in(child, level - 1, n);
                    }
                    n -= under;
                }
                Ok(None)
            }
        }
    }

    /// The summary of the rows of `node` that are in `range`, where the node covers from `low` up to but not
    /// `high`. A page all of whose keys are in the range is summed by what its parent says of it, and not read.
    #[allow(clippy::too_many_arguments, reason = "what a node covers is three things, and a range and a layout")]
    fn summary_in(
        &mut self,
        node: &Node,
        level: u8,
        layout: Layout,
        range: &Range,
        low: &[u8],
        high: Option<&[u8]>,
    ) -> Result<Summary, Error> {
        let all = covers(range, low, high);
        match node {
            Node::Page(under) if all => Ok(Summary::read(layout, &under.summary)),
            Node::Page(under) => {
                let node = self.load(under, level)?;
                self.summary_in(&node, level, layout, range, low, high)
            }
            Node::Leaf(rows, _) => {
                let within = rows.iter().filter(|(key, _)| after_start(range, key) && before_end(range, key));
                let mut summary = Summary::NONE;
                for (_, value) in within {
                    summary = summary.with(self.summary_of(layout, value)?);
                }
                Ok(summary)
            }
            Node::Branch(entries, _) => {
                let mut summary = Summary::NONE;
                for (at, (separator, child)) in entries.iter().enumerate() {
                    let below = if at == 0 { low } else { separator.as_slice() };
                    let above = entries.get(at + 1).map(|(separator, _)| separator.as_slice()).or(high);
                    if misses(range, below, above) {
                        continue;
                    }
                    summary = summary.with(self.summary_in(child, level - 1, layout, range, below, above)?);
                }
                Ok(summary)
            }
        }
    }

    /// The summary of a range of a tree, and how many rows it is of, if the tree keeps what `kept` asks after.
    fn summary(&mut self, at: At, tree: &[u8], range: &Range, kept: fn(&Layout) -> bool) -> Result<Summary, Error> {
        self.reading(at, tree, |db, tree| {
            let layout = tree.map(|tree| tree.layout).unwrap_or_default();
            if !kept(&layout) {
                return Err(Error::NoSuchSummary);
            }
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.summary_in(root, height, layout, range, &[], None),
                None => Ok(Summary::NONE),
            }
        })
    }

    /// The sum of the tree's summed field over a range. It is exact: a field is at most eight bytes.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchSummary`] if the tree keeps no sum, and as [`Db::trees`].
    pub fn sum(&mut self, at: At, tree: &[u8], range: &Range) -> Result<u128, Error> {
        self.record(|read| read.range(tree, range.clone()));
        Ok(self.summary(at, tree, range, |layout| layout.sum.is_some())?.sum)
    }

    /// The least and the greatest of the tree's field over a range, if any key is in the range.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchSummary`] if the tree keeps neither, and as [`Db::trees`].
    pub fn least_and_greatest(&mut self, at: At, tree: &[u8], range: &Range) -> Result<Option<(u128, u128)>, Error> {
        self.record(|read| read.range(tree, range.clone()));
        let summary = self.summary(at, tree, range, |layout| layout.least_and_greatest.is_some())?;
        Ok((summary.least <= summary.greatest).then_some((summary.least, summary.greatest)))
    }

    /// The tree's content hash: the sum of [`lift`] over its rows.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn content_hash(&mut self, at: At, tree: &[u8]) -> Result<u128, Error> {
        self.record(|read| read.tree(tree));
        self.reading(at, tree, |_, tree| Ok(tree.and_then(|tree| tree.root.as_ref()).map_or(0, Self::hash_of)))
    }

    /// How many keys come before a key, whether or not the key is there.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn rank(&mut self, at: At, tree: &[u8], key: &[u8]) -> Result<u64, Error> {
        self.count(at, tree, &(Bound::Unbounded, Bound::Excluded(key.to_vec())))
    }

    /// The key with `n` keys before it, and what is under it.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn select(&mut self, at: At, tree: &[u8], n: u64) -> Result<Option<(Bytes, Bytes)>, Error> {
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.select_in(root, height, n),
                None => Ok(None),
            }
        })
        .inspect(|found| {
            // Every key up to the one found, whose count before it is what found it; the whole tree if none was.
            let read = match found {
                Some((key, _)) => (Bound::Unbounded, Bound::Included(key.clone())),
                None => (Bound::Unbounded, Bound::Unbounded),
            };
            self.record(|ranges| ranges.range(tree, read));
        })
    }

    /// Whether the keys of `range` in `tree` may hold other than they held as of commit `since`: no only where they
    /// cannot (`docs/design.md`, Change detection; the model of stamps, `stamps.rs`). A tree made, swapped or named
    /// again since has changed. Otherwise every subtree whose page is stamped no later than `since`, and whose entry's
    /// interval stamp is no later either, is passed over unread, and a leaf that is newer has changed: a leaf is one
    /// unit, and an entry whose interval moved is one unit, so it may say yes for a range that did not change, which
    /// costs a read again and nothing else. No more than that: an entry's interval moves where its keys do, and not
    /// where its page is only written again. A tree that is not there, or has no rows, has no pages to ask: it is
    /// answered by its name's entry in the catalog ([`Db::names_changed_since`]), which holds its root, so that every
    /// commit that changes the tree writes it again, one that makes, drops, renames, swaps, plants or empties it among
    /// them.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn changed_since(&mut self, at: At, tree: &[u8], range: &Range, since: Seq) -> Result<bool, Error> {
        let asked = self.reading(at, tree, |db, tree| {
            // A tree made since has no page older than that, and the interval of a tree's root is when it was last
            // swapped or named again: what is asked of the root says both.
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.changed_under(root, height, range, since).map(Some),
                None => Ok(None),
            }
        })?;
        match asked {
            Some(changed) => Ok(changed),
            None => {
                self.names_changed_since(at, &(Bound::Included(tree.to_vec()), Bound::Included(tree.to_vec())), since)
            }
        }
    }

    /// Whether the names of `names` in the catalog may hold other than they held as of commit `since`: no only where
    /// they cannot, asked of the catalog's pages as [`Db::changed_since`] asks a tree's, the catalog being a tree whose
    /// entries are the trees' names. A name's entry holds its tree's root, so a commit that changes the tree in any way
    /// writes it again. What the open write has touched has changed.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn names_changed_since(&mut self, at: At, names: &Range, since: Seq) -> Result<bool, Error> {
        self.record(|read| read.names(names.clone()));
        let commit = self.commit_at(at)?;
        if let Some(write) = self.write.as_ref().filter(|_| at == At::Writing)
            && write.trees.keys().any(|name| names.contains(name))
        {
            return Ok(true);
        }
        // With no catalog there is no tree: one there was at `since` was dropped.
        let Some(catalog) = commit.catalog else { return Ok(true) };
        // The catalog's root's interval is the commit that last had it give way (`Db::build`), as a tree's root's is
        // its swapped: one that gave way since covers names its other entries covered, which its entries do not say.
        self.changed_under(&Node::Page(catalog), commit.height, names, since)
    }

    fn changed_under(&mut self, node: &Node, level: u8, range: &Range, since: Seq) -> Result<bool, Error> {
        let Node::Page(child) = node else {
            // In memory: written by the write that is open, after every commit.
            return Ok(true);
        };
        // The keys the entry covers changed: it is one unit, and what lies under it says nothing of the keys that
        // came to it, which lie past what its pages cover.
        if child.interval > since {
            return Ok(true);
        }
        if child.stamp <= since {
            return Ok(false);
        }
        if level <= 1 {
            return Ok(true);
        }
        let Node::Branch(entries, _) = self.load(child, level)? else { return Ok(true) };
        let first = match &range.0 {
            Bound::Included(key) | Bound::Excluded(key) => Self::under(&entries, key),
            Bound::Unbounded => 0,
        };
        for (at, (separator, entry)) in entries.iter().enumerate().skip(first) {
            let past = match &range.1 {
                Bound::Included(end) => at > first && separator > end,
                Bound::Excluded(end) => at > first && separator >= end,
                Bound::Unbounded => false,
            };
            if past {
                break;
            }
            if self.changed_under(entry, level - 1, range, since)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether commit `seq` is of the history the open write builds on, the write's own among it: not if a recovery
    /// lost it, and not if it is not made yet. Of the write's epoch that is every commit up to the write, and of one
    /// before it those up to where it ended.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what reading where the epochs ended refuses.
    pub fn holds(&mut self, seq: Seq) -> Result<bool, Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?.seq;
        if seq == Seq::NONE || seq.epoch() == write.epoch() {
            return Ok(seq <= write);
        }
        let ended = |(epoch, place, _): &(u32, u32, u32)| *epoch == seq.epoch() && seq.place() <= *place;
        Ok(self.ends(At::Writing)?.iter().any(ended))
    }

    /// Move the cursor of the consumer `name` from `after`, where the consumer read it, none if it had none, to `seq`,
    /// in the write that is open: in the same commit as what the consumer derived from the commits up to it. Refused,
    /// the write is to be given up, with what was derived, and the consumer reads again from the cursor there is
    /// (the model of the feed, `feed.rs`).
    ///
    /// # Errors
    ///
    /// [`Error::CursorMoved`] and [`Error::NotInHistory`], and as [`Db::put`].
    pub fn advance(&mut self, name: &[u8], after: Option<Seq>, seq: Seq) -> Result<(), Error> {
        let held = self.get(At::Writing, CURSORS, name);
        let held = match held {
            Err(Error::NoSuchTree) => None,
            held => held?,
        };
        if held.as_deref() != after.map(Seq::to_bytes).as_ref().map(<[u8; 8]>::as_slice) {
            return Err(Error::CursorMoved);
        }
        if !self.holds(seq)? {
            return Err(Error::NotInHistory { seq });
        }
        self.put(CURSORS, name, &seq.to_bytes()).map(|_| ())
    }

    /// End the cursor of the consumer `name`, which is at `after` where the consumer read it, in the write that is
    /// open: the journal is no longer kept for it once this commits. Refused if the cursor is elsewhere or there is
    /// none, the write to be given up and the consumer to read its cursor again (the model of the feed, `feed.rs`).
    ///
    /// # Errors
    ///
    /// [`Error::CursorMoved`], and as [`Db::delete`].
    pub fn end_cursor(&mut self, name: &[u8], after: Seq) -> Result<(), Error> {
        let held = match self.get(At::Writing, CURSORS, name) {
            Err(Error::NoSuchTree) => None,
            held => held?,
        };
        if held.as_deref() != Some(after.to_bytes().as_slice()) {
            return Err(Error::CursorMoved);
        }
        self.delete(CURSORS, name).map(|_| ())
    }

    /// Every consumer's cursor as of a commit, by name.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn cursors(&mut self, at: At) -> Result<Vec<(Bytes, Seq)>, Error> {
        let all = (Bound::Unbounded, Bound::Unbounded);
        let rows = match self.scan(at, CURSORS, &all, false, usize::MAX) {
            Err(Error::NoSuchTree) => return Ok(Vec::new()),
            rows => rows?,
        };
        let seq =
            |bytes: &[u8]| bytes.try_into().map(Seq::from_bytes).map_err(|_| Error::NotTheTree(Malformed::OverLimit));
        rows.into_iter().map(|(name, value)| Ok((name, seq(&value)?))).collect()
    }

    /// Record from here on what every read touches ([`crate::tracked`]), forgetting what was recorded before.
    pub fn track(&mut self) {
        self.tracking = Some(Ranges::new());
    }

    /// What has been recorded since [`Db::track`], and stop recording: nothing if it was not asked.
    pub fn tracked(&mut self) -> Option<Ranges> {
        self.tracking.take()
    }

    fn record(&mut self, what: impl FnOnce(&mut Ranges)) {
        if let Some(ranges) = self.tracking.as_mut() {
            what(ranges);
        }
    }

    /// A node of `level` levels that holds nothing.
    fn nothing(level: u8) -> Node {
        match level {
            0 | 1 => Node::Leaf(Rc::default(), Read::default()),
            _ => Node::Branch(Rc::new(vec![(Vec::new(), Self::nothing(level - 1))]), Read::default()),
        }
    }

    /// Change a node that is in memory, reading it there first if it is a page. Whether the key was there.
    fn change(&mut self, node: &mut Node, level: u8, key: &[u8], value: Option<Value>) -> Result<bool, Error> {
        self.change_with(node, level, key, |_, _| Ok(value))
    }

    /// [`Db::change`], to what `with` makes of what is under the key: nothing in the leaf is changed until it has.
    fn change_with(
        &mut self,
        node: &mut Node,
        level: u8,
        key: &[u8],
        with: impl FnOnce(&mut Self, Option<&Value>) -> Result<Option<Value>, Error>,
    ) -> Result<bool, Error> {
        if let Node::Page(child) = node {
            *node = self.load(child, level)?;
        }
        match node {
            Node::Page(_) => unreachable!("it was read into memory"),
            Node::Leaf(rows, _) => {
                let found = rows.binary_search_by(|(held, _)| held.as_slice().cmp(key));
                let value = with(self, found.ok().map(|at| &rows[at].1))?;
                // What is shared with a mark is copied here, the first time it is changed after the mark.
                let rows = Rc::make_mut(rows);
                match (found, value) {
                    (Ok(at), Some(value)) => rows[at].1 = value,
                    (Ok(at), None) => drop(rows.remove(at)),
                    (Err(at), Some(value)) => rows.insert(at, (key.to_vec(), value)),
                    (Err(_), None) => {}
                }
                Ok(found.is_ok())
            }
            Node::Branch(entries, _) => {
                let entries = Rc::make_mut(entries);
                if entries.is_empty() {
                    // Everything under it was cut out. What is put goes into a way down made for it.
                    entries.push((Vec::new(), Self::nothing(level - 1)));
                }
                let at = Self::under(entries, key);
                self.change_with(&mut entries[at].1, level - 1, key, with)
            }
        }
    }

    /// What `was` is with `bytes` after it: in a cell if a cell holds it all, and otherwise grown, with what is new in
    /// memory and what of it lay in pages of its own left there. Nothing is a change.
    fn grown(&mut self, was: Option<&Value>, bytes: &[u8]) -> Result<Value, Error> {
        if bytes.is_empty() {
            return Ok(was.cloned().unwrap_or(Value::Here(Vec::new())));
        }
        let none = Value::Here(Vec::new());
        let mut grown = match was.unwrap_or(&none) {
            Value::Here(here) if here.len() + bytes.len() <= Limits::of(self.store.page_size()).value => {
                return Ok(Value::Here([here, bytes].concat()));
            }
            Value::Here(here) => Grown::of(here),
            Value::There(spill) => self.reopened(spill)?,
            Value::Grown(grown) => Grown::clone(grown),
        };
        grown.push(bytes);
        self.merge(&mut grown)?;
        Ok(Value::Grown(Rc::new(grown)))
    }

    /// A value that lies in pages of its own, to be appended to: its whole pages left where they lie, and its last page
    /// read into memory, to be written again with what follows if it is not full. Its hash is taken on from its head
    /// and its last chunk, which lies in its last page; of one with no head, from all of it, read once. Either way it
    /// is held to what the cell says before anything is put after it.
    fn reopened(&mut self, spill: &Spill) -> Result<Grown, Error> {
        let size = self.store.page_size() as u64;
        let (mut kept, resumed) = self.lying(spill)?;
        let before = (spill.len - 1) / size * size;
        let mut last = vec![0; usize::try_from(spill.len - before).expect("it is a page or less")];
        let run = kept[kept.len() - 1];
        let page = PageNumber::new(run.page.get() + run.pages - 1).expect("a run is within the file");
        self.store.read_spilled(page, 0, &mut last)?;
        let hashing = match resumed {
            Some(mut hashing) => {
                let from = head::chunks_before_the_last(spill.len) * CHUNK as u64 - before;
                hashing.update(&last[usize::try_from(from).expect("it is within a page")..]);
                hashing
            }
            None => {
                let mut hashing = Blake3::new();
                let mut piece = vec![0; usize::try_from(size * 256).expect("a megabyte or so")];
                // Bounded by how many pieces there are, not by a place it moves on: whatever it is changed to, it ends.
                for at in (0..before).step_by(piece.len()) {
                    let take = usize::try_from((before - at).min(piece.len() as u64)).expect("a piece or less");
                    self.store.read_spilled(spill.page, at, &mut piece[..take])?;
                    hashing.update(&piece[..take]);
                }
                hashing.update(&last);
                hashing
            }
        };
        if hashing.finish_128() != spill.hash {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let tail = if spill.len.is_multiple_of(size) {
            Vec::new()
        } else {
            let at = kept.len() - 1;
            kept[at].pages -= 1;
            if kept[at].pages == 0 {
                kept.pop();
            }
            last
        };
        Ok(Grown { kept, tail, len: spill.len, hashing, hash: spill.hash })
    }

    /// Merge into a grown value's tail each run before it of no more than twice as many pages as the tail fills whole,
    /// the first run never. So each run after the first is more than twice the next, counting the last's whole pages:
    /// a value has a run for about each doubling, and a page is copied again each time the run it is in grows by half. An
    /// append that fills no page merges nothing, and writes a page and a head.
    fn merge(&mut self, grown: &mut Grown) -> Result<(), Error> {
        let size = self.store.page_size();
        while grown.kept.len() > 1 {
            let run = grown.kept[grown.kept.len() - 1];
            if run.pages > 2 * (grown.tail.len() / size) as u64 {
                break;
            }
            let mut bytes = vec![0; usize::try_from(run.pages).expect("it was in memory") * size];
            self.store.read_spilled(run.page, 0, &mut bytes)?;
            bytes.extend_from_slice(&grown.tail);
            grown.tail = bytes;
            grown.kept.pop();
        }
        Ok(())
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
    ) -> Result<u64, Error> {
        if let Node::Page(child) = node {
            *node = self.load(child, level)?;
        }
        match node {
            Node::Page(_) => unreachable!("it was read into memory"),
            Node::Leaf(rows, _) => {
                let before = rows.len();
                let rows = Rc::make_mut(rows);
                rows.retain(|(key, _)| !(after_start(range, key) && before_end(range, key)));
                Ok((before - rows.len()) as u64)
            }
            Node::Branch(entries, _) => {
                let entries = Rc::make_mut(entries);
                let (mut gone, mut at) = (0, 0);
                while at < entries.len() {
                    let below = if at == 0 { low.to_vec() } else { entries[at].0.clone() };
                    let above =
                        entries.get(at + 1).map(|(separator, _)| separator.clone()).or(high.map(<[u8]>::to_vec));
                    // What the first entry's keys lie above is what was handed down, which for the leftmost of a
                    // tree is no key at all: so nothing more is asked of the leftmost than of the rest.
                    let all = covers(range, &below, above.as_deref());
                    match &entries[at].1 {
                        Node::Page(child) if all => {
                            gone += child.count;
                            entries.remove(at);
                            // The keys it covered are its neighbour's now, the one before or, if it was the first,
                            // the one after: that entry's interval moves, though its page is not written.
                            let neighbour = if at > 0 { at - 1 } else { 0 };
                            let seq = self.making();
                            match entries.get_mut(neighbour) {
                                Some((_, Node::Page(under))) => under.child.interval = seq,
                                Some((_, Node::Leaf(_, read) | Node::Branch(_, read))) => {
                                    read.interval = None;
                                    // A join's keys came to its last part if it is the one before, or to its first
                                    // if it is the one after: the others cover what they covered.
                                    let grown = if at > 0 { read.parts.last_mut() } else { read.parts.first_mut() };
                                    if let Some(part) = grown {
                                        part.1 = None;
                                    }
                                }
                                None => {}
                            }
                            continue;
                        }
                        _ if misses(range, &below, above.as_deref()) => {}
                        _ => gone += self.cut(&mut entries[at].1, level - 1, range, &below, above.as_deref())?,
                    }
                    at += 1;
                }
                Ok(gone)
            }
        }
    }

    /// Whether the open write has a tree of this name.
    fn there(&mut self, tree: &[u8]) -> Result<bool, Error> {
        Ok(self.fetch(tree)?.is_some())
    }

    /// Say what the open write has under a name: a tree, or that it has taken the name's tree away.
    fn set(&mut self, name: &[u8], tree: Option<Tree>) {
        if let Some(write) = &mut self.write {
            write.trees.insert(name.to_vec(), tree);
        }
    }

    /// Change a tree of the open write, and say what `change` answered: or `None`, if no tree has the name and
    /// none is to be made for it.
    ///
    /// This is the one way a tree is changed. The tree is the write's while it is changed, so that what only
    /// the write has is changed where it lies, and it is the write's again whatever `change` answers. A change
    /// that fails must have changed nothing a read can see: one that reads as it goes changes a copy.
    fn changing<T>(
        &mut self,
        name: &[u8],
        make: bool,
        change: impl FnOnce(&mut Self, &mut Tree) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        let (held, was_the_writes) = match write.trees.remove(name) {
            Some(Some(touched)) => (Some(touched), true),
            // Taken away by this write: the name is free, and stays so unless a tree is made.
            Some(None) => {
                write.trees.insert(name.to_vec(), None);
                (None, false)
            }
            None => {
                let newest = self.commits[self.commits.len() - 1];
                (self.committed(newest, name)?, false)
            }
        };
        let made = held.is_none() && make;
        let Some(mut held) = held.or_else(|| make.then(|| Tree::new(self.making(), Layout::default()))) else {
            return Ok(None);
        };
        let answered = change(self, &mut held);
        if was_the_writes || answered.is_ok() {
            self.set(name, Some(held));
        }
        // A tree made by what is put into it is made, as the record says and replay does: the name is new to the
        // catalog, which a listing of the trees reads.
        if made && answered.is_ok() {
            self.did(Done::Create { tree: name.to_vec(), layout: Layout::default() });
        }
        answered.map(Some)
    }

    /// The sequence number the write that is open is to be committed as.
    fn making(&self) -> Seq {
        self.write.as_ref().map_or(Seq::NONE, |write| write.seq)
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
        self.set(tree, Some(Tree::new(self.making(), layout)));
        self.did(Done::Create { tree: tree.to_vec(), layout });
        Ok(())
    }

    /// Say what the write that is open did.
    fn did(&mut self, done: Done) {
        let Some(write) = self.write.as_mut() else { return };
        if let Done::Put { key, value, .. } | Done::Append { key, bytes: value, .. } = &done {
            self.brought += key.len() + value.len();
        }
        match &done {
            // Puts and deletes of keys apart, with nothing else between, come to the same whatever their order: one of
            // a key put or deleted before takes the place of that one, and the record says the key once.
            Done::Put { tree, key, .. } | Done::Delete { tree, key } => {
                match write.latest.entry((tree.clone(), key.clone())) {
                    Entry::Occupied(at) => write.done[*at.get()] = done,
                    Entry::Vacant(at) => {
                        at.insert(write.done.len());
                        write.done.push(done);
                    }
                }
            }
            _ => {
                write.latest.clear();
                write.done.push(done);
            }
        }
        // Counting is a walk of every row the write has, so it waits for an eighth of the bound to be brought in, or
        // a page: it is then a few steps for each row brought, and what the write has passes the bound by that and
        // by what one operation brings, and no more.
        let page = self.store.page_size();
        if self.brought >= (self.bound * page / 8).max(page) {
            self.brought = 0;
            if self.held_pages() > self.bound {
                // A spill is for memory: one the system refuses leaves the write as it was, to try again.
                let _ = self.spill_write();
            }
        }
    }

    /// How many pages what the write that is open has in memory would fill: none outside one. For a check of the
    /// bound.
    #[must_use]
    pub fn held_pages(&self) -> usize {
        let page = self.store.page_size();
        let trees = self.write.iter().flat_map(|write| write.trees.values().flatten());
        let bytes: usize = trees.filter_map(|tree| tree.root.as_ref()).map(|root| in_memory(root, page)).sum();
        bytes.div_ceil(page)
    }

    /// Write every node the write has in memory as a commit would, and have its trees hold them as pages
    /// (design.md, A spill). Nothing is published, and the pages are the write's own.
    ///
    /// # Errors
    ///
    /// What the store refuses. Every page the spill took is then free, and the write is as it was.
    fn spill_write(&mut self) -> Result<(), Error> {
        let mut write = self.write.take().ok_or(Error::NoWrite)?;
        let spilled = self.spill_write_of(&mut write);
        self.write = Some(write);
        spilled
    }

    fn spill_write_of(&mut self, write: &mut Write) -> Result<(), Error> {
        let seq = write.seq;
        let names: Vec<Bytes> = write
            .trees
            .iter()
            .filter(|(_, tree)| {
                tree.as_ref().is_some_and(|tree| tree.root.as_ref().is_some_and(|root| !matches!(root, Node::Page(_))))
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in &names {
            let tree = write.trees.get_mut(name).and_then(Option::as_mut).expect("it is there");
            let height = tree.height;
            self.refence(tree.root.as_mut().expect("it has one"), height, true)?;
        }
        let mut had = Had::default();
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            Self::pages_of(tree.root.as_ref().expect("it has one"), &mut had);
        }
        // A page a leaf or a branch in memory was read from is reached by nothing: the node is written again below. So
        // is a value in pages of its own that such a leaf held when it was read, and no leaf in memory holds now: put
        // over or taken away. Of them, what the write spilled since its newest mark is free now, for this spill to take,
        // since no mark has it, a mark's trees being in memory; the rest is the commit's to free. So a write spilled
        // again and again takes no more than it holds (design.md, A spill).
        let mut gone = had.read.clone();
        let mut held = BTreeSet::new();
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            values_held(tree.root.as_ref().expect("it has one"), &mut held);
        }
        // What was kept of each leaf of the write's own is as it was read, since it was last written.
        let loaded = core::mem::take(&mut write.loaded);
        let values: Vec<Spill> = gone.iter().filter_map(|page| loaded.get(page)).flatten().copied().collect();
        // One still held is held where it lies, its head and every run. One that is not, and was appended to since, has
        // what it keeps of its runs held by what was appended.
        // A value appended to whose first run it kept is held by that run, and left whole to the commit: the last page
        // the append copied away from it too, which is one page.
        for value in values.iter().filter(|value| !held.contains(&value.page.get())) {
            // A value that cannot be found where it lies is left to the commit, as one spilled before this is.
            let Ok((runs, _)) = self.lying(value) else { continue };
            let pages = runs.iter().flat_map(|run| run.page.get()..run.page.get() + run.pages);
            let pages = pages.chain(value.head.then_some(value.page.get()));
            gone.extend(pages.filter(|page| !held.contains(page)));
        }
        let floor = write.marks.last().map_or(0, |mark| mark.spilled);
        let mut after = write.spilled.split_off(floor);
        after.retain(|page| match gone.contains(page) {
            true => {
                self.space.give((*page, 1));
                false
            }
            false => true,
        });
        write.spilled.extend(after);
        // Counted first, as a commit's pages are, for the runs that hold them.
        self.plan = Plan { counting: true, ..Plan::default() };
        let mut counted = Ok(());
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            let root = tree.root.as_ref().expect("it has one");
            if let Err(refused) = self.write_tree(root, tree.height, seq, tree.layout) {
                counted = Err(refused);
                break;
            }
        }
        let plan = core::mem::take(&mut self.plan);
        #[cfg(debug_assertions)]
        let nodes = laid_out_by_the_cuts(&plan);
        let Plan { count: singles, values, .. } = plan;
        counted?;
        #[cfg(debug_assertions)]
        let counted = singles + values.iter().sum::<u64>();
        let (runs, kept_runs) = self.runs(singles, &values)?;
        let taken: Vec<Extent> = runs.iter().chain(&kept_runs).copied().collect();
        self.plan = Plan { taken, runs, kept: kept_runs, ..Plan::default() };
        let mut written = Vec::new();
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            let root = tree.root.as_ref().expect("it has one");
            match self.write_tree(root, tree.height, seq, tree.layout) {
                Ok(root) => written.push(root),
                Err(refused) => {
                    let plan = core::mem::take(&mut self.plan);
                    plan.taken.into_iter().for_each(|run| self.space.give(run));
                    return Err(refused);
                }
            }
        }
        let mut plan = core::mem::take(&mut self.plan);
        // Every page counted is placed, as in a commit: one counted and not placed would be given back unused, and
        // the count held to nothing exact.
        #[cfg(debug_assertions)]
        {
            assert_eq!(plan.placed, counted, "what a spill writes is the pages counted");
            laid_out_once(&plan, nodes);
        }
        if let Err(refused) = self.put_out(core::mem::take(&mut plan.pages)) {
            plan.taken.into_iter().for_each(|run| self.space.give(run));
            return Err(refused);
        }
        // What the spill took and did not fill is free again; what it filled is the write's.
        let mut unfilled: BTreeSet<u64> = BTreeSet::new();
        for (first, pages) in plan.runs.iter().chain(&plan.kept).chain(&plan.unused) {
            unfilled.extend(*first..first + pages);
        }
        for (first, pages) in &plan.taken {
            write.spilled.extend((*first..first + pages).filter(|page| !unfilled.contains(page)));
        }
        plan.runs.into_iter().chain(plan.kept).chain(plan.unused).for_each(|run| self.space.give(run));
        write.passed.extend(plan.passed);
        write.read.extend(had.read);
        for (name, (root, levels, gave_way)) in names.iter().zip(written) {
            let tree = write.trees.get_mut(name).and_then(Option::as_mut).expect("it is there");
            tree.root = root.map(Node::Page);
            tree.height = levels;
            if gave_way {
                tree.swapped = seq;
            }
        }
        Ok(())
    }

    /// What the write that is open has done, in order: what its journal record is to say.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn done(&self) -> Result<&[Done], Error> {
        Ok(&self.write.as_ref().ok_or(Error::NoWrite)?.done)
    }

    /// Take a tree away, with everything in it. Whether it was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what reading a page can answer.
    pub fn drop_tree(&mut self, tree: &[u8]) -> Result<bool, Error> {
        let was = self.there(tree)?;
        if was {
            self.set(tree, None);
            self.did(Done::Drop { tree: tree.to_vec() });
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
        let Some(moved) = self.fetch(from)? else { return Err(Error::NoSuchTree) };
        if self.there(to)? {
            return Err(Error::TreeThere);
        }
        self.set(from, None);
        // Under its new name it is a root this commit did not write: what was under that name is not what is.
        let moved = Tree { swapped: self.making(), ..moved };
        self.set(to, Some(moved));
        self.did(Done::Rename { from: from.to_vec(), to: to.to_vec() });
        Ok(())
    }

    /// Give each of two trees what the other holds, its layout with it.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and [`Error::NoSuchTree`] if either is not there.
    pub fn swap(&mut self, one: &[u8], other: &[u8]) -> Result<(), Error> {
        // Both are had before either is set, so there is no moment at which the write has one and not the other.
        let (Some(held), Some(others)) = (self.fetch(one)?, self.fetch(other)?) else {
            return Err(Error::NoSuchTree);
        };
        // Each name has a root this commit did not write there.
        let now = self.making();
        self.set(one, Some(Tree { swapped: now, ..others }));
        self.set(other, Some(Tree { swapped: now, ..held }));
        self.did(Done::Swap { one: one.to_vec(), other: other.to_vec() });
        Ok(())
    }

    /// Put a value under a key, over whatever is there. Whether the key was there. One whose put no journal record
    /// holds ([`Record::OPS`]) is written now into pages of the write's own, synced, read back and linked
    /// ([`Db::link`]), so that the record names where it lies; the sync is of the data file, and one that fails is the
    /// session's to end ([`Db::sync_failed`]). That is so only of a value longer than a cell holds, which alone may lie
    /// elsewhere: one a cell holds is put as any is, beside a key so long that no record holds the put, and the commit
    /// refuses what no record holds.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::ValueLacksField`] if the value is too short for a field the tree keeps a
    /// summary of; and what reading a page can answer. The write is then as it was, but for pages a long value was
    /// written into, which are the write's until it ends. A long value is answered as well what the store refuses as
    /// it is written, synced and read back.
    pub fn put(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        // One no record holds is linked from pages of the write's own, written, synced and read back now. Refused, the
        // pages are the write's until it ends. A value a cell holds lies nowhere else, so it is not linked, as one
        // sealed is not (`Hold::sealed`). A page is 4,096 bytes at least (`format::file`), so a cell holds `LIFTED`.
        let lies_elsewhere = value.len() > Limits::of(self.store.page_size()).value;
        if lies_elsewhere && (Op::Put { tree, key, value }).bytes() > Record::OPS {
            let spill = self.staged(value)?;
            return self.link(tree, key, spill);
        }
        // A tree is made by what is put into it, and only once the put is done.
        let was = self.changing(tree, true, |db, held| {
            if !held.takes(value.len() as u64) {
                return Err(Error::ValueLacksField);
            }
            let height = held.height.max(1);
            let mut root = held.root.take().unwrap_or(Node::Leaf(Rc::default(), Read::default()));
            // Nothing is changed until the leaf is reached, and a page read on the way is the page it was.
            let was = db.change(&mut root, height, key, Some(Value::Here(value.to_vec())));
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Put { tree: tree.to_vec(), key: key.to_vec(), value: value.to_vec() });
        Ok(was.unwrap_or(false))
    }

    /// Put `bytes` at the end of what is under a key: the value with them after it, or them alone if the key had none,
    /// which makes the tree if there is none. Whether the key was there. A value longer than a cell holds is grown: the
    /// runs it lies in stay where they are, and at the commit what is new is written after a copy of its last page, with
    /// a head that lists its runs and keeps its hash before its last chunk (`format::head`). So an append writes what it
    /// adds, a page and a head, and the runs it merges, whatever the length of the value. What no journal record holds
    /// is added a record's worth at a time, all of it or, refused, none.
    ///
    /// # Errors
    ///
    /// As [`Db::put`]; and [`Error::NotTheTree`] if what the value hashes to on from where it lies is not what its cell
    /// says. The write is then as it was.
    pub fn append(&mut self, tree: &[u8], key: &[u8], bytes: &[u8]) -> Result<bool, Error> {
        // What no record holds is added a record's worth at a time, which is the same as adding it at once.
        let most = Record::OPS.saturating_sub(Op::Append { tree, key, bytes: &[] }.bytes());
        if bytes.len() > most && most > 0 {
            let mark = self.savepoint()?;
            let mut chunks = bytes.chunks(most);
            let appended = chunks
                .try_fold(None, |was, chunk| self.append_one(tree, key, chunk).map(|now| Some(was.unwrap_or(now))));
            match appended {
                Ok(_) => self.release(mark)?,
                Err(_) => self.rollback(mark)?,
            }
            return appended.map(|was| was.unwrap_or(false));
        }
        self.append_one(tree, key, bytes)
    }

    fn append_one(&mut self, tree: &[u8], key: &[u8], bytes: &[u8]) -> Result<bool, Error> {
        let was = self.changing(tree, true, |db, held| {
            let (height, layout) = (held.height.max(1), held.layout);
            let mut root = held.root.take().unwrap_or(Node::Leaf(Rc::default(), Read::default()));
            let was = db.change_with(&mut root, height, key, |db, was| {
                let value = db.grown(was, bytes)?;
                if takes(layout, value.len()) { Ok(Some(value)) } else { Err(Error::ValueLacksField) }
            });
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Append { tree: tree.to_vec(), key: key.to_vec(), bytes: bytes.to_vec() });
        Ok(was.unwrap_or(false))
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
        let was = self.changing(tree, false, |db, held| {
            let height = held.height;
            match &mut held.root {
                Some(root) => db.change(root, height, key, None),
                None => Ok(false),
            }
        })?;
        let was = was.unwrap_or(false);
        if was {
            self.did(Done::Delete { tree: tree.to_vec(), key: key.to_vec() });
        }
        Ok(was)
    }

    /// Take every key of a range away, and say how many there were.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn delete_range(&mut self, tree: &[u8], range: &Range) -> Result<u64, Error> {
        let gone = self.changing(tree, false, |db, held| {
            let height = held.height;
            match &mut held.root {
                // All of a tree goes without a page of it read.
                Some(Node::Page(child)) if matches!(range, (Bound::Unbounded, Bound::Unbounded)) => {
                    let gone = child.count;
                    (held.root, held.height) = (None, 0);
                    Ok(gone)
                }
                Some(root) => {
                    // A cut takes pages out as it goes and reads others. It is made of a copy, which shares
                    // every node it does not change and is the tree only once the cut is whole.
                    let mut cut = root.clone();
                    let gone = db.cut(&mut cut, height, range, &[], None)?;
                    *root = cut;
                    Ok(gone)
                }
                None => Ok(0),
            }
        })?;
        let gone = gone.unwrap_or(0);
        if gone > 0 {
            self.did(Done::DeleteRange { tree: tree.to_vec(), range: range.clone() });
        }
        Ok(gone)
    }

    /// Do again what a journal record says was done: what replay is.
    ///
    /// # Errors
    ///
    /// What the call it is would answer; and [`Error::NotTheTree`] for an epoch's end, which is no write's to
    /// do but the epoch commit's.
    pub fn apply(&mut self, op: &Op<'_>) -> Result<(), Error> {
        let range = |start: Bound<&[u8]>, end: Bound<&[u8]>| (start.map(<[u8]>::to_vec), end.map(<[u8]>::to_vec));
        match *op {
            Op::Put { tree, key, value } => self.put(tree, key, value).map(|_| ()),
            Op::Delete { tree, key } => self.delete(tree, key).map(|_| ()),
            Op::DeleteRange { tree, start, end } => self.delete_range(tree, &range(start, end)).map(|_| ()),
            Op::Create { tree, layout } => self.create_tree(tree, layout),
            Op::Drop { tree } => self.drop_tree(tree).map(|_| ()),
            Op::Rename { from, to } => self.rename(from, to),
            Op::Swap { one, other } => self.swap(one, other),
            Op::Ended { epoch, place } => self.ended(epoch, place),
            Op::Link { tree, key, value } => self.link(tree, key, value).map(|_| ()),
            Op::Append { tree, key, bytes } => self.append(tree, key, bytes).map(|_| ()),
            Op::Plant { tree, root, extents } => self.plant(tree, &Planted::of(&root, extents)),
            // What it says is in the record replayed, and nothing of the tree is changed by it.
            Op::Maintains => Ok(()),
        }
    }

    /// Put under a key a value that lies in pages of its own already, written there outside the write and as long as
    /// `value` says: what was staged, linked. Nothing of it is read or written. Its pages are the tree's from the commit on,
    /// taken out of what is free then wherever they lie, past the end of what is given out among them; until then they are
    /// the lease's that keeps them from every write. Whether the key was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::ValueLacksField`]; and what reading a page can answer. The write is then as it was. A value
    /// a cell could hold is no value that lies elsewhere, and its commit is refused.
    pub fn link(&mut self, tree: &[u8], key: &[u8], value: Spill) -> Result<bool, Error> {
        // What is staged lies in one run, and has no head.
        if value.head {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let was = self.changing(tree, true, |db, held| {
            if !held.takes(value.len) {
                return Err(Error::ValueLacksField);
            }
            let height = held.height.max(1);
            let mut root = held.root.take().unwrap_or(Node::Leaf(Rc::default(), Read::default()));
            let was = db.change(&mut root, height, key, Some(Value::There(value)));
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Link { tree: tree.to_vec(), key: key.to_vec(), value });
        Ok(was.unwrap_or(false))
    }

    /// Make a tree of what was built aside (`load`), under a name no tree has: its pages are not read or written, and
    /// are the tree's from the commit on, taken out of what is free then wherever they lie, as a value linked is
    /// ([`Db::link`]). The commit is what made the tree, and the commit that last made its root a page it did not write.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TreeThere`]; [`Error::FieldUnsound`]; and [`Error::NotTheTree`] for a root stamped
    /// at none or at this write's number or after, which its pages were not written before, or that lies in none of the
    /// extents named. The write is then as it was.
    pub fn plant(&mut self, tree: &[u8], planted: &Planted) -> Result<(), Error> {
        if self.there(tree)? {
            return Err(Error::TreeThere);
        }
        if !planted.layout.is_sound() {
            return Err(Error::FieldUnsound);
        }
        let (now, root) = (self.making(), planted.root);
        let lies = planted.extents().any(|(first, pages)| (first..first + pages).contains(&root.page.get()));
        if root.stamp == Seq::NONE || root.stamp >= now || !lies {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let root = Under::new(Child { interval: now, ..root }, &planted.summary);
        let layout = planted.layout;
        self.set(
            tree,
            Some(Tree { root: Some(Node::Page(root)), height: planted.height, created: now, swapped: now, layout }),
        );
        self.did(Done::Plant { tree: tree.to_vec(), planted: planted.clone() });
        Ok(())
    }

    /// Say that the write changes how what it writes is stored and not what it means: a fold or a merge of an index
    /// (`docs/design.md`, Maintenance commits). Its commit says so to whoever reads what it changed
    /// ([`crate::tracked::Ranges::maintains`]), who may pass it over. Nothing here holds the write to it; said more
    /// than once, it is said once.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn maintains(&mut self) -> Result<(), Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?;
        if !write.done.contains(&Done::Maintains) {
            self.did(Done::Maintains);
        }
        Ok(())
    }

    /// Say where an epoch ended, in the epochs tree: the place of its last commit, and the epoch of the commit
    /// that says so, which is this write's. What an epoch commit does, and nothing else.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn ended(&mut self, epoch: u32, place: u32) -> Result<(), Error> {
        let mut value = [0; 8];
        value[..4].copy_from_slice(&place.to_be_bytes());
        value[4..].copy_from_slice(&self.making().epoch().to_be_bytes());
        self.changing(EPOCHS, true, |db, held| {
            let height = held.height.max(1);
            let mut root = held.root.take().unwrap_or(Node::Leaf(Rc::default(), Read::default()));
            let was = db.change(&mut root, height, &epoch.to_be_bytes(), Some(Value::Here(value.to_vec())));
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Ended { epoch, place });
        Ok(())
    }

    /// Where each epoch ended, as a commit has it: the epoch, the place of its last commit, and the epoch of the
    /// commit that says so. In order of epoch.
    ///
    /// # Errors
    ///
    /// What reading the tree can answer, and [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn ends(&mut self, at: At) -> Result<Vec<(u32, u32, u32)>, Error> {
        let all = (Bound::Unbounded, Bound::Unbounded);
        let rows = match self.scan(at, EPOCHS, &all, false, usize::MAX) {
            Err(Error::NoSuchTree) => return Ok(Vec::new()),
            rows => rows?,
        };
        let word = |bytes: &[u8]| bytes.first_chunk::<4>().map(|four| u32::from_be_bytes(*four));
        rows.iter()
            .map(|(key, value)| match (word(key), word(value), value.get(4..).and_then(word)) {
                (Some(epoch), Some(place), Some(by)) if key.len() == 4 && value.len() == 8 => Ok((epoch, place, by)),
                _ => Err(Error::NotTheTree(Malformed::Reserved)),
            })
            .collect()
    }

    /// The content hash of every tree as of a commit: the wrapping sum of each tree's, least significant byte
    /// first. What a commit's record carries, and replay is held to.
    ///
    /// # Errors
    ///
    /// What reading the catalog can answer, and [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn content(&mut self, at: At) -> Result<Hash128, Error> {
        let mut sum = 0u128;
        for tree in self.trees(at)? {
            sum = sum.wrapping_add(self.content_hash(at, &tree)?);
        }
        Ok(sum.to_le_bytes())
    }

    /// Hold the newest commit's tree to what it says of itself, as a recovery holds a checkpoint's: every page
    /// stamped after `since`, the commit of the checkpoint before it, read against the checksum and the stamp its
    /// parent holds, and every key or value in pages of its own under one against its hash. A page stamped at or
    /// before `since` is not read: that is one interval of writes, and not the whole file.
    ///
    /// # Errors
    ///
    /// What reading a page refuses, which is a page that is not what its parent says: [`Error::Store`] with what
    /// the store found, and [`Error::NotTheTree`].
    pub fn verify(&mut self, since: Seq) -> Result<(), Error> {
        self.verified(since, Seq::NONE)
    }

    /// Write again every page the newest commit reaches that is stamped after `since` and not after `to`, with what it
    /// spills, and what the commit says of the space if the commit is not after `to`: each read back and held to what
    /// its parent says, all of it, whatever this process had believed of it. The bytes are those that are there.
    ///
    /// # Errors
    ///
    /// What a page or a spill that is not what its parent says answers, and what the store refuses.
    pub fn write_again(&mut self, since: Seq, to: Seq) -> Result<(), Error> {
        self.forget();
        self.verified(since, to)?;
        let commit = self.commits[self.commits.len() - 1];
        match commit.space {
            Some(space) => self.write_space_again(space, since, to),
            None => Ok(()),
        }
    }

    fn verified(&mut self, since: Seq, again: Seq) -> Result<(), Error> {
        let commit = self.commits[self.commits.len() - 1];
        let Some(catalog) = commit.catalog else { return Ok(()) };
        self.verify_under(&catalog.child, commit.height, since, again)?;
        for name in self.trees(At::Newest)? {
            if let Some(Tree { root: Some(Node::Page(root)), height, .. }) = self.committed(commit, &name)? {
                self.verify_under(&root.child, height, since, again)?;
            }
        }
        Ok(())
    }

    /// Every page under a child stamped after `since`, held to what its parent says, with what it spills; and those
    /// not stamped after `again` written again.
    fn verify_under(&mut self, child: &Child, level: u8, since: Seq, again: Seq) -> Result<(), Error> {
        if child.stamp <= since {
            return Ok(());
        }
        let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
        let (mut spills, mut children) = (Vec::new(), Vec::new());
        match (page::Header::read(&bytes)?.kind, level) {
            (Kind::Leaf, 1) => {
                for cell in Leaf::open(&bytes)?.cells() {
                    let cell = cell?;
                    spills.extend(cell.key.rest.into_iter().chain(cell.value.rest));
                }
            }
            (Kind::Branch, 2..) => {
                for entry in Branch::open(&bytes)?.entries() {
                    let entry = entry?;
                    spills.extend(entry.key.rest);
                    children.push(entry.child);
                }
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => {
                return Err(Error::NotTheTree(Malformed::NotA(Kind::Branch)));
            }
            (Kind::Branch | Kind::Head | Kind::Space, _) => return Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
        let written = child.stamp <= again;
        if written {
            own(&mut self.store)?.write(child.page, &bytes)?;
        }
        for spill in &spills {
            let bytes = self.spilled(spill)?;
            // It may be older than its leaf, which carries it on: nothing says which commit wrote it.
            if again != Seq::NONE {
                self.write_spilled_again(spill, &bytes)?;
            }
        }
        for child in &children {
            self.verify_under(child, level - 1, since, again)?;
        }
        Ok(())
    }

    /// Write again a value that lies in pages of its own, as it was read: its bytes where they lie, and its head.
    fn write_spilled_again(&mut self, spill: &Spill, bytes: &[u8]) -> Result<(), Error> {
        if !spill.head {
            return Ok(own(&mut self.store)?.write_spilled(spill.page, bytes)?);
        }
        let page = self.head_of(spill)?;
        let (runs, _) = self.lying(spill)?;
        let size = self.store.page_size();
        let mut at = 0;
        for run in &runs {
            let take = (usize::try_from(run.pages).unwrap_or(usize::MAX).saturating_mul(size)).min(bytes.len() - at);
            own(&mut self.store)?.write_spilled(run.page, &bytes[at..at + take])?;
            at += take;
        }
        Ok(own(&mut self.store)?.write(spill.page, &page)?)
    }

    /// Have the newest commit be one another process made and published: its sequence number, its catalog's
    /// root and how many levels it has, and where what it says of the space is. The space is loaded from there.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if a write is open, [`Error::Reading`] for a reader's tree, and what [`Db::adopt_space`]
    /// answers. Nothing is then changed.
    pub fn follow(&mut self, seq: Seq, catalog: Option<(Child, u8)>, space: Option<Spill>) -> Result<(), Error> {
        // A reader's tree is moved to no other commit than the one its slot holds.
        own(&mut self.store)?;
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        if let Some(space) = space {
            self.adopt_space(space)?;
        } else if self.abandoned {
            // No commit has said anything of the space: nothing is given out but the header's page.
            own(&mut self.store)?.given_out(1)?;
            self.space = Space::new();
            self.dropped.clear();
            self.said = None;
        }
        self.abandoned = false;
        let (catalog, height) = catalog.map_or((None, 0), |(child, height)| (Some(Under::new(child, &[])), height));
        self.commits.push(Commit { seq, catalog, height, space });
        Ok(())
    }

    /// Have the newest commit be the one a reader finds by the root word, and say which commit that is: the
    /// catalog's root page and how many levels it has, the page held to its own checksum, since nothing holds a
    /// copy of it. Its stamp is the commit it is of, which is the commit the reader reads. With no root, it is
    /// `held`, the number the reader holds, which wrote no tree. Nothing of the space is had: a database followed
    /// so is one to read.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if a write is open, and what reading the page refuses. Nothing is then changed.
    pub fn follow_root(&mut self, held: Seq, root: Option<(PageNumber, u8)>) -> Result<Seq, Error> {
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        let Some((page, height)) = root else {
            self.commits.push(Commit { seq: held, catalog: None, height: 0, space: None });
            return Ok(held);
        };
        let bytes = self.store.page(&mut self.kept, page, None)?;
        let seq = page::Header::read(&bytes)?.stamp;
        let checksum = page::checksum_by(&bytes, |before, input| self.store.file().crc32c(before, input))?;
        let child = Child { page, checksum, stamp: seq, interval: seq, count: 0, hash: [0; 16] };
        // What a parent would say of it, but for the count and the hash, which are of what is under it.
        let node = self.load(&child, height)?;
        let child = Child { count: Self::count_of(&node), hash: Self::hash_of(&node).to_le_bytes(), ..child };
        self.commits.push(Commit { seq, catalog: Some(Under::new(child, &[])), height, space: None });
        Ok(seq)
    }

    /// Set a mark, and say its number: one more than the marks there are.
    ///
    /// A mark is what the write's trees are, each of which shares its nodes with the write until the write
    /// changes them. So setting one costs a count for each tree the write has touched, and what it holds is the
    /// nodes changed after it.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn savepoint(&mut self) -> Result<usize, Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        write.marks.push(Mark {
            trees: write.trees.clone(),
            done: write.done.len(),
            spilled: write.spilled.len(),
            read: write.read.len(),
            passed: write.passed.len(),
        });
        // What was done before the mark is what a rollback to it keeps, and nothing after it takes its place.
        write.latest.clear();
        Ok(write.marks.len())
    }

    /// Put everything back as it was when a mark was set, and take that mark and every later one away.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and [`Error::NoSuchMark`] if the mark was never set or has been taken away.
    pub fn rollback(&mut self, mark: usize) -> Result<(), Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        if mark == 0 || mark > write.marks.len() {
            return Err(Error::NoSuchMark);
        }
        write.marks.truncate(mark);
        let Mark { trees, done, spilled, read, passed } = write.marks.pop().unwrap_or_default();
        write.trees = trees;
        write.done.truncate(done);
        write.latest.clear();
        // A mark's trees are in memory and reach nothing spilled after it: that is free now.
        let after: Vec<u64> = write.spilled.drain(spilled..).collect();
        write.read.truncate(read);
        write.passed.truncate(passed);
        after.into_iter().for_each(|page| self.space.give((page, 1)));
        Ok(())
    }

    /// Take a mark and every later one away, and keep what was done since.
    ///
    /// # Errors
    ///
    /// As [`Db::rollback`].
    pub fn release(&mut self, mark: usize) -> Result<(), Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        if mark == 0 || mark > write.marks.len() {
            return Err(Error::NoSuchMark);
        }
        write.marks.truncate(mark - 1);
        Ok(())
    }

    /// Bytes too long for a cell, written to pages of their own.
    fn spill(&mut self, bytes: &[u8]) -> Result<Spill, Error> {
        let pages = (bytes.len() as u64).div_ceil(self.store.page_size() as u64);
        let page = self.place(pages)?;
        if self.plan.counting {
            return Ok(Spill { len: bytes.len() as u64, page, hash: [0; 16], head: false });
        }
        own(&mut self.store)?.write_spilled(page, bytes)?;
        Ok(Spill { len: bytes.len() as u64, page, hash: Blake3::of(bytes), head: false })
    }

    /// What of a grown value is in memory, written as a run of its own, and its head after it, which lists the runs it
    /// kept and that one. Counting, they are counted.
    fn write_grown(&mut self, grown: &Grown, seq: Seq) -> Result<Spill, Error> {
        let size = self.store.page_size();
        let tail = self.place((grown.tail.len() as u64).div_ceil(size as u64))?;
        let at = self.place(1)?;
        let spill = Spill { len: grown.len, page: at, hash: grown.hash, head: true };
        if self.plan.counting {
            return Ok(spill);
        }
        own(&mut self.store)?.write_spilled(tail, &grown.tail)?;
        let stack: Vec<[u8; 32]> = grown.hashing.before_the_last_chunk().1.collect();
        let mut page = vec![0; size];
        let file = self.store.file();
        head::write_by(&mut page, seq, grown.len, grown.hash, &grown.runs(tail, size), &stack, |before, input| {
            file.crc32c(before, input)
        })
        .map_err(|_| Malformed::OverLimit)?;
        self.out(at, page);
        Ok(spill)
    }

    /// Say where `pages` pages of the commit being made go, one after another. Counting, they are counted
    /// and go nowhere. A run of several goes where one as long was kept for it; anything else goes into the
    /// first of the commit's runs with room, which are filled in the order they were given; and what has
    /// nowhere takes a run of its own.
    fn place(&mut self, pages: u64) -> Result<PageNumber, Error> {
        if self.plan.counting {
            match pages {
                0 | 1 => self.plan.count += pages,
                _ => self.plan.values.push(pages),
            }
            return PageNumber::new(1).ok_or(FULL);
        }
        self.plan.placed += pages;
        // No run is kept of one page: a page that goes alone goes with the rest.
        let kept = self.plan.kept.iter().position(|(_, held)| *held == pages);
        let first = if let Some(kept) = kept {
            self.plan.kept.swap_remove(kept).0
        } else if let Some(run) = self.plan.runs.iter_mut().find(|(_, room)| *room >= pages) {
            let first = run.0;
            *run = (run.0 + pages, run.1 - pages);
            first
        } else if self.plan.staging {
            return Err(Error::NoRoom { pages });
        } else {
            let first = match self.space.take(pages) {
                Some(first) => first,
                None => own(&mut self.store)?.take(pages)?.get(),
            };
            self.plan.taken.push((first, pages));
            first
        };
        PageNumber::new(first).ok_or(FULL)
    }

    /// Keep a page of the commit being made, to be written where it was placed once the build is done. Counting,
    /// nothing is.
    fn out(&mut self, page: PageNumber, bytes: Vec<u8>) {
        if !self.plan.counting {
            self.plan.pages.insert(page.get(), bytes);
        }
    }

    /// Write the pages a build laid out: each run of them, one after another in the file, in one call, so that the
    /// system is asked once a run and not once a page. A build that checks itself may be asked to write a page at a
    /// time instead ([`Db::write_by_page`]), for a check that the file comes to the same bytes.
    fn put_out(&mut self, pages: BTreeMap<u64, Vec<u8>>) -> Result<(), Error> {
        #[cfg(debug_assertions)]
        {
            let breaks = pages.keys().zip(pages.keys().skip(1)).filter(|(at, next)| *at + 1 != **next).count();
            self.runs_written.0 += pages.len() as u64;
            self.runs_written.1 += (breaks + usize::from(!pages.is_empty())) as u64;
        }
        #[cfg(debug_assertions)]
        if self.by_page {
            for (page, bytes) in &pages {
                own(&mut self.store)?.write(PageNumber::new(*page).ok_or(FULL)?, bytes)?;
            }
            return Ok(());
        }
        let size = self.store.page_size() as u64;
        let mut run: Option<(u64, Vec<u8>)> = None;
        for (page, bytes) in pages {
            match &mut run {
                Some((first, buffer)) if *first + buffer.len() as u64 / size == page => {
                    buffer.extend_from_slice(&bytes)
                }
                _ => {
                    if let Some((first, buffer)) = run.replace((page, bytes)) {
                        own(&mut self.store)?.write_pages(PageNumber::new(first).ok_or(FULL)?, &buffer)?;
                    }
                }
            }
        }
        if let Some((first, buffer)) = run {
            own(&mut self.store)?.write_pages(PageNumber::new(first).ok_or(FULL)?, &buffer)?;
        }
        Ok(())
    }

    /// Take runs for a commit of `singles` pages that go one at a time and a run of each length in `values`.
    ///
    /// One run for all of it, from the smallest free extent that holds it, if one does. If none does, the two
    /// are placed apart, because they want opposite things. Each of `values` is kept a run of its own, the
    /// longest first, from the smallest free extent that holds it or else the end of the file: so a value
    /// leaves the long extents alone. Then the pages that go one at a time are given the largest extents
    /// left, largest first, and the end of the file for the rest: so they lie in as few runs as what is free
    /// allows. The values are kept theirs first, or the single pages would break up the extents they need.
    ///
    /// What it answers is the runs for single pages in the order to fill them, and the runs kept for values.
    fn runs(&mut self, singles: u64, values: &[u64]) -> Result<(Vec<Extent>, Vec<Extent>), Error> {
        let all = singles + values.iter().sum::<u64>();
        if all == 0 {
            return Ok((Vec::new(), Vec::new()));
        }
        if let Some(first) = self.space.take(all) {
            return Ok((vec![(first, all)], Vec::new()));
        }
        let (mut runs, mut kept) = (Vec::new(), Vec::new());
        let taken = self.runs_apart(singles, values, &mut runs, &mut kept);
        if let Err(refused) = taken {
            runs.into_iter().chain(kept).for_each(|run| self.space.give(run));
            return Err(refused);
        }
        Ok((runs, kept))
    }

    fn runs_apart(
        &mut self,
        singles: u64,
        values: &[u64],
        runs: &mut Vec<Extent>,
        kept: &mut Vec<Extent>,
    ) -> Result<(), Error> {
        let mut values = values.to_vec();
        values.sort_unstable_by(|one, other| other.cmp(one));
        for pages in values {
            let first = match self.space.take(pages) {
                Some(first) => first,
                None => own(&mut self.store)?.take(pages)?.get(),
            };
            kept.push((first, pages));
        }
        let mut rest = singles;
        while rest > 0 {
            let Some((first, held)) = self.space.take_largest() else { break };
            let took = held.min(rest);
            self.space.give((first + took, held - took));
            runs.push((first, took));
            rest -= took;
        }
        // What the free extents do not hold goes past the end of the file, where each page is given its place as
        // it is written: one after another, since nothing else is placed there in between.
        Ok(())
    }

    /// What a page has under it: where its keys and values lie that lie in pages of their own, and its children. Of a
    /// value with a head, the head says where its runs are, and is read when they are asked for ([`Db::extents`]).
    fn parts(&mut self, child: &Child, level: u8) -> Result<(Vec<Spill>, Vec<Child>), Error> {
        let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
        let (mut spills, mut children) = (Vec::new(), Vec::new());
        match (page::Header::read(&bytes)?.kind, level) {
            (Kind::Leaf, 1) => {
                for cell in Leaf::open(&bytes)?.cells() {
                    let cell = cell?;
                    spills.extend(cell.key.rest.into_iter().chain(cell.value.rest));
                }
            }
            (Kind::Branch, 2..) => {
                for entry in Branch::open(&bytes)?.entries() {
                    let entry = entry?;
                    spills.extend(entry.key.rest);
                    children.push(entry.child);
                }
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => {
                return Err(Error::NotTheTree(Malformed::NotA(Kind::Branch)));
            }
            (Kind::Branch | Kind::Head | Kind::Space, _) => return Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
        // Nothing is said to wait or to be free that is not a page of the file.
        let size = self.store.page_size() as u64;
        for spill in &spills {
            self.store.holds(spill.page, if spill.head { size } else { spill.len })?;
        }
        Ok((spills, children))
    }

    /// The pages a node in memory still has as pages, and the pages its nodes in memory were read from.
    fn pages_of(node: &Node, had: &mut Had) {
        match node {
            Node::Page(child) => drop(had.kept.insert(child.page.get())),
            Node::Leaf(_, from) => had.read.extend(from.pages.iter().map(|page| page.get())),
            Node::Branch(entries, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                entries.iter().for_each(|(_, child)| Self::pages_of(child, had));
            }
        }
    }

    /// What a write's trees reach, as [`Db::pages_of`] says it, and through the pages the write spilled, which are
    /// stamped with its own number: each is read, its pages and what it spilled are `live`, and what it has as
    /// children is asked the same. So a page of the commit before that a spilled page has as a child is kept, and a
    /// value that a leaf in memory or a spilled one carries on is live, if the write spilled it, and is not freed.
    fn reached(
        &mut self,
        node: &Node,
        level: u8,
        seq: Seq,
        had: &mut Had,
        live: &mut BTreeSet<u64>,
    ) -> Result<(), Error> {
        match node {
            Node::Page(child) if child.stamp == seq => {
                live.insert(child.page.get());
                let (spills, children) = self.parts(child, level)?;
                for spill in &spills {
                    self.carry(spill, had, live)?;
                }
                for child in children {
                    self.reached(&Node::Page(Under::new(child, &[])), level - 1, seq, had, live)?;
                }
            }
            Node::Page(child) => drop(had.kept.insert(child.page.get())),
            Node::Leaf(rows, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                for (_, value) in rows.iter() {
                    match value {
                        Value::Here(_) => {}
                        // A head the write did not spill is of a commit before, and so is every run it lists: none of
                        // them is the write's to keep, and the head is not read for them.
                        Value::There(spill) if spill.head && !had.spilled.contains(&spill.page.get()) => {
                            had.carried.insert(spill.page.get());
                        }
                        Value::There(spill) => self.carry(spill, had, live)?,
                        Value::Grown(grown) => {
                            for run in &grown.kept {
                                live.extend(run.page.get()..run.page.get() + run.pages);
                                Self::keep(had, (run.page.get(), run.pages));
                            }
                        }
                    }
                }
            }
            Node::Branch(entries, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                for (_, child) in entries.iter() {
                    self.reached(child, level - 1, seq, had, live)?;
                }
            }
        }
        Ok(())
    }

    /// A value that lies in pages of its own and that a write's trees reach as it lies: everything it lies in is live, and
    /// it is carried on. Of one with a head, the runs it lists are kept, though the value they were the commit before's
    /// had another head: the write appended to that value and spilled what it made.
    fn carry(&mut self, spill: &Spill, had: &mut Had, live: &mut BTreeSet<u64>) -> Result<(), Error> {
        for (first, pages) in self.extents(spill)? {
            live.extend(first..first + pages);
            if spill.head {
                Self::keep(had, (first, pages));
            }
        }
        had.carried.insert(spill.page.get());
        Ok(())
    }

    /// Say that the pages of a run from its first on are kept, as many as the most anything keeps of it.
    fn keep(had: &mut Had, (first, pages): Extent) {
        let kept = had.runs.entry(first).or_insert(0);
        *kept = (*kept).max(pages);
    }

    /// What a commit stops using of a subtree the commit before it has. A page the write still has as a page is
    /// used, with all under it. A page the write read into memory is written again somewhere else, so it is no
    /// longer used, nor what it spilled but for a value carried on, and each of its children is asked the same. And a page the write
    /// neither has nor read went with everything under it: it is `dropped`, and nothing of it is read here.
    fn leaves(&mut self, child: &Child, level: u8, had: &Had, left: &mut Left) -> Result<(), Error> {
        let page = child.page.get();
        if had.kept.contains(&page) {
            return Ok(());
        }
        if !had.read.contains(&page) {
            left.dropped.push((*child, level));
            return Ok(());
        }
        let (spills, children) = self.parts(child, level)?;
        left.freed.push((page, 1));
        for spill in spills.iter().filter(|spill| !had.carried.contains(&spill.page.get())) {
            // Of a value appended to, the runs it keeps stay, and of the last of them, all but the page it copied.
            for (first, pages) in self.extents(spill)? {
                let kept = had.runs.get(&first).copied().unwrap_or(0).min(pages);
                if kept < pages {
                    left.freed.push((first + kept, pages - kept));
                }
            }
        }
        for child in &children {
            self.leaves(child, level - 1, had, left)?;
        }
        Ok(())
    }

    /// Everything a write stops using of the commit it began from, the catalog as the write leaves it being
    /// `catalog`: the pages, and the subtrees that went whole.
    fn left(&mut self, write: &Write, catalog: &Node) -> Result<Left, Error> {
        let before = self.commits[self.commits.len() - 1];
        let mut had = Had {
            read: write.read.iter().copied().collect(),
            spilled: write.spilled.iter().copied().collect(),
            ..Had::default()
        };
        let mut left = Left::default();
        for tree in write.trees.values().flatten() {
            if let Some(root) = &tree.root {
                self.reached(root, tree.height, write.seq, &mut had, &mut left.live)?;
            }
        }
        Self::pages_of(catalog, &mut had);
        // A tree's pages are under one name in the commit before, whatever name the write has them under now.
        for name in write.trees.keys() {
            if let Some(Tree { root: Some(Node::Page(root)), height, .. }) = self.committed(before, name)? {
                self.leaves(&root, height, &had, &mut left)?;
            }
        }
        if let Some(root) = before.catalog {
            self.leaves(&root, before.height, &had, &mut left)?;
        }
        // A tree planted is had as a tree of the commit before is: what the write no longer reaches of it is left.
        for done in &write.done {
            if let Done::Plant { planted, .. } = done {
                self.leaves(&planted.root, planted.height, &had, &mut left)?;
            }
        }
        Ok(left)
    }

    /// Read some of what was dropped whole, and put each page read in the queue with what it spilled: its
    /// children are dropped in its place. A page that cannot be read now is left for another time.
    fn walk_dropped(&mut self) {
        for _ in 0..WALKS {
            let Some((commit, child, level)) = self.dropped.pop() else { break };
            let read = self.parts(&child, level).and_then(|(spills, children)| {
                let extents: Result<Vec<Vec<Extent>>, Error> = spills.iter().map(|spill| self.extents(spill)).collect();
                Ok((extents?, children))
            });
            let Ok((extents, children)) = read else {
                self.dropped.push((commit, child, level));
                self.put_off += 1;
                break;
            };
            self.space.queue(commit, (child.page.get(), 1));
            extents.into_iter().flatten().for_each(|run| self.space.queue(commit, run));
            self.dropped.extend(children.into_iter().map(|child| (commit, child, level - 1)));
        }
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

    /// Write rows as leaves, as many as they need, and say what each is to its parent. `fence` is the separator
    /// the parent has for the first.
    fn write_leaves(
        &mut self,
        rows: &[Row],
        fence: &[u8],
        seq: Seq,
        layout: Layout,
        last: bool,
    ) -> Result<Vec<(Bytes, Under)>, Error> {
        let size = self.store.page_size();
        let limits = Limits::of(size);
        let mut written = Vec::new();
        for (from, to, prefix) in leaf_cuts(rows.len(), |at| &rows[at], size, last) {
            // The shortest key that is past every key of the leaf before and not past any of this one.
            let separator = match from {
                0 => fence.to_vec(),
                _ => rows[from].0[..common(&rows[from - 1].0, &rows[from].0) + 1].to_vec(),
            };
            if self.plan.counting && !self.plan.whole {
                // How many pages there are is where the rows are cut and what of them lies in pages of its own: what
                // the leaf says of them is for writing it.
                for (key, value) in &rows[from..to] {
                    self.key_part(key, prefix, limits)?;
                    match value {
                        Value::Here(bytes) if bytes.len() > limits.value => _ = self.spill(bytes)?,
                        Value::Grown(grown) => _ = self.write_grown(grown, seq)?,
                        Value::Here(_) | Value::There(_) => {}
                    }
                }
                written.push((separator, Self::counted(self.place(1)?, seq)));
                #[cfg(debug_assertions)]
                {
                    self.plan.nodes += 1;
                }
                continue;
            }
            let mut page = vec![0; size];
            let (mut count, mut hash, mut summary) = (0, 0u128, Summary::NONE);
            let checksum = {
                let mut cells = Vec::with_capacity(to - from);
                for (key, value) in &rows[from..to] {
                    let key_part = self.key_part(key, prefix, limits)?;
                    let value_part = match value {
                        Value::Here(bytes) if bytes.len() <= limits.value => Part::whole(bytes),
                        Value::Here(bytes) => Part { here: &[], rest: Some(self.spill(bytes)?) },
                        // It stays where it lies.
                        Value::There(spill) => Part { here: &[], rest: Some(*spill) },
                        Value::Grown(grown) => Part { here: &[], rest: Some(self.write_grown(grown, seq)?) },
                    };
                    cells.push(Cell { key: key_part, value: value_part });
                    count += 1;
                    hash = hash.wrapping_add(value.lift(key));
                    // What a value is summed to does not change how many pages there are, and a count reads nothing
                    // for it.
                    if !self.plan.counting {
                        summary = summary.with(self.summary_of(layout, value)?);
                    }
                }
                let mut writer =
                    leaf::Writer::new(&mut page, seq, &rows[from].0[..prefix]).map_err(|_| Malformed::OverLimit)?;
                for cell in &cells {
                    writer.push(cell).map_err(|_| Malformed::OverLimit)?;
                }
                // Sealing it is summing it, once, by the system's sum as a read is: the sum its parent has is the one
                // the page carries. A count that builds the page whole is a check that asks the system for nothing,
                // and seals by the format's sum.
                if self.plan.counting {
                    writer.finish()
                } else {
                    let file = self.store.file();
                    writer.finish_by(|before, input| file.crc32c(before, input))
                }
            };
            debug_assert_eq!(page::checksum(&page), Ok(checksum), "a page is sealed with its sum");
            let number = self.place(1)?;
            #[cfg(debug_assertions)]
            {
                self.plan.nodes += 1;
                self.plan.laid_out += 1;
            }
            self.out(number, page);
            let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
            let child = Under { child, summary: summary.bytes(layout) };
            written.push((separator, child));
        }
        Ok(written)
    }

    /// What a page counted is to its parent: where it was placed, and that it holds something, as a page written does;
    /// and nothing else it would say of what it holds, which a count does not read. Its parent is counted by its
    /// separator alone.
    fn counted(page: PageNumber, seq: Seq) -> Under {
        let child = Child { page, checksum: 0, stamp: seq, interval: seq, count: 1, hash: [0; 16] };
        Under { child, summary: [0; catalog::SUMMARY] }
    }

    /// Write entries as branches, as many as they need, and say what each is to its parent.
    fn write_branches(
        &mut self,
        entries: &[(Bytes, Under)],
        seq: Seq,
        layout: Layout,
        last: bool,
    ) -> Result<Vec<(Bytes, Under)>, Error> {
        let wide = layout.summary();
        let size = self.store.page_size();
        let limits = Limits::of(size);
        let mut written = Vec::new();
        for (from, to, prefix) in branch_cuts(entries.len(), |at| &entries[at].0, wide, size, last) {
            if self.plan.counting && !self.plan.whole {
                for (separator, _) in &entries[from..to] {
                    self.key_part(separator, prefix, limits)?;
                }
                written.push((entries[from].0.clone(), Self::counted(self.place(1)?, seq)));
                #[cfg(debug_assertions)]
                {
                    self.plan.nodes += 1;
                }
                continue;
            }
            let mut page = vec![0; size];
            let (mut count, mut hash, mut summary) = (0u64, 0u128, Summary::NONE);
            let checksum = {
                let mut parts = Vec::with_capacity(to - from);
                for (separator, child) in &entries[from..to] {
                    parts.push(self.key_part(separator, prefix, limits)?);
                    count += child.count;
                    hash = hash.wrapping_add(u128::from_le_bytes(child.hash));
                    summary = summary.with(Summary::read(layout, &child.summary));
                }
                let mut writer = branch::Writer::new(&mut page, seq, &entries[from].0[..prefix], wide as u8)
                    .map_err(|_| Malformed::OverLimit)?;
                for (key, (_, child)) in parts.iter().zip(&entries[from..to]) {
                    let entry = branch::Entry { key: *key, child: child.child, summary: &child.summary[..wide] };
                    writer.push(&entry).map_err(|_| Malformed::OverLimit)?;
                }
                // Sealing it is summing it, once, by the system's sum as a read is: the sum its parent has is the one
                // the page carries. A count that builds the page whole is a check that asks the system for nothing,
                // and seals by the format's sum.
                if self.plan.counting {
                    writer.finish()
                } else {
                    let file = self.store.file();
                    writer.finish_by(|before, input| file.crc32c(before, input))
                }
            };
            debug_assert_eq!(page::checksum(&page), Ok(checksum), "a page is sealed with its sum");
            let number = self.place(1)?;
            #[cfg(debug_assertions)]
            {
                self.plan.nodes += 1;
                self.plan.laid_out += 1;
            }
            self.out(number, page);
            let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
            written.push((entries[from].0.clone(), Under { child, summary: summary.bytes(layout) }));
        }
        Ok(written)
    }

    /// What a branch in memory comes to a level down: what each of its children is to it, once written.
    fn write_below(
        &mut self,
        entries: &[(Bytes, Node)],
        fence: &[u8],
        seq: Seq,
        layout: Layout,
        last: bool,
    ) -> Result<Vec<(Bytes, Under)>, Error> {
        let mut below: Vec<(Bytes, Under)> = Vec::new();
        // Whether a child that held nothing came first: the keys it covered fall to the next written.
        let mut emptied_first = false;
        for (at, (separator, child)) in entries.iter().enumerate() {
            // The first thing written is under the fence, whatever separator its entry had: what was first may
            // hold nothing now.
            let fence = if below.is_empty() { fence } else { separator.as_slice() };
            let last = last && at + 1 == entries.len();
            let written = self.write_out(child, fence, seq, layout, last)?;
            if written.is_empty() {
                // It holds nothing and goes: the keys it covered are the entry's before it now, or the next's if it
                // was first, and that entry's interval moves, though its page may not be written.
                match below.last_mut() {
                    Some((_, under)) => under.child.interval = seq,
                    None => emptied_first = true,
                }
                continue;
            }
            let from = below.len();
            below.extend(written);
            if emptied_first {
                below[from].1.child.interval = seq;
                emptied_first = false;
            }
        }
        Ok(below)
    }

    /// Write what of a node is in memory, the lowest first, and say what it is to its parent: nothing, if it
    /// holds nothing; more than one thing, if it needed more than one page. What it says is of pages at the
    /// node's own level: a branch left with one child is written as a branch of one.
    ///
    /// `last` is whether nothing of the tree comes after the node. What needs more than one page is cut so
    /// that its last two pages are as full as each other, except at the end of the tree, where each page is
    /// filled and what is left over starts the next: rows put in order then fill their leaves, and rows put
    /// anywhere leave no page nearly empty beside a full one.
    fn write_out(
        &mut self,
        node: &Node,
        fence: &[u8],
        seq: Seq,
        layout: Layout,
        last: bool,
    ) -> Result<Vec<(Bytes, Under)>, Error> {
        let (written, read) = match node {
            Node::Page(child) => return Ok(vec![(fence.to_vec(), *child)]),
            Node::Leaf(rows, read) => (self.write_leaves(rows, fence, seq, layout, last)?, read),
            Node::Branch(entries, read) => {
                let below = self.write_below(entries, fence, seq, layout, last)?;
                (if below.is_empty() { below } else { self.write_branches(&below, seq, layout, last)? }, read)
            }
        };
        Ok(Self::kept(written, read))
    }

    /// A node written as one page over the keys it covered when it was read keeps the interval its parent's entry had
    /// for it: its page is written again, and its keys have not moved. As more than one its keys moved, and each page
    /// has the commit's; but for a node others were joined to, each page takes the newest interval of the parts whose
    /// keys it covers, the commit's if any of them has none (`stamps.rs`, `a_join_takes_the_newer`): a join moves no
    /// key from one child to another, so what each part's interval said of its keys is said of them still, and over
    /// exactly one part's keys that is the part's own (`a_join_cut_where_it_met_keeps`).
    fn kept(mut written: Vec<(Bytes, Under)>, read: &Read) -> Vec<(Bytes, Under)> {
        if let ([(_, under)], Some(interval)) = (&mut written[..], read.interval) {
            under.child.interval = interval;
            return written;
        }
        let newest: Vec<Option<Seq>> = (0..written.len())
            .map(|at| {
                // Each covers from its separator to where the next begins. The first page's and the first part's is
                // where the node begins, or no key, and every other begins after it.
                let page = (&written[at].0, written.get(at + 1).map(|(begins, _)| begins));
                let mut parts =
                    read.parts.iter().enumerate().filter(|&(nth, (from, _))| {
                        meets(page, (from, read.parts.get(nth + 1).map(|(begins, _)| begins)))
                    });
                parts
                    .try_fold(None, |newest: Option<Seq>, (_, (_, interval))| interval.map(|it| newest.max(Some(it))))
                    .flatten()
            })
            .collect();
        for ((_, under), newest) in written.iter_mut().zip(newest) {
            if let Some(newest) = newest {
                under.child.interval = newest;
            }
        }
        written
    }

    /// Join what a write has left small to what is beside it, in every tree it has touched.
    fn join(&mut self, write: &mut Write) -> Result<(), Error> {
        for tree in write.trees.values_mut().flatten() {
            if let Some(root) = &mut tree.root {
                self.settle(root, tree.height, tree.layout.summary(), true)?;
                self.refence(root, tree.height, true)?;
            }
        }
        Ok(())
    }

    /// Read into memory each branch kept as a page that comes first under its parent once all before it hold nothing,
    /// under every branch in memory. Its first separator is its fence, the separator its parent holds for it, and that
    /// is now its parent's own fence: it is written again to hold it.
    ///
    /// Under a `root` that is left one child that holds anything, the root gives way to it, and it to its own while it
    /// has one ([`Db::write_tree`]): what it gives way to is read to be written again only if it is a branch whose first
    /// separator is not the root's fence, which is of no bytes. One that gives way to a leaf is not written at all.
    ///
    /// And the first under a branch that was itself fenced anew, kept as a page, is read in too, and so on down: its
    /// first separator is its parent's, which has changed.
    fn refence(&mut self, node: &mut Node, level: u8, root: bool) -> Result<(), Error> {
        self.refence_if(node, level, root, false)
    }

    /// [`Db::refence`], of a node `fenced_anew` if its first separator is to change.
    fn refence_if(&mut self, node: &mut Node, level: u8, root: bool, fenced_anew: bool) -> Result<(), Error> {
        let Node::Branch(entries, _) = node else { return Ok(()) };
        if level < 3 {
            // What is under it is leaves, which hold no fence.
            return Ok(());
        }
        let mut holding = entries.iter().enumerate().filter(|(_, (_, child))| !holds_nothing(child)).map(|(at, _)| at);
        let (first, alone) = (holding.next(), holding.next().is_none());
        if root && alone {
            let Some(first) = first else { return Ok(()) };
            if let Node::Page(under) = &entries[first].1 {
                let child = under.child;
                if !self.gives_way_fenced(child, level - 1)? {
                    Rc::make_mut(entries)[first].1 = self.load(&child, level - 1)?;
                }
            }
            let anew = first > 0 || fenced_anew;
            return self.refence_if(&mut Rc::make_mut(entries)[first].1, level - 1, true, anew);
        }
        if let Some(first) = first.filter(|first| *first > 0 || fenced_anew)
            && let Node::Page(under) = &entries[first].1
        {
            let child = under.child;
            Rc::make_mut(entries)[first].1 = self.load(&child, level - 1)?;
        }
        if entries.iter().any(|(_, child)| !matches!(child, Node::Page(_))) {
            for (at, (_, child)) in Rc::make_mut(entries).iter_mut().enumerate() {
                let anew = first == Some(at) && (at > 0 || fenced_anew);
                self.refence_if(child, level - 1, false, anew)?;
            }
        }
        Ok(())
    }

    /// Whether what a root gives way to, given way to in turn while it is a branch of one child that is a page, holds
    /// the root's fence: a leaf does, holding none, and a branch of more than one does if its first separator is of no
    /// bytes.
    fn gives_way_fenced(&mut self, mut child: Child, mut level: u8) -> Result<bool, Error> {
        while level > 1 {
            let Node::Branch(entries, _) = self.load(&child, level)? else { return Ok(true) };
            match entries.as_slice() {
                [(_, Node::Page(under))] => (child, level) = (under.child, level - 1),
                [(fence, _), ..] => return Ok(fence.is_empty()),
                [] => return Ok(true),
            }
        }
        Ok(true)
    }

    /// Join each small node under a branch in memory to the node before it, lowest level first: or the first
    /// to the one after it. A node is small that holds something and would fill less than half a page. The
    /// node it is joined to is read into memory if it is a page, and written again with it, as one page or as
    /// two that are as full as each other. The end of the tree is left as it is, to be put after.
    ///
    /// Half, and not less: with rows written over at random, joining under a half and cutting an overflow in
    /// halves held 9,600 rows in 260 pages and wrote 45 pages a commit; joining under a quarter, 309 and 46;
    /// and filling each page before starting the next, with either, 340 to 430 and 48 to 51.
    ///
    /// What is joined is one node, read from the pages of both. Nothing a read can see is changed: the rows
    /// are the same rows under the same branch, and the separator that was between them is gone with the entry.
    fn settle(&mut self, node: &mut Node, level: u8, wide: usize, last: bool) -> Result<(), Error> {
        let Node::Branch(entries, _) = node else { return Ok(()) };
        let size = self.store.page_size();
        let is_small = |child: &Node| (1..size / 2).contains(&weight(child, size, wide));
        // Only what is in memory is joined: a branch all of whose children are pages has nothing small in it
        // that this write made so.
        if level > 2 && entries.iter().any(|(_, child)| matches!(child, Node::Branch(..))) {
            let entries = Rc::make_mut(entries);
            let count = entries.len();
            for (at, (_, child)) in entries.iter_mut().enumerate() {
                self.settle(child, level - 1, wide, last && at + 1 == count)?;
            }
        }
        // Each node made by joins, by where it begins, and where what was joined into it met, in rows or written
        // entries from its start: looked at once the joining is done.
        // Whether its first part weighed nothing when it was passed over, a page unread or a node that held nothing,
        // is kept with it.
        let mut joined_at: Vec<(Bytes, Vec<usize>, bool)> = Vec::new();
        let mut at = 0;
        while at < entries.len() {
            let ends = last && at + 1 == entries.len();
            if entries.len() < 2 || ends || !is_small(&entries[at].1) {
                at += 1;
                continue;
            }
            let (into, from) = if at == 0 { (0, 1) } else { (at - 1, at) };
            // The two are read aside first: where the write would cut them back where they meet, nothing is joined,
            // and a page of the two stays a page, neither written again nor its parent's entry changed.
            let mut both = [Node::Leaf(Rc::default(), Read::default()), Node::Leaf(Rc::default(), Read::default())];
            for (aside, which) in both.iter_mut().zip([into, from]) {
                *aside = match &entries[which].1 {
                    Node::Page(child) => {
                        self.neighbours_read += 1;
                        self.load(child, level - 1)?
                    }
                    node => node.clone(),
                };
            }
            let joined_last = last && from + 1 == entries.len();
            let fences = (&entries[into].0, &entries[from].0);
            // Two that end the tree are cut filling the first, and are two only where the first is small: then
            // the even cut and the filling one both cut past where they meet, or neither cuts, so which the two
            // are weighed by does not change whether they are joined.
            debug_assert!(
                !joined_last || self.cuts_back(&both, fences, wide, true) == self.cuts_back(&both, fences, wide, false),
                "two at the end of the tree are cut back by one cut and not the other"
            );
            if !self.join_as_before && self.cuts_back(&both, fences, wide, joined_last) {
                at += 1;
                continue;
            }
            // What is shared with a mark is copied here, as it is where it is changed.
            let entries = Rc::make_mut(entries);
            let unweighed = cfg!(debug_assertions) && weight(&entries[into].1, size, wide) == 0;
            let [one, other] = both;
            (entries[into].1, entries[from].1) = (one, other);
            let (separator, joined) = entries.remove(from);
            let begins = entries[into].0.clone();
            if cfg!(debug_assertions) {
                let met = match &entries[into].1 {
                    Node::Leaf(rows, _) => rows.len(),
                    Node::Branch(under, _) => written(under).count(),
                    Node::Page(_) => 0,
                };
                // What was met in the one joined from, if joins made it, is met further along now.
                let later = joined_at.iter().position(|(key, ..)| *key == separator).map(|at| joined_at.remove(at));
                // Joins go from the first entry on, so one made by joins is joined to the one before only if its
                // first part weighed nothing when it was passed over: one small would have been joined to the one
                // before first, and one in memory and not small would have kept the two from being small. A page
                // not read is weighed as nothing, and may be small once read.
                debug_assert!(
                    later.as_ref().is_none_or(|(.., unweighed)| *unweighed),
                    "what joins made is joined to the one before only when its first part was passed over unweighed"
                );
                let (mut boundaries, unweighed) = match joined_at.iter().position(|(key, ..)| *key == begins) {
                    Some(at) => {
                        let (_, boundaries, first) = joined_at.remove(at);
                        (boundaries, first)
                    }
                    None => (Vec::new(), unweighed),
                };
                boundaries.push(met);
                boundaries.extend(later.into_iter().flat_map(|(_, met, _)| met).map(|at| met + at));
                joined_at.push((begins.clone(), boundaries, unweighed));
            }
            // The two together cover keys neither covered alone, and with them whatever the other's interval said of
            // keys its children came to cover unwritten: a page written over keys of both takes the newer of the two
            // intervals, and the commit's where either has none (`stamps.rs`, `a_join_moves_its_interval`,
            // `a_join_takes_the_newer`). Cut again where they met, each page keeps its own (`kept`).
            let parts = |read: &mut Read, also: &mut Read| {
                if read.parts.is_empty() {
                    read.parts.push((begins.clone(), read.interval));
                }
                // One joined to before was then `into`, never the first entry, and began where it begins now.
                if also.parts.is_empty() {
                    also.parts.push((separator.clone(), also.interval));
                }
                read.parts.append(&mut also.parts);
                read.interval = None;
            };
            match (&mut entries[into].1, joined) {
                (Node::Leaf(rows, read), Node::Leaf(mut more, mut also)) => {
                    Rc::make_mut(rows).append(Rc::make_mut(&mut more));
                    parts(read, &mut also);
                    read.pages.append(&mut also.pages);
                }
                (Node::Branch(under, read), Node::Branch(mut more, mut also)) => {
                    parts(read, &mut also);
                    let more = Rc::make_mut(&mut more);
                    // Its first separator was its fence, and is now a separator like the rest: the one its
                    // parent had for it.
                    if let Some(first) = more.first_mut() {
                        first.0 = separator;
                    }
                    Rc::make_mut(under).append(more);
                    read.pages.append(&mut also.pages);
                    // What was alone under the one may be small beside what is under the other.
                    let ends = last && into + 1 == entries.len();
                    self.settle(&mut entries[into].1, level - 1, wide, ends)?;
                }
                // Every node under a branch is at one level, so they are both leaves or both branches.
                _ => return Err(Error::NotTheTree(Malformed::Reserved)),
            }
            // What it was joined to is looked at next: the two together may be small still, as they are when
            // the one before held nothing.
            at = into;
        }
        // What joins made is never cut, as the write cuts it, at just the places where what was joined met: that
        // writes again the pages that were read. Looked at as each node finally stands, so what the skip above
        // foresaw is held to what is written.
        for (begins, met, _) in &joined_at {
            let Some(at) = entries.iter().position(|(key, _)| key == begins) else { continue };
            let ends = last && at + 1 == entries.len();
            let cut_back = self.cut_at(&entries[at].1, begins, wide, ends).is_some_and(|cut| cut == *met);
            self.joins_of_more += u64::from(met.len() > 1);
            if self.join_as_before {
                self.joins_cut_back += u64::from(cut_back);
            } else {
                assert!(!cut_back, "a join wrote again the pages it read");
            }
        }
        Ok(())
    }

    /// Where a node in memory is cut, as the write cuts it, between the pages it comes to: for each page after the
    /// first, the rows or written entries before it. `fence` is the separator its parent has for it, and `last`
    /// whether it ends the tree.
    fn cut_at(&self, node: &Node, fence: &Bytes, wide: usize, last: bool) -> Option<Vec<usize>> {
        let size = self.store.page_size();
        let cuts = match node {
            Node::Leaf(rows, _) => leaf_cuts(rows.len(), |at| &rows[at], size, last),
            Node::Branch(entries, _) => {
                let keys = fenced(entries, fence);
                branch_cuts(keys.len(), |at| keys[at], wide, size, last)
            }
            Node::Page(_) => return None,
        };
        Some(cuts.iter().skip(1).map(|&(from, _, _)| from).collect())
    }

    /// Whether two nodes side by side, joined and cut as the write cuts them, are cut where they meet: so a join of
    /// them would read one, and write both again, for the same two pages. `fences` are the separators their parent
    /// has for each, the first of which the two would have together, and `last` whether they would end the tree.
    ///
    /// Of two leaves that is so exactly: the rows each would hold are the rows each holds. Of two branches it is
    /// weighed by the entries in memory that are written, as `weight` weighs them.
    fn cuts_back(&self, both: &[Node; 2], fences: (&Bytes, &Bytes), wide: usize, last: bool) -> bool {
        let size = self.store.page_size();
        match both {
            [Node::Leaf(rows, _), Node::Leaf(more, _)] => {
                let row = |at: usize| if at < rows.len() { &rows[at] } else { &more[at - rows.len()] };
                let cuts = leaf_cuts(rows.len() + more.len(), row, size, last);
                matches!(cuts[..], [_, (cut, _, _)] if cut == rows.len())
            }
            [Node::Branch(one, _), Node::Branch(other, _)] => {
                let keys: Vec<&[u8]> = fenced(one, fences.0).into_iter().chain(fenced(other, fences.1)).collect();
                let one = written(one).count();
                matches!(branch_cuts(keys.len(), |at| keys[at], wide, size, last)[..], [_, (cut, _, _)] if cut == one)
            }
            _ => false,
        }
    }

    /// Write a tree, and say what its root is, how many levels it has, and whether its root gave way to what was
    /// under it: nothing and none if it holds nothing. A root that gave way covers keys its other entries covered,
    /// which its own entries do not say they came to (the model of stamps, `stamps.rs`), whether this commit wrote
    /// its page or not.
    fn write_tree(
        &mut self,
        root: &Node,
        height: u8,
        seq: Seq,
        layout: Layout,
    ) -> Result<(Option<Under>, u8, bool), Error> {
        // A root that is a branch is written as what is under it, so that one left with a single child gives way
        // to the child, and that one to its own, down to a root with more than one or to a leaf.
        let (mut top, mut level) = match root {
            Node::Branch(entries, _) => (self.write_below(entries, &[], seq, layout, true)?, height - 1),
            root => (self.write_out(root, &[], seq, layout, true)?, height),
        };
        // One child of a branch is all that is left of it: the root gave way to it.
        let mut gave_way = matches!(root, Node::Branch(..)) && top.len() == 1;
        // Counting, nothing was written to be read, and what gives way was counted: no page is written here.
        while top.len() == 1 && level > 1 && matches!(root, Node::Branch(..)) && !self.plan.counting {
            let over = top[0].1;
            // A page this build laid out is kept until the build ends: what it kept is written now, so that the one
            // to be read is read from the file as any page is. Every page kept is placed and whole. A root gives way
            // rarely, so the run is cut in two only then.
            if self.plan.pages.contains_key(&over.page.get()) {
                let pages = core::mem::take(&mut self.plan.pages);
                self.put_out(pages)?;
            }
            let Node::Branch(entries, _) = self.load(&over, level)? else { break };
            if entries.len() != 1 {
                break;
            }
            let Some((_, Node::Page(child))) = entries.first().cloned() else { break };
            // The page that gave way is used by nothing now: one this commit wrote is free once the commit is
            // made, and one it did not write is what the commit before reads, and waits. Its one separator is
            // the tree's fence, which is no bytes and spills nowhere.
            let gone = (over.page.get(), 1);
            if over.stamp == seq {
                self.plan.unused.push(gone)
            } else {
                self.plan.passed.push(gone)
            }
            (top, level, gave_way) = (vec![(Vec::new(), child)], level - 1, true);
        }
        while top.len() > 1 {
            top = self.write_branches(&top, seq, layout, true)?;
            level = level.checked_add(1).ok_or(Error::TooDeep)?;
        }
        Ok(match top.pop() {
            Some((_, child)) => (Some(child), level, gave_way),
            None => (None, 0, false),
        })
    }

    /// Commit the write that is open, and say the commit's number.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TooDeep`]; and what the page store can answer, with the write then as it
    /// was, to be committed again or given up.
    ///
    /// # What a commit may put off
    ///
    /// Once the commit is made it reads some of what earlier commits dropped whole, to put those pages in the
    /// queue. That is the one read whose refusal is not answered: the commit is made and says so, the subtree
    /// stays in [`Db::dropped`] with its pages waiting under it, the next commit reads it, and [`Db::put_off`]
    /// is one more. No other call the system refuses is passed over.
    pub fn commit(&mut self) -> Result<u64, Error> {
        let mut write = self.write.take().ok_or(Error::NoWrite)?;
        // Joining changes where rows lie in memory and nothing a read can see: stopped part-way, the write is
        // what it was to every read.
        let committed = self.join(&mut write).and_then(|()| self.commit_of(&write));
        if committed.is_err() {
            self.write = Some(write);
        }
        committed
    }

    /// Make a commit of a write, and free what it stops using.
    ///
    /// Its pages are counted, then what it stops using is found, then it is given runs for as many pages as
    /// were counted, and then it is written. Everything before the writing reads and changes nothing, and a
    /// writing that fails leaves every run it took free, which they were: nothing that is read has a page in
    /// them.
    fn commit_of(&mut self, write: &Write) -> Result<u64, Error> {
        // What is linked is the commit's from here, wherever it lies; refused, the commit leaves it as it found it.
        #[cfg(debug_assertions)]
        let was = self.space.clone();
        let end = self.store.end();
        self.space.mark();
        let committed = self.claim_links(write).and_then(|()| self.commit_claimed(write));
        if committed.is_err() {
            self.space.back();
            #[cfg(debug_assertions)]
            assert_eq!(self.space, was, "a refused commit leaves the space as it found it");
            own(&mut self.store)?.given_out(end)?;
        } else {
            self.space.keep();
        }
        committed
    }

    fn commit_claimed(&mut self, write: &Write) -> Result<u64, Error> {
        // Free what the commits up to the newest stopped using, before this one takes its pages. What this one
        // stops using is read by the newest, which is what every reader and every other writer knows of until
        // this one is published, and whose writer may die before it is: it waits for the next commit.
        // What it takes is given back, if it is refused, by going back to the space as it was: a caller that has not
        // marked it would leave those pages taken by nothing.
        debug_assert!(self.space.is_marked(), "a commit is made with the space marked, to go back to if it is refused");
        let newest = self.commits[self.commits.len() - 1].seq;
        self.reclaim_before(newest);
        // What was dropped, for a commit refused at its last step to leave as it found it. The space and the end of
        // the file a refused commit leaves as they were before it is put back by `Db::commit_of`, its only caller.
        let was = self.dropped.clone();
        self.plan = Plan { counting: true, ..Plan::default() };
        let counted = self.build(write);
        let plan = core::mem::take(&mut self.plan);
        #[cfg(debug_assertions)]
        let nodes = laid_out_by_the_cuts(&plan);
        let Plan { count: singles, values, .. } = plan;
        let (_, _, catalog) = counted?;
        // The count the one from the cuts is held to: every page built whole and counted. It is a check, and looks
        // without acting: it runs with the store kept quiet, so it asks the system for nothing and moves nothing of
        // what is kept, and a commit it would need the file for is not compared.
        #[cfg(debug_assertions)]
        let mut whole_refused = None;
        #[cfg(debug_assertions)]
        if self.wholes.on {
            let quiet = self.store.quiet();
            self.plan = Plan { counting: true, whole: true, ..Plan::default() };
            let built = self.build(write);
            let Plan { count, values: mut whole, nodes: built_whole, laid_out, .. } = core::mem::take(&mut self.plan);
            drop(quiet);
            match built {
                Ok(_) => {
                    assert_eq!(
                        (built_whole, laid_out),
                        (nodes, nodes),
                        "the whole count lays out every leaf and branch"
                    );
                    let mut cut = values.clone();
                    cut.sort_unstable();
                    whole.sort_unstable();
                    assert_eq!((singles, cut), (count, whole), "pages counted from their cuts are those built");
                    self.wholes.compared += 1;
                }
                Err(Error::Store(store::Error::Quiet)) => self.wholes.skipped += 1,
                // What only building a page finds, a cell that is not to be laid out: the pass that writes is to be
                // refused it as well, which is held once it has been.
                Err(refused) => {
                    // A store kept quiet answers nothing else the count from the cuts did not meet first.
                    assert!(
                        !matches!(refused, Error::Store(_)),
                        "the whole count is refused by the store: {refused:?}"
                    );
                    whole_refused = Some(refused);
                }
            }
        }
        let Left { freed, dropped, live } = self.left(write, &catalog)?;
        // What it linked and then took away, put over or dropped is free at once: nothing ever read it.
        let size = self.store.page_size() as u64;
        for done in &write.done {
            if let Done::Link { value, .. } = done
                && !live.contains(&value.page.get())
            {
                self.space.give((value.page.get(), value.len.div_ceil(size)));
            }
        }
        let (runs, kept) = self.runs(singles, &values)?;
        #[cfg(debug_assertions)]
        let counted = singles + values.iter().sum::<u64>();
        self.plan = Plan { runs, kept, ..Plan::default() };
        let built = self.build(write);
        let mut plan = core::mem::take(&mut self.plan);
        let pages = core::mem::take(&mut plan.pages);
        let built = built.and_then(|built| self.put_out(pages).map(|()| built));
        #[cfg(debug_assertions)]
        if let Some(whole) = whole_refused {
            assert_eq!(built.as_ref().err(), Some(&whole), "what the whole count is refused, the pass that writes is");
        }
        let (catalog, height, _) = match built {
            Ok(built) => {
                #[cfg(debug_assertions)]
                {
                    // Every page counted is placed. A root that gives way is placed and then given back as unused.
                    assert_eq!(plan.placed, counted, "what is written is the pages counted");
                    laid_out_once(&plan, nodes);
                }
                built
            }
            // What it took is given back by going back to the space as it was before the commit (`Db::commit_of`).
            Err(refused) => return Err(refused),
        };
        let number = key(write.seq);
        plan.runs.into_iter().chain(plan.kept).chain(plan.unused).for_each(|run| self.space.give(run));
        freed
            .into_iter()
            .chain(plan.passed)
            .chain(write.passed.iter().copied())
            .for_each(|run| self.space.queue(number, run));
        // What the write spilled and no longer reaches was never known to anyone else: it is free now. So is what it
        // took of its own and names in no plant or link; what a plant names is had as a tree of the commit before is,
        // and what a link names and no longer reaches was given back above.
        write.spilled.iter().filter(|page| !live.contains(page)).for_each(|page| self.space.give((*page, 1)));
        unnamed(write, size).into_iter().for_each(|extent| self.space.give(extent));
        self.dropped.extend(dropped.into_iter().map(|(child, level)| (number, child, level)));
        // What is read of what was dropped waits under the commit that dropped it, which may be one nothing holds.
        self.walk_dropped();
        self.reclaim_before(newest);
        let written = match self.write_space(write.seq, number) {
            Ok(written) => written,
            Err(refused) => {
                // Nothing the commit wrote is reached, and what it dropped is not dropped. `Db::commit_of` puts the
                // space and the end of the file back as they were.
                self.dropped = was;
                return Err(refused);
            }
        };
        self.commits.push(Commit { seq: write.seq, catalog, height, space: Some(written) });
        Ok(self.newest())
    }

    /// Take out of what is held out the pages of each value a write links, and of each tree it plants: they are the
    /// tree's.
    fn claim_links(&mut self, write: &Write) -> Result<(), Error> {
        let size = self.store.page_size() as u64;
        for done in &write.done {
            // It is held out, as a lease or as named by a record ahead, which put the end past it.
            match done {
                Done::Link { value, .. } => self.space.claim((value.page.get(), value.len.div_ceil(size))),
                Done::Plant { planted, .. } => planted.extents().for_each(|extent| self.space.claim(extent)),
                _ => {}
            }
        }
        Ok(())
    }

    /// Where a commit's free space is written: none for the database before anything was committed.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn space_of(&self, at: At) -> Result<Option<Spill>, Error> {
        Ok(self.commit_at(at)?.space)
    }

    /// Write the trees of a write and the catalog that names them, and say the catalog's root, how many levels
    /// it has, and the catalog as it was in memory before it was written.
    fn build(&mut self, write: &Write) -> Result<(Option<Under>, u8, Node), Error> {
        let before = self.commits[self.commits.len() - 1];
        let seq = write.seq;
        let mut catalog = before.catalog.map(Node::Page).unwrap_or(Node::Leaf(Rc::default(), Read::default()));
        let height = before.height.max(1);
        for (name, tree) in &write.trees {
            let Some(tree) = tree else {
                self.change(&mut catalog, height, name, None)?;
                continue;
            };
            let (root, levels, gave_way) = match &tree.root {
                Some(root) => self.write_tree(root, tree.height, seq, tree.layout)?,
                None => (None, 0, false),
            };
            let summary = root.map_or([0; catalog::SUMMARY], |root| root.summary);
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
            self.change(&mut catalog, height, name, Some(Value::Here(bytes[..len].to_vec())))?;
        }
        self.refence(&mut catalog, height, true)?;
        let (root, height, gave_way) = self.write_tree(&catalog, height, seq, Layout::default())?;
        // The catalog's root says, by its interval, the commit that last had it give way, as a tree's catalog entry
        // does by its swapped: a root written again over the names it covered keeps the one before's. A catalog
        // first written, or one whose interval was written as its stamp, is said changed by it, which is sound.
        let interval = match before.catalog {
            Some(was) if !gave_way => was.child.interval,
            _ => seq,
        };
        let root = root.map(|root| Under { child: Child { interval, ..root.child }, ..root });
        Ok((root, height, catalog))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Fault;

    /// A file in memory.
    #[derive(Default)]
    struct Memory(Vec<u8>);

    impl File for Memory {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            if let Some(fault) = Fault::past_the_end(at, into.len(), self.len()) {
                return Err(fault);
            }
            into.copy_from_slice(&self.0[at as usize..at as usize + into.len()]);
            Ok(())
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            if let Some(fault) = Fault::past_the_end(at, bytes.len(), self.len()) {
                return Err(fault);
            }
            self.0[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }

        fn grow(&mut self, len: u64) -> Result<(), Fault> {
            self.0.resize(self.0.len().max(len as usize), 0);
            Ok(())
        }

        fn sync(&mut self) -> Result<(), Fault> {
            Ok(())
        }
    }

    /// A file in memory that, once told to, keeps every write of more than a page with one byte of it changed.
    struct Garbling {
        file: Memory,
        armed: alloc::rc::Rc<core::cell::Cell<bool>>,
    }

    impl File for Garbling {
        fn len(&self) -> u64 {
            self.file.len()
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            self.file.copy_out(at, into)
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            let mut kept = bytes.to_vec();
            if self.armed.get() && kept.len() > 4096 {
                kept[100] ^= 1;
            }
            self.file.write(at, &kept)
        }

        fn grow(&mut self, len: u64) -> Result<(), Fault> {
            self.file.grow(len)
        }

        fn sync(&mut self) -> Result<(), Fault> {
            self.file.sync()
        }
    }

    /// A value too long for a record is read back once it is synced: one the file did not keep as it was written is
    /// refused, and nothing of it is linked.
    #[test]
    fn a_long_value_the_file_did_not_keep_is_refused() {
        let armed = alloc::rc::Rc::new(core::cell::Cell::new(false));
        let file = Garbling { file: Memory::default(), armed: alloc::rc::Rc::clone(&armed) };
        let mut db = Db::create(file, 4096, *b"a database's own").expect("it is made");
        db.begin().expect("no write is open");
        db.put(b"t", b"short", b"v").expect("it is put");
        armed.set(true);
        assert_eq!(db.put(b"t", b"long", &vec![7; 2 << 20]), Err(Error::NotTheTree(Malformed::Reserved)));
        assert_eq!(db.get(At::Writing, b"t", b"long"), Ok(None));
    }

    /// A value too long for a record, put with no write open, is refused, and takes no page: the file does not grow.
    #[test]
    fn a_long_value_put_with_no_write_open_is_refused() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        let end = db.store.end();
        assert_eq!(db.put(b"t", b"long", &vec![7; 2 << 20]), Err(Error::NoWrite));
        assert_eq!(db.store.end(), end);
    }

    /// Bytes appended a record's worth at a time leave no mark of their own: the next mark is numbered as if none were
    /// set.
    #[test]
    fn bytes_appended_a_record_s_worth_at_a_time_leave_no_mark() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("no write is open");
        assert_eq!(db.append(b"t", b"k", &vec![7; 3 << 20]), Ok(false));
        assert_eq!(db.savepoint(), Ok(1));
    }

    /// Bytes appended under a key no record holds with nothing beside it are appended whole, as under any key.
    #[test]
    fn bytes_appended_under_a_key_no_record_holds_are_appended() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("no write is open");
        let key = vec![1; Record::OPS];
        assert_eq!(db.append(b"t", &key, b"bytes"), Ok(false));
        assert_eq!(db.get(At::Writing, b"t", &key), Ok(Some(b"bytes".to_vec())));
    }

    /// The entries of a root that is a branch, read from the file, and the level under it.
    fn entries_of<F: File>(db: &mut Db<F>, root: &Child, height: u8) -> (Vec<(Bytes, Node)>, u8) {
        let Node::Branch(entries, _) = db.load(root, height).expect("it is read") else { panic!("it is a branch") };
        (entries.to_vec(), height - 1)
    }

    /// The entries of the root of the newest commit's tree `t`, and the level under it.
    fn root_entries(db: &mut Db<Memory>) -> (Vec<(Bytes, Node)>, u8) {
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        let Some(Node::Page(root)) = tree.root else { panic!("a tree committed is a page") };
        entries_of(db, &root.child, tree.height)
    }

    /// The entries of the root of the newest commit's catalog, and the level under it.
    fn catalog_entries(db: &mut Db<Memory>) -> (Vec<(Bytes, Node)>, u8) {
        let newest = db.commits[db.commits.len() - 1];
        let root = newest.catalog.expect("there is a catalog");
        entries_of(db, &root.child, newest.height)
    }

    /// Whether the first child of a root's entries, a branch, has for its first separator the one its parent holds.
    fn fenced(db: &mut Db<Memory>, (entries, level): (Vec<(Bytes, Node)>, u8)) -> bool {
        let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
        let (under, _) = entries_of(db, &first.child, level);
        under[0].0 == entries[0].0
    }

    /// A tree of three levels or more, of keys 0 to 2000, and the separator of its root's second entry.
    ///
    /// The tests built on a tree this size, or on the taller ones below, are not run under Miri, each of them one to
    /// several hours there. What Miri looks at is unsafe code, and the kernel and the format hold none: under these
    /// tests it is the standard library's, under the same calls the tests of smaller trees make.
    fn three_levels() -> (Db<Memory>, Bytes) {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..2000_u32 {
            db.put(b"t", &key.to_be_bytes(), &[7; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let (entries, level) = root_entries(&mut db);
        assert!(level >= 2 && entries.len() > 2, "a tree of three levels or more");
        (db, entries[1].0.clone())
    }

    /// Delete, a key at a time, every key of `t` before `second`: all that is under its root's first entry.
    fn delete_the_first(db: &mut Db<Memory>, second: &[u8]) {
        for key in (0..2000_u32).map(u32::to_be_bytes).take_while(|key| key[..] < *second) {
            assert_eq!(db.delete(b"t", &key), Ok(true));
        }
    }

    /// A range delete that cuts out a branch whole, beside a branch the same write changed and so has in memory: the
    /// one beside it comes to cover the keys cut, and its last child, kept as it lies, covers them now. The keys cut
    /// have changed, though neither page says so.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_cut_out_beside_one_in_memory_has_changed_its_keys() {
        let (mut db, second) = three_levels();
        let (entries, _) = root_entries(&mut db);
        assert!(entries.len() > 3, "a root of four entries or more");
        let third = entries[2].0.clone();
        let since = db.commits[db.commits.len() - 1].seq;
        db.begin().expect("it begins");
        db.put(b"t", &0_u32.to_be_bytes(), &[9; 1000]).expect("it is put");
        let cut = (Bound::Included(second.clone()), Bound::Excluded(third.clone()));
        assert!(db.delete_range(b"t", &cut).expect("it is deleted") > 0);
        db.commit().expect("it is committed");
        for key in (0..2000_u32).map(u32::to_be_bytes).filter(|key| key[..] >= second[..] && key[..] < third[..]) {
            let one = (Bound::Included(key.to_vec()), Bound::Included(key.to_vec()));
            assert_eq!(db.changed_since(At::Newest, b"t", &one, since), Ok(true), "{key:?}");
        }
    }

    /// A branch that took the keys of one cut out beside it, its interval moving and its last child kept as it lies,
    /// then made small and joined as one page into the branch before it: the page covers what both covered, and the
    /// keys cut have changed, which the interval of the branch joined into does not say.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_that_took_a_neighbour_s_keys_joined_as_one_page_has_changed_them() {
        let (mut db, _) = three_levels();
        let (entries, _) = root_entries(&mut db);
        assert!(entries.len() > 3, "a root of four entries or more");
        let at = |nth: usize| u32::from_be_bytes(entries[nth].0[..].try_into().expect("a key is four bytes"));
        let (second, third, fourth) = (at(1), at(2), at(3));
        let range = |from: u32, to: u32| {
            (Bound::Included(from.to_be_bytes().to_vec()), Bound::Excluded(to.to_be_bytes().to_vec()))
        };
        let since = db.commits[db.commits.len() - 1].seq;
        // The third entry cut out whole: the second takes its keys.
        db.begin().expect("it begins");
        assert!(db.delete_range(b"t", &range(third, fourth)).expect("it is deleted") > 0);
        db.commit().expect("it is committed");
        // The first two made small, the second's last leaves kept as they lie: joined, as one page.
        db.begin().expect("it begins");
        assert!(db.delete_range(b"t", &range(60, second - 60)).expect("it is deleted") > 0);
        assert!(db.delete_range(b"t", &range(second + 60, third - 60)).expect("it is deleted") > 0);
        db.commit().expect("it is committed");
        let (now, _) = root_entries(&mut db);
        assert_eq!(now[1].0[..], fourth.to_be_bytes(), "the first two are one page, which covers what the third did");
        for key in third..fourth {
            let one = (Bound::Included(key.to_be_bytes().to_vec()), Bound::Included(key.to_be_bytes().to_vec()));
            assert_eq!(db.changed_since(At::Newest, b"t", &one, since), Ok(true), "{key}");
        }
    }

    /// What a node joined of `parts` is written as, as `kept` gives it: a page for each of `cuts`, each beginning at
    /// its key, with the commit's interval, 9.
    fn kept_of(parts: &[(&[u8], Option<u32>)], cuts: &[&[u8]]) -> Vec<u32> {
        let child = |page| Child {
            page: PageNumber::new(page).expect("not zero"),
            checksum: 0,
            stamp: Seq::new(1, 9),
            interval: Seq::new(1, 9),
            count: 1,
            hash: [0; 16],
        };
        let written = (1..)
            .zip(cuts)
            .map(|(page, begins)| (Bytes::from(*begins), Under { child: child(page), summary: [0; catalog::SUMMARY] }));
        let parts = parts.iter().map(|(begins, interval)| (Bytes::from(*begins), interval.map(|at| Seq::new(1, at))));
        let read = Read { pages: Vec::new(), interval: None, parts: parts.collect() };
        Db::<Memory>::kept(written.collect(), &read).iter().map(|(_, under)| under.child.interval.place()).collect()
    }

    /// A node others were joined to, written as pages: each takes the newest interval of the parts whose keys it
    /// covers, over exactly one's that one's, and the commit's where one of them came to cover keys another covered
    /// and has none.
    #[test]
    fn a_join_written_again_takes_the_newest_interval_of_the_parts_each_page_covers() {
        let two = [(&b""[..], Some(3)), (b"m", Some(5))];
        assert_eq!(kept_of(&two, &[b""]), [5], "as one page");
        assert_eq!(kept_of(&two, &[b"", b"m"]), [3, 5], "cut where they met");
        assert_eq!(kept_of(&two, &[b"", b"f"]), [3, 5], "cut before");
        assert_eq!(kept_of(&two, &[b"", b"t"]), [5, 5], "cut after");
        assert_eq!(kept_of(&[(b"", Some(5)), (b"m", Some(3))], &[b"", b"t"]), [5, 3], "the newer first, cut after");
        assert_eq!(kept_of(&[(b"", Some(3)), (b"m", None)], &[b"", b"m"]), [3, 9], "one with none, where they met");
        assert_eq!(kept_of(&[(b"", Some(3)), (b"m", None)], &[b""]), [9], "one with none, as one page");
        let three = [(&b""[..], Some(3)), (b"h", Some(5)), (b"p", Some(7))];
        assert_eq!(kept_of(&three, &[b"", b"h", b"p"]), [3, 5, 7], "where each met");
        assert_eq!(kept_of(&three, &[b"", b"p"]), [5, 7], "the first two together");
        assert_eq!(kept_of(&three, &[b"", b"h"]), [3, 7], "the last two together");
        assert_eq!(kept_of(&three, &[b"", b"d", b"p"]), [3, 5, 7], "the first two cut elsewhere");
        assert_eq!(kept_of(&three, &[b"", b"h", b"k"]), [3, 5, 7], "the last two cut elsewhere");
        let between = [(&b""[..], Some(3)), (b"h", None), (b"p", Some(7))];
        assert_eq!(kept_of(&between, &[b"", b"d", b"q"]), [3, 9, 7], "one with none between");
    }

    /// A file in memory that, once told to, refuses every write and every growth.
    struct Refusing {
        file: Memory,
        armed: Rc<core::cell::Cell<bool>>,
    }

    impl File for Refusing {
        fn len(&self) -> u64 {
            self.file.len()
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            self.file.copy_out(at, into)
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            if self.armed.get() {
                return Err(Fault::Io(5));
            }
            self.file.write(at, bytes)
        }

        fn grow(&mut self, len: u64) -> Result<(), Fault> {
            if self.armed.get() {
                return Err(Fault::Io(5));
            }
            self.file.grow(len)
        }

        fn sync(&mut self) -> Result<(), Fault> {
            self.file.sync()
        }
    }

    /// A commit refused after it joined, the write going on: the first two of the root's entries made small and
    /// joined, then the third cut out whole beside them, and committed. The joined node comes to cover the keys cut,
    /// under its last child as it lies, and is written again cut where the two met: the keys cut have changed, though
    /// the interval the second had says not, and the first's keys, which the cut did not reach, have not.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_join_a_refused_commit_left_has_changed_the_keys_of_one_cut_out_beside_it() {
        let armed = Rc::new(core::cell::Cell::new(false));
        let file = Refusing { file: Memory::default(), armed: armed.clone() };
        let mut db = Db::create(file, 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..2000_u32 {
            db.put(b"t", &key.to_be_bytes(), &[7; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        let Some(Node::Page(root)) = tree.root else { panic!("a tree committed is a page") };
        let (entries, _) = entries_of(&mut db, &root.child, tree.height);
        let at = |nth: usize| u32::from_be_bytes(entries[nth].0[..].try_into().expect("a key is four bytes"));
        let (second, third, fourth) = (at(1), at(2), at(3));
        // Where the two are cut where they met depends on what is left of each, found by a search over both: a
        // tree of another shape is another case.
        assert_eq!((second, third, fourth), (276, 560, 844), "the shape the case was found in");
        let range = |from: u32, to: u32| {
            (Bound::Included(from.to_be_bytes().to_vec()), Bound::Excluded(to.to_be_bytes().to_vec()))
        };
        db.begin().expect("it begins");
        assert!(db.delete_range(b"t", &range(141, second)).expect("it is deleted") > 0);
        assert!(db.delete_range(b"t", &range(second, second + 144)).expect("it is deleted") > 0);
        armed.set(true);
        assert!(db.commit().is_err(), "the commit is refused, after it joined");
        armed.set(false);
        assert!(db.delete_range(b"t", &range(third, fourth)).expect("it is deleted") > 0);
        db.commit().expect("it is committed");
        for key in third..fourth {
            let one = (Bound::Included(key.to_be_bytes().to_vec()), Bound::Included(key.to_be_bytes().to_vec()));
            assert_eq!(db.changed_since(At::Newest, b"t", &one, newest.seq), Ok(true), "{key}");
        }
        // Only the part they came to has its interval cleared: the first part, which the cut did not reach, keeps its
        // own, and most of its keys are answered unchanged once it is written again as a page of its own. Clearing
        // every part's answers them changed; clearing none, or the other part's, answers the cut keys unchanged.
        let mut kept = |key: u32| {
            let one = (Bound::Included(key.to_be_bytes().to_vec()), Bound::Included(key.to_be_bytes().to_vec()));
            db.changed_since(At::Newest, b"t", &one, newest.seq)
        };
        let unchanged = (0..141).filter(|key| kept(*key) == Ok(false)).count();
        assert!(unchanged > 100, "{unchanged} of 141 kept their interval");
    }

    /// A commit refused after it joined, the write going on: the root's third entry made small and joined into the
    /// second, the second's part then made small too, and the first entry cut out whole before them, and committed.
    /// The joined node comes to cover the keys cut, under its first part, and is written again cut where the two met:
    /// the keys cut have changed, and the third's keys, which the cut did not reach, have not.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_join_a_refused_commit_left_has_changed_the_keys_of_the_first_entry_cut_out_before_it() {
        let armed = Rc::new(core::cell::Cell::new(false));
        let file = Refusing { file: Memory::default(), armed: armed.clone() };
        let mut db = Db::create(file, 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..2000_u32 {
            db.put(b"t", &key.to_be_bytes(), &[7; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        let Some(Node::Page(root)) = tree.root else { panic!("a tree committed is a page") };
        let (entries, _) = entries_of(&mut db, &root.child, tree.height);
        let at = |nth: usize| u32::from_be_bytes(entries[nth].0[..].try_into().expect("a key is four bytes"));
        let (second, third, fourth) = (at(1), at(2), at(3));
        // The third is joined into the second only if the second is not small when the commit is refused, and they
        // are cut where they met only for what is left of each, found by a search over both: a tree of another shape
        // is another case.
        assert_eq!((second, third, fourth), (276, 560, 844), "the shape the case was found in");
        let range = |from: u32, to: u32| {
            (Bound::Included(from.to_be_bytes().to_vec()), Bound::Excluded(to.to_be_bytes().to_vec()))
        };
        db.begin().expect("it begins");
        assert!(db.delete_range(b"t", &range(third + 140, fourth)).expect("it is deleted") > 0);
        armed.set(true);
        assert!(db.commit().is_err(), "the commit is refused, after it joined");
        armed.set(false);
        assert!(db.delete_range(b"t", &range(second + 144, third)).expect("it is deleted") > 0);
        let first = (Bound::Unbounded, Bound::Excluded(second.to_be_bytes().to_vec()));
        assert!(db.delete_range(b"t", &first).expect("it is deleted") > 0);
        db.commit().expect("it is committed");
        let mut changed = |key: u32| {
            let one = (Bound::Included(key.to_be_bytes().to_vec()), Bound::Included(key.to_be_bytes().to_vec()));
            db.changed_since(At::Newest, b"t", &one, newest.seq)
        };
        for key in 0..second {
            assert_eq!(changed(key), Ok(true), "{key}");
        }
        // Only the part they came to has its interval cleared: the third's, which the cut did not reach, keeps its
        // own, and most of its keys are answered unchanged once it is written again as a page of its own. Clearing
        // the other part's answers them changed.
        let unchanged = (third..third + 140).filter(|key| changed(*key) == Ok(false)).count();
        assert!(unchanged > 100, "{unchanged} of 140 kept their interval");
    }

    /// How many keys of `three_levels` lie under its root's first entry, before `second`.
    fn under_first(second: &[u8]) -> u32 {
        (0..2000_u32).take_while(|key| key.to_be_bytes()[..] < *second).count() as u32
    }

    /// The keys under the root's first entry that `changed_since` says have changed since `since`, each asked alone.
    fn said_changed(db: &mut Db<Memory>, second: &[u8], since: Seq) -> Vec<u32> {
        (0..under_first(second))
            .filter(|key| {
                let key = key.to_be_bytes().to_vec();
                let one = (Bound::Included(key.clone()), Bound::Included(key));
                db.changed_since(At::Newest, b"t", &one, since).expect("it answers")
            })
            .collect()
    }

    /// A leaf of `three_levels` holds four rows, and the root's first entry covers hundreds.
    const TWO_LEAVES: usize = 8;

    /// A key put again writes its leaf, the branch over it and the root, and moves no entry's keys: no more than its
    /// leaf is said changed of all its root's entry covers, as every key there would be if an entry's interval moved
    /// whenever its page was written.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_key_put_again_changes_its_leaf_and_not_the_rest_of_its_entry() {
        let (mut db, second) = three_levels();
        let mid = under_first(&second) / 2;
        let since = db.commits[db.commits.len() - 1].seq;
        db.begin().expect("it begins");
        db.put(b"t", &mid.to_be_bytes(), &[9; 1000]).expect("it is put");
        db.commit().expect("it is committed");
        let said = said_changed(&mut db, &second, since);
        assert!(said.contains(&mid) && said.len() <= TWO_LEAVES, "{said:?}");
    }

    /// A leaf that splits moves the keys of its entry and of the one it makes: no more than its halves are said
    /// changed. Leaves beside it are emptied first, so that the branch over it has room and does not split too.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_leaf_that_splits_changes_its_halves_and_not_the_rest_of_its_entry() {
        let (mut db, second) = three_levels();
        let mid = under_first(&second) / 2;
        assert!(mid + 40 < under_first(&second), "room under the root's first entry");
        db.begin().expect("it begins");
        (mid + 16..mid + 40).for_each(|key| assert_eq!(db.delete(b"t", &key.to_be_bytes()), Ok(true)));
        db.commit().expect("it is committed");
        let since = db.commits[db.commits.len() - 1].seq;
        db.begin().expect("it begins");
        for more in 0..4_u8 {
            db.put(b"t", &[&mid.to_be_bytes()[..], &[more]].concat(), &[9; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let said = said_changed(&mut db, &second, since);
        assert!(said.contains(&mid) && said.len() <= TWO_LEAVES, "{said:?}");
    }

    /// A range delete that cuts whole leaves out moves the keys of the leaf that comes to cover theirs: what it
    /// deleted, the leaves at its two ends, and a leaf beside each that one left small is joined to, are said changed,
    /// and nothing else under that entry of the root.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri, for the size of its tree: see `three_levels`")]
    fn a_range_delete_changes_its_range_and_the_leaves_at_its_ends() {
        let (mut db, second) = three_levels();
        let (from, to) = (under_first(&second) / 4, under_first(&second) / 2);
        let since = db.commits[db.commits.len() - 1].seq;
        db.begin().expect("it begins");
        let range = (Bound::Included(from.to_be_bytes().to_vec()), Bound::Excluded(to.to_be_bytes().to_vec()));
        assert_eq!(db.delete_range(b"t", &range), Ok(u64::from(to - from)));
        db.commit().expect("it is committed");
        let said = said_changed(&mut db, &second, since);
        assert!((from..to).all(|key| said.contains(&key)), "{said:?}");
        let ends = TWO_LEAVES as u32;
        assert!(said.iter().all(|key| (from - ends..to + ends).contains(key)), "{from}..{to}: {said:?}");
    }

    /// A branch whose first child comes to hold nothing, and whose next child is a branch it keeps as a page: that one is
    /// written again with the branch's fence for its first separator, which is what a branch's first separator is.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_that_comes_first_once_those_before_it_hold_nothing_holds_its_parent_s_fence() {
        let (mut db, second) = three_levels();
        db.begin().expect("it begins");
        delete_the_first(&mut db, &second);
        db.commit().expect("it is committed");
        let root = root_entries(&mut db);
        assert!(fenced(&mut db, root));
    }

    /// A root left one child that holds anything gives way to it: one that was not first, and is a branch of more than
    /// one, is written again with the root's fence, which is of no bytes.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_a_root_gives_way_to_holds_the_root_s_fence() {
        let (mut db, _) = three_levels();
        let (entries, level) = root_entries(&mut db);
        let last = entries.last().expect("it has entries").0.clone();
        db.begin().expect("it begins");
        for key in (0..2000_u32).map(u32::to_be_bytes).take_while(|key| key[..] < last[..]) {
            assert_eq!(db.delete(b"t", &key), Ok(true));
        }
        db.commit().expect("it is committed");
        let (entries, under) = root_entries(&mut db);
        assert_eq!(under, level - 1, "the root gave way");
        assert!(entries[0].0.is_empty(), "its first separator is the root's fence");
    }

    /// And to its own in turn while it is a branch of one: the first branch of more than one is the root, and holds
    /// the root's fence, though it was kept as a page under a branch of one, itself kept as a page.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_a_root_gives_way_to_through_a_branch_of_one_holds_the_root_s_fence() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..30_000_u32 {
            db.put(b"t", &key.to_be_bytes(), &[7; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let (entries, level) = root_entries(&mut db);
        assert!(level >= 3 && entries.len() > 1, "a tree of four levels or more");
        let (separator, last) = entries.last().expect("it has entries").clone();
        let Node::Page(last) = last else { panic!("a branch read has pages under it") };
        let (under, _) = entries_of(&mut db, &last.child, level);
        assert!(under.len() > 1, "the last branch has more than one");
        let from = under.last().expect("it has entries").0.clone();
        let delete = |db: &mut Db<Memory>, from: &[u8], to: &[u8]| {
            db.begin().expect("it begins");
            let keys = (0..30_000_u32).map(u32::to_be_bytes).filter(|key| key[..] >= *from && key[..] < *to);
            keys.for_each(|key| assert_eq!(db.delete(b"t", &key), Ok(true)));
            db.commit().expect("it is committed");
        };
        // The last branch left one, which is committed so, and then all before it.
        delete(&mut db, &separator, &from);
        delete(&mut db, &[], &separator);
        let (entries, under) = root_entries(&mut db);
        assert_eq!(under, level - 2, "the root gave way twice");
        assert!(entries.len() > 1 && entries[0].0.is_empty(), "its first separator is the root's fence");
    }

    /// The same a level further down, under a branch in memory: a tree of four levels whose first branch's first
    /// branch comes to hold nothing.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_further_down_that_comes_first_holds_its_parent_s_fence() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..30_000_u32 {
            db.put(b"t", &key.to_be_bytes(), &[7; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let (entries, level) = root_entries(&mut db);
        assert!(level >= 3, "a tree of four levels or more");
        let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
        let (under, _) = entries_of(&mut db, &first.child, level);
        db.begin().expect("it begins");
        for key in (0..30_000_u32).map(u32::to_be_bytes).take_while(|key| key[..] < under[1].0[..]) {
            assert_eq!(db.delete(b"t", &key), Ok(true));
        }
        db.commit().expect("it is committed");
        let (entries, level) = root_entries(&mut db);
        let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
        let below = entries_of(&mut db, &first.child, level);
        assert!(fenced(&mut db, below));
    }

    /// A key of 1,200 bytes the same and then the four of `key`: its separators are as long, so a branch holds few
    /// and a tree of a few thousand keys is tall.
    fn long(key: u32) -> Vec<u8> {
        let mut long = vec![0x41; 1200];
        long.extend_from_slice(&key.to_be_bytes());
        long
    }

    /// A root that gives way to its first child, which the same write changed and so wrote again: the keys the root's
    /// other entries covered are gone, and have changed since the commit before, though the page that covers them now
    /// is this commit's and its entries are as they were. As one it did not write, either way.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_root_that_gives_way_has_changed_what_its_other_entries_covered() {
        for written in [true, false] {
            let mut db = tall();
            let since = db.commits[db.commits.len() - 1].seq;
            let (entries, level) = root_entries(&mut db);
            let second = entries[1].0.clone();
            db.begin().expect("it begins");
            let gone = (0..40_000).map(long).filter(|key| key[..] >= second[..]);
            gone.for_each(|key| assert_eq!(db.delete(b"t", &key), Ok(true)));
            if written {
                db.put(b"t", &long(0), &[9; 8]).expect("it is put");
            }
            db.commit().expect("it is committed");
            assert_eq!(root_entries(&mut db).1, level - 1, "the root gave way");
            for key in (0..40_000).map(long).filter(|key| key[..] >= second[..]).step_by(997) {
                let one = (Bound::Included(key.clone()), Bound::Included(key));
                assert_eq!(db.changed_since(At::Newest, b"t", &one, since), Ok(true), "written {written}");
            }
        }
    }

    /// A catalog of several leaves whose root gives way to its first, which it kept as it lies, once every name after
    /// that leaf is dropped: the names dropped have changed since the commit before.
    #[test]
    fn a_catalog_that_gives_way_to_its_first_leaf_has_changed_the_names_it_dropped() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for name in 0..200_u32 {
            db.put(&name.to_be_bytes(), b"k", b"v").expect("it is put");
        }
        db.commit().expect("it is committed");
        let since = db.commits[db.commits.len() - 1].seq;
        let (entries, level) = catalog_entries(&mut db);
        assert!(level == 1 && entries.len() > 2, "a catalog of two levels");
        let second = entries[1].0.clone();
        db.begin().expect("it begins");
        for name in (0..200_u32).map(u32::to_be_bytes).filter(|name| name[..] >= second[..]) {
            assert_eq!(db.drop_tree(&name), Ok(true));
        }
        db.commit().expect("it is committed");
        assert_eq!(db.commits[db.commits.len() - 1].height, 1, "the catalog gave way to a leaf");
        let dropped = (Bound::Included(second.clone()), Bound::Unbounded);
        assert_eq!(db.names_changed_since(At::Newest, &dropped, since), Ok(true), "the names dropped");
        let one = (Bound::Included(second.clone()), Bound::Included(second));
        assert_eq!(db.names_changed_since(At::Newest, &one, since), Ok(true), "one name dropped");
    }

    /// The same a level up: a catalog of three levels whose root gives way to its first branch, which holds more than
    /// one entry, kept as it lies or written again for a name changed under it. Its last entry covers the names
    /// dropped, and its interval was not moved: only the root's says they changed.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its catalog: see `three_levels`")]
    fn a_catalog_that_gives_way_to_its_first_branch_has_changed_the_names_it_dropped() {
        let named = |n: u32| [vec![b'n'; 600], n.to_be_bytes().to_vec()].concat();
        for written in [true, false] {
            let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
            db.begin().expect("it begins");
            for name in 0..800_u32 {
                db.put(&named(name), b"k", b"v").expect("it is put");
            }
            db.commit().expect("it is committed");
            let since = db.commits[db.commits.len() - 1].seq;
            let (entries, level) = catalog_entries(&mut db);
            assert!(level >= 2 && entries.len() > 1, "a catalog of three levels or more");
            let second = entries[1].0.clone();
            db.begin().expect("it begins");
            for name in (0..800_u32).map(named).filter(|name| name[..] >= second[..]) {
                assert_eq!(db.drop_tree(&name), Ok(true));
            }
            if written {
                db.put(&named(0), b"k", b"w").expect("it is put");
            }
            db.commit().expect("it is committed");
            assert_eq!(db.commits[db.commits.len() - 1].height, level, "the catalog gave way to its first branch");
            let dropped = (Bound::Included(second.clone()), Bound::Unbounded);
            assert_eq!(db.names_changed_since(At::Newest, &dropped, since), Ok(true), "written {written}");
            let one = (Bound::Included(second.clone()), Bound::Included(second.clone()));
            assert_eq!(db.names_changed_since(At::Newest, &one, since), Ok(true), "written {written}");
        }
    }

    /// A tree of seven levels or more, of 40,000 long keys.
    fn tall() -> Db<Memory> {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..40_000 {
            db.put(b"t", &long(key), &[7; 8]).expect("it is put");
        }
        db.commit().expect("it is committed");
        assert!(root_entries(&mut db).1 >= 6, "a tree of seven levels or more");
        db
    }

    /// Delete, in one write, every long key from `from` and before `to`.
    fn delete_long(db: &mut Db<Memory>, from: &[u8], to: Option<&[u8]>) {
        db.begin().expect("it begins");
        let keys = (0..40_000).map(long).filter(|key| key[..] >= *from && to.is_none_or(|to| key[..] < *to));
        keys.for_each(|key| assert_eq!(db.delete(b"t", &key), Ok(true)));
        db.commit().expect("it is committed");
    }

    /// The branch `depth` first entries down from the root, read from the file, and the level under it.
    fn first_down(db: &mut Db<Memory>, depth: usize) -> (Vec<(Bytes, Node)>, u8) {
        let (mut entries, mut level) = root_entries(db);
        for _ in 0..depth {
            let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
            (entries, level) = entries_of(db, &first.child, level);
        }
        (entries, level)
    }

    /// Down the first entries from the root to the leaves, each branch's first separator is the one its parent holds
    /// for it, and the root's is of no bytes. Say how many branches under the root it held to that.
    fn fenced_down(db: &mut Db<Memory>) -> usize {
        let (mut entries, mut level) = root_entries(db);
        assert!(entries[0].0.is_empty(), "the root's first separator is its fence");
        let mut depth = 0;
        while level > 1 {
            let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
            let (under, below) = entries_of(db, &first.child, level);
            assert_eq!(
                under[0].0, entries[0].0,
                "{depth} down: a branch's first separator is the one its parent holds"
            );
            (entries, level, depth) = (under, below, depth + 1);
        }
        depth
    }

    /// A root gives way to a branch that was not first: the root's fence is that branch's, and every first branch under
    /// it, kept as a page, is written again to hold it.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_root_gives_way_and_the_branches_down_its_first_entries_hold_the_root_s_fence() {
        let mut db = tall();
        let (entries, level) = root_entries(&mut db);
        delete_long(&mut db, &[], Some(&entries[1].0));
        assert!(root_entries(&mut db).1 < level, "the root gave way");
        assert!(fenced_down(&mut db) >= 4);
    }

    /// A root gives way to a branch that was not first, and it to its own first: the second is fenced anew though it was
    /// first, and so is each first branch under it.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_root_gives_way_twice_and_the_branches_down_its_first_entries_hold_the_root_s_fence() {
        let mut db = tall();
        let (entries, level) = root_entries(&mut db);
        let (under, _) = {
            let Node::Page(second) = &entries[1].1 else { panic!("a branch read has pages under it") };
            entries_of(&mut db, &second.child, level)
        };
        delete_long(&mut db, &under[1].0, None);
        delete_long(&mut db, &[], Some(&entries[1].0));
        assert!(root_entries(&mut db).1 < level - 1, "the root gave way twice");
        assert!(fenced_down(&mut db) >= 3);
    }

    /// Under a root that does not give way, a branch whose first child comes to hold nothing: the branch after it, and
    /// every first branch under that, is written again to hold the fence, at each depth it is done at.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_that_comes_first_and_the_branches_down_its_first_entries_hold_the_fence() {
        for depth in 1..=3 {
            let mut db = tall();
            let (entries, _) = first_down(&mut db, depth);
            delete_long(&mut db, &[], Some(&entries[1].0));
            assert!(fenced_down(&mut db) >= 5, "{depth}");
        }
    }

    /// Every page of the newest commit's tree `t`, but those of keys and values in pages of their own.
    fn tree_pages(db: &mut Db<Memory>) -> BTreeSet<PageNumber> {
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        let Some(Node::Page(root)) = tree.root else { panic!("a tree committed is a page") };
        let mut pages = BTreeSet::from([root.child.page]);
        let (mut children, mut level) = (vec![root.child], tree.height);
        while level > 1 {
            let mut below = Vec::new();
            for child in &children {
                for (_, entry) in entries_of(db, child, level).0 {
                    let Node::Page(entry) = entry else { panic!("a branch read has pages under it") };
                    pages.insert(entry.child.page);
                    below.push(entry.child);
                }
            }
            (children, level) = (below, level - 1);
        }
        pages
    }

    /// How many pages of tree `t` a write makes anew: those it has that the commit before did not.
    fn written_anew(db: &mut Db<Memory>, write: impl FnOnce(&mut Db<Memory>)) -> usize {
        let before = tree_pages(db);
        db.begin().expect("it begins");
        write(db);
        db.commit().expect("it is committed");
        tree_pages(db).difference(&before).count()
    }

    /// The last long key before `next`, or the last of all.
    fn last_before(next: Option<&[u8]>) -> Vec<u8> {
        let before = (0..40_000).map(long).take_while(|key| next.is_none_or(|next| key[..] < *next));
        before.last().expect("there is a key before it")
    }

    /// A row put writes again the pages on the way down to it and no others: down the last entries, and down the first
    /// and then the last.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_row_put_writes_again_only_the_pages_on_its_way_down() {
        let mut db = tall();
        let (entries, level) = root_entries(&mut db);
        for key in [last_before(None), last_before(Some(&entries[1].0))] {
            let anew = written_anew(&mut db, |db| assert_eq!(db.put(b"t", &key, &[8; 8]), Ok(true)));
            assert_eq!(anew, usize::from(level) + 1);
        }
    }

    /// Under a root that does not give way, a branch after its first whose own first child comes to hold nothing: the
    /// branch it has after that child, kept as a page, is written again to hold its fence, as the root's first is.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_under_the_root_s_last_entry_whose_first_child_holds_nothing_holds_its_fence() {
        let mut db = tall();
        let (root, level) = root_entries(&mut db);
        let Some((separator, Node::Page(last))) = root.last() else { panic!("a branch read has pages under it") };
        let (under, _) = entries_of(&mut db, &last.child, level);
        delete_long(&mut db, separator, Some(&under[1].0));
        let (root, level) = root_entries(&mut db);
        let Some((separator, Node::Page(last))) = root.last() else { panic!("a branch read has pages under it") };
        let (under, below) = entries_of(&mut db, &last.child, level);
        assert_eq!(&under[0].0, separator, "a branch's first separator is the one its parent holds");
        let Node::Page(first) = &under[0].1 else { panic!("a branch read has pages under it") };
        let (first_under, _) = entries_of(&mut db, &first.child, below);
        assert_eq!(first_under[0].0, under[0].0, "and so is its first branch's");
    }

    /// A root left one child, a branch of one leaf kept as a page, gives way through it to the leaf: the tree is that
    /// leaf, and holds what it did.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_root_gives_way_through_a_branch_of_one_down_to_a_leaf() {
        let (mut db, _) = three_levels();
        let (entries, level) = root_entries(&mut db);
        assert_eq!(level, 2, "a tree of three levels");
        let Some((separator, Node::Page(last))) = entries.last() else { panic!("a branch read has pages under it") };
        let (under, _) = entries_of(&mut db, &last.child, level);
        let delete = |db: &mut Db<Memory>, from: &[u8], to: &[u8]| {
            db.begin().expect("it begins");
            let keys = (0..2000_u32).map(u32::to_be_bytes).filter(|key| key[..] >= *from && key[..] < *to);
            keys.for_each(|key| assert_eq!(db.delete(b"t", &key), Ok(true)));
            db.commit().expect("it is committed");
        };
        // The last branch left one leaf, which is committed so, and then all before it.
        delete(&mut db, &under[1].0, &[0xFF; 5]);
        delete(&mut db, &[], separator);
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        assert_eq!(tree.height, 1, "the tree is a leaf");
        let held =
            (0..2000_u32).map(u32::to_be_bytes).filter(|key| key[..] >= separator[..] && key[..] < under[1].0[..]);
        let all = (Bound::Unbounded, Bound::Unbounded);
        assert_eq!(db.count(At::Newest, b"t", &all), Ok(held.count() as u64));
    }

    /// A root that gives way to its first child, which the write changed below, writes again what it changed and no
    /// more: that child was first, and its first separator, the root's fence, is as it was.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_root_that_gives_way_to_its_first_child_writes_again_only_what_was_changed() {
        let mut db = tall();
        let (entries, level) = root_entries(&mut db);
        let key = last_before(Some(&entries[1].0));
        let anew = written_anew(&mut db, |db| {
            assert_eq!(db.put(b"t", &key, &[8; 8]), Ok(true));
            let keys = (0..40_000).map(long).filter(|key| key[..] >= entries[1].0[..]);
            keys.for_each(|key| assert_eq!(db.delete(b"t", &key), Ok(true)));
        });
        assert_eq!(root_entries(&mut db).1, level - 1, "the root gave way");
        assert_eq!(anew, usize::from(level));
    }

    /// A branch whose first child comes to hold nothing, and all of whose children the write changed: the branch after
    /// that child, and every first branch under it, is written again to hold the fence.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_that_comes_first_among_children_all_changed_holds_the_fence() {
        let mut db = tall();
        let (root, _) = root_entries(&mut db);
        let (entries, _) = first_down(&mut db, 1);
        assert!(entries.len() > 2, "the branch is not left one child");
        let next = |nth: usize| entries.get(nth + 1).map_or(&root[1].0, |(separator, _)| separator);
        let changed: Vec<_> = (1..entries.len()).map(|nth| last_before(Some(next(nth)))).collect();
        db.begin().expect("it begins");
        let first = (0..40_000).map(long).take_while(|key| key[..] < entries[1].0[..]);
        first.for_each(|key| assert_eq!(db.delete(b"t", &key), Ok(true)));
        changed.iter().for_each(|key| assert_eq!(db.put(b"t", key, &[8; 8]), Ok(true)));
        db.commit().expect("it is committed");
        assert!(fenced_down(&mut db) >= 5);
    }

    /// A branch that was first, and is, is kept as it lies when a write changes only what is after it.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_branch_that_was_first_is_kept_as_it_lies() {
        let (mut db, _) = three_levels();
        let (entries, _) = root_entries(&mut db);
        let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
        let page = first.page;
        db.begin().expect("it begins");
        db.put(b"t", &1999_u32.to_be_bytes(), b"changed").expect("it is put");
        db.commit().expect("it is committed");
        let (entries, _) = root_entries(&mut db);
        let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
        assert_eq!(first.page, page);
    }

    /// A leaf that comes first once those before it hold nothing holds no fence, and is kept as it lies.
    #[test]
    fn a_leaf_that_comes_first_once_those_before_it_hold_nothing_is_kept_as_it_lies() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for key in 0..40_u32 {
            db.put(b"t", &key.to_be_bytes(), &[7; 1000]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let (entries, level) = root_entries(&mut db);
        assert!(level == 1 && entries.len() > 2, "a tree of two levels");
        let Node::Page(second) = &entries[1].1 else { panic!("a branch read has pages under it") };
        let page = second.page;
        db.begin().expect("it begins");
        for key in (0..40_u32).map(u32::to_be_bytes).take_while(|key| key[..] < entries[1].0[..]) {
            assert_eq!(db.delete(b"t", &key), Ok(true));
        }
        db.commit().expect("it is committed");
        let (entries, _) = root_entries(&mut db);
        let Node::Page(first) = &entries[0].1 else { panic!("a branch read has pages under it") };
        assert_eq!(first.page, page);
    }

    /// The same, where the write spills what it has in memory after the deletes: what is spilled is a commit's pages.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_write_that_spills_writes_such_a_branch_with_its_parent_s_fence() {
        let (mut db, second) = three_levels();
        db.set_bound(1);
        db.begin().expect("it begins");
        delete_the_first(&mut db, &second);
        // Brought in past an eighth of the bound, with more than the bound in memory: the write spills.
        db.put(b"u", b"k", &[1; 5000]).expect("it is put");
        assert!(!db.write.as_ref().expect("it is open").spilled.is_empty(), "it spilled");
        db.commit().expect("it is committed");
        let root = root_entries(&mut db);
        assert!(fenced(&mut db, root));
    }

    /// The same, of the catalog: the trees under its root's first entry are taken away, a name at a time.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_catalog_whose_first_trees_are_taken_away_holds_its_fences() {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("it begins");
        for name in 0..10_000_u32 {
            db.put(&name.to_be_bytes(), b"k", b"v").expect("it is put");
        }
        db.commit().expect("it is committed");
        let (entries, level) = catalog_entries(&mut db);
        assert!(level >= 2 && entries.len() > 2, "a catalog of three levels or more");
        db.begin().expect("it begins");
        for name in (0..10_000_u32).map(u32::to_be_bytes).take_while(|name| name[..] < entries[1].0[..]) {
            assert_eq!(db.drop_tree(&name), Ok(true));
        }
        db.commit().expect("it is committed");
        let root = catalog_entries(&mut db);
        assert!(fenced(&mut db, root));
    }

    /// What a leaf is said to take of a page is what it takes written: of rows of every length, the keys' shared
    /// prefix among them, past what a page holds of a key and of a value and short of it.
    #[test]
    fn a_leaf_weighs_what_it_takes_of_a_page() {
        const SIZE: usize = 4096;
        let limits = Limits::of(SIZE);
        let spill = |len: usize| Spill {
            page: PageNumber::new(9).expect("a page"),
            len: len as u64,
            hash: [1; 16],
            head: false,
        };
        assert_eq!(weight(&Node::Leaf(Rc::default(), Read::default()), SIZE, 0), 0, "nothing is not small");
        let lengths = [0, 1, 40, limits.key - 1, limits.key, limits.key + 1, limits.key + 900];
        let values = [0, 1, 300, limits.value - 1, limits.value, limits.value + 1, 9000];
        for shared in [0, 3, limits.prefix - 1, limits.prefix, limits.prefix + 20] {
            for (at, long) in lengths.into_iter().enumerate() {
                for count in 1..4_u8 {
                    let key = |n: u8| [vec![b's'; shared], vec![n + 1; long + 1]].concat();
                    let rows: Vec<_> =
                        (0..count).map(|n| (key(n), vec![7; values[(at + n as usize) % values.len()]])).collect();
                    let prefix =
                        if count == 1 { (shared + long + 1).min(limits.prefix) } else { shared.min(limits.prefix) };
                    let mut page = [0; SIZE];
                    let mut writer = leaf::Writer::new(&mut page, Seq::NONE, &rows[0].0[..prefix]).expect("it begins");
                    let whole = rows.iter().all(|(key, value)| {
                        let rest = &key[prefix..];
                        let key = match rest.len() > limits.key {
                            true => Part { here: &rest[..limits.key], rest: Some(spill(rest.len() - limits.key)) },
                            false => Part::whole(rest),
                        };
                        let value = match value.len() > limits.value {
                            true => Part { here: &[], rest: Some(spill(value.len())) },
                            false => Part::whole(value),
                        };
                        writer.push(&Cell { key, value }).is_ok()
                    });
                    // `PREFIX` and what is not room: what is written.
                    let took = SIZE - writer.room();
                    let rows = rows.into_iter().map(|(key, value)| (key, Value::Here(value))).collect();
                    let node = Node::Leaf(Rc::new(rows), Read::default());
                    match whole {
                        true => assert_eq!(weight(&node, SIZE, 0), took, "{shared} shared, {long}, {count} rows"),
                        false => assert!(weight(&node, SIZE, 0) > SIZE, "{shared} shared, {long}, {count} rows"),
                    }
                }
            }
        }
    }

    /// The same of a branch: its separators, its summaries, and not the entries whose nodes hold nothing.
    #[test]
    fn a_branch_weighs_what_it_takes_of_a_page() {
        const SIZE: usize = 4096;
        let limits = Limits::of(SIZE);
        let spill = |len: usize| Spill {
            page: PageNumber::new(9).expect("a page"),
            len: len as u64,
            hash: [1; 16],
            head: false,
        };
        let child = Child {
            page: PageNumber::new(7).expect("a page"),
            checksum: 0,
            stamp: Seq::NONE,
            interval: Seq::NONE,
            count: 1,
            hash: [0; 16],
        };
        let empty = || Node::Leaf(Rc::default(), Read::default());
        for wide in [0, 8, catalog::SUMMARY] {
            for shared in [0, 5, limits.prefix + 3] {
                for long in [1, 60, limits.key, limits.key + 70] {
                    for emptied in [None, Some(0_u8), Some(1), Some(2)] {
                        let key = |n: u8| [vec![b's'; shared], vec![n + 1; long]].concat();
                        let entries: Vec<_> = (0..3_u8)
                            .map(|n| {
                                (key(n), if emptied == Some(n) { empty() } else { Node::Page(Under::new(child, &[])) })
                            })
                            .collect();
                        let left: Vec<_> = (0..3_u8).filter(|n| emptied != Some(*n)).map(key).collect();
                        let prefix = shared.min(limits.prefix);
                        let mut page = [0; SIZE];
                        let mut writer = branch::Writer::new(&mut page, Seq::NONE, &left[0][..prefix], wide as u8)
                            .expect("it begins");
                        for key in &left {
                            let rest = &key[prefix..];
                            let key = match rest.len() > limits.key {
                                true => Part { here: &rest[..limits.key], rest: Some(spill(rest.len() - limits.key)) },
                                false => Part::whole(rest),
                            };
                            writer.push(&branch::Entry { key, child, summary: &[0; 255][..wide] }).expect("it fits");
                        }
                        let node = Node::Branch(Rc::new(entries), Read::default());
                        assert_eq!(
                            weight(&node, SIZE, wide),
                            SIZE - writer.room(),
                            "{wide}, {shared} shared, {long}, {emptied:?}"
                        );
                    }
                }
            }
        }
        let all_empty = Node::Branch(Rc::new(vec![(Vec::new(), empty()), (vec![1], empty())]), Read::default());
        assert_eq!(weight(&all_empty, SIZE, 0), 0);
        assert_eq!(weight(&Node::Page(Under::new(child, &[])), SIZE, 0), 0);
    }

    /// A leaf in memory counts its rows, a branch a page and what is in memory under it, and a page counts nothing.
    #[test]
    fn what_is_in_memory_is_rows_and_branches_and_no_page() {
        let child = Child {
            page: PageNumber::new(7).expect("a page"),
            checksum: 0,
            stamp: Seq::NONE,
            interval: Seq::NONE,
            count: 0,
            hash: [0; 16],
        };
        let page = Node::Page(Under::new(child, &[]));
        let leaf =
            |bytes: usize| Node::Leaf(Rc::new(vec![(vec![0; 96], Value::Here(vec![1; bytes - 96]))]), Read::default());
        let in_memory = |node: &Node| in_memory(node, 4096);
        assert_eq!(in_memory(&page), 0);
        assert_eq!((in_memory(&leaf(100)), in_memory(&leaf(50_000))), (100, 50_000));
        // A value that is not in memory is as much as says where it lies.
        let spill = Spill { page: PageNumber::new(9).expect("a page"), len: 50_000, hash: [1; 16], head: false };
        let there = Node::Leaf(Rc::new(vec![(vec![0; 96], Value::There(spill))]), Read::default());
        assert_eq!(in_memory(&there), 96 + Spill::BYTES);
        // A value appended to, none of it kept as pages, is its bytes and as much as says where it lies.
        let grown = Value::Grown(Rc::new(Grown::of(&[1; 5000])));
        let grown = Node::Leaf(Rc::new(vec![(vec![0; 96], grown)]), Read::default());
        assert_eq!(in_memory(&grown), 96 + Spill::BYTES + 5000);
        let branch = Node::Branch(
            Rc::new(vec![(Vec::new(), leaf(100)), (vec![1], page.clone()), (vec![2], leaf(5000))]),
            Read::default(),
        );
        assert_eq!(in_memory(&branch), 4096 + 5100);
        let above = Node::Branch(Rc::new(vec![(Vec::new(), branch), (vec![3], page)]), Read::default());
        assert_eq!(in_memory(&above), 2 * 4096 + 5100);
    }

    /// A database whose tree `t` holds each of `keys` under [`value_of`] it and `more` bytes after, committed: what
    /// is read of it is read from its pages.
    fn committed_with(keys: &[Bytes], more: usize) -> Db<Memory> {
        let mut db = Db::create(Memory::default(), 4096, *b"a database's own").expect("it is made");
        db.begin().expect("no write is open");
        for key in keys {
            db.put(b"t", key, &[value_of(key), vec![7; more]].concat()).expect("it is put");
        }
        db.commit().expect("it is committed");
        db
    }

    fn value_of(key: &[u8]) -> Bytes {
        Blake3::of(key).to_vec()
    }

    /// Each key is found, with what was put under it, and none beside it is: one byte shorter or longer, its last byte
    /// one less or one more, and, of the first and the last, every key it begins with.
    fn each_is_found_and_none_beside(db: &mut Db<Memory>, keys: &[Bytes], more: usize) {
        let held: BTreeSet<&Bytes> = keys.iter().collect();
        let ends = [&keys[0], &keys[keys.len() - 1]];
        for key in keys {
            let mut beside = vec![key.clone(), [key.as_slice(), &[0]].concat(), key[..key.len() - 1].to_vec()];
            for last in [key[key.len() - 1].wrapping_sub(1), key[key.len() - 1].wrapping_add(1)] {
                beside.push([&key[..key.len() - 1], &[last]].concat());
            }
            if ends.contains(&key) {
                beside.extend((0..key.len()).map(|len| key[..len].to_vec()));
            }
            for probe in beside {
                let expected = held.contains(&probe).then(|| [value_of(&probe), vec![7; more]].concat());
                assert_eq!(db.get(At::Newest, b"t", &probe), Ok(expected), "{probe:?}");
            }
        }
    }

    /// Keys that share a long prefix, which a leaf keeps once, are read from the page where they lie: a key the
    /// prefix begins with, or that leaves it before its end, is none of them.
    #[test]
    fn keys_that_share_a_prefix_are_searched_where_they_lie() {
        let head = b"a prefix every key of the leaf shares, kept once/";
        let keys: Vec<Bytes> = (0..300_u16).map(|n| [head.as_slice(), &n.to_be_bytes()].concat()).collect();
        let mut db = committed_with(&keys, 0);
        each_is_found_and_none_beside(&mut db, &keys, 0);
    }

    /// Keys longer than a cell holds, the same as far as the cell holds them and different only in what lies in pages
    /// of their own: each is found by what lies there, read only once all before it is the key's.
    #[test]
    fn keys_that_differ_only_past_what_a_cell_holds_are_searched_by_what_lies_elsewhere() {
        let limit = Limits::of(4096).key;
        let keys: Vec<Bytes> = (0..40_u8).map(|n| [vec![b'k'; limit + 10], vec![n; 20]].concat()).collect();
        let mut db = committed_with(&keys, 0);
        each_is_found_and_none_beside(&mut db, &keys, 0);
    }

    /// A tree three levels deep or more is searched a page at a time from its root: each key under the separator not
    /// past it, a separator that is the key included.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for the size of its tree: see `three_levels`")]
    fn a_tree_of_several_levels_is_searched_a_page_at_a_time() {
        let keys: Vec<Bytes> = (0..5000_u64).map(|n| (n * 3).to_be_bytes().to_vec()).collect();
        let mut db = committed_with(&keys, 200);
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        assert!(tree.height >= 3, "{}", tree.height);
        each_is_found_and_none_beside(&mut db, &keys, 200);
    }

    /// A file in memory that a case may change under the database.
    #[derive(Clone, Default)]
    struct Shared(Rc<core::cell::RefCell<Memory>>);

    impl File for Shared {
        fn len(&self) -> u64 {
            self.0.borrow().len()
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            self.0.borrow().copy_out(at, into)
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            self.0.borrow_mut().write(at, bytes)
        }

        fn grow(&mut self, len: u64) -> Result<(), Fault> {
            self.0.borrow_mut().grow(len)
        }

        fn sync(&mut self) -> Result<(), Fault> {
            Ok(())
        }
    }

    /// A tree two levels deep, committed in a file a case may change: 80 short keys, some with values that lie
    /// elsewhere, and three keys longer than a cell holds. The file, the root, the leaves under it, and the keys.
    fn searched_tree() -> (Shared, Child, Vec<Child>, Vec<Bytes>) {
        let file = Shared::default();
        let mut db = Db::create(file.clone(), 4096, *b"a database's own").expect("it is made");
        let limit = Limits::of(4096).key;
        let mut keys: Vec<Bytes> = (0..80_u16).map(|n| [b"row/".as_slice(), &n.to_be_bytes()].concat()).collect();
        keys.extend((0..3_u8).map(|n| [b"row/9999".as_slice(), &vec![b'x'; limit], &[n]].concat()));
        db.begin().expect("no write is open");
        for (n, key) in keys.iter().enumerate() {
            let value = if n % 9 == 0 || n >= 80 { vec![n as u8; 3000] } else { vec![n as u8; 40] };
            db.put(b"t", key, &value).expect("it is put");
        }
        db.commit().expect("it is committed");
        let newest = db.commits[db.commits.len() - 1];
        let tree = db.committed(newest, b"t").expect("it is read").expect("it is there");
        let Some(Node::Page(root)) = tree.root else { panic!("a tree committed is a page") };
        assert_eq!(tree.height, 2);
        let (entries, _) = entries_of(&mut db, &root.child, 2);
        let leaves = entries.iter().map(|(_, node)| match node {
            Node::Page(under) => under.child,
            _ => panic!("a child read from a page is a page"),
        });
        (file, root.child, leaves.collect(), keys)
    }

    /// Every bit of a branch and of two leaves flipped in turn, one with keys and values that lie elsewhere, each page
    /// sealed again so that the store believes it: a key searched for in the page's bytes is found, not found or
    /// refused exactly as it is when the page is turned into rows, and never answered from bytes those refuse. Under
    /// Miri, where the 98,304 flips ran past four hours, every 509th bit: each of the three pages' paths, which is what
    /// Miri looks at, at 65 bits spread over its bytes.
    #[test]
    fn a_page_searched_in_its_bytes_answers_and_refuses_as_its_rows_do() {
        let (file, root, leaves, keys) = searched_tree();
        let mut probes: Vec<Bytes> = keys.iter().step_by(7).cloned().collect();
        probes.extend(keys[80..].iter().cloned());
        probes.extend([b"".to_vec(), b"row/".to_vec(), b"row/0040\0".to_vec(), b"zzz".to_vec()]);
        let (mut answered, mut refused) = (0, 0);
        // A refusal may poison the store it was made by: each way of reading has a database of its own, opened again
        // once it is poisoned.
        let opened = || Db::open(file.clone()).expect("it is opened");
        let (mut by_rows, mut by_search) = (opened(), opened());
        for (child, level) in [(root, 2), (leaves[leaves.len() / 2], 1), (leaves[leaves.len() - 1], 1)] {
            let at = child.page.get() * 4096;
            let mut original = vec![0; 4096];
            file.copy_out(at, &mut original).expect("it is read");
            let every = if cfg!(miri) { 509 } else { 1 };
            for (nth, flip) in (0..4096 * 8).step_by(every).map(|bit| (bit / 8, 1_u8 << (bit % 8))) {
                let mut page = original.clone();
                page[nth] ^= flip;
                let (Ok(checksum), Ok(header)) = (page::seal(&mut page), page::Header::read(&page)) else { continue };
                file.0.borrow_mut().write(at, &page).expect("it is written");
                by_rows.forget();
                by_search.forget();
                let changed = Child { checksum, stamp: header.stamp, ..child };
                for probe in &probes {
                    let rows = by_rows.load(&changed, level).and_then(|node| by_rows.get_in(&node, level, probe));
                    let searched = by_search.get_on_page(&changed, level, probe);
                    assert_eq!(searched, rows, "byte {nth}, bit {flip:#x}, level {level}, {probe:?}");
                    (answered, refused) = if rows.is_ok() { (answered + 1, refused) } else { (answered, refused + 1) };
                    if by_rows.store.is_poisoned() {
                        by_rows = opened();
                    }
                    if by_search.store.is_poisoned() {
                        by_search = opened();
                    }
                }
            }
            file.0.borrow_mut().write(at, &original).expect("it is written");
        }
        let least = if cfg!(miri) { 10 } else { 1000 };
        assert!(answered > least && refused > least, "{answered} answered, {refused} refused");
    }

    /// Pages written by hand, each sealed: keys said twice, separators said twice, a separator and a leaf's one key
    /// whose rest does not hold its hash, a fence past the separator after it, a key held whole that is all of the
    /// next key's cell, two keys that lie in part elsewhere whose cells are in order and whose rests are not, and a
    /// leaf's one cell whose key's rest does not hold its hash and whose value lies past the file. A key searched for
    /// in each is found, not found or refused exactly as when the page is turned into rows: the first four and the
    /// last refused, the last as its value is, which is held before its key; the other three answered.
    #[test]
    fn a_page_written_by_hand_is_searched_as_its_rows_are() {
        let (file, _, leaves, _) = searched_tree();
        let limit = Limits::of(4096).key;
        let full = vec![b'k'; limit];
        let mut next = file.len() / 4096;
        let mut place = |bytes: &[u8]| {
            let page = PageNumber::new(next).expect("past the header");
            file.0.borrow_mut().grow((next + 1) * 4096).expect("it grows");
            file.0.borrow_mut().write(next * 4096, bytes).expect("it is written");
            next += 1;
            page
        };
        // What a key of `full` goes on with, in a page of its own, zeros past it.
        let z =
            Spill { len: 1, page: place(&[b"z".as_slice(), &[0; 4095]].concat()), hash: Blake3::of(b"z"), head: false };
        let stamp = Seq::new(1, 1);
        let leaf = |cells: &[Cell<'_>]| {
            let mut bytes = vec![0; 4096];
            let mut writer = leaf::Writer::new(&mut bytes, stamp, b"").expect("it begins");
            cells.iter().for_each(|cell| writer.push(cell).expect("it is held"));
            writer.finish();
            bytes
        };
        let branch = |separators: &[Part<'_>]| {
            let mut bytes = vec![0; 4096];
            let mut writer = branch::Writer::new(&mut bytes, stamp, b"", 0).expect("it begins");
            for (nth, key) in separators.iter().enumerate() {
                let entry = branch::Entry { key: *key, child: leaves[nth % leaves.len()], summary: &[] };
                writer.push(&entry).expect("it is held");
            }
            writer.finish();
            bytes
        };
        let value = Part::whole(b"v");
        let a =
            Spill { len: 1, page: place(&[b"a".as_slice(), &[0; 4095]].concat()), hash: Blake3::of(b"a"), head: false };
        let after = [&full[..limit - 1], b"l"].concat();
        let bad = Spill { hash: [0; 16], ..z };
        let far = PageNumber::new(1 << 30).expect("past the header");
        let len = Limits::of(4096).value as u64 + 1;
        let past = Part { here: b"", rest: Some(Spill { len, page: far, hash: [0; 16], head: false }) };
        let pages = [
            (1, leaf(&[Cell { key: Part::whole(b"a"), value }, Cell { key: Part::whole(b"a"), value }]), false, None),
            (2, branch(&[Part::whole(b""), Part::whole(b"m"), Part::whole(b"m")]), false, None),
            (2, branch(&[Part::whole(b""), Part { here: &full, rest: Some(bad) }]), false, None),
            (1, leaf(&[Cell { key: Part { here: &full, rest: Some(bad) }, value }]), false, None),
            (2, branch(&[Part::whole(b"z"), Part::whole(b"m"), Part::whole(b"q")]), true, None),
            (
                1,
                leaf(&[
                    Cell { key: Part::whole(&full), value },
                    Cell { key: Part { here: &full, rest: Some(z) }, value },
                ]),
                true,
                None,
            ),
            (
                1,
                leaf(&[
                    Cell { key: Part { here: &full, rest: Some(z) }, value },
                    Cell { key: Part { here: &after, rest: Some(a) }, value },
                ]),
                true,
                None,
            ),
            (1, leaf(&[Cell { key: Part { here: &full, rest: Some(bad) }, value: past }]), false, Some(far)),
        ];
        let written: Vec<_> =
            pages.iter().map(|(level, bytes, answers, past)| (place(bytes), *level, bytes, *answers, *past)).collect();
        let opened = || Db::open(file.clone()).expect("it is opened");
        let probes =
            [b"".to_vec(), b"a".to_vec(), b"m".to_vec(), b"n".to_vec(), b"r".to_vec(), b"zz".to_vec(), full.clone()];
        let probes = probes.into_iter().chain([
            [full.as_slice(), b"z"].concat(),
            [full.as_slice(), b"y"].concat(),
            [after.as_slice(), b"a"].concat(),
        ]);
        for probe in probes {
            for (page, level, bytes, answers, past) in &written {
                let header = page::Header::read(bytes).expect("it has one");
                let child = Child {
                    page: *page,
                    checksum: page::checksum(bytes).expect("it is sealed"),
                    stamp: header.stamp,
                    ..leaves[0]
                };
                let (mut by_rows, mut by_search) = (opened(), opened());
                let rows = by_rows.load(&child, *level).and_then(|node| by_rows.get_in(&node, *level, &probe));
                let searched = by_search.get_on_page(&child, *level, &probe);
                assert_eq!(searched, rows, "page {}, {probe:?}", page.get());
                assert_eq!(rows.is_ok(), *answers, "page {}, {probe:?}: {rows:?}", page.get());
                if let Some(past) = past {
                    assert_eq!(
                        rows,
                        Err(Error::Store(store::Error::NoSuchPage(*past))),
                        "page {}, {probe:?}",
                        page.get()
                    );
                }
            }
        }
    }
}
