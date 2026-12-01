//! Where a trace's keys would lie in the kernel's trees, and what a commit of it would write.
//!
//! Two readings count bytes and take no time: what a commit puts in the journal against what it makes the data
//! file write, and how both move with the page size. Neither needs the kernel, which is not built. They need to
//! know which pages a commit touches, and that follows from the keys, their sizes and the size of a page.
//!
//! [`Layout`] holds each tree of a trace as leaves of keys, split as a tree splits them, and gives for a commit
//! the pages a copy-on-write tree would write: every leaf an operation lands in and every branch above one, up to
//! the root. [`Format`] is the sizes the count is made with.
//!
//! The kernel's formats are not fixed yet. Where one is open, [`Format::CAUTIOUS`] takes the side that makes the
//! journal look worse beside the data file: a record's header at its largest, a put journaled as the whole value,
//! leaves loaded full, branches at their widest, an append rewriting one page and no more. A reading made with it
//! says at least how much smaller the journal is, not how much.
//!
//! What it leaves out: leaves that merge when they empty, the pages of free-space bookkeeping, and the catalog
//! beyond one page a commit.

use std::collections::{BTreeMap, BTreeSet};

use crate::trace::{Commit, Op, Tree};

/// The sizes a count is made with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// What a journal record carries besides its operations: its kind and length, its sequence number and the
    /// durable one, its epoch, the chain hash, the content hash and a checksum.
    pub record_header: usize,
    /// What an operation carries in a record besides its key and its bytes: its kind, its tree, two lengths.
    pub record_op: usize,
    /// A page's header.
    pub page_header: usize,
    /// What a leaf holds for an entry besides the key's bytes and the value's: offsets and lengths.
    pub leaf_entry: usize,
    /// What a branch holds for a child: the six facts of `docs/design.md`, the child's page, and a separator.
    pub branch_entry: usize,
    /// What a leaf holds for a value that is not inline: its length and where its extents are.
    pub large_value: usize,
}

impl Format {
    /// Each open size on the side that makes the journal look worse.
    ///
    /// - The header has two 32-byte hashes, where the design has not said how wide they are.
    /// - A branch entry has the design's 48 bytes of facts, 8 for the page, and 8 of separator, where a real
    ///   separator is at least that for these keys: wider branches, fewer pages written.
    pub const CAUTIOUS: Format =
        Format { record_header: 96, record_op: 8, page_header: 32, leaf_entry: 8, branch_entry: 64, large_value: 32 };

    /// The bytes of the journal record that holds `commit`: every key whole, every put with its whole value,
    /// every append with the bytes it adds. Units are not in it: a unit that is undone never reaches the journal.
    pub fn record(&self, commit: &Commit) -> usize {
        let ops = commit.ops().into_iter().map(|op| {
            self.record_op
                + match op {
                    Op::Put { key, value, .. } => key.len() + value.len as usize,
                    Op::Delete { key, .. } => key.len(),
                    Op::Append { key, more, .. } => key.len() + *more as usize,
                }
        });
        self.record_header + ops.sum::<usize>()
    }
}

/// A leaf: keys in order, each with the bytes its value takes in the leaf.
#[derive(Debug, Clone)]
struct Leaf {
    id: u64,
    entries: Vec<(Vec<u8>, usize)>,
}

impl Leaf {
    /// The bytes the leaf takes: its header, the prefix every key shares, stored once, and each entry.
    fn bytes(&self, format: &Format) -> usize {
        let (Some((first, _)), Some((last, _))) = (self.entries.first(), self.entries.last()) else {
            return format.page_header;
        };
        let shared = first.iter().zip(last).take_while(|(a, b)| a == b).count();
        let entries = self.entries.iter().map(|(key, value)| format.leaf_entry + key.len() - shared + value);
        format.page_header + shared + entries.sum::<usize>()
    }
}

/// What a commit would write, in pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Written {
    /// Leaves of trees.
    pub leaves: usize,
    /// Branches above them, roots included.
    pub branches: usize,
    /// Pages of large values: the last one of each value appended to.
    pub values: usize,
    /// The catalog's page, written when any tree's root is.
    pub catalog: usize,
}

