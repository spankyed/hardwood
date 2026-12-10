//! What an open says it restored (`docs/plan.md`, What an open says it restored): the commit its recovery came back
//! to, when it found a write cut short past where reading stopped, and nothing after a clean close whatever came
//! before it. The journal past its tail is zeros wherever no write is cut short: what an open found cut, what a writer
//! that gives up wrote, what a mend writes over and what a session's first write reaches are zeroed, and an open syncs
//! none of it.

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{LEAST, LOOKED_PAST, Place};
use hardwood_kernel::system::{File as _, System as _};
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
/// A value of which five are a transaction of several records, across seals.
const LARGE: usize = 400 << 10;

/// A database of a few commits, a checkpoint among them, so that an open has something to replay.
fn made(machine: &Machine) -> Hold<Process> {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..4 {
        put(&mut hold, n);
        if n == 1 {
            hold.checkpoint().expect("it is taken");
        }
    }
    hold
}

fn put<S: hardwood_kernel::system::System>(hold: &mut Hold<S>, n: u8) -> Seq {
    hold.transact(|db| db.put(b"t", &[n], &[n; 40]).map(|_| ())).expect("it is committed").0
}

/// A transaction of several records: five values of [`LARGE`] bytes.
fn large<S: hardwood_kernel::system::System>(hold: &mut Hold<S>) -> Result<Seq, Error> {
    hold.transact(|db| (0..5u8).try_for_each(|n| db.put(b"large", &[n], &vec![n; LARGE]).map(|_| ())))
        .map(|(seq, ())| seq)
}

/// Whether anything but zeros lies in the journal past `at`: in the rest of its segment, or in a later segment past
/// its header.
fn past(machine: &Machine, at: Place) -> bool {
    machine.names().into_iter().any(|name| match name {
        Name::Segment(number) if number >= at.segment => {
            let from = if number == at.segment { at.at } else { Place::head(number).at };
            let bytes = machine.bytes(name).unwrap_or_default();
            bytes.iter().skip(usize::try_from(from).expect("a place in a segment")).any(|byte| *byte != 0)
        }
        _ => false,
    })
}

/// The tail the copy in use says.
fn tail<S: hardwood_kernel::system::System>(hold: &Hold<S>) -> Place {
    hold.lock_file().words(hold.lock_file().state().in_use).tail
}

/// What is on the medium of every segment.
fn synced(machine: &Machine) -> Vec<(Name, Option<Vec<u8>>)> {
    let segments = machine.names().into_iter().filter(|name| matches!(name, Name::Segment(_)));
    segments.map(|name| (name, machine.synced(name))).collect()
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

/// Another process that dies at its call numbered `call` of [`large`], if it makes that many.
fn dies(machine: &Machine, call: u64) -> bool {
    dies_in(machine, call, |hold| {
        large(hold).expect("it is committed");
    })
}

/// Another process that dies at its call numbered `call` of `write`, if it makes that many.
fn dies_in(machine: &Machine, call: u64, write: fn(&mut Hold<&mut Process>)) -> bool {
    let part: Part = Box::new(move |process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        write(&mut hold);
    });
    let outcome = schedule::run(machine, 1, Deaths::At { nth: 0, call }, vec![part]);
    matches!(outcome.ended.values().next(), Some(Ended::Died(_)))
}

/// A database whose writer died at `call` of a large transaction, the process that made it dying too, and then
/// opened: what was published before the open, whether anything but zeros lay past its tail, and the open. With
/// `synced`, every commit before the writer's is durable, and the open replays none that is not.
fn opened_after_a_death(call: u64, synced: bool) -> Option<(Machine, Seq, bool, Hold<Process>)> {
    let machine = Machine::new();
    let mut maker = made(&machine);
    if synced {
        maker.sync().expect("it is synced");
    }
    if !dies(&machine, call) {
        return None;
    }
    let lock = maker.lock_file();
    let words = lock.words(lock.state().in_use);
    let left = past(&machine, words.tail);
    drop(maker);
    all_die(&machine);
    let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    Some((machine, words.committed, left, opened))
}

