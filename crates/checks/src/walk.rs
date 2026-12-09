//! A walk of the file that does not use the kernel.
//!
//! The harness asks the kernel what it holds and compares the answers with the reference's. That says nothing of
//! the pages themselves: a tree can answer every read rightly from pages that are in the wrong place, counted
//! wrongly, or lost. This reads the file's bytes with `hardwood-format` and nothing else of the kernel's, from a
//! root it is given, and says what is there. If the kernel were asked to count its own pages, the check would
//! agree with whatever the kernel believes.
//!
//! **What it holds of every tree it walks:**
//!
//! - every page is whole: its checksum is its bytes', and every cell or entry lies within it;
//! - a page is what its parent says: the checksum and the stamp the parent carries are the page's own;
//! - a page is of the kind its level says: a leaf at the bottom, a branch above, and so every leaf as deep as
//!   every other;
//! - keys are in order, each greater than the one before, across leaves as within them;
//! - every key under an entry is at or after the entry's separator and before the next one's;
//! - a branch's first separator is its fence: the separator its parent holds for it, and nothing on the
//!   leftmost spine;
//! - what a parent says is under a child is under it: how many keys, what they hash to, and the sum and the
//!   least and greatest of the fields the tree keeps those of;
//! - bytes in pages of their own, a big value or the rest of a long key, hash to what their cell says, and of a value
//!   with a head, the head is whole, of that length and hash, and lists runs that hold it;
//! - no page is reached twice.
//!
//! **And of the file as a whole** ([`accounted`]): every page is exactly one of the file's own, reached from the
//! newest commit, waiting, or free; and no page a held commit reaches is free.

use std::collections::{BTreeMap, BTreeSet};

use hardwood_format::branch::{Branch, Child};
use hardwood_format::catalog::{self, Field, Layout};
use hardwood_format::file;
use hardwood_format::hash::Blake3;
use hardwood_format::head::Head;
use hardwood_format::leaf::{Leaf, Part, Spill};
use hardwood_format::page::{self, Kind};
use hardwood_format::seq::Seq;
use hardwood_format::space::{self, Before};

/// What a walk of one commit found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Walked {
    /// Every page reached, the pages of values and of long keys among them.
    pub reached: BTreeSet<u64>,
    /// How many trees the catalog names.
    pub trees: u64,
    /// How many levels the deepest tree has, the catalog among them: one for a leaf alone.
    pub deepest: u8,
    /// How many leaves and how many branches were read.
    pub leaves: u64,
    /// See `leaves`.
    pub branches: u64,
    /// How many pages hold bytes that lie in pages of their own.
    pub spilled: u64,
    /// Each run of pages that holds such bytes: its first page and how many.
    pub runs: Vec<(u64, u64)>,
    /// The fewest entries any branch had, if there was a branch.
    pub narrowest: Option<usize>,
    /// How many branch entries carried a summary that was held to what their rows come to.
    pub summaries: u64,
}

/// What the content hash is a sum of, written here from what the kernel says it is and not by calling it: the
/// hash of a key's length as eight bytes, the key and the value, as a number.
fn lift(key: &[u8], value: &[u8]) -> u128 {
    // A value longer than a cell of the smallest page may hold is there by its own hash, and the top bit of the length
    // says that it is.
    let (length, hashed) = match value.len() > 1024 {
        true => (key.len() as u64 | 1 << 63, Some(Blake3::of(value))),
        false => (key.len() as u64, None),
    };
    let mut hash = Blake3::new();
    hash.update(&length.to_le_bytes());
    hash.update(key);
    hash.update(hashed.as_ref().map_or(value, |hashed| hashed.as_slice()));
    u128::from_le_bytes(hash.finish_128())
}

/// What is done with each row of a tree as it is walked: its key and its value.
type Row<'r> = dyn FnMut(&[u8], &[u8]) -> Result<(), String> + 'r;

/// The file, and what has been found of it so far.
struct Walk<'f> {
    file: &'f [u8],
    page: usize,
    found: Walked,
    /// The summaries the tree being walked keeps, if that is known: every entry's summary is then held to what
    /// is under it.
    layout: Option<Layout>,
}