impl Written {
    /// Every page.
    pub fn pages(&self) -> usize {
        self.leaves + self.branches + self.values + self.catalog
    }
}

/// The trees of a trace, laid out in pages of one size.
#[derive(Debug, Clone)]
pub struct Layout {
    page: usize,
    format: Format,
    trees: BTreeMap<Tree, Vec<Leaf>>,
    next: u64,
}

impl Layout {
    /// Nothing, in pages of `page` bytes.
    pub fn new(page: usize, format: Format) -> Layout {
        assert!(page >= 1024 && page.is_power_of_two(), "a page is a power of two, of a kibibyte or more");
        Layout { page, format, trees: BTreeMap::new(), next: 0 }
    }

    /// The bytes a value takes in its leaf: itself, up to a quarter of a page, and past that only where it is.
    fn in_leaf(&self, tree: Tree, len: usize) -> usize {
        if tree == Tree::Large || len > self.page / 4 { self.format.large_value } else { len }
    }

    /// How many children a branch has room for.
    fn fan_out(&self) -> usize {
        (self.page - self.format.page_header) / self.format.branch_entry
    }

    /// The leaf a key is in or would go in.
    fn leaf_of(leaves: &[Leaf], key: &[u8]) -> usize {
        leaves
            .partition_point(|leaf| leaf.entries.first().is_some_and(|(first, _)| first.as_slice() <= key))
            .saturating_sub(1)
    }

    /// Do one operation, and say which leaves it wrote and whether it rewrote the last page of a large value.
    fn apply(&mut self, op: &Op, wrote: &mut BTreeSet<(Tree, u64)>) -> bool {
        let (tree, key) = match op {
            Op::Put { tree, key, .. } | Op::Delete { tree, key } | Op::Append { tree, key, .. } => (*tree, key),
        };
        let in_leaf = match op {
            Op::Put { value, .. } => Some(self.in_leaf(tree, value.len as usize)),
            Op::Append { then, .. } => Some(self.in_leaf(tree, then.len as usize)),
            Op::Delete { .. } => None,
        };
        let (page, format) = (self.page, self.format);
        let leaves = self.trees.entry(tree).or_default();
        if leaves.is_empty() {
            leaves.push(Leaf { id: self.next, entries: Vec::new() });
            self.next += 1;
        }
        let at = Layout::leaf_of(leaves, key);
        let leaf = &mut leaves[at];
        let place = leaf.entries.binary_search_by(|(held, _)| held.as_slice().cmp(key));
        match (place, in_leaf) {
            (Ok(place), Some(bytes)) => leaf.entries[place].1 = bytes,
            (Err(place), Some(bytes)) => leaf.entries.insert(place, (key.clone(), bytes)),
            (Ok(place), None) => {
                leaf.entries.remove(place);
            }
            (Err(_), None) => {}
        }
        wrote.insert((tree, leaf.id));
        if leaf.bytes(&format) > page && leaf.entries.len() > 1 {
            // Split where the bytes are halved, as a tree does, and both halves are written.
            let half = leaf.entries.len() / 2;
            let right = Leaf { id: self.next, entries: leaf.entries.split_off(half) };
            self.next += 1;
            wrote.insert((tree, right.id));
            leaves.insert(at + 1, right);
        } else if leaf.entries.is_empty() && leaves.len() > 1 {
            leaves.remove(at);
        }
        matches!(op, Op::Append { .. })
    }