/// A writer that dies at each call of a transaction of several records: the open says it restored the commit
/// published before it exactly when the writer left anything past that commit's tail and its own commit was not
/// replayed. Anything else is a write whose commit record made it, or one that wrote nothing.
#[test]
fn an_open_says_it_restored_exactly_when_a_dead_writer_left_part_of_a_transaction() {
    let (mut said, mut not) = (0, 0);
    for call in 0.. {
        let Some((_, published, left, opened)) = opened_after_a_death(call, false) else { break };
        let replayed_its_commit = opened.lock_file().committed() > published;
        let expected = (left && !replayed_its_commit).then_some(published);
        assert_eq!(opened.restored(), expected, "dying at call {call}");
        if expected.is_some() {
            said += 1;
        } else {
            not += 1;
        }
    }
    assert!(said > 3 && not > 3, "{said} said, {not} not");
}

/// The open that says it restored zeros the journal past where it stopped reading, the rest of that segment and
/// every segment after it, and syncs none of it.
#[test]
fn an_open_that_says_it_restored_zeros_past_its_tail_and_syncs_nothing() {
    let mut zeroed = 0;
    for call in 0.. {
        let machine = Machine::new();
        let maker = made(&machine);
        if !dies(&machine, call) {
            break;
        }
        drop(maker);
        all_die(&machine);
        let before = synced(&machine);
        let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        assert_eq!(synced(&machine), before, "dying at call {call}: the open synced");
        assert!(!past(&machine, opened.journal().tail()), "dying at call {call}: left past the tail");
        zeroed += usize::from(opened.restored().is_some());
    }
    assert!(zeroed > 3, "{zeroed}");
}

/// After an open that said it restored, a clean close, and whatever comes next, every process dying or the power
/// going, the next open says nothing: whether the open replayed commits that were not durable, which the close
/// syncs, or only zeroed, which it syncs as well.
#[test]
fn an_open_after_a_clean_close_says_nothing_whatever_came_before() {
    for synced in [false, true] {
        let mut closed = 0;
        'calls: for call in 0.. {
            for power in [None, Some(call), Some(call + 1000)] {
                let Some((machine, _, _, mut opened)) = opened_after_a_death(call, synced) else { break 'calls };
                let was = opened.restored();
                opened.close(false);
                drop(opened);
                match power {
                    Some(seed) => machine.restart(seed),
                    None => all_die(&machine),
                }
                let again = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
                let said = format!("synced {synced}, dying at call {call}, then {power:?}, having said {was:?}");
                assert_eq!(again.restored(), None, "{said}");
                closed += usize::from(was.is_some());
            }
        }
        assert!(closed > 3, "synced {synced}: {closed}");
    }
}

