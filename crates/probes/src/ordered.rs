//! One side of the store-buffering probe (`tests/ordered.rs`): a store to one of the lock file's words and a load of
//! another, round after round, in step with a side in another process.

use hardwood_kernel::system::Shared;

/// The word both sides count themselves into, each round, before they go on.
pub const ARRIVED: usize = 5;

/// How long one side waits for the other to count itself into a round before it gives up: the other side starting, the
/// longest wait there is, takes well under it.
pub const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(10);

/// Round by round, from the first: count this side in at [`ARRIVED`], wait for the other side to have counted itself
/// in too, store the round's number to `mine`, and load `theirs`. What each load found, a round each.
///
/// The wait spins, and gives the thread up now and then, so that a runner with fewer cores than the two sides goes on.
///
/// # Panics
///
/// Where the other side has not counted itself in within [`GIVE_UP`] of this side's doing so: it is gone, or never
/// began.
pub fn side(words: &impl Shared, mine: usize, theirs: usize, rounds: u64) -> Vec<u64> {
    let mut seen = Vec::with_capacity(usize::try_from(rounds).unwrap_or(0));
    for round in 1..=rounds {
        words.add(ARRIVED, 1);
        let began = std::time::Instant::now();
        let mut spins = 0_u32;
        while words.load(ARRIVED) < 2 * round {
            spins = spins.wrapping_add(1);
            if spins.is_multiple_of(1_000) {
                let arrived = words.load(ARRIVED);
                assert!(
                    began.elapsed() < GIVE_UP,
                    "round {round}: the other side has not counted itself in after {GIVE_UP:?} (ARRIVED is {arrived})"
                );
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
