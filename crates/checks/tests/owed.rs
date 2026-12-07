//! A stamp's yes is owed (`stamp.yes-is-owed`): where `changed_since(range, S)` says a range may have changed, the
//! range meets a leaf written since S, or a page whose keys are not those any page of its level covered at S or at a
//! commit since, or the tree was made, swapped or had its root give way since S. A page written again over the keys
//! it covered, by itself or joined to a neighbour and cut from it again where it was, owes nothing. A yes nothing owes
//! is a read again for nothing, and a check by stamps as coarse as a root's entries owes far fewer than it gives.
//!
//! What is owed is read from the file without the kernel (`walk::spans`): every page of the tree as the commit's
//! catalog has it, and the keys its parent's entries have it cover. The tree is walked at each commit as it is made,
//! and that walk kept as the commit's; the kernel is then asked of ranges around every page of later commits, and of
//! keys and ranges drawn, as of each commit kept.
//!
//! The writes are drawn to make every move a page's keys can make: a row put and taken away, a run put between two
//! keys so that a leaf splits, every key a page covers taken away one at a time or cut out in one range, its first or
//! its last key taken away, keys of every length so that a tree is of two levels or of five, and a tree swapped,
//! named again, dropped or emptied and made again. That a yes is ever needed is `stamp.covers-change`'s, in
//! `tracked.rs`: here no is never held to anything.
//!
//! With `OWED_TRACE` set, each change a write makes is printed as it is drawn, so that a failure can be read back.

use std::collections::VecDeque;
use std::ops::Bound;

use hardwood_checks::Drawn;
use hardwood_checks::kernel::Kernel;
use hardwood_checks::walk::{self, Spans};
use hardwood_format::seq::Seq;
use hardwood_kernel::tree::{At, Range};
use hardwood_sim::Call;

const NAMES: [&[u8]; 3] = [b"a", b"b", b"c"];

/// How many commits are kept to be asked of.
const KEPT: usize = 5;

/// The keys and values of one run: keys of `head` bytes the same and then a number, and values of `value` bytes.
#[derive(Clone, Copy, Debug)]
struct Shape {
    keys: u64,
    head: usize,
    value: usize,
}

impl Shape {
    fn key(self, n: u64) -> Vec<u8> {
        [vec![b'k'; self.head], format!("{n:06}").into_bytes()].concat()
    }
}

/// Whether some key lies both in `range` and from `from` up to `to`. Said yes where it cannot be told, which only
/// owes more.
fn meets(range: &Range, from: &[u8], to: Option<&[u8]>) -> bool {
    let starts_before_the_end = match (&range.0, to) {
        (_, None) | (Bound::Unbounded, _) => true,
        (Bound::Included(start) | Bound::Excluded(start), Some(to)) => start.as_slice() < to,
    };
    let ends_after_the_start = match &range.1 {
        Bound::Unbounded => true,
        Bound::Included(end) => from <= end.as_slice(),
        Bound::Excluded(end) => from < end.as_slice(),
    };
    starts_before_the_end && ends_after_the_start
}

/// Whether `key` is in `range`.
fn within(key: &[u8], range: &Range) -> bool {
    let after = match &range.0 {
        Bound::Included(start) => key >= start.as_slice(),
        Bound::Excluded(start) => key > start.as_slice(),
        Bound::Unbounded => true,
    };
    let before = match &range.1 {
        Bound::Included(end) => key <= end.as_slice(),
        Bound::Excluded(end) => key < end.as_slice(),
        Bound::Unbounded => true,
    };
    after && before
}