/// What is under a page: how many keys, what they hash to, and the last of them if there is one.
struct Under {
    count: u64,
    hash: u128,
    /// The sum of the field the tree sums, over the rows, wrapping; and the least and the greatest of the field
    /// it keeps those of. With no rows the least is all ones and the greatest nothing.
    sum: u128,
    least: u128,
    greatest: u128,
}

impl Under {
    const NOTHING: Under = Under { count: 0, hash: 0, sum: 0, least: u128::MAX, greatest: 0 };

    fn and(&mut self, more: &Under) {
        self.count += more.count;
        self.hash = self.hash.wrapping_add(more.hash);
        self.sum = self.sum.wrapping_add(more.sum);
        self.least = self.least.min(more.least);
        self.greatest = self.greatest.max(more.greatest);
    }

    /// The summary as an entry stores it for a tree of `layout`: the sum if it is kept, sixteen bytes with the
    /// least significant first; then the least and the greatest if those are, the same way.
    fn summary(&self, layout: &Layout) -> Vec<u8> {
        let mut bytes = Vec::new();
        if layout.sum.is_some() {
            bytes.extend_from_slice(&self.sum.to_le_bytes());
        }
        if layout.least_and_greatest.is_some() {
            bytes.extend_from_slice(&self.least.to_le_bytes());
            bytes.extend_from_slice(&self.greatest.to_le_bytes());
        }
        bytes
    }
}

/// A field of a value: so many bytes at a place, an unsigned number with its first byte the most significant.
fn field(of: Field, value: &[u8]) -> Result<u128, String> {
    let (at, width) = (usize::from(of.at), usize::from(of.width));
    let bytes = value.get(at..at + width).ok_or("a value is too short for a field its tree keeps a summary of")?;
    Ok(bytes.iter().fold(0, |number, byte| (number << 8) | u128::from(*byte)))
}

impl<'f> Walk<'f> {
    fn new(file: &'f [u8]) -> Result<Walk<'f>, String> {
        let header = file::Header::from_bytes(file).map_err(|why| format!("the file's header: {why}"))?;
        Ok(Walk { file, page: header.page_size() as usize, found: Walked::default(), layout: None })
    }

    /// The bytes of `pages` pages from `first`, reached now and not before.
    fn pages(&mut self, first: u64, pages: u64, what: &str) -> Result<&'f [u8], String> {
        for number in first..first + pages {
            if number == 0 {
                return Err(format!("{what} is at page 0, which is the file's own"));
            }
            if !self.found.reached.insert(number) {
                return Err(format!("page {number} is reached twice: the second time as {what}"));
            }
        }
        let (start, end) = (first as usize * self.page, (first + pages) as usize * self.page);
        self.file
            .get(start..end)
            .ok_or_else(|| format!("{what}, pages {first} to {}, is past the end of the file", first + pages))
    }

    /// A key or a value whole: what its cell holds, and what lies in pages of its own, held to its hash.
    fn whole(&mut self, before: &[u8], part: &Part<'_>, what: &str) -> Result<Vec<u8>, String> {
        let mut bytes = [before, part.here].concat();
        if let Some(spill) = part.rest {
            let at = spill.page.get();
            let runs: Vec<(u64, u64)> = if spill.head {
                let page = self.pages(at, 1, "a big value's head")?;
                let head = Head::read(page).map_err(|why| format!("the head of {what} at page {at}: {why}"))?;
                if (head.len(), head.hash()) != (spill.len, spill.hash) {
                    return Err(format!("the head at page {at} is of another length or hash than its cell says"));
                }
                head.runs().map(|run| (run.page.get(), run.pages)).collect()
            } else {
                vec![(at, spill.len.div_ceil(self.page as u64))]
            };
            let mut run = Vec::new();
            for (first, pages) in runs {
                run.extend_from_slice(self.pages(first, pages, what)?);
                self.found.spilled += pages;
                self.found.runs.push((first, pages));
            }
            let spilled = &run[..spill.len as usize];
            if Blake3::of(spilled) != spill.hash {
                return Err(format!("{what} at page {at} does not hash to what its cell says"));
            }
            if run[spill.len as usize..].iter().any(|byte| *byte != 0) {
                return Err(format!("{what} at page {at} is not followed by zeros to the end of its last page"));
            }
            bytes.extend_from_slice(spilled);
        }
        Ok(bytes)
    }

