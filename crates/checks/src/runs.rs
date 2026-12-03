//! Where a commit put its pages, held to `space.commit-in-runs`.
//!
//! A checkpoint syncs every page written since the one before, and what that costs turns on where those pages
//! lie far more than on how large they are (`records/page.size.md`). So a commit's pages are taken in runs, and
//! this holds a commit to that from outside: from the pages that were free when it began, and the writes the
//! simulated file saw it make.
//!
//! **The rule, as the design states it.** A commit's pages are counted. If one free extent holds them all, they
//! are all in the smallest such extent, one after another, but for the gap a page that gave way can leave. If
//! none does, its values and its other pages are placed apart. Each key or value that lies in several pages of
//! its own is a run, and is given the smallest free extent that holds it, the longest first, or the end of the
//! file where none does. The other pages, which go one at a time, are then given the largest extents left,
//! largest first, and the end of the file for the rest.
//!
//! **What is held here**, each a thing that can be seen from outside:
//!
//! - a page is written only where one was free, or past the end the file had: never over a page in use;
//! - if a free extent could hold everything the commit wrote with room for the gap, everything is in one extent,
//!   within a span no longer than what was written and the gap, and no smaller extent could have held it;
//! - if none could hold what was written, each run of several is whole in one free extent or whole past the end,
//!   and what is left free once they are placed is, extent for extent, as long as the rule leaves it: so none
//!   went past the end with an extent that held it, and none broke a longer extent than it had to;
//! - and the pages that go one at a time are past the end only when no free extent is left, and lie in no more
//!   runs than the extents left force, which is how many of the largest of them it takes to hold those pages.
//!
//! Which pages are a run of several is not guessed from the writes: it is what a walk of the commit finds
//! lying in pages of its own (`Walked::runs`).

use std::collections::BTreeSet;

/// How many pages a commit may count and not write: a root that gave way, and the page that held it.
const GAP: u64 = 2;

/// What a commit began with and what it wrote.
#[derive(Clone, Debug, Default)]
pub struct Taken {
    /// The extents that were free for it: a first page and how many, none touching another.
    pub free: Vec<(u64, u64)>,
    /// The first page the file had never given out.
    pub end: u64,
    /// Each write it made: its first page and how many pages.
    pub writes: Vec<(u64, u64)>,
    /// Each run of pages the commit it made reaches that holds a key's or a value's bytes: its first page and
    /// how many. The runs of several that it wrote are its values.
    pub values: Vec<(u64, u64)>,
}

/// Pages as extents: runs of pages one after another.
pub fn extents(pages: &BTreeSet<u64>) -> Vec<(u64, u64)> {
    let mut extents: Vec<(u64, u64)> = Vec::new();
    for page in pages {
        match extents.last_mut() {
            Some((first, many)) if *first + *many == *page => *many += 1,
            _ => extents.push((*page, 1)),
        }
    }
    extents
}