/// Whether a yes for `range` is owed, the tree being `history` at each commit from `since` to the newest. An entry's
/// keys may move and move back between the two, and its interval says the last commit they moved in: so each commit
/// between is looked at, and not only the two ends.
fn owed(history: &[&Option<Spans>], since: Seq, range: &Range) -> bool {
    // A tree not there at one of them, or holding nothing, is answered by its name in the catalog, which this does
    // not look at.
    let Some(spans) =
        history.iter().map(|spans| spans.as_ref().filter(|spans| !spans.pages.is_empty())).collect::<Option<Vec<_>>>()
    else {
        return true;
    };
    let now = spans.last().expect("the newest is there");
    if spans.iter().any(|then| then.created != now.created) || now.swapped > since {
        return true;
    }
    // Pages of one level cover the tree's keys between them, each once: a page's keys moved in some commit if, at
    // that commit, no page of its level covered just those keys.
    let covered = |then: &Spans, level: u8, from: &[u8], to: Option<&[u8]>| {
        then.pages.iter().any(|was| was.level == level && was.from == from && was.to.as_deref() == to)
    };
    now.pages.iter().filter(|page| meets(range, &page.from, page.to.as_deref())).any(|page| {
        let (from, to) = (page.from.as_slice(), page.to.as_deref());
        // A leaf written since, or a page over keys that moved in a commit since, or at it.
        (page.level == 1 && page.stamp > since) || spans.iter().any(|then| !covered(then, page.level, from, to))
    })
}

/// A key as its last bytes, for a message.
fn short(key: &[u8]) -> String {
    String::from_utf8_lossy(&key[key.len().saturating_sub(8)..]).into_owned()
}

fn short_range(range: &Range) -> String {
    let end = |bound: &Bound<Vec<u8>>| match bound {
        Bound::Included(key) => format!("={}", short(key)),
        Bound::Excluded(key) => format!("<{}", short(key)),
        Bound::Unbounded => "..".to_owned(),
    };
    format!("[{} {}]", end(&range.0), end(&range.1))
}

/// The pages over `range` now, and the page of the same number at S, for a message.
fn along(then: &Option<Spans>, now: &Option<Spans>, range: &Range) -> String {
    let (Some(then), Some(now)) = (then, now) else { return "a tree not there".into() };
    let show = |page: &hardwood_checks::walk::Span| {
        let to = page.to.as_deref().map_or_else(|| "..".to_owned(), short);
        format!("page {} level {} stamp {:?} {}..{}", page.page, page.level, page.stamp, short(&page.from), to)
    };
    let mut lines = Vec::new();
    for page in now.pages.iter().filter(|page| meets(range, &page.from, page.to.as_deref())) {
        let was = then.pages.iter().find(|was| was.page == page.page).map_or_else(|| "none".to_owned(), show);
        lines.push(format!("  {}   at S: {was}", show(page)));
    }
    lines.push("  branches at S:".into());
    lines.extend(then.pages.iter().filter(|page| page.level > 1).map(|page| format!("    {}", show(page))));
    lines.push("  branches now:".into());
    lines.extend(now.pages.iter().filter(|page| page.level > 1).map(|page| format!("    {}", show(page))));
    lines.join("\n")
}

/// How much of the keys under a page a write takes away, so that what holds them is left small.
#[derive(Clone, Copy, Debug)]
enum Trim {
    /// All but this many at each end.
    Ends(usize),
    /// Every leaf under it but its first this many and its last, cut out in one range: so that the last is not
    /// written again, and its entry is as it was.
    Between(usize),
    /// Every leaf under it after its first this many, cut out in one range: so that it holds that many entries, and
    /// the page it is joined to with them fills a page, or does not.
    Keep(usize),
    /// None.
    Nothing,
}

/// Three pages of one level under one parent, in order.
#[derive(Clone, Debug)]
struct Neighbours {
    /// Where each begins.
    from: [Vec<u8>; 3],
    /// Where the last ends.
    end: Option<Vec<u8>>,
    /// Whether the first is the first under its parent.
    first_of_parent: bool,
}

/// What a run saw: that the check had something to hold.
#[derive(Default, Debug)]
struct Seen {
    /// A yes, owed.
    yes: u64,
    /// A no where a yes was not owed: the check by stamps finer than the tree.
    no_where_nothing_was_owed: u64,
    /// A no where the tree's pages had changed since: finer than the tree, for a tree that changed.
    no_in_a_tree_that_changed: u64,
    /// A commit refused partway through a write, the write going on and committed after.
    refused_then_written_on: u64,
}

