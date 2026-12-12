//! The lock file's memory: each call reads and writes the words its layout says and no others, a value packed
//! into a word comes back as it went in, the stores whose order is the protocol are made in that order, and two
//! processes share it.

use std::cell::RefCell;

use hardwood_format::PageNumber;
use hardwood_format::branch::Child;
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;
use hardwood_kernel::journal::Place;
use hardwood_kernel::lockfile::{Generation, Holder, LAYOUT, LockFile, State, WAKE, Words};
use hardwood_kernel::system::{Shared, System};
use hardwood_sim::machine::Machine;

const WHICH: [u8; 16] = *b"a database's own";

/// Memory that records each store, in order.
struct Recorded {
    words: RefCell<Vec<u64>>,
    stores: RefCell<Vec<usize>>,
    /// Another process's store, made just before this one's next swap of that word.
    between: RefCell<Option<(usize, u64)>>,
}

impl Recorded {
    fn new() -> Recorded {
        Recorded { words: RefCell::new(vec![0; 250]), stores: RefCell::new(Vec::new()), between: RefCell::new(None) }
    }
}

impl Shared for Recorded {
    fn words(&self) -> usize {
        self.words.borrow().len()
    }

    fn load(&self, word: usize) -> u64 {
        self.words.borrow()[word]
    }

    fn store(&self, word: usize, value: u64) {
        self.stores.borrow_mut().push(word);
        self.words.borrow_mut()[word] = value;
    }

    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        let between = self.between.borrow_mut().take_if(|(at, _)| *at == word);
        if let Some((at, value)) = between {
            self.words.borrow_mut()[at] = value;
        }
        let held = self.words.borrow()[word];
        if held == current {
            self.store(word, new);
            Ok(held)
        } else {
            Err(held)
        }
    }

    fn add(&self, word: usize, more: u64) -> u64 {
        let held = self.words.borrow()[word];
        self.store(word, held.wrapping_add(more));
        held
    }
}

fn laid_out() -> LockFile<Recorded> {
    let lock = LockFile::new(Recorded::new());
    lock.lay_out(WHICH);
    lock.shared().stores.borrow_mut().clear();
    lock
}

/// Every word, as it is.
fn all(lock: &LockFile<Recorded>) -> Vec<u64> {
    lock.shared().words.borrow().clone()
}

/// The words a call changed.
fn changed(lock: &LockFile<Recorded>, call: impl FnOnce(&LockFile<Recorded>)) -> Vec<usize> {
    let before = all(lock);
    call(lock);
    let after = all(lock);
    (0..before.len()).filter(|word| before[*word] != after[*word]).collect()
}

fn child() -> Child {
    Child {
        page: PageNumber::new((1 << 48) - 1).expect("it is a page"),
        checksum: 0xDEAD_BEEF,
        stamp: Seq::new(7, 9),
        interval: Seq::new(7, 2),
        count: u64::MAX,
        hash: *b"the catalog hash",
    }
}

fn words() -> Words {
    Words {
        committed: Seq::new(7, 9),
        tail: Place { segment: 3, at: 4096 },
        chain: Some(*b"the chain before"),
        catalog: Some((child(), 255)),
        content: *b"content as of it",
        space: Some(Spill {
            page: PageNumber::new(77).expect("it is a page"),
            len: 8192,
            hash: *b"the space's hash",
            head: false,
        }),
    }
}

