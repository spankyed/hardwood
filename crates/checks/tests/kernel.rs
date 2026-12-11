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

/// The runs above are of a kernel that did something: commits by the dozen, a file of hundreds of pages, and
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
        commits > 30 && held_reads > 30 && rows > 100 && pages > 500,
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
    for op in draw(1, 16_000, &Drawing::deep(&KINDS), lift) {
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
    // Reads are counted here. Writes are not: a commit reads before it writes, and one stopped at a read makes its
    // writes when it is asked again, with refusing held off, where none is refused. So how many writes this run
    // refuses turns on how many calls a commit makes before its first, not on one in thirty, and is counted below.
    assert!(refused(Call::CopyOut) > 20, "reads {:?}", file.asked(Call::CopyOut));
    // Writes refused alone, as the run above that refuses only writes: every write a first try makes may be refused,
    // and every operation asked again was stopped at one.
    // A commit is stopped at its first refused write and makes the rest when asked again, so a run refuses at most a
    // write for each commit it draws: those are counted over the shallow runs, of many commits, and the deep one.
    let refusing = Refusing { seed: 1, write: 10, ..Refusing::default() };
    let runs = (1..=20).map(|seed| (seed, 400, Drawing::of(&KINDS))).chain([(1, 8_000, Drawing::deep(&KINDS))]);
    let (mut writes, mut commits, mut stopped) = ((0, 0), 0, 0);
    for (seed, ops, drawing) in runs {
        let mut kernel = Kernel::refusing(4096, refusing);
        for op in draw(seed, ops, &drawing, lift) {
            let before = kernel.asked_again();
            kernel.ask(&op).expect("the kernel answers");
            commits += u64::from(op == Op::Commit);
            stopped += u64::from(op == Op::Commit && kernel.asked_again() > before);
        }
        let asked = kernel.db().store().file().asked(Call::Write);
        writes = (writes.0 + asked.0, writes.1 + asked.1);
    }
    eprintln!("writes refused alone: {writes:?}, commits {commits}, stopped at a write {stopped}");
    assert!(writes.1 > 40 && stopped > 40, "writes {writes:?}, of {commits} commits {stopped} stopped at a write");
    // A file grows seldom, so a grow is refused seldom by one call in thirty: refused one time in two, it is.
    let mut kernel = Kernel::refusing(4096, Refusing { seed: 2, grow: 2, ..Refusing::default() });
    for op in draw(1, 8_000, &Drawing::deep(&KINDS), lift) {
        kernel.ask(&op).expect("the kernel answers");
    }
    let grows = kernel.db().store().file().asked(Call::Grow);
    // With pages used again a file grows a dozen times in such a run, where it grew fifty.
    assert!(grows.1 > 1, "grows {grows:?}");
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
        stops += stopped_at_every_call(4096, &ops, &KINDS, false).unwrap_or_else(|what| panic!("seed {seed}: {what}"));
    }
    // Hundreds of trees, so that finding one reads the catalog; and runs in order, so that a commit is of many
    // pages and is stopped at each.
    for seed in 1..=3 {
        let ops = draw(seed, 400, &Drawing::many_trees(&KINDS), lift);
        stops += stopped_at_every_call(4096, &ops, &KINDS, false)
            .unwrap_or_else(|what| panic!("many trees, seed {seed}: {what}"));
        let ops = draw(seed, 700, &Drawing::deep(&KINDS), lift);
        stops +=
            stopped_at_every_call(4096, &ops, &KINDS, false).unwrap_or_else(|what| panic!("deep, seed {seed}: {what}"));
    }
    // Fewer than when the kernel had twenty-three kinds, where this asked for a thousand: the three of marks are
    // drawn now and ask the system for nothing, and a rollback takes away what a commit would have written. Fewer
    // again since a commit's values go out in the calls of its runs (W3c): 533 stops before, 465 after, each call
    // still stopped at.
    assert!(stops > 400, "{stops} stops");
}

