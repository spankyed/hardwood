//! One round of waiting for durability (`Hold::sync`, what the door's `wait_durable` asks) syncs the journal once
//! for every commit it makes durable, and the data file never: `cost.one-sync-a-round`. Every call a round makes of
//! the system is counted by its kind and by the file it is of, with nothing else running, and the counts are the
//! figures written here before they were read.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Each call asked for, by what it is and what it is of, and how many times.
type Asked = Rc<RefCell<BTreeMap<String, u64>>>;

fn ask(asked: &Asked, call: String) {
    *asked.borrow_mut().entry(call).or_default() += 1;
}

/// A process whose every call is counted.
struct Counted {
    process: Process,
    asked: Asked,
}

/// A file of that process: the data file, or a segment by its number.
struct Of {
    file: <Process as System>::File,
    name: String,
    asked: Asked,
}

impl File for Of {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        ask(&self.asked, format!("read {}", self.name));
        self.file.copy_out(at, into)
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        ask(&self.asked, format!("read {}", self.name));
        self.file.compare(at, len, with)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        ask(&self.asked, format!("write {}", self.name));
        self.file.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        ask(&self.asked, format!("grow {}", self.name));
        self.file.grow(len)
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        ask(&self.asked, format!("punch {}", self.name));
        self.file.punch(at, len)
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        ask(&self.asked, format!("cut {}", self.name));
        self.file.cut(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        ask(&self.asked, format!("sync {}", self.name));
        self.file.sync()
    }

    fn syncs(&self) -> bool {
        self.file.syncs()
    }
}

impl System for Counted {
    type File = Of;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Of, Fault> {
        ask(&self.asked, "open data".into());
        Ok(Of { file: self.process.data()?, name: "data".into(), asked: Rc::clone(&self.asked) })
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        ask(&self.asked, "list segments".into());
        self.process.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Of>, Fault> {
        ask(&self.asked, format!("open segment {number}"));
        let name = format!("segment {number}");
        Ok(self.process.segment(number, make)?.map(|file| Of { file, name, asked: Rc::clone(&self.asked) }))
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        ask(&self.asked, format!("delete segment {number}"));
        self.process.delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        ask(&self.asked, "sync directory".into());
        self.process.sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        ask(&self.asked, "shared".into());
        self.process.shared(words)
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        ask(&self.asked, "slots".into());
        self.process.slots(of, block, words)
    }

    fn me(&self) -> u64 {
        self.process.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        ask(&self.asked, "others".into());
        self.process.others()
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        ask(&self.asked, "forget".into());
        self.process.forget(other)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        ask(&self.asked, format!("lock {which:?}"));
        self.process.lock(which, how, wait)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        ask(&self.asked, format!("unlock {which:?}"));
        self.process.unlock(which)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        ask(&self.asked, "wait".into());
        self.process.wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        ask(&self.asked, "wake".into());
        self.process.wake(word)
    }

    fn now(&self) -> u64 {
        self.process.now()
    }
}

/// What `commits` commits of a row each asked of the system, and then what one round asked, in a database whose
/// journal is the one segment it was made with. With `checkpoint`, a checkpoint is taken between the two, and what
/// it asked is the third.
fn counted(commits: u32, checkpoint: bool) -> [BTreeMap<String, u64>; 3] {
    let machine = Machine::new();
    let asked = Asked::default();
    let counted = Counted { process: machine.process(), asked: Rc::clone(&asked) };
    let mut hold = Hold::make(counted, PAGE, WHICH, LEAST, 1).expect("it is made");
    // The first round syncs what making the database wrote, so that what is counted is the commits' alone.
    hold.sync().expect("it syncs");
    asked.borrow_mut().clear();
    for n in 0..commits {
        hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[1; 64])).expect("it is committed");
    }
    let committing = asked.take();
    if checkpoint {
        assert!(hold.checkpoint().expect("it is taken").is_some());
    }
    let checkpointing = asked.take();
    let committed = hold.lock_file().committed();
    assert_eq!(hold.sync(), Ok(committed), "the round makes every commit durable");
    let round = asked.take();
    assert_eq!(machine.process().segments(), Ok(vec![0]), "the journal is one segment");
    [committing, round, checkpointing]
}

fn round(commits: u32) -> BTreeMap<String, u64> {
    let [_, round, _] = counted(commits, false);
    round
}

fn syncs(asked: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    asked.iter().filter(|(call, _)| call.starts_with("sync ")).map(|(call, n)| (call.clone(), *n)).collect()
}

/// Of what a round asked for, the syncs and the calls that change a file or the directory: what the claim is of. A
/// wake, which a round asks as it lets the sync lock go, changes no file.
fn syncs_and_changes(asked: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    asked
        .iter()
        .filter(|(call, _)| {
            !call.starts_with("read ") && !call.starts_with("lock ") && !call.starts_with("unlock ") && *call != "wake"
        })
        .map(|(call, n)| (call.clone(), *n))
        .collect()
}

