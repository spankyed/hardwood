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
//! branches at their widest, an append rewriting one page and no more. A reading made with it says at least how
//! much smaller the journal is, not how much.
//!
//! One choice is on neither side. The file is loaded with its leaves full, as a bulk load leaves them. That puts
//! more keys in a leaf, so two operations share one more often and fewer pages are written; and a full leaf splits
//! at the first insert that grows it, which writes two.
//!
//! A text that carries an index brings more than itself. [`TextIndex`] adds what an engine on the kernel would
//! keep for one, as `docs/design.md` sketches it: a small key for each term of what was added to the text, and one
//! for each trigram the text has come to hold. That engine is elmdb's and is not designed yet, so this is the
//! sketch counted, on the same cautious side: a key a term for every flush, with nothing folded away.
//!
//! What it leaves out: leaves that merge when they empty, the pages of free-space bookkeeping, and the catalog
//! beyond one page a commit.

use std::collections::{BTreeMap, BTreeSet};

use crate::trace::{Commit, Op, Part, Tree, Value, terms, trigrams};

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
    /// every append with the bytes it adds. A read is not in it, nor are units: a unit that is undone never
    /// reaches the journal.
    pub fn record(&self, commit: &Commit) -> usize {
        let ops = commit.ops().into_iter().filter(|op| !op.reads()).map(|op| {
            self.record_op
                + match op {
                    Op::Put { key, value, .. } => key.len() + value.len as usize,
                    Op::Delete { key, .. } => key.len(),
                    Op::Append { key, more, .. } => key.len() + *more as usize,
                    Op::Get { .. } | Op::Scan { .. } => 0,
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
    /// Pages of large values: the last one of each value appended to, and every one of a value put whole.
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

    /// Do one operation, and say which leaves it wrote and how many pages of a large value: the last, for an
    /// append; all of them, for one put whole.
    fn apply(&mut self, op: &Op, wrote: &mut BTreeSet<(Tree, u64)>) -> usize {
        let (tree, key) = match op {
            Op::Put { tree, key, .. } | Op::Delete { tree, key } | Op::Append { tree, key, .. } => (*tree, key),
            Op::Get { .. } | Op::Scan { .. } => return 0,
        };
        let in_leaf = match op {
            Op::Put { value, .. } => Some(self.in_leaf(tree, value.len as usize)),
            Op::Append { then, .. } => Some(self.in_leaf(tree, then.len as usize)),
            _ => None,
        };
        let of_the_value = match op {
            Op::Append { .. } => 1,
            Op::Put { value, .. } if tree == Tree::Large => (value.len as usize).div_ceil(self.page),
            _ => 0,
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
        of_the_value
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
            written.values += self.apply(op, &mut wrote);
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

    /// How many pages the trees take: every leaf and every branch above one.
    pub fn pages(&self) -> usize {
        let fan_out = self.fan_out();
        let of_a_tree = |leaves: &Vec<Leaf>| {
            let (mut level, mut pages) = (leaves.len(), leaves.len());
            while level > 1 {
                level = level.div_ceil(fan_out);
                pages += level;
            }
            pages
        };
        self.trees.values().map(of_a_tree).sum()
    }

    /// The size of a page.
    pub fn page(&self) -> usize {
        self.page
    }
}

/// What an engine on the kernel keeps for the indexes on texts, as far as each text has been indexed.
#[derive(Debug, Clone, Default)]
pub struct TextIndex {
    /// For each text, by its key: how many of its bytes are indexed, and the trigrams it holds.
    texts: BTreeMap<Vec<u8>, (usize, BTreeSet<[u8; 3]>)>,
}

impl TextIndex {
    /// No text indexed.
    pub fn new() -> TextIndex {
        TextIndex::default()
    }

    /// The keys the index takes for what `text`, under `key`, has gained since it was last indexed.
    fn gained(&mut self, key: &[u8], text: Value) -> Vec<Op> {
        let (indexed, held) = self.texts.entry(key.to_vec()).or_default();
        let bytes = text.fill();
        if bytes.len() <= *indexed {
            return Vec::new();
        }
        // From the start of the word the last indexing stopped in: that word may have been cut short.
        let from = bytes[..*indexed].iter().rposition(|byte| !byte.is_ascii_alphabetic()).map_or(0, |at| at + 1);
        let added = &bytes[from..];
        let entity = &key[key.len().saturating_sub(8)..];
        let mut ops = Vec::new();
        for term in terms(added) {
            // Under the term, the text and where in it: two bytes for each place the term is.
            let places = added.split(|byte| !byte.is_ascii_alphabetic()).filter(|word| *word == term).count();
            let key = [b"terms/", term, b"/", entity, &(from as u32).to_be_bytes()[..]].concat();
            ops.push(Op::Put { tree: Tree::Terms, key, value: Value::new(2 * places, 0) });
        }
        for trigram in trigrams(added) {
            if held.insert(trigram) {
                let key = [b"trigrams/", &trigram[..], b"/", entity].concat();
                ops.push(Op::Put { tree: Tree::Trigrams, key, value: Value::new(0, 0) });
            }
        }
        *indexed = bytes.len();
        ops
    }

    /// `commit` with what the index takes added after each put of, or append to, a large text.
    pub fn with(&mut self, commit: &Commit) -> Commit {
        fn each(index: &mut TextIndex, parts: &[Part]) -> Vec<Part> {
            let mut with = Vec::new();
            for part in parts {
                match part {
                    Part::Unit(parts) => with.push(Part::Unit(each(index, parts))),
                    Part::Op(op) => {
                        with.push(Part::Op(op.clone()));
                        let text = match op {
                            Op::Put { tree: Tree::Large, key, value } => Some((key, *value)),
                            Op::Append { tree: Tree::Large, key, then, .. } => Some((key, *then)),
                            _ => None,
                        };
                        if let Some((key, text)) = text {
                            with.extend(index.gained(key, text).into_iter().map(Part::Op));
                        }
                    }
                }
            }
            with
        }
        Commit { parts: each(self, &commit.parts) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{Part, Shape, Trace, Value, large_key, row_key};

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
        // Put whole, it is written whole: five pages of 4 KiB for 19,400 bytes. And a read writes nothing.
        let whole = Op::Put { tree: Tree::Large, key: row_key("Message", 1), value: value.grown(400) };
        assert_eq!(layout.commit(&commit(vec![whole])).values, 5);
        let reads = vec![
            Op::Get { tree: Tree::Rows, key: row_key("Note", 1) },
            Op::Scan { tree: Tree::Rows, prefix: b"row/".to_vec() },
        ];
        assert_eq!(layout.commit(&commit(reads.clone())), Written::default());
        assert_eq!(Format::CAUTIOUS.record(&commit(reads)), 96);
    }

    #[test]
    fn an_indexed_text_brings_a_key_for_each_term_added_and_each_trigram_it_had_not() {
        let mut index = TextIndex::new();
        let key = large_key("Message", "text", 9);
        let text = Value::new(400, 5);
        let put = commit(vec![put(1, 100), Op::Put { tree: Tree::Large, key: key.clone(), value: text }]);
        let with = index.with(&put);
        let (added_terms, added_trigrams) = (terms(&text.fill()).len(), trigrams(&text.fill()).len());
        let count = |commit: &Commit, tree| {
            commit.ops().into_iter().filter(|op| matches!(op, Op::Put { tree: of, .. } if *of == tree)).count()
        };
        assert_eq!((count(&with, Tree::Terms), count(&with, Tree::Trigrams)), (added_terms, added_trigrams));
        // What was there is as it was, in its place, and the index's keys follow the text they are for.
        assert_eq!(with.ops()[..2], put.ops()[..]);
        // The same text again brings nothing; more of it brings the terms of what was added, and only the
        // trigrams the text did not hold.
        assert_eq!(index.with(&put).ops().len(), 2);
        let grown = text.grown(80);
        let append = commit(vec![Op::Append { tree: Tree::Large, key, more: 80, then: grown }]);
        let more = index.with(&append);
        assert!((5..=20).contains(&count(&more, Tree::Terms)), "{}", count(&more, Tree::Terms));
        let new_trigrams = trigrams(&grown.fill()).len() - added_trigrams;
        assert_eq!(count(&more, Tree::Trigrams), new_trigrams);
        // A unit's operations stay in their unit.
        let unit = Commit { parts: vec![Part::Unit(append.parts.clone())] };
        assert_eq!(TextIndex::new().with(&unit).depth(), 2);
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
        // One leaf and nothing above it; 65 leaves of 63 children a branch and so two branches and a root.
        let mut layout = Layout::new(4096, Format::CAUTIOUS);
        layout.commit(&commit(vec![put(1, 100)]));
        assert_eq!(layout.pages(), 1);
        for number in 0..3000 {
            layout.commit(&commit(vec![put(number, 100)]));
        }
        let (leaves, levels) = layout.shape_of(Tree::Rows);
        assert_eq!(levels, 2);
        assert_eq!(layout.pages(), leaves + leaves.div_ceil(63) + 1);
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
