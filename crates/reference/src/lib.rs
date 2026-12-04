//! The contract, as the simplest program that meets it.
//!
//! The kernel is a tree of pages, copied on write, with counts kept in its branches and an undo log under its
//! savepoints. This is what all of that has to answer like: an ordered map for each tree, a copy of every tree
//! for each mark, and a list of what each commit left. Nothing here is fast and nothing here is clever, which is
//! the point. Where the kernel and this disagree, one of them is wrong, and this one is short enough to read.
//!
//! [`Op`] is everything that can be asked and [`Answer`] everything that can be said back. A check draws
//! operations, asks both, and compares the answers. [`Kind`] names each operation without what it carries, so a
//! check can be told which of them the kernel has so far and draw only from those.
//!
//! **What is decided here, since something has to say it:**
//!
//! - A tree is there once something is put into it, or it is made with [`Op::Create`]. It stays, empty or not,
//!   until it is dropped. A read of a tree that is not there answers as an empty tree does.
//! - A key is any bytes, none at all included, and keys are in the order their bytes compare in.
//! - A write is begun and then committed or given up; one is open at a time. What it has done so far is read
//!   with [`At::Writing`].
//! - Every commit takes the next number, one that did nothing included.
//! - What the newest commit left is read with [`At::Newest`]. An older commit is read only while something holds
//!   it: [`Op::Hold`] holds the newest and answers a handle, [`At::Held`] reads at one, and [`Op::LetGo`] lets it
//!   go. The kernel reuses the pages of a commit nothing holds, so nothing else can be asked of one.
//! - A key, a tree's name and a value are of any length: none is too long. One too long for a page is the
//!   kernel's to spill, and no refusal of the contract's.
//! - A mark is a savepoint. Marks nest, and are numbered from one. [`Op::Rollback`] puts everything back as it
//!   was at a mark and takes that mark and every later one away; [`Op::Release`] takes them away and keeps what
//!   was done.
//! - A summary a tree carries is said when the tree is made, and a value too short to hold the field a summary is
//!   of is refused, so a summary is of every row and never of some. A summed field is at most eight bytes, so
//!   that its sum is sixteen and cannot wrap; one whose least and greatest are kept is at most sixteen.
//!
//! **A crash, and what a recovery may open to.** A commit is acknowledged durable when a caller is told it is, and
//! that is [`Reference::acknowledged`]. A crash may take every commit after the newest acknowledged one, and no
//! more: a recovery opens to the state some commit left, one of [`Reference::may_open_to`], and to no state that
//! is part of one commit and part of another. Which of them it is, is the system's to say. So a check of a crash
//! reads the recovered database whole, finds which commit's state it is ([`Reference::state`] of each), and
//! goes on from there with [`Reference::recovered_to`]: every write, hold and mark is gone with the processes
//! that had them, and the next commit takes the number after that one. A recovery does not make what it opened
//! to durable: one that read the page cache opened to commits no sync covered.
//!
//! **What is not here yet:** the block maximum for postings, which arrives with its user at stage 4.

#![no_std]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Bound;

/// A tree's name.
pub type Name = Vec<u8>;
/// A key.
pub type Key = Vec<u8>;
/// A value.
pub type Value = Vec<u8>;

/// The keys from one bound to another.
pub type Range = (Bound<Key>, Bound<Key>);

/// A field of fixed width at a fixed place in every value of a tree: an unsigned number, its first byte the
/// most significant.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Field {
    /// How many bytes into a value it begins.
    pub at: u16,
    /// How many bytes it is: one to sixteen, and one to eight where it is summed.
    pub width: u8,
}

impl Field {
    /// The field of `value`, if the value is long enough to hold it.
    fn of(self, value: &[u8]) -> Option<u128> {
        let (at, width) = (usize::from(self.at), usize::from(self.width));
        let bytes = value.get(at..at + width)?;
        Some(bytes.iter().fold(0, |number, byte| (number << 8) | u128::from(*byte)))
    }

    /// Whether it is of at least a byte and no more than `widest`.
    fn is_sound(self, widest: u8) -> bool {
        (1..=widest).contains(&self.width)
    }
}

