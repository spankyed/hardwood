//! A value too long for a cell stays where it lies until it is itself put again: what is changed beside it neither reads
//! nor writes it, and what it lies in is freed when it goes and not before.

use std::ops::Bound;

use hardwood_format::catalog::{Field, Layout};
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{At, Db, Error, LIFTED, lift};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn made() -> Db<Sim> {
    Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database")
}

/// A big value, of bytes no other has.
fn big(n: u8, len: usize) -> Vec<u8> {
    (0..len).map(|at| (at / 251) as u8 ^ (at % 251) as u8 ^ n.wrapping_mul(37)).collect()
}

/// Every page of the file a value begins at.
fn lies_at(db: &Db<Sim>, value: &[u8]) -> Vec<usize> {
    let bytes = db.store().file().bytes();
    (0..bytes.len() / PAGE).filter(|page| bytes[page * PAGE..].starts_with(value)).collect()
}

fn commit(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) {
    db.begin().expect("no write is open");
    write(db);
    db.commit().expect("it is committed");
}

fn put(db: &mut Db<Sim>, key: &[u8], value: &[u8]) {
    db.put(b"t", key, value).expect("a write is open");
}

fn sum(db: &mut Db<Sim>) -> u128 {
    let rows = db.scan(At::Newest, b"t", &ALL, false, usize::MAX).expect("it is read");
    rows.iter().fold(0, |sum, (key, value)| sum.wrapping_add(lift(key, value)))
}

/// Rows are put, changed and deleted around big values, in leaves that split and are joined, in commits and in writes that
/// spill and are gone back on: each lies where it lay, once, and reads as it did, and the tree's hash is the rows'.
#[test]
fn what_is_changed_beside_a_big_value_leaves_it_where_it_lies() {
    for bound in [None, Some(4)] {
        let mut db = made();
        if let Some(bound) = bound {
            db.set_bound(bound);
        }
        let sizes = [LIFTED + 1, 4096, 9_000, 40_000];
        commit(&mut db, |db| {
            for (n, size) in sizes.into_iter().enumerate() {
                put(db, &[b'm', n as u8], &big(n as u8, size));
            }
            put(db, b"a", &vec![1; LIFTED]);
        });
        let lay: Vec<Vec<usize>> = (0..4).map(|n| lies_at(&db, &big(n as u8, sizes[n]))).collect();
        assert!(lay.iter().all(|at| at.len() == 1), "{lay:?}");
        for round in 0..40_u8 {
            commit(&mut db, |db| {
                for n in 0..30_u8 {
                    put(db, &[b'k' + n % 5, round, n], &vec![round; 10 + usize::from(n) * 20]);
                }
                let mark = db.savepoint().expect("a write is open");
                put(db, &[b'm', 1], b"gone back on");
                db.delete(b"t", &[b'm', 2]).expect("a write is open");
                db.rollback(mark).expect("it is there");
                if round % 3 == 2 {
                    let range = (Bound::Included(vec![b'k']), Bound::Excluded(vec![b'm', 0]));
                    db.delete_range(b"t", &range).expect("a write is open");
                    db.delete_range(b"t", &(Bound::Excluded(vec![b'm', 9]), Bound::Unbounded))
                        .expect("a write is open");
                }
            });
            for (n, size) in sizes.into_iter().enumerate() {
                let value = big(n as u8, size);
                assert_eq!(lies_at(&db, &value), lay[n], "round {round}, bound {bound:?}");
                assert_eq!(db.get(At::Newest, b"t", &[b'm', n as u8]).expect("it is read"), Some(value));
            }
            assert_eq!(db.content_hash(At::Newest, b"t").expect("it is read"), sum(&mut db), "round {round}");
        }
        // A commit given up leaves them too.
        db.begin().expect("no write is open");
        put(&mut db, &[b'm', 0], &big(9, 9_000));
        db.abort().expect("a write is open");
        assert_eq!(lies_at(&db, &big(0, sizes[0])), lay[0]);
    }
}

