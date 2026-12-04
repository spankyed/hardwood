//! What the reference answers, said case by case: this is the contract in the words a check will hold the kernel
//! to.

use std::ops::Bound;

use hardwood_reference::{Answer, At, Field, Kind, Layout, Op, Range, Reference, Refusal};

/// A stand-in for the kernel's hash of a key and a value: anything that tells most pairs apart.
fn lift(key: &[u8], value: &[u8]) -> u128 {
    let mixed = key.iter().chain([0xff].iter()).chain(value).fold(0xcbf2_9ce4_8422_2325_u128, |mixed, byte| {
        (mixed ^ u128::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3_0000_0000_0000_013b)
    });
    mixed ^ (mixed >> 64)
}

fn fresh() -> Reference {
    Reference::new(lift)
}

const T: &[u8] = b"t";

fn put(key: &[u8], value: &[u8]) -> Op {
    Op::Put { tree: T.to_vec(), key: key.to_vec(), value: value.to_vec() }
}

fn get(at: At, key: &[u8]) -> Op {
    Op::Get { at, tree: T.to_vec(), key: key.to_vec() }
}

fn all() -> Range {
    (Bound::Unbounded, Bound::Unbounded)
}

fn scan(at: At, range: Range, backward: bool, limit: usize) -> Op {
    Op::Scan { at, tree: T.to_vec(), range, backward, limit }
}

fn keys(answer: Answer) -> Vec<Vec<u8>> {
    let Answer::Pairs(pairs) = answer else { panic!("{answer:?}") };
    pairs.into_iter().map(|(key, _)| key).collect()
}

/// A write with these keys put, each under itself, and committed.
fn holding(held: &[&[u8]]) -> Reference {
    let mut reference = fresh();
    assert_eq!(reference.ask(&Op::Begin), Answer::Done);
    for key in held {
        assert_eq!(reference.ask(&put(key, key)), Answer::Was(false));
    }
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(1));
    reference
}

/// Everything a reference holds that a read can see, for saying that nothing changed.
fn seen(reference: &Reference) -> Vec<Answer> {
    let mut reference = reference.clone();
    let mut seen = Vec::new();
    let held = reference.holds().into_iter().map(At::Held);
    let ats = std::iter::once(At::Newest).chain(held).chain(reference.marks().map(|_| At::Writing));
    for at in ats.collect::<Vec<_>>() {
        let names = reference.ask(&Op::Trees { at });
        let Answer::Names(trees) = names.clone() else { panic!("{names:?}") };
        seen.push(names);
        for tree in trees {
            seen.push(reference.ask(&Op::Scan { at, tree, range: all(), backward: false, limit: usize::MAX }));
        }
    }
    seen.push(Answer::Number(reference.marks().map_or(u64::MAX, |marks| marks as u64)));
    seen.push(Answer::Number(reference.newest()));
    seen.push(Answer::Names(reference.holds().into_iter().map(|handle| handle.to_be_bytes().to_vec()).collect()));
    seen
}

#[test]
fn before_anything_is_committed_the_newest_commit_is_number_0_and_empty() {
    let mut reference = fresh();
    assert_eq!(reference.newest(), 0);
    assert_eq!(reference.ask(&Op::Trees { at: At::Newest }), Answer::Names(Vec::new()));
    // A tree that is not there is read as an empty one.
    assert_eq!(reference.ask(&get(At::Newest, b"k")), Answer::Value(None));
    assert_eq!(reference.ask(&scan(At::Newest, all(), false, 9)), Answer::Pairs(Vec::new()));
    assert_eq!(reference.ask(&Op::Count { at: At::Newest, tree: T.to_vec(), range: all() }), Answer::Number(0));
    assert_eq!(reference.ask(&Op::ContentHash { at: At::Newest, tree: T.to_vec() }), Answer::Hash(0));
    // Nothing is read at a handle that holds nothing, nor of a write that is not open.
    assert_eq!(reference.ask(&get(At::Held(1), b"k")), Answer::Refused(Refusal::NoSuchHold));
    assert_eq!(reference.ask(&get(At::Writing, b"k")), Answer::Refused(Refusal::NoWrite));
}