    /// Walk the subtree a parent says is at `child`, `levels` levels of it, giving each row to `row`.
    ///
    /// `fence` is the separator the parent holds for it, if it has a parent that says: every key under it is at
    /// or after that. `last` is the last key seen so far in the tree, which every key here comes after.
    fn under(
        &mut self,
        child: &Child,
        levels: u8,
        fence: Option<&[u8]>,
        last: &mut Option<Vec<u8>>,
        row: &mut Row<'_>,
    ) -> Result<Under, String> {
        let number = child.page.get();
        if levels == 0 {
            return Err(format!("page {number} is below the level its tree's height puts its leaves at"));
        }
        let bytes = self.pages(number, 1, "a page of a tree")?;
        let header = page::check(bytes).map_err(|why| format!("page {number} is not whole: {why}"))?;
        let carried = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if carried != child.checksum || header.stamp != child.stamp {
            return Err(format!("page {number} is not the page its parent has: it carries another checksum or stamp"));
        }
        let expected = if levels == 1 { Kind::Leaf } else { Kind::Branch };
        if header.kind != expected {
            return Err(format!("page {number} is a {:?}, {levels} levels above the bottom of its tree", header.kind));
        }
        let mut under = Under::NOTHING;
        if levels == 1 {
            let leaf = Leaf::whole(bytes).map_err(|why| format!("leaf {number}: {why}"))?;
            self.found.leaves += 1;
            for cell in leaf.cells() {
                let cell = cell.map_err(|why| format!("leaf {number}: {why}"))?;
                let key = self.whole(leaf.prefix(), &cell.key, "the rest of a long key")?;
                let value = self.whole(&[], &cell.value, "a big value")?;
                if last.as_ref().is_some_and(|last| *last >= key) {
                    return Err(format!("leaf {number} has a key that does not come after the key before it"));
                }
                if fence.is_some_and(|fence| key.as_slice() < fence) {
                    return Err(format!("leaf {number} has a key before the separator its parent holds for it"));
                }
                row(&key, &value)?;
                let mut one = Under { count: 1, hash: lift(&key, &value), ..Under::NOTHING };
                if let Some(layout) = self.layout {
                    if let Some(summed) = layout.sum {
                        one.sum = field(summed, &value).map_err(|what| format!("leaf {number}: {what}"))?;
                    }
                    if let Some(kept) = layout.least_and_greatest {
                        let number = field(kept, &value).map_err(|what| format!("leaf {number}: {what}"))?;
                        (one.least, one.greatest) = (number, number);
                    }
                }
                under.and(&one);
                *last = Some(key);
            }
            return Ok(under);
        }
        let branch = Branch::whole(bytes).map_err(|why| format!("branch {number}: {why}"))?;
        self.found.branches += 1;
        self.found.narrowest = Some(self.found.narrowest.map_or(branch.len(), |narrowest| narrowest.min(branch.len())));
        if branch.is_empty() {
            return Err(format!("branch {number} has no entry"));
        }
        let mut before: Option<Vec<u8>> = None;
        for (nth, entry) in branch.entries().enumerate() {
            let entry = entry.map_err(|why| format!("branch {number}: {why}"))?;
            let separator = self.whole(branch.prefix(), &entry.key, "the rest of a long separator")?;
            match (&before, fence) {
                // The first separator is the fence: what the parent holds for this branch.
                (None, Some(fence)) if separator != fence => {
                    return Err(format!(
                        "branch {number}'s first separator is not the separator its parent holds for it"
                    ));
                }
                (Some(before), _) if *before >= separator => {
                    return Err(format!("branch {number}'s separators are not in order at entry {nth}"));
                }
                _ => {}
            }
            // A key under an entry comes after every key under the entries before it, and so before the next
            // entry's separator: `last` carries that across.
            if last.as_ref().is_some_and(|last| nth > 0 && *last >= separator) {
                return Err(format!(
                    "branch {number}: a key under entry {} is at or after entry {nth}'s separator",
                    nth - 1
                ));
            }
            let below = self.under(&entry.child, levels - 1, Some(&separator), last, row)?;
            if below.count != entry.child.count || below.hash != u128::from_le_bytes(entry.child.hash) {
                return Err(format!(
                    "branch {number} says {} keys are under page {}, and {} are, or they hash to something else",
                    entry.child.count,
                    entry.child.page.get(),
                    below.count
                ));
            }
            self.found.summaries += u64::from(!entry.summary.is_empty());
            if let Some(layout) = self.layout
                && entry.summary != below.summary(&layout)
            {
                return Err(format!(
                    "branch {number}'s summary of page {} is not what its rows come to",
                    entry.child.page.get()
                ));
            }
            under.and(&below);
            before = Some(separator);
        }
        Ok(under)
    }