/// What a big value lies in is free once it is put again, or taken away, and what is beside it keeps its own.
#[test]
fn what_a_big_value_lay_in_is_free_once_it_goes() {
    let mut db = made();
    commit(&mut db, |db| {
        put(db, b"a", &big(1, 40_960));
        put(db, b"b", &big(2, 40_960));
        put(db, b"c", b"small");
    });
    let kept = lies_at(&db, &big(1, 40_960));
    for goes in 0..3 {
        // Where it lies of the places its bytes are: the one that is not free.
        let free = |db: &Db<Sim>, page: usize| {
            db.space().free().any(|(first, pages)| (first..first + pages).contains(&(page as u64)))
        };
        let of = lies_at(&db, &big(2, 40_960)).into_iter().find(|at| !free(&db, *at)).expect("it lies somewhere");
        assert!((0..10).all(|page| !free(&db, of + page)));
        commit(&mut db, |db| match goes {
            0 => put(db, b"b", &big(2, 40_960)),
            1 => put(db, b"b", b"short"),
            _ => {
                db.delete(b"t", b"b").expect("a write is open");
            }
        });
        // Nothing holds the commit before: the commit after it frees what it read.
        commit(&mut db, |db| put(db, b"c", b"else"));
        // That commit takes some pages of it, at most, for what it writes.
        assert!((0..10).filter(|page| free(&db, of + page)).count() > 5, "goes {goes}");
        assert_eq!(lies_at(&db, &big(1, 40_960)), kept);
        assert!(!free(&db, kept[0]));
        assert_eq!(db.get(At::Newest, b"t", b"a").expect("it is read"), Some(big(1, 40_960)));
        if goes == 1 {
            commit(&mut db, |db| put(db, b"b", &big(2, 40_960)));
        }
    }
}

/// A big value that is not what its cell says is met by whoever asks for it, and by nobody else: what is beside it is read
/// and written, and it is carried on as it is.
#[test]
fn a_damaged_big_value_is_met_by_who_reads_it() {
    let mut db = made();
    commit(&mut db, |db| {
        put(db, b"a", b"small");
        put(db, b"b", &big(2, 9_000));
        put(db, b"c", b"else");
    });
    let at = lies_at(&db, &big(2, 9_000))[0] as u64 * PAGE as u64 + 5_000;
    let file = db.store().file().clone();
    let mut was = [0];
    file.copy_out(at, &mut was).expect("it is read");
    db.store_mut().file_mut().write(at, &[was[0] ^ 1]).expect("it is written");
    for round in 0..3_u8 {
        assert!(matches!(db.get(At::Newest, b"t", b"b"), Err(Error::NotTheTree(_))));
        assert!(db.scan(At::Newest, b"t", &ALL, false, usize::MAX).is_err());
        assert_eq!(db.get(At::Newest, b"t", b"c").expect("it is read").map(|value| value.len()), Some(4));
        commit(&mut db, |db| put(db, b"c", &[round; 4]));
        assert_eq!(db.count(At::Newest, b"t", &ALL).expect("it is read"), 3);
    }
    // Put again, it is whole.
    commit(&mut db, |db| put(db, b"b", &big(3, 9_000)));
    assert_eq!(db.get(At::Newest, b"t", b"b").expect("it is read"), Some(big(3, 9_000)));
}

/// A value whose cell says it lies past what the file has given out is refused as its leaf is read, whoever of it is asked
/// for: what is carried on is taken on no page's word.
#[test]
fn a_value_that_is_not_in_the_file_is_refused_with_its_leaf() {
    let mut db = made();
    // Pages low in the file, free again, for everything but the value.
    commit(&mut db, |db| (0..60_u8).for_each(|n| put(db, &[n], &[n; 1000])));
    commit(&mut db, |db| {
        db.delete_range(b"t", &ALL).expect("a write is open");
    });
    for n in 0..3 {
        commit(&mut db, |db| put(db, b"c", &[n; 10]));
    }
    commit(&mut db, |db| {
        put(db, b"a", b"small");
        put(db, b"b", &big(2, 400_000));
        db.put(b"u", b"a", b"beside").expect("a write is open");
    });
    let (lies, end) = (lies_at(&db, &big(2, 400_000))[0] as u64, db.store().end());
    db.store_mut().given_out(lies + 50).expect("it is there");
    assert_eq!(db.get(At::Newest, b"u", b"a").expect("it is read"), Some(b"beside".to_vec()));
    // The store laid this leaf itself, and so is spared the pass that would refuse it (W26): the value is refused
    // where it is asked for, and the row beside it is read.
    assert!(db.get(At::Newest, b"t", b"b").is_err(), "a value past what the file gave out was read");
    assert_eq!(db.get(At::Newest, b"t", b"a").expect("it is read"), Some(b"small".to_vec()));
    // A write into that leaf does not go on past the value it cannot find: the commit is refused.
    db.begin().expect("no write is open");
    let put = db.put(b"t", b"aa", b"beside it");
    let committed = put.and_then(|_| db.commit());
    assert!(committed.is_err(), "a commit carried on a value past what the file gave out: {committed:?}");
    // Nothing is poisoned by it, as nothing was by the leaf refused whole: a page past what was given out is no
    // damage, and the store reads on.
    assert_eq!(db.get(At::Newest, b"u", b"a").expect("it is read"), Some(b"beside".to_vec()));
    // A store that did not lay the leaf, as one that opens the file is, holds it to its structure: refused whole.
    db.store().forget();
    assert!(db.get(At::Newest, b"t", b"a").is_err());
    db.store_mut().given_out(end).expect("it is there");
    assert_eq!(db.get(At::Newest, b"t", b"a").expect("it is read"), Some(b"small".to_vec()));
}

