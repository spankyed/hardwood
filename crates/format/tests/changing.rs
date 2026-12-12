//! A leaf changed where it lies is the bytes the writer lays for the cells it then has (W5, `docs/design.md`, "A leaf
//! a write changes is its page's bytes"). Over drawn leaves and drawn changes: a put at the first place, the last and
//! between, a put over with a value longer, shorter and moved elsewhere, a delete of the first, the last and between,
//! down to a leaf left empty; keys that go on elsewhere and values that lie elsewhere, with a head and without. Each
//! change made in place is held to [`Writer`]'s bytes for the cells after it, under the same stamp; each refused is
//! held to leaving the page as it was, refused for the prefix only where the writer would give another, and for room
//! only where the cells do not fit. And the look: a page the writer laid is one [`Changing`] takes, and one laid
//! under any other prefix is not.

use hardwood_format::PageNumber;
use hardwood_format::leaf::{Cell, Changing, Leaf, Limits, Part, Refused, Spill, Writer};
use hardwood_format::seq::Seq;

/// A small generator, so that a seed draws the same run everywhere.
struct Drawn(u64);

impl Drawn {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

/// What a row's value is, as a cell would have it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Value {
    /// So many bytes of this one, here.
    Here(u8, usize),
    /// Elsewhere, so many bytes long, with a head or not.
    There(u64, bool),
}

const STAMP: Seq = Seq::new(3, 41);

fn spill(len: u64, head: bool) -> Spill {
    Spill { len, page: PageNumber::new(7 + len % 1000).expect("within 48 bits"), hash: [len as u8; 16], head }
}

/// The prefix the writer is given for these keys, in order: the longest the first and the last share, up to what a
/// prefix may be; of one key all of it up to that; of none, nothing.
fn prefix_of(keys: &[Vec<u8>], limits: Limits) -> usize {
    match (keys.first(), keys.last()) {
        (Some(first), Some(last)) => first.iter().zip(last).take_while(|(a, b)| a == b).count().min(limits.prefix),
        _ => 0,
    }
}

/// Row `key` over `value` as a cell under a prefix of `prefix` bytes: what of the key a cell may not hold goes on
/// elsewhere.
fn cell<'r>(key: &'r [u8], value: &Value, prefix: usize, limits: Limits, bytes: &'r [u8]) -> Cell<'r> {
    let rest = &key[prefix..];
    let key = if rest.len() <= limits.key {
        Part::whole(rest)
    } else {
        Part { here: &rest[..limits.key], rest: Some(spill(rest.len() as u64 - limits.key as u64, false)) }
    };
    let value = match *value {
        Value::Here(_, len) => Part::whole(&bytes[..len]),
        Value::There(len, head) => Part { here: &[], rest: Some(spill(len, head)) },
    };
    Cell { key, value }
}

/// The bytes the writer lays for these rows in a page of `size`, or none if they do not fit it.
fn laid(rows: &[(Vec<u8>, Value)], size: usize) -> Option<Vec<u8>> {
    let limits = Limits::of(size);
    let keys: Vec<Vec<u8>> = rows.iter().map(|(key, _)| key.clone()).collect();
    let prefix = prefix_of(&keys, limits);
    let mut page = vec![0xEE; size];
    let values: Vec<Vec<u8>> = rows.iter().map(|(_, value)| bytes_of(value)).collect();
    let mut writer = Writer::new(&mut page, STAMP, rows.first().map_or(&[][..], |(key, _)| &key[..prefix]))
        .expect("a prefix and a slot fit");
    for ((key, value), bytes) in rows.iter().zip(&values) {
        match writer.push(&cell(key, value, prefix, limits, bytes)) {
            Ok(()) => {}
            Err(Refused::Full) => return None,
            Err(other) => panic!("a drawn row is a cell: {other:?}"),
        }
    }
    writer.finish();
    Some(page)
}

fn bytes_of(value: &Value) -> Vec<u8> {
    match *value {
        Value::Here(byte, len) => vec![byte; len],
        Value::There(..) => Vec::new(),
    }
}

