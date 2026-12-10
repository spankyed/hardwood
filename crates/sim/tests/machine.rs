//! The simulated machine held to the seam's contract for a system (`hardwood_kernel::system::System`): what
//! every system must do, and what a check may rely on.

use hardwood_kernel::system::{Fault, File, How, Lock, Shared, System};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Held, Machine, Name};

#[test]
fn a_file_is_one_for_every_process() {
    let machine = Machine::new();
    let (mut one, mut two) = (machine.process(), machine.process());
    let mut written = one.data().expect("made");
    written.grow(8).expect("grown");
    written.write(0, b"together").expect("written");
    let read = two.data().expect("there");
    let mut bytes = [0; 8];
    read.copy_out(0, &mut bytes).expect("read");
    assert_eq!(&bytes, b"together");
    assert!(two.segment(3, false).expect("asked").is_none(), "a segment not made is not there");
    one.segment(3, true).expect("asked").expect("made");
    assert_eq!(two.segments(), Ok(vec![3]));
}

/// A file made, or deleted, stays so across a loss of power only once the directory is synced; before, each
/// may be undone, and some restart does.
#[test]
fn a_file_made_or_deleted_outlasts_a_restart_only_once_the_directory_is_synced() {
    let (mut lost, mut back) = (false, false);
    for seed in 0..64 {
        let machine = Machine::new();
        let mut process = machine.process();
        process.segment(1, true).expect("asked");
        process.sync_directory().expect("synced");
        process.delete_segment(1).expect("deleted");
        process.data().expect("made");
        machine.restart(seed);
        let names = machine.names();
        lost |= !names.contains(&Name::Data);
        back |= names.contains(&Name::Segment(1));
    }
    assert!(lost && back, "no restart undid a make ({lost}) or a delete ({back})");
    for seed in 0..64 {
        let machine = Machine::new();
        let mut process = machine.process();
        process.data().expect("made");
        process.segment(1, true).expect("asked");
        process.sync_directory().expect("synced");
        process.delete_segment(1).expect("deleted");
        process.sync_directory().expect("synced");
        machine.restart(seed);
        assert!(machine.names().contains(&Name::Data) && !machine.names().contains(&Name::Segment(1)), "seed {seed}");
    }
}

/// What a sync covered outlasts a restart; what was written since may or may not.
#[test]
fn a_file_after_a_restart_has_what_was_synced_and_perhaps_more() {
    let (mut kept, mut lost) = (false, false);
    for seed in 0..64 {
        let machine = Machine::new();
        let mut process = machine.process();
        let mut data = process.data().expect("made");
        process.sync_directory().expect("synced");
        data.grow(1024).expect("grown");
        data.write(0, b"synced").expect("written");
        data.sync().expect("synced");
        data.write(600, b"not yet").expect("written");
        machine.restart(seed);
        let bytes = machine.bytes(Name::Data).expect("there");
        assert_eq!(&bytes[..6], b"synced", "seed {seed}");
        kept |= &bytes[600..607] == b"not yet";
        lost |= bytes[600..607] == [0; 7];
    }
    assert!(kept && lost);
}

#[test]
fn a_segment_deleted_while_open_is_read_through_what_was_open_and_by_nothing_after() {
    let machine = Machine::new();
    let (mut one, mut two) = (machine.process(), machine.process());
    let mut open = one.segment(5, true).expect("asked").expect("made");
    open.grow(4).expect("grown");
    open.write(0, b"tail").expect("written");
    two.delete_segment(5).expect("deleted");
    let mut bytes = [0; 4];
    open.copy_out(0, &mut bytes).expect("still read");
    assert_eq!(&bytes, b"tail");
    assert!(two.segment(5, false).expect("asked").is_none());
    assert_eq!(one.segments(), Ok(vec![]));
}