/// Each tree's rows at a commit, none where there is no tree.
type Rows = Vec<Option<Vec<(Vec<u8>, Vec<u8>)>>>;

/// The rows of `rows` within `range`, a tree not there holding none.
fn rows_in<'r>(rows: &'r Option<Vec<(Vec<u8>, Vec<u8>)>>, range: &Range) -> Vec<&'r (Vec<u8>, Vec<u8>)> {
    rows.iter().flatten().filter(|(key, _)| within(key, range)).collect()
}

struct Run<'s> {
    seed: u64,
    shape: Shape,
    drawn: Drawn,
    kernel: Kernel,
    kept: VecDeque<(Seq, Vec<Option<Spans>>, Rows)>,
    /// The pages before one cut out whole, to be made small in the next write: the tree, and where each of the two
    /// and the one cut began.
    shrink: Option<(usize, [Vec<u8>; 3])>,
    /// Of each tree, ranges cut out whole lately and keys that were in them: asked of at every commit after.
    aimed: Vec<VecDeque<Range>>,
    seen: &'s mut Seen,
}

impl Run<'_> {
    fn spans(&self) -> Vec<Option<Spans>> {
        let db = self.kernel.db();
        let root = db.root(At::Newest).expect("a root is said").map(|root| (root.child, root.height));
        let file = db.store().file().bytes();
        NAMES.iter().map(|name| walk::spans(file, root, name).unwrap_or_else(|what| panic!("{what}"))).collect()
    }

    /// Each tree's rows as the newest commit has them.
    fn rows(&mut self) -> Rows {
        let all = (Bound::Unbounded, Bound::Unbounded);
        NAMES.iter().map(|name| self.kernel.db_mut().scan(At::Newest, name, &all, false, usize::MAX).ok()).collect()
    }

    /// The open write's commit refused at its first write to the file, which is after it has joined what it left
    /// small, and the write left open to go on: the tree's contract has it as it was, to be committed again or given
    /// up, though the door gives it up. A write with nothing to write is committed, and is asked of as any commit.
    fn refused_commit(&mut self, step: usize) {
        let db = self.kernel.db_mut();
        db.store_mut().file_mut().refuse_next(Call::Write);
        let made = db.commit();
        db.store_mut().file_mut().refuse_no_more();
        if made.is_err() {
            self.seen.refused_then_written_on += 1;
            return;
        }
        self.ask(step);
        self.kernel.db_mut().begin().expect("it begins");
    }

    /// The keys of `tree` now, by the kernel.
    fn keys(&mut self, tree: &[u8]) -> Vec<Vec<u8>> {
        let all = (Bound::Unbounded, Bound::Unbounded);
        let rows = self.kernel.db_mut().scan(At::Writing, tree, &all, false, usize::MAX);
        rows.map(|rows| rows.into_iter().map(|(key, _)| key).collect()).unwrap_or_default()
    }

    /// A value of about the run's length, its length moved a little so that what a leaf holds moves too.
    fn value(&mut self) -> Vec<u8> {
        let len = self.shape.value + self.drawn.below(self.shape.value as u64 / 4 + 1) as usize;
        vec![self.drawn.below(256) as u8; len]
    }

    /// Every three neighbours under one parent, of a level above the leaves: where each begins, where the last ends,
    /// and whether the first is its parent's first. The last is not the last of its level, which a join leaves as it
    /// is, to be put after.
    fn neighbours(now: &Option<Spans>) -> Vec<Neighbours> {
        let Some(spans) = now.as_ref() else { return Vec::new() };
        let top = spans.pages.iter().map(|page| page.level).max().unwrap_or(0);
        let parent = |level: u8, from: &[u8]| {
            spans.pages.iter().position(|page| {
                page.level == level + 1 && page.from.as_slice() <= from && page.to.as_deref().is_none_or(|to| from < to)
            })
        };
        let mut all = Vec::new();
        for level in 2..top {
            let mut pages: Vec<_> = spans.pages.iter().filter(|page| page.level == level).collect();
            pages.sort_by(|one, other| one.from.cmp(&other.from));
            for at in 2..pages.len().saturating_sub(1) {
                let of = parent(level, &pages[at].from);
                if of.is_some() && parent(level, &pages[at - 1].from) == of && parent(level, &pages[at - 2].from) == of
                {
                    all.push(Neighbours {
                        from: [pages[at - 2].from.clone(), pages[at - 1].from.clone(), pages[at].from.clone()],
                        end: pages[at].to.clone(),
                        first_of_parent: at == 2 || parent(level, &pages[at - 3].from) != of,
                    });
                }
            }
        }
        all
    }

    /// How many leaves lie under the page that begins at `from` and ends at `to`.
    fn leaves(now: &Option<Spans>, from: &[u8], to: &[u8]) -> usize {
        now.iter()
            .flat_map(|spans| spans.pages.iter())
            .filter(|page| page.level == 1 && page.from.as_slice() >= from && page.from.as_slice() < to)
            .count()
    }

    /// Keys of `[from, to)` taken away as `trim` says, so that what holds them is left small.
    fn shrink(&mut self, at: usize, now: &Option<Spans>, from: &[u8], to: &[u8], trim: Trim) {
        let range = match trim {
            Trim::Ends(margin) => {
                let keys: Vec<Vec<u8>> = self
                    .keys(NAMES[at])
                    .into_iter()
                    .filter(|key| key.as_slice() >= from && key.as_slice() < to)
                    .collect();
                if keys.len() <= 2 * margin {
                    return;
                }
                (Bound::Included(keys[margin].clone()), Bound::Excluded(keys[keys.len() - margin].clone()))
            }
            Trim::Between(_) | Trim::Keep(_) => {
                let mut leaves: Vec<&[u8]> = now
                    .iter()
                    .flat_map(|spans| spans.pages.iter())
                    .filter(|page| page.level == 1 && page.from.as_slice() >= from && page.from.as_slice() < to)
                    .map(|page| page.from.as_slice())
                    .collect();
                leaves.sort_unstable();
                match trim {
                    Trim::Keep(kept) if kept < leaves.len() => {
                        (Bound::Included(leaves[kept].to_vec()), Bound::Excluded(to.to_vec()))
                    }
                    Trim::Between(first) if leaves.len() >= first + 2 => {
                        (Bound::Included(leaves[first].to_vec()), Bound::Excluded(leaves[leaves.len() - 1].to_vec()))
                    }
                    _ => return,
                }
            }
            Trim::Nothing => return,
        };
        self.kernel.db_mut().delete_range(NAMES[at], &range).expect("it is cut");
    }

    /// Every key from `from` to `to` cut out in one range, and the range and keys that were in it aimed at.
    fn cut_out(&mut self, at: usize, from: Vec<u8>, to: Option<Vec<u8>>) {
        let range = (Bound::Included(from), to.map_or(Bound::Unbounded, Bound::Excluded));
        let inside: Vec<Vec<u8>> = self.keys(NAMES[at]).into_iter().filter(|key| within(key, &range)).collect();
        self.kernel.db_mut().delete_range(NAMES[at], &range).expect("it is cut");
        let aimed = &mut self.aimed[at];
        for _ in 0..3.min(inside.len()) {
            let key = inside[self.drawn.below(inside.len() as u64) as usize].clone();
            aimed.push_back((Bound::Included(key.clone()), Bound::Included(key)));
        }
        aimed.push_back(range);
        while aimed.len() > 24 {
            aimed.pop_front();
        }
    }

    /// What a write that joins beside a page cut out does, if it is drawn: across two writes, the page cut out and the
    /// two before it made small in the next, so that they are joined as one page; or in one, the two made small, the
    /// commit refused once it has joined them, and the page after them cut out.
    fn beside(&mut self, now: &[Option<Spans>], step: usize) {
        // How much each of the two keeps: so that the two together fill less than a page and are joined as one, or
        // more and are cut again, at times where they met; and the last leaf under the second, which the keys of the
        // page cut out came to, at times not written again.
        let mut trim = || {
            use Trim::{Between, Ends, Nothing};
            [Ends(1), Ends(4), Ends(16), Ends(60), Ends(150), Between(1), Between(1), Nothing]
                [self.drawn.below(8) as usize]
        };
        let trims = [trim(), trim()];
        if let Some((at, [first, second, third])) = self.shrink.take() {
            self.shrink(at, &now[at], &first, &second, trims[0]);
            self.shrink(at, &now[at], &second, &third, trims[1]);
            return;
        }
        if !self.drawn.once_in(4) {
            return;
        }
        let at = self.drawn.below(NAMES.len() as u64) as usize;
        let neighbours = Run::neighbours(&now[at]);
        if neighbours.is_empty() {
            return;
        }
        let Neighbours { from: [first, second, third], end, .. } =
            neighbours[self.drawn.below(neighbours.len() as u64) as usize].clone();
        if self.drawn.once_in(2) {
            self.cut_out(at, third.clone(), end);
            self.shrink = Some((at, [first, second, third]));
        } else {
            self.shrink(at, &now[at], &first, &second, trims[0]);
            self.shrink(at, &now[at], &second, &third, trims[1]);
            self.refused_commit(step);
            self.cut_out(at, third, end);
        }
    }

    /// One write: a few changes drawn, aimed at the pages the tree has now where they are.
    fn write(&mut self, now: &[Option<Spans>], step: usize) {
        self.kernel.db_mut().begin().expect("it begins");
        self.beside(now, step);
        for nth in 0..=self.drawn.below(3) {
            if nth > 0 && self.drawn.once_in(3) {
                self.refused_commit(step);
            }
            let at = self.drawn.below(NAMES.len() as u64) as usize;
            let tree = NAMES[at];
            let pages: Vec<_> = now[at].iter().flat_map(|spans| spans.pages.iter().cloned()).collect();
            let covered = (!pages.is_empty()).then(|| {
                let page = &pages[self.drawn.below(pages.len() as u64) as usize];
                (Bound::Included(page.from.clone()), page.to.clone().map_or(Bound::Unbounded, Bound::Excluded))
            });
            let keys = self.keys(tree);
            let inside: Vec<Vec<u8>> = covered
                .as_ref()
                .map(|range| keys.iter().filter(|key| within(key, range)).cloned().collect())
                .unwrap_or_default();
            let op = self.drawn.below(12);
            if std::env::var_os("OWED_TRACE").is_some() {
                let range = covered.as_ref().map(short_range).unwrap_or_default();
                eprintln!("op {op} on {} over {range}, {} inside", String::from_utf8_lossy(tree), inside.len());
            }
            match op {
                // A row put, new or again.
                0..=2 => {
                    let key = self.shape.key(self.drawn.below(self.shape.keys));
                    let value = self.value();
                    self.kernel.db_mut().put(tree, &key, &value).expect("it is put");
                }
                // A row taken away.
                3 => {
                    if let Some(key) = keys.get(self.drawn.below(keys.len().max(1) as u64) as usize) {
                        assert_eq!(self.kernel.db_mut().delete(tree, key), Ok(true));
                    }
                }
                // A run of keys between two, so that what holds them splits.
                4 => {
                    if let Some(key) = inside.first().or(keys.first()).cloned() {
                        for nth in 0..=self.drawn.below(40) {
                            let between = [key.as_slice(), b"+", &(nth as u32).to_be_bytes()].concat();
                            let value = self.value();
                            self.kernel.db_mut().put(tree, &between, &value).expect("it is put");
                        }
                    }
                }
                // Every key a page covers cut out in one range.
                5 => {
                    if let Some(range) = &covered {
                        self.kernel.db_mut().delete_range(tree, range).expect("it is cut");
                    }
                }
                // Every key a page covers taken away one at a time, from the first or from the last.
                6 => {
                    let mut order = inside;
                    if self.drawn.once_in(2) {
                        order.reverse();
                    }
                    for key in &order {
                        assert_eq!(self.kernel.db_mut().delete(tree, key), Ok(true));
                    }
                }
                // A page's first or last key taken away.
                7 => {
                    if let Some(key) = if self.drawn.once_in(2) { inside.first() } else { inside.last() } {
                        assert_eq!(self.kernel.db_mut().delete(tree, key), Ok(true));
                    }
                }
                // A range of keys of any length cut out.
                8 => {
                    let first = self.drawn.below(self.shape.keys);
                    let length = [1, 5, 30, 200, 1_000][self.drawn.below(5) as usize];
                    let (from, to) = (self.shape.key(first), self.shape.key(first + length));
                    self.kernel
                        .db_mut()
                        .delete_range(tree, &(Bound::Included(from), Bound::Excluded(to)))
                        .expect("cut");
                }
                // Swapped with another, or named again.
                9 => {
                    let other = NAMES[(at + 1 + self.drawn.below(2) as usize) % NAMES.len()];
                    let swap = self.drawn.once_in(2);
                    let db = self.kernel.db_mut();
                    if swap {
                        let _ = db.swap(tree, other);
                    } else if db.drop_tree(other).is_ok() {
                        let _ = db.rename(tree, other);
                    }
                }
                // Dropped, and made again or not.
                10 => {
                    let _ = self.kernel.db_mut().drop_tree(tree);
                    if self.drawn.once_in(2) {
                        let rows = 50 + self.drawn.below(400);
                        self.fill(tree, rows);
                    }
                }
                // Emptied, and filled again.
                _ => {
                    let all = (Bound::Unbounded, Bound::Unbounded);
                    let _ = self.kernel.db_mut().delete_range(tree, &all);
                    let rows = 50 + self.drawn.below(400);
                    self.fill(tree, rows);
                }
            }
        }
        if self.drawn.once_in(6) {
            self.refused_commit(step);
        }
        self.kernel.db_mut().commit().expect("it is committed");
    }

    /// `rows` rows put in `tree`, of keys drawn.
    fn fill(&mut self, tree: &[u8], rows: u64) {
        for _ in 0..rows {
            let key = self.shape.key(self.drawn.below(self.shape.keys));
            let value = self.value();
            self.kernel.db_mut().put(tree, &key, &value).expect("it is put");
        }
    }

    /// The ranges asked of `tree`: around every page it has now, and keys and ranges drawn.
    fn ranges(&mut self, at: usize, now: &Option<Spans>) -> Vec<Range> {
        let mut ranges: Vec<Range> = self.aimed[at].iter().cloned().collect();
        for page in now.iter().flat_map(|spans| spans.pages.iter()) {
            let to = page.to.clone().map_or(Bound::Unbounded, Bound::Excluded);
            ranges.push((Bound::Included(page.from.clone()), to));
            ranges.push((Bound::Included(page.from.clone()), Bound::Included(page.from.clone())));
            if let Some(to) = &page.to {
                ranges.push((Bound::Included(to.clone()), Bound::Included(to.clone())));
            }
        }
        for _ in 0..12 {
            let key = self.shape.key(self.drawn.below(self.shape.keys));
            ranges.push((Bound::Included(key.clone()), Bound::Included(key)));
        }
        for _ in 0..4 {
            let first = self.drawn.below(self.shape.keys);
            let length = 1 + self.drawn.below(self.shape.keys / 4 + 1);
            ranges.push((Bound::Included(self.shape.key(first)), Bound::Excluded(self.shape.key(first + length))));
        }
        ranges
    }

    /// After a commit: every commit kept asked of, and this one kept.
    fn ask(&mut self, step: usize) {
        let now = self.spans();
        let rows = self.rows();
        let seq = self.kernel.db().seq(At::Newest).expect("it is numbered");
        for at in 0..NAMES.len() {
            let ranges = self.ranges(at, &now[at]);
            let kept: Vec<_> =
                self.kept.iter().map(|(seq, spans, rows)| (*seq, spans[at].clone(), rows[at].clone())).collect();
            for (nth, (since, then, then_rows)) in kept.iter().enumerate() {
                let since = *since;
                let history: Vec<&Option<Spans>> =
                    kept[nth..].iter().map(|(_, spans, _)| spans).chain([&now[at]]).collect();
                for range in &ranges {
                    let changed = self
                        .kernel
                        .db_mut()
                        .changed_since(At::Newest, NAMES[at], range, since)
                        .unwrap_or_else(|failed| panic!("seed {}, step {step}: {failed:?}", self.seed));
                    let owed = owed(&history, since, range);
                    match (changed, owed) {
                        (true, true) => self.seen.yes += 1,
                        (true, false) => panic!(
                            "seed {}, step {step}, {:?}: tree {:?} said changed in {} since {since:?}, the newest \
                             being {seq:?}, and no page of it is owed a yes there. The pages over it now, and as each \
                             lay at S:\n{}",
                            self.seed,
                            self.shape,
                            NAMES[at],
                            short_range(range),
                            along(then, &now[at], range)
                        ),
                        // stamp.covers-change: a no is for a range whose rows are as they were.
                        (false, _) if rows_in(then_rows, range) != rows_in(&rows[at], range) => panic!(
                            "seed {}, step {step}, {:?}: tree {:?} said not changed in {} since {since:?}, the \
                             newest being {seq:?}, and its rows there changed",
                            self.seed,
                            self.shape,
                            NAMES[at],
                            short_range(range),
                        ),
                        (false, true) => {}
                        (false, false) => {
                            self.seen.no_where_nothing_was_owed += 1;
                            self.seen.no_in_a_tree_that_changed += u64::from(*then != now[at]);
                        }
                    }
                }
            }
        }
        self.kept.push_back((seq, now, rows));
        if self.kept.len() > KEPT {
            self.kept.pop_front();
        }
    }
}

