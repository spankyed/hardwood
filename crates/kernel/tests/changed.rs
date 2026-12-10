//! What the space keeps of what changed since it was last said, what it is when it goes back to a mark, and what it
//! keeps of how much waits: each held, after every change, to what is found by comparing and counting, over changes
//! drawn at random; and a database's commits, refused and not, its marks gone back to, its trees dropped and its space
//! followed, held to the same by the checks the kernel makes of itself in a build that checks itself.

use std::collections::BTreeSet;

use hardwood_kernel::space::Space;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

/// How many pages the space drawn at random is of.
const PAGES: usize = 48;

/// A draw of numbers from a seed.
struct Draw(u64);

impl Draw {
    fn below(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % below
    }
}

/// What a commit says of the space: the free extents, and what waits under which commit.
type Said = (BTreeSet<(u64, u64)>, BTreeSet<(u64, (u64, u64))>);

/// What is put aside at a mark, to be had again on going back: the space, its pages, what is leased, what is held out,
/// and what was said.
type Marked = (Space, [Page; PAGES], [bool; PAGES], [bool; PAGES], Said);

/// What a page is: used, free, or waiting under a commit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Used,
    Free,
    Waiting(u64),
}

/// The runs of the pages of `pages` that are as `is` says, each the first page and how many.
fn runs(pages: &[Page], is: impl Fn(usize, Page) -> bool) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for page in (0..pages.len()).filter(|page| is(*page, pages[*page])) {
        match runs.last_mut() {
            Some((first, held)) if *first + *held == page as u64 => *held += 1,
            _ => runs.push((page as u64, 1)),
        }
    }
    runs
}

/// What a commit would say of the space, found whole: the free extents with what is held out among them, by letting
/// back all that is held out of a copy; and what waits.
fn whole(space: &Space) -> Said {
    let mut all = space.clone();
    all.hold_out(&[]);
    (all.free().collect(), space.queued().collect())
}

/// A run of `pages` that are as `is` says, drawn at random: part of one, or nothing if there is none.
fn some_run(draw: &mut Draw, pages: &[Page], is: impl Fn(usize, Page) -> bool) -> Option<(u64, u64)> {
    let runs = runs(pages, is);
    let &(first, held) = runs.get(draw.below(runs.len().max(1) as u64) as usize)?;
    let skip = draw.below(held);
    Some((first + skip, 1 + draw.below(held - skip)))
}

#[test]
fn what_the_space_keeps_of_what_changed_is_what_comparing_finds() {
    let mut draw = Draw(11);
    for round in 0..300 {
        let mut space = Space::new();
        let mut pages = [Page::Used; PAGES];
        // What is leased, and what of it was free when it was last held out and has not been claimed since.
        let (mut leased, mut out) = ([false; PAGES], [false; PAGES]);
        let mut said = whole(&space);
        let mut marked: Option<Marked> = None;
        for change in 0..80 {
            let commit = change / 8;
            match draw.below(12) {
                0 | 1 => {
                    if let Some((first, held)) = some_run(&mut draw, &pages, |_, page| page == Page::Used) {
                        space.give((first, held));
                        (first..first + held).for_each(|page| pages[page as usize] = Page::Free);
                    }
                }
                2 => {
                    let wanted = 1 + draw.below(4);
                    let taken = match draw.below(3) {
                        0 => space.take(wanted).map(|first| (first, wanted)),
                        1 => space.take_lowest(wanted).map(|first| (first, wanted)),
                        _ => space.take_largest(),
                    };
                    if let Some((first, held)) = taken {
                        (first..first + held).for_each(|page| {
                            assert_eq!(pages[page as usize], Page::Free, "round {round}: only what is free is taken");
                            pages[page as usize] = Page::Used;
                        });
                    }
                }
                3 | 4 => {
                    if let Some((first, held)) = some_run(&mut draw, &pages, |_, page| page == Page::Used) {
                        space.queue(commit, (first, held));
                        (first..first + held).for_each(|page| pages[page as usize] = Page::Waiting(commit));
                    }
                }
                5 => {
                    let oldest = draw.below(commit + 1);
                    space.release(oldest);
                    let mut released = false;
                    for page in &mut pages {
                        if matches!(*page, Page::Waiting(under) if under <= oldest) {
                            *page = Page::Free;
                            released = true;
                        }
                    }
                    // What is released is held out where it is leased, with what was given back there since.
                    if released && leased.contains(&true) {
                        (0..PAGES).for_each(|at| out[at] = leased[at] && pages[at] == Page::Free);
                    }
                }
                6 => {
                    leased = [false; PAGES];
                    let leases: Vec<(u64, u64)> =
                        (0..draw.below(3)).map(|_| (draw.below(PAGES as u64 - 6), 1 + draw.below(6))).collect();
                    leases
                        .iter()
                        .for_each(|&(first, held)| (first..first + held).for_each(|at| leased[at as usize] = true));
                    space.hold_out(&leases);
                    (0..PAGES).for_each(|at| out[at] = leased[at] && pages[at] == Page::Free);
                }
                7 => {
                    // What is claimed is held out.
                    if let Some((first, held)) = some_run(&mut draw, &pages, |at, _| out[at]) {
                        space.claim((first, held));
                        (first..first + held).for_each(|page| {
                            pages[page as usize] = Page::Used;
                            out[page as usize] = false;
                        });
                    }
                }
                8 => {
                    space.said();
                    said = whole(&space);
                }
                9 => {
                    if marked.is_none() {
                        marked = Some((space.clone(), pages, leased, out, said.clone()));
                        space.mark();
                    }
                }
                10 => {
                    if let Some((was, was_pages, was_leased, was_out, was_said)) = marked.take() {
                        space.back();
                        assert_eq!(space, was, "round {round}, change {change}: going back is as it was at the mark");
                        (pages, leased, out, said) = (was_pages, was_leased, was_out, was_said);
                    }
                }
                _ => {
                    space.keep();
                    marked = None;
                }
            }
            space.assert_whole();
            let now = whole(&space);
            assert_eq!(now.0.iter().copied().collect::<Vec<_>>(), runs(&pages, |_, page| page == Page::Free));
            assert_eq!(space.free_and_out(), runs(&pages, |_, page| page == Page::Free), "round {round}");
            let changed = space.changed();
            let expected = (
                said.0.difference(&now.0).copied().collect::<BTreeSet<_>>(),
                now.0.difference(&said.0).copied().collect::<BTreeSet<_>>(),
                said.1.difference(&now.1).copied().collect::<BTreeSet<_>>(),
                now.1.difference(&said.1).copied().collect::<BTreeSet<_>>(),
            );
            assert_eq!(
                (&changed.free_out, &changed.free_in, &changed.waiting_out, &changed.waiting_in),
                (&expected.0, &expected.1, &expected.2, &expected.3),
                "round {round}, change {change}: what changed is what comparing finds"
            );
            assert_eq!(space.as_said(), said, "round {round}, change {change}: what was said is found again");
            for oldest in [None, Some(0), Some(commit / 2), Some(commit)] {
                let counted: u64 = pages
                    .iter()
                    .filter(|page| matches!(page, Page::Waiting(under) if oldest.is_none_or(|oldest| *under <= oldest)))
                    .count() as u64;
                assert_eq!(space.waiting(oldest), counted, "round {round}, change {change}: what waits is counted");
            }
        }
    }
}