#[test]
fn a_write_is_begun_and_then_committed_or_given_up_and_one_is_open_at_a_time() {
    let mut reference = fresh();
    for needs_a_write in [Op::Commit, Op::Abort, Op::Savepoint, Op::Rollback(1), put(b"k", b"v")] {
        assert_eq!(reference.ask(&needs_a_write), Answer::Refused(Refusal::NoWrite), "{needs_a_write:?}");
    }
    assert_eq!(reference.ask(&Op::Begin), Answer::Done);
    assert_eq!(reference.ask(&Op::Begin), Answer::Refused(Refusal::WriteOpen));
    assert_eq!(reference.ask(&put(b"k", b"v")), Answer::Was(false));
    // The write sees what it did; no commit does until it is committed.
    assert_eq!(reference.ask(&get(At::Writing, b"k")), Answer::Value(Some(b"v".to_vec())));
    assert_eq!(reference.ask(&get(At::Newest, b"k")), Answer::Value(None));
    assert_eq!(reference.ask(&Op::Abort), Answer::Done);
    assert_eq!(reference.newest(), 0);

    assert_eq!(reference.ask(&Op::Begin), Answer::Done);
    assert_eq!(reference.ask(&put(b"k", b"v")), Answer::Was(false));
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(1));
    assert_eq!(reference.ask(&get(At::Newest, b"k")), Answer::Value(Some(b"v".to_vec())));
    // Every commit takes the next number, one that did nothing included.
    assert_eq!(reference.ask(&Op::Begin), Answer::Done);
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(2));
    assert_eq!(reference.newest(), 2);
}

#[test]
fn an_older_commit_is_read_only_while_a_handle_holds_it() {
    let mut reference = holding(&[b"a"]);
    // A hold is of the newest commit, whether or not a write is open, and each has a handle of its own.
    assert_eq!(reference.ask(&Op::Hold), Answer::Held(1));
    reference.ask(&Op::Begin);
    reference.ask(&put(b"b", b"b"));
    assert_eq!(reference.ask(&Op::Hold), Answer::Held(2));
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(2));
    assert_eq!(reference.ask(&Op::Hold), Answer::Held(3));
    reference.ask(&Op::Begin);
    reference.ask(&Op::Drop { tree: T.to_vec() });
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(3));

    let at = |reference: &mut Reference, at| keys(reference.ask(&scan(at, all(), false, 9)));
    // The first two hold what the first commit left, though the second was taken with a write open on it.
    assert_eq!(at(&mut reference, At::Held(1)), [b"a".to_vec()]);
    assert_eq!(at(&mut reference, At::Held(2)), [b"a".to_vec()]);
    assert_eq!(at(&mut reference, At::Held(3)), [b"a".to_vec(), b"b".to_vec()]);
    assert_eq!(at(&mut reference, At::Newest), Vec::<Vec<u8>>::new());
    assert_eq!(reference.holds(), [1, 2, 3]);
    // Let go, a handle holds nothing, and is not given again.
    assert_eq!(reference.ask(&Op::LetGo(2)), Answer::Done);
    assert_eq!(reference.ask(&Op::LetGo(2)), Answer::Refused(Refusal::NoSuchHold));
    assert_eq!(reference.ask(&get(At::Held(2), b"a")), Answer::Refused(Refusal::NoSuchHold));
    assert_eq!(at(&mut reference, At::Held(1)), [b"a".to_vec()]);
    assert_eq!(reference.ask(&Op::Hold), Answer::Held(4));
    assert_eq!(reference.ask(&Op::LetGo(0)), Answer::Refused(Refusal::NoSuchHold));
}

#[test]
fn no_key_name_or_value_is_too_long() {
    let mut reference = fresh();
    reference.ask(&Op::Begin);
    // Longer than any page: the kernel has to spill these, and the contract does not refuse them.
    let long = |byte: u8| vec![byte; 100_000];
    let tree = long(b't');
    let put = |key: Vec<u8>| Op::Put { tree: tree.clone(), key, value: long(b'v') };
    assert_eq!(reference.ask(&put(long(b'a'))), Answer::Was(false));
    assert_eq!(reference.ask(&put(long(b'b'))), Answer::Was(false));
    assert_eq!(reference.ask(&Op::Trees { at: At::Writing }), Answer::Names(vec![tree.clone()]));
    let got = reference.ask(&Op::Get { at: At::Writing, tree: tree.clone(), key: long(b'b') });
    assert_eq!(got, Answer::Value(Some(long(b'v'))));
    // They are in order by their bytes like any others, one that is the start of another before it.
    let mut shorter = long(b'b');
    shorter.pop();
    assert_eq!(reference.ask(&put(shorter.clone())), Answer::Was(false));
    assert_eq!(reference.ask(&Op::Rank { at: At::Writing, tree: tree.clone(), key: long(b'b') }), Answer::Number(2));
    assert_eq!(reference.ask(&Op::Delete { tree, key: shorter }), Answer::Was(true));
}

