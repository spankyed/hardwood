//! A leaf a write changes, held as its page's bytes (W5; design.md, "A leaf a write changes is its page's bytes").
//!
//! The write holds the page the store read, by a count of references, and copies it when it first changes it, so a
//! savepoint shares it as it shares any node and a change made after the mark copies it again. A change is made where
//! the leaf lies ([`leaf::Changing`]) where the prefix stands and the cells fit; where the prefix changes, the leaf
//! is laid again by the writer. Each leaves the bytes the writer lays for the cells the leaf then has, so the commit
//! writes them as they are, under its stamp and sum.
//!
//! A leaf whose cells no longer fit a page is held as a run of buffers, each no longer than a page and laid as the
//! writer lays one, under a prefix of its own: a buffer that no longer fits is cut in memory as the commit cuts a
//! leaf, its last two evened, and a change moves at most a buffer. The run is cut once, when the commit writes it,
//! over all its rows. What is not held so yet goes back to rows: a key that goes on elsewhere.
//!
//! A value with no place yet, one put longer than a cell holds or one appended to, is held beside the buffer, under
//! its count of references, and its cell is laid with a stand-in spill: a spill is of one size, so every other byte
//! of the leaf is already what it will be, and the commit writes over the stand-in where it places the value. A cell
//! is a stand-in where its value lies elsewhere and its key is one the buffer holds a value for; a page read holds
//! none, so no bytes of the file are taken for one.

#[allow(clippy::wildcard_imports)]
use super::*;

use hardwood_format::leaf::{Changing, Refused, Writer};

/// One page of a leaf held as bytes: the bytes the writer lays for its cells, none of whose keys goes on elsewhere and
/// every value of which is in its cell, lies in pages of its own, or is held beside it until the commit places it.
#[derive(Clone, Debug)]
pub(super) struct Buffer {
    page: Rc<[u8]>,
    /// The values with no place yet, by their keys: each named by the one cell of that key, whose spill stands in.
    held: Rc<BTreeMap<Bytes, Value>>,
}

/// The spill a cell is laid with for a value that has no place yet: of the value's length, as its spill will be, in
/// no page, and with a head if it is one appended to, which is placed with one.
fn stand_in(value: &Value) -> Spill {
    let page = PageNumber::new(1).expect("one is a page number");
    Spill { len: value.len(), page, hash: [0; 16], head: matches!(value, Value::Grown(_)) }
}

/// Whether a value has no place yet: put longer than a cell holds, or appended to.
fn waits(value: &Value, limits: Limits) -> bool {
    match value {
        Value::Here(bytes) => bytes.len() > limits.value,
        Value::There(_) => false,
        Value::Grown(_) => true,
    }
}

/// A leaf a write changes, held as a run of buffers in the order of their keys: one, unless its cells no longer fit
/// a page. None is empty but the only one.
#[derive(Clone, Debug)]
pub(super) struct Laid {
    run: Vec<Buffer>,
}

/// Where a key is in a leaf held as bytes, or would go: its buffer, and where in it as `binary_search` gives it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Place {
    buffer: usize,
    at: Result<usize, usize>,
}

impl Place {
    /// Whether the key is there.
    pub(super) fn found(&self) -> bool {
        self.at.is_ok()
    }
}

/// What a change made of a leaf held as bytes: made, or to be made of its rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Made {
    /// Made in its bytes, where it lies or laid again by the writer, moving so many of them.
    InPlace { moved: usize },
    /// Not made: the leaf is as it was, and the change is the path of rows' to make.
    ByRows,
}

/// What a change tried where a buffer lies came to.
enum Tried {
    /// Made, moving so many bytes.
    Made(usize),
    /// The cells it would have do not fit it, or take another prefix: it is to be laid again.
    LayAgain,
    /// It is not one a buffer holds.
    ByRows,
}

/// A change made of rows held in order: `value` under `key`, at `at` as `binary_search` gives it, or the key out.
fn changed(rows: &mut Vec<Row>, key: &[u8], at: Result<usize, usize>, value: Option<&Value>) {
    match (at, value) {
        (Ok(nth), Some(value)) => rows[nth].1 = value.clone(),
        (Ok(nth), None) => drop(rows.remove(nth)),
        (Err(nth), Some(value)) => rows.insert(nth, (key.to_vec(), value.clone())),
        (Err(_), None) => {}
    }
}

impl Buffer {
    /// A leaf's page as it was read, held as it is if it is laid as the writer lays it and no key of it goes on
    /// elsewhere; or none.
    pub(super) fn of(page: Rc<[u8]>) -> Option<Buffer> {
        let leaf = Leaf::open(&page).ok()?;
        let short = leaf.cells().all(|cell| cell.is_ok_and(|cell| cell.key.rest.is_none()));
        (leaf.laid() && short).then_some(Buffer { page, held: Rc::default() })
    }

