//! A tree built aside from rows given in order, into extents leased as it grows, and planted by a commit whose record
//! names its root and its extents: read as its rows by another process, after a replay and once opened again; its
//! leases ended by the commit that plants it, and what it filled the tree's; and nothing of it left behind once it is
//! changed, taken away or let go.

use crate::chain;

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_format::journal::{Kind, Op};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Loading};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tracked::Ranges;
use hardwood_kernel::tree::{self, At, Layout, Planted};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u64 = 4096;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn made(machine: &Machine) -> Hold<Process> {
    Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made")
}

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins")
}

fn closed(machine: &Machine, hold: Hold<Process>) {
    let mut hold = hold;
    let me = hold.system().me();
    drop(hold);
    machine.kill(me);
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

/// Bytes no other `n` has.
fn bytes(n: u64, len: usize) -> Vec<u8> {
    let mut x = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[3]
        })
        .collect()
}

/// `rows` rows, one in `long` of them with a value in pages of its own and one in `long` with a key that goes on in
/// pages of its own; and with `long` zero, none.
fn rows(seed: u64, rows: u64, long: u64) -> Rows {
    (0..rows)
        .map(|n| {
            let mut key = format!("key/{n:08}").into_bytes();
            let mut len = 1 + (n * 7 + seed) as usize % 60;
            if long > 0 && n % long == 1 {
                len = 1500 + (n * 997) as usize % 30_000;
            }
            if long > 0 && n % long == 2 {
                key.extend(bytes(seed + n, 600 + (n * 31) as usize % 5000));
            }
            (key, bytes(seed * 1_000_003 + n, len))
        })
        .collect()
}

/// Build `rows` aside, sealed, and how many leases it held.
fn loaded(hold: &mut Hold<Process>, rows: &Rows) -> (Loading, Option<Planted>) {
    let mut loading = hold.begin_load(Layout::default()).expect("the layout is sound");
    for (key, value) in rows {
        hold.load(&mut loading, key, value).expect("it is loaded");
    }
    let planted = hold.loaded(&mut loading).expect("it is sealed");
    (loading, planted)
}

fn plant(hold: &mut Hold<Process>, tree: &[u8], planted: &Planted) -> Result<Seq, Error> {
    hold.transact(|db| db.plant(tree, planted)).map(|(seq, ())| seq)
}

fn read(hold: &mut Hold<Process>, tree: &[u8]) -> Option<Rows> {
    hold.catch_up().expect("it follows");
    if !hold.tree().trees(At::Newest).expect("they are read").iter().any(|name| name == tree) {
        return None;
    }
    let all = (Bound::Unbounded, Bound::Unbounded);
    Some(hold.tree().scan(At::Newest, tree, &all, false, usize::MAX).expect("it is read").into_iter().collect())
}

fn free(hold: &mut Hold<Process>) -> Vec<(u64, u64)> {
    hold.catch_up().expect("it follows");
    hold.tree().space().free_and_out()
}

fn is_free(free: &[(u64, u64)], (first, pages): (u64, u64)) -> bool {
    (first..first + pages).all(|page| free.iter().any(|(at, held)| (*at..at + held).contains(&page)))
}

fn none_free(free: &[(u64, u64)], (first, pages): (u64, u64)) -> bool {
    free.iter().all(|(at, held)| first + pages <= *at || at + held <= first)
}

/// Commits and checkpoints until what was taken away has been read and is free: and then how many pages of the file are
/// not, which are the newest commit's own. The chain the space is said in is as long as what came before made it, and
/// what waits, a chain before one begun again among it, waits for the checkpoint before the newest, which a recovery
/// may start from, to pass it: neither is counted. Nothing waits under a tree taken away.
fn settled(hold: &mut Hold<Process>) -> u64 {
    for round in 0..400_u32 {
        hold.transact(|db| db.put(b"settling", b"k", &round.to_le_bytes()).map(|_| ())).expect("it is committed");
        if round % 8 == 0 {
            hold.checkpoint().expect("a checkpoint");
        }
    }
    hold.transact(|db| db.drop_tree(b"settling").map(|_| ())).expect("it is committed");
    for _ in 0..3 {
        hold.transact(|db| db.maintains()).expect("it is committed");
        hold.checkpoint().expect("a checkpoint");
    }
    let end = hold.tree().store().end();
    let free: u64 = free(hold).iter().map(|(_, pages)| pages).sum();
    let space = hold.tree().space_of(At::Newest).expect("it is there").expect("it has one");
    let file = hold.system().machine().bytes(Name::Data).expect("it is there");
    let chain = chain::pages(&file, space, PAGE).len() as u64;
    assert_eq!(hold.tree().dropped().count(), 0, "a tree taken away is read whole");
    let waiting: u64 = hold.tree().space().queued().map(|(_, (_, pages))| pages).sum();
    end - free - chain - waiting
}