const WHICH: [u8; 16] = *b"a database's own";

/// A database's commits, some refused at each of their calls in turn, marks gone back to inside them, trees dropped and
/// read a part a commit, and its space followed from what it wrote: the kernel holds, at every commit, what its space
/// kept of what changed to what comparing finds, a refused commit's space to what it was before, and what it kept of
/// how much waits to a count. The chain is begun again many times over.
#[test]
fn a_database_s_commits_keep_what_changed_as_comparing_finds_it() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let mut draw = Draw(5);
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    let mut held = Vec::new();
    let (mut refused, mut gone_back, mut dropped, mut began_again) = (0, 0, 0, 0);
    let mut chain = 0;
    for commit in 0..160u64 {
        db.begin().expect("no write is open");
        let base = draw.below(2_000);
        for n in 0..draw.below(300) {
            db.put(b"t", &row(base + n), &[commit as u8; 150]).expect("a write is open");
        }
        if draw.below(3) == 0 {
            let mark = db.savepoint().expect("a write is open");
            (0..draw.below(200)).for_each(|n| _ = db.put(b"t", &row(n * 7), &[1; 300]).expect("a write is open"));
            db.rollback(mark).expect("the mark is there");
            gone_back += 1;
        }
        match draw.below(8) {
            0 => {
                (0..1_500).for_each(|n| _ = db.put(b"big", &row(n), &[commit as u8; 200]).expect("a write is open"));
            }
            1 => dropped += usize::from(db.drop_tree(b"big").expect("a write is open")),
            2 => _ = db.delete_range(b"t", &(std::ops::Bound::Unbounded, std::ops::Bound::Excluded(row(base)))),
            _ => {}
        }
        // Refused at one of its calls, the commit is made again. A commit asks the file a call for each run of its
        // pages, its chain's among them (W3b), and its sync: two or three in most of these, a dozen in the largest,
        // so the call refused is drawn among eight. Drawn among forty, as when a commit wrote a page a call, two
        // commits in 53 were refused; among a dozen, once the chain went out with the runs, three.
        let mut committed = false;
        if draw.below(3) == 0 {
            db.store_mut().file_mut().refuse_after(Some(draw.below(8)));
            committed = db.commit().is_ok();
            refused += usize::from(!committed);
            db.store_mut().file_mut().refuse_no_more();
        }
        if !committed {
            db.commit().expect("it is committed");
        }
        if draw.below(4) == 0 {
            held.push(db.hold());
        }
        if held.len() > 3 {
            let handle = held.remove(draw.below(held.len() as u64) as usize);
            db.let_go(handle).expect("it is held");
        }
        // What it wrote of the space is what it has.
        if draw.below(5) == 0 {
            let space = db.space_of(At::Newest).expect("it is there").expect("it says the space");
            db.adopt_space(space).expect("it is what the commit wrote");
        }
        let length = db.space_of(At::Newest).expect("it is there").expect("it says the space").len;
        began_again += usize::from(length < chain);
        chain = length;
    }
    assert!(
        refused > 5 && gone_back > 5 && dropped > 3 && began_again > 3,
        "{refused} {gone_back} {dropped} {began_again}"
    );
}