    /// The page the writer lays for `rows` in a page of `size`, if it is one a buffer holds: every key short enough
    /// to lie in its cell, every value in its cell or where it lies, and all of them in one page.
    pub(super) fn lay(rows: &[Row], size: usize) -> Option<Buffer> {
        let limits = Limits::of(size);
        let prefix = match (rows.first(), rows.last()) {
            (Some((first, _)), Some((last, _))) => common(first, last).min(limits.prefix),
            _ => 0,
        };
        let mut page = vec![0; size];
        let mut writer =
            Writer::new(&mut page, Seq::new(0, 0), rows.first().map_or(&[][..], |(key, _)| &key[..prefix]))
                .expect("a prefix no longer than one may be, in a page");
        let mut held = BTreeMap::new();
        for (key, value) in rows {
            let cell = Cell { key: Self::key_part(&key[prefix..], limits)?, value: Self::value_part(value, limits) };
            writer.push(&cell).ok()?;
            if waits(value, limits) {
                held.insert(key.clone(), value.clone());
            }
        }
        writer.finish();
        Some(Buffer { page: page.into(), held: Rc::new(held) })
    }

    /// What of a key after the prefix a cell has, if all of it lies there.
    fn key_part(rest: &[u8], limits: Limits) -> Option<Part<'_>> {
        (rest.len() <= limits.key).then_some(Part::whole(rest))
    }

    /// What of a value a cell has: its bytes, where it lies, or a stand-in for where it will.
    fn value_part(value: &Value, limits: Limits) -> Part<'_> {
        match value {
            Value::Here(bytes) if bytes.len() <= limits.value => Part::whole(bytes),
            Value::There(spill) => Part { here: &[], rest: Some(*spill) },
            Value::Here(_) | Value::Grown(_) => Part { here: &[], rest: Some(stand_in(value)) },
        }
    }

    /// The value held for the `nth` cell, if its spill stands in for one.
    fn held(&self, nth: usize) -> Option<&Value> {
        if self.held.is_empty() || self.cell(nth).value.rest.is_none() {
            return None;
        }
        self.held.get(&self.key(nth))
    }

    /// What it holds in memory: its page, and its values with no place yet.
    fn bytes(&self) -> usize {
        self.page.len() + self.held.iter().map(|(key, value)| key.len() + value.in_memory()).sum::<usize>()
    }

    /// Whether every value it holds is named by exactly one cell of it, a cell of its key whose value lies elsewhere.
    pub(super) fn names_what_it_holds(&self) -> bool {
        let standing = (0..self.len()).filter(|nth| self.held(*nth).is_some()).count();
        standing == self.held.len()
    }

    /// The cells whose spills stand in for values held beside it, and the values.
    pub(super) fn waiting(&self) -> impl Iterator<Item = (usize, &Value)> + '_ {
        (0..self.len()).filter_map(|nth| self.held(nth).map(|value| (nth, value)))
    }

    /// Its page as the commit writes it with its values placed at `placed`, by cell, each spill written over its
    /// stand-in, under the commit's stamp and summed by `sum`: the page, its checksum, and the rows it then holds.
    pub(super) fn with_placed(
        &self,
        placed: &[(usize, Spill)],
        stamp: Seq,
        sum: impl Fn(u32, &[u8]) -> u32,
    ) -> (Vec<u8>, u32, Vec<Row>) {
        let mut page = self.page.to_vec();
        let mut rows: Vec<Row> = (0..self.len()).map(|nth| (self.key(nth), self.value(nth))).collect();
        let mut changing = Changing::new(&mut page).expect("it is laid");
        for &(nth, spill) in placed {
            changing.place_value(nth, spill).expect("a stand-in is a cell's value elsewhere");
            rows[nth].1 = Value::There(spill);
        }
        let checksum = changing.finish_by(stamp, sum);
        (page, checksum, rows)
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

    fn cell(&self, nth: usize) -> Cell<'_> {
        self.leaf().cell(nth).expect("its cells are cells")
    }

    /// The key of the `nth` cell, whole.
    fn key(&self, nth: usize) -> Bytes {
        [self.leaf().prefix(), self.cell(nth).key.here].concat()
    }

    /// The value of the `nth` cell, as a row has it: one held beside it if its spill stands in for one.
    fn value(&self, nth: usize) -> Value {
        if let Some(value) = self.held(nth) {
            return value.clone();
        }
        let cell = self.cell(nth);
        match cell.value.rest {
            Some(spill) => Value::There(spill),
            None => Value::Here(cell.value.here.to_vec()),
        }
    }

    /// What of its values lies in pages of its own: no stand-in.
    pub(super) fn spills(&self) -> impl Iterator<Item = Spill> + '_ {
        (0..self.len()).filter(|nth| self.held(*nth).is_none()).filter_map(|nth| self.cell(nth).value.rest)
    }

    /// How many bytes of a page it takes, as [`weight`] has a leaf of rows take: all of it but the room between its
    /// slots and its cells, and nothing if it holds nothing.
    fn weight(&self) -> usize {
        match self.len() {
            0 => 0,
            _ => self.page.len() - self.leaf().room().expect("it is laid"),
        }
    }

    /// Its rows, each value as the write holds it.
    pub(super) fn rows(&self) -> Vec<Row> {
        (0..self.len()).map(|nth| (self.key(nth), self.value(nth))).collect()
    }

    /// How the `nth` cell's key compares with `key`.
    fn compare(&self, nth: usize, key: &[u8]) -> Ordering {
        self.leaf().prefix().iter().chain(self.cell(nth).key.here).cmp(key.iter())
    }

    /// Where `key` is, or where it would go: as `binary_search` gives it.
    fn find(&self, key: &[u8]) -> Result<usize, usize> {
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

    /// The change made where the buffer lies, if the prefix stands and the cells fit: a copy of the page if a mark
    /// or the store still holds it. Otherwise it is as it was.
    fn try_change(&mut self, key: &[u8], at: Result<usize, usize>, value: Option<&Value>) -> Tried {
        let limits = Limits::of(self.page.len());
        let prefix = self.leaf().prefix().len();
        let value_part = value.map(|value| Self::value_part(value, limits));
        let begins = key.starts_with(self.leaf().prefix());
        let tried = match (at, value_part) {
            (Err(_), None) => return Tried::Made(0),
            // A key that does not begin with the prefix changes it.
            (_, Some(_)) if !begins => return Tried::LayAgain,
            // One whose rest a cell does not hold goes on elsewhere, which a buffer does not hold.
            (_, Some(_)) if key.len() - prefix > limits.key => return Tried::ByRows,
            (_, Some(value)) => {
                let cell = Cell { key: Part::whole(&key[prefix..]), value };
                let mut copy = Rc::clone(&self.page);
                let mut changing =
                    Changing::new(Rc::make_mut(&mut copy)).expect("a leaf held laid is laid as the writer lays it");
                let tried = match at {
                    Ok(nth) => changing.put_over(nth, &cell),
                    Err(nth) => changing.put(nth, &cell),
                };
                let moved = changing.moved();
                tried.map(|()| (copy, moved))
            }
            (Ok(nth), None) => {
                let mut copy = Rc::clone(&self.page);
                let mut changing = Changing::new(Rc::make_mut(&mut copy)).expect("it is laid");
                let tried = changing.delete(nth);
                let moved = changing.moved();
                tried.map(|()| (copy, moved))
            }
        };
        match tried {
            Ok((copy, moved)) => {
                self.page = copy;
                // What is held is held under the buffer's count of references, and copied where a mark shares it.
                match value {
                    Some(value) if waits(value, limits) => {
                        drop(Rc::make_mut(&mut self.held).insert(key.to_vec(), value.clone()))
                    }
                    _ if self.held.contains_key(key) => drop(Rc::make_mut(&mut self.held).remove(key)),
                    _ => {}
                }
                Tried::Made(moved)
            }
            Err(Refused::PrefixChanges | Refused::Full) => Tried::LayAgain,
            Err(Refused::NotACell | Refused::PrefixTooLong) => Tried::ByRows,
        }
    }

    /// Its page as the commit writes it: its bytes, under the commit's stamp, summed by `sum`. And the checksum.
    pub(super) fn written(&self, stamp: Seq, sum: impl Fn(u32, &[u8]) -> u32) -> (Vec<u8>, u32) {
        let mut page = self.page.to_vec();
        let checksum = Changing::new(&mut page).expect("it is laid").finish_by(stamp, sum);
        (page, checksum)
    }
}