#[test]
fn memory_is_laid_out_zero_but_for_the_database_and_the_layout_which_is_stored_last() {
    let lock = LockFile::new(Recorded::new());
    assert!(!lock.is_laid_out_for(WHICH));
    // Whatever it held before a restart.
    for word in 0..250 {
        lock.shared().store(word, 0x5A5A_5A5A_5A5A_5A5A ^ word as u64);
    }
    lock.shared().stores.borrow_mut().clear();
    lock.lay_out(WHICH);
    assert!(lock.is_laid_out_for(WHICH));
    assert!(!lock.is_laid_out_for(*b"another database"));
    let words = all(&lock);
    assert_eq!(words[0], u64::from_le_bytes(*b"hwlock\x05\x00"));
    assert_eq!(words[0], LAYOUT);
    assert_eq!((words[1], words[2]), (u64::from_le_bytes(*b"a databa"), u64::from_le_bytes(*b"se's own")));
    assert!(words[3..].iter().all(|word| *word == 0));
    assert_eq!(lock.database(), WHICH);
    // The layout word is cleared first and stored last, so memory laid out part-way is not taken as laid out.
    let stores = lock.shared().stores.borrow();
    assert_eq!((stores.first(), stores.last()), (Some(&0), Some(&0)));
    // Word 0 cleared, the 249 others zeroed, the database's two, and the layout.
    assert_eq!(stores.len(), 1 + 249 + 2 + 1);
}

#[test]
fn a_copy_of_the_writer_s_words_is_its_eighteen_words_and_comes_back_as_it_went_in() {
    let lock = laid_out();
    assert_eq!(changed(&lock, |lock| lock.write_words(0, &words())), (5..=22).collect::<Vec<_>>());
    assert_eq!(changed(&lock, |lock| lock.write_words(1, &words())), (23..=40).collect::<Vec<_>>());
    assert_eq!((lock.words(0), lock.words(1)), (words(), words()));
    let w = all(&lock);
    assert_eq!(w[5], u64::from_le_bytes(Seq::new(7, 9).to_bytes()));
    assert_eq!((w[6], w[7]), (3, 4096));
    assert_eq!((w[8], w[9]), (u64::from_le_bytes(*b"the chai"), u64::from_le_bytes(*b"n before")));
    assert_eq!(w[10], ((1 << 48) - 1) | 255 << 48);
    assert_eq!(w[11], 0xDEAD_BEEF);
    assert_eq!(
        (w[12], w[13]),
        (u64::from_le_bytes(Seq::new(7, 9).to_bytes()), u64::from_le_bytes(Seq::new(7, 2).to_bytes()))
    );
    assert_eq!(w[14], u64::MAX);
    assert_eq!((w[15], w[16]), (u64::from_le_bytes(*b"the cata"), u64::from_le_bytes(*b"log hash")));
    assert_eq!((w[17], w[18]), (u64::from_le_bytes(*b"content "), u64::from_le_bytes(*b"as of it")));
    assert_eq!((w[19], w[20]), (77, 8192));
    assert_eq!((w[21], w[22]), (u64::from_le_bytes(*b"the spac"), u64::from_le_bytes(*b"e's hash")));
    // No chain, no catalog and no space are zero, and come back as none.
    let none = Words { chain: None, catalog: None, space: None, ..words() };
    lock.write_words(1, &none);
    assert_eq!(lock.words(1), none);
    let w = all(&lock);
    assert!(w[26..=34].iter().chain(&w[37..=40]).all(|word| *word == 0));
    // Writing one copy leaves the other as it was.
    assert_eq!(lock.words(0), words());
}

#[test]
fn the_state_word_says_which_copy_is_in_use_and_whether_a_commit_is_in_progress() {
    let lock = laid_out();
    assert_eq!(lock.state(), State { in_use: 0, in_progress: false });
    assert_eq!(changed(&lock, LockFile::begin), [4]);
    assert_eq!(lock.state(), State { in_use: 0, in_progress: true });
    // The switch publishes the other copy and leaves the commit in progress.
    lock.switch();
    assert_eq!(lock.state(), State { in_use: 1, in_progress: true });
    lock.clear();
    assert_eq!(lock.state(), State { in_use: 1, in_progress: false });
    assert_eq!(all(&lock)[4], 1);
    lock.begin();
    assert_eq!((lock.state(), all(&lock)[4]), (State { in_use: 1, in_progress: true }, 3));
    lock.switch();
    assert_eq!((lock.state(), all(&lock)[4]), (State { in_use: 0, in_progress: true }, 2));
    assert_eq!(changed(&lock, LockFile::clear), [4]);
    assert_eq!(all(&lock)[4], 0);
}

