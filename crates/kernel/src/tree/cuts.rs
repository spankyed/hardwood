//! Where a run of rows or of entries is cut into pages: in one pass, held to the search it replaced in a build that
//! checks itself, and the last two pages evened. What a commit writes and what a join is weighed by.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Where a run of things is cut into pages: for each page, the first thing in it, the one after its last, and
/// the prefix they share.
pub(super) type Cuts = Vec<(usize, usize, usize)>;

/// Where `n` things are cut into pages, as many in each as fit under the prefix they then share, in one pass.
///
/// `key` is a thing's key, `size` how many bytes it takes under a prefix, and `header` what a page takes besides its
/// prefix and its things. The prefix of a run is that of its first key and its last, so it only shortens as the run
/// grows; when it shortens by `d`, a thing whose key lies wholly in the page grows by `d`, and one whose key now goes
/// on in pages of its own grows by what it then takes, once. So the sum is kept as the run grows, and each thing is
/// looked at again at most once. It is the search that sums every run anew ([`cuts_searched`]), held equal to it in
/// a build that checks itself.
fn cuts<'k>(
    n: usize,
    key: impl Fn(usize) -> &'k [u8],
    size: impl Fn(usize, usize) -> usize,
    header: usize,
    page: usize,
    limits: Limits,
) -> Cuts {
    let mut cuts = Vec::new();
    let mut from = 0;
    // Each page takes one thing at least, so there are no more pages than things.
    for _ in 0..n {
        if from == n {
            break;
        }
        let first = key(from);
        let mut prefix = first.len().min(limits.prefix);
        let mut sum = size(from, prefix);
        // The things whose keys lie wholly in the page, the longest on top: the first to go on elsewhere.
        let mut whole = BinaryHeap::new();
        if first.len() - prefix <= limits.key {
            whole.push((first.len(), from));
        }
        let mut to = from + 1;
        for next_at in from + 1..n {
            let next = key(next_at);
            let shared = common(first, next).min(limits.prefix);
            let mut grown = sum;
            if shared < prefix {
                // Each thing goes on in pages of its own at most once: it leaves the heap when it does.
                for _ in 0..whole.len() {
                    match whole.peek() {
                        Some(&(len, at)) if len - shared > limits.key => {
                            whole.pop();
                            grown += size(at, shared) - size(at, prefix);
                        }
                        _ => break,
                    }
                }
                grown += whole.len() * (prefix - shared);
            }
            grown += size(next_at, shared);
            if header + shared + grown > page {
                break;
            }
            if next.len() - shared <= limits.key {
                whole.push((next.len(), next_at));
            }
            (sum, prefix, to) = (grown, shared, next_at + 1);
        }
        cuts.push((from, to, prefix));
        from = to;
    }
    cuts
}

/// Where things are cut into pages by summing every run anew as it grows, which is what [`cuts`] is held to. `fit`
/// is the prefix a run shares if it fits in a page.
#[cfg(debug_assertions)]
fn cuts_searched(n: usize, first: impl Fn(usize) -> usize, fit: impl Fn(usize, usize) -> Option<usize>) -> Cuts {
    let mut cuts = Vec::new();
    let mut from = 0;
    for _ in 0..n {
        if from == n {
            break;
        }
        let (mut to, mut prefix) = (from + 1, first(from));
        for next in from + 1..n {
            let Some(shared) = fit(from, next + 1) else { break };
            (to, prefix) = (next + 1, shared);
        }
        cuts.push((from, to, prefix));
        from = to;
    }
    cuts
}

/// Where `count` rows, each of which `row` gives, are cut into leaves: as many as fit in each, under the prefix they
/// then share ([`cuts`]), and the last two as full as each other unless they end the tree. What `write_leaves` writes,
/// and what a join is weighed by, over the rows of two leaves where they lie: nothing of a row is copied.
pub(super) fn leaf_cuts<'r>(count: usize, row: impl Fn(usize) -> &'r Row, size: usize, last: bool) -> Cuts {
    let limits = Limits::of(size);
    let cell = |at: usize, prefix: usize| 7 + sizes(&row(at).0, Some(&row(at).1), prefix, limits);
    // The prefix rows share if they fit in a leaf together, which is that of the first and the last.
    let shared = |from: usize, to: usize| common(&row(from).0, &row(to - 1).0).min(limits.prefix);
    let fit = |from: usize, to: usize| {
        let prefix = shared(from, to);
        (18 + prefix + (from..to).map(|at| cell(at, prefix)).sum::<usize>() <= size).then_some(prefix)
    };
    let mut cuts = cuts(count, |at| &row(at).0, cell, 18, size, limits);
    #[cfg(debug_assertions)]
    assert_eq!(
        cuts,
        cuts_searched(count, |at| row(at).0.len().min(limits.prefix), fit),
        "a leaf's rows are cut where the search cuts them"
    );
    if !last {
        evened(&mut cuts, cell, shared, fit);
    }
    cuts
}