/// After an open that said it restored, a write far shorter than the transaction the dead writer left cut, a clean
/// close, and every process dying or the power going, the next open says nothing (#204): what lay past the short
/// write's record, of the long one cut, is not found again as a write cut short.
#[test]
fn an_open_after_a_restore_a_shorter_write_and_a_clean_close_says_nothing() {
    for synced in [false, true] {
        let mut shorter = 0;
        'calls: for call in 0.. {
            for power in [None, Some(call), Some(call + 1000)] {
                let Some((machine, _, _, mut opened)) = opened_after_a_death(call, synced) else { break 'calls };
                let Some(was) = opened.restored() else { continue 'calls };
                let wrote = put(&mut opened, 9);
                opened.close(false);
                drop(opened);
                match power {
                    Some(seed) => machine.restart(seed),
                    None => all_die(&machine),
                }
                let again = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
                let said =
                    format!("synced {synced}, dying at call {call}, restored {was:?}, wrote {wrote:?}, then {power:?}");
                assert_eq!(again.restored(), None, "{said}");
                shorter += 1;
            }
        }
        assert!(shorter > 3, "synced {synced}: {shorter}");
    }
}

/// A writer whose transaction of several records is refused at each of its calls to the journal in turn gives it up
/// and zeros what it wrote; and an open after every process died says nothing, nothing having been cut short.
#[test]
fn a_writer_that_gives_up_zeros_what_it_wrote() {
    let mut given_up = 0;
    for after in 0.. {
        let machine = Machine::new();
        let mut hold = made(&machine);
        machine.refuse_after(|name| matches!(name, Name::Segment(_)), Some(after));
        let said = large(&mut hold);
        let last = machine.is_to_refuse();
        machine.refuse_after(|_| false, None);
        if last {
            break;
        }
        // Refused short of its commit record: given up, not poisoned.
        if !matches!(said, Err(Error::System(_))) {
            continue;
        }
        assert!(!past(&machine, tail(&hold)), "refused after {after}: left past the tail");
        drop(hold);
        all_die(&machine);
        let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        assert_eq!(opened.restored(), None, "refused after {after}");
        given_up += 1;
    }
    assert!(given_up > 3, "{given_up}");
}

/// The next writer after one that died with part of a transaction written mends it, and zeros what it writes over.
#[test]
fn a_mend_zeros_what_it_writes_over() {
    let mut mended = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut maker = made(&machine);
        if !dies(&machine, call) {
            break;
        }
        let lock = maker.lock_file();
        let words = lock.words(lock.state().in_use);
        if !lock.state().in_progress || !past(&machine, words.tail) {
            continue;
        }
        for (held, of) in machine.held_by_the_dead() {
            machine.let_go(held, of);
        }
        maker.catch_up().expect("it mends");
        // Its commit not made: the mend wrote over what was there.
        if maker.lock_file().committed() != words.committed {
            continue;
        }
        assert!(!past(&machine, tail(&maker)), "dying at call {call}: left past the tail");
        mended += 1;
    }
    assert!(mended > 3, "{mended}");
}

/// The next writer after one that died beginning the next epoch, the session's having no place left, writes over
/// what it left, and zeros it.
#[test]
fn a_mend_where_the_epoch_has_no_place_left_zeros_what_it_writes_over() {
    let mut mended = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut maker = made(&machine);
        // The session has made as many commits as a place holds: the copy in use and the number say so.
        let lock = maker.lock_file();
        let mut words = lock.words(lock.state().in_use);
        words.committed = Seq::new(words.committed.epoch(), u32::MAX);
        lock.write_words(lock.state().in_use, &words);
        lock.store_committed(words.committed);
        if !dies_in(&machine, call, |hold| {
            put(hold, 9);
        }) {
            break;
        }
        let lock = maker.lock_file();
        let in_the_full_epoch = lock.epoch().is_some_and(|(epoch, _)| epoch == words.committed.epoch());
        if !lock.state().in_progress || !in_the_full_epoch || !past(&machine, words.tail) {
            continue;
        }
        for (held, of) in machine.held_by_the_dead() {
            machine.let_go(held, of);
        }
        maker.catch_up().expect("it mends");
        assert_eq!(maker.lock_file().committed(), words.committed, "dying at call {call}");
        assert!(!past(&machine, tail(&maker)), "dying at call {call}: left past the tail");
        mended += 1;
    }
    assert!(mended > 0, "{mended}");
}

/// What lies past where an open looks is not said, and the session's first write zeros it, in the rest of the
/// segment and past it.
#[test]
fn a_session_s_first_write_zeros_past_its_tail() {
    let machine = Machine::new();
    let segment = 4 * LEAST;
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, segment, 1).expect("it is made");
    put(&mut hold, 0);
    hold.checkpoint().expect("it is taken");
    let tail = hold.journal().tail();
    let mut file = machine.process().segment(tail.segment, false).expect("listed").expect("there");
    file.write(tail.at + LOOKED_PAST + 100, &[7; 64]).expect("written");
    drop((hold, file));
    all_die(&machine);
    let mut opened = Hold::open(machine.process(), WHICH, segment).expect("it is recovered");
    assert_eq!(opened.restored(), None, "it looked past a record's most");
    assert!(past(&machine, tail), "an open that found nothing cut zeroed");
    put(&mut opened, 1);
    assert!(!past(&machine, opened.journal().tail()));
}