    /// Walk a whole tree from what is said of its root, and hold what is found under it to that.
    fn tree(
        &mut self,
        root: &Child,
        height: u8,
        layout: Layout,
        summary: &[u8],
        row: &mut Row<'_>,
    ) -> Result<(), String> {
        self.found.deepest = self.found.deepest.max(height);
        self.layout = Some(layout);
        // Down the leftmost spine the fence is of no bytes, which every key is at or after.
        let under = self.under(root, height, Some(&[]), &mut None, row);
        self.layout = None;
        let under = under?;
        if under.count != root.count || under.hash != u128::from_le_bytes(root.hash) {
            return Err(format!(
                "a tree whose root is page {} is said to hold {} keys, and holds {}, or they hash to something else",
                root.page.get(),
                root.count,
                under.count
            ));
        }
        if summary != under.summary(&layout) {
            return Err(format!(
                "the summary of the tree whose root is page {} is not what its rows come to",
                root.page.get()
            ));
        }
        Ok(())
    }
}

/// Walk a commit from its catalog's root and the catalog's height, or from none for a commit with no tree.
///
/// # Errors
///
/// The first thing found that is not as the module says every tree is.
pub fn walk(file: &[u8], root: Option<(Child, u8)>) -> Result<Walked, String> {
    let mut walk = Walk::new(file)?;
    let Some((catalog, height)) = root else { return Ok(walk.found) };
    // The catalog's rows are read first and its trees walked after: a tree's pages are reached once, and a row
    // borrows nothing of the walk.
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    // The catalog keeps no summary but its count and its hash.
    walk.tree(&catalog, height, Layout::default(), &[], &mut |name, entry| {
        entries.push((name.to_vec(), entry.to_vec()));
        Ok(())
    })?;
    for (name, bytes) in entries {
        let named = String::from_utf8_lossy(&name[..name.len().min(40)]).into_owned();
        let entry = catalog::Entry::read(&bytes).map_err(|why| format!("the catalog's entry for {named}: {why}"))?;
        walk.found.trees += 1;
        match entry.root {
            None if entry.count != 0 || entry.height != 0 || entry.hash != [0; 16] => {
                return Err(format!("tree {named} has no root and is said to hold something"));
            }
            None => {}
            Some((page, checksum, stamp)) => {
                // What the entry says of the root is what a parent would: the interval is the tree's, not a
                // page's, and the walk does not read it.
                let root =
                    Child { page, checksum, stamp, interval: entry.swapped, count: entry.count, hash: entry.hash };
                walk.tree(&root, entry.height, entry.layout, entry.summary, &mut |_, _| Ok(()))
                    .map_err(|what| format!("tree {named}: {what}"))?;
            }
        }
    }
    Ok(walk.found)
}

/// The pages under a subtree a commit stopped using whole: every page of it, by the same walk, with nothing said
/// of what its keys come after.
///
/// # Errors
///
/// As [`walk`].
pub fn pages_under(file: &[u8], root: &Child, levels: u8) -> Result<BTreeSet<u64>, String> {
    let mut walk = Walk::new(file)?;
    let under = walk.under(root, levels, None, &mut None, &mut |_, _| Ok(()))?;
    if under.count != root.count || under.hash != u128::from_le_bytes(root.hash) {
        return Err(format!(
            "a subtree at page {} is said to hold {} keys, and holds {}, or they hash to something else",
            root.page.get(),
            root.count,
            under.count
        ));
    }
    Ok(walk.found.reached)
}

