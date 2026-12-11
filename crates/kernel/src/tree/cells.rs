//! Keys searched where a page has them: a leaf's cells, or a branch's entries, each key the page's prefix, what the cell
//! holds of it and, for a long one, its rest. A read searches a page of the store this way, and a write a leaf it holds
//! as its page's bytes, so a key is found by the one function in both (W5; R8 moves the read's walks onto it).

use core::cmp::Ordering;

use hardwood_format::Malformed;
use hardwood_format::leaf::{Leaf, Part, Spill};

/// Of `len` keys in order, where the one `order` is told of is ordered against `key`, where `key` is, or where it would
/// go: as `binary_search` gives it. Each look halves what is left, so it ends.
pub(super) fn search<E>(
    len: usize,
    mut order: impl FnMut(usize) -> Result<Ordering, E>,
) -> Result<Result<usize, usize>, E> {
    let (mut low, mut high) = (0, len);
    while low < high {
        let middle = low + (high - low) / 2;
        match order(middle)? {
            Ordering::Less => low = middle + 1,
            Ordering::Greater => high = middle,
            Ordering::Equal => return Ok(Ok(middle)),
        }
    }
    Ok(Err(low))
}

/// [`search`] for a key that none of the first `from` keys is at or past: where it is, or where it would go. It
/// looks at the key at `from`, then two on, then four on from there, and halves what is left once it is past the
/// key: one that is a few keys on is found in a few looks, the key at `from` in one, and none in more than twice
/// what [`search`] takes.
pub(super) fn search_from<E>(
    len: usize,
    from: usize,
    mut order: impl FnMut(usize) -> Result<Ordering, E>,
) -> Result<Result<usize, usize>, E> {
    let (mut low, mut high, mut step) = (from, len, 1);
    while low + step <= len {
        let at = low + step - 1;
        match order(at)? {
            Ordering::Less => {
                low = at + 1;
                step *= 2;
            }
            Ordering::Greater => {
                high = at;
                break;
            }
            Ordering::Equal => return Ok(Ok(at)),
        }
    }
    while low < high {
        let middle = low + (high - low) / 2;
        match order(middle)? {
            Ordering::Less => low = middle + 1,
            Ordering::Greater => high = middle,
            Ordering::Equal => return Ok(Ok(middle)),
        }
    }
    Ok(Err(low))
}

/// Of `len` keys in order, how many come before a key, or before it or at it with `or_at`: each is ordered against
/// that key by `order`. It is where the key would go among them, searched for as [`search`] does.
pub(super) fn below<E>(
    len: usize,
    or_at: bool,
    mut order: impl FnMut(usize) -> Result<Ordering, E>,
) -> Result<usize, E> {
    let found = search(len, |nth| {
        Ok(match order(nth)? {
            Ordering::Equal if or_at => Ordering::Less,
            Ordering::Equal => Ordering::Greater,
            order => order,
        })
    })?;
    Ok(found.unwrap_or_else(|at| at))
}