/// The summaries a tree carries besides its counts and its content hash, which every tree has.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Layout {
    /// A field whose sum over any range is kept, exactly.
    pub sum: Option<Field>,
    /// A field whose least and greatest over any range are kept.
    pub least_and_greatest: Option<Field>,
}

/// What a read is of.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum At {
    /// The write that is open, with everything it has done so far.
    Writing,
    /// What the newest commit left.
    Newest,
    /// What the commit a handle holds left.
    Held(u64),
}

/// One thing that can be asked.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Op {
    /// Begin a write.
    Begin,
    /// Commit the write that is open. Answers [`Answer::Committed`].
    Commit,
    /// Give up the write that is open, and everything it did.
    Abort,
    /// Hold the newest commit, so that what it left can be read after later ones. Answers [`Answer::Held`] with
    /// a handle no hold has had.
    Hold,
    /// Let go of what a handle holds.
    LetGo(u64),
    /// Set a mark. Answers [`Answer::Mark`] with its number.
    Savepoint,
    /// Put everything back as it was when mark `0` was set, and take that mark and every later one away.
    Rollback(usize),
    /// Take mark `0` and every later one away, and keep what was done since.
    Release(usize),
    /// Make a tree that carries the summaries of `layout`.
    Create {
        /// The tree.
        tree: Name,
        /// What it carries.
        layout: Layout,
    },
    /// Take a tree away, with everything in it. Answers [`Answer::Was`]: whether it was there.
    Drop {
        /// The tree.
        tree: Name,
    },
    /// Give a tree another name.
    Rename {
        /// The name it has.
        from: Name,
        /// The name it is to have, which no tree has.
        to: Name,
    },
    /// Give each of two trees what the other holds, its layout with it.
    Swap {
        /// One tree.
        one: Name,
        /// The other.
        other: Name,
    },
    /// Put a value under a key, over whatever is there. Answers [`Answer::Was`]: whether the key was there.
    Put {
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
        /// The value.
        value: Value,
    },
    /// Put after the value under a key these bytes, or put them under it if nothing is there. Answers [`Answer::Was`]:
    /// whether the key was there.
    Append {
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
        /// What is added.
        bytes: Value,
    },
    /// Put a value under a key that is not there, and leave one that is. Answers [`Answer::Did`].
    InsertIfAbsent {
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
        /// The value.
        value: Value,
    },
    /// If what is under a key is `expected`, make it `new`: for each, `None` is the key not being there. Answers
    /// [`Answer::Did`].
    CompareAndPut {
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
        /// What must be under it for anything to be done.
        expected: Option<Value>,
        /// What is to be under it.
        new: Option<Value>,
    },
    /// Take a key away. Answers [`Answer::Was`]: whether it was there.
    Delete {
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
    },
    /// Take every key of a range away. Answers [`Answer::Number`]: how many there were.
    DeleteRange {
        /// The tree.
        tree: Name,
        /// The keys.
        range: Range,
    },
    /// The trees there are, in order of name. Answers [`Answer::Names`].
    Trees {
        /// What is read.
        at: At,
    },
    /// The value under a key. Answers [`Answer::Value`].
    Get {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
    },
    /// The keys of a range and what is under them, in order from its start or backward from its end, and no more
    /// than `limit` of them. It is what a cursor gives. Answers [`Answer::Pairs`].
    Scan {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// The keys.
        range: Range,
        /// Whether it goes backward from the range's end.
        backward: bool,
        /// The most it gives.
        limit: usize,
    },
    /// How many keys a range holds. Answers [`Answer::Number`].
    Count {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// The keys.
        range: Range,
    },
    /// How many keys come before a key, whether or not the key is there. Answers [`Answer::Number`].
    Rank {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// The key.
        key: Key,
    },
    /// The key with `n` keys before it, and what is under it. Answers [`Answer::Pair`].
    Select {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// How many keys come before the one wanted.
        n: u64,
    },
    /// The sum of the tree's summed field over a range. Answers [`Answer::Sum`].
    Sum {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// The keys.
        range: Range,
    },
    /// The least and the greatest of the tree's field over a range. Answers [`Answer::LeastAndGreatest`].
    LeastAndGreatest {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
        /// The keys.
        range: Range,
    },
    /// The tree's content hash: the sum of what `lift` makes of each key and value. Answers [`Answer::Hash`].
    ContentHash {
        /// What is read.
        at: At,
        /// The tree.
        tree: Name,
    },
}