/// A page of a tree and the keys it covers: from the separator its parent holds for it to the next one, or to its
/// parent's end, as the parent's entries say and not as the page's own keys do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Its number.
    pub page: u64,
    /// The commit that wrote it.
    pub stamp: Seq,
    /// How far above the bottom it is: 1 for a leaf.
    pub level: u8,
    /// The first key it covers: none down the leftmost spine.
    pub from: Vec<u8>,
    /// The key it covers up to and not including: none down the rightmost.
    pub to: Option<Vec<u8>>,
}

/// One tree of one commit as its pages lie: what its catalog entry says of when it was made and last swapped or gave
/// way, and every page under its root with the keys it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spans {
    /// The commit that made it.
    pub created: Seq,
    /// The commit that last swapped it in, named it again or had its root give way.
    pub swapped: Seq,
    /// Its pages, a parent before its children: none if it holds nothing.
    pub pages: Vec<Span>,
}

impl Walk<'_> {
    /// The pages under `number`, `levels` levels of them, which covers the keys from `from` to `to`.
    fn spans(
        &mut self,
        number: u64,
        levels: u8,
        from: Vec<u8>,
        to: Option<Vec<u8>>,
        into: &mut Vec<Span>,
    ) -> Result<(), String> {
        let bytes = self.pages(number, 1, "a page of a tree")?;
        let header = page::check(bytes).map_err(|why| format!("page {number} is not whole: {why}"))?;
        into.push(Span { page: number, stamp: header.stamp, level: levels, from: from.clone(), to: to.clone() });
        if levels == 1 {
            return Ok(());
        }
        let branch = Branch::whole(bytes).map_err(|why| format!("branch {number}: {why}"))?;
        let mut entries = Vec::new();
        for entry in branch.entries() {
            let entry = entry.map_err(|why| format!("branch {number}: {why}"))?;
            let separator = self.whole(branch.prefix(), &entry.key, "the rest of a long separator")?;
            entries.push((separator, entry.child.page.get()));
        }
        for (nth, (separator, child)) in entries.iter().enumerate() {
            // The first separator is the fence, the parent's own for this branch: what it covers begins where the
            // branch's does.
            let begins = if nth == 0 { from.clone() } else { separator.clone() };
            let ends = entries.get(nth + 1).map_or_else(|| to.clone(), |(next, _)| Some(next.clone()));
            self.spans(*child, levels - 1, begins, ends, into)?;
        }
        Ok(())
    }
}

/// The tree `name` of the commit whose catalog's root is `catalog`, as its pages lie, read from the file without the
/// kernel: none if the commit has no such tree.
///
/// # Errors
///
/// A page that is not whole, or a catalog entry that is not one.
pub fn spans(file: &[u8], catalog: Option<(Child, u8)>, name: &[u8]) -> Result<Option<Spans>, String> {
    let mut walk = Walk::new(file)?;
    let Some((catalog, height)) = catalog else { return Ok(None) };
    let mut found = None;
    walk.tree(&catalog, height, Layout::default(), &[], &mut |named, entry| {
        if named == name {
            found = Some(entry.to_vec());
        }
        Ok(())
    })?;
    let Some(bytes) = found else { return Ok(None) };
    let entry = catalog::Entry::read(&bytes).map_err(|why| format!("the catalog's entry: {why}"))?;
    let mut pages = Vec::new();
    if let Some((page, _, _)) = entry.root {
        walk.spans(page.get(), entry.height, Vec::new(), None, &mut pages)?;
    }
    Ok(Some(Spans { created: entry.created, swapped: entry.swapped, pages }))
}

/// What the kernel says of the file's pages, for the walk to hold to what it reached.
#[derive(Clone, Debug, Default)]
pub struct Said {
    /// The first page that has never been given out: every page before it but the file's own is accounted for.
    pub end: u64,
    /// The pages the kernel says are free, as extents: a first page and how many.
    pub free: Vec<(u64, u64)>,
    /// The pages the kernel says wait to be free: those in its queue, and those under subtrees it has yet to
    /// take apart.
    pub waiting: BTreeSet<u64>,
    /// The pages of the chain the newest commit's free space is said in, which that commit reaches as it reaches
    /// its trees: none before anything is committed.
    pub space: Vec<u64>,
}