/// How many of `keys` come first and are `before` something, where those that are lie together at the front, as keys
/// in order before a separator do. It looks one key on, then two more, then four, and halves what is left: a few
/// keys before it of many cost a few looks, and many cost no more than twice a search of them all.
pub(super) fn run_before<K, E>(keys: &[K], mut before: impl FnMut(&K) -> Result<bool, E>) -> Result<usize, E> {
    let (mut low, mut step) = (0, 1);
    while low + step <= keys.len() && before(&keys[low + step - 1])? {
        low += step;
        step *= 2;
    }
    let mut high = (low + step - 1).min(keys.len());
    while low < high {
        let middle = low + (high - low) / 2;
        if before(&keys[middle])? {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    Ok(low)
}

/// How a key as a page has it, after the page's `prefix`, is ordered against `key`. Its rest, if it goes on elsewhere,
/// is asked of `rest` only if all before it is the key's.
pub(super) fn order<E, R: AsRef<[u8]>>(
    prefix: &[u8],
    part: &Part<'_>,
    key: &[u8],
    rest: impl FnOnce(&Spill) -> Result<R, E>,
) -> Result<Ordering, E> {
    let mut left = key;
    for held in [prefix, part.here] {
        let common = held.len().min(left.len());
        match held[..common].cmp(&left[..common]) {
            Ordering::Equal if left.len() < held.len() => return Ok(Ordering::Greater),
            Ordering::Equal => left = &left[held.len()..],
            order => return Ok(order),
        }
    }
    match &part.rest {
        None if left.is_empty() => Ok(Ordering::Equal),
        None => Ok(Ordering::Less),
        Some(spill) => Ok(rest(spill)?.as_ref().cmp(left)),
    }
}

/// Where `key` is among a leaf's cells, or where it would go, a long key's rest asked of `rest`.
pub(super) fn find<E: From<Malformed>, R: AsRef<[u8]>>(
    leaf: &Leaf<'_>,
    key: &[u8],
    mut rest: impl FnMut(&Spill) -> Result<R, E>,
) -> Result<Result<usize, usize>, E> {
    search(leaf.len(), |nth| order(leaf.prefix(), &leaf.cell(nth)?.key, key, &mut rest))
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{run_before, search_from};

    /// Of every number of keys up to three hundred, with every number of them before: the run is as many as are
    /// before, and it is found in no more looks than twice the bits of that many and one, so that one key before
    /// of three hundred costs three looks and not nine, and all three hundred cost seventeen and not three hundred.
    #[test]
    fn a_run_of_keys_is_found_in_looks_that_grow_with_its_bits() {
        for len in 0..=300_usize {
            let keys: Vec<usize> = (0..len).collect();
            for run in 0..=len {
                let mut looks = 0;
                let found = run_before(&keys, |key| {
                    looks += 1;
                    Ok::<bool, ()>(*key < run)
                });
                let most = 2 * (usize::BITS - (run + 1).leading_zeros()) + 1;
                assert_eq!(found, Ok(run), "{run} of {len}");
                assert!(looks <= most, "{run} of {len}: {looks} looks, more than {most}");
            }
        }
        // A look that is refused is the answer, from the first key looked at and from one of the halving.
        assert_eq!(run_before(&[1, 2, 3], |_| Err::<bool, _>("refused")), Err("refused"));
        let refused = run_before(&[1, 2, 3, 4, 5, 6, 7], |key| if *key == 5 { Err("refused") } else { Ok(*key < 6) });
        assert_eq!(refused, Err("refused"));
    }

    /// Of every number of keys up to a hundred and fifty, the even numbers, searched from every place for every
    /// number that none of the keys before that place is at or past, those that are keys and those between: the
    /// answer is a search's of them all, and it is found in no more looks than twice the bits of how far on it
    /// is and one, so that the key at the place searched from, and one that would go there, cost one look.
    #[test]
    fn a_search_from_a_place_answers_as_a_search_and_looks_as_far_on_as_the_key_is() {
        for len in 0..=150_usize {
            let keys: Vec<usize> = (0..len).map(|nth| 2 * nth).collect();
            for from in 0..=len {
                // The least key none before `from` is at or past: one past the key before it.
                for key in (2 * from).saturating_sub(1)..=2 * len + 1 {
                    let mut looks = 0;
                    let found = search_from(len, from, |at| {
                        looks += 1;
                        Ok::<_, ()>(keys[at].cmp(&key))
                    });
                    let whole = keys.binary_search(&key);
                    assert_eq!(found, Ok(whole), "{key} of {len} from {from}");
                    let on = whole.unwrap_or_else(|at| at) - from;
                    let most = 2 * (usize::BITS - (on + 1).leading_zeros()) + 1;
                    assert!(looks <= most, "{key} of {len} from {from}: {looks} looks, {on} on, more than {most}");
                    assert!(on > 0 || looks <= 1, "{key} of {len} from {from}: {looks} looks for the place itself");
                }
            }
        }
        // A key the looks on land at is found by them, the last key of all too: at the place, two on, six on,
        // fourteen on, in one look, two, three, four.
        for from in 0..5_usize {
            for landed in 0..6_u32 {
                let len = from + (2 << landed) - 1;
                let mut looks = 0;
                let found = search_from(len, from, |at| {
                    looks += 1;
                    Ok::<_, ()>(at.cmp(&(len - 1)))
                });
                assert_eq!((found, looks), (Ok(Ok(len - 1)), landed + 1), "the last of {len} from {from}");
            }
        }
        // A look that is refused is the answer: one of the looks further on, and one of the halving.
        let refused = search_from(9, 2, |at| if at == 4 { Err("refused") } else { Ok(at.cmp(&7)) });
        assert_eq!(refused, Err("refused"));
        let refused = search_from(9, 0, |at| if at == 1 { Err("refused") } else { Ok(at.cmp(&1)) });
        assert_eq!(refused, Err("refused"));
    }
}