#[test]
fn the_root_word_is_a_page_and_its_height_in_one_word() {
    let lock = laid_out();
    assert_eq!(lock.root(), None);
    let far = PageNumber::new((1 << 48) - 1).expect("it is a page");
    assert_eq!(changed(&lock, |lock| lock.store_root(Some((far, 255)))), [41]);
    // The page in the low 48 bits, the height in the 8 above, and the top 8 zero.
    assert_eq!(all(&lock)[41], (1 << 56) - 1);
    assert_eq!(lock.root(), Some((far, 255)));
    let near = PageNumber::new(1).expect("it is a page");
    lock.store_root(Some((near, 1)));
    assert_eq!((all(&lock)[41], lock.root()), (1 | 1 << 48, Some((near, 1))));
    lock.store_root(None);
    assert_eq!((all(&lock)[41], lock.root()), (0, None));
}

#[test]
fn each_number_is_its_word() {
    let lock = laid_out();
    assert_eq!(changed(&lock, |lock| lock.store_committed(Seq::new(2, 3))), [42]);
    assert_eq!(lock.committed(), Seq::new(2, 3));
    assert_eq!(changed(&lock, |lock| lock.store_durable(Seq::new(2, 1))), [43]);
    assert_eq!(lock.durable(), Seq::new(2, 1));
    assert_eq!(changed(&lock, |lock| lock.store_checkpoints(Seq::new(2, 1), Seq::new(1, 9))), [44, 45]);
    assert_eq!(lock.checkpoints(), (Seq::new(2, 1), Seq::new(1, 9)));
    assert_eq!(changed(&lock, |lock| lock.store_first_noted(Seq::new(1, 4))), [51]);
    assert_eq!(lock.first_noted(), Seq::new(1, 4));
    assert_eq!(changed(&lock, |lock| lock.store_epoch(2, true)), [46]);
    assert_eq!((lock.epoch(), all(&lock)[46]), (Some((2, true)), 2 | 1 << 32));
    lock.store_epoch(u32::MAX, false);
    assert_eq!(lock.epoch(), Some((u32::MAX, false)));
    assert_eq!(changed(&lock, |lock| assert_eq!(lock.bump_wake(), 0)), [WAKE]);
    assert_eq!((WAKE, lock.wake(), lock.bump_wake(), lock.wake()), (47, 1, 1, 2));
}

#[test]
fn where_the_durable_number_s_record_ends_is_one_word() {
    let lock = laid_out();
    assert_eq!(lock.durable_at(), Place::head(0));
    let at = Place { segment: (1 << 24) - 1, at: (1 << 40) - 1 };
    assert_eq!(changed(&lock, |lock| lock.store_durable_at(at)), [48]);
    assert_eq!((all(&lock)[48], lock.durable_at()), (u64::MAX, at));
    lock.store_durable_at(Place { segment: 3, at: 4096 });
    assert_eq!((all(&lock)[48], lock.durable_at()), (3 << 40 | 4096, Place { segment: 3, at: 4096 }));
}

#[test]
fn where_the_checkpoints_commits_records_end_are_a_word_each_the_one_before_stored_first() {
    let lock = laid_out();
    assert_eq!(lock.checkpoint_places(), (Place::head(0), Place::head(0)));
    let (newest, previous) = (Place { segment: 4, at: 900 }, Place { segment: 2, at: 64 });
    assert_eq!(changed(&lock, |lock| lock.store_checkpoint_places(newest, previous)), [49, 50]);
    assert_eq!(*lock.shared().stores.borrow(), [50, 49]);
    assert_eq!(lock.checkpoint_places(), (newest, previous));
    assert_eq!((all(&lock)[49], all(&lock)[50]), (4 << 40 | 900, 2 << 40 | 64));
}