/// How many pages of the file are not free with nothing in it but what `settled` leaves.
fn bare() -> u64 {
    let machine = Machine::new();
    let mut one = made(&machine);
    settled(&mut one)
}

/// One row, many small rows over several levels, and rows of which some keys and values lie in pages of their own: each
/// is planted by a commit whose record names where it lies and holds none of its rows, read as it was given by another
/// process, held to what it says of itself, and there once the database is opened again.
#[test]
fn a_tree_built_aside_and_planted_reads_as_its_rows_and_its_record_names_where_it_lies() {
    for (seed, count, long) in [(1, 1, 0), (2, 40_000, 0), (3, 3000, 9), (4, 300, 2)] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let mut two = joined(&machine);
        one.transact(|db| db.put(b"other", b"k", b"v").map(|_| ())).expect("it is committed");
        let rows = rows(seed, count, long);
        let (loading, planted) = loaded(&mut one, &rows);
        let planted = planted.expect("it has rows");
        assert_eq!(planted.count(), count);
        let leases = loading.into_leases();
        let extents: Vec<(u64, u64)> = planted.extents().collect();
        assert_eq!(extents.len(), leases.len(), "{seed}: an extent of each lease");
        for ((first, _), lease) in extents.iter().zip(&leases) {
            assert_eq!(*first, lease.first().get(), "{seed}: from the first page of its lease");
        }
        let seq = plant(&mut one, b"t", &planted).expect("it is planted");
        assert_eq!(one.lock_file().leases().count(), 0, "{seed}: its leases end with its plant");
        assert!(read(&mut two, b"t") == Some(rows.clone()), "{seed}: read by another");
        assert_eq!(two.tree().count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(count));
        let free = free(&mut two);
        assert!(extents.iter().all(|extent| none_free(&free, *extent)), "{seed}: it is the tree's");
        two.tree().verify(Seq::NONE).expect("it is what it says");
        // Its record names its root and its extents, and none of its rows.
        let mut process = machine.process();
        let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
        let mut reading = journal.read();
        let mut named = None;
        while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
            if matches!(record.kind, Kind::Commit { seq: at, .. } if at == seq) {
                named = record.ops().find_map(|op| match op {
                    Op::Plant { tree: b"t", root, extents } => Some((root.count, extents.iter().count())),
                    _ => None,
                });
                assert!(record.bytes() < 200 + 14 * extents.len(), "{seed}: {} bytes", record.bytes());
            }
        }
        assert_eq!(named, Some((count, extents.len())), "{seed}");
        two.checkpoint().expect("a checkpoint");
        closed(&machine, one);
        closed(&machine, two);
        machine.restart(0);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        assert!(read(&mut again, b"t") == Some(rows), "{seed}: opened again");
    }
}