#[test]
fn a_round_of_waiting_for_durability_syncs_the_journal_once_however_many_commits_it_makes_durable() {
    for commits in [1, 10, 100] {
        let asked = round(commits);
        // Written before it was read: one sync, of the segment the commits lie in, and nothing else that syncs or
        // changes a file, the data file above all, but the record that vouches for what it made durable: one write
        // of the segment, after the sync and not synced (D2c).
        let expected = BTreeMap::from([("sync segment 0".to_string(), 1), ("write segment 0".to_string(), 1)]);
        assert_eq!(syncs_and_changes(&asked), expected, "{commits} commits: everything it asked for was {asked:?}");
    }
}

#[test]
fn a_round_asks_for_the_same_calls_whatever_the_number_of_commits() {
    // Every call, not only syncs: what a round asks for does not grow with the commits it makes durable.
    let one = round(1);
    assert_eq!(round(10), one);
    assert_eq!(round(100), one);
}

#[test]
fn a_commit_syncs_nothing_of_its_own() {
    for commits in [1, 10, 100] {
        let [committing, _, _] = counted(commits, false);
        assert_eq!(syncs(&committing), BTreeMap::new(), "{commits} commits: {committing:?}");
    }
}

#[test]
fn a_checkpoint_s_syncs_are_its_own_and_the_round_after_it_still_syncs_once() {
    let [_, round, checkpointing] = counted(10, true);
    // Written before it was read: a checkpoint syncs the data file its tree is in, once.
    assert_eq!(syncs(&checkpointing).get("sync data"), Some(&1), "a checkpoint asked for {checkpointing:?}");
    assert_eq!(syncs(&round).get("sync data"), None, "the round syncs no data file: {round:?}");
    assert!(syncs(&round).values().all(|n| *n <= 1), "nor any file twice: {round:?}");
}

/// A wait for a number of an earlier epoch (`Hold::sync_to`, the door's `wait_durable`) syncs to the newest epoch's
/// first commit, which says where the epoch before ended, and not to the number, which is durable already: one that
/// synced to the number found the durable number past it, synced nothing, and left it unanswered for as long as it
/// waited (issue 370; `crates/models/src/epochs.rs`, a wait that syncs to an earlier epoch's number). It costs what
/// any round does: one sync of the journal, and none of the data file.
#[test]
fn a_wait_for_a_number_of_an_earlier_epoch_syncs_the_journal_once_and_is_answered() {
    use hardwood_format::seq::Seq;
    use hardwood_kernel::commit::Durability;
    let machine = Machine::new();
    let asked = Asked::default();
    let counted = Counted { process: machine.process(), asked: Rc::clone(&asked) };
    let mut hold = Hold::make(counted, PAGE, WHICH, LEAST, 1).expect("it is made");
    let (one, _) = hold.transact(|db| db.put(b"t", b"k", b"1")).expect("it is committed");
    assert_eq!(hold.sync(), Ok(one));
    hold.begin_epoch(2, Some((one.epoch(), one.place()))).expect("it begins");
    let (two, _) = hold.transact(|db| db.put(b"t", b"k", b"2")).expect("it is committed");
    assert_eq!((one, two), (Seq::new(1, 2), Seq::new(2, 2)));
    assert!(hold.lock_file().durable() >= one, "the number is past, compared");
    assert_eq!(hold.durable(one), Ok(Durability::NotYet), "its epoch's end is not believed yet");
    asked.borrow_mut().clear();
    assert_eq!(hold.sync_to(one), Ok(two), "the round syncs every commit it notes");
    let waited = asked.take();
    // Written before it was read: one sync, of the segment the commits lie in, and nothing else that changes a file
    // but the record that vouches for what the round made durable, written after it and not synced (D2c).
    let expected = BTreeMap::from([("sync segment 0".to_string(), 1), ("write segment 0".to_string(), 1)]);
    assert_eq!(syncs_and_changes(&waited), expected, "everything it asked for was {waited:?}");
    assert_eq!(hold.durable(one), Ok(Durability::Durable));
    assert_eq!(hold.sync_to(one), Ok(two), "and a wait after is answered by the number");
    assert_eq!(syncs(&asked.take()), BTreeMap::new(), "with nothing synced");
    // A commit made since is not what answers the number, and a wait for it does not sync that.
    let (three, _) = hold.transact(|db| db.put(b"t", b"k", b"3")).expect("it is committed");
    asked.borrow_mut().clear();
    assert_eq!(hold.sync_to(one), Ok(two), "answered by the epoch's first commit, durable");
    assert_eq!(syncs(&asked.take()), BTreeMap::new(), "with {three:?} left unsynced");
}