    /// Load commits whose pages are not counted: the file as it stands before what is read. Leaves are left as
    /// full as their keys allow, as a bulk load builds them, by loading every key and then packing.
    pub fn load(&mut self, commits: &[Commit]) {
        let mut wrote = BTreeSet::new();
        for commit in commits {
            for op in commit.ops() {
                self.apply(op, &mut wrote);
            }
        }
        let (page, format) = (self.page, self.format);
        for leaves in self.trees.values_mut() {
            let entries: Vec<(Vec<u8>, usize)> = leaves.drain(..).flat_map(|leaf| leaf.entries).collect();
            let mut leaf = Leaf { id: self.next, entries: Vec::new() };
            for entry in entries {
                leaf.entries.push(entry);
                if leaf.bytes(&format) > page && leaf.entries.len() > 1 {
                    let over = leaf.entries.pop().expect("it was just pushed");
                    self.next += 1;
                    leaves.push(std::mem::replace(&mut leaf, Leaf { id: self.next, entries: vec![over] }));
                }
            }
            self.next += 1;
            leaves.push(leaf);
        }
    }

    /// Do a commit, and say what it would write.
    pub fn commit(&mut self, commit: &Commit) -> Written {
        let mut wrote = BTreeSet::new();
        let mut written = Written::default();
        for op in commit.ops() {
            written.values += usize::from(self.apply(op, &mut wrote));
        }
        let fan_out = self.fan_out();
        for (tree, leaves) in &self.trees {
            // Where each written leaf now is, and from that the branch above it at each level.
            let mut level: BTreeSet<usize> = leaves
                .iter()
                .enumerate()
                .filter(|(_, leaf)| wrote.contains(&(*tree, leaf.id)))
                .map(|(at, _)| at)
                .collect();
            if level.is_empty() {
                continue;
            }
            written.leaves += level.len();
            let mut pages = leaves.len();
            while pages > 1 {
                level = level.into_iter().map(|at| at / fan_out).collect();
                pages = pages.div_ceil(fan_out);
                written.branches += level.len();
            }
            written.catalog = 1;
        }
        written
    }

    /// How many leaves a tree has, and how many levels of branch above them.
    pub fn shape_of(&self, tree: Tree) -> (usize, usize) {
        let leaves = self.trees.get(&tree).map_or(0, Vec::len);
        let (mut pages, mut levels) = (leaves, 0);
        while pages > 1 {
            pages = pages.div_ceil(self.fan_out());
            levels += 1;
        }
        (leaves, levels)
    }

