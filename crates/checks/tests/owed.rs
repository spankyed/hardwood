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

    /// One write: a few changes drawn, aimed at the pages the tree has now where they are.
    fn write(&mut self, now: &[Option<Spans>], step: usize) {
        self.kernel.db_mut().begin().expect("it begins");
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
    fn ranges(&mut self, now: &Option<Spans>) -> Vec<Range> {
        let mut ranges = Vec::new();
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
            let ranges = self.ranges(&now[at]);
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

fn run(seed: u64, steps: usize, seen: &mut Seen) {
    let mut drawn = Drawn::new(seed ^ 0x6f77_6564_2079_6573);
    // Keys of a few bytes, and of hundreds that a branch holds few of, and past what a cell holds, so that trees
    // are of two levels and of five; values from a few bytes to most of what a cell holds.
    let head = [0, 40, 300, 700][drawn.below(4) as usize];
    let value = [8, 100, 900][drawn.below(3) as usize];
    let keys = [600, 2_400][drawn.below(2) as usize];
    let shape = Shape { keys, head, value };
    let mut run = Run { seed, shape, drawn, kernel: Kernel::new(4096), kept: VecDeque::new(), seen };
    run.kernel.db_mut().begin().expect("it begins");
    for tree in [b"a".as_slice(), b"b"] {
        for n in (0..keys).step_by(1 + run.drawn.below(3) as usize) {
            let value = run.value();
            run.kernel.db_mut().put(tree, &shape.key(n), &value).expect("it is put");
        }
    }
    run.kernel.db_mut().commit().expect("it is committed");
    run.ask(0);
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