/// A run's two trees of rows, committed and asked of, its draws from `seed`.
fn made(seed: u64, shape: Shape, drawn: Drawn, seen: &mut Seen) -> Run<'_> {
    let aimed = vec![VecDeque::new(); NAMES.len()];
    let kernel = Kernel::new(4096);
    let mut run = Run { seed, shape, drawn, kernel, kept: VecDeque::new(), shrink: None, aimed, seen };
    run.kernel.db_mut().begin().expect("it begins");
    for tree in [b"a".as_slice(), b"b"] {
        for n in (0..shape.keys).step_by(1 + run.drawn.below(3) as usize) {
            let value = run.value();
            run.kernel.db_mut().put(tree, &shape.key(n), &value).expect("it is put");
        }
    }
    run.kernel.db_mut().commit().expect("it is committed");
    run.ask(0);
    run
}

/// A run of `steps` writes from `seed`, of a shape drawn.
fn run(seed: u64, steps: usize, seen: &mut Seen) {
    let mut drawn = Drawn::new(seed ^ 0x6f77_6564_2079_6573);
    // Keys of a few bytes, and of hundreds that a branch holds few of, and past what a cell holds, so that trees
    // are of two levels and of five; values from a few bytes to most of what a cell holds.
    let head = [0, 40, 300, 700][drawn.below(4) as usize];
    let value = [8, 100, 900][drawn.below(3) as usize];
    let keys = [600, 2_400][drawn.below(2) as usize];
    let mut run = made(seed, Shape { keys, head, value }, drawn, seen);
    for step in 1..=steps {
        let now = run.spans();
        run.write(&now, step);
        run.ask(step);
    }
}