    /// The size of a page.
    pub fn page(&self) -> usize {
        self.page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{Part, Shape, Trace, Value, row_key};

    fn put(number: u64, len: usize) -> Op {
        Op::Put { tree: Tree::Rows, key: row_key("Note", number), value: Value::new(len, number) }
    }

    fn commit(ops: Vec<Op>) -> Commit {
        Commit { parts: ops.into_iter().map(Part::Op).collect() }
    }

    #[test]
    fn a_record_is_its_header_and_each_operation_with_its_key_and_the_bytes_it_brings() {
        let format = Format::CAUTIOUS;
        let key = row_key("Note", 1);
        let value = Value::new(100, 1);
        let ops = vec![
            put(1, 100),
            Op::Delete { tree: Tree::Rows, key: key.clone() },
            Op::Append { tree: Tree::Large, key: key.clone(), more: 7, then: value.grown(7) },
        ];
        let unit = Commit { parts: vec![Part::Unit(ops.iter().cloned().map(Part::Op).collect())] };
        let expected = 96 + (8 + key.len() + 100) + (8 + key.len()) + (8 + key.len() + 7);
        assert_eq!(format.record(&commit(ops)), expected);
        // The units a commit was made in are not in its record.
        assert_eq!(format.record(&unit), expected);
        assert_eq!(format.record(&commit(Vec::new())), 96);
    }

    #[test]
    fn one_put_into_a_tree_of_one_leaf_writes_the_leaf_and_the_catalog() {
        let mut layout = Layout::new(4096, Format::CAUTIOUS);
        let written = layout.commit(&commit(vec![put(1, 100)]));
        assert_eq!(written, Written { leaves: 1, branches: 0, values: 0, catalog: 1 });
        assert_eq!(layout.shape_of(Tree::Rows), (1, 0));
        assert_eq!(layout.commit(&commit(Vec::new())), Written::default());
    }

    #[test]
    fn a_leaf_that_overflows_splits_and_a_put_then_writes_its_leaf_and_the_root_above() {
        let mut layout = Layout::new(4096, Format::CAUTIOUS);
        // The keys share all but their last byte, so an entry is 8, that byte and 100: 37 fit beside the header
        // and the 16 bytes shared, and the 38th splits the leaf in two halves of 19.
        for number in 0..37 {
            layout.commit(&commit(vec![put(number, 100)]));
        }
        assert_eq!(layout.shape_of(Tree::Rows), (1, 0));
        let split = layout.commit(&commit(vec![put(37, 100)]));
        assert_eq!(split, Written { leaves: 2, branches: 1, values: 0, catalog: 1 });
        assert_eq!(layout.shape_of(Tree::Rows), (2, 1));
        let written = layout.commit(&commit(vec![put(0, 100)]));
        assert_eq!(written, Written { leaves: 1, branches: 1, values: 0, catalog: 1 });
        // Two puts in one leaf write it once; two in two leaves write both, under one root.
        assert_eq!(layout.commit(&commit(vec![put(0, 100), put(1, 100)])).leaves, 1);
        let both = layout.commit(&commit(vec![put(0, 100), put(37, 100)]));
        assert_eq!((both.leaves, both.branches), (2, 1));
        // A key deleted leaves its leaf written, and the last key of a leaf takes the leaf with it.
        let gone = Op::Delete { tree: Tree::Rows, key: row_key("Note", 0) };
        assert_eq!(layout.commit(&commit(vec![gone])).leaves, 1);
        for number in 1..19 {
            layout.commit(&commit(vec![Op::Delete { tree: Tree::Rows, key: row_key("Note", number) }]));
        }
        assert_eq!(layout.shape_of(Tree::Rows), (1, 0));
    }

    #[test]
    fn a_value_past_a_quarter_of_a_page_is_not_in_its_leaf_and_an_append_writes_one_page_of_it() {
        let mut layout = Layout::new(4096, Format::CAUTIOUS);
        // A hundred values of 2 KiB would take fifty leaves if they were inline.
        for number in 0..100 {
            layout.commit(&commit(vec![put(number, 2048)]));
        }
        assert_eq!(layout.shape_of(Tree::Rows), (2, 1));
        let key = row_key("Message", 1);
        let value = Value::new(19_000, 1);
        layout.commit(&commit(vec![Op::Put { tree: Tree::Large, key: key.clone(), value }]));
        let append = Op::Append { tree: Tree::Large, key, more: 400, then: value.grown(400) };
        assert_eq!(layout.commit(&commit(vec![append])), Written { leaves: 1, branches: 0, values: 1, catalog: 1 });
    }

    #[test]
    fn a_loaded_tree_has_full_leaves_and_bigger_pages_make_it_shallower() {
        let load = Trace::new(Shape::APACK).load();
        let shapes = [4096, 16384].map(|page| {
            let mut layout = Layout::new(page, Format::CAUTIOUS);
            layout.load(&load);
            layout.shape_of(Tree::Rows)
        });
        let [(small_leaves, small_levels), (large_leaves, large_levels)] = shapes;
        // 68,600 rows of about 185 bytes, 8 of entry and the few bytes of key a leaf does not share: some
        // 13.5 MB, in pages that are nearly full.
        assert!((3300..3500).contains(&small_leaves), "{small_leaves}");
        assert!((820..880).contains(&large_leaves), "{large_leaves}");
        assert_eq!((small_levels, large_levels), (2, 2));
    }

    #[test]
    fn a_step_of_ten_handlers_writes_about_a_leaf_a_row_and_far_more_than_its_record() {
        let mut trace = Trace::new(Shape::APACK);
        let mut layout = Layout::new(16384, Format::CAUTIOUS);
        layout.load(&trace.load());
        let step = trace.step();
        let written = layout.commit(&step);
        // Ten rows, new or changed, each in a leaf of its own more often than not, and their index entries.
        assert!((8..=24).contains(&written.leaves), "{written:?}");
        assert!(written.pages() * 16384 > 20 * Format::CAUTIOUS.record(&step), "{written:?}");
    }
}
