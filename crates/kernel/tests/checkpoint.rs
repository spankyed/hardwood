//! A checkpoint over the simulated machine: its record names its commit's roots, content hash and space and is of
//! a durable commit; the newest and the one before are published; the journal is trimmed up to the record of the
//! commit of the one before; and what that one reads is not given out again.

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::System;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// A value of about a fifth of a segment, so that a few commits move the journal on.
fn fifth() -> Vec<u8> {
    vec![9; (LEAST / 5) as usize]
}

fn made() -> (Machine, Hold<Process>) {
    let machine = Machine::new();
    let hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    (machine, hold)
}

/// Every checkpoint record the journal holds, read from its files.
fn checkpoints(machine: &Machine) -> Vec<Kind> {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = journal.read();
    let mut all = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("the system answers") {
        if matches!(record.kind, Kind::Checkpoint { .. }) {
            all.push(record.kind);
        }
    }
    all
}

#[test]
fn a_checkpoint_record_names_its_commit_s_roots_content_and_space_and_is_of_a_durable_commit() {
    let (machine, mut hold) = made();
    let (seq, _) = hold.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
    let words = hold.lock_file().words(hold.lock_file().state().in_use);
    assert_eq!(hold.checkpoint(), Ok(Some(seq)));
    assert!(hold.lock_file().durable() >= seq, "a checkpoint is of a durable commit");
    assert_eq!(hold.lock_file().checkpoints(), (seq, Seq::NONE));
    assert_eq!(hold.lock_file().checkpoint_places().0, words.tail);
    let expected =
        Kind::Checkpoint { seq, content: words.content, root: words.catalog, space: words.space, before: Seq::NONE };
    assert_eq!(checkpoints(&machine), vec![expected]);
    assert_eq!(hold.tree().content(At::Newest), Ok(words.content));
    // Asked again with nothing newer, it does nothing.
    assert_eq!(hold.checkpoint(), Ok(None));
    assert_eq!(checkpoints(&machine).len(), 1);
    // The record is on the medium, and so is the data file the commit's pages are in.
    machine.restart(3);
    assert_eq!(checkpoints(&machine), vec![expected]);
}

#[test]
fn the_newest_checkpoint_and_the_one_before_are_published_and_the_journal_is_kept_from_the_one_before() {
    let (machine, mut hold) = made();
    let value = fifth();
    let mut seqs = Vec::new();
    for round in 0..3u8 {
        for n in 0..6u8 {
            hold.transact(|db| db.put(b"t", &[round, n], &value)).expect("it is committed");
        }
        seqs.push(hold.checkpoint().expect("it is taken").expect("there is something newer"));
    }
    assert_eq!(hold.lock_file().checkpoints(), (seqs[2], seqs[1]));
    // Each record is in the journal still, commits after it having been appended after it and not over it.
    let found: Vec<Seq> = checkpoints(&machine)
        .into_iter()
        .filter_map(|kind| match kind {
            Kind::Checkpoint { seq, .. } => Some(seq),
            _ => None,
        })
        .collect();
    assert!(found.ends_with(&seqs[1..]), "{found:?}");
    let (newest_at, previous_at) = hold.lock_file().checkpoint_places();
    assert!(previous_at < newest_at);
    // Every segment wholly before the record of the commit of the one before is deleted, and no other.
    let mut segments = hold.system().segments().expect("the system answers");
    segments.sort_unstable();
    assert_eq!(segments.first().copied(), Some(previous_at.segment), "{segments:?}");
}

/// What the checkpoint before the newest reads is not given out again: what waits is under a commit after it,
/// and the newest checkpoint's tree is whole however much is committed after it. Before there is one before it, the
/// newest is held, so that it is whole when it becomes the one before.
#[test]
fn what_the_checkpoint_before_the_newest_reads_is_held() {
    let (_machine, mut hold) = made();
    for round in 0..2u8 {
        for n in 0..20u8 {
            hold.transact(|db| db.put(b"t", &[n], &[round; 900])).expect("it is committed");
        }
        hold.checkpoint().expect("it is taken");
    }
    let (_, previous) = hold.lock_file().checkpoints();
    for n in 0..40u8 {
        hold.transact(|db| db.put(b"t", &[n % 20], &[n; 900])).expect("it is committed");
    }
    let key = |seq: Seq| u64::from_le_bytes(seq.to_bytes());
    let waiting: Vec<_> = hold.tree().space().queued().map(|(commit, _)| commit).collect();
    let newest = key(hold.lock_file().committed());
    assert!(waiting.iter().all(|commit| *commit > key(previous)), "{waiting:?} with {previous:?} held");
    // And what commits after it and before the newest stopped using waits too: held back by it alone, since
    // nothing else in this process holds anything.
    assert!(waiting.iter().any(|commit| *commit < newest), "{waiting:?}: nothing is held back by {previous:?}");
}