/// An operation by what it is and not what it carries.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[allow(missing_docs, reason = "each is the operation of its name, which says what it is")]
pub enum Kind {
    Begin,
    Commit,
    Abort,
    Hold,
    LetGo,
    Savepoint,
    Rollback,
    Release,
    Create,
    Drop,
    Rename,
    Swap,
    Put,
    Append,
    InsertIfAbsent,
    CompareAndPut,
    Delete,
    DeleteRange,
    Trees,
    Get,
    Scan,
    Count,
    Rank,
    Select,
    Sum,
    LeastAndGreatest,
    ContentHash,
}

impl Kind {
    /// Every kind, in the order they are declared.
    pub const ALL: [Kind; 27] = [
        Kind::Begin,
        Kind::Commit,
        Kind::Abort,
        Kind::Hold,
        Kind::LetGo,
        Kind::Savepoint,
        Kind::Rollback,
        Kind::Release,
        Kind::Create,
        Kind::Drop,
        Kind::Rename,
        Kind::Swap,
        Kind::Put,
        Kind::Append,
        Kind::InsertIfAbsent,
        Kind::CompareAndPut,
        Kind::Delete,
        Kind::DeleteRange,
        Kind::Trees,
        Kind::Get,
        Kind::Scan,
        Kind::Count,
        Kind::Rank,
        Kind::Select,
        Kind::Sum,
        Kind::LeastAndGreatest,
        Kind::ContentHash,
    ];

    /// Whether it is a read: it is given an [`At`] and changes nothing.
    pub fn reads(self) -> bool {
        self >= Kind::Trees
    }
}

impl Op {
    /// What kind of operation it is.
    pub fn kind(&self) -> Kind {
        match self {
            Op::Begin => Kind::Begin,
            Op::Commit => Kind::Commit,
            Op::Abort => Kind::Abort,
            Op::Hold => Kind::Hold,
            Op::LetGo(_) => Kind::LetGo,
            Op::Savepoint => Kind::Savepoint,
            Op::Rollback(_) => Kind::Rollback,
            Op::Release(_) => Kind::Release,
            Op::Create { .. } => Kind::Create,
            Op::Drop { .. } => Kind::Drop,
            Op::Rename { .. } => Kind::Rename,
            Op::Swap { .. } => Kind::Swap,
            Op::Put { .. } => Kind::Put,
            Op::Append { .. } => Kind::Append,
            Op::InsertIfAbsent { .. } => Kind::InsertIfAbsent,
            Op::CompareAndPut { .. } => Kind::CompareAndPut,
            Op::Delete { .. } => Kind::Delete,
            Op::DeleteRange { .. } => Kind::DeleteRange,
            Op::Trees { .. } => Kind::Trees,
            Op::Get { .. } => Kind::Get,
            Op::Scan { .. } => Kind::Scan,
            Op::Count { .. } => Kind::Count,
            Op::Rank { .. } => Kind::Rank,
            Op::Select { .. } => Kind::Select,
            Op::Sum { .. } => Kind::Sum,
            Op::LeastAndGreatest { .. } => Kind::LeastAndGreatest,
            Op::ContentHash { .. } => Kind::ContentHash,
        }
    }
}

