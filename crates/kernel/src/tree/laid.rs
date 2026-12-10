//! A leaf a write changes, held as its page's bytes (W5; design.md, "A leaf a write changes is its page's bytes").
//!
//! The write holds the page the store read, by a count of references, and copies it when it first changes it, so a
//! savepoint shares it as it shares any node and a change made after the mark copies it again. A change is made where
//! the leaf lies ([`leaf::Changing`]) where the prefix stands and the cells fit; where the prefix changes, the leaf
//! is laid again by the writer. Each leaves the bytes the writer lays for the cells the leaf then has, so the commit
//! writes them as they are, under its stamp and sum. What is not held so yet goes back to rows: a key that goes on
//! elsewhere, a value with no place yet, and a leaf whose cells no longer fit a page.

#[allow(clippy::wildcard_imports)]
use super::*;

use hardwood_format::leaf::{Changing, Refused, Writer};

/// A leaf as the bytes the writer lays for its cells: none of its keys goes on elsewhere, and every value is in its
/// cell or lies in pages of its own.
#[derive(Clone, Debug)]
pub(super) struct Laid {
    page: Rc<[u8]>,
}

/// What a change made of a leaf held as bytes: made, or to be made of its rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Made {
    /// Made in its bytes, where it lies or laid again by the writer.
    InPlace,
    /// Not made: the leaf is as it was, and the change is the path of rows' to make.
    ByRows,
}

impl Laid {
    /// A leaf's page as it was read, held as it is if it is laid as the writer lays it and no key of it goes on
    /// elsewhere; or none.
    pub(super) fn of(page: Rc<[u8]>) -> Option<Laid> {
        let leaf = Leaf::open(&page).ok()?;
        let short = leaf.cells().all(|cell| cell.is_ok_and(|cell| cell.key.rest.is_none()));
        (leaf.laid() && short).then_some(Laid { page })
    }

    /// The leaf the writer lays for `rows` in a page of `size`, if it is one this holds: every key short enough to
    /// lie in its cell, every value in its cell or where it lies, and all of them in one page.
    pub(super) fn lay(rows: &[Row], size: usize) -> Option<Laid> {
        let limits = Limits::of(size);
        let prefix = match (rows.first(), rows.last()) {
            (Some((first, _)), Some((last, _))) => common(first, last).min(limits.prefix),
            _ => 0,
        };
        let mut page = vec![0; size];
        let mut writer =
            Writer::new(&mut page, Seq::new(0, 0), rows.first().map_or(&[][..], |(key, _)| &key[..prefix]))
                .expect("a prefix no longer than one may be, in a page");
        for (key, value) in rows {
            let cell = Cell { key: Self::key_part(&key[prefix..], limits)?, value: Self::value_part(value, limits)? };
            writer.push(&cell).ok()?;
        }
        writer.finish();
        Some(Laid { page: page.into() })
    }