#[test]
fn with_one_checkpoint_it_is_held_itself() {
    let (_machine, mut hold) = made();
    for n in 0..20u8 {
        hold.transact(|db| db.put(b"t", &[n], &[0; 900])).expect("it is committed");
    }
    let only = hold.checkpoint().expect("it is taken").expect("there is something newer");
    for n in 0..40u8 {
        hold.transact(|db| db.put(b"t", &[n % 20], &[n; 900])).expect("it is committed");
    }
    let key = |seq: Seq| u64::from_le_bytes(seq.to_bytes());
    let newest = key(hold.lock_file().committed());
    let waiting: Vec<_> = hold.tree().space().queued().map(|(commit, _)| commit).collect();
    assert!(waiting.iter().all(|commit| *commit > key(only)), "{waiting:?} with {only:?} held");
    assert!(waiting.iter().any(|commit| *commit < newest), "{waiting:?}: nothing is held back by {only:?}");
}

/// A checkpoint is due once the journal since the newest one passes the bound, or once the pages waiting for one
/// do (`docs/design.md`, Backpressure): a range delete of a large tree is a short record and frees a great many.
#[test]
fn a_checkpoint_is_due_past_the_bound_of_journal_or_of_pages_waiting() {
    use std::ops::Bound;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    assert!(!hold.wants_checkpoint());
    let mut due = 0;
    for n in 0..60u32 {
        hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[1; 300 << 10]).map(|_| ())).expect("it is committed");
        due += usize::from(hold.wants_checkpoint());
    }
    // 18 MiB of journal since there was no checkpoint, measured by its segments: due before the last commits, and
    // not from the first.
    assert!(due > 0 && due < 30, "due at {due} of 60");
    hold.checkpoint().expect("it is taken");
    hold.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
    hold.checkpoint().expect("it is taken");
    assert!(!hold.wants_checkpoint(), "nothing gathered since");
    // A short record that frees 18 MiB of pages.
    hold.transact(|db| db.delete_range(b"t", &(Bound::Unbounded, Bound::Unbounded)).map(|_| ())).expect("committed");
    assert!(hold.wants_checkpoint(), "the pages waiting pass the bound");
}

/// The bytes of journal from the record of the newest checkpoint's commit to the tail, as the lock file says them.
fn gathered(hold: &Hold<Process>) -> u64 {
    let lock = hold.lock_file();
    let (tail, (from, _)) = (lock.words(lock.state().in_use).tail, lock.checkpoint_places());
    (tail.segment * LEAST + tail.at) - (from.segment * LEAST + from.at)
}

/// Commits that free next to nothing, each of a tree of its own: a checkpoint is due by the journal alone, from the
/// newest checkpoint's record and not the one before's, to the byte; and is not due again once it is taken.
#[test]
fn a_checkpoint_is_due_by_the_journal_alone_to_the_byte() {
    use hardwood_kernel::commit::BACKPRESSURE;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut n = 0_u32;
    let mut put = |hold: &mut Hold<Process>, size: usize| {
        n += 1;
        hold.transact(|db| db.put(format!("t{n}").as_bytes(), b"k", &vec![1; size]).map(|_| ()))
            .expect("it is committed");
    };
    for _ in 0..3 {
        // A place well into its segment, which is not gathered since.
        put(&mut hold, 700 << 10);
        hold.checkpoint().expect("it is taken");
        assert!(!hold.wants_checkpoint());
        // Each put adds at least its value to the journal, so it is due by the bound over a value.
        let most = BACKPRESSURE.div_ceil(150 << 10);
        let mut puts = 0;
        loop {
            assert!(puts <= most, "{puts} puts of 150 KiB and a checkpoint is not due");
            let due = hold.wants_checkpoint();
            let waiting: u64 = hold.tree().space().queued().map(|(_, (_, pages))| pages).sum();
            assert!(waiting * u64::from(PAGE) < BACKPRESSURE / 4, "{waiting} pages wait");
            assert_eq!(due, gathered(&hold) >= BACKPRESSURE, "{} bytes gathered", gathered(&hold));
            if due {
                break;
            }
            put(&mut hold, 150 << 10);
            puts += 1;
        }
    }
}

