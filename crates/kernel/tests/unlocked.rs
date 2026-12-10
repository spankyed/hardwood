//! An open that writes nothing (`docs/design.md`, Read-only media; `models::read_only`), over the simulated machine
//! seen through a mount that is read-only: the data file, the journal's segments and each segment that is there are
//! opened, and only read. Every other call is refused, as a file system mounted read-only refuses it, and counted:
//! an open and its reads ask for none of them.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Bound;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Unlocked};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::store;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// What a file system mounted read-only answers a call that would change it: `EROFS`.
const READ_ONLY: Fault = Fault::Io(30);

/// Each call refused, by name, and how many times it was asked for.
type Asked = Rc<RefCell<BTreeMap<&'static str, u64>>>;

fn refused(asked: &Asked, call: &'static str) -> Fault {
    *asked.borrow_mut().entry(call).or_default() += 1;
    READ_ONLY
}

/// A process that sees the database's directory through a mount that is read-only.
struct Mounted {
    process: Process,
    asked: Asked,
}

impl Mounted {
    fn new(machine: &Machine) -> (Mounted, Asked) {
        let asked = Asked::default();
        (Mounted { process: machine.process(), asked: Rc::clone(&asked) }, asked)
    }
}

/// A file of that mount: read as it is, and never changed.
struct Seen {
    file: <Process as System>::File,
    asked: Asked,
}

impl File for Seen {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.file.copy_out(at, into)
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.file.compare(at, len, with)
    }

    fn write(&mut self, _: u64, _: &[u8]) -> Result<(), Fault> {
        Err(refused(&self.asked, "write"))
    }

    fn grow(&mut self, _: u64) -> Result<(), Fault> {
        Err(refused(&self.asked, "grow"))
    }

    fn punch(&mut self, _: u64, _: u64) -> Result<(), Fault> {
        Err(refused(&self.asked, "punch"))
    }

    fn cut(&mut self, _: u64) -> Result<(), Fault> {
        Err(refused(&self.asked, "cut"))
    }

    fn sync(&mut self) -> Result<(), Fault> {
        Err(refused(&self.asked, "sync"))
    }

    fn syncs(&self) -> bool {
        self.file.syncs()
    }
}

impl System for Mounted {
    type File = Seen;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Seen, Fault> {
        // The machine's makes the file where it is not there, which a mount that is read-only cannot: so it is
        // asked for only where it is.
        assert!(!self.process.machine().names().is_empty(), "there is a database to open");
        Ok(Seen { file: self.process.data()?, asked: Rc::clone(&self.asked) })
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.process.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Seen>, Fault> {
        if make {
            return Err(refused(&self.asked, "segment made"));
        }
        Ok(self.process.segment(number, false)?.map(|file| Seen { file, asked: Rc::clone(&self.asked) }))
    }

    fn delete_segment(&mut self, _: u64) -> Result<(), Fault> {
        Err(refused(&self.asked, "delete_segment"))
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        Err(refused(&self.asked, "sync_directory"))
    }

    fn shared(&mut self, _: usize) -> Result<Self::Shared, Fault> {
        Err(refused(&self.asked, "shared"))
    }

    fn slots(&mut self, _: u64, _: u32, _: usize) -> Result<Option<Self::Shared>, Fault> {
        Err(refused(&self.asked, "slots"))
    }

    fn me(&self) -> u64 {
        self.process.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        Err(refused(&self.asked, "others"))
    }

    fn forget(&mut self, _: u64) -> Result<(), Fault> {
        Err(refused(&self.asked, "forget"))
    }

    fn lock(&mut self, _: Lock, _: How, _: bool) -> Result<bool, Fault> {
        Err(refused(&self.asked, "lock"))
    }

    fn unlock(&mut self, _: Lock) -> Result<(), Fault> {
        Err(refused(&self.asked, "unlock"))
    }

    fn wait(&self, _: usize, _: u64, _: u64) -> Result<(), Fault> {
        Err(refused(&self.asked, "wait"))
    }

    fn wake(&self, _: usize) -> Result<(), Fault> {
        Err(refused(&self.asked, "wake"))
    }

    fn now(&self) -> u64 {
        self.process.now()
    }
}

fn key(n: u32) -> Vec<u8> {
    format!("key {n:05}").into_bytes()
}

/// Rows, each a key and its value.
type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// Every row of tree `t`, as the open reads it.
fn read_all(unlocked: &mut Unlocked<Mounted>) -> Result<Rows, Error> {
    unlocked.read(|db| match db.scan(At::Writing, b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX) {
        // A database whose writer never made the tree has none.
        Err(tree::Error::NoSuchTree) => Ok(Vec::new()),
        rows => rows,
    })
}

/// What the writer committed: `n` rows, each its own commit.
fn expected(n: u32) -> Rows {
    (0..n).map(|n| (key(n), n.to_le_bytes().to_vec())).collect()
}

/// A writer commits `rows` rows, one a commit, and takes a checkpoint after the first `checkpointed` of them if
/// there are any; then it syncs, and the machine loses its power with the writer never closing. With the commit
/// the checkpoint is of.
fn written(rows: u32, checkpointed: Option<u32>) -> (Machine, Seq) {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut on = Seq::NONE;
    for n in 0..rows {
        hold.transact(|db| db.put(b"t", &key(n), &n.to_le_bytes())).expect("it is committed");
        if checkpointed == Some(n + 1) {
            on = hold.checkpoint().expect("it is taken").expect("there is a commit to take it of");
        }
    }
    hold.sync().expect("it syncs");
    machine.restart(7);
    drop(hold);
    (machine, on)
}

#[test]
fn an_open_that_writes_nothing_reads_every_durable_commit_past_its_checkpoint_and_asks_for_no_change() {
    for (rows, checkpointed) in [(40, None), (40, Some(1)), (40, Some(25)), (40, Some(40)), (0, None)] {
        let (machine, on) = written(rows, checkpointed);
        let (mounted, asked) = Mounted::new(&machine);
        let mut unlocked = Unlocked::open(mounted, WHICH, LEAST).expect("it opens");
        assert_eq!(unlocked.on(), on, "{rows} rows, a checkpoint after {checkpointed:?}: it stands on the newest");
        for _ in 0..3 {
            assert_eq!(read_all(&mut unlocked), Ok(expected(rows)), "{rows} rows, checkpointed after {checkpointed:?}");
        }
        assert_eq!(*asked.borrow(), BTreeMap::new(), "nothing that changes the directory or a file is asked for");
    }
}

#[test]
fn a_read_is_answered_while_its_checkpoint_is_the_newest_or_the_one_before_and_expires_after() {
    let (machine, on) = written(40, Some(10));
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, LEAST).expect("it opens");
    assert_eq!(unlocked.on(), on);
    // A writer through another mount, which the open does not know is there.
    let mut writer = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    writer.transact(|db| db.put(b"t", &key(40), b"more")).expect("it is committed");
    assert!(writer.checkpoint().expect("it is taken").is_some());
    // Its checkpoint is now the one before the newest: what it reads is not given out again, and it reads what it
    // read when it opened, none of what the writer did since.
    assert_eq!(read_all(&mut unlocked), Ok(expected(40)), "its checkpoint is the one before the newest");
    writer.transact(|db| db.put(b"t", &key(41), b"more")).expect("it is committed");
    assert!(writer.checkpoint().expect("it is taken").is_some());
    // Two checkpoints on: whatever it read, the read expired.
    assert_eq!(read_all(&mut unlocked), Err(Error::Expired), "two checkpoints past its own");
    // Opened again, it reads what the writer did.
    let (mounted, _) = Mounted::new(&machine);
    let mut again = Unlocked::open(mounted, WHICH, LEAST).expect("it opens");
    let mut all = expected(40);
    all.extend([(key(40), b"more".to_vec()), (key(41), b"more".to_vec())]);
    assert_eq!(read_all(&mut again), Ok(all));
    assert_eq!(*asked.borrow(), BTreeMap::new());
}