#[test]
#[should_panic(expected = "a place is a word")]
fn a_place_past_a_word_is_refused() {
    laid_out().store_durable_at(Place { segment: 1 << 24, at: 0 });
}

#[test]
fn before_a_session_has_an_epoch_the_word_is_zero_and_says_none() {
    let lock = laid_out();
    assert_eq!(lock.epoch(), None);
}

#[test]
fn the_durable_number_only_rises_and_a_recovery_sets_it_where_it_is() {
    let lock = laid_out();
    assert_eq!(lock.raise_durable(Seq::new(1, 5)), Seq::new(1, 5));
    assert_eq!(lock.raise_durable(Seq::new(1, 3)), Seq::new(1, 5));
    assert_eq!(lock.durable(), Seq::new(1, 5));
    assert_eq!(lock.raise_durable(Seq::new(2, 0)), Seq::new(2, 0));
    // Raised to where it is, it is left there.
    assert_eq!(lock.raise_durable(Seq::new(2, 0)), Seq::new(2, 0));
    // Another raised it between this one's load and its swap, further: the swap is refused, and it looks again
    // and leaves it.
    let word = |seq: Seq| u64::from_le_bytes(seq.to_bytes());
    *lock.shared().between.borrow_mut() = Some((43, word(Seq::new(2, 9))));
    assert_eq!(lock.raise_durable(Seq::new(2, 4)), Seq::new(2, 9));
    assert_eq!(lock.durable(), Seq::new(2, 9));
    // Not as far: the swap is refused, and it raises it from there.
    *lock.shared().between.borrow_mut() = Some((43, word(Seq::new(3, 1))));
    assert_eq!(lock.raise_durable(Seq::new(3, 5)), Seq::new(3, 5));
    assert_eq!(lock.durable(), Seq::new(3, 5));
    // A recovery sets it where it is, lower as well.
    lock.store_durable(Seq::new(1, 1));
    assert_eq!(lock.durable(), Seq::new(1, 1));
}

#[test]
fn the_checkpoint_before_the_newest_is_stored_first() {
    let lock = laid_out();
    lock.store_checkpoints(Seq::new(3, 1), Seq::new(2, 7));
    assert_eq!(*lock.shared().stores.borrow(), [45, 44]);
}

#[test]
fn poison_is_a_bit_of_the_generation_and_a_recovery_raises_it_and_clears_the_bit_in_one_store() {
    let lock = laid_out();
    assert_eq!(lock.generation(), Generation { number: 0, poisoned: false });
    assert_eq!(lock.poison(), Generation { number: 0, poisoned: true });
    assert_eq!((all(&lock)[3], lock.generation()), (1 << 63, Generation { number: 0, poisoned: true }));
    // Poisoned again, it stays so.
    assert_eq!(lock.poison(), Generation { number: 0, poisoned: true });
    assert_eq!((all(&lock)[3], lock.generation()), (1 << 63, Generation { number: 0, poisoned: true }));
    lock.shared().stores.borrow_mut().clear();
    lock.recovered(lock.generation());
    assert_eq!(*lock.shared().stores.borrow(), [3]);
    assert_eq!((all(&lock)[3], lock.generation()), (1, Generation { number: 1, poisoned: false }));
    lock.poison();
    lock.recovered(lock.generation());
    assert_eq!(lock.generation(), Generation { number: 2, poisoned: false });
    // A recovery ended between this one's load and its swap: it poisons the generation there is now.
    *lock.shared().between.borrow_mut() = Some((3, 3));
    assert_eq!(lock.poison(), Generation { number: 3, poisoned: true });
    assert_eq!(all(&lock)[3], 3 | 1 << 63);
}