#[test]
fn a_key_is_put_deleted_and_put_only_on_a_condition() {
    let mut reference = fresh();
    reference.ask(&Op::Begin);
    let tree = || T.to_vec();
    let absent =
        |key: &[u8], value: &[u8]| Op::InsertIfAbsent { tree: tree(), key: key.to_vec(), value: value.to_vec() };
    let swap = |expected: Option<&[u8]>, new: Option<&[u8]>| Op::CompareAndPut {
        tree: tree(),
        key: b"k".to_vec(),
        expected: expected.map(<[u8]>::to_vec),
        new: new.map(<[u8]>::to_vec),
    };
    let held = |reference: &mut Reference| reference.ask(&get(At::Writing, b"k"));

    assert_eq!(reference.ask(&absent(b"k", b"1")), Answer::Did(true));
    assert_eq!(reference.ask(&absent(b"k", b"2")), Answer::Did(false));
    assert_eq!(held(&mut reference), Answer::Value(Some(b"1".to_vec())));
    // Only if what is there is what was expected, the key not being there included.
    assert_eq!(reference.ask(&swap(Some(b"0"), Some(b"2"))), Answer::Did(false));
    assert_eq!(reference.ask(&swap(None, Some(b"2"))), Answer::Did(false));
    assert_eq!(reference.ask(&swap(Some(b"1"), Some(b"2"))), Answer::Did(true));
    assert_eq!(held(&mut reference), Answer::Value(Some(b"2".to_vec())));
    assert_eq!(reference.ask(&swap(Some(b"2"), None)), Answer::Did(true));
    assert_eq!(held(&mut reference), Answer::Value(None));
    assert_eq!(reference.ask(&swap(None, None)), Answer::Did(true));
    assert_eq!(reference.ask(&swap(None, Some(b"3"))), Answer::Did(true));

    assert_eq!(reference.ask(&Op::Delete { tree: tree(), key: b"k".to_vec() }), Answer::Was(true));
    assert_eq!(reference.ask(&Op::Delete { tree: tree(), key: b"k".to_vec() }), Answer::Was(false));
    assert_eq!(reference.ask(&Op::Delete { tree: b"no such".to_vec(), key: b"k".to_vec() }), Answer::Was(false));
    // A key of no bytes is a key, and the first of them.
    assert_eq!(reference.ask(&put(b"", b"empty")), Answer::Was(false));
    assert_eq!(reference.ask(&put(b"\0", b"zero")), Answer::Was(false));
    assert_eq!(keys(reference.ask(&scan(At::Writing, all(), false, 9))), [b"".to_vec(), b"\0".to_vec()]);
}

#[test]
fn a_scan_is_in_the_order_of_the_keys_bytes_between_its_bounds_either_way_and_no_more_than_its_limit() {
    let mut reference = holding(&[b"a", b"ab", b"b", b"c", b"\xff"]);
    let at = At::Newest;
    let key = |key: &[u8]| key.to_vec();
    assert_eq!(
        keys(reference.ask(&scan(at, all(), false, 9))),
        [key(b"a"), key(b"ab"), key(b"b"), key(b"c"), key(b"\xff")]
    );
    assert_eq!(keys(reference.ask(&scan(at, all(), true, 2))), [key(b"\xff"), key(b"c")]);
    assert_eq!(keys(reference.ask(&scan(at, all(), false, 0))), Vec::<Vec<u8>>::new());
    let between = (Bound::Included(key(b"ab")), Bound::Excluded(key(b"c")));
    assert_eq!(keys(reference.ask(&scan(at, between.clone(), false, 9))), [key(b"ab"), key(b"b")]);
    assert_eq!(keys(reference.ask(&scan(at, between, true, 1))), [key(b"b")]);
    let after = (Bound::Excluded(key(b"ab")), Bound::Included(key(b"c")));
    assert_eq!(keys(reference.ask(&scan(at, after, false, 9))), [key(b"b"), key(b"c")]);
    // A bound need not be a key that is there, and a range that ends before it starts holds nothing.
    let around = (Bound::Included(key(b"aa")), Bound::Included(key(b"bb")));
    assert_eq!(keys(reference.ask(&scan(at, around, false, 9))), [key(b"ab"), key(b"b")]);
    let backward = (Bound::Included(key(b"c")), Bound::Included(key(b"a")));
    assert_eq!(keys(reference.ask(&scan(at, backward.clone(), false, 9))), Vec::<Vec<u8>>::new());
    assert_eq!(reference.ask(&Op::Count { at, tree: T.to_vec(), range: backward }), Answer::Number(0));
    let nothing = (Bound::Excluded(key(b"b")), Bound::Excluded(key(b"b")));
    assert_eq!(reference.ask(&Op::Count { at, tree: T.to_vec(), range: nothing }), Answer::Number(0));
}

#[test]
fn a_count_a_rank_and_a_select_say_what_a_scan_would() {
    let mut reference = holding(&[b"a", b"c", b"e", b"g"]);
    let at = At::Newest;
    let tree = || T.to_vec();
    let count = |range| Op::Count { at, tree: tree(), range };
    assert_eq!(reference.ask(&count(all())), Answer::Number(4));
    let some = (Bound::Excluded(b"a".to_vec()), Bound::Included(b"e".to_vec()));
    assert_eq!(reference.ask(&count(some)), Answer::Number(2));
    // A rank is how many keys come before, whether or not the key is there.
    for (key, before) in [(&b""[..], 0), (b"a", 0), (b"b", 1), (b"c", 1), (b"g", 3), (b"h", 4)] {
        assert_eq!(reference.ask(&Op::Rank { at, tree: tree(), key: key.to_vec() }), Answer::Number(before), "{key:?}");
    }
    // A select is the key with that many before it, so the rank of what it gives is what it was asked.
    for n in 0..4 {
        let answer = reference.ask(&Op::Select { at, tree: tree(), n });
        let Answer::Pair(Some((key, value))) = answer else { panic!("{answer:?}") };
        assert_eq!(key, value);
        assert_eq!(reference.ask(&Op::Rank { at, tree: tree(), key }), Answer::Number(n));
    }
    assert_eq!(reference.ask(&Op::Select { at, tree: tree(), n: 4 }), Answer::Pair(None));
    assert_eq!(reference.ask(&Op::Select { at, tree: tree(), n: u64::MAX }), Answer::Pair(None));
}