// holds: stamp.yes-is-owed
// holds: stamp.covers-change
#[test]
fn a_stamp_says_a_range_may_have_changed_only_where_a_page_owes_it() {
    let mut seen = Seen::default();
    for seed in 1..=40 {
        run(seed, 40, &mut seen);
    }
    // The check by stamps is finer than a whole tree, in trees that changed, many times over.
    assert!(seen.yes > 10_000, "{seen:?}");
    assert!(seen.no_where_nothing_was_owed > 10_000 && seen.no_in_a_tree_that_changed > 5_000, "{seen:?}");
    assert!(seen.refused_then_written_on > 300, "{seen:?}");
}

/// A page above the leaves cut out whole gives its keys to the page beside it, whose entry's interval moves though its
/// page is not written, nor the leaf under it at that side, which now covers them: the page before it, and its last
/// leaf, or if the page cut out was its parent's first, the page after it and its first leaf. That page and the one
/// after it are made small and joined. In the write after the cut, the one is kept to each count of its leaves, so
/// that the two fill one page or more. Or in the same write, its commit refused once the two are joined and the page
/// beside them cut out then: the two kept to as many leaves or the one to one more, so that they are cut again where
/// they met, and the leaf of the part the keys came to as it was. Every such three of a tree of three levels: what
/// the joined page says of its interval, and of the interval of the part of it the keys came to, says the keys moved.
// holds: stamp.covers-change
#[test]
fn a_page_beside_one_cut_out_whole_and_joined_says_its_keys_moved() {
    let mut seen = Seen::default();
    let mut played = 0;
    let shape = Shape { keys: 2_400, head: 700, value: 100 };
    let now = made(1, shape, Drawn::new(1), &mut seen).spans();
    for Neighbours { from: [first, second, third], end, first_of_parent } in Run::neighbours(&now[0]) {
        let third_ends = end.clone().unwrap_or_default();
        // The keys of the page cut out come to the end of the page before it, or to the start of the page after it.
        let mut sides = vec![(third.clone(), end.clone(), first.clone(), second.clone(), third.clone())];
        if first_of_parent {
            sides.push((first.clone(), Some(second.clone()), second.clone(), third.clone(), third_ends.clone()));
        }
        for (cut, cut_end, receiver, joined, joined_end) in sides {
            let kept = Run::leaves(&now[0], &receiver, &joined);
            let small = Run::leaves(&now[0], &joined, &joined_end);
            // In the write after the cut: the page joined left its first leaf and its last, beside the other kept to
            // each count of its leaves.
            let mut cases: Vec<(usize, Trim, bool)> = (1..=kept).map(|keep| (keep, Trim::Between(1), false)).collect();
            // In the same write, as one joined to another is in memory only there: the two kept to as many leaves, or
            // the other to one more, so that they are cut again where they met, the last leaf of the one joined kept
            // as it was.
            for first in 1..small.saturating_sub(1) {
                for keep in [first + 1, first + 2].into_iter().filter(|&keep| keep <= kept) {
                    cases.push((keep, Trim::Between(first), true));
                }
            }
            for (keep, trim, same) in cases {
                let mut run = made(1, shape, Drawn::new(1), &mut seen);
                let now = run.spans();
                run.kernel.db_mut().begin().expect("it begins");
                let shrink = |run: &mut Run, now: &Option<Spans>| {
                    run.shrink(0, now, &receiver, &joined, Trim::Keep(keep));
                    run.shrink(0, now, &joined, &joined_end, trim);
                };
                if same {
                    shrink(&mut run, &now[0]);
                    run.refused_commit(1);
                    run.cut_out(0, cut.clone(), cut_end.clone());
                } else {
                    run.cut_out(0, cut.clone(), cut_end.clone());
                    run.kernel.db_mut().commit().expect("it is committed");
                    run.ask(1);
                    let now = run.spans();
                    run.kernel.db_mut().begin().expect("it begins");
                    shrink(&mut run, &now[0]);
                }
                run.kernel.db_mut().commit().expect("it is committed");
                run.ask(2);
                played += 1;
            }
        }
    }
    assert!(played > 20 && seen.refused_then_written_on > 10, "{played} played, {seen:?}");
}