/// A tree that keeps a summary has the field of a big value in it, whatever is changed beside it.
#[test]
fn a_big_value_is_in_its_tree_s_summary() {
    let mut db = made();
    let field = Field { at: 0, width: 4 };
    commit(&mut db, |db| {
        let layout = Layout { sum: Some(field), ..Layout::default() };
        db.create_tree(b"t", layout).expect("a write is open");
        for n in 1..=3_u32 {
            let mut value = vec![0; 5_000 * n as usize];
            value[..4].copy_from_slice(&n.to_be_bytes());
            put(db, &[n as u8], &value);
        }
    });
    let of = |db: &mut Db<Sim>| db.sum(At::Newest, b"t", &ALL).expect("it is read");
    let before = of(&mut db);
    for n in 10..14_u8 {
        commit(&mut db, |db| put(db, &[n], &[0; 4]));
        assert_eq!(of(&mut db), before);
    }
    commit(&mut db, |db| {
        db.delete(b"t", &[2]).expect("a write is open");
    });
    assert_ne!(of(&mut db), before);
}

/// A long value is lifted by its hash, and is the same row whichever way it is had; and no short one is it.
#[test]
fn a_long_value_is_lifted_by_its_hash() {
    let long = vec![7; LIFTED + 1];
    let hash = hardwood_format::hash::Blake3::of(&long);
    assert_ne!(lift(b"k", &long), lift(b"k", &hash));
    assert_ne!(lift(b"k", &vec![7; LIFTED]), lift(b"k", &long));
    let by = |length: u64, key: &[u8], value: &[u8]| {
        let mut all = hardwood_format::hash::Blake3::new();
        all.update(&length.to_le_bytes());
        all.update(key);
        all.update(value);
        u128::from_le_bytes(all.finish_128())
    };
    assert_eq!(lift(b"k", &long), by(1 | 1 << 63, b"k", &hash));
    assert_eq!(lift(b"k", &long[1..]), by(1, b"k", &long[1..]));
}

/// A commit that links a value and is refused by the system leaves the space as it found it: what it claimed is held out
/// again, and is free once nothing holds it out.
#[test]
fn a_refused_commit_gives_back_what_it_claimed() {
    use hardwood_format::hash::Blake3;
    use hardwood_format::leaf::Spill;
    use hardwood_sim::Refusing;
    let mut refused = 0;
    for seed in 0..200_u64 {
        let mut db = match Db::create(Sim::refusing(Refusing::every_call(seed, 7)), PAGE as u32, WHICH) {
            Ok(db) => db,
            Err(_) => continue,
        };
        for _ in 0..30 {
            db.begin().expect("no write is open");
            let _ = db.put(b"t", b"a", &[1; 100]);
            if db.commit().is_err() {
                db.abort().expect("a write is open");
            }
        }
        let bytes = big(4, 9_000);
        let first = db.leasable(3);
        let extent = (first, 3);
        db.hold_out(&[extent]).expect("no write is open");
        let page = hardwood_format::PageNumber::new(first).expect("a page");
        let spill = Spill { len: 9_000, page, hash: Blake3::of(&bytes), head: false };
        let mut written = false;
        for _ in 0..20 {
            written = written || db.store_mut().write_spilled(page, &bytes).is_ok();
        }
        if !written {
            continue;
        }
        let before = (db.space().free().collect::<Vec<_>>(), db.space().free_and_out());
        db.begin().expect("no write is open");
        if db.link(b"v", b"k", spill).is_err() {
            db.abort().expect("a write is open");
            continue;
        }
        match db.commit() {
            Ok(_) => continue,
            Err(_) => {
                refused += 1;
                db.abort().expect("a write is open");
                assert_eq!((db.space().free().collect::<Vec<_>>(), db.space().free_and_out()), before, "seed {seed}");
                db.hold_out(&[]).expect("no write is open");
                let free: Vec<(u64, u64)> = db.space().free().collect();
                assert!(free.iter().any(|(at, pages)| *at <= first && first + 3 <= at + pages), "seed {seed}");
            }
        }
    }
    assert!(refused > 5, "{refused}");
}