/// A load leases as it grows, each lease after the first as many pages as it has filled, so that it holds a few leases
/// for each doubling and fills each but the last; and what it leased and did not fill is free once it is planted.
#[test]
fn a_load_leases_as_it_grows_and_what_it_did_not_fill_is_free_once_planted() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let rows = rows(5, 60_000, 0);
    let mut loading = one.begin_load(Layout::default()).expect("the layout is sound");
    let mut most = 0;
    for (key, value) in &rows {
        one.load(&mut loading, key, value).expect("it is loaded");
        most = most.max(one.lock_file().leases().count());
    }
    let planted = one.loaded(&mut loading).expect("it is sealed").expect("it has rows");
    let leases = loading.into_leases();
    let pages: u64 = planted.extents().map(|(_, pages)| pages).sum();
    let leased: u64 = leases.iter().map(|lease| lease.pages()).sum();
    // Sixteen pages at first, and then as many as it has: a lease for each doubling past sixteen, and one more.
    assert!(leases.len() <= 2 + (pages / 16).ilog2() as usize, "{} leases for {pages} pages", leases.len());
    assert_eq!(most, leases.len());
    // Each lease is filled to within a leaf's worth of its end, but the last.
    let extents: Vec<(u64, u64)> = planted.extents().collect();
    for (lease, (_, filled)) in leases.iter().zip(&extents).take(leases.len() - 1) {
        assert!(lease.pages() - filled <= 1, "{filled} of {}", lease.pages());
    }
    assert!(leased - pages <= pages, "{leased} leased for {pages}");
    let last = leases.last().expect("it leased");
    let unfilled = (last.first().get() + planted.extents().last().expect("it lies somewhere").1, 0);
    plant(&mut one, b"t", &planted).expect("it is planted");
    let unfilled = (unfilled.0, last.first().get() + last.pages() - unfilled.0);
    // The commit after writes its own pages in it, at most: a leaf, the catalog's, and its page of the chain.
    one.transact(|db| db.put(b"other", b"k", b"v").map(|_| ())).expect("it is committed");
    let free = free(&mut one);
    let freed = (unfilled.0..unfilled.0 + unfilled.1).filter(|page| is_free(&free, (*page, 1))).count() as u64;
    assert!(freed + 3 >= unfilled.1, "{freed} of {unfilled:?} free");
    assert!(read(&mut one, b"t") == Some(rows));
}

/// A key not past the one given before is refused and nothing of it is taken, and the load goes on.
#[test]
fn a_key_out_of_order_is_refused_and_the_load_goes_on() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut loading = one.begin_load(Layout::default()).expect("the layout is sound");
    one.load(&mut loading, b"b", b"1").expect("it is loaded");
    let refused = |one: &mut Hold<Process>, loading: &mut Loading, key: &[u8]| one.load(loading, key, b"2");
    assert_eq!(refused(&mut one, &mut loading, b"a"), Err(Error::Tree(tree::Error::OutOfOrder)));
    assert_eq!(refused(&mut one, &mut loading, b"b"), Err(Error::Tree(tree::Error::OutOfOrder)));
    one.load(&mut loading, b"c", b"3").expect("it is loaded");
    // Past a leaf written.
    for n in 0..2000_u32 {
        one.load(&mut loading, format!("d{n:05}").as_bytes(), &[7; 40]).expect("it is loaded");
    }
    assert_eq!(refused(&mut one, &mut loading, b"d00000"), Err(Error::Tree(tree::Error::OutOfOrder)));
    let planted = one.loaded(&mut loading).expect("it is sealed").expect("it has rows");
    plant(&mut one, b"t", &planted).expect("it is planted");
    let rows = read(&mut one, b"t").expect("it is there");
    assert_eq!(
        (rows.len(), rows.get(&b"b"[..]), rows.get(&b"c"[..])),
        (2002, Some(&b"1".to_vec()), Some(&b"3".to_vec()))
    );
}

/// A tree is planted where none is, in its place once one there is taken away in the same write, and once: planted again,
/// the commit is refused and the write is as it was.
#[test]
fn a_tree_is_planted_where_none_is_and_once() {
    let machine = Machine::new();
    let mut one = made(&machine);
    one.transact(|db| db.put(b"t", b"old", b"row").map(|_| ())).expect("it is committed");
    let rows = rows(6, 500, 0);
    let (_, planted) = loaded(&mut one, &rows);
    let planted = planted.expect("it has rows");
    assert_eq!(plant(&mut one, b"t", &planted), Err(Error::Tree(tree::Error::TreeThere)));
    one.transact(|db| {
        db.drop_tree(b"t")?;
        db.plant(b"t", &planted)
    })
    .expect("it is planted in its place");
    assert!(read(&mut one, b"t") == Some(rows.clone()));
    assert_eq!(plant(&mut one, b"u", &planted), Err(Error::NotLeased), "again");
    let twice = one.transact(|db| {
        db.drop_tree(b"t")?;
        db.plant(b"t", &planted)?;
        db.plant(b"u", &planted)
    });
    assert_eq!(twice, Err(Error::NotLeased), "twice in one write");
    let (t, u) = (read(&mut one, b"t"), read(&mut one, b"u"));
    assert!(t == Some(rows), "t: {:?} rows", t.map(|rows| rows.len()));
    assert_eq!(u.map(|rows| rows.len()), None, "u");
}

