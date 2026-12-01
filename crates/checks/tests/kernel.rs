//! The kernel held to the reference, over the kinds of operation it has so far.
//!
//! `tree.matches-reference` is not marked as held here yet: the claim is of every operation, savepoints and
//! rollbacks included, and the kernel has eleven kinds of twenty-six. The mark goes above these the day it has
//! them all.

use hardwood_checks::kernel::{KINDS, Kernel, lift};
use hardwood_checks::{Drawing, hold};

#[test]
fn the_kernel_answers_as_the_reference_on_small_trees_that_meet() {
    hold(|| Kernel::new(4096), &Drawing::of(&KINDS), 1..=60, 400, lift);
}

#[test]
fn the_kernel_answers_as_the_reference_on_a_deep_tree() {
    hold(|| Kernel::new(4096), &Drawing::deep(&KINDS), 1..=2, 20_000, lift);
}

#[test]
fn the_kernel_answers_as_the_reference_on_pages_of_every_size() {
    for page_size in [8192, 16384, 65536] {
        hold(|| Kernel::new(page_size), &Drawing::of(&KINDS), 1..=10, 400, lift);
    }
}

/// The runs above are of a kernel that did something: commits by the hundred, a file of thousands of pages, and
/// a tree that was read at commits other than the newest.
#[test]
fn what_the_kernel_was_held_over_was_a_tree_of_thousands_of_pages() {
    use hardwood_checks::{Subject, draw};
    use hardwood_reference::{Answer, At, Op};

    let mut kernel = Kernel::new(4096);
    let (mut commits, mut held_reads, mut rows) = (0, 0, 0);
    for op in draw(1, 20_000, &Drawing::deep(&KINDS), lift) {
        let answer = kernel.ask(&op).expect("the kernel answers");
        commits += usize::from(matches!(answer, Answer::Committed(_)));
        let at_a_hold = matches!(op, Op::Get { at: At::Held(_), .. } | Op::Scan { at: At::Held(_), .. });
        held_reads += usize::from(at_a_hold && !matches!(answer, Answer::Refused(_)));
        if let Answer::Pairs(pairs) = answer {
            rows = rows.max(pairs.len());
        }
    }
    let pages = kernel.db().store().end();
    assert!(
        commits > 100 && held_reads > 50 && rows > 1_000 && pages > 3_000,
        "{commits} commits, {held_reads} reads at a hold, {rows} rows in a scan, {pages} pages"
    );
}

/// A longer run than every change makes, for the nightly tier and for running by hand.
#[test]
#[ignore = "minutes: ten seeds of a deep tree, a hundred thousand operations each"]
fn the_kernel_answers_as_the_reference_on_deep_trees_at_length() {
    hold(|| Kernel::new(4096), &Drawing::deep(&KINDS), 1..=10, 100_000, lift);
    hold(|| Kernel::new(4096), &Drawing::many_trees(&KINDS), 1..=10, 30_000, lift);
}