#[test]
fn what_one_process_stores_another_loads() {
    let machine = Machine::new();
    let (mut one, mut two) = (machine.process(), machine.process());
    let first = LockFile::new(one.shared(LockFile::<hardwood_sim::machine::Words>::WORDS).expect("it is made"));
    first.lay_out(WHICH);
    first.write_words(1, &words());
    first.switch();
    first.store_root(Some((PageNumber::new(9).expect("it is a page"), 2)));
    first.store_committed(Seq::new(7, 9));
    let second = LockFile::new(two.shared(LockFile::<hardwood_sim::machine::Words>::WORDS).expect("it is there"));
    assert!(second.is_laid_out_for(WHICH));
    assert_eq!(second.state(), State { in_use: 1, in_progress: true });
    assert_eq!(second.words(second.state().in_use), words());
    assert_eq!(
        (second.root(), second.committed()),
        (Some((PageNumber::new(9).expect("it is a page"), 2)), Seq::new(7, 9))
    );
}

/// A process stopped before it poisons or raises the durable number returns from each, as its loop of loads and
/// swaps ends; what the living see is as it was.
#[test]
fn a_process_stopped_returns_from_poison_and_from_raising_the_durable_number() {
    let machine = Machine::new();
    let (mut gone, mut living) = (machine.process(), machine.process());
    let dead = LockFile::new(gone.shared(LockFile::<hardwood_sim::machine::Words>::WORDS).expect("it is made"));
    dead.lay_out(WHICH);
    dead.raise_durable(Seq::new(3, 4));
    let alive = LockFile::new(living.shared(LockFile::<hardwood_sim::machine::Words>::WORDS).expect("it is there"));
    machine.kill(gone.me());
    machine.bury(gone.me());
    let _ = dead.poison();
    let _ = dead.raise_durable(Seq::new(5, 6));
    assert!(!alive.generation().poisoned);
    assert_eq!(alive.durable(), Seq::new(3, 4));
}

#[test]
#[should_panic(expected = "another number of words")]
fn memory_of_another_number_of_words_is_refused() {
    let recorded = Recorded::new();
    recorded.words.borrow_mut().push(0);
    let _ = LockFile::new(recorded);
}

#[test]
#[should_panic(expected = "at least one level")]
fn a_root_word_of_no_level_is_refused() {
    laid_out().store_root(Some((PageNumber::new(1).expect("it is a page"), 0)));
}

#[test]
#[should_panic(expected = "at least one level")]
fn a_catalog_of_no_level_is_refused() {
    laid_out().write_words(0, &Words { catalog: Some((child(), 0)), ..words() });
}

#[test]
#[should_panic(expected = "the file's own")]
fn a_space_in_page_zero_is_refused() {
    let space = Spill { page: PageNumber::new(0).expect("it is a page number"), len: 1, hash: [0; 16], head: false };
    laid_out().write_words(0, &Words { space: Some(space), ..words() });
}

#[test]
#[should_panic(expected = "epoch 0 is no session's")]
fn epoch_zero_is_refused() {
    laid_out().store_epoch(0, false);
}

#[test]
fn a_lease_is_three_words_and_then_its_bit() {
    let lock = laid_out();
    assert_eq!(changed(&lock, |lock| assert_eq!(lock.lease(9, (40, 3)), Some(0))), [52, 53, 54, 55]);
    assert_eq!(*lock.shared().stores.borrow(), [53, 54, 55, 52]);
    assert_eq!((all(&lock)[52], &all(&lock)[53..56]), (1, &[9, 40, 3][..]));
    assert_eq!(lock.lease(8, (50, 1)), Some(1));
    assert_eq!(lock.lease(7, (60, 2)), Some(2));
    assert_eq!(lock.leases().collect::<Vec<_>>(), [(0, 9, (40, 3)), (1, 8, (50, 1)), (2, 7, (60, 2))]);
    // The end of one changes its bit and nothing else, and the first that is free is taken next.
    assert_eq!(changed(&lock, |lock| lock.end_lease(1)), [52]);
    assert_eq!(lock.leases().collect::<Vec<_>>(), [(0, 9, (40, 3)), (2, 7, (60, 2))]);
    assert_eq!(lock.lease(6, (70, 5)), Some(1));
    for entry in 3..64 {
        assert_eq!(lock.lease(5, (100 + entry as u64, 1)), Some(entry));
    }
    assert_eq!(changed(&lock, |lock| assert_eq!(lock.lease(4, (1, 1)), None)), [0; 0]);
    assert_eq!(lock.leases().count(), 64);
    assert_eq!(lock.leases().last(), Some((63, 5, (163, 1))));
    assert_eq!(
        all(&lock).len(),
        53 + 3 * 64 + 1 + 3 + 1,
        "the entries, the membership word, D2c's three after them, and the takes"
    );
}