/// A write plants a tree and then changes it, takes it away, gives it another name or swaps it, or lets a load go
/// unplanted: each reads as it should, and once what it stopped using has waited its turn nothing of the file is taken
/// but what an empty database has.
#[test]
fn nothing_of_a_load_is_left_behind_once_it_is_changed_taken_away_or_let_go() {
    let bare = bare();
    for how in 0..6 {
        let machine = Machine::new();
        let mut one = made(&machine);
        let mut rows = rows(7, 4000, 11);
        let (loading, planted) = loaded(&mut one, &rows);
        let planted = planted.expect("it has rows");
        let extents: Vec<(u64, u64)> = planted.extents().collect();
        if how == 5 {
            for lease in loading.into_leases() {
                one.end_lease(lease).expect("it ends");
            }
            assert_eq!(read(&mut one, b"t"), None);
            let free = free(&mut one);
            assert!(extents.iter().all(|extent| is_free(&free, *extent)), "let go, it is free");
            assert_eq!(settled(&mut one), bare);
            continue;
        }
        one.transact(|db| {
            db.plant(b"t", &planted)?;
            match how {
                0 => {
                    for n in (0..4000).step_by(37) {
                        let key = rows.keys().nth(n).expect("it is there").clone();
                        db.put(b"t", &key, b"changed")?;
                    }
                }
                1 => drop(db.delete_range(b"t", &(Bound::Unbounded, Bound::Excluded(b"key/00002000".to_vec())))?),
                2 => drop(db.drop_tree(b"t")?),
                3 => db.rename(b"t", b"u")?,
                _ => {
                    db.put(b"u", b"k", b"v")?;
                    db.swap(b"t", b"u")?;
                }
            }
            Ok(())
        })
        .expect("it is committed");
        match how {
            0 => rows.iter_mut().step_by(37).for_each(|(_, value)| *value = b"changed".to_vec()),
            1 => rows.retain(|key, _| key.as_slice() >= &b"key/00002000"[..]),
            _ => {}
        }
        let (named, held) = match how {
            2 => (&b"t"[..], None),
            3 | 4 => (&b"u"[..], Some(rows.clone())),
            _ => (&b"t"[..], Some(rows.clone())),
        };
        let read = read(&mut one, named);
        assert!(read == held, "{how}: {:?} rows of {:?}", read.map(|rows| rows.len()), held.map(|rows| rows.len()));
        one.tree().verify(Seq::NONE).expect("it is what it says");
        one.transact(|db| {
            db.drop_tree(b"t")?;
            db.drop_tree(b"u").map(|_| ())
        })
        .expect("it is committed");
        assert_eq!(settled(&mut one), bare, "{how}");
    }
}

/// Trees are planted into what was free and past the end, with commits before and after each that take pages; every
/// process dies and the journal is replayed. A commit replayed before a plant is given none of what it names.
#[test]
fn a_replay_gives_no_commit_what_a_plant_ahead_names() {
    for power in [false, true] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let put = |one: &mut Hold<Process>, n: u8, with: u8| {
            one.transact(|db| db.put(b"p", &[n], &vec![with; 900]).map(|_| ())).expect("it is committed");
        };
        for n in 0..60 {
            put(&mut one, n, 1);
        }
        one.checkpoint().expect("a checkpoint");
        for n in 0..60 {
            put(&mut one, n, 2);
        }
        for round in 0..2 {
            put(&mut one, 70 + round, 2);
            one.checkpoint().expect("a checkpoint");
        }
        let (mut planted, mut low) = (Vec::new(), 0);
        for round in 0..5_u8 {
            one.catch_up().expect("it follows");
            let end = one.tree().store().end();
            let rows = rows(10 + u64::from(round), 200 + u64::from(round) * 900, 5);
            let (_, tree) = loaded(&mut one, &rows);
            let tree = tree.expect("it has rows");
            low += usize::from(tree.extents().any(|(first, _)| first < end));
            for n in 0..20 {
                put(&mut one, n, 3 + round);
            }
            plant(&mut one, &[b't', round], &tree).expect("it is planted");
            for n in 20..40 {
                put(&mut one, n, 3 + round);
            }
            planted.push((rows, tree.extents().collect::<Vec<_>>()));
        }
        one.sync().expect("it is synced");
        closed(&machine, one);
        if power {
            machine.restart(1);
        }
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it is replayed");
        for (round, (rows, extents)) in planted.into_iter().enumerate() {
            assert!(read(&mut again, &[b't', round as u8]) == Some(rows), "power {power}, {round}");
            let free = free(&mut again);
            assert!(extents.iter().all(|extent| none_free(&free, *extent)), "power {power}, {round}");
        }
        again.tree().verify(Seq::NONE).expect("it is what it says");
        assert!(low > 0 && low < 5, "{low} planted where it was free, of 5");
    }
}

