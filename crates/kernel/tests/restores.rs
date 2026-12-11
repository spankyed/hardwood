//! Trees built aside inside the write that plants them (`docs/plan.md`, A restore of many trees): their extents taken
//! as the write's own and leased by nothing, each synced and read back, and planted in its one commit; what it took and
//! planted none of free once it ends; a plant of them once, and by that write; a failed sync, its own or another's
//! while it held its turn, ending the session before its record; and a dead writer's plant mended with what it names
//! held out.

use crate::chain;
use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System as _;
use hardwood_kernel::tree::{self, At, Db, LOAD_EXTENT, Layout, Planted};
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;
type Extent = (u64, u64);

fn made(machine: &Machine) -> Hold<Process> {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| db.put(b"other", b"k", b"v").map(|_| ())).expect("it is committed");
    hold
}

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins")
}

/// `count` rows, with values of 1 to 60 bytes: about 40 bytes a row.
fn rows(seed: u64, count: u64) -> Rows {
    (0..count)
        .map(|n| (format!("key/{n:08}").into_bytes(), vec![(seed + n) as u8; 1 + (n * 7 + seed) as usize % 60]))
        .collect()
}

/// `rows` built aside inside the write `db` has open, sealed: synced and read back.
fn loaded<F: hardwood_kernel::system::File>(db: &mut Db<F>, rows: &Rows) -> Result<Option<Planted>, tree::Error> {
    let mut load = db.load_inside(Layout::default())?;
    for (key, value) in rows {
        db.load_row(&mut load, key, value)?;
    }
    db.loaded(&mut load)
}

fn read<S: hardwood_kernel::system::System>(hold: &mut Hold<S>, tree: &[u8]) -> Option<Rows> {
    hold.catch_up().expect("it follows");
    if !hold.tree().trees(At::Newest).expect("they are read").iter().any(|name| name == tree) {
        return None;
    }
    let all = (Bound::Unbounded, Bound::Unbounded);
    Some(hold.tree().scan(At::Newest, tree, &all, false, usize::MAX).expect("it is read").into_iter().collect())
}

fn free(hold: &mut Hold<Process>) -> Vec<Extent> {
    hold.catch_up().expect("it follows");
    hold.tree().space().free_and_out()
}

fn is_free(free: &[Extent], (first, pages): Extent) -> bool {
    (first..first + pages).all(|page| free.iter().any(|(at, held)| (*at..at + held).contains(&page)))
}

fn none_free(free: &[Extent], (first, pages): Extent) -> bool {
    free.iter().all(|(at, held)| first + pages <= *at || at + held <= first)
}

/// Every process gone, and the locks they held let go.
fn all_die(machine: &Machine) {
    for number in machine.process().others().expect("they are listed") {
        machine.kill(number);
    }
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

/// A write that takes a tree away and plants three in their places, one of several extents, built inside it: no lease
/// is taken, each extent it took is of [`LOAD_EXTENT`] pages or more, and the trees are read as they were given by
/// another process, and once every process died and the journal was replayed.
#[test]
fn a_write_plants_trees_it_built_inside_it_with_no_lease() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut two = joined(&machine);
    one.transact(|db| db.put(b"t0", b"old", b"row").map(|_| ())).expect("it is committed");
    let trees: Vec<Rows> = [(1, 1), (2, 3000), (3, 60_000)].iter().map(|&(seed, count)| rows(seed, count)).collect();
    let mut taken = Vec::new();
    one.transact(|db| {
        db.drop_tree(b"t0")?;
        for (n, rows) in trees.iter().enumerate() {
            let planted = loaded(db, rows)?.expect("it has rows");
            db.plant(&[b't', b'0' + n as u8], &planted)?;
        }
        taken = db.taken().to_vec();
        Ok(())
    })
    .expect("it is committed");
    assert_eq!(one.lock_file().leases().count(), 0);
    assert!(taken.len() > 3 && taken.iter().all(|(_, pages)| *pages >= LOAD_EXTENT), "{taken:?}");
    for (n, rows) in trees.iter().enumerate() {
        assert!(read(&mut two, &[b't', b'0' + n as u8]).as_ref() == Some(rows), "{n}: read by another");
    }
    two.tree().verify(Seq::NONE).expect("it is what it says");
    drop((one, two));
    all_die(&machine);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it is replayed");
    for (n, rows) in trees.iter().enumerate() {
        assert!(read(&mut again, &[b't', b'0' + n as u8]).as_ref() == Some(rows), "{n}: replayed");
    }
}