    /// What of a key after the prefix a cell has, if all of it lies there.
    fn key_part(rest: &[u8], limits: Limits) -> Option<Part<'_>> {
        (rest.len() <= limits.key).then_some(Part::whole(rest))
    }

    /// What of a value a cell has, if it has a place: its bytes, or where it lies.
    fn value_part(value: &Value, limits: Limits) -> Option<Part<'_>> {
        match value {
            Value::Here(bytes) if bytes.len() <= limits.value => Some(Part::whole(bytes)),
            Value::There(spill) => Some(Part { here: &[], rest: Some(*spill) }),
            Value::Here(_) | Value::Grown(_) => None,
        }
    }

    pub(super) fn leaf(&self) -> Leaf<'_> {
        Leaf::open(&self.page).expect("it is held laid")
    }

    pub(super) fn page(&self) -> &[u8] {
        &self.page
    }

    pub(super) fn len(&self) -> usize {
        self.leaf().len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn cell(&self, nth: usize) -> Cell<'_> {
        self.leaf().cell(nth).expect("its cells are cells")
    }

    /// The key of the `nth` cell, whole.
    pub(super) fn key(&self, nth: usize) -> Bytes {
        [self.leaf().prefix(), self.cell(nth).key.here].concat()
    }

    /// The value of the `nth` cell, as a row has it.
    pub(super) fn value(&self, nth: usize) -> Value {
        let cell = self.cell(nth);
        match cell.value.rest {
            Some(spill) => Value::There(spill),
            None => Value::Here(cell.value.here.to_vec()),
        }
    }

    /// What of its values lies in pages of its own.
    pub(super) fn spills(&self) -> impl Iterator<Item = Spill> + '_ {
        (0..self.len()).filter_map(|nth| self.cell(nth).value.rest)
    }

    /// How many bytes of a page it takes, as [`weight`] has a leaf of rows take: all of it but the room between its
    /// slots and its cells, and nothing if it holds nothing.
    pub(super) fn weight(&self) -> usize {
        match self.len() {
            0 => 0,
            _ => self.page.len() - self.leaf().room().expect("it is laid"),
        }
    }

    /// Its rows, as the path of rows holds them.
    pub(super) fn rows(&self) -> Vec<Row> {
        (0..self.len()).map(|nth| (self.key(nth), self.value(nth))).collect()
    }

    /// How the `nth` cell's key compares with `key`.
    fn compare(&self, nth: usize, key: &[u8]) -> Ordering {
        self.leaf().prefix().iter().chain(self.cell(nth).key.here).cmp(key.iter())
    }

    /// Where `key` is, or where it would go: as `binary_search` gives it.
    pub(super) fn find(&self, key: &[u8]) -> Result<usize, usize> {
        let (mut low, mut high) = (0, self.len());
        // Each look halves what is left of a leaf of no more than 2^16 cells.
        for _ in 0..=u16::BITS {
            if low == high {
                break;
            }
            let middle = low + (high - low) / 2;
            match self.compare(middle, key) {
                Ordering::Less => low = middle + 1,
                Ordering::Greater => high = middle,
                Ordering::Equal => return Ok(middle),
            }
        }
        Err(low)
    }

    /// Put `value` under `key`, which is at `found` (as [`Laid::find`] gave it), or take the key out for none: in its
    /// bytes if it is one this holds then, where it lies if the prefix stands and the cells fit, and laid again by
    /// the writer if the prefix changes and they fit. Otherwise it is as it was, and the change is the rows'.
    pub(super) fn change(&mut self, key: &[u8], found: Result<usize, usize>, value: Option<&Value>) -> Made {
        let limits = Limits::of(self.page.len());
        let prefix = self.leaf().prefix().len();
        let value_part = match value {
            Some(value) => match Self::value_part(value, limits) {
                Some(part) => Some(part),
                None => return Made::ByRows,
            },
            None => None,
        };
        // A key that does not begin with the prefix changes it, and one whose rest a cell does not hold is not this.
        let here = key.get(prefix..).filter(|rest| key.starts_with(self.leaf().prefix()) && rest.len() <= limits.key);
        let tried = match (found, value_part, here) {
            (Err(_), None, _) => return Made::InPlace,
            (_, Some(value), Some(here)) => {
                let cell = Cell { key: Part::whole(here), value };
                let mut copy = Rc::clone(&self.page);
                let mut changing =
                    Changing::new(Rc::make_mut(&mut copy)).expect("a leaf held laid is laid as the writer lays it");
                let tried = match found {
                    Ok(nth) => changing.put_over(nth, &cell),
                    Err(nth) => changing.put(nth, &cell),
                };
                (tried.is_ok(), copy, tried)
            }
            (Ok(nth), None, _) => {
                let mut copy = Rc::clone(&self.page);
                let tried = Changing::new(Rc::make_mut(&mut copy)).expect("it is laid").delete(nth);
                (tried.is_ok(), copy, tried)
            }
            (_, Some(_), None) => (false, Rc::clone(&self.page), Err(Refused::PrefixChanges)),
        };
        match tried {
            (true, copy, _) => {
                self.page = copy;
                Made::InPlace
            }
            // Laid again by the writer, from the cells it would have.
            (false, _, Err(Refused::PrefixChanges)) => {
                let mut rows = self.rows();
                match (found, value) {
                    (Ok(nth), Some(value)) => rows[nth].1 = value.clone(),
                    (Ok(nth), None) => drop(rows.remove(nth)),
                    (Err(nth), Some(value)) => rows.insert(nth, (key.to_vec(), value.clone())),
                    (Err(_), None) => {}
                }
                match Self::lay(&rows, self.page.len()) {
                    Some(laid) => {
                        *self = laid;
                        Made::InPlace
                    }
                    None => Made::ByRows,
                }
            }
            (false, ..) => Made::ByRows,
        }
    }

    /// Its page as the commit writes it: its bytes, under the commit's stamp, summed by `sum`. And the checksum.
    pub(super) fn written(&self, stamp: Seq, sum: impl Fn(u32, &[u8]) -> u32) -> (Vec<u8>, u32) {
        let mut page = self.page.to_vec();
        let checksum = Changing::new(&mut page).expect("it is laid").finish_by(stamp, sum);
        (page, checksum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Its page as a commit writes it: a page changed where it lies has the sum it was read with until then.
    fn written(laid: &Laid) -> Vec<u8> {
        laid.written(Seq::new(1, 1), hardwood_format::hash::crc32c).0
    }

    fn rows(keys: &[&[u8]]) -> Vec<Row> {
        keys.iter().map(|key| (key.to_vec(), Value::Here(b"v".to_vec()))).collect()
    }

    /// A change made of a leaf held as bytes leaves the bytes the writer lays for the rows it then has, where it lies
    /// and where it is laid again; and what it cannot hold is left to the rows, the leaf as it was.
    #[test]
    fn a_change_is_the_bytes_the_writer_lays_for_the_rows_after_it() {
        let size = 512;
        let mut held = rows(&[b"key:b", b"key:d"]);
        let mut laid = Laid::lay(&held, size).expect("they fit");
        let value = Value::Here(b"w".to_vec());
        // Where it lies: between, over, and the prefix kept.
        for (key, value) in [(&b"key:c"[..], Some(&value)), (b"key:c", None), (b"key:b", Some(&value))] {
            let found = laid.find(key);
            assert_eq!(found, held.binary_search_by(|(have, _)| have.as_slice().cmp(key)));
            assert_eq!(laid.change(key, found, value), Made::InPlace);
            match (found, value) {
                (Ok(nth), Some(value)) => held[nth].1 = value.clone(),
                (Ok(nth), None) => drop(held.remove(nth)),
                (Err(nth), Some(value)) => held.insert(nth, (key.to_vec(), value.clone())),
                (Err(_), None) => {}
            }
            assert_eq!(written(&laid), written(&Laid::lay(&held, size).expect("they fit")), "{key:?}");
        }
        // The prefix changes: laid again.
        assert_eq!(laid.change(b"a", laid.find(b"a"), Some(&value)), Made::InPlace);
        held.insert(0, (b"a".to_vec(), value.clone()));
        assert_eq!(written(&laid), written(&Laid::lay(&held, size).expect("they fit")));
        assert_eq!(laid.leaf().prefix(), b"");
        // A value with no place yet, and one too long for a cell, are the rows'.
        let before = laid.page().to_vec();
        let long = Value::Here(vec![1; Limits::of(size).value + 1]);
        assert_eq!(laid.change(b"key:e", laid.find(b"key:e"), Some(&long)), Made::ByRows);
        assert_eq!(laid.page(), &before[..]);
        let key = vec![b'k'; Limits::of(size).key + 1];
        assert_eq!(laid.change(&key, laid.find(&key), Some(&value)), Made::ByRows);
        assert_eq!(laid.page(), &before[..]);
        // A savepoint shares the page: a change copies it.
        let mark = laid.clone();
        assert_eq!(laid.change(b"key:b", laid.find(b"key:b"), None), Made::InPlace);
        assert_ne!(mark.page(), laid.page());
        assert_eq!(mark.page(), &before[..]);
    }
}