/// Why an operation was refused. A refused operation has changed nothing.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Refusal {
    /// It needs a write to be open, and none is.
    NoWrite,
    /// A write is open, and one is open at a time.
    WriteOpen,
    /// The mark it names was never set, or has been taken away.
    NoSuchMark,
    /// The handle it names holds nothing: it was never given, or was let go.
    NoSuchHold,
    /// The tree it names is not there.
    NoSuchTree,
    /// A tree of the name it would give is there already.
    TreeThere,
    /// A field of the layout it would make a tree with is of no bytes, or of more than sixteen, or is summed and
    /// of more than eight.
    FieldUnsound,
    /// The value is too short to hold a field the tree keeps a summary of.
    ValueLacksField,
    /// The tree keeps no such summary.
    NoSuchSummary,
}

/// What can be said back.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Answer {
    /// It was done, and there is nothing more to say.
    Done,
    /// A commit was made, and this is its number.
    Committed(u64),
    /// A mark was set, and this is its number.
    Mark(usize),
    /// The newest commit is held, and this is the handle that holds it.
    Held(u64),
    /// Whether what was put, deleted or dropped was there before.
    Was(bool),
    /// Whether anything was done.
    Did(bool),
    /// A count.
    Number(u64),
    /// Trees, by name.
    Names(Vec<Name>),
    /// What is under a key, if the key is there.
    Value(Option<Value>),
    /// A key and what is under it, if there is one.
    Pair(Option<(Key, Value)>),
    /// Keys and what is under them, in the order asked for.
    Pairs(Vec<(Key, Value)>),
    /// A sum of a field, which cannot wrap: a summed field is at most eight bytes.
    Sum(u128),
    /// The least and the greatest of a field, if any key is in the range.
    LeastAndGreatest(Option<(u128, u128)>),
    /// A content hash.
    Hash(u128),
    /// It was refused, and nothing was done.
    Refused(Refusal),
}

/// One tree: what it carries and what it holds.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Tree {
    layout: Layout,
    rows: BTreeMap<Key, Value>,
}

impl Tree {
    /// Whether `value` holds every field the tree keeps a summary of.
    fn takes(&self, value: &[u8]) -> bool {
        [self.layout.sum, self.layout.least_and_greatest].into_iter().flatten().all(|field| field.of(value).is_some())
    }
}

/// Every tree, by name.
type Trees = BTreeMap<Name, Tree>;

/// What one commit left, whole: each tree's name, what it keeps a summary of, and its rows in order.
pub type State = Vec<(Name, Layout, Vec<(Key, Value)>)>;

/// A write that is open: the trees as it has them, and as they were at each mark.
#[derive(Clone, Debug)]
struct Write {
    trees: Trees,
    marks: Vec<Trees>,
}

/// The reference: every commit there has been, and the write that is open if one is.
///
/// `lift` is what the content hash is a sum of: the kernel's is a hash of the key and the value, and this takes
/// it as given so as to depend on nothing.
#[derive(Clone, Debug)]
pub struct Reference {
    lift: fn(&[u8], &[u8]) -> u128,
    /// The number of the newest commit, and what it left.
    number: u64,
    newest: Trees,
    /// What every commit since the last recovery left, by its number from that recovery's: what a crash may
    /// take the database back to.
    history: Vec<Trees>,
    /// How many commits of `history` there were before its first: the commit a recovery opened to.
    from: u64,
    /// The newest commit a caller was told is durable.
    durable: u64,
    /// What each handle holds.
    held: BTreeMap<u64, Trees>,
    handles: u64,
    write: Option<Write>,
}

impl Reference {
    /// A database with nothing committed.
    pub fn new(lift: fn(&[u8], &[u8]) -> u128) -> Reference {
        Reference {
            lift,
            number: 0,
            newest: Trees::new(),
            history: alloc::vec![Trees::new()],
            from: 0,
            durable: 0,
            held: BTreeMap::new(),
            handles: 0,
            write: None,
        }
    }

    /// A caller was told that commit `number`, and so every commit before it, is durable.
    ///
    /// # Panics
    ///
    /// If there is no such commit yet.
    pub fn acknowledged(&mut self, number: u64) {
        assert!(number <= self.number, "commit {number} is acknowledged, and the newest is {}", self.number);
        self.durable = self.durable.max(number);
    }

    /// The newest commit a caller has been told is durable.
    pub fn durable(&self) -> u64 {
        self.durable
    }