/// After every commit the file is walked without the kernel, from the newest commit and from each commit held:
/// every page whole and what its parent says, every leaf as deep as every other, keys in order, counts and
/// hashes as said, and every page of the file exactly one of the file's own, reached, waiting or free.
// holds: space.every-page-accounted
// holds: space.said-as-a-chain
#[test]
fn every_page_is_accounted_for_after_every_commit() {
    use hardwood_checks::{Subject, draw};
    use hardwood_reference::Answer;

    let drawings = [
        (Drawing::of(&KINDS), 1..=20_u64, 400),
        (Drawing::nested(&KINDS), 1..=5, 400),
        (Drawing::many_trees(&KINDS), 1..=2, 3_000),
        (Drawing::deep(&KINDS), 1..=2, 6_000),
    ];
    let (mut walks, mut deepest, mut narrowest, mut spilled) = (0, 0, usize::MAX, 0);
    for (drawing, seeds, steps) in drawings {
        for seed in seeds {
            let mut kernel = Kernel::new(4096);
            for (step, op) in draw(seed, steps, &drawing, lift).iter().enumerate() {
                let answer = kernel.ask(op).unwrap_or_else(|failed| panic!("seed {seed}, step {step}: {failed}"));
                if matches!(answer, Answer::Committed(_)) {
                    let walked =
                        kernel.account().unwrap_or_else(|what| panic!("seed {seed}, step {step}, {op:?}: {what}"));
                    walks += 1;
                    deepest = deepest.max(walked.deepest);
                    narrowest = narrowest.min(walked.narrowest.unwrap_or(usize::MAX));
                    spilled += walked.spilled;
                }
            }
        }
    }
    // The walks were of trees worth walking: three levels of branch over the leaves, branches of a handful of
    // wide entries, and values and keys in pages of their own.
    assert!(
        walks > 300 && deepest >= 4 && narrowest <= 8 && spilled > 100,
        "{walks} walks, {deepest} levels, a branch of {narrowest}, {spilled} pages spilled"
    );
}

/// The same with the system refusing calls: a commit that was stopped and made again, or that carried on past a
/// call the system refused, has still left every page accounted for.
// holds: space.every-page-accounted
#[test]
fn every_page_is_accounted_for_when_the_system_refuses_calls() {
    use hardwood_checks::{Subject, draw};
    use hardwood_reference::Answer;
    use hardwood_sim::Refusing;

    let mut walks = 0;
    for one_in in [2, 5, 30] {
        for seed in 1..=12 {
            let mut kernel = Kernel::refusing(4096, Refusing::every_call(seed, one_in));
            for (step, op) in draw(seed, 400, &Drawing::of(&KINDS), lift).iter().enumerate() {
                let answer = kernel.ask(op).unwrap_or_else(|failed| panic!("seed {seed}, step {step}: {failed}"));
                if matches!(answer, Answer::Committed(_)) {
                    let said = |what| panic!("one call in {one_in}, seed {seed}, step {step}, {op:?}: {what}");
                    kernel.account().unwrap_or_else(said);
                    walks += 1;
                }
            }
        }
    }
    assert!(walks > 200, "{walks} walks");
}