/// Hold what a commit took to the rule.
///
/// # Errors
///
/// What it did that the rule does not allow.
pub fn in_runs(taken: &Taken) -> Result<(), String> {
    let written: BTreeSet<u64> = taken.writes.iter().flat_map(|(first, pages)| *first..first + pages).collect();
    let wrote = written.len() as u64;
    if wrote == 0 {
        return Ok(());
    }
    let within = |page: u64| taken.free.iter().copied().find(|(first, pages)| (*first..first + pages).contains(&page));
    if let Some(page) = written.iter().find(|page| **page < taken.end && within(**page).is_none()) {
        return Err(format!("page {page} was written, and it was not free"));
    }
    let (lowest, highest) = (*written.first().expect("some"), *written.last().expect("some"));
    let grew = highest >= taken.end;
    let roomy = taken.free.iter().any(|(_, pages)| *pages >= wrote + GAP);
    if roomy {
        // Some free extent held everything, whatever was counted and not written.
        let (Some(extent), false) = (within(lowest), grew) else {
            return Err(format!("{wrote} pages went past the end of the file with a free extent that held them all"));
        };
        if within(highest) != Some(extent) {
            return Err(format!("{wrote} pages are in more than one free extent, and one held them all"));
        }
        if highest - lowest + 1 > wrote + GAP {
            return Err(format!(
                "{wrote} pages are spread over {} in an extent that held them one after another",
                highest - lowest + 1
            ));
        }
        if let Some(smaller) = taken.free.iter().find(|(_, pages)| *pages >= wrote + GAP && *pages < extent.1) {
            return Err(format!("{wrote} pages were put in an extent of {} with one of {} free", extent.1, smaller.1));
        }
        return Ok(());
    }
    if taken.free.iter().any(|(_, pages)| *pages >= wrote) {
        // An extent that holds what was written and may not hold what was counted: either way is the rule's.
        return Ok(());
    }
    // No extent held them: the values and the other pages are placed apart.
    let mut values: Vec<(u64, u64)> =
        taken.values.iter().copied().filter(|(first, pages)| *pages > 1 && written.contains(first)).collect();
    // The longest first; and of values as long as each other, those in a free extent before those past the end,
    // since which of them the rule put where cannot be seen and does not matter.
    values.sort_unstable_by_key(|(first, pages)| (core::cmp::Reverse(*pages), *first >= taken.end));
    let of_values: BTreeSet<u64> = values.iter().flat_map(|(first, pages)| *first..first + pages).collect();
    if let Some(page) = of_values.iter().find(|page| !written.contains(page)) {
        return Err(format!("page {page} is of a value the commit wrote, and the commit did not write it"));
    }
    // What the rule leaves free once the values are placed, as the lengths of the extents: the longest value
    // first, each from the smallest extent that holds it, which is left shorter by it, or from the end.
    let mut ruled: Vec<u64> = taken.free.iter().map(|(_, pages)| *pages).collect();
    for (first, pages) in &values {
        let past = *first >= taken.end;
        if !past && within(*first) != within(first + pages - 1) {
            return Err(format!("a value of {pages} pages at page {first} is not whole in one free extent"));
        }
        match ruled.iter_mut().filter(|held| **held >= *pages).min() {
            Some(held) if past => {
                return Err(format!(
                    "a value of {pages} pages went past the end of the file with {held} pages free one after another"
                ));
            }
            Some(held) => *held -= pages,
            None if past => {}
            None => return Err(format!("a value of {pages} pages is at page {first}, and the rule has it at the end")),
        }
    }
    ruled.retain(|pages| *pages > 0);
    ruled.sort_unstable_by(|one, other| other.cmp(one));
    let free: BTreeSet<u64> = taken.free.iter().flat_map(|(first, pages)| *first..first + pages).collect();
    let after: BTreeSet<u64> = free.difference(&of_values).copied().collect();
    let mut left: Vec<u64> = extents(&after).iter().map(|(_, pages)| *pages).collect();
    left.sort_unstable_by(|one, other| other.cmp(one));
    if left != ruled {
        return Err(format!(
            "the values were placed so that the free extents left are of {left:?} pages, and the rule leaves {ruled:?}"
        ));
    }
    // The pages that go one at a time.
    let of_the_tree: BTreeSet<u64> = written.difference(&of_values).copied().collect();
    let unused = after.difference(&written).count();
    if of_the_tree.iter().any(|page| *page >= taken.end) && unused > 0 {
        return Err(format!("a page of the tree went past the end of the file with {unused} free pages not used"));
    }
    // In no more runs than the free space forces: in the largest extents left first, they would lie in so many
    // runs, and they lie in no more than that and the gap.
    let (mut to_place, mut forced) = (of_the_tree.len() as u64, 0);
    for size in left {
        if to_place == 0 {
            break;
        }
        to_place = to_place.saturating_sub(size);
        forced += 1;
    }
    forced += u64::from(to_place > 0);
    let lie_in = extents(&of_the_tree).len() as u64;
    // A page that gave way is counted and not written, and can cut one run in two.
    if lie_in > forced + 1 {
        return Err(format!(
            "the tree's {} pages lie in {lie_in} runs, and the free extents left force no more than {forced}",
            of_the_tree.len()
        ));
    }
    Ok(())
}