/// A failed sync is told to every descriptor open then, once each, and to none opened after.
#[test]
fn a_failed_sync_is_told_once_to_each_descriptor_open_then_and_to_none_after() {
    let machine = Machine::new();
    machine.sync_as(Syncing::AsLinux);
    let (mut one, mut two) = (machine.process(), machine.process());
    let mut first = one.data().expect("made");
    let mut second = two.data().expect("there");
    first.grow(4096).expect("grown");
    first.write(0, &[7; 4096]).expect("written");
    machine.refuse_next_sync(Name::Data);
    assert!(first.sync().is_err(), "the sync fails");
    let mut later = two.data().expect("there");
    assert_eq!(later.sync(), Ok(()), "a descriptor opened after is told nothing");
    assert_eq!(second.sync(), Err(Fault::Io(hardwood_sim::EIO)), "one open then is told");
    assert_eq!(second.sync(), Ok(()), "once");
    assert_eq!(first.sync(), Ok(()), "and the one that asked was told when it asked");
}

#[test]
fn a_lock_held_alone_refuses_every_other_and_shared_refuses_only_alone() {
    let machine = Machine::new();
    let (mut one, mut two, mut three) = (machine.process(), machine.process(), machine.process());
    assert_eq!(one.lock(Lock::Writer, How::Exclusive, false), Ok(true));
    assert_eq!(two.lock(Lock::Writer, How::Exclusive, false), Ok(false));
    assert_eq!(two.lock(Lock::Writer, How::Shared, false), Ok(false));
    one.unlock(Lock::Writer).expect("let go");
    assert_eq!(two.lock(Lock::Writer, How::Shared, false), Ok(true));
    assert_eq!(three.lock(Lock::Writer, How::Shared, false), Ok(true));
    assert_eq!(one.lock(Lock::Writer, How::Exclusive, false), Ok(false));
    one.unlock(Lock::Recovery).expect("one not held is no fault");
}

#[test]
#[should_panic(expected = "asks again")]
fn asking_again_for_a_lock_held_is_a_fault_of_the_kernel() {
    let machine = Machine::new();
    let mut one = machine.process();
    assert_eq!(one.lock(Lock::Recovery, How::Shared, false), Ok(true));
    let _ = one.lock(Lock::Recovery, How::Exclusive, false);
}

/// A process's own lock: tried by another, refused while it lives and holds it, and after it dies until the
/// system lets it go; then given, and its file forgotten.
#[test]
fn a_dead_process_is_found_by_its_own_lock_once_the_system_lets_it_go() {
    let machine = Machine::new();
    let (mut gone, mut asker) = (machine.process(), machine.process());
    let number = gone.me();
    assert_ne!(number, asker.me());
    assert_eq!(gone.lock(Lock::Own, How::Exclusive, false), Ok(true));
    assert_eq!(asker.others(), Ok(vec![number]));
    assert_eq!(asker.lock(Lock::Of(number), How::Shared, false), Ok(false));
    machine.kill(number);
    assert_eq!(asker.lock(Lock::Of(number), How::Shared, false), Ok(false), "a dead process's lock lingers");
    assert_eq!(machine.held_by_the_dead(), vec![(Held::Own(number), number)]);
    machine.let_go(Held::Own(number), number);
    assert_eq!(asker.lock(Lock::Of(number), How::Shared, false), Ok(true));
    asker.forget(number).expect("forgotten");
    assert_eq!(asker.others(), Ok(vec![]));
    assert!(machine.process().me() > asker.me(), "a number is never given twice");
}

#[test]
#[should_panic(expected = "is dead")]
fn a_call_of_a_dead_process_is_never_run() {
    let machine = Machine::new();
    let mut process = machine.process();
    machine.kill(process.me());
    let _ = process.data();
}

