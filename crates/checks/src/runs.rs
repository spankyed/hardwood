//! Where a commit put its pages, held to `space.commit-in-runs`.
//!
//! A checkpoint syncs every page written since the one before, and what that costs turns on where those pages
//! lie far more than on how large they are (`records/page.size.md`). So a commit's pages are taken in runs, and
//! this holds a commit to that from outside: from the pages that were free when it began, and the writes the
//! simulated file saw it make.
//!
//! **The rule, as the kernel states it.** A commit's pages are counted, the pages of values that lie in pages of
//! their own among them. If one free extent holds them all, they are all in the smallest such extent, one after
//! another, but for the gap a page that gave way can leave. If none does, the commit is given the largest free
//! extents first and then the end of the file; a value that no one of those runs holds takes a run of its own.
//!
//! **What is held here**, each a thing that can be seen from outside:
//!
//! - a page is written only where one was free, or past the end the file had: never over a page in use;
//! - if a free extent could hold everything the commit wrote with room for the gap, everything is in one extent,
//!   within a span no longer than what was written and the gap, and no smaller extent could have held it;
//! - if none could hold what was written, the file grows only when the free extents were used up, unless a value
//!   of several pages had nowhere among them to go; and the tree's own pages lie in no more runs than the free
//!   extents force, which is how many of the largest of them it takes to hold those pages.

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
    // No extent held them. The tree's own pages are written one at a time. A write of several pages is a value's,
    // and so is the one page written straight after it where it ends: the value's last, which is not full.
    let mut of_values: BTreeSet<u64> = BTreeSet::new();
    let mut value_ends = None;
    for (first, pages) in &taken.writes {
        if *pages > 1 || (*pages == 1 && value_ends == Some(*first)) {
            of_values.extend(*first..first + pages);
            value_ends = Some(first + pages);
        } else {
            value_ends = None;
        }
    }
    let of_the_tree: BTreeSet<u64> = written.difference(&of_values).copied().collect();
    let left: Vec<(u64, u64)> = taken
        .free
        .iter()
        .copied()
        .filter(|(first, pages)| (*first..first + pages).any(|page| !written.contains(&page)))
        .collect();
    let a_value_past_the_end = of_values.iter().any(|page| *page >= taken.end);
    if of_the_tree.iter().any(|page| *page >= taken.end) && !left.is_empty() {
        return Err(format!(
            "a page of the tree went past the end of the file with {} free extents not used up",
            left.len()
        ));
    }
    if grew && !left.is_empty() && !a_value_past_the_end {
        return Err(format!(
            "the file grew with {} free extents not used up, and no value of several pages to force it",
            left.len()
        ));
    }
    // In no more runs than the free space forces: the tree's pages, in the largest free extents first, would lie
    // in so many runs, and they lie in no more than that and the gap.
    let mut sizes: Vec<u64> = taken.free.iter().map(|(_, pages)| *pages).collect();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    let (mut to_place, mut forced) = (of_the_tree.len() as u64, 0);
    for size in sizes {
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
            "the tree's {} pages lie in {lie_in} runs, and the free extents force no more than {forced}",
            of_the_tree.len()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Taken, in_runs};

    fn taken(free: &[(u64, u64)], end: u64, writes: &[(u64, u64)]) -> Taken {
        Taken { free: free.to_vec(), end, writes: writes.to_vec() }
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
    fn a_commit_no_extent_holds_uses_the_largest_first_and_then_the_end() {
        let free = [(1, 1), (74, 7)];
        // Ninety-six pages: the seven, the one, and the rest at the end.
        let mut writes: Vec<(u64, u64)> = (74..81).chain([1]).chain(106..194).map(|page| (page, 1)).collect();
        assert_eq!(in_runs(&taken(&free, 106, &writes)), Ok(()));
        // The end used with the extent of one left free.
        writes.retain(|(first, _)| *first != 1);
        assert!(in_runs(&taken(&free, 106, &writes)).unwrap_err().contains("not used up"));
        // Unless what went to the end was a value of several pages, which the one page could not hold.
        let value = [(74, 1), (75, 1), (76, 1), (77, 1), (78, 1), (79, 1), (80, 1), (106, 5)];
        assert_eq!(in_runs(&taken(&free, 106, &value)), Ok(()));
        // A page of the tree at the end with an extent left free.
        let free = [(10, 2), (20, 6)];
        let past: Vec<(u64, u64)> = (10..12).chain(100..110).map(|page| (page, 1)).collect();
        assert!(in_runs(&taken(&free, 100, &past)).is_err());
        // Six pages of the tree, and a value of four at the end. Three extents of two would hold the six: put in
        // five places they are in more runs than the free extents force, and in those three they are not.
        let free = [(7, 1), (52, 1), (96, 2), (105, 1), (107, 2), (110, 2), (114, 1), (117, 1)];
        let scattered = [(7, 1), (118, 3), (121, 1), (52, 1), (105, 1), (114, 1), (96, 1), (97, 1)];
        assert!(in_runs(&taken(&free, 118, &scattered)).unwrap_err().contains("lie in 5 runs"));
        let together = [(118, 3), (121, 1), (96, 1), (97, 1), (107, 1), (108, 1), (110, 1), (111, 1)];
        assert_eq!(in_runs(&taken(&free, 118, &together)), Ok(()));
    }
}