/// A key drawn about `stem`: most begin with it, some do not, and some are longer than a cell holds.
fn key(drawn: &mut Drawn, stem: &[u8], limits: Limits) -> Vec<u8> {
    let mut key = if drawn.one_in(6) { Vec::new() } else { stem[..drawn.below(stem.len() + 1)].to_vec() };
    let len = if drawn.one_in(8) { limits.prefix + limits.key + drawn.below(40) } else { drawn.below(12) };
    key.extend((0..len).map(|_| b'a' + drawn.below(6) as u8));
    key
}

fn value(drawn: &mut Drawn, limits: Limits) -> Value {
    match drawn.below(8) {
        0 => Value::There((limits.value + 1 + drawn.below(5000)) as u64, drawn.one_in(2)),
        1 => Value::Here(drawn.below(256) as u8, limits.value - drawn.below(4)),
        _ => Value::Here(drawn.below(256) as u8, drawn.below(30)),
    }
}

#[derive(Default, Debug)]
struct Outcomes {
    put: [usize; 3],
    put_over: [usize; 3],
    delete: [usize; 3],
    /// Puts of a key that does not begin with the leaf's prefix, which the caller lays again and does not ask of a
    /// change in place.
    not_under_the_prefix: usize,
    emptied: usize,
    first: usize,
    last: usize,
    between: usize,
}

fn tally(counts: &mut [usize; 3], outcome: &Result<(), Refused>) {
    match outcome {
        Ok(()) => counts[0] += 1,
        Err(Refused::PrefixChanges) => counts[1] += 1,
        Err(Refused::Full) => counts[2] += 1,
        Err(other) => panic!("a drawn row is a cell: {other:?}"),
    }
}

/// The look that gives each cell as it goes (W19) answers as [`Leaf::laid`] does, and of a leaf that is laid gives
/// every cell once, in order, as [`Leaf::cell`] reads it. Of one that is not it gives no more cells than there are.
fn looked(page: &[u8], what: &str) -> bool {
    let leaf = Leaf::open(page).expect("a leaf");
    let mut given = Vec::new();
    let answer = leaf.laid_with(|nth, cell| given.push((nth, *cell)));
    assert_eq!(answer, leaf.laid(), "{what}: the look that gives its cells, and the look");
    if answer {
        let cells: Vec<_> = (0..leaf.len()).map(|nth| (nth, leaf.cell(nth).expect("a cell"))).collect();
        assert_eq!(given, cells, "{what}: every cell of a laid leaf, once and in order");
    } else {
        assert!(given.len() <= leaf.len(), "{what}");
    }
    answer
}