/// What a write took for its loads is free once it ends, but for what a plant it commits names: whether it plants one
/// of two, plants both and rolls back to before the second, or is given up. The commit's account of its own space,
/// written last, may lie in it.
#[test]
fn what_a_write_took_for_its_loads_and_planted_none_of_is_free_once_it_ends() {
    for how in 0..3 {
        let machine = Machine::new();
        let mut one = made(&machine);
        let (mut taken, mut named) = (Vec::new(), Vec::<Extent>::new());
        let ended = one.transact(|db| {
            let kept = loaded(db, &rows(4, 20_000))?.expect("it has rows");
            db.plant(b"t", &kept)?;
            named = kept.extents().collect();
            let mark = db.savepoint()?;
            let unplanted = loaded(db, &rows(5, 20_000))?.expect("it has rows");
            if how == 1 {
                db.plant(b"u", &unplanted)?;
                db.rollback(mark)?;
            }
            taken = db.taken().to_vec();
            if how == 2 { Err(tree::Error::NoWrite) } else { Ok(()) }
        });
        assert_eq!(ended.is_ok(), how != 2, "{how}");
        if how == 2 {
            named.clear();
        }
        let free = free(&mut one);
        let space = one.tree().space_of(At::Newest).expect("it is there").expect("it has one");
        let file = machine.bytes(Name::Data).expect("it is there");
        named.extend(chain::pages(&file, space, u64::from(PAGE)).into_iter().map(|(page, _)| (page, 1)));
        assert!(named.iter().all(|extent| none_free(&free, *extent)), "{how}: what it planted is the tree's");
        let pages = taken.iter().flat_map(|&(first, pages)| first..first + pages);
        let rest: Vec<u64> = pages.filter(|page| !named.iter().any(|(at, n)| (*at..at + n).contains(page))).collect();
        let held: Vec<&u64> = rest.iter().filter(|page| !is_free(&free, (**page, 1))).collect();
        assert!(held.is_empty() && rest.len() > LOAD_EXTENT as usize, "{how}: {held:?} of {} not free", rest.len());
        assert_eq!(read(&mut one, b"u"), None, "{how}");
        assert_eq!(read(&mut one, b"t").is_some(), how != 2, "{how}");
    }
}

/// A load built inside a write is planted once, and by that write: planted twice in it, or by a write after it, the
/// commit is refused and nothing of it is made.
#[test]
fn a_load_inside_a_write_is_planted_once_and_by_that_write() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let rows = rows(6, 3000);
    let twice = one.transact(|db| {
        let planted = loaded(db, &rows)?.expect("it has rows");
        db.plant(b"t", &planted)?;
        db.plant(b"u", &planted)
    });
    assert_eq!(twice, Err(Error::NotLeased), "twice in one write");
    let mut kept = None;
    one.transact(|db| {
        kept = loaded(db, &rows)?;
        Ok(())
    })
    .expect("it is committed");
    let later = one.transact(|db| db.plant(b"t", kept.as_ref().expect("it has rows")));
    assert_eq!(later, Err(Error::NotLeased), "by a write after it");
    assert_eq!((read(&mut one, b"t"), read(&mut one, b"u")), (None, None));
}

/// A sync of what a load inside a write filled that fails ends the session: the write is refused as poisoned, whatever
/// it answers, and nothing of it is committed; and so it is if the write then unwinds.
#[test]
fn a_sync_that_fails_under_a_load_inside_a_write_poisons_the_session() {
    let machine = Machine::new();
    let mut one = made(&machine);
    machine.refuse_next_sync(Name::Data);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        one.transact(|db| -> Result<(), tree::Error> {
            let sealed = loaded(db, &rows(7, 3000));
            panic!("unwinding after {sealed:?}");
        })
    }));
    assert!(unwound.is_err());
    assert!(one.lock_file().generation().poisoned, "unwound");
    for answered in [false, true] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let committed = one.lock_file().committed();
        machine.refuse_next_sync(Name::Data);
        let said = one.transact(|db| {
            let sealed = loaded(db, &rows(7, 3000));
            assert!(matches!(sealed, Err(tree::Error::Store(_))), "{sealed:?}");
            if answered { Ok(()) } else { sealed.map(|_| ()) }
        });
        assert_eq!(said, Err(Error::Poisoned), "answered {answered}");
        assert!(one.lock_file().generation().poisoned, "answered {answered}");
        assert_eq!(one.lock_file().committed(), committed, "answered {answered}");
    }
}