/// What a commit planted has changed since every commit before it, over all its range, though its pages are stamped
/// before it; and not since the commit that planted it.
#[test]
fn a_tree_planted_has_changed_since_every_commit_before_its_plant() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let before = one.transact(|db| db.put(b"other", b"k", b"v").map(|_| ())).expect("it is committed").0;
    let rows = rows(8, 3000, 0);
    let (_, planted) = loaded(&mut one, &rows);
    let planted = planted.expect("it has rows");
    let after_load = one.transact(|db| db.put(b"other", b"k", b"w").map(|_| ())).expect("it is committed").0;
    let all = (Bound::Unbounded, Bound::Unbounded);
    let (seq, within) = one
        .transact(|db| {
            db.plant(b"t", &planted)?;
            db.changed_since(At::Writing, b"t", &all, after_load)
        })
        .expect("it is planted");
    assert!(within, "in the write that plants it");
    let tree = one.tree();
    let ranges = [
        (Bound::Unbounded, Bound::Unbounded),
        (Bound::Included(b"key/00001000".to_vec()), Bound::Excluded(b"key/00001001".to_vec())),
    ];
    for range in &ranges {
        for since in [before, after_load] {
            assert_eq!(tree.changed_since(At::Newest, b"t", range, since), Ok(true), "{range:?} since {since:?}");
        }
        assert_eq!(tree.changed_since(At::Newest, b"t", range, seq), Ok(false), "{range:?}");
    }
}

/// The commit that plants a tree says it changed every key of it and its name: a watch of any of it, or of the name
/// where there was no tree, is stale.
#[test]
fn the_commit_that_plants_a_tree_says_it_changed_all_of_it_and_its_name() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let before = one.transact(|db| db.put(b"other", b"k", b"v").map(|_| ())).expect("it is committed").0;
    let (_, planted) = loaded(&mut one, &rows(9, 500, 0));
    let seq = plant(&mut one, b"t", &planted.expect("it has rows")).expect("it is planted");
    let changes = one.changes(before).expect("they are read").expect("the journal holds them");
    assert_eq!(changes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [seq]);
    let (mut name, mut key, mut other) = (Ranges::new(), Ranges::new(), Ranges::new());
    name.name(b"t");
    key.key(b"t", b"any key at all");
    other.key(b"other", b"k");
    let said = &changes[0].1;
    assert!(said.meets(&name) && said.meets(&key), "{said:?}");
    assert!(!said.meets(&other), "{said:?}");
}

/// A load begun in a database no commit has been made in is planted by its first commit.
#[test]
fn a_load_begun_before_any_commit_is_planted_by_the_first() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let rows = rows(10, 700, 0);
    let (_, planted) = loaded(&mut one, &rows);
    plant(&mut one, b"t", &planted.expect("it has rows")).expect("it is planted");
    assert!(read(&mut one, b"t") == Some(rows));
}

/// A load whose pages are not what it wrote by the time it is sealed is refused its seal, and its leases go with it.
#[test]
fn a_load_whose_pages_are_not_what_it_wrote_is_refused_its_seal() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut loading = one.begin_load(Layout::default()).expect("the layout is sound");
    for (key, value) in &rows(11, 3000, 0) {
        one.load(&mut loading, key, value).expect("it is loaded");
    }
    // The first page it filled, written over behind its back.
    let (_, _, (first, _)) = one.lock_file().leases().next().expect("it leased");
    let mut data = machine.process().data().expect("it is there");
    data.write(first * PAGE + 100, &[0xEE; 64]).expect("it is written");
    assert!(one.loaded(&mut loading).is_err());
}

/// A load whose seal's sync fails ends the session, as any failed sync of the data file does.
#[test]
fn a_load_whose_sync_fails_poisons_the_session() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut loading = one.begin_load(Layout::default()).expect("the layout is sound");
    for (key, value) in &rows(11, 300, 0) {
        one.load(&mut loading, key, value).expect("it is loaded");
    }
    machine.refuse_next_sync(Name::Data);
    assert_eq!(one.loaded(&mut loading), Err(Error::Poisoned));
    assert!(one.lock_file().generation().poisoned);
}