/// The walk finds what is wrong: a page with a byte changed, a page that is free and reached, a page that is
/// nowhere, and a root said to hold what it does not.
#[test]
fn the_walk_finds_a_file_that_is_not_as_it_should_be() {
    use hardwood_checks::walk::{Said, accounted, walk};
    use hardwood_checks::{Subject, draw};
    use hardwood_kernel::tree::At;

    let mut kernel = Kernel::new(4096);
    for op in draw(3, 400, &Drawing::of(&KINDS), lift) {
        kernel.ask(&op).expect("the kernel answers");
    }
    let whole = kernel.account().expect("the file is as it should be");
    let file = kernel.db().store().file().bytes().to_vec();
    let root = kernel.db().root(At::Newest).expect("a root").map(|root| (root.child, root.height));
    let (child, height) = root.expect("the newest commit has trees");
    assert_eq!(walk(&file, root), Ok(whole.clone()));

    // Any byte of any page reached, changed: the page is not whole, or is not what its parent has.
    for page in whole.reached.iter().take(6) {
        for at in [0, 9, 17, 2000, 4095] {
            let mut damaged = file.clone();
            damaged[*page as usize * 4096 + at] ^= 0x40;
            assert!(walk(&damaged, root).is_err(), "page {page} with byte {at} changed was walked");
        }
    }
    // A root said to hold one key more, or to be a level deeper or shallower than it is.
    let more = hardwood_format::branch::Child { count: child.count + 1, ..child };
    assert!(walk(&file, Some((more, height))).is_err());
    assert!(walk(&file, Some((child, height + 1))).is_err());
    assert!(height == 1 || walk(&file, Some((child, height - 1))).is_err());

    // The pages as they are accounted for, and then with one page free that is reached, one nowhere, and one
    // free twice.
    let end = kernel.db().store().end();
    let reached = *whole.reached.iter().next().expect("a page is reached");
    let rest: Vec<(u64, u64)> = (1..end).filter(|page| !whole.reached.contains(page)).map(|page| (page, 1)).collect();
    let said = |free: Vec<(u64, u64)>| Said { end, free, waiting: Default::default(), space: Vec::new() };
    assert_eq!(accounted(&whole, &[], &said(rest.clone())), Ok(()));
    let both = [rest.clone(), vec![(reached, 1)]].concat();
    assert!(accounted(&whole, &[], &said(both)).unwrap_err().contains("reached from the newest commit and is free"));
    let lost = accounted(&whole, &[], &said(rest[1..].to_vec())).unwrap_err();
    assert!(lost.contains("is not reached from the newest commit, is not waiting and is not free"), "{lost}");
    let twice = [rest.clone(), vec![rest[0]]].concat();
    assert!(accounted(&whole, &[], &said(twice)).unwrap_err().contains("is free and is free"));
    // A page that is free and that a held commit reaches.
    let held = hardwood_checks::walk::Walked { reached: [rest[0].0].into(), ..Default::default() };
    assert!(accounted(&whole, &[held], &said(rest)).unwrap_err().contains("the held commit 0 reaches it"));
}

/// Long runs with commits held and let go while the system refuses calls. A commit nothing holds has its pages
/// written over, so a hold let go late, or a commit stopped while it was freeing, is where a read of a held
/// commit would go wrong; and joining small leaves reads pages at commit that a refusal can stop. The kernel is
/// held to the reference at every operation, and the file is walked after every commit.
// holds: tree.matches-reference
// holds: space.every-page-accounted
#[test]
fn held_commits_are_read_and_every_page_accounted_for_over_long_runs_under_refusals() {
    use hardwood_checks::Subject;
    use hardwood_checks::draw;
    use hardwood_reference::{Answer, Kind, Reference};
    use hardwood_sim::Refusing;

    // Holds taken and let go three times as often as they are drawn among all the kinds.
    let mut kinds = KINDS.to_vec();
    kinds.extend([Kind::Hold, Kind::LetGo, Kind::Hold, Kind::LetGo]);
    let (mut walks, mut held_at_once) = (0, 0);
    for (drawing, steps, one_in, stops) in [
        (Drawing::of(&kinds), 3_000, 4, 1),
        (Drawing::of(&kinds), 3_000, 40, 2),
        (Drawing::many_trees(&kinds), 6_000, 20, 1),
        (Drawing::deep(&kinds), 10_000, 25, 2),
    ] {
        for seed in 1..=3 {
            let (mut reference, mut kernel) =
                (Reference::new(lift), Kernel::refusing_each(4096, Refusing::every_call(seed, one_in), stops));
            for (step, op) in draw(seed, steps, &drawing, lift).iter().enumerate() {
                let (expected, answer) = (reference.ask(op), kernel.ask(op));
                assert_eq!(answer, Ok(expected.clone()), "one call in {one_in}, seed {seed}, step {step}, {op:?}");
                held_at_once = held_at_once.max(reference.holds().len());
                if matches!(expected, Answer::Committed(_)) {
                    let said = |what| panic!("one call in {one_in}, seed {seed}, step {step}, {op:?}: {what}");
                    kernel.account().unwrap_or_else(said);
                    walks += 1;
                }
            }
        }
    }
    assert!(walks > 500 && held_at_once >= 4, "{walks} walks, {held_at_once} commits held at once");
}

