//! What a commit puts in the journal, against what it makes the data file write.
//!
//! Nothing is timed. The kernel is not built, and this does not need it: a journal record's size follows from the
//! operations of a commit, and the pages a copy-on-write tree writes for them follow from where the keys lie. Both
//! are counted from one trace (`hardwood_measure::trace`), with the sizes the kernel's formats leave open taken on
//! the side that makes the journal look worse (`hardwood_measure::layout`).

use hardwood_measure::conditions::Conditions;
use hardwood_measure::layout::{Format, Layout, TextIndex};
use hardwood_measure::record::Record;
use hardwood_measure::trace::{Commit, Shape, Trace, Tree};

const CLAIM: &str = "journal.volume";
const SAYS: &str = "On a trace shaped like apack's production file, the journal's bytes per commit are below what the \
                    data file would have written for the same commits.";
/// The page sizes the count is made at.
const PAGES: [usize; 3] = [4096, 8192, 16384];
const STEPS: usize = 1000;
const REPLIES: usize = 20;

/// What a kind of commit came to, over every commit of that kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Counted {
    /// How many commits.
    pub commits: usize,
    /// The bytes of journal record a commit, at the mean and at most.
    pub journal: (f64, usize),
    /// The bytes of pages a commit, at the mean, at each of [`PAGES`].
    pub pages: [f64; 3],
    /// The least a commit's pages were of its record, at each of [`PAGES`]: how many times over.
    pub least_times: [f64; 3],
}

/// Everything counted of one trace.
#[derive(Debug, Clone, PartialEq)]
pub struct Volume {
    /// Steps of apack-state.
    pub steps: Counted,
    /// Flushes of a reply as a caller would write one: an append each.
    pub appends: Counted,
    /// Flushes of a reply as the app writes one: a segment each, and a fold among them.
    pub segments: Counted,
    /// The tree of rows at each of [`PAGES`]: its leaves and the levels of branch above them.
    pub rows: [(usize, usize); 3],
}

/// The trees of a trace at each page size, and the index on its texts.
struct Kernel {
    layouts: [Layout; 3],
    index: Option<TextIndex>,
    format: Format,
}

impl Kernel {
    /// Do `commit`, with what the index takes for it, and say what its record and its pages came to.
    fn commit(&mut self, commit: &Commit) -> (usize, [usize; 3]) {
        let commit = self.index.as_mut().map_or_else(|| commit.clone(), |index| index.with(commit));
        let mut bytes = [0; 3];
        for (at, layout) in self.layouts.iter_mut().enumerate() {
            bytes[at] = layout.commit(&commit).pages() * layout.page();
        }
        (self.format.record(&commit), bytes)
    }

    /// Do each of `commits` and count them as one kind.
    fn count(&mut self, commits: &[Commit]) -> Counted {
        let mut counted =
            Counted { commits: commits.len(), journal: (0.0, 0), pages: [0.0; 3], least_times: [f64::INFINITY; 3] };
        for commit in commits {
            let (record, pages) = self.commit(commit);
            counted.journal = (counted.journal.0 + record as f64 / commits.len() as f64, counted.journal.1.max(record));
            for (at, bytes) in pages.into_iter().enumerate() {
                counted.pages[at] += bytes as f64 / commits.len() as f64;
                counted.least_times[at] = counted.least_times[at].min(bytes as f64 / record as f64);
            }
        }
        counted
    }
}

/// The steps and the replies of a trace of `shape`, counted: the file is loaded, then the steps are made, then
/// the replies written each way. A reply's first commit makes the message and is not counted: the flushes that
/// follow are what a streamed reply is.
pub fn counted(shape: Shape, steps: usize, replies: usize) -> Volume {
    let format = Format::CAUTIOUS;
    let mut trace = Trace::new(shape);
    let load = trace.load();
    let layouts = PAGES.map(|page| {
        let mut layout = Layout::new(page, format);
        layout.load(&load);
        layout
    });
    let rows = [0, 1, 2].map(|at| layouts[at].shape_of(Tree::Rows));
    let mut kernel = Kernel { layouts, index: shape.text_indexed.then(TextIndex::new), format };

    let stepped: Vec<Commit> = (0..steps).map(|_| trace.step()).collect();
    let steps = kernel.count(&stepped);
    let mut flushes = |written: fn(&mut Trace) -> Vec<Commit>| {
        let mut flushes = Vec::new();
        for _ in 0..replies {
            let reply = written(&mut trace);
            kernel.commit(&reply[0]);
            flushes.extend_from_slice(&reply[1..]);
        }
        kernel.count(&flushes)
    };
    let appends = flushes(Trace::streamed_reply);
    let segments = flushes(Trace::streamed_reply_as_the_app_writes_it);
    Volume { steps, appends, segments, rows }
}

fn kib(bytes: f64) -> String {
    format!("{:.1} KiB", bytes / 1024.0)
}

fn said(kind: &str, counted: &Counted) -> String {
    let at = |index: usize| {
        format!(
            "{} of pages at {} KiB ({:.0} times the record at the mean, {:.1} times at the least)",
            kib(counted.pages[index]),
            PAGES[index] / 1024,
            counted.pages[index] / counted.journal.0,
            counted.least_times[index],
        )
    };
    format!(
        "Over {} commits, {kind} put {:.0} bytes in the journal at the mean and {} at most, and would have written {}; {}; {}",
        counted.commits,
        counted.journal.0,
        counted.journal.1,
        at(0),
        at(1),
        at(2),
    )
}