/// Bytes over every page of the data file but its first from `pages` on, written by a process of the machine's.
fn written_wrong(machine: &Machine, pages: impl Iterator<Item = u64>) {
    let mut data = machine.process().data().expect("it is there");
    for page in pages.filter(|page| *page > 0) {
        data.write(page * u64::from(PAGE), &[0xA5; PAGE as usize]).expect("it is written");
    }
}

fn pages_of(machine: &Machine) -> Vec<Vec<u8>> {
    let bytes = machine.bytes(Name::Data).expect("there is a data file");
    bytes.chunks(PAGE as usize).map(<[u8]>::to_vec).collect()
}

#[test]
fn a_page_written_wrong_under_a_checkpoint_still_the_newest_is_damage_and_not_expiry() {
    // More leaves than a store keeps, so that a read after the open reads pages from the file again.
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..2_000u32 {
        hold.transact(|db| db.put(b"t", &key(n), &[7; 900])).expect("it is committed");
    }
    assert!(hold.checkpoint().expect("it is taken").is_some());
    hold.sync().expect("it syncs");
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, LEAST).expect("it opens");
    let pages = pages_of(&machine).len() as u64;
    written_wrong(&machine, 0..pages);
    let read = read_all(&mut unlocked);
    assert!(
        matches!(
            read,
            Err(Error::Tree(tree::Error::Store(store::Error::Damaged { .. } | store::Error::NotTheChild { .. })))
        ),
        "its checkpoint is the newest, so a page not what its parent names is damage: {read:?}"
    );
    assert_eq!(*asked.borrow(), BTreeMap::new());
    drop(hold);
}

#[test]
fn an_open_whose_newest_checkpoint_does_not_verify_stands_on_the_one_before_and_replays_past_it() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..20 {
        hold.transact(|db| db.put(b"t", &key(n), &n.to_le_bytes())).expect("it is committed");
    }
    let before = hold.checkpoint().expect("it is taken").expect("of a commit");
    let then = pages_of(&machine);
    for n in 20..40 {
        hold.transact(|db| db.put(b"t", &key(n), &n.to_le_bytes())).expect("it is committed");
    }
    let newest = hold.checkpoint().expect("it is taken").expect("of a commit");
    hold.sync().expect("it syncs");
    machine.restart(7);
    drop(hold);
    // Every page written since the checkpoint before, which the newest's tree has and the one before's does not.
    let now = pages_of(&machine);
    let since = (0..now.len()).filter(|at| then.get(*at) != Some(&now[*at])).map(|at| at as u64);
    written_wrong(&machine, since);
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, LEAST).expect("it opens");
    assert_ne!(newest, before);
    assert_eq!(unlocked.on(), before, "the newest's tree does not verify");
    assert_eq!(read_all(&mut unlocked), Ok(expected(40)), "and every commit past the one before is replayed");
    assert_eq!(*asked.borrow(), BTreeMap::new());
}
