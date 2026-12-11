//! What beginning a snapshot asks of the system (`cost.snapshot-opens-nothing`): the first snapshot of an attachment
//! opens the data file its hold's readers share, and every snapshot after it, in the process that wrote or in one that
//! only reads, opens no file and maps none, however many commits came between and however far they grew the file.
//! Attached again, after a recovery, the first snapshot opens a store of its own, once.
//!
//! Every call a process makes of the simulated machine is counted by its name ([`counted::Counted`]); a file opened is
//! `data` or `segment`, a map is `shared` or `slots`.

use crate::counted;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Reader};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::Machine;

use counted::{Counted, taken};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Calls that open a file or map one.
const OPENS_OR_MAPS: [&str; 4] = ["data", "segment", "shared", "slots"];

fn opened_or_mapped(asked: &[(&'static str, usize)]) -> Vec<(&'static str, usize)> {
    asked.iter().copied().filter(|(call, _)| OPENS_OR_MAPS.contains(call)).collect()
}

/// Commit `n`: rows of the tree written again, `rows` of them, so that a large `rows` grows the file.
fn rewrite<S: System>(hold: &mut Hold<S>, n: u8, rows: u32) -> Seq {
    let (seq, ()) = hold
        .transact(|db| {
            for key in 0..rows {
                db.put(b"t", &key.to_be_bytes(), &[n; 300])?;
            }
            Ok(())
        })
        .expect("it is committed");
    seq
}

fn first<S: System>(reader: &mut Reader<S>) -> Result<Option<Vec<u8>>, Error> {
    reader.read(|db| db.get(At::Newest, b"t", &0u32.to_be_bytes()).map(|value| value.map(|bytes| bytes[..1].to_vec())))
}

/// In the process that writes: the first snapshot opens the data file once; ten after it, with commits between that
/// grow the file, open nothing and map nothing, and each reads what was newest as it began.
// holds: cost.snapshot-opens-nothing
#[test]
fn a_snapshot_after_the_first_opens_and_maps_nothing_in_the_process_that_writes() {
    let machine = Machine::new();
    let (system, calls) = Counted::new(machine.process());
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, 1, 6);
    taken(&calls);
    let mut readers = vec![hold.read().expect("it starts")];
    assert_eq!(
        opened_or_mapped(&taken(&calls)),
        [("data", 1), ("slots", 1)],
        "the first snapshot opens the store its readers share and makes the block its slot is in"
    );
    let len = machine.process().data().expect("it is there").len();
    for n in 2..12u8 {
        rewrite(&mut hold, n, if n % 3 == 0 { 2_000 } else { 6 });
        taken(&calls);
        readers.push(hold.read().expect("it starts"));
        let asked = taken(&calls);
        assert_eq!(opened_or_mapped(&asked), [], "snapshot {n} opens and maps nothing: it asked {asked:?}");
    }
    assert!(machine.process().data().expect("it is there").len() > len, "the commits between grew the file");
    for (at, reader) in readers.iter_mut().enumerate() {
        assert_eq!(first(reader), Ok(Some(vec![at as u8 + 1])), "snapshot {at} reads what was newest as it began");
    }
}

/// In a process that only reads: the same, its first snapshot opening the data file once and none after it opening or
/// mapping anything while another process commits.
// holds: cost.snapshot-opens-nothing
#[test]
fn a_snapshot_after_the_first_opens_and_maps_nothing_in_a_process_that_only_reads() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut writer, 1, 6);
    let (system, calls) = Counted::new(machine.process());
    let mut other = Hold::join(system, WHICH, LEAST, 1).expect("it is laid out");
    taken(&calls);
    let mut readers = vec![other.read().expect("it starts")];
    assert_eq!(opened_or_mapped(&taken(&calls)).iter().filter(|(call, _)| *call == "data").count(), 1);
    for n in 2..12u8 {
        rewrite(&mut writer, n, if n % 3 == 0 { 2_000 } else { 6 });
        taken(&calls);
        readers.push(other.read().expect("it starts"));
        let asked = taken(&calls);
        assert_eq!(opened_or_mapped(&asked), [], "snapshot {n} opens and maps nothing: it asked {asked:?}");
    }
    for (at, reader) in readers.iter_mut().enumerate() {
        assert_eq!(first(reader), Ok(Some(vec![at as u8 + 1])), "snapshot {at} reads what was newest as it began");
    }
}

/// Attached again after a recovery: a snapshot of the attachment before is expired, the first snapshot after opens a
/// store of its own once, and the next opens nothing.
// holds: cost.snapshot-opens-nothing
#[test]
fn attached_again_the_first_snapshot_opens_a_store_once_and_the_next_nothing() {
    let machine = Machine::new();
    let (system, calls) = Counted::new(machine.process());
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, 1, 6);
    let mut before = hold.read().expect("it starts");
    hold.lock_file().poison();
    hold.recover().expect("it recovers");
    assert_eq!(first(&mut before), Err(Error::Expired), "a snapshot of the attachment before is expired");
    taken(&calls);
    let mut after = hold.read().expect("it starts");
    let asked = opened_or_mapped(&taken(&calls));
    assert_eq!(asked.iter().filter(|(call, _)| *call == "data").count(), 1, "it opens a store: {asked:?}");
    let mut next = hold.read().expect("it starts");
    assert_eq!(opened_or_mapped(&taken(&calls)), [], "the next snapshot opens and maps nothing");
    assert_eq!((first(&mut after), first(&mut next)), (Ok(Some(vec![1])), Ok(Some(vec![1]))));
}