#[test]
fn a_leaf_changed_where_it_lies_is_the_writer_s_bytes_for_its_cells() {
    let mut outcomes = Outcomes::default();
    for seed in 1..=3000_u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let size = [512, 1024, 4096][drawn.below(3)];
        let limits = Limits::of(size);
        let stem: Vec<u8> = (0..drawn.below(limits.prefix + 8)).map(|_| b'k' + drawn.below(3) as u8).collect();
        let mut rows: Vec<(Vec<u8>, Value)> = Vec::new();
        let rows_drawn = if drawn.one_in(4) { drawn.below(3) } else { drawn.below(40) };
        for _ in 0..rows_drawn {
            let key = key(&mut drawn, &stem, limits);
            if rows.iter().all(|(have, _)| *have != key) {
                rows.push((key.clone(), value(&mut drawn, limits)));
                rows.sort_by(|one, other| one.0.cmp(&other.0));
                if laid(&rows, size).is_none() {
                    rows.retain(|(have, _)| *have != key);
                    break;
                }
            }
        }
        let mut page = laid(&rows, size).expect("the rows fit");
        // Changes, one after another, each from the leaf the one before left.
        for _ in 0..1 + drawn.below(12) {
            let keys: Vec<Vec<u8>> = rows.iter().map(|(key, _)| key.clone()).collect();
            let prefix = prefix_of(&keys, limits);
            let before = page.clone();
            let mut after = rows.clone();
            let kind = if rows.is_empty() { 0 } else { drawn.below(3) };
            // A leaf held laid is taken with no look at a cell (W15), and is the one the look gives: as many cells,
            // as much room, and where the lowest begins. Every other seed changes it so taken.
            assert!(looked(&before, &format!("seed {seed}")));
            let (looked, mut held) = (before.clone(), before.clone());
            let leaf = Leaf::open(&looked).expect("it is a leaf");
            let taken = Changing::held(&mut held).expect("it is a leaf");
            assert_eq!(Ok(taken.room()), leaf.room(), "seed {seed}: the room of a leaf held laid");
            assert_eq!(leaf.room_held(), taken.room(), "seed {seed}");
            assert_eq!(taken.len(), leaf.len(), "seed {seed}");
            let mut changing = if seed % 2 == 0 {
                Changing::held(&mut page).expect("a page the writer laid is a leaf")
            } else {
                Changing::new(&mut page).expect("a page the writer laid is laid as it lays one")
            };
            let (outcome, nth) = match kind {
                0 => {
                    let key = key(&mut drawn, &stem, limits);
                    if rows.iter().any(|(have, _)| *have == key) {
                        continue;
                    }
                    let value = value(&mut drawn, limits);
                    let nth = rows.partition_point(|(have, _)| *have < key);
                    after.insert(nth, (key.clone(), value));
                    if !key.starts_with(rows.first().map_or(&[][..], |(first, _)| &first[..prefix])) {
                        outcomes.not_under_the_prefix += 1;
                        continue;
                    }
                    let bytes = bytes_of(&value);
                    let outcome = changing.put(nth, &cell(&key, &value, prefix, limits, &bytes));
                    tally(&mut outcomes.put, &outcome);
                    (outcome, nth)
                }
                1 => {
                    let nth = drawn.below(rows.len());
                    let value = value(&mut drawn, limits);
                    after[nth].1 = value;
                    let bytes = bytes_of(&value);
                    let outcome = changing.put_over(nth, &cell(&rows[nth].0, &value, prefix, limits, &bytes));
                    tally(&mut outcomes.put_over, &outcome);
                    (outcome, nth)
                }
                _ => {
                    let nth = drawn.below(rows.len());
                    after.remove(nth);
                    let outcome = changing.delete(nth);
                    tally(&mut outcomes.delete, &outcome);
                    (outcome, nth)
                }
            };
            let len = changing.len();
            let what = format!("seed {seed}, a change of kind {kind} at {nth} of {}: {outcome:?}", rows.len());
            let after_keys: Vec<Vec<u8>> = after.iter().map(|(key, _)| key.clone()).collect();
            match outcome {
                Ok(()) => {
                    changing.finish(STAMP);
                    let expected = laid(&after, size).unwrap_or_else(|| panic!("{what}: changed, and does not fit"));
                    assert_eq!(page, expected, "{what}");
                    assert_eq!(len, after.len(), "{what}");
                    match nth {
                        0 => outcomes.first += 1,
                        n if n + 1 >= after.len().max(rows.len()) => outcomes.last += 1,
                        _ => outcomes.between += 1,
                    }
                    outcomes.emptied += usize::from(after.is_empty());
                    rows = after;
                }
                Err(why) => {
                    assert_eq!(page, before, "{what}: refused, and changed");
                    if why == Refused::PrefixChanges {
                        assert_ne!(prefix_of(&after_keys, limits), prefix, "{what}");
                    } else {
                        assert_eq!(prefix_of(&after_keys, limits), prefix, "{what}");
                        assert!(laid(&after, size).is_none(), "{what}: refused for room, and fits");
                    }
                    // The caller lays it again, which is the writer's to do: so does this.
                    if let Some(again) = laid(&after, size) {
                        (page, rows) = (again, after);
                    }
                }
            }
        }
    }
    eprintln!("changing: {outcomes:?}");
    // Each outcome a change can have, reached: a put over keeps its key and so its prefix, and a delete always has
    // room.
    let [put, put_over, delete] = [outcomes.put, outcomes.put_over, outcomes.delete];
    assert!(put.iter().all(|count| *count >= 50), "put: {put:?}");
    assert!(put_over[0] >= 50 && put_over[1] == 0 && put_over[2] >= 50, "put over: {put_over:?}");
    assert!(delete[0] >= 50 && delete[1] >= 50 && delete[2] == 0, "delete: {delete:?}");
    // A leaf of one cell has all its key, up to what a prefix may be, for a prefix, and one of none has none: so the
    // last cell is taken out in place only where its key is empty, and otherwise the leaf is laid again.
    assert!(outcomes.emptied >= 10, "{outcomes:?}");
    assert!(outcomes.first >= 200 && outcomes.last >= 200 && outcomes.between >= 200, "{outcomes:?}");
}