#[test]
fn the_membership_word_is_the_last_and_only_grows_by_one() {
    let lock = laid_out();
    assert_eq!(lock.members(), 0, "laid out at zero");
    assert_eq!(changed(&lock, LockFile::join_members), [245]);
    assert_eq!(changed(&lock, LockFile::join_members), [245]);
    assert_eq!((lock.members(), all(&lock)[245]), (2, 2));
    // It wraps, in 64 bits, only after as many adds: compared for equality, it is never seen to go back.
    lock.shared().store(245, u64::MAX);
    lock.join_members();
    assert_eq!(lock.members(), 0);
}

/// How many times the writer lock has been taken is word 249, laid out at zero: a take adds one to it and to no other
/// word, and says how many there had been, so a process that took it last and finds it as it left it is the only one
/// to have taken it since.
#[test]
fn the_takes_are_word_249_and_a_take_says_how_many_there_had_been() {
    let lock = laid_out();
    let mut found = Vec::new();
    assert_eq!(changed(&lock, |lock| found.push(lock.take())), [249]);
    assert_eq!(changed(&lock, |lock| found.push(lock.take())), [249]);
    assert_eq!((found, all(&lock)[249]), (vec![0, 1], 2));
    // It wraps, in 64 bits, only after as many takes: compared for equality, it is never seen to come back.
    lock.shared().store(249, u64::MAX);
    assert_eq!((lock.take(), all(&lock)[249]), (u64::MAX, 0));
}

/// Why the writer lock is held is word 246, and a mark of it bumps the wake word too; what the newest record carries is
/// word 247; how many wait behind a vouch is word 248, and a mark says to wake them only while it is not zero.
#[test]
fn the_holder_what_was_carried_and_the_waiters_are_a_word_each() {
    let lock = laid_out();
    assert_eq!((lock.holder(), lock.carried(), lock.waiting()), (None, Seq::NONE, 0));
    assert_eq!(changed(&lock, |lock| assert!(!lock.mark(Holder::Vouch), "nobody waits")), [WAKE, 246]);
    assert_eq!((all(&lock)[246], lock.holder()), (1, Some(Holder::Vouch)));
    assert_eq!(changed(&lock, |lock| assert!(!lock.mark(Holder::Other))), [WAKE, 246]);
    assert_eq!((all(&lock)[246], lock.holder()), (2, Some(Holder::Other)));
    assert_eq!(changed(&lock, |lock| lock.store_carried(Seq::new(3, 9))), [247]);
    assert_eq!(lock.carried(), Seq::new(3, 9));
    assert_eq!(changed(&lock, LockFile::begin_waiting), [248]);
    lock.begin_waiting();
    assert_eq!(lock.waiting(), 2);
    assert!(lock.mark(Holder::Other), "two wait");
    lock.end_waiting();
    assert!(lock.mark(Holder::Vouch), "one waits");
    assert_eq!(changed(&lock, LockFile::end_waiting), [248]);
    assert!(!lock.mark(Holder::Other), "nobody waits");
    assert_eq!(lock.waiting(), 0);
}
