//! What a commit puts in the journal, against what it makes the data file write.
//!
//! Nothing is timed. The kernel is not built, and this does not need it: a journal record's size follows from the
//! operations of a commit, and the pages a copy-on-write tree writes for them follow from where the keys lie. Both
//! are counted from one trace (`hardwood_measure::trace`), with the sizes the kernel's formats leave open taken on
//! the side that makes the journal look worse (`hardwood_measure::layout`).

use hardwood_measure::conditions::Conditions;
use hardwood_measure::layout::{Format, Layout};
use hardwood_measure::record::Record;
use hardwood_measure::trace::{Commit, Shape, Trace, Tree};

const CLAIM: &str = "journal.volume";
const SAYS: &str = "On a trace shaped like apack's production file, the journal's bytes per commit are below what the \
                    data file would have written for the same commits.";
/// The page sizes the count is made at.
const PAGES: [usize; 3] = [4096, 8192, 16384];
const STEPS: usize = 1000;
const REPLIES: usize = 50;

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

/// Count `commits` of one kind against `layouts`, one a page size, each already holding what came before.
fn count(commits: &[Commit], layouts: &mut [Layout; 3], format: &Format) -> Counted {
    let records: Vec<usize> = commits.iter().map(|commit| format.record(commit)).collect();
    let mut pages = [0.0; 3];
    let mut least_times = [f64::INFINITY; 3];
    for (at, layout) in layouts.iter_mut().enumerate() {
        for (commit, record) in commits.iter().zip(&records) {
            let bytes = layout.commit(commit).pages() * layout.page();
            pages[at] += bytes as f64 / commits.len() as f64;
            least_times[at] = least_times[at].min(bytes as f64 / *record as f64);
        }
    }
    let mean = records.iter().sum::<usize>() as f64 / records.len() as f64;
    Counted { commits: commits.len(), journal: (mean, records.iter().copied().max().unwrap_or(0)), pages, least_times }
}

/// The steps and the replies of a trace of `shape`, counted: the file is loaded, then the steps are made, then
/// the replies.
pub fn counted(shape: Shape, steps: usize, replies: usize) -> (Counted, Counted, [(usize, usize); 3]) {
    let format = Format::CAUTIOUS;
    let mut trace = Trace::new(shape);
    let load = trace.load();
    let mut layouts = PAGES.map(|page| {
        let mut layout = Layout::new(page, format);
        layout.load(&load);
        layout
    });
    let shapes = [0, 1, 2].map(|at| layouts[at].shape_of(Tree::Rows));
    let stepped: Vec<Commit> = (0..steps).map(|_| trace.step()).collect();
    let steps = count(&stepped, &mut layouts, &format);
    // A reply's first commit makes the message; the ones that follow are what a streamed reply is.
    let mut appends = Vec::new();
    for _ in 0..replies {
        let reply = trace.streamed_reply();
        for layout in &mut layouts {
            layout.commit(&reply[0]);
        }
        appends.extend_from_slice(&reply[1..]);
    }
    (steps, count(&appends, &mut layouts, &format), shapes)
}

fn kib(bytes: f64) -> String {
    format!("{:.1} KiB", bytes / 1024.0)
}

fn said(kind: &str, counted: &Counted) -> String {
    let at = |index: usize| {
        format!(
            "{} of pages at {} KiB ({:.0} times the record at the mean, {:.0} times at the least)",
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
    let (steps, appends, shapes) = counted(shape, STEPS, REPLIES);
    let worst = steps.least_times.iter().chain(&appends.least_times).copied().fold(f64::INFINITY, f64::min);
    if worst <= 1.0 {
        return Err(format!(
            "a commit's record was not smaller than its pages ({worst:.2} times): the claim does not hold of this trace"
        ));
    }
    let reading = format!(
        "a step's commit put {:.0} bytes in the journal and would have written {} of pages at 16 KiB; a commit of a \
         streamed reply put {:.0} bytes and would have written {}. No commit's pages were less than {:.0} times its \
         record at any of the three page sizes.",
        steps.journal.0,
        kib(steps.pages[2]),
        appends.journal.0,
        kib(appends.pages[2]),
        worst.floor(),
    );
    let trees = [0, 1, 2].map(|at| {
        format!("{} leaves under {} levels of branch at {} KiB", shapes[at].0, shapes[at].1, PAGES[at] / 1024)
    });
    let mut record = Record::new(
        CLAIM,
        SAYS,
        &reading,
        "Nothing was timed: both sides are counted. For each commit, the bytes of the journal record that would hold \
         it, and the bytes of the pages a copy-on-write tree would write for it: every leaf an operation lands in, \
         every branch above one up to the root, one page of each large value appended to, and one page of catalog. \
         The file is loaded first and its pages are not counted",
        command,
        conditions,
        "This is arithmetic on a trace, not a reading of the kernel, which is not built. It says the journal is the \
         smaller thing to sync by a wide margin on commits of this shape, and that the margin does not depend on \
         the sizes still open. It does not say what either costs in time. The page counts leave out free-space \
         bookkeeping and leaves that merge, both of which would add to the pages. The trace's assumed parameters \
         are the size of an ordinary row, one indexed field a row, half of a step's handlers changing a row that \
         is there, and no index on a message's large field: with one, a reply's record would hold the index's \
         changes too, and so would its pages.",
    );
    record.rows[0].0 = "What was counted".to_string();
    let record = record
        .with("What was counted", "A step", &said("a step of ten handlers", &steps))
        .with("A step", "A streamed reply", &said("a commit of a streamed reply", &appends))
        .with(
            "A streamed reply",
            "The trace",
            &format!(
                "`Shape::APACK`, seed {:#x}: {} entities of which {} are messages, loaded, then {STEPS} steps and \
                 {REPLIES} replies of {} commits. The tree of rows: {}; {}; {}",
                shape.seed, shape.entities, shape.messages, shape.reply_commits, trees[0], trees[1], trees[2]
            ),
        )
        .with(
            "The trace",
            "Sizes assumed",
            &format!(
                "Each on the side that makes the journal look worse: a record's header {} bytes and {} an operation, \
                 every put journaled as its whole value; a page's header {} bytes, a leaf entry {}, a branch entry \
                 {}, a large value {} in its leaf; leaves loaded full; a value inline up to a quarter of a page",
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
    fn a_commit_s_record_is_many_times_smaller_than_its_pages_at_every_page_size() {
        let (steps, appends, shapes) = counted(Shape::SMALL, 50, 5);
        assert_eq!((steps.commits, appends.commits), (50, 5 * 41));
        for counted in [&steps, &appends] {
            assert!(counted.journal.0 > 96.0 && counted.journal.1 as f64 >= counted.journal.0);
            // Bigger pages, more bytes written for the same commit.
            assert!(counted.pages[0] < counted.pages[1] && counted.pages[1] < counted.pages[2], "{counted:?}");
            assert!(counted.least_times.iter().all(|times| *times > 2.0), "{counted:?}");
        }
        // An append is a few hundred bytes and one row; a step is ten rows.
        assert!(appends.journal.0 < steps.journal.0);
        assert!(shapes[0].0 > shapes[2].0);
    }
}
