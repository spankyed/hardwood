//! What D2c assumes of the lock file's words on each system: they are sequentially consistent between processes, as
//! `system::Shared` says, so that no load passes a store made before it. D2c rests on it twice over. A taker of the
//! writer lock stores why it holds it and then loads the durable number, while a sync stores the durable number and
//! then loads why the lock is held. And a marker stores the holder word and then loads how many wait, while a waiter
//! adds itself and then loads the holder word. With a load passing its own store, each side could miss the other.
//!
//! What is run is the store-buffering test, between this process and a `hardwood-probe order` it starts, each with its
//! own mapping of the one lock file. In round `n` this side stores `n` to word 3 and loads word 4, and the other
//! stores `n` to word 4 and loads word 3. Sequential consistency forbids both loads missing both stores.
//!
//! What it can tell on each system, as read by hand-weakened copies of `hardwood-sys`'s words:
//! - On x86 (the Linux and Windows runners), a store weakened to release is a plain store, and a load after it
//!   passes it within the run: both missing is seen.
//! - On ARM (the macOS runner), a release store and an acquire load together are seen the same way. A release store
//!   before a load that is still sequentially consistent is ordered by the hardware all the same, so there is nothing
//!   to see there, and nothing wrong.

use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use hardwood_kernel::system::System as _;
use hardwood_probes::ordered;
use hardwood_sys::Directory;

/// How many rounds: well under a second, and many times what a load that passes a store needs to be seen.
const ROUNDS: u64 = 400_000;

// holds: sys.shared-words-ordered
#[test]
fn no_load_of_the_lock_files_words_passes_a_store_before_it_between_processes() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ordered-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut directory = Directory::open(&dir).expect("there");
    let words = directory.shared(8).expect("made");
    let mut other = Command::new(env!("CARGO_BIN_EXE_hardwood-probe"))
        .args(["order", dir.to_str().expect("the path is text"), &ROUNDS.to_string()])
        .stdout(Stdio::piped())
        .spawn()
        .expect("the other side starts");
    let mine = ordered::side(&words, 3, 4, ROUNDS);
    let mut said = String::new();
    other.stdout.take().expect("piped").read_to_string(&mut said).expect("it says what it saw");
    assert!(other.wait().expect("it ends").success(), "the other side failed");
    let theirs: Vec<u64> = said.lines().map(|line| line.parse().expect("a number")).collect();
    assert_eq!((mine.len(), theirs.len()), (ROUNDS as usize, ROUNDS as usize), "a load a round, each side");
    // A load found the other's store of its round or a later one's; what it found from before the round is less.
    let missed = |seen: &[u64]| -> Vec<bool> { seen.iter().zip(1..).map(|(&found, round)| found < round).collect() };
    let (mine, theirs) = (missed(&mine), missed(&theirs));
    let both = mine.iter().zip(&theirs).filter(|&(&a, &b)| a && b).count();
    let either = mine.iter().zip(&theirs).filter(|&(&a, &b)| a || b).count();
    eprintln!(
        "ordered: {ROUNDS} rounds between two processes, a load missed the other's store in {either}, both in {both}"
    );
    assert_eq!(both, 0, "in {both} of {ROUNDS} rounds both loads passed the stores before them");
    // The rounds raced: in some, one side loaded before the other had stored, so what was held is an order and not
    // turns taken.
    assert!(either > 0, "no load ever came before the other side's store: the rounds did not race");
    drop(directory);
    let _ = std::fs::remove_dir_all(&dir);
}