/// The look: a leaf the writer laid under the prefix its keys give is one a change in place takes; under a shorter
/// prefix, or with a byte between the slots and the cells that is not zero, it is not, and is to be laid again.
#[test]
fn a_leaf_laid_under_another_prefix_or_with_bytes_between_is_not_taken_to_be_changed() {
    let size = 512;
    let limits = Limits::of(size);
    let rows: Vec<(Vec<u8>, Value)> =
        [&b"key:a"[..], b"key:b", b"key:c"].iter().map(|key| (key.to_vec(), Value::Here(1, 3))).collect();
    let mut page = laid(&rows, size).expect("they fit");
    assert!(Leaf::open(&page).expect("a leaf").laid());
    assert!(Changing::new(&mut page).is_some());
    // The same cells under a shorter prefix: a leaf the format reads, and not one the writer is given.
    for prefix in 0..4 {
        let mut shorter = vec![0; size];
        let mut writer = Writer::new(&mut shorter, STAMP, &b"key:"[..prefix]).expect("it begins");
        for (key, value) in &rows {
            writer.push(&cell(key, value, prefix, limits, &bytes_of(value))).expect("it fits");
        }
        writer.finish();
        assert!(Leaf::whole(&shorter).is_ok(), "{prefix}");
        assert!(!Leaf::open(&shorter).expect("a leaf").laid(), "{prefix}");
        assert!(!looked(&shorter, "a shorter prefix"));
        assert!(Changing::new(&mut shorter).is_none(), "{prefix}");
    }
    // A byte that is not zero where nothing is.
    let mut stray = page.clone();
    stray[200] = 1;
    assert!(!Leaf::open(&stray).expect("a leaf").laid());
    assert!(!looked(&stray, "a stray byte"));
    // A cell that does not lie against the one before it, and nothing else amiss: keys that share no prefix, and the
    // last slot moved down into the zeros, where a cell of an empty key and an empty value is read. Only where each
    // cell lies tells it from a leaf that is laid.
    let lone: Vec<(Vec<u8>, Value)> =
        [&b"a"[..], b"b", b"c"].iter().map(|key| (key.to_vec(), Value::Here(1, 3))).collect();
    let together = laid(&lone, size).expect("they fit");
    assert!(looked(&together, "three keys that share nothing"));
    let was = Leaf::open(&together).expect("a leaf");
    let apart = (0..size)
        .find_map(|at| {
            let mut moved = together.clone();
            moved[at] = moved[at].checked_sub(16)?;
            let leaf = Leaf::open(&moved).ok()?;
            let last = leaf.cell(2).ok()?;
            let same = leaf.len() == 3 && leaf.cell(0) == was.cell(0) && leaf.cell(1) == was.cell(1);
            (same && last.key == Part::whole(&[]) && last.value == Part::whole(&[])).then_some(moved)
        })
        .expect("the last slot, moved into the zeros");
    assert!(!looked(&apart, "a cell apart from the one before"));
    assert!(looked(&page, "the page"));
    // A leaf of nothing is laid under no prefix.
    let mut empty = laid(&[], size).expect("nothing fits");
    assert!(looked(&empty, "a leaf of nothing"));
    assert!(Changing::new(&mut empty).is_some_and(|leaf| leaf.is_empty()));
}