#[test]
fn the_lock_files_memory_is_one_for_every_process_and_reached_only_by_calls() {
    let machine = Machine::new();
    let (mut one, mut two) = (machine.process(), machine.process());
    let mine = one.shared(4).expect("made");
    let theirs = two.shared(4).expect("there");
    assert_eq!(mine.words(), 4);
    mine.store(2, 41);
    assert_eq!(theirs.add(2, 1), 41);
    assert_eq!(mine.swap(2, 42, 7), Ok(42));
    assert_eq!(theirs.swap(2, 42, 9), Err(7));
    assert_eq!(theirs.load(2), 7);
    let mut three = machine.process();
    assert!(matches!(three.shared(5), Err(Fault::Words { asked: 5, has: 4 })));
}

/// A dead process sees every word as 0, its swaps as its loads, so that a loop of them ends; and changes none.
#[test]
fn a_dead_process_sees_every_word_as_zero_and_changes_none() {
    let machine = Machine::new();
    let (mut gone, mut living) = (machine.process(), machine.process());
    let dead = gone.shared(4).expect("made");
    let words = living.shared(4).expect("there");
    words.store(1, 5);
    machine.kill(gone.me());
    machine.bury(gone.me());
    assert_eq!(dead.load(1), 0);
    assert_eq!(dead.swap(1, 0, 9), Ok(0));
    assert_eq!(dead.swap(1, 5, 9), Err(0));
    dead.store(2, 9);
    assert_eq!(dead.add(3, 9), 0);
    assert_eq!((0..4).map(|word| words.load(word)).collect::<Vec<_>>(), [0, 5, 0, 0]);
}

/// After a restart the memory holds anything: zeros, or what it held.
#[test]
fn after_a_restart_the_lock_files_memory_holds_zeros_or_what_it_held() {
    let (mut zeroed, mut kept) = (false, false);
    for seed in 0..32 {
        let machine = Machine::new();
        let mut process = machine.process();
        let words = process.shared(8).expect("made");
        for word in 0..8 {
            words.store(word, 99);
        }
        machine.restart(seed);
        let words = machine.process().shared(8).expect("there");
        for word in 0..8 {
            let held = words.load(word);
            assert!(held == 0 || held == 99, "seed {seed}: {held}");
            zeroed |= held == 0;
            kept |= held == 99;
        }
    }
    assert!(zeroed && kept);
}

#[test]
fn a_wait_returns_once_the_word_has_changed_or_been_woken() {
    let machine = Machine::new();
    let mut process = machine.process();
    let words = process.shared(2).expect("made");
    words.store(0, 3);
    assert_eq!(process.wait(0, 5, u64::MAX), Ok(()), "it holds something else: no sleep");
    let before = process.now();
    machine.advance(30_000);
    assert_eq!(process.now(), before + 30_000);
}

/// A wait given a time is ready once the clock has passed it, the word as it was and nothing woken.
#[test]
fn a_wait_given_a_time_returns_once_the_clock_has_passed_it() {
    let machine = Machine::new();
    let mut process = machine.process();
    let words = process.shared(1).expect("made");
    words.store(0, 1);
    assert_eq!(process.wait(0, 1, 0), Ok(()), "given no time, no sleep");
}

#[test]
#[should_panic(expected = "nothing would wake it")]
fn a_wait_that_nothing_could_end_is_a_finding() {
    let machine = Machine::new();
    let mut process = machine.process();
    let words = process.shared(1).expect("made");
    words.store(0, 1);
    let _ = process.wait(0, 1, u64::MAX);
}

/// Every descriptor is still held to the contract of a file.
#[test]
fn a_descriptor_keeps_the_contract_of_a_file() {
    for seed in 0..20 {
        let machine = Machine::new();
        let mut process = machine.process();
        let segment = process.segment(seed, true).expect("asked").expect("made");
        hardwood_sim::contract::holds_for(segment, seed, 300);
    }
}

