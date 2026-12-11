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