impl Laid {
    /// A leaf of one buffer.
    pub(super) fn one(buffer: Buffer) -> Laid {
        Laid { run: vec![buffer] }
    }

    /// The leaf the writer lays for `rows`, as one buffer, if a buffer holds them.
    #[cfg(test)]
    fn lay(rows: &[Row], size: usize) -> Option<Laid> {
        Buffer::lay(rows, size).map(Laid::one)
    }

    /// Its buffer, if it is one.
    pub(super) fn single(&self) -> Option<&Buffer> {
        match &self.run[..] {
            [buffer] => Some(buffer),
            _ => None,
        }
    }

    fn size(&self) -> usize {
        self.run[0].page.len()
    }

    /// How many bytes it holds in memory: a page for each buffer, and its values with no place yet.
    pub(super) fn bytes(&self) -> usize {
        self.run.iter().map(Buffer::bytes).sum()
    }

    pub(super) fn len(&self) -> usize {
        self.run.iter().map(Buffer::len).sum()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Its rows, as the path of rows holds them.
    pub(super) fn rows(&self) -> Vec<Row> {
        self.run.iter().flat_map(Buffer::rows).collect()
    }

    /// The row with `n` rows before it.
    pub(super) fn nth(&self, mut n: usize) -> Option<(Bytes, Value)> {
        for buffer in &self.run {
            let len = buffer.len();
            if n < len {
                return Some((buffer.key(n), buffer.value(n)));
            }
            n -= len;
        }
        None
    }

    /// How many bytes of a page it would take as one, as [`weight`] has a leaf of rows take.
    pub(super) fn weight(&self) -> usize {
        match self.single() {
            Some(buffer) => buffer.weight(),
            None => weight(&Node::Leaf(Rc::new(self.rows()), Read::default()), self.size(), 0),
        }
    }

    /// Where `key` is, or would go: in the last buffer whose first key is not past it, or the first.
    pub(super) fn find(&self, key: &[u8]) -> Place {
        let buffer = self.run[1..].partition_point(|buffer| buffer.compare(0, key) != Ordering::Greater);
        Place { buffer, at: self.run[buffer].find(key) }
    }

    /// The value at a place the key is.
    pub(super) fn get(&self, place: Place) -> Option<Value> {
        place.at.ok().map(|at| self.run[place.buffer].value(at))
    }

    /// Where a place is among all its rows, as `binary_search` gives it.
    pub(super) fn index(&self, place: Place) -> Result<usize, usize> {
        let before: usize = self.run[..place.buffer].iter().map(Buffer::len).sum();
        place.at.map(|at| before + at).map_err(|at| before + at)
    }

    /// Put `value` under `key`, which is at `place` (as [`Laid::find`] gave it), or take the key out for none: where
    /// its buffer lies if the prefix stands and the cells fit, and otherwise its buffer laid again by the writer, cut
    /// as the commit cuts a leaf if it no longer fits a page: filled first if it is the run's last, and evened if not. An emptied buffer goes from the
    /// run unless it is the only one. If the change is not one a buffer holds, the leaf is as it was and the change is
    /// the rows'.
    pub(super) fn change(&mut self, key: &[u8], place: Place, value: Option<&Value>) -> Made {
        let size = self.size();
        let buffer = &mut self.run[place.buffer];
        let moved = match buffer.try_change(key, place.at, value) {
            Tried::Made(moved) => moved,
            Tried::ByRows => return Made::ByRows,
            Tried::LayAgain => {
                // Every cell of the buffer is laid again.
                let moved = buffer.weight();
                let mut rows = buffer.rows();
                changed(&mut rows, key, place.at, value);
                // Cut as the commit cuts a leaf: the last of the run filled before the next is begun, so rows put in
                // order fill their buffers, and any other with its two evened, so rows put anywhere leave none nearly
                // empty beside a full one.
                let last = place.buffer + 1 == self.run.len();
                let mut laid = Vec::new();
                for (from, to, _) in leaf_cuts(rows.len(), |at| &rows[at], size, last) {
                    match Buffer::lay(&rows[from..to], size) {
                        Some(buffer) => laid.push(buffer),
                        None => return Made::ByRows,
                    }
                }
                drop(self.run.splice(place.buffer..=place.buffer, laid));
                moved
            }
        };
        if self.run.get(place.buffer).is_some_and(|buffer| buffer.len() == 0) && self.run.len() > 1 {
            drop(self.run.remove(place.buffer));
        }
        if self.run.is_empty() {
            self.run.push(Buffer::lay(&[], size).expect("nothing fits a page"));
        }
        Made::InPlace { moved }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    /// A page as a commit writes it: one changed where it lies has the sum it was read with until then.
    fn written(buffer: &Buffer) -> Vec<u8> {
        buffer.written(Seq::new(1, 1), hardwood_format::hash::crc32c).0
    }

    /// A small generator, so that a seed draws the same run everywhere.
    struct Drawn(u64);

    impl Drawn {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// Held to the rows changed the same way: its rows are theirs; each buffer is the bytes the writer lays for its
    /// own rows, under the prefix they give it; and none is empty but the only one.
    fn holds(laid: &Laid, rows: &[Row], size: usize, what: &str) {
        let keys = |rows: &[Row]| rows.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&laid.rows()), keys(rows), "{what}");
        assert_eq!(format!("{:?}", laid.rows()), format!("{rows:?}"), "{what}");
        for buffer in &laid.run {
            let again = Buffer::lay(&buffer.rows(), size).expect("a buffer's rows are a buffer's");
            assert_eq!(written(buffer), written(&again), "{what}");
            assert!(buffer.len() > 0 || laid.run.len() == 1, "{what}: an empty buffer in a run");
            assert!(buffer.names_what_it_holds(), "{what}: a value held and not named by one cell");
        }
        assert_eq!(laid.len(), rows.len(), "{what}");
    }

    /// Drawn puts, puts over and deletes made of a leaf held as bytes, from nothing and past a page, each held to the
    /// same made of rows: a change in place, a buffer laid again where its prefix changes, one cut in two where it no
    /// longer fits, one emptied and gone; and what a buffer does not hold, a long key or a value with no place yet,
    /// left to the rows with the leaf as it was. A mark taken before a change keeps what it had.
    #[test]
    fn a_change_is_the_rows_changed_and_each_buffer_the_writer_s_bytes() {
        let mut seen = [0_usize; 6];
        for seed in 1..=200_u64 {
            let mut drawn = Drawn(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let size = [512, 1024][drawn.below(2)];
            let limits = Limits::of(size);
            let mut laid = Laid::lay(&[], size).expect("nothing fits");
            let mut rows: Vec<Row> = Vec::new();
            for step in 0..300 {
                let stems: [&[u8]; 3] = [b"", b"user:", b"user:ab"];
                let mut key = stems[drawn.below(3)].to_vec();
                let len = if drawn.below(40) == 0 { limits.key + 8 } else { drawn.below(6) };
                key.extend((0..len).map(|_| b'a' + drawn.below(4) as u8));
                let value = match drawn.below(30) {
                    0 => Value::Here(vec![7; limits.value + 1]),
                    2 => Value::Grown(Rc::new(Grown::of(&vec![9; limits.value + 1 + drawn.below(3000)]))),
                    1 => Value::There(Spill {
                        len: 9000,
                        page: PageNumber::new(5).expect("a page"),
                        hash: [1; 16],
                        head: false,
                    }),
                    _ => Value::Here(vec![drawn.below(256) as u8; drawn.below(40)]),
                };
                // Puts first, so the leaf grows past a page; then deletes, so its buffers empty and go.
                let keep = if step < 150 { drawn.below(4) != 0 } else { drawn.below(4) == 0 };
                let value = keep.then_some(value);
                // A delete is mostly of a key the leaf has.
                if !keep && !rows.is_empty() && drawn.below(8) != 0 {
                    key = rows[drawn.below(rows.len())].0.clone();
                }
                let place = laid.find(&key);
                let at = rows.binary_search_by(|(have, _)| have.as_slice().cmp(&key));
                assert_eq!(laid.index(place), at, "seed {seed}, step {step}");
                let (mark, before) = (laid.clone(), laid.rows());
                let what = format!("seed {seed}, step {step}, {key:?}, {}", value.is_some());
                let buffers = laid.run.len();
                match laid.change(&key, place, value.as_ref()) {
                    Made::InPlace { moved } => {
                        assert!(moved <= size, "{what}: {moved} bytes moved in a buffer of {size}");
                        changed(&mut rows, &key, at, value.as_ref());
                        seen[usize::from(laid.run.len() > buffers) + 2 * usize::from(laid.run.len() < buffers)] += 1;
                        seen[3] += usize::from(laid.run.len() > 1);
                    }
                    Made::ByRows => {
                        assert_eq!(format!("{:?}", laid.rows()), format!("{before:?}"), "{what}: as it was");
                        seen[4] += 1;
                        // Its rows are the rows': so a leaf of them begins again, as the write's path of rows would
                        // hold it, here a buffer laid from what fits.
                        continue;
                    }
                }
                assert_eq!(format!("{:?}", mark.rows()), format!("{before:?}"), "{what}: the mark");
                seen[5] +=
                    usize::from(mark.run.iter().zip(&laid.run).any(|(one, other)| !Rc::ptr_eq(&one.page, &other.page)));
                holds(&laid, &rows, size, &what);
            }
        }
        // Changes in place, buffers cut in two and gone, runs past a page, changes left to rows, marks kept.
        assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
    }
}