/// The same of a kernel that has forgotten every page it kept before each operation, so that the operation reads
/// its pages from the file and is stopped at each of those reads: at the read of the catalog that finds a tree,
/// at each page on the way down, at the pages at the ends of a range, at the pages a commit joins.
#[test]
fn the_kernel_answers_as_the_reference_stopped_at_every_read_of_a_cold_kernel() {
    use hardwood_checks::draw;
    use hardwood_checks::kernel::stopped_at_every_call;

    let mut stops = 0;
    for seed in 1..=12 {
        let ops = draw(seed, 150, &Drawing::of(&KINDS), lift);
        stops += stopped_at_every_call(4096, &ops, &KINDS, true).unwrap_or_else(|what| panic!("seed {seed}: {what}"));
    }
    for seed in 1..=2 {
        let ops = draw(seed, 250, &Drawing::many_trees(&KINDS), lift);
        let said = |what| panic!("many trees, seed {seed}: {what}");
        stops += stopped_at_every_call(4096, &ops, &KINDS, true).unwrap_or_else(said);
        let ops = draw(seed, 400, &Drawing::deep(&KINDS), lift);
        stops +=
            stopped_at_every_call(4096, &ops, &KINDS, true).unwrap_or_else(|what| panic!("deep, seed {seed}: {what}"));
    }
    assert!(stops > 500, "{stops} stops");
}

/// A deep tree that keeps a sum and a least and greatest: every branch entry's summary, and the catalog entry's,
/// is what the rows under it come to, recomputed by the walk from the rows.
// holds: summary.exact
#[test]
fn every_summary_a_branch_keeps_is_what_its_rows_come_to() {
    use hardwood_checks::{Subject, draw};
    use hardwood_reference::{Answer, Field, Layout, Op, Reference};

    let layout = Layout { sum: Some(Field { at: 0, width: 4 }), least_and_greatest: Some(Field { at: 1, width: 8 }) };
    let mut summaries = 0;
    for seed in 1..=2 {
        let (mut reference, mut kernel) = (Reference::new(lift), Kernel::new(4096));
        // The deep drawing's one tree, made with a layout before anything is put into it.
        let made = [Op::Begin, Op::Create { tree: b"t0".to_vec(), layout }, Op::Commit];
        let ops = made.into_iter().chain(draw(seed, 8_000, &Drawing::deep(&KINDS), lift));
        for (step, op) in ops.enumerate() {
            let (expected, answer) = (reference.ask(&op), kernel.ask(&op));
            assert_eq!(answer, Ok(expected.clone()), "seed {seed}, step {step}, {op:?}");
            if matches!(expected, Answer::Committed(_)) {
                let walked = kernel.account().unwrap_or_else(|what| panic!("seed {seed}, step {step}: {what}"));
                summaries = summaries.max(walked.summaries);
            }
        }
    }
    assert!(summaries > 300, "{summaries} summaries held in one walk");
}