/// A value placed where a cell said it would lie, the cell's stand-in spill written over: the bytes the writer lays
/// with the spill it was placed at, with a head and without; and a cell whose value is in it is refused, as it was.
#[test]
fn a_value_placed_is_the_writer_s_bytes_with_where_it_lies() {
    let size = 512;
    let limits = Limits::of(size);
    let rows = |last: Value| {
        vec![(b"key:a".to_vec(), Value::Here(1, 3)), (b"key:b".to_vec(), last), (b"key:c".to_vec(), Value::Here(2, 3))]
    };
    let stand_in = Value::There(9000, false);
    let mut page = laid(&rows(stand_in), size).expect("they fit");
    for head in [true, false] {
        let placed = Value::There(7000, head);
        let mut changing = Changing::new(&mut page).expect("it is laid");
        changing.place_value(1, spill(7000, head)).expect("its value lies elsewhere");
        changing.finish(STAMP);
        assert_eq!(page, laid(&rows(placed), size).expect("they fit"), "head {head}");
    }
    let before = page.clone();
    let mut changing = Changing::new(&mut page).expect("it is laid");
    assert_eq!(changing.place_value(0, spill(7000, false)), Err(Refused::NotACell));
    assert_eq!(changing.place_value(1, spill(limits.value as u64, false)), Err(Refused::NotACell), "a cell holds it");
    assert_eq!(page, before);
}

/// Where a key's rest lies placed where a cell said it would, the cell's stand-in spill written over: the cell then
/// says that spill, and no other byte of the page changes. A cell whose key it holds whole is refused, and so is a
/// spill no key's rest may be, with a head or in the file's first page; the page is then as it was.
#[test]
fn a_key_s_rest_placed_is_said_where_the_cell_said_its_stand_in() {
    let size = 512;
    let long = [b"key:b".as_slice(), &[b'r'; 100]].concat();
    let rows = vec![
        (b"key:a".to_vec(), Value::Here(1, 3)),
        (long, Value::Here(4, 5)),
        (b"key:c".to_vec(), Value::There(900, false)),
    ];
    let mut page = laid(&rows, size).expect("they fit");
    let before = page.clone();
    let stand_in = Leaf::open(&before).expect("it is laid").cell(1).expect("a cell").key.rest.expect("it goes on");
    let placed =
        Spill { len: stand_in.len, page: PageNumber::new(4242).expect("within 48 bits"), hash: [6; 16], head: false };
    let mut changing = Changing::new(&mut page).expect("it is laid");
    changing.place_key(1, placed).expect("its key goes on elsewhere");
    changing.finish(STAMP);
    let leaf = Leaf::open(&page).expect("it is still a leaf");
    assert_eq!(leaf.cell(1).expect("a cell").key.rest, Some(placed));
    for nth in [0, 2] {
        assert_eq!(leaf.cell(nth), Leaf::open(&before).expect("it is laid").cell(nth), "cell {nth}");
    }
    // Past the page's header, whose checksum is the page's, what changed is one spill's bytes at most.
    let changed: Vec<usize> = (16..size).filter(|at| page[*at] != before[*at]).collect();
    assert!(
        changed.first().zip(changed.last()).is_some_and(|(first, last)| last - first < Spill::BYTES),
        "{changed:?}"
    );
    let before = page.clone();
    let mut changing = Changing::new(&mut page).expect("it is laid");
    assert_eq!(changing.place_key(0, placed), Err(Refused::NotACell), "its key is whole");
    assert_eq!(
        changing.place_key(1, Spill { head: true, ..placed }),
        Err(Refused::NotACell),
        "a key's rest has no head"
    );
    let first = Spill { page: PageNumber::new(0).expect("within 48 bits"), ..placed };
    assert_eq!(changing.place_key(1, first), Err(Refused::NotACell), "the file's first page");
    assert_eq!(page, before);
}