pub fn read(_: &std::path::Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
    let shape = Shape::APACK;
    let format = Format::CAUTIOUS;
    let Volume { steps, appends, segments, rows } = counted(shape, STEPS, REPLIES);
    let kinds = [&steps, &appends, &segments];
    let worst = kinds.iter().flat_map(|kind| kind.least_times).fold(f64::INFINITY, f64::min);
    if worst <= 1.0 {
        return Err(format!(
            "a commit's record was not smaller than its pages ({worst:.2} times): the claim does not hold of this trace"
        ));
    }
    let reading = format!(
        "a step's commit put {:.0} bytes in the journal and would have written {} of pages at 16 KiB. A flush of a \
         streamed reply put {:.0} bytes and would have written {}, written as an append; written as the app writes \
         one today, in segments folded every {}, {:.0} bytes and {}. The least any commit's pages were of its \
         record, at any of the three page sizes, was {:.1} times.",
        steps.journal.0,
        kib(steps.pages[2]),
        appends.journal.0,
        kib(appends.pages[2]),
        shape.segments_before_fold,
        segments.journal.0,
        kib(segments.pages[2]),
        worst,
    );
    let trees = [0, 1, 2]
        .map(|at| format!("{} leaves under {} levels of branch at {} KiB", rows[at].0, rows[at].1, PAGES[at] / 1024));
    let mut record = Record::new(
        CLAIM,
        SAYS,
        &reading,
        "Nothing was timed: both sides are counted. For each commit, the bytes of the journal record that would hold \
         it, and the bytes of the pages a copy-on-write tree would write for it: every leaf an operation lands in, \
         every branch above one up to the root, the last page of each large value appended to and every page of \
         one put whole, and one page of catalog. A commit's operations are the caller's and, for a text that \
         carries an index, the keys an engine on the kernel would add for it. The file is loaded first and its \
         pages are not counted",
        command,
        conditions,
        "This is arithmetic on a trace, not a reading of the kernel, which is not built. It says the journal is the \
         smaller thing to sync by a wide margin on commits of these shapes, and that the margin does not depend \
         on the sizes still open. It does not say what either costs in time. The page counts leave out free-space \
         bookkeeping and leaves that merge, both of which would add to the pages. What is assumed, besides the \
         sizes: the size of an ordinary row, one indexed field a row, half of a step's handlers changing a row \
         that is there, and what an index on a text keeps, which is elmdb's to design: here a key for each term of \
         what a flush added and one for each trigram the text had not held, with nothing folded away.",
    );
    record.rows[0].0 = "What was counted".to_string();
    let record = record
        .with("What was counted", "A step", &said("a step of ten handlers", &steps))
        .with("A step", "A reply, appended to", &said("a flush that appends to the message's text", &appends))
        .with(
            "A reply, appended to",
            "A reply, as the app writes one",
            &said("a flush that makes a segment, one in 32 folding them into the text,", &segments),
        )
        .with(
            "A reply, as the app writes one",
            "The trace",
            &format!(
                "`Shape::APACK`, seed {:#x}: {} entities of which {} are messages, loaded, then {STEPS} steps and \
                 {REPLIES} replies of {} flushes written each way. The tree of rows: {}; {}; {}",
                shape.seed, shape.entities, shape.messages, shape.reply_flushes, trees[0], trees[1], trees[2]
            ),
        )
        .with(
            "The trace",
            "Sizes assumed",
            &format!(
                "Each on the side that makes the journal look worse: a record's header {} bytes and {} an operation, \
                 every put journaled as its whole value, a text put whole at a fold included; a page's header {} \
                 bytes, a leaf entry {}, a branch entry {}, a large value {} in its leaf; a value inline up to a \
                 quarter of a page. On neither side: leaves are loaded full, which has operations share a leaf \
                 more often and has a leaf split at the first insert that grows it",
                format.record_header,
                format.record_op,
                format.page_header,
                format.leaf_entry,
                format.branch_entry,
                format.large_value
            ),
        );
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_s_record_is_smaller_than_its_pages_at_every_page_size_whichever_way_a_reply_is_written() {
        let volume = counted(Shape::SMALL, 50, 2);
        assert_eq!((volume.steps.commits, volume.appends.commits, volume.segments.commits), (50, 480, 480));
        for counted in [&volume.steps, &volume.appends, &volume.segments] {
            assert!(counted.journal.0 > 96.0 && counted.journal.1 as f64 >= counted.journal.0);
            // Bigger pages, more bytes written for the same commit.
            assert!(counted.pages[0] < counted.pages[1] && counted.pages[1] < counted.pages[2], "{counted:?}");
            assert!(counted.least_times.iter().all(|times| *times > 1.0), "{counted:?}");
        }
        // A fold puts the whole text: the largest record of a reply written in segments is many times an append's.
        assert!(volume.segments.journal.1 > 10 * volume.appends.journal.1, "{volume:?}");
        assert!(volume.rows[0].0 > volume.rows[2].0);
    }

    #[test]
    fn an_index_on_the_text_adds_to_what_a_flush_puts_in_the_journal() {
        let plain = counted(Shape { text_indexed: false, ..Shape::SMALL }, 0, 1);
        let indexed = counted(Shape::SMALL, 0, 1);
        assert!(indexed.appends.journal.0 > plain.appends.journal.0 + 100.0, "{indexed:?} {plain:?}");
        assert!(indexed.appends.pages[2] > plain.appends.pages[2]);
    }
}