/// Every commit's pages are where the rule puts them: in the smallest free extent that holds them all, one after
/// another; or, where none does, in the largest free extents first and then at the end of the file. Read from
/// outside: what was free when the commit began, and the writes the simulated file saw.
// holds: space.commit-in-runs
// holds: space.chain-bounded
#[test]
fn every_commit_takes_its_pages_in_runs() {
    use hardwood_checks::runs::{Taken, in_runs};
    use hardwood_checks::{Subject, draw};
    use hardwood_reference::{Answer, Op};

    let (mut commits, mut in_one_extent, mut over_several, mut grew, mut apart) = (0, 0, 0, 0, 0);
    let mut spaces = 0;
    for (drawing, seeds, steps) in [
        (Drawing::of(&KINDS), 1..=20_u64, 500),
        (Drawing::of(&KINDS), 21..=24, 4_000),
        (Drawing::many_trees(&KINDS), 1..=2, 4_000),
        (Drawing::deep(&KINDS), 1..=3, 8_000),
    ] {
        for seed in seeds {
            let mut kernel = Kernel::new(4096);
            for (step, op) in draw(seed, steps, &drawing, lift).iter().enumerate() {
                let free = kernel.free_for_a_commit();
                kernel.db_mut().store_mut().file_mut().forget_log();
                let answer = kernel.ask(op).unwrap_or_else(|failed| panic!("seed {seed}, step {step}: {failed}"));
                if *op != Op::Commit || !matches!(answer, Answer::Committed(_)) {
                    continue;
                }
                let walked = kernel.account().unwrap_or_else(|what| panic!("seed {seed}, step {step}: {what}"));
                let taken = Taken { writes: kernel.written(), values: walked.runs, ..free };
                let written: Vec<u64> = taken.writes.iter().map(|(first, _)| *first).collect();
                let valued = taken.values.iter().any(|(first, pages)| *pages > 1 && written.contains(first));
                in_runs(&taken).unwrap_or_else(|what| panic!("seed {seed}, step {step}: {what}\n{taken:?}"));
                let space = kernel.newest_space().expect("the space reads");
                if !space.is_empty() {
                    let free = kernel.newest_free().expect("the space reads").expect("there is one");
                    hardwood_checks::runs::space_placed(taken.end, &free, &space)
                        .unwrap_or_else(|what| panic!("seed {seed}, step {step}: {what}\n{taken:?}"));
                    spaces += 1;
                }
                let wrote: u64 = taken.writes.iter().map(|(_, pages)| pages).sum();
                let held_them = taken.free.iter().any(|(_, pages)| *pages >= wrote + 2);
                commits += 1;
                in_one_extent += u64::from(wrote > 1 && held_them);
                let several = wrote > 1 && !taken.free.iter().any(|(_, pages)| *pages >= wrote);
                over_several += u64::from(several && !taken.free.is_empty());
                apart += u64::from(several && taken.free.len() > 1 && valued);
                grew += u64::from(taken.writes.iter().any(|(first, pages)| first + pages > taken.end));
            }
        }
    }
    // Commits of each kind were held: those a free extent held whole, those none held, and of those the ones
    // with a value of several pages to place apart from the rest and more than one free extent to choose from.
    assert!(spaces > 300, "{spaces} commits' spaces held to where they go");
    assert!(
        commits > 300 && in_one_extent > 50 && over_several > 20 && grew > 50 && apart > 20,
        "{commits} commits: {in_one_extent} in one extent, {over_several} over several, {apart} of them with values \
         to place apart, {grew} grew the file"
    );
}

/// Writes that spill what they have in memory once they hold four nodes, so that nearly every write of more than
/// a leaf spills: answered as the reference answers, and every page accounted for after every operation, a
/// write open or not, what the open write spilled being its own.
// holds: tree.matches-reference
// holds: space.every-page-accounted
#[test]
fn writes_that_spill_answer_as_the_reference_and_account_for_every_page_at_every_step() {
    use hardwood_checks::{Subject, draw};

    hold(|| Kernel::bounded(4096, 4), &Drawing::of(&KINDS), 1..=30, 400, lift);
    hold(|| Kernel::bounded(4096, 4), &Drawing::nested(&KINDS), 1..=10, 400, lift);
    hold(|| Kernel::bounded(4096, 4), &Drawing::deep(&KINDS), 1..=2, 4_000, lift);
    let mut open = 0;
    for (drawing, seeds, steps) in [
        (Drawing::of(&KINDS), 1..=10_u64, 400),
        (Drawing::deep(&KINDS), 1..=2, 3_000),
        (Drawing::nested(&KINDS), 1..=4, 400),
    ] {
        for seed in seeds {
            let mut kernel = Kernel::bounded(4096, 4);
            for (step, op) in draw(seed, steps, &drawing, lift).iter().enumerate() {
                kernel.ask(op).unwrap_or_else(|failed| panic!("seed {seed}, step {step}: {failed}"));
                open += usize::from(!kernel.db().spilled_pages().is_empty());
                kernel.account().unwrap_or_else(|what| panic!("seed {seed}, step {step}, {op:?}: {what}"));
            }
        }
    }
    assert!(open > 200, "only {open} steps had a write that had spilled");
}