/// Which sectors a sync that fails as Linux does writes, of a file written over eight sectors: the same on every
/// machine told nothing, and drawn apart by a seed, so that across seeds the first sector is written on some and
/// dropped on others, and so is the last.
#[test]
fn what_a_failed_sync_writes_is_drawn_from_the_machines_seed() {
    let written = |seed: Option<u64>| {
        let machine = Machine::new();
        machine.sync_as(Syncing::AsLinux);
        if let Some(seed) = seed {
            machine.draw_from(seed);
        }
        let mut process = machine.process();
        let mut data = process.data().expect("made");
        data.grow(8 * 512).expect("grown");
        data.sync().expect("synced");
        data.write(0, &[1; 8 * 512]).expect("written");
        machine.refuse_next_sync(Name::Data);
        assert!(data.sync().is_err());
        let synced = machine.synced(Name::Data).expect("there");
        (0..8).map(|sector| synced[sector * 512] == 1).collect::<Vec<bool>>()
    };
    assert_eq!(written(None), written(None), "a machine told nothing draws as every other");
    let drawn: Vec<Vec<bool>> = (0..32).map(|seed| written(Some(seed))).collect();
    assert_eq!(drawn[5], written(Some(5)), "one seed, one draw");
    for sector in [0, 7] {
        assert!(drawn.iter().any(|sectors| sectors[sector]), "sector {sector} is written under some seed");
        assert!(drawn.iter().any(|sectors| !sectors[sector]), "and dropped under another");
    }
}

/// A failed sync, as Linux has one, marks some of what was dirty clean without writing it. Once the system lets
/// go of it, every descriptor reads those bytes as the medium has them; what was written stays.
#[test]
fn what_a_failed_sync_gave_up_on_is_read_as_the_medium_has_it_once_evicted() {
    let machine = Machine::new();
    machine.sync_as(Syncing::AsLinux);
    let (mut one, mut two) = (machine.process(), machine.process());
    let mut data = one.data().expect("made");
    data.grow(8 * 512).expect("grown");
    data.sync().expect("synced");
    for sector in 0..8_u64 {
        data.write(sector * 512, &[9; 512]).expect("written");
    }
    machine.refuse_next_sync(Name::Data);
    assert!(data.sync().is_err());
    let other = two.data().expect("there");
    let mut before = vec![0; 8 * 512];
    other.copy_out(0, &mut before).expect("read");
    assert!(before.iter().all(|byte| *byte == 9), "until it is let go, read as written");
    machine.evict(Name::Data);
    let mut after = vec![0; 8 * 512];
    other.copy_out(0, &mut after).expect("read");
    assert_eq!(Some(after.clone()), machine.synced(Name::Data), "read as the medium has it");
    assert!(after.chunks(512).any(|sector| sector[0] == 0), "no sector was given up on");
    assert!(after.chunks(512).any(|sector| sector[0] == 9), "no sector was written");
}

/// Reader slots: a process's own blocks, made only by it, read by every other, and found by none once it is
/// forgotten, though a block handed out goes on being reached.
#[test]
fn reader_slots_are_a_processs_own_and_every_others_to_read() {
    let machine = Machine::new();
    let (mut reader, mut writer) = (machine.process(), machine.process());
    let number = reader.me();
    // A process's own file, where its slots are, is there once it holds its own lock, and not before.
    assert!(!machine.names().contains(&Name::Own(number)), "not there before its own lock");
    assert!(reader.slots(number, 0, 8).expect("asked").is_none(), "no slots before its own lock");
    let mut asking = machine.process();
    assert_eq!(asking.lock(Lock::Of(number), How::Shared, false), Ok(true), "nobody holds it");
    asking.unlock(Lock::Of(number)).expect("let go");
    for process in [&mut reader, &mut writer] {
        assert_eq!(process.lock(Lock::Own, How::Exclusive, true), Ok(true));
    }
    assert!(machine.names().contains(&Name::Own(number)), "there once it is");
    assert!(writer.slots(number, 0, 8).expect("asked").is_none(), "not made yet");
    let mine = reader.slots(number, 0, 8).expect("asked").expect("made for itself");
    assert_eq!(mine.words(), 8);
    mine.store(3, 42);
    let theirs = writer.slots(number, 0, 8).expect("asked").expect("there");
    assert_eq!(theirs.load(3), 42, "one memory for every process");
    assert!(writer.slots(number, 1, 8).expect("asked").is_none(), "a block not made is not there");
    assert!(writer.slots(99, 0, 8).expect("asked").is_none(), "a process that is not there has none");
    assert!(writer.slots(writer.me(), 0, 8).expect("asked").is_some(), "made for itself on asking");
    assert!(matches!(reader.slots(number, 0, 9), Err(Fault::Words { asked: 9, has: 8 })));

    // Forgotten, its blocks are found by nobody, and the one handed out still reaches what it reached.
    machine.kill(number);
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    assert_eq!(writer.lock(Lock::Of(number), How::Shared, false), Ok(true));
    writer.forget(number).expect("forgotten");
    assert!(writer.slots(number, 0, 8).expect("asked").is_none());
    assert_eq!(theirs.load(3), 42);
}