#[test]
fn a_range_is_deleted_whole_and_says_how_many_keys_it_held() {
    let mut reference = holding(&[b"a", b"b", b"c", b"d"]);
    reference.ask(&Op::Begin);
    let range = (Bound::Included(b"b".to_vec()), Bound::Excluded(b"d".to_vec()));
    assert_eq!(reference.ask(&Op::DeleteRange { tree: T.to_vec(), range: range.clone() }), Answer::Number(2));
    assert_eq!(reference.ask(&Op::DeleteRange { tree: T.to_vec(), range }), Answer::Number(0));
    assert_eq!(keys(reference.ask(&scan(At::Writing, all(), false, 9))), [b"a".to_vec(), b"d".to_vec()]);
    assert_eq!(reference.ask(&Op::DeleteRange { tree: b"no such".to_vec(), range: all() }), Answer::Number(0));
    // Emptied, the tree is still there.
    assert_eq!(reference.ask(&Op::DeleteRange { tree: T.to_vec(), range: all() }), Answer::Number(2));
    assert_eq!(reference.ask(&Op::Trees { at: At::Writing }), Answer::Names(vec![T.to_vec()]));
}

#[test]
fn a_rollback_puts_everything_back_as_it_was_at_a_mark_and_a_release_keeps_what_was_done() {
    let mut reference = holding(&[b"a"]);
    reference.ask(&Op::Begin);
    let now = |reference: &mut Reference| keys(reference.ask(&scan(At::Writing, all(), false, 9)));
    assert_eq!(reference.ask(&Op::Savepoint), Answer::Mark(1));
    reference.ask(&put(b"b", b"b"));
    assert_eq!(reference.ask(&Op::Savepoint), Answer::Mark(2));
    reference.ask(&put(b"c", b"c"));
    assert_eq!(reference.ask(&Op::Savepoint), Answer::Mark(3));
    reference.ask(&Op::Drop { tree: T.to_vec() });
    assert_eq!(reference.ask(&Op::Trees { at: At::Writing }), Answer::Names(Vec::new()));

    // Back to the third: the tree is there again. That mark is gone, and the two before it are not.
    assert_eq!(reference.ask(&Op::Rollback(3)), Answer::Done);
    assert_eq!(now(&mut reference), [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    assert_eq!(reference.marks(), Some(2));
    assert_eq!(reference.ask(&Op::Rollback(3)), Answer::Refused(Refusal::NoSuchMark));
    assert_eq!(reference.ask(&Op::Rollback(0)), Answer::Refused(Refusal::NoSuchMark));
    // A release of the second keeps what was done since it, and leaves the first.
    assert_eq!(reference.ask(&Op::Release(2)), Answer::Done);
    assert_eq!(now(&mut reference), [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    assert_eq!(reference.marks(), Some(1));
    // Back to the first takes everything since it, what was released into it included.
    assert_eq!(reference.ask(&Op::Rollback(1)), Answer::Done);
    assert_eq!(now(&mut reference), [b"a".to_vec()]);
    assert_eq!(reference.marks(), Some(0));
    assert_eq!(reference.ask(&Op::Release(1)), Answer::Refused(Refusal::NoSuchMark));
    // A mark set after is numbered from one again, and a commit keeps what no rollback took.
    assert_eq!(reference.ask(&Op::Savepoint), Answer::Mark(1));
    reference.ask(&put(b"z", b"z"));
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(2));
    assert_eq!(keys(reference.ask(&scan(At::Newest, all(), false, 9))), [b"a".to_vec(), b"z".to_vec()]);
    assert_eq!(reference.marks(), None);
}

#[test]
fn a_tree_is_made_dropped_renamed_and_swapped_with_another() {
    let mut reference = fresh();
    reference.ask(&Op::Begin);
    let name = |name: &[u8]| name.to_vec();
    let create = |tree: &[u8], layout| Op::Create { tree: tree.to_vec(), layout };
    let summed = Layout { sum: Some(Field { at: 0, width: 1 }), ..Layout::default() };
    assert_eq!(reference.ask(&create(b"a", summed)), Answer::Done);
    assert_eq!(reference.ask(&create(b"a", Layout::default())), Answer::Refused(Refusal::TreeThere));
    for width in [0, 17] {
        let unsound = Layout { least_and_greatest: Some(Field { at: 0, width }), ..Layout::default() };
        assert_eq!(reference.ask(&create(b"x", unsound)), Answer::Refused(Refusal::FieldUnsound));
    }
    // A field that is summed is of eight bytes at most, so that its sum cannot wrap.
    let wide = Layout { sum: Some(Field { at: 0, width: 9 }), ..Layout::default() };
    assert_eq!(reference.ask(&create(b"x", wide)), Answer::Refused(Refusal::FieldUnsound));
    // A put makes a tree that is not there, with no summary but those every tree has.
    reference.ask(&Op::Put { tree: name(b"b"), key: name(b"k"), value: name(b"v") });
    assert_eq!(reference.ask(&Op::Trees { at: At::Writing }), Answer::Names(vec![name(b"a"), name(b"b")]));

    assert_eq!(reference.ask(&Op::Rename { from: name(b"x"), to: name(b"y") }), Answer::Refused(Refusal::NoSuchTree));
    assert_eq!(reference.ask(&Op::Rename { from: name(b"a"), to: name(b"b") }), Answer::Refused(Refusal::TreeThere));
    assert_eq!(reference.ask(&Op::Rename { from: name(b"a"), to: name(b"c") }), Answer::Done);
    assert_eq!(reference.ask(&Op::Trees { at: At::Writing }), Answer::Names(vec![name(b"b"), name(b"c")]));

    // Swapped, each has what the other held, and what the other carried.
    assert_eq!(reference.ask(&Op::Swap { one: name(b"b"), other: name(b"x") }), Answer::Refused(Refusal::NoSuchTree));
    assert_eq!(reference.ask(&Op::Swap { one: name(b"b"), other: name(b"c") }), Answer::Done);
    let got = |reference: &mut Reference, tree: &[u8]| {
        reference.ask(&Op::Get { at: At::Writing, tree: tree.to_vec(), key: name(b"k") })
    };
    assert_eq!(got(&mut reference, b"c"), Answer::Value(Some(name(b"v"))));
    assert_eq!(got(&mut reference, b"b"), Answer::Value(None));
    let sum = |tree: &[u8]| Op::Sum { at: At::Writing, tree: tree.to_vec(), range: all() };
    assert_eq!(reference.ask(&sum(b"b")), Answer::Sum(0));
    assert_eq!(reference.ask(&sum(b"c")), Answer::Refused(Refusal::NoSuchSummary));
    assert_eq!(reference.ask(&Op::Swap { one: name(b"b"), other: name(b"b") }), Answer::Done);

    assert_eq!(reference.ask(&Op::Drop { tree: name(b"b") }), Answer::Was(true));
    assert_eq!(reference.ask(&Op::Drop { tree: name(b"b") }), Answer::Was(false));
    assert_eq!(reference.ask(&Op::Trees { at: At::Writing }), Answer::Names(vec![name(b"c")]));
}

#[test]
fn a_summary_is_of_every_row_of_a_range_and_a_value_too_short_for_its_field_is_refused() {
    let mut reference = fresh();
    reference.ask(&Op::Begin);
    // A field of two bytes after a first byte that is not of it; and one of the first eight for the sum.
    let layout = Layout { sum: Some(Field { at: 0, width: 8 }), least_and_greatest: Some(Field { at: 1, width: 2 }) };
    assert_eq!(reference.ask(&Op::Create { tree: T.to_vec(), layout }), Answer::Done);
    let range = |from: &[u8], to: &[u8]| (Bound::Included(from.to_vec()), Bound::Included(to.to_vec()));
    let sum = |range| Op::Sum { at: At::Writing, tree: T.to_vec(), range };
    let ends = |range| Op::LeastAndGreatest { at: At::Writing, tree: T.to_vec(), range };
    assert_eq!(reference.ask(&sum(all())), Answer::Sum(0));
    assert_eq!(reference.ask(&ends(all())), Answer::LeastAndGreatest(None));

    let mut big = [0xff; 16];
    assert_eq!(reference.ask(&put(b"a", &big)), Answer::Was(false));
    assert_eq!(reference.ask(&put(b"b", &big)), Answer::Was(false));
    big[1..3].copy_from_slice(&[0x01, 0x02]);
    assert_eq!(reference.ask(&put(b"c", &big)), Answer::Was(false));
    // Two of the greatest eight bytes hold: the sum is past what eight hold, and does not wrap.
    assert_eq!(reference.ask(&sum(range(b"a", b"b"))), Answer::Sum(2 * u128::from(u64::MAX)));
    assert_eq!(reference.ask(&ends(all())), Answer::LeastAndGreatest(Some((0x0102, 0xffff))));
    assert_eq!(reference.ask(&ends(range(b"c", b"c"))), Answer::LeastAndGreatest(Some((0x0102, 0x0102))));
    assert_eq!(reference.ask(&ends(range(b"x", b"z"))), Answer::LeastAndGreatest(None));

    // Too short for a field: refused by every way of putting, and nothing is changed.
    let before = seen(&reference);
    let short = vec![0; 7];
    let tree = || T.to_vec();
    assert_eq!(reference.ask(&put(b"d", &short)), Answer::Refused(Refusal::ValueLacksField));
    let absent = Op::InsertIfAbsent { tree: tree(), key: b"d".to_vec(), value: short.clone() };
    assert_eq!(reference.ask(&absent), Answer::Refused(Refusal::ValueLacksField));
    let swap = Op::CompareAndPut { tree: tree(), key: b"a".to_vec(), expected: Some(vec![0xff; 16]), new: Some(short) };
    assert_eq!(reference.ask(&swap), Answer::Refused(Refusal::ValueLacksField));
    assert_eq!(seen(&reference), before);
    // A tree that carries no such summary has none to give.
    assert_eq!(
        reference.ask(&Op::Sum { at: At::Writing, tree: b"other".to_vec(), range: all() }),
        Answer::Refused(Refusal::NoSuchSummary)
    );
}

#[test]
fn a_content_hash_is_of_what_a_tree_holds_and_not_of_how_it_came_to_hold_it() {
    let hash = |reference: &mut Reference| {
        let answer = reference.ask(&Op::ContentHash { at: At::Writing, tree: T.to_vec() });
        let Answer::Hash(hash) = answer else { panic!("{answer:?}") };
        hash
    };
    let mut one = fresh();
    one.ask(&Op::Begin);
    for key in [&b"a"[..], b"b", b"c"] {
        one.ask(&put(key, b"v"));
    }
    let mut other = fresh();
    other.ask(&Op::Begin);
    for key in [&b"c"[..], b"x", b"a", b"b"] {
        other.ask(&put(key, b"w"));
    }
    other.ask(&Op::Delete { tree: T.to_vec(), key: b"x".to_vec() });
    assert_ne!(hash(&mut one), hash(&mut other));
    for key in [&b"a"[..], b"b", b"c"] {
        other.ask(&put(key, b"v"));
    }
    assert_eq!(hash(&mut one), hash(&mut other));
    // It is the sum of what each row lifts to, and nothing of an empty tree.
    let sum = [&b"a"[..], b"b", b"c"].iter().fold(0_u128, |sum, key| sum.wrapping_add(lift(key, b"v")));
    assert_eq!(hash(&mut one), sum);
    one.ask(&Op::DeleteRange { tree: T.to_vec(), range: all() });
    assert_eq!(hash(&mut one), 0);
}

/// A small generator, so that a failure names the seed it came from.
struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }

    fn name(&mut self) -> Vec<u8> {
        vec![b'a' + self.below(3) as u8]
    }

    fn key(&mut self) -> Vec<u8> {
        (0..self.below(4)).map(|_| b'0' + self.below(4) as u8).collect()
    }

    fn range(&mut self) -> Range {
        let bound = |drawn: &mut Drawn| match drawn.below(3) {
            0 => Bound::Unbounded,
            1 => Bound::Included(drawn.key()),
            _ => Bound::Excluded(drawn.key()),
        };
        (bound(self), bound(self))
    }

    fn op(&mut self, newest: u64) -> Op {
        let _ = newest;
        let at = match self.below(4) {
            0 | 1 => At::Writing,
            2 => At::Newest,
            _ => At::Held(self.below(5)),
        };
        let (tree, key, value) = (self.name(), self.key(), self.key());
        match Kind::ALL[self.below(Kind::ALL.len() as u64) as usize] {
            Kind::Begin => Op::Begin,
            Kind::Commit => Op::Commit,
            Kind::Abort => Op::Abort,
            Kind::Hold => Op::Hold,
            Kind::LetGo => Op::LetGo(self.below(5)),
            Kind::Savepoint => Op::Savepoint,
            Kind::Rollback => Op::Rollback(self.below(4) as usize),
            Kind::Release => Op::Release(self.below(4) as usize),
            Kind::Create => {
                let field = Field { at: 0, width: self.below(3) as u8 };
                let layout = match self.below(3) {
                    0 => Layout::default(),
                    1 => Layout { sum: Some(field), ..Layout::default() },
                    _ => Layout { least_and_greatest: Some(field), ..Layout::default() },
                };
                Op::Create { tree, layout }
            }
            Kind::Drop => Op::Drop { tree },
            Kind::Rename => Op::Rename { from: tree, to: self.name() },
            Kind::Swap => Op::Swap { one: tree, other: self.name() },
            Kind::Put => Op::Put { tree, key, value },
            Kind::Append => Op::Append { tree, key, bytes: value },
            Kind::InsertIfAbsent => Op::InsertIfAbsent { tree, key, value },
            Kind::CompareAndPut => {
                let expected = (self.below(2) == 0).then(|| self.key());
                Op::CompareAndPut { tree, key, expected, new: (self.below(3) > 0).then_some(value) }
            }
            Kind::Delete => Op::Delete { tree, key },
            Kind::DeleteRange => Op::DeleteRange { tree, range: self.range() },
            Kind::Trees => Op::Trees { at },
            Kind::Get => Op::Get { at, tree, key },
            Kind::Scan => {
                Op::Scan { at, tree, range: self.range(), backward: self.below(2) == 0, limit: self.below(5) as usize }
            }
            Kind::Count => Op::Count { at, tree, range: self.range() },
            Kind::Rank => Op::Rank { at, tree, key },
            Kind::Select => Op::Select { at, tree, n: self.below(5) },
            Kind::Sum => Op::Sum { at, tree, range: self.range() },
            Kind::LeastAndGreatest => Op::LeastAndGreatest { at, tree, range: self.range() },
            Kind::ContentHash => Op::ContentHash { at, tree },
        }
    }
}

/// Everything a commit left, read at `at`.
fn left(reference: &Reference, at: At) -> Vec<Answer> {
    let mut reference = reference.clone();
    let names = reference.ask(&Op::Trees { at });
    let Answer::Names(trees) = names.clone() else { panic!("{names:?}") };
    let scan = |tree| Op::Scan { at, tree, range: all(), backward: false, limit: usize::MAX };
    std::iter::once(names).chain(trees.into_iter().map(|tree| reference.ask(&scan(tree)))).collect()
}

/// Over operations drawn at random: one that is refused, and one that reads, changes nothing a read can see; a
/// count is as long as the scan of its range; commits are numbered in order; and what a handle holds is what the
/// newest commit left when it was given, whatever is committed after. Every kind of operation is drawn and
/// answered and every refusal given at some time, so none of this holds for want of a case.
#[test]
fn a_refused_operation_and_a_read_change_nothing_and_what_is_held_never_changes() {
    let mut answered = std::collections::BTreeSet::new();
    let mut refused = std::collections::BTreeSet::new();
    for seed in 1..=300_u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut reference = fresh();
        let mut held: std::collections::BTreeMap<u64, Vec<Answer>> = std::collections::BTreeMap::new();
        let mut commits = 0;
        for step in 0..160 {
            let op = drawn.op(reference.newest());
            let before = seen(&reference);
            let answer = reference.ask(&op);
            let unchanged = matches!(answer, Answer::Refused(_)) || op.kind().reads();
            if unchanged {
                assert_eq!(seen(&reference), before, "seed {seed}, step {step}: {op:?} answered {answer:?}");
            }
            match &answer {
                Answer::Refused(refusal) => refused.insert((op.kind(), *refusal)),
                _ => answered.insert(op.kind()),
            };
            if let (Op::Count { at, tree, range }, Answer::Number(count)) = (&op, &answer) {
                let scan =
                    Op::Scan { at: *at, tree: tree.clone(), range: range.clone(), backward: false, limit: usize::MAX };
                assert_eq!(keys(reference.ask(&scan)).len() as u64, *count, "seed {seed}, step {step}: {op:?}");
            }
            match (&op, &answer) {
                (_, Answer::Committed(number)) => {
                    commits += 1;
                    assert_eq!(*number, commits, "seed {seed}: commits are numbered in order");
                }
                (_, Answer::Held(handle)) => {
                    assert_eq!(left(&reference, At::Held(*handle)), left(&reference, At::Newest), "seed {seed}");
                    assert!(
                        held.insert(*handle, left(&reference, At::Newest)).is_none(),
                        "seed {seed}: a handle twice"
                    );
                }
                (Op::LetGo(handle), Answer::Done) => {
                    held.remove(handle).expect("it was held");
                }
                _ => {}
            }
            for (handle, was) in &held {
                assert_eq!(&left(&reference, At::Held(*handle)), was, "seed {seed}, step {step}: {handle} changed");
            }
        }
        assert_eq!(reference.holds(), held.keys().copied().collect::<Vec<_>>(), "seed {seed}");
    }
    assert_eq!(answered.len(), Kind::ALL.len(), "a kind was never answered: {answered:?}");
    for refusal in [
        Refusal::NoWrite,
        Refusal::WriteOpen,
        Refusal::NoSuchMark,
        Refusal::NoSuchHold,
        Refusal::NoSuchTree,
        Refusal::TreeThere,
        Refusal::FieldUnsound,
        Refusal::ValueLacksField,
        Refusal::NoSuchSummary,
    ] {
        assert!(refused.iter().any(|(_, was)| *was == refusal), "{refusal:?} was never given");
    }
}