/// Of a large file the bound is a quarter of it: what would be due of a small one is not.
#[test]
fn the_bound_of_a_large_file_is_a_quarter_of_it() {
    use hardwood_kernel::commit::BACKPRESSURE;
    use hardwood_kernel::system::File;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let name = |n: u32| format!("t{n}").into_bytes();
    for n in 0..110_u32 {
        hold.transact(|db| db.put(&name(n), b"k", &vec![1; 900 << 10]).map(|_| ())).expect("it is committed");
    }
    hold.checkpoint().expect("it is taken");
    let quarter = machine.process().data().expect("it is there").len() / 4;
    assert!(quarter > BACKPRESSURE + (4 << 20), "the file is of {} MiB", quarter >> 18);
    for n in 110..130_u32 {
        hold.transact(|db| db.put(&name(n), b"k", &vec![1; 900 << 10]).map(|_| ())).expect("it is committed");
        assert!(!hold.wants_checkpoint() || gathered(&hold) >= quarter, "{} gathered", gathered(&hold));
    }
    assert!(gathered(&hold) > BACKPRESSURE, "past what a small file's bound is");
}

/// What the commit a reader reads stopped using is not read by it: a checkpoint would give it back, and it is counted.
#[test]
fn what_the_commit_a_reader_holds_stopped_using_is_counted() {
    use std::ops::Bound;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..60u32 {
        hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[1; 300 << 10]).map(|_| ())).expect("it is committed");
    }
    for n in 0..2u8 {
        hold.checkpoint().expect("it is taken");
        hold.transact(|db| db.put(b"u", &[n], b"v").map(|_| ())).expect("it is committed");
    }
    hold.transact(|db| db.delete_range(b"t", &(Bound::Unbounded, Bound::Unbounded)).map(|_| ())).expect("committed");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let reader = other.read().expect("it reads the commit that deleted");
    hold.transact(|db| db.put(b"u", b"after", b"v").map(|_| ())).expect("it is committed");
    assert!(hold.wants_checkpoint());
    drop(reader);
}

/// Pages freed wait for the checkpoint before the newest, so what passes the bound is due two checkpoints and no
/// more; and what a reader holds is due none, since none would free it: a write is not made to sync the data file
/// again and again for a reader that goes on reading. Once the reader is gone, what it held is counted.
#[test]
fn what_passed_the_bound_is_due_two_checkpoints_and_what_a_reader_holds_none() {
    use std::ops::Bound;
    for held in [false, true] {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..60u32 {
            hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[1; 300 << 10]).map(|_| ())).expect("it is committed");
        }
        // Twice, so that nothing from making it waits.
        for n in 0..2u8 {
            hold.checkpoint().expect("it is taken");
            hold.transact(|db| db.put(b"u", &[n], b"v").map(|_| ())).expect("it is committed");
        }
        assert!(!hold.wants_checkpoint(), "held {held}: nothing gathered");
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        let reader = held.then(|| other.read().expect("it reads"));
        hold.transact(|db| db.delete_range(b"t", &(Bound::Unbounded, Bound::Unbounded)).map(|_| ()))
            .expect("committed");
        let write = |hold: &mut Hold<Process>, n: u8| {
            let due = hold.wants_checkpoint();
            if due {
                hold.checkpoint().expect("it is taken");
            }
            hold.transact(|db| db.put(b"u", &[n], b"w").map(|_| ())).expect("it is committed");
            due
        };
        let due: Vec<bool> = (0..20).map(|n| write(&mut hold, n)).collect();
        let taken = due.iter().filter(|due| **due).count();
        assert_eq!(taken, if held { 0 } else { 2 }, "held {held}: {due:?}");
        if held {
            drop(reader);
            hold.transact(|db| db.put(b"u", b"after", b"w").map(|_| ())).expect("it is committed");
            assert!(hold.wants_checkpoint(), "what the reader held is counted once it is gone");
        }
    }
}

/// How many times a part that looks while another commits looks before it is refused: far more than it takes.
const LOOKS: usize = 4096;

