//! How often a journal segment is made (W22): a making is a file made, grown, its header written and synced, and
//! the directory synced, and it falls on the commit whose record does not fit. The door makes segments of
//! [`SEGMENT`], where it made them of [`LEAST`], and a writer fills each until a record and a seal no longer fit, so
//! that a run appending `J` bytes of journal makes no more than `J / (SEGMENT - LEAST) + 1` of them.

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::{LEAST, SEGMENT};
use hardwood_sim::machine::Machine;

const WHICH: [u8; 16] = *b"segments made, d";

/// The value each commit puts: about the bytes of journal a reply appended to takes in a flush.
const VALUE: usize = 300 << 10;

/// A writer that makes segments of `size`, after `commits` commits of one put of [`VALUE`] each: the segments it
/// made after the first, and the bytes of journal one such commit takes.
fn made(size: u64, commits: u32) -> (u64, u64) {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), 4096, WHICH, size, 1).expect("it is made");
    let value = vec![7; VALUE];
    let mut record = 0;
    for n in 0..commits {
        let before = hold.journal().tail();
        hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &value).map(|_| ())).expect("it is committed");
        let after = hold.journal().tail();
        if after.segment == before.segment {
            record = after.at - before.at;
        }
    }
    (hold.journal().tail().segment, record)
}

/// 60 commits of 300 KiB, 18 MiB of journal: at the door's segments one making, where at the least there were 19.
/// Written before the run, from the rule that a segment takes records while one and a seal fit: a segment of
/// `LEAST` holds three of these records and a few small ones, and one of `SEGMENT` holds 54.
// holds: cost.segment-made-once-in-fifteen-mib
#[test]
fn a_segment_is_made_once_in_fifteen_mib_of_journal() {
    let commits = 60;
    let (at_the_least, record) = made(LEAST, commits);
    assert_eq!(at_the_least, 19, "segments made at the least, each holding three records of {record} bytes");
    let (made, record) = made(SEGMENT, commits);
    assert_eq!(made, 1, "segments made at the door's size, each holding 54 records of {record} bytes");
    let journal = u64::from(commits) * record;
    assert!(made <= journal / (SEGMENT - LEAST) + 1, "{made} made for {journal} bytes of journal");
}