/// After a restart each word of a block is zero or what it held, as the lock file's memory is.
#[test]
fn after_a_restart_reader_slots_hold_zeros_or_what_they_held() {
    let (mut zeroed, mut kept) = (false, false);
    for seed in 0..32 {
        let machine = Machine::new();
        let mut process = machine.process();
        let number = process.me();
        process.lock(Lock::Own, How::Exclusive, true).expect("its own lock");
        process.sync_directory().expect("synced");
        let block = process.slots(number, 0, 8).expect("asked").expect("made");
        for word in 0..8 {
            block.store(word, 7);
        }
        machine.restart(seed);
        let mut after = machine.process();
        let Some(block) = after.slots(number, 0, 8).expect("asked") else { continue };
        for word in 0..8 {
            let held = block.load(word);
            assert!(held == 0 || held == 7, "seed {seed}: {held}");
            zeroed |= held == 0;
            kept |= held == 7;
        }
    }
    assert!(zeroed && kept);
}

/// A refusal asked for over a kind of file is of the call with that many such calls before it, to any file of the
/// kind, one made after the asking included; calls to other files are not counted; the call refused does nothing;
/// and one refusal is all, or none once taken back.
#[test]
fn a_refusal_over_a_kind_of_file_is_of_the_nth_call_to_any_of_them() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut data = process.data().expect("made");
    let mut first = process.segment(0, true).expect("asked").expect("made");
    machine.refuse_after(|name| matches!(name, Name::Segment(_)), Some(3));
    first.grow(1024).expect("grown");
    data.grow(1024).expect("another kind of file is not counted");
    data.write(0, &[1; 8]).expect("nor written to");
    first.write(0, &[2; 8]).expect("written");
    let mut second = process.segment(1, true).expect("asked").expect("made");
    second.grow(1024).expect("grown");
    assert!(machine.is_to_refuse());
    assert!(second.write(0, &[3; 8]).is_err(), "the fourth call to a segment is refused");
    assert!(!machine.is_to_refuse());
    let mut bytes = [9; 8];
    second.copy_out(0, &mut bytes).expect("read");
    assert_eq!(bytes, [0; 8], "and did nothing");
    second.write(0, &[3; 8]).expect("one refusal is all");
    machine.refuse_after(|name| matches!(name, Name::Segment(_)), Some(0));
    machine.refuse_after(|_| false, None);
    first.sync().expect("taken back, nothing is refused");
}