    /// The commits a recovery after a crash may open to: the newest acknowledged durable, every one after it, and
    /// none before.
    pub fn may_open_to(&self) -> core::ops::RangeInclusive<u64> {
        self.durable..=self.number
    }

    /// What commit `number` left, whole: each tree's name, what it keeps a summary of, and its rows in order.
    /// Nothing for a commit a crash can no longer take the database back to.
    pub fn state(&self, number: u64) -> Option<State> {
        if !self.may_open_to().contains(&number) {
            return None;
        }
        let at = usize::try_from(number.checked_sub(self.from)?).ok()?;
        let trees = self.history.get(at)?;
        Some(
            trees
                .iter()
                .map(|(name, tree)| (name.clone(), tree.layout, tree.rows.clone().into_iter().collect()))
                .collect(),
        )
    }

    /// The database is as a recovery left it: as commit `number` left it. Every write, hold and mark went with
    /// the processes that had them, every commit after `number` is gone, and the next commit takes the number
    /// after it.
    ///
    /// What was acknowledged durable is not moved. A recovery after every process died with the power on reads
    /// the page cache, and can open to commits no sync has covered; a loss of power before the next sync may then
    /// take the database back below `number`, to any commit from the acknowledged one on. A check that knows the
    /// commits it opened to are on the medium, as after a loss of power, or that is told the kernel published one
    /// durable, says so with [`Reference::acknowledged`].
    ///
    /// # Panics
    ///
    /// If `number` is not one a recovery may open to: before the newest acknowledged durable, or never made.
    pub fn recovered_to(&mut self, number: u64) {
        assert!(
            self.may_open_to().contains(&number),
            "a recovery opened to commit {number}, outside {:?}",
            self.may_open_to()
        );
        // What a later crash may still open to: the acknowledged commit and every one up to this.
        let kept = (self.durable - self.from) as usize..=(number - self.from) as usize;
        self.history = self.history[kept].to_vec();
        self.from = self.durable;
        self.newest = self.history.last().expect("the commit opened to is kept").clone();
        self.number = number;
        self.held.clear();
        self.write = None;
    }

    /// The number of the newest commit.
    pub fn newest(&self) -> u64 {
        self.number
    }

    /// Every handle that holds a commit, in the order they were given.
    pub fn holds(&self) -> Vec<u64> {
        self.held.keys().copied().collect()
    }

    /// How many marks the open write has, if one is open.
    pub fn marks(&self) -> Option<usize> {
        self.write.as_ref().map(|write| write.marks.len())
    }

    /// Do `op`, and say what it answers.
    pub fn ask(&mut self, op: &Op) -> Answer {
        self.answer(op).unwrap_or_else(Answer::Refused)
    }

    fn writing(&mut self) -> Result<&mut Write, Refusal> {
        self.write.as_mut().ok_or(Refusal::NoWrite)
    }

    fn read(&self, at: At) -> Result<&Trees, Refusal> {
        match at {
            At::Writing => self.write.as_ref().map(|write| &write.trees).ok_or(Refusal::NoWrite),
            At::Newest => Ok(&self.newest),
            At::Held(handle) => self.held.get(&handle).ok_or(Refusal::NoSuchHold),
        }
    }

    /// The rows of a tree as a read sees them: none, for a tree that is not there.
    fn rows(&self, at: At, tree: &[u8]) -> Result<impl DoubleEndedIterator<Item = (&Key, &Value)> + Clone, Refusal> {
        Ok(self.read(at)?.get(tree).into_iter().flat_map(|tree| tree.rows.iter()))
    }