#[test]
fn every_kind_is_listed_once_and_a_read_is_what_is_given_somewhere_to_read() {
    let mut kinds = Kind::ALL.to_vec();
    kinds.sort();
    kinds.dedup();
    assert_eq!(kinds.len(), Kind::ALL.len());
    assert_eq!(kinds, Kind::ALL.to_vec(), "they are listed in the order they are declared");
    let mut drawn = Drawn(7);
    for _ in 0..2000 {
        let op = drawn.op(3);
        let said = format!("{op:?}");
        let given_somewhere_to_read = ["at: Writing", "at: Newest", "at: Held("].iter().any(|at| said.contains(at));
        assert_eq!(op.kind().reads(), given_somewhere_to_read, "{op:?}");
    }
}

/// Commits 1, 2 and 3, each putting its own key, with commit 1 acknowledged durable.
fn three_commits_one_acknowledged() -> Reference {
    let mut reference = fresh();
    for (number, key) in [(1, b"a"), (2, b"b"), (3, b"c")] {
        assert_eq!(reference.ask(&Op::Begin), Answer::Done);
        assert_eq!(reference.ask(&put(key, b"v")), Answer::Was(false));
        assert_eq!(reference.ask(&Op::Commit), Answer::Committed(number));
    }
    reference.acknowledged(1);
    reference
}