/// A cut that is not synced may be undone by a restart, the file as long as it was with what it had there; a punch
/// that is not synced may be too. Synced, each outlasts every restart.
#[test]
fn a_cut_or_a_punch_outlasts_a_restart_only_once_synced() {
    let (mut long, mut short, mut punched, mut whole) = (false, false, false, false);
    for seed in 0..64 {
        let machine = Machine::new();
        let mut process = machine.process();
        let mut data = process.data().expect("made");
        process.sync_directory().expect("synced");
        data.grow(4096).expect("grown");
        data.write(0, &[7; 4096]).expect("written");
        data.sync().expect("synced");
        data.punch(0, 512).expect("punched");
        data.cut(1024).expect("cut");
        machine.restart(seed);
        let bytes = machine.bytes(Name::Data).expect("there");
        long |= bytes.len() == 4096 && bytes[1024..] == [7; 3072];
        short |= bytes.len() == 1024;
        punched |= bytes[..512] == [0; 512];
        whole |= bytes[..512] == [7; 512];
        let machine = Machine::new();
        let mut process = machine.process();
        let mut data = process.data().expect("made");
        process.sync_directory().expect("synced");
        data.grow(4096).expect("grown");
        data.write(0, &[7; 4096]).expect("written");
        data.punch(0, 512).expect("punched");
        data.cut(1024).expect("cut");
        data.sync().expect("synced");
        machine.restart(seed);
        let bytes = machine.bytes(Name::Data).expect("there");
        assert_eq!(bytes.len(), 1024, "seed {seed}: a cut synced");
        assert_eq!(bytes[..512], [0; 512], "seed {seed}: a punch synced");
    }
    assert!(long && short && punched && whole, "{long} {short} {punched} {whole}");
}

/// A process alone that waits on a word with a bound sleeps until the clock comes to the bound, as on a real system,
/// and goes on: the clock is moved there and no further.
#[test]
fn a_wait_with_nothing_else_running_ends_by_its_bound() {
    let machine = Machine::new();
    let mut process = machine.process();
    let words = process.shared(1).expect("made");
    for bound in [1, 100, 30_000] {
        let before = process.now();
        process.wait(0, words.load(0), bound).expect("waited");
        assert_eq!(process.now(), before + bound, "bound {bound}");
    }
}

/// One with no bound, with nothing else running, is still a sleep nothing would end.
#[test]
#[should_panic(expected = "nothing else running nothing would wake it")]
fn a_wait_with_no_bound_and_nothing_else_running_is_found() {
    let machine = Machine::new();
    let mut process = machine.process();
    let words = process.shared(1).expect("made");
    process.wait(0, words.load(0), u64::MAX).expect("waited");
}

/// A process that waits again and again, each wait ended by its bound and nothing else moving between them, is a loop
/// that sleeps for ever: found once the clock has gone an hour past where the first began, and not before.
#[test]
fn waits_that_each_end_by_their_bound_with_nothing_moved_are_found_after_an_hour() {
    let machine = Machine::new();
    // Another holds the writer lock and is stopped for ever.
    let mut stalled = machine.process();
    assert_eq!(stalled.lock(Lock::Writer, How::Exclusive, false), Ok(true));
    let mut process = machine.process();
    let words = process.shared(1).expect("made");
    let started = process.now();
    let mut waits = 0_u64;
    let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            // A try of a lock another holds, refused, between the sleeps: nothing moves.
            assert_eq!(process.lock(Lock::Writer, How::Shared, false), Ok(false));
            process.wait(0, words.load(0), 100).expect("waited");
            waits += 1;
        }
    }))
    .expect_err("it is found");
    let said = found.downcast_ref::<String>().expect("said");
    assert!(said.contains("a wait that loops for ever"), "{said}");
    assert_eq!(waits, 36_000, "found at the hour, and not before");
    assert_eq!(process.now() - started, 3_600_000);
}

/// Waits between which something moves, a word stored, are not a loop that sleeps for ever, however long they go on.
#[test]
fn waits_between_which_something_moves_go_on_past_an_hour() {
    let machine = Machine::new();
    let mut process = machine.process();
    let words = process.shared(2).expect("made");
    for n in 0..50_000 {
        words.store(1, n);
        process.wait(0, words.load(0), 100).expect("waited");
    }
    assert!(process.now() >= 5_000_000);
}