/// Hold where a commit put its space to the rule for it: written last, in as many pages as the space then
/// needed, at the head of the smallest free extent that held it (the lowest of those as small), or past the end
/// of the file if none was large enough.
///
/// The space as it was then is not what was free when the commit began: a commit also frees, as it goes, what
/// earlier commits dropped whole and it has now read. So it is taken from what the space says of itself, which
/// the accounting holds to the file: its free extents, with its own pages given back to the one they came from.
///
/// # Errors
///
/// Where it was put, if the rule put it elsewhere.
pub fn space_placed(end_before: u64, free_after: &[(u64, u64)], space: (u64, u64)) -> Result<(), String> {
    let (first, pages) = space;
    // The extent it was taken from: its own pages and what was left after them.
    let rest = free_after.iter().find(|(at, _)| *at == first + pages).map_or(0, |(_, held)| *held);
    let taken_from = (first, pages + rest);
    let others = free_after.iter().copied().filter(|(at, _)| *at != first + pages);
    let smaller =
        others.filter(|(_, held)| *held >= pages).find(|(at, held)| (*held, *at) < (taken_from.1, taken_from.0));
    if first >= end_before {
        // Past the end: only if nothing free held it. A commit's pages taken past the end and not written are
        // given back as free there, and the space may rightly go into them; that would read here as past the
        // end with an extent free. It would fail this, loudly, and has not in any run.
        return match free_after.iter().find(|(_, held)| *held >= pages) {
            Some((at, held)) => Err(format!(
                "the commit's space of {pages} pages went past the end, at page {first}, with {held} free at {at}"
            )),
            None => Ok(()),
        };
    }
    match smaller {
        Some((at, held)) => Err(format!(
            "the commit's space of {pages} pages is at page {first}, in an extent of {}, and one of {held} at {at} held it",
            taken_from.1
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Taken, in_runs};

    fn taken(free: &[(u64, u64)], end: u64, writes: &[(u64, u64)]) -> Taken {
        valued(free, end, writes, &[])
    }

    fn valued(free: &[(u64, u64)], end: u64, writes: &[(u64, u64)], values: &[(u64, u64)]) -> Taken {
        Taken { free: free.to_vec(), end, writes: writes.to_vec(), values: values.to_vec() }
    }

    #[test]
    fn a_commit_that_one_extent_holds_is_in_the_smallest_such_one_after_another() {
        let free = [(10, 4), (20, 8), (40, 30)];
        // Five pages: the extent of eight is the smallest that holds them, and they are one after another.
        assert_eq!(in_runs(&taken(&free, 100, &[(20, 1), (21, 1), (22, 1), (23, 1), (24, 1)])), Ok(()));
        // With a gap of a page that gave way.
        assert_eq!(in_runs(&taken(&free, 100, &[(20, 1), (21, 1), (23, 1), (24, 1), (25, 1)])), Ok(()));
        // A value of three pages among them is in the same run.
        assert_eq!(in_runs(&taken(&free, 100, &[(20, 3), (23, 1), (24, 1)])), Ok(()));
        // In the larger extent, with the smaller one free.
        assert!(in_runs(&taken(&free, 100, &[(40, 1), (41, 1), (42, 1), (43, 1), (44, 1)])).is_err());
        // Scattered within the right extent.
        assert!(in_runs(&taken(&[(40, 30)], 100, &[(40, 1), (45, 1), (50, 1), (55, 1), (60, 1)])).is_err());
        // In two extents.
        assert!(in_runs(&taken(&free, 100, &[(20, 1), (21, 1), (22, 1), (40, 1), (41, 1)])).is_err());
        // At the end of the file, with an extent that held them.
        assert!(in_runs(&taken(&free, 100, &[(100, 1), (101, 1), (102, 1), (103, 1), (104, 1)])).is_err());
    }

    #[test]
    fn a_page_is_written_only_where_one_was_free_or_past_the_end() {
        assert_eq!(in_runs(&taken(&[], 100, &[(100, 1), (101, 1)])), Ok(()));
        assert!(in_runs(&taken(&[(10, 4)], 100, &[(50, 1)])).unwrap_err().contains("was not free"));
        assert!(in_runs(&taken(&[(10, 4)], 100, &[(13, 2)])).unwrap_err().contains("page 14"));
        assert_eq!(in_runs(&taken(&[(10, 4)], 100, &[])), Ok(()));
    }

    #[test]
    fn a_commit_no_extent_holds_puts_its_single_pages_in_the_largest_first_and_then_the_end() {
        let free = [(1, 1), (74, 7)];
        // Ninety-six pages: the seven, the one, and the rest at the end.
        let mut writes: Vec<(u64, u64)> = (74..81).chain([1]).chain(106..194).map(|page| (page, 1)).collect();
        assert_eq!(in_runs(&taken(&free, 106, &writes)), Ok(()));
        // The end used with the extent of one left free.
        writes.retain(|(first, _)| *first != 1);
        assert!(in_runs(&taken(&free, 106, &writes)).unwrap_err().contains("not used"));
        // Six pages in five places, with three extents of two that held them.
        let free = [(7, 1), (52, 1), (96, 2), (105, 1), (107, 2), (110, 2), (114, 1), (117, 1)];
        let scattered = [(7, 1), (118, 3), (121, 1), (52, 1), (105, 1), (114, 1), (96, 1), (97, 1)];
        assert!(in_runs(&valued(&free, 118, &scattered, &[(118, 4)])).unwrap_err().contains("lie in 5 runs"));
        let together = [(118, 3), (121, 1), (96, 1), (97, 1), (107, 1), (108, 1), (110, 1), (111, 1)];
        assert_eq!(in_runs(&valued(&free, 118, &together, &[(118, 4)])), Ok(()));
    }

    #[test]
    fn a_commit_no_extent_holds_keeps_each_value_the_smallest_extent_that_holds_it() {
        let free = [(10, 2), (20, 3), (30, 6)];
        // Eight single pages and a value of two, which is written as a page and a page. The value takes the
        // extent of two, and the single pages the six and then the three.
        let singles: Vec<(u64, u64)> = (30..36).chain(20..22).map(|page| (page, 1)).collect();
        let with = |value: &[(u64, u64)]| [value, &singles[..]].concat();
        assert_eq!(in_runs(&valued(&free, 100, &with(&[(10, 1), (11, 1)]), &[(10, 2)])), Ok(()));
        // A run the walk found that this commit did not write is none of its values.
        assert_eq!(in_runs(&valued(&free, 100, &with(&[(10, 1), (11, 1)]), &[(10, 2), (50, 9)])), Ok(()));
        // The value in the extent of six, which the single pages wanted.
        let broken: Vec<(u64, u64)> =
            [(30, 1), (31, 1)].into_iter().chain((32..36).chain(20..23).chain([10]).map(|page| (page, 1))).collect();
        assert!(in_runs(&valued(&free, 100, &broken, &[(30, 2)])).unwrap_err().contains("the rule leaves"));
        // The value at the end, with an extent that held it.
        let past: Vec<(u64, u64)> =
            [(100, 2)].into_iter().chain((30..36).chain(20..22).map(|page| (page, 1))).collect();
        assert!(in_runs(&valued(&free, 100, &past, &[(100, 2)])).unwrap_err().contains("went past the end"));
        // Two values as long as each other, one extent that holds one: either is in it and the other at the end.
        let pair = [(100, 1), (101, 1), (10, 1), (11, 1)];
        assert_eq!(in_runs(&valued(&[(10, 2)], 100, &pair, &[(100, 2), (10, 2)])), Ok(()));
        // A value of seven has no extent, and is at the end.
        let long: Vec<(u64, u64)> = [(100, 7)].into_iter().chain((30..36).map(|page| (page, 1))).collect();
        assert_eq!(in_runs(&valued(&[(10, 2), (30, 6)], 100, &long, &[(100, 7)])), Ok(()));
        // A value across two free extents that touch nothing is in neither whole.
        let across = [(11, 1), (12, 1), (30, 1), (31, 1), (32, 1), (33, 1), (34, 1), (35, 1), (20, 1), (21, 1)];
        assert!(in_runs(&valued(&[(10, 2), (12, 1), (20, 3), (30, 6)], 100, &across, &[(11, 2)])).is_err());
        // The longest is placed first: values of five and three with extents of five and six take the five and
        // the six, where the three first would have taken the five and sent the five to the six.
        let two = [(40, 5), (50, 3), (53, 1), (54, 1), (55, 1), (100, 1)];
        assert_eq!(in_runs(&valued(&[(40, 5), (50, 6)], 100, &two, &[(40, 5), (50, 3)])), Ok(()));
    }
}