/// Sets the flag the parts that look wait on as the part that commits ends, finished or panicked: a panic in it
/// fails the run, where the others would otherwise look for ever.
struct Over(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A process joins, again and again, while another commits and checkpoints, which deletes segments, the two
/// interleaved at every call in an order a seed draws: a segment found and then deleted before it is opened was
/// trimmed, and a join is not refused for it. The journal found so is read through to every commit published
/// before it was looked for: nothing trimmed is taken for its head.
#[test]
fn a_process_joins_while_another_trims_the_journal() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use hardwood_kernel::lockfile::LockFile;
    use hardwood_kernel::system::Lock;
    use hardwood_sim::machine::Words;
    use hardwood_sim::schedule::{self, Deaths, Part};
    let (mut joins, mut under, mut most) = (0, 0, 0);
    for seed in 0..16u64 {
        let machine = Machine::new();
        drop(Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made"));
        let joined = Arc::new(Mutex::new(Vec::new()));
        let (into, read_into) = (Arc::clone(&joined), Arc::clone(&joined));
        let done = Arc::new(AtomicBool::new(false));
        let (over, read_over) = (Arc::clone(&done), Arc::clone(&done));
        let looked = Arc::new(Mutex::new(Vec::new()));
        let (looked_join, looked_read) = (Arc::clone(&looked), Arc::clone(&looked));
        let parts: Vec<Part> = vec![
            Box::new(move |process: &mut Process| {
                // The others look until this part is over, however it ends: a panic too.
                let _over = Over(done);
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                // Three commits of a segment each between checkpoints: a trim deletes several segments.
                for round in 0..4u8 {
                    for n in 0..3u8 {
                        let key = [round, n];
                        hold.transact(|db| db.put(b"t", &key, &[n; 600 << 10]).map(|_| ())).expect("it is committed");
                    }
                    hold.checkpoint().expect("it is taken");
                }
            }),
            Box::new(move |process: &mut Process| {
                let mut looks = 0;
                while !over.load(Ordering::SeqCst) {
                    looks += 1;
                    assert!(looks <= LOOKS, "a join looked {LOOKS} times and the commits were not over");
                    let before = process.segments().expect("listed");
                    let refused = Hold::join(&mut *process, WHICH, LEAST, 1).err();
                    if refused.is_none() {
                        // Its own lock let go, as a process that closes does, to join again.
                        process.unlock(Lock::Own).expect("let go");
                    }
                    let after = process.segments().expect("listed");
                    into.lock().expect("held").push((before.first() != after.first(), refused, true));
                }
                looked_join.lock().expect("held").push(looks);
            }),
            // Another finds the journal itself and reads it through.
            Box::new(move |process: &mut Process| {
                let mut looks = 0;
                while !read_over.load(Ordering::SeqCst) {
                    looks += 1;
                    assert!(looks <= LOOKS, "a reading looked {LOOKS} times and the commits were not over");
                    let before = process.segments().expect("listed");
                    // What is published as it looks for the journal is in it.
                    let words = process.shared(LockFile::<Words>::WORDS).expect("it is there");
                    let committed = LockFile::new(words).committed();
                    let mut journal = Journal::open(&mut *process, WHICH, LEAST).expect("it is found");
                    let mut reading = journal.read();
                    let mut last = Seq::NONE;
                    while let Some((_, record)) = reading.next(&mut *process).expect("the system answers") {
                        if let Kind::Commit { seq, .. } = record.kind {
                            last = last.max(seq);
                        }
                    }
                    let after = process.segments().expect("listed");
                    read_into.lock().expect("held").push((before.first() != after.first(), None, last >= committed));
                }
                looked_read.lock().expect("held").push(looks);
            }),
        ];
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        most = most.max(looked.lock().expect("held").iter().copied().max().expect("both looked"));
        for (trimmed, refused, through) in joined.lock().expect("held").iter() {
            joins += 1;
            under += usize::from(*trimmed);
            assert_eq!(*refused, None, "seed {seed}: a join refused while the journal was trimmed");
            assert!(*through, "seed {seed}: the journal found is read through to what was published before");
        }
    }
    eprintln!("{joins} joins and readings, {under} with a trim inside; at most {most} looks of a part");
    assert!(under > 0);
    // The bound is far from what the looks come to, so a change that makes them climb is seen before it is reached.
    assert!(most <= LOOKS / 4, "{most} looks of a part, against a bound of {LOOKS}");
}