/// Where `count` entries, of the separators `key` gives and summaries `wide` bytes wide, are cut into branches, as
/// [`leaf_cuts`] cuts rows. What `write_branches` writes, and what a join is weighed by.
pub(super) fn branch_cuts<'k>(
    count: usize,
    key: impl Fn(usize) -> &'k [u8],
    wide: usize,
    size: usize,
    last: bool,
) -> Cuts {
    let limits = Limits::of(size);
    let entry = |at: usize, prefix: usize| 5 + Child::BYTES + wide + sizes(key(at), None, prefix, limits);
    // The first separator is a fence, which may be shorter than what the rest share and is never longer.
    let shared = |from: usize, to: usize| common(key(from), key(to - 1)).min(limits.prefix);
    let fit = |from: usize, to: usize| {
        let prefix = shared(from, to);
        (20 + prefix + (from..to).map(|at| entry(at, prefix)).sum::<usize>() <= size).then_some(prefix)
    };
    let mut cuts = cuts(count, &key, entry, 20, size, limits);
    #[cfg(debug_assertions)]
    assert_eq!(
        cuts,
        cuts_searched(count, |at| key(at).len().min(limits.prefix), fit),
        "a branch's entries are cut where the search cuts them"
    );
    if !last {
        evened(&mut cuts, entry, shared, fit);
    }
    cuts
}

/// Cut the things of the last two pages again so that the two are as full as each other, if they then fit.
/// `size` is how many bytes one thing takes under a prefix, `shared` is the prefix a run of them shares, and
/// `fit` is that prefix if the run fits in a page.
fn evened(
    cuts: &mut Cuts,
    size: impl Fn(usize, usize) -> usize,
    shared: impl Fn(usize, usize) -> usize,
    fit: impl Fn(usize, usize) -> Option<usize>,
) {
    let [.., (from, _, _), (_, to, _)] = cuts[..] else { return };
    let prefix = shared(from, to);
    let all: usize = (from..to).map(|at| size(at, prefix)).sum();
    let mut before = 0;
    let half = (from..to).find(|&at| {
        before += size(at, prefix);
        before * 2 >= all
    });
    let Some(cut) = half.map(|at| at + 1).filter(|&cut| cut < to) else { return };
    if let (Some(one), Some(other)) = (fit(from, cut), fit(cut, to)) {
        let pages = cuts.len();
        cuts[pages - 2] = (from, cut, one);
        cuts[pages - 1] = (cut, to, other);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key whose rest is just what a cell holds once the prefix first narrows stays wholly in the page then, and
    /// goes on elsewhere at a second narrowing in the same page, where the cut counts what it then takes: the part of
    /// it a cell holds and where the rest lies, 30 bytes more. Four rows of a 4096-byte page: `abcd` sets the prefix
    /// at four; the next, `abcd` and 511 bytes more, lies wholly in the cell; `abce` narrows it to three, where that
    /// key's rest is 512 bytes, all a cell may hold; `abf` narrows it to two, where it is 513 and goes on. The values
    /// fill the page, and the last one's length is taken a byte at a time across where the page ends, so that some
    /// run of them is cut where those 30 bytes decide it. The cut is held to the search in a build that checks
    /// itself, which a cut that let the key go at the first narrowing, and so did not count them, would not be
    /// (#322's mutant at `len - shared > limits.key`).
    #[test]
    fn a_key_whose_rest_is_just_what_a_cell_holds_at_one_narrowing_goes_on_at_the_next() {
        let size = 4096;
        let limits = Limits::of(size);
        assert_eq!(limits.key, 512);
        let long = [&b"abcd"[..], &[b'q'; 511]].concat();
        assert_eq!(long.len() - 3, limits.key, "its rest at the first narrowing is all a cell holds");
        let keys = [b"abcd".to_vec(), long, b"abce".to_vec(), b"abf".to_vec()];
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "in order");
        let mut pages = [0_usize; 3];
        for last in 0..=limits.value {
            let rows: Vec<Row> = keys
                .iter()
                .enumerate()
                .map(|(at, key)| (key.clone(), Value::Here(vec![1; if at == 3 { last } else { limits.value }])))
                .collect();
            let cuts = leaf_cuts(rows.len(), |at| &rows[at], size, true);
            pages[cuts.len()] += 1;
            if cuts.len() == 1 {
                assert_eq!(cuts, vec![(0, 4, 2)], "one leaf under a prefix of two, at {last}");
            }
        }
        // The page's end is crossed, with more than the 30 bytes on each side.
        assert!(pages[1] > 30 && pages[2] > 30, "{pages:?}");
    }
}
