//! The kernel held to the reference, over every kind of operation there is.
//!
//! `summary.exact` is held by the same runs as `tree.matches-reference`: the reference's count, rank, select,
//! sum, least and greatest and content hash are each a plain pass over an ordered map, and the kernel's are
//! answered from what its branches keep. They are asked at ranges drawn from a seed, and of every tree whole
//! each time everything is read.

use hardwood_checks::kernel::{KINDS, Kernel, lift};
use hardwood_checks::{Drawing, hold};

// holds: tree.matches-reference
// holds: summary.exact
#[test]
fn the_kernel_answers_as_the_reference_on_small_trees_that_meet() {
    hold(|| Kernel::new(4096), &Drawing::of(&KINDS), 1..=60, 400, lift);
}

/// A write taken six marks deep and rolled back to its first as often as to any other: apack-state nests three
/// on every step.
// holds: tree.matches-reference
#[test]
fn the_kernel_answers_as_the_reference_under_marks_six_deep() {
    hold(|| Kernel::new(4096), &Drawing::nested(&KINDS), 1..=40, 600, lift);
}

/// Hundreds of trees, so that the catalog is a tree that splits.
// holds: tree.matches-reference
#[test]
fn the_kernel_answers_as_the_reference_on_hundreds_of_trees() {
    hold(|| Kernel::new(4096), &Drawing::many_trees(&KINDS), 1..=3, 6_000, lift);
}

// holds: tree.matches-reference
// holds: summary.exact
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

/// The runs above are of a kernel that did something: commits by the dozen, a file of thousands of pages, and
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
        commits > 30 && held_reads > 30 && rows > 100 && pages > 3_000,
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

/// The system refuses a call under an operation, at a place a seed chooses, and the operation is asked again.
/// A call the system refuses has changed nothing, so the kernel still answers as the reference: at the operation
/// that was stopped, when it gets through, and at every read after. The system is asked little: a put is in
/// memory, and it is a commit that writes. So one call in two stops nearly every commit at its first page, and
/// one in three hundred stops a large one far into its writes.
#[test]
fn the_kernel_answers_as_the_reference_when_the_system_refuses_calls_under_it() {
    use hardwood_sim::Refusing;
    for one_in in [2, 5, 20] {
        let refusing = Refusing::every_call(u64::from(one_in), one_in);
        hold(|| Kernel::refusing(4096, refusing), &Drawing::of(&KINDS), 1..=20, 400, lift);
    }
    for one_in in [5, 30, 300] {
        let refusing = Refusing::every_call(u64::from(one_in), one_in);
        hold(|| Kernel::refusing(4096, refusing), &Drawing::deep(&KINDS), 1..=1, 12_000, lift);
    }
}

/// Each kind of call refused alone, so that a commit is stopped at a write, at a grow and at a read, and not
/// only wherever one refusal in a few happens to fall.
#[test]
fn the_kernel_answers_as_the_reference_when_one_kind_of_call_is_refused() {
    use hardwood_sim::Refusing;
    let none = Refusing::default();
    for refusing in [
        Refusing { seed: 1, write: 10, ..none },
        Refusing { seed: 2, grow: 2, ..none },
        Refusing { seed: 3, copy_out: 10, ..none },
        Refusing { seed: 4, sync: 2, ..none },
    ] {
        hold(|| Kernel::refusing(4096, refusing), &Drawing::of(&KINDS), 1..=20, 400, lift);
        hold(|| Kernel::refusing(4096, refusing), &Drawing::deep(&KINDS), 1..=1, 8_000, lift);
    }
}

/// Those runs were of a system that did refuse: operations were asked again by the hundred, commits among them,
/// stopped at writes, at reads and at grows of the file.
#[test]
fn what_was_refused_was_asked_again_by_the_hundred() {
    use hardwood_checks::{Subject, draw};
    use hardwood_reference::Op;
    use hardwood_sim::{Call, Refusing};

    let mut kernel = Kernel::refusing(4096, Refusing::every_call(9, 30));
    let mut commits_asked_again = 0;
    for op in draw(1, 12_000, &Drawing::deep(&KINDS), lift) {
        let before = kernel.asked_again();
        kernel.ask(&op).expect("the kernel answers");
        commits_asked_again += u64::from(op == Op::Commit && kernel.asked_again() > before);
    }
    let file = kernel.db().store().file();
    let refused = |call| file.asked(call).1;
    assert!(
        kernel.asked_again() > 50 && commits_asked_again > 10,
        "{} asked again, {commits_asked_again} of them commits",
        kernel.asked_again()
    );
    assert!(
        refused(Call::Write) > 20 && refused(Call::CopyOut) > 20,
        "writes {:?}, reads {:?}",
        file.asked(Call::Write),
        file.asked(Call::CopyOut)
    );
    // A file grows seldom, so a grow is refused seldom by one call in thirty: refused one time in two, it is.
    let mut kernel = Kernel::refusing(4096, Refusing { seed: 2, grow: 2, ..Refusing::default() });
    for op in draw(1, 8_000, &Drawing::deep(&KINDS), lift) {
        kernel.ask(&op).expect("the kernel answers");
    }
    let grows = kernel.db().store().file().asked(Call::Grow);
    assert!(grows.1 > 4, "grows {grows:?}");
}

/// An operation stopped twice and three times before it gets through. The first try of a commit takes pages and
/// writes some; the second takes more, further on; and what a read can see is as it was after each.
#[test]
fn the_kernel_answers_as_the_reference_when_an_operation_is_stopped_more_than_once() {
    use hardwood_sim::Refusing;
    for (one_in, stops) in [(2, 2), (2, 3), (10, 2), (60, 3)] {
        let refusing = Refusing::every_call(u64::from(one_in), one_in);
        hold(|| Kernel::refusing_each(4096, refusing, stops), &Drawing::of(&KINDS), 1..=20, 400, lift);
        hold(|| Kernel::refusing_each(4096, refusing, stops), &Drawing::deep(&KINDS), 1..=1, 8_000, lift);
    }
}

/// Every operation stopped at every one of its calls in turn: at each read, each write, each grow and the sync
/// of each. Not by a rate, which may never fall on the one call that matters, but each call of each operation,
/// over lists short enough to ask afresh for every stop.
#[test]
fn the_kernel_answers_as_the_reference_stopped_at_every_call_of_every_operation() {
    use hardwood_checks::draw;
    use hardwood_checks::kernel::stopped_at_every_call;

    let mut stops = 0;
    for seed in 1..=30 {
        let ops = draw(seed, 200, &Drawing::of(&KINDS), lift);
        stops += stopped_at_every_call(4096, &ops, &KINDS).unwrap_or_else(|what| panic!("seed {seed}: {what}"));
    }
    // Hundreds of trees, so that finding one reads the catalog; and runs in order, so that a commit is of many
    // pages and is stopped at each.
    for seed in 1..=3 {
        let ops = draw(seed, 400, &Drawing::many_trees(&KINDS), lift);
        stops +=
            stopped_at_every_call(4096, &ops, &KINDS).unwrap_or_else(|what| panic!("many trees, seed {seed}: {what}"));
        let ops = draw(seed, 700, &Drawing::deep(&KINDS), lift);
        stops += stopped_at_every_call(4096, &ops, &KINDS).unwrap_or_else(|what| panic!("deep, seed {seed}: {what}"));
    }
    // Fewer than when the kernel had twenty-three kinds, where this asked for a thousand: the three of marks are
    // drawn now and ask the system for nothing, and a rollback takes away what a commit would have written.
    assert!(stops > 500, "{stops} stops");
}