/// A bulk load into one new tree, at the kernel's own bound: 40 MB of rows in one write, in the order of their keys and
/// scattered, spills as it goes and holds no more in memory than the bound and what a look may pass it by, and
/// what it commits is every row.
// holds: tree.matches-reference
#[test]
fn a_load_of_one_new_tree_spills_within_the_bound_and_keeps_every_row() {
    use hardwood_kernel::tree::{At, BOUND};

    const ROWS: u64 = 100_000;
    const VALUE: usize = 400;
    for scattered in [false, true] {
        let mut kernel = Kernel::new(4096);
        let db = kernel.db_mut();
        db.begin().expect("begun");
        // A multiplier prime to the count visits each number once, in no order.
        let key = |n: u64| if scattered { n * 99_991 % ROWS } else { n };
        let (mut most, mut spills) = (0, 0);
        for n in 0..ROWS {
            let key = key(n);
            db.put(b"t", &key.to_be_bytes(), &vec![key as u8; VALUE]).expect("put");
            if n % 64 == 63 {
                // What has been put and not spilled, as pages: what memory holds, but for what a page wastes.
                let pages = ((n + 1) * (VALUE + 8) as u64 / 4096) as usize;
                let held = pages.saturating_sub(db.spilled_pages().len());
                most = most.max(held);
                spills = spills.max(db.spilled_pages().len());
            }
        }
        assert!(spills > 0, "scattered {scattered}: nothing spilled of {ROWS} rows");
        // The bound, an eighth of it that may come in between two counts, and a look's worth of rows.
        assert!(most < BOUND * 2, "scattered {scattered}: {most} pages held, the bound being {BOUND}");
        db.commit().expect("committed");
        let (mut seen, mut next) = (0_u64, 0_u64);
        let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
        for (key, value) in db.scan(At::Newest, b"t", &all, false, usize::MAX).expect("read") {
            assert_eq!(key, next.to_be_bytes().to_vec());
            assert_eq!(value, vec![next as u8; VALUE]);
            next += 1;
            seen += 1;
        }
        assert_eq!(seen, ROWS);
        kernel.account().unwrap_or_else(|what| panic!("scattered {scattered}: {what}"));
    }
}

/// Trees of few keys whose values are most of them too long for a cell, some just short of it and some just past, over
/// writes that spill and writes that do not, marks set and gone back to, ranges deleted, trees dropped and moved: each
/// value that is not put again is carried from leaf to leaf, and answered and accounted for as one that is.
// holds: tree.matches-reference
// holds: space.every-page-accounted
#[test]
fn values_that_are_carried_on_answer_as_the_reference_and_account_for_every_page() {
    use hardwood_checks::{Subject, draw};

    let long = |names: u64, keys: u64, marks: usize| Drawing {
        names,
        keys,
        marks,
        value: (900, 9_000),
        long_key_one_in: 9,
        unbounded_one_in: 3,
        ..Drawing::of(&KINDS)
    };
    for (names, keys, marks) in [(1, 12, 3), (3, 24, 4), (2, 90, 2)] {
        let drawing = long(names, keys, marks);
        hold(|| Kernel::new(4096), &drawing, 1..=20, 400, lift);
        hold(|| Kernel::bounded(4096, 1), &drawing, 1..=20, 400, lift);
        hold(|| Kernel::bounded(4096, 3), &drawing, 21..=40, 400, lift);
        hold(|| Kernel::bounded(16_384, 2), &drawing, 41..=50, 400, lift);
        for (seed, bound) in (1..=5_u64).flat_map(|seed| [(seed, 1), (seed, 4), (seed, 4_000)]) {
            let mut kernel = Kernel::bounded(4096, bound);
            for (step, op) in draw(seed, 400, &drawing, lift).iter().enumerate() {
                kernel.ask(op).unwrap_or_else(|failed| panic!("seed {seed}, step {step}: {failed}"));
                kernel.account().unwrap_or_else(|what| panic!("seed {seed}, step {step}, {op:?}: {what}"));
            }
        }
    }
}

#[test]
#[ignore = "scratch"]
fn scratch_which_seed() {
    std::panic::set_hook(Box::new(|_| {}));
    for seed in 1..=10u64 {
        let fails = |n: usize| std::panic::catch_unwind(|| hold(|| Kernel::new(4096), &Drawing::deep(&KINDS), seed..=seed, n, lift)).is_err();
        if !fails(100_000) {
            eprintln!("deep seed {seed}: ok");
            continue;
        }
        let (mut lo, mut hi) = (1usize, 100_000usize);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if fails(mid) { hi = mid } else { lo = mid + 1 }
        }
        eprintln!("deep seed {seed}: first fails at {lo}");
        return;
    }
}