/// A crash may take every commit after the newest acknowledged durable and no more, and leaves the state of one
/// commit whole: each of those, and only those.
#[test]
fn a_crash_may_open_to_any_commit_from_the_newest_acknowledged_on() {
    let reference = three_commits_one_acknowledged();
    assert_eq!(reference.durable(), 1);
    assert_eq!(reference.may_open_to(), 1..=3);
    let keys = |number| {
        let state = reference.state(number).expect("a commit a crash may open to");
        state.iter().flat_map(|(_, _, rows)| rows.iter().map(|(key, _)| key.clone())).collect::<Vec<_>>()
    };
    assert_eq!(keys(1), vec![b"a".to_vec()]);
    assert_eq!(keys(2), vec![b"a".to_vec(), b"b".to_vec()]);
    assert_eq!(keys(3), vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    assert!(reference.state(0).is_none(), "before the acknowledged commit is no state a crash may open to");
    assert_eq!(fresh().state(0).map(|state| state.len()), Some(0), "the empty database is a commit too");
}

/// Recovered to a commit, the reference is as that commit left it: what came after it is gone, the next commit
/// takes the number after it, every hold and write went with the processes that had them, and a later crash
/// can open to nothing before it.
#[test]
fn a_recovery_goes_on_from_the_commit_it_opened_to() {
    let mut reference = three_commits_one_acknowledged();
    let handle = match reference.ask(&Op::Hold) {
        Answer::Held(handle) => handle,
        other => panic!("{other:?}"),
    };
    assert_eq!(reference.ask(&Op::Begin), Answer::Done);
    reference.recovered_to(2);
    assert_eq!(reference.newest(), 2);
    assert_eq!(reference.ask(&get(At::Newest, b"c")), Answer::Value(None));
    assert_eq!(reference.ask(&get(At::Newest, b"b")), Answer::Value(Some(b"v".to_vec())));
    assert_eq!(reference.ask(&get(At::Held(handle), b"a")), Answer::Refused(Refusal::NoSuchHold));
    assert_eq!(reference.ask(&Op::Commit), Answer::Refused(Refusal::NoWrite));
    assert_eq!(reference.ask(&Op::Begin), Answer::Done);
    assert_eq!(reference.ask(&Op::Commit), Answer::Committed(3));
    // The recovery made nothing durable: a crash may still go back to the acknowledged commit, and no further.
    assert_eq!(reference.may_open_to(), 1..=3);
    assert!(reference.state(1).is_some() && reference.state(0).is_none());
    assert_eq!(reference.state(3).map(|state| state[0].2.len()), Some(2), "the new commit 3 is not the lost one");
    // Once the kernel says commit 2 is durable, or a loss of power showed it on the medium, nothing before it.
    reference.acknowledged(2);
    assert_eq!(reference.may_open_to(), 2..=3);
    assert!(reference.state(1).is_none());
}

/// A recovery that read the page cache opened to commits no sync covered; a loss of power after it may take the
/// database back below them, to the acknowledged commit, and that is a crash the contract allows.
#[test]
fn a_crash_after_a_recovery_from_the_page_cache_may_go_back_to_the_acknowledged_commit() {
    let mut reference = three_commits_one_acknowledged();
    reference.recovered_to(3);
    reference.recovered_to(1);
    assert_eq!(reference.newest(), 1);
    assert_eq!(reference.ask(&get(At::Newest, b"b")), Answer::Value(None));
}

#[test]
#[should_panic(expected = "outside")]
fn a_recovery_to_a_commit_before_the_newest_acknowledged_is_refused() {
    three_commits_one_acknowledged().recovered_to(0);
}

#[test]
#[should_panic(expected = "the newest is")]
fn a_commit_not_yet_made_cannot_be_acknowledged() {
    three_commits_one_acknowledged().acknowledged(4);
}
