//! Free extents and the queue, held to a set of page numbers that knows nothing of extents.

use std::collections::{BTreeMap, BTreeSet};

use hardwood_kernel::space::{Extent, Space};

struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }
}

/// The runs a set of pages lies in, each as long as it can be.
fn runs(pages: &BTreeSet<u64>) -> Vec<Extent> {
    let mut runs: Vec<Extent> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some((first, held)) if *first + *held == page => *held += 1,
            _ => runs.push((page, 1)),
        }
    }
    runs
}

/// Pages given, taken, queued and released from a seed. After each step the free extents are the longest runs
/// the free pages lie in, so no two touch; a take is from the smallest extent that holds it, the lowest of
/// those, and is refused only when none does; and what waits is free exactly when nothing holds a commit before
/// the one that stopped using it.
#[test]
fn what_is_free_is_the_longest_runs_and_a_take_is_from_the_smallest_that_holds_it() {
    for seed in 1..=40u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let pages = [60, 400, 3000][(seed % 3) as usize];
        let mut space = Space::new();
        // Every page is in use, free, or waiting under a commit.
        let mut free: BTreeSet<u64> = BTreeSet::new();
        let mut waiting: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
        let mut used: BTreeSet<u64> = (0..pages).collect();
        let (mut commit, mut oldest) = (1u64, 0u64);
        let (mut taken, mut refused, mut joined, mut largest) = (0, 0, 0, 0);
        for step in 0..4000 {
            let said = format!("seed {seed}, step {step}");
            // A run of pages in use, from a page drawn: what a give or a queue is of.
            let run = |drawn: &mut Drawn, used: &BTreeSet<u64>| {
                let from = drawn.below(pages);
                let first = *used.range(from..).next()?;
                let most = 1 + drawn.below(6);
                let len = (first..first + most).take_while(|page| used.contains(page)).count() as u64;
                Some((first, len))
            };
            match drawn.below(10) {
                0..=2 => {
                    let Some((first, len)) = run(&mut drawn, &used) else { continue };
                    let before = space.free().count();
                    space.give((first, len));
                    for page in first..first + len {
                        assert!(used.remove(&page) && free.insert(page));
                    }
                    joined += usize::from(space.free().count() <= before);
                }
                3 | 4 => {
                    let Some((first, len)) = run(&mut drawn, &used) else { continue };
                    space.queue(commit, (first, len));
                    for page in first..first + len {
                        assert!(used.remove(&page) && waiting.entry(commit).or_default().insert(page));
                    }
                }
                5 => commit += 1 + drawn.below(2),
                6 => {
                    // A holder lets go, or none does: the oldest held never goes back.
                    oldest = (oldest + drawn.below(3)).min(commit);
                    space.release(oldest);
                    while let Some(entry) = waiting.first_entry().filter(|entry| *entry.key() <= oldest) {
                        free.extend(entry.remove());
                    }
                }
                7 if drawn.below(4) == 0 => {
                    let expected = runs(&free).into_iter().max_by_key(|&(first, len)| (len, std::cmp::Reverse(first)));
                    let took = space.take_largest();
                    assert_eq!(took, expected, "{said}: the largest");
                    if let Some((first, len)) = took {
                        (first..first + len).for_each(|page| assert!(free.remove(&page) && used.insert(page)));
                        largest += 1;
                    }
                }
                _ => {
                    let most = [3, 8, 40][drawn.below(3) as usize];
                    let want = 1 + drawn.below(most);
                    let expected = runs(&free)
                        .into_iter()
                        .filter(|&(_, len)| len >= want)
                        .min_by_key(|&(first, len)| (len, first));
                    let took = space.take(want);
                    assert_eq!(took, expected.map(|(first, _)| first), "{said}: {want} pages taken");
                    match took {
                        Some(first) => {
                            (first..first + want).for_each(|page| assert!(free.remove(&page) && used.insert(page)));
                            taken += 1;
                        }
                        None => refused += 1,
                    }
                }
            }
            assert_eq!(space.free().collect::<Vec<_>>(), runs(&free), "{said}: what is free");
            assert_eq!(space.free_pages(), free.len() as u64, "{said}");
            let mut queued: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
            for (commit, (first, len)) in space.queued() {
                assert!(len > 0, "{said}");
                (first..first + len).for_each(|page| assert!(queued.entry(commit).or_default().insert(page), "{said}"));
            }
            assert_eq!(queued, waiting, "{said}: what is waiting");
        }
        assert!(
            taken > 100 && refused > 20 && joined > 30 && largest > 5,
            "seed {seed}: {taken} {refused} {joined} {largest}"
        );
    }
}

#[test]
fn nothing_given_or_queued_is_nothing() {
    let mut space = Space::new();
    space.give((7, 0));
    space.queue(1, (7, 0));
    // Nothing waits, before anything is released as after.
    assert_eq!(space.queued().count(), 0);
    space.release(9);
    assert_eq!(space.free().count() + space.queued().count(), 0);
    assert_eq!((space.take(1), space.take_largest()), (None, None));
    // Nothing is taken of nothing but nothing.
    space.give((3, 2));
    assert_eq!(space.take(0), Some(3));
    assert_eq!(space.free().collect::<Vec<_>>(), vec![(3, 2)]);
}
