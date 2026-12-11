//! The lock file's words are sequentially consistent between processes (`system::Shared`): no load passes a store made
//! before it. D2c rests on it twice over: a taker of the writer lock stores why it holds it and then loads the durable
//! number, while a sync stores the durable number and then loads why the lock is held; and a marker stores the holder
//! word and then loads how many wait, while a waiter adds itself and then loads the holder word. With either load
//! passing its own store, each side could miss the other.
//!
//! What is held is the store-buffering test: two mappings of the one lock file, as two processes have, on two threads.
//! In each round one stores to a word and loads another, and the other does the same the other way round. Sequential
//! consistency forbids both loads missing both stores. A load allowed to pass a store, as an acquire load after a
//! release store may on x86 and on ARM with `rcpc`, finds that outcome within a few thousand rounds.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_kernel::system::{Shared, System};
use hardwood_sys::Directory;

/// How many rounds: a few hundred milliseconds, many times what a load that passes a store needs to be seen.
const ROUNDS: u64 = 400_000;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-sys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Two mappings of one lock file, a thread each: in round `n` one stores `n` to word 3 and loads word 4, and the other
/// stores `n` to word 4 and loads word 3. In no round do both loads find what was there before the round.
#[test]
fn no_load_of_the_lock_files_words_passes_a_store_before_it() {
    let dir = fresh("ordered");
    let (mut one, mut two) = (Directory::open(&dir).expect("there"), Directory::open(&dir).expect("there"));
    let (a, b) = (one.shared(8).expect("made"), two.shared(8).expect("there"));
    // Both start each round together: each counts itself in, and spins until the other has, so that the two stores
    // of a round are made as near together as the threads can.
    let arrived = Arc::new(AtomicU64::new(0));
    let side = |words: hardwood_sys::Words, mine: usize, theirs: usize, arrived: Arc<AtomicU64>| {
        move || {
            let mut seen = Vec::with_capacity(ROUNDS as usize);
            for round in 1..=ROUNDS {
                arrived.fetch_add(1, Ordering::SeqCst);
                // Spun, and the thread given up now and then, so that a runner with fewer cores than threads goes on.
                let mut spins = 0_u32;
                while arrived.load(Ordering::SeqCst) < 2 * round {
                    spins += 1;
                    if spins.is_multiple_of(1_000) {
                        std::thread::yield_now();
                    } else {
                        std::hint::spin_loop();
                    }
                }
                words.store(mine, round);
                seen.push(words.load(theirs));
            }
            seen
        }
    };
    let first = std::thread::spawn(side(a, 3, 4, Arc::clone(&arrived)));
    let second = std::thread::spawn(side(b, 4, 3, Arc::clone(&arrived)));
    let (first, second) = (first.join().expect("it ran"), second.join().expect("it ran"));
    // A load found the other's store of its round, or a later one's; what it found before the round is less.
    let both_missed = (1..=ROUNDS)
        .filter(|&round| first[(round - 1) as usize] < round && second[(round - 1) as usize] < round)
        .count();
    let one_missed = (1..=ROUNDS).filter(|&round| first[(round - 1) as usize] < round).count();
    eprintln!(
        "ordered: {ROUNDS} rounds, the first missed the second's store in {one_missed}, both missed in {both_missed}"
    );
    assert_eq!(both_missed, 0, "in {both_missed} of {ROUNDS} rounds both loads passed the stores before them");
    // The rounds raced: each side sometimes loaded before the other stored, so the test was one of order, not of turns.
    assert!(one_missed > 0, "the first never loaded before the second stored: the rounds did not race");
    drop((one, two));
    let _ = std::fs::remove_dir_all(&dir);
}