/// The pages of the chain a commit names for its space, its newest first: the newest held to the hash the commit
/// says, and each before it to what the page after it names, to the chain's first, in no more pages than the commit
/// says it has.
///
/// # Errors
///
/// A page that is past the end of the file, is not a page of a chain, or is not what names it; and a chain longer
/// than the commit says.
pub fn chain_pages(file: &[u8], spill: Spill, page_size: u64) -> Result<Vec<u64>, String> {
    let (mut at, mut named) = (spill.page.get(), None);
    let mut pages = Vec::new();
    loop {
        if pages.len() as u64 >= spill.len / page_size {
            return Err(format!("the chain is longer than the {} pages its commit says", spill.len / page_size));
        }
        let start = (at * page_size) as usize;
        let bytes =
            file.get(start..start + page_size as usize).ok_or(format!("the chain's page {at} is past the end"))?;
        let read = space::read(bytes).map_err(|why| format!("the chain's page {at}: {why}"))?;
        let held = match named {
            None => Blake3::of(bytes) == spill.hash,
            Some(Before { checksum, stamp, .. }) => {
                u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")) == checksum && read.stamp == stamp
            }
        };
        if !held {
            return Err(format!("the chain's page {at} is not what names it"));
        }
        pages.push(at);
        match read.before {
            Some(before) => (at, named) = (before.page.get(), Some(before)),
            None => return Ok(pages),
        }
    }
}

/// Hold the newest commit's chain to `space.chain-bounded`: its pages after its whole, and before the newest
/// commit's own, are fewer than its whole's, where the whole is the pages of the commit that wrote its first. A
/// commit begins the chain again once they come to as many, so a chain read back from nothing is never more than
/// twice its whole and what the newest commit wrote.
///
/// # Errors
///
/// How many there are, if they are as many as the whole's or more.
pub fn chain_bounded(chain: &[(u64, Seq)]) -> Result<(), String> {
    let (Some((_, first)), Some((_, newest))) = (chain.first(), chain.last()) else { return Ok(()) };
    let whole = chain.iter().take_while(|(_, stamp)| stamp == first).count();
    let newest_own = chain.iter().rev().take_while(|(_, stamp)| stamp == newest).count();
    let between = chain.len() - whole - if newest == first { 0 } else { newest_own };
    if between >= whole {
        return Err(format!(
            "the chain has {between} pages after its whole of {whole} and before the newest commit's {newest_own}"
        ));
    }
    Ok(())
}

/// Hold the file to `space.every-page-accounted`: every page before the end is exactly one of the file's own,
/// reached from the newest commit, waiting, or free; and no page a held commit reaches is free.
///
/// # Errors
///
/// The first page that is none of them, or more than one, or free under a held commit.
pub fn accounted(newest: &Walked, held: &[Walked], said: &Said) -> Result<(), String> {
    let mut is: BTreeMap<u64, &str> = BTreeMap::from([(0, "the file's own")]);
    let mut account = |page: u64, what: &'static str| match is.insert(page, what) {
        Some(was) => Err(format!("page {page} is {was} and is {what}")),
        None if page >= said.end => Err(format!("page {page} is {what} and has never been given out")),
        None => Ok(()),
    };
    for page in &newest.reached {
        account(*page, "reached from the newest commit")?;
    }
    for page in &said.waiting {
        account(*page, "waiting")?;
    }
    for page in &said.space {
        account(*page, "the newest commit's space")?;
    }
    let mut free = BTreeSet::new();
    for (first, pages) in &said.free {
        for page in *first..first + pages {
            account(page, "free")?;
            free.insert(page);
        }
    }
    if let Some(lost) = (0..said.end).find(|page| !is.contains_key(page)) {
        return Err(format!("page {lost} is not reached from the newest commit, is not waiting and is not free"));
    }
    for (nth, commit) in held.iter().enumerate() {
        if let Some(page) = commit.reached.iter().find(|page| free.contains(page)) {
            return Err(format!("page {page} is free, and the held commit {nth} reaches it"));
        }
    }
    Ok(())
}