    /// The rows of a range. A range that ends before it starts holds none.
    fn within<'a>(
        &'a self,
        at: At,
        tree: &[u8],
        range: &'a Range,
    ) -> Result<impl DoubleEndedIterator<Item = (&'a Key, &'a Value)> + Clone, Refusal> {
        let after_start = move |key: &Key| match &range.0 {
            Bound::Included(start) => key >= start,
            Bound::Excluded(start) => key > start,
            Bound::Unbounded => true,
        };
        let before_end = move |key: &Key| match &range.1 {
            Bound::Included(end) => key <= end,
            Bound::Excluded(end) => key < end,
            Bound::Unbounded => true,
        };
        Ok(self.rows(at, tree)?.filter(move |(key, _)| after_start(key) && before_end(key)))
    }

    fn layout(&self, at: At, tree: &[u8]) -> Result<Layout, Refusal> {
        Ok(self.read(at)?.get(tree).map(|tree| tree.layout).unwrap_or_default())
    }

    fn answer(&mut self, op: &Op) -> Result<Answer, Refusal> {
        Ok(match op {
            Op::Begin => {
                if self.write.is_some() {
                    return Err(Refusal::WriteOpen);
                }
                let trees = self.newest.clone();
                self.write = Some(Write { trees, marks: Vec::new() });
                Answer::Done
            }
            Op::Commit => {
                let write = self.write.take().ok_or(Refusal::NoWrite)?;
                self.newest = write.trees;
                self.history.push(self.newest.clone());
                self.number += 1;
                Answer::Committed(self.number)
            }
            Op::Abort => {
                self.write.take().ok_or(Refusal::NoWrite)?;
                Answer::Done
            }
            Op::Hold => {
                self.handles += 1;
                self.held.insert(self.handles, self.newest.clone());
                Answer::Held(self.handles)
            }
            Op::LetGo(handle) => {
                self.held.remove(handle).ok_or(Refusal::NoSuchHold)?;
                Answer::Done
            }
            Op::Savepoint => {
                let write = self.writing()?;
                write.marks.push(write.trees.clone());
                Answer::Mark(write.marks.len())
            }
            Op::Rollback(mark) | Op::Release(mark) => {
                let write = self.writing()?;
                if *mark == 0 || *mark > write.marks.len() {
                    return Err(Refusal::NoSuchMark);
                }
                let mut taken = write.marks.split_off(*mark - 1);
                if matches!(op, Op::Rollback(_)) {
                    write.trees = taken.swap_remove(0);
                }
                Answer::Done
            }
            Op::Create { tree, layout } => {
                let trees = &mut self.writing()?.trees;
                if trees.contains_key(tree) {
                    return Err(Refusal::TreeThere);
                }
                let sound = |field: Option<Field>, widest| field.is_none_or(|field| field.is_sound(widest));
                if !sound(layout.sum, 8) || !sound(layout.least_and_greatest, 16) {
                    return Err(Refusal::FieldUnsound);
                }
                trees.insert(tree.clone(), Tree { layout: *layout, rows: BTreeMap::new() });
                Answer::Done
            }
            Op::Drop { tree } => Answer::Was(self.writing()?.trees.remove(tree).is_some()),
            Op::Rename { from, to } => {
                let trees = &mut self.writing()?.trees;
                if !trees.contains_key(from) {
                    return Err(Refusal::NoSuchTree);
                }
                if trees.contains_key(to) {
                    return Err(Refusal::TreeThere);
                }
                let moved = trees.remove(from).expect("it is there");
                trees.insert(to.clone(), moved);
                Answer::Done
            }
            Op::Swap { one, other } => {
                let trees = &mut self.writing()?.trees;
                if !trees.contains_key(one) || !trees.contains_key(other) {
                    return Err(Refusal::NoSuchTree);
                }
                if one != other {
                    let held = trees.remove(one).expect("it is there");
                    let held = trees.insert(other.clone(), held).expect("it is there");
                    trees.insert(one.clone(), held);
                }
                Answer::Done
            }
            Op::Put { tree, key, value } => {
                let trees = &mut self.writing()?.trees;
                if !trees.get(tree).is_none_or(|tree| tree.takes(value)) {
                    return Err(Refusal::ValueLacksField);
                }
                Answer::Was(trees.entry(tree.clone()).or_default().rows.insert(key.clone(), value.clone()).is_some())
            }
            Op::Append { tree, key, bytes } => {
                let trees = &mut self.writing()?.trees;
                let was = trees.get(tree).and_then(|tree| tree.rows.get(key));
                let value = [was.map_or(&[][..], Vec::as_slice), bytes].concat();
                if !trees.get(tree).is_none_or(|tree| tree.takes(&value)) {
                    return Err(Refusal::ValueLacksField);
                }
                Answer::Was(trees.entry(tree.clone()).or_default().rows.insert(key.clone(), value).is_some())
            }
            Op::InsertIfAbsent { tree, key, value } => {
                let expected = None;
                let new = Some(value.clone());
                return self.answer(&Op::CompareAndPut { tree: tree.clone(), key: key.clone(), expected, new });
            }
            Op::CompareAndPut { tree, key, expected, new } => {
                let trees = &mut self.writing()?.trees;
                let held = trees.get(tree);
                if held.and_then(|tree| tree.rows.get(key)) != expected.as_ref() {
                    return Ok(Answer::Did(false));
                }
                match new {
                    Some(new) => {
                        if !held.is_none_or(|tree| tree.takes(new)) {
                            return Err(Refusal::ValueLacksField);
                        }
                        trees.entry(tree.clone()).or_default().rows.insert(key.clone(), new.clone());
                    }
                    // The key is taken away, or was not there and is not wanted: no tree is made for that.
                    None => {
                        if let Some(tree) = trees.get_mut(tree) {
                            tree.rows.remove(key);
                        }
                    }
                }
                Answer::Did(true)
            }
            Op::Delete { tree, key } => {
                let trees = &mut self.writing()?.trees;
                Answer::Was(trees.get_mut(tree).is_some_and(|tree| tree.rows.remove(key).is_some()))
            }
            Op::DeleteRange { tree, range } => {
                self.writing()?;
                let keys: Vec<Key> = self.within(At::Writing, tree, range)?.map(|(key, _)| key.clone()).collect();
                if let Some(tree) = self.writing()?.trees.get_mut(tree) {
                    for key in &keys {
                        tree.rows.remove(key);
                    }
                }
                Answer::Number(keys.len() as u64)
            }
            Op::Trees { at } => Answer::Names(self.read(*at)?.keys().cloned().collect()),
            Op::Get { at, tree, key } => {
                Answer::Value(self.read(*at)?.get(tree).and_then(|tree| tree.rows.get(key)).cloned())
            }
            Op::Scan { at, tree, range, backward, limit } => {
                let rows = self.within(*at, tree, range)?.map(|(key, value)| (key.clone(), value.clone()));
                Answer::Pairs(if *backward { rows.rev().take(*limit).collect() } else { rows.take(*limit).collect() })
            }
            Op::Count { at, tree, range } => Answer::Number(self.within(*at, tree, range)?.count() as u64),
            Op::Rank { at, tree, key } => {
                Answer::Number(self.rows(*at, tree)?.take_while(|(held, _)| *held < key).count() as u64)
            }
            Op::Select { at, tree, n } => {
                let mut rows = self.rows(*at, tree)?;
                let nth = usize::try_from(*n).ok().and_then(|n| rows.nth(n));
                Answer::Pair(nth.map(|(key, value)| (key.clone(), value.clone())))
            }
            Op::Sum { at, tree, range } => {
                let field = self.layout(*at, tree)?.sum.ok_or(Refusal::NoSuchSummary)?;
                let fields =
                    self.within(*at, tree, range)?.map(|(_, value)| field.of(value).expect("every value holds it"));
                Answer::Sum(fields.sum())
            }
            Op::LeastAndGreatest { at, tree, range } => {
                let field = self.layout(*at, tree)?.least_and_greatest.ok_or(Refusal::NoSuchSummary)?;
                let fields =
                    self.within(*at, tree, range)?.map(|(_, value)| field.of(value).expect("every value holds it"));
                Answer::LeastAndGreatest(fields.clone().min().zip(fields.max()))
            }
            Op::ContentHash { at, tree } => {
                let lifted = self.rows(*at, tree)?.map(|(key, value)| (self.lift)(key, value));
                Answer::Hash(lifted.fold(0, u128::wrapping_add))
            }
        })
    }
}