/// Another process's sync that failed while a write held its turn, after the write's own loads were synced and read
/// back: the write looks at the flag again before its first record, and is refused with nothing appended.
#[test]
fn a_write_looks_at_the_flag_again_before_its_first_record() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let two = joined(&machine);
    let (committed, tail) = (one.lock_file().committed(), one.journal().tail());
    let said = one.transact(|db| {
        let planted = loaded(db, &rows(8, 3000))?.expect("it has rows");
        db.plant(b"t", &planted)?;
        two.lock_file().poison();
        Ok(())
    });
    assert_eq!(said, Err(Error::Poisoned));
    assert_eq!((one.lock_file().committed(), one.journal().tail()), (committed, tail));
}

/// A write that loads a tree inside it, past the end of the file, plants it and puts rows beside it, and dies at each of
/// its calls in turn. Where its commit record is whole, the next writer mends it, holding out what its plant names,
/// which no lease spares: the tree is read as it was given, and every page is what its parent says.
#[test]
fn a_mend_holds_out_what_a_dead_writer_s_plant_names() {
    let rows = rows(9, 3000);
    let mut mended = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut one = made(&machine);
        let given = rows.clone();
        let part: Part = Box::new(move |process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.transact(|db| {
                let planted = loaded(db, &given)?.expect("it has rows");
                db.plant(b"t", &planted)?;
                (0..400_u32).try_for_each(|n| db.put(b"beside", &n.to_be_bytes(), &[3; 200]).map(|_| ()))
            })
            .expect("it is committed");
        });
        let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        if !matches!(outcome.ended.values().next(), Some(Ended::Died(_))) {
            break;
        }
        let before = one.lock_file().committed();
        for (held, of) in machine.held_by_the_dead() {
            machine.let_go(held, of);
        }
        one.catch_up().expect("it mends");
        if one.lock_file().committed() == before {
            continue;
        }
        assert!(read(&mut one, b"t").as_ref() == Some(&rows), "dying at call {call}");
        one.tree().verify(Seq::NONE).expect("it is what it says");
        mended += 1;
    }
    assert!(mended > 10, "{mended}");
}

/// Trees loaded inside the write that plants them are on the medium before its record: committed and made durable,
/// then the power cut, leaving of each file any of what a crash may, each tree is read back whole once the database
/// is opened.
#[test]
fn trees_loaded_inside_a_write_are_on_the_medium_before_its_record() {
    let trees: Vec<Rows> = [(10, 3000), (11, 20_000)].iter().map(|&(seed, count)| rows(seed, count)).collect();
    for seed in 0..8 {
        let machine = Machine::new();
        let mut one = made(&machine);
        one.transact(|db| {
            for (n, rows) in trees.iter().enumerate() {
                let planted = loaded(db, rows)?.expect("it has rows");
                db.plant(&[b't', b'0' + n as u8], &planted)?;
            }
            Ok(())
        })
        .expect("it is committed");
        one.sync().expect("it is durable");
        drop(one);
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        for (n, rows) in trees.iter().enumerate() {
            assert!(read(&mut opened, &[b't', b'0' + n as u8]).as_ref() == Some(rows), "seed {seed}: {n}");
        }
        opened.tree().verify(Seq::NONE).expect("it is what it says");
    }
}

/// A value too long for a record, put in the midst of a load inside the same write, lies in the room the write takes
/// between the load's extents, the first of which ends where the value begins: one that ends where another begins is
/// not over it, and the tree and the value are both kept.
#[test]
fn a_value_put_between_a_load_s_extents_is_kept_with_the_tree() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let all = rows(1, 40_000);
    let long = vec![7; 3 << 19];
    let (mut planted, mut taken) = (Vec::<Extent>::new(), Vec::new());
    one.transact(|db| {
        let mut load = db.load_inside(Layout::default())?;
        for (n, (key, value)) in all.iter().enumerate() {
            if n == 5_000 {
                db.put(b"other", b"long", &long)?;
            }
            db.load_row(&mut load, key, value)?;
        }
        let tree = db.loaded(&mut load)?.expect("rows were loaded");
        db.plant(b"loaded", &tree)?;
        (planted, taken) = (tree.extents().collect(), db.taken().to_vec());
        Ok(())
    })
    .expect("the tree and the value are both kept");
    let pages = (long.len() as u64).div_ceil(u64::from(PAGE));
    let value = taken.iter().find(|(_, held)| *held == pages).expect("the value has room of its own");
    assert!(planted.iter().any(|(at, held)| at + held == value.0), "{planted:?} {taken:?}");
    assert_eq!(read(&mut one, b"loaded"), Some(all));
    assert_eq!(one.tree().get(At::Newest, b"other", b"long").expect("it is read"), Some(long));
}
