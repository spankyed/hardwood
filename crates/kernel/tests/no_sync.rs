//! A database made by a system that does not sync, design.md's `test_no_sync`. It says so in its data file's
//! header, and is opened only by another such, as one made to sync is opened only by a system that syncs; an open
//! refused reads the header alone and changes nothing. What its processes commit lasts their death, the machine
//! keeping it, though nothing of it reached the medium.

use hardwood_format::file::Header;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{self, LEAST};
use hardwood_kernel::store;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// A process of `machine` that syncs or does not.
fn process(machine: &Machine, syncs: bool) -> Process {
    let process = machine.process();
    if syncs { process } else { process.without_sync() }
}

/// A database made by a process that syncs as `syncs` says, with a commit, and that process.
fn made(syncs: bool) -> (Machine, Hold<Process>) {
    let machine = Machine::new();
    let mut hold = Hold::make(process(&machine, syncs), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    (machine, hold)
}

/// What the database is on the machine: the bytes of its data file and each journal segment, and the lock file's
/// words. A process's own file is its own, and not the database's.
type Everything = (Vec<(Name, Option<Vec<u8>>)>, Option<Vec<u64>>);

fn everything(machine: &Machine) -> Everything {
    let names = machine.names().into_iter().filter(|name| !matches!(name, Name::Own(_)));
    (names.map(|name| (name, machine.bytes(name))).collect(), machine.shared())
}

#[test]
fn a_database_says_in_its_header_whether_the_system_it_was_made_by_syncs() {
    for syncs in [true, false] {
        let (machine, _hold) = made(syncs);
        let data = machine.bytes(Name::Data).expect("it is there");
        assert_eq!(Header::from_bytes(&data).map(Header::syncs), Ok(syncs));
    }
}

/// Opened or joined by a system that syncs otherwise than its maker's did, each way: refused, and nothing of the
/// database is changed. One that syncs as its maker's did opens it.
#[test]
fn an_open_by_a_system_that_syncs_otherwise_than_the_maker_is_refused_and_changes_nothing() {
    for made_syncs in [true, false] {
        let (machine, _hold) = made(made_syncs);
        let before = everything(&machine);
        let refused = Err(Error::Tree(tree::Error::Store(store::Error::TestNoSync { file_syncs: made_syncs })));
        assert_eq!(Hold::open(process(&machine, !made_syncs), WHICH, LEAST).map(drop), refused, "{made_syncs}");
        assert_eq!(Hold::join(process(&machine, !made_syncs), WHICH, LEAST, 1).map(drop), refused, "{made_syncs}");
        assert_eq!(everything(&machine), before, "{made_syncs}");
        let mut other = Hold::open(process(&machine, made_syncs), WHICH, LEAST).expect("it opens");
        other.catch_up().expect("it follows");
        assert_eq!(other.tree().get(At::Newest, b"t", b"a"), Ok(Some(b"1".to_vec())));
    }
}

/// Its maker dead and every lock let go, an open of the same mode would recover the database: one of the other mode
/// is refused before the recovery, and nothing of the database is changed; one of the same mode recovers it.
#[test]
fn an_open_of_the_other_mode_is_refused_before_it_would_recover() {
    for made_syncs in [true, false] {
        let machine = Machine::new();
        let maker = process(&machine, made_syncs);
        let number = maker.number();
        let mut hold = Hold::make(maker, PAGE, WHICH, LEAST, 1).expect("it is made");
        hold.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        machine.kill(number);
        drop(hold);
        for (lock, process) in machine.held_by_the_dead() {
            machine.let_go(lock, process);
        }
        let before = everything(&machine);
        let refused = Err(Error::Tree(tree::Error::Store(store::Error::TestNoSync { file_syncs: made_syncs })));
        assert_eq!(Hold::open(process(&machine, !made_syncs), WHICH, LEAST).map(drop), refused, "{made_syncs}");
        assert_eq!(everything(&machine), before, "{made_syncs}");
        let mut other = Hold::open(process(&machine, made_syncs), WHICH, LEAST).expect("it recovers");
        other.catch_up().expect("it follows");
        assert_eq!(other.tree().get(At::Newest, b"t", b"a"), Ok(Some(b"1".to_vec())), "{made_syncs}");
    }
}

/// A data file a database was to be made in and has not been, empty or grown and all zeros, holds no header to say
/// how it was made: an open by either system answers as one did before there was a stamp, that there is no
/// database, and not that it syncs otherwise.
#[test]
fn a_database_not_yet_made_is_answered_so_whichever_system_opens_it() {
    for grown in [0, u64::from(PAGE)] {
        let machine = Machine::new();
        machine.process().data().expect("it is made").grow(grown).expect("it grows");
        let opened = |syncs| Hold::open(process(&machine, syncs), WHICH, LEAST).map(drop);
        assert_eq!(opened(true), Err(Error::Journal(journal::Error::NoJournal)), "{grown}");
        assert_eq!(opened(false), opened(true), "{grown}");
    }
}

/// A process that does not sync commits and dies; another such opens the database, recovering it, and finds what
/// was committed, of which nothing reached the medium.
#[test]
fn what_a_process_that_does_not_sync_committed_lasts_its_death() {
    let machine = Machine::new();
    let dies = process(&machine, false);
    let number = dies.number();
    let mut hold = Hold::make(dies, PAGE, WHICH, LEAST, 1).expect("it is made");
    let (seq, ()) = hold.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    hold.sync().expect("it says it synced");
    let journal = Name::Segment(0);
    assert_ne!(machine.synced(journal), machine.bytes(journal), "nothing of the commit is on the medium");
    machine.kill(number);
    drop(hold);
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    let mut next = Hold::open(process(&machine, false), WHICH, LEAST).expect("it opens");
    assert_eq!(next.catch_up(), Ok(seq));
    assert_eq!(next.tree().get(At::Newest, b"t", b"a"), Ok(Some(b"1".to_vec())));
}
