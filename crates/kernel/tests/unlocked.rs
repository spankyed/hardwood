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
use hardwood_kernel::journal::{LEAST, Place};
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

/// A segment of twice the least, so that a few hundred small commits stay in one and what a writer appends is where
/// its tail moved.
const SEGMENT: u64 = 2 * LEAST;

/// A record that vouches (D2c): its header alone.
const VOUCH: u64 = 40;

/// Make `k` commits of a row each, the `n`th on, each synced or not, and say how many bytes the journal grew by.
fn appended<S: System>(hold: &mut Hold<S>, n: &mut u32, k: u32, synced: bool) -> u64 {
    let from = hold.journal().tail();
    for _ in 0..k {
        hold.transact(|db| db.put(b"t", &key(*n), &n.to_le_bytes())).expect("it is committed");
        *n += 1;
        if synced {
            hold.sync().expect("it syncs");
        }
    }
    let to = hold.journal().tail();
    assert_eq!(from.segment, to.segment, "in one segment");
    to.at - from.at
}

/// What a read reads of the journal (D2b): again, what lies from the end of the newest commit a record read names
/// durable to where the last reading ended, held to the chain hash it had there; and on from there, what was appended
/// since. A record of W bytes read costs W and the four bytes of the length before the next, and a reading ends on four
/// more. Written before it was read, with each commit synced before the next is made, so that each record names the
/// commit before it durable: with nothing appended, each read alike, the last record and eight bytes, under 200 bytes,
/// where the check before read the journal again from its first segment, as the open did; with k commits appended,
/// that and those k records and four bytes more for each. With k commits made and not synced, each names durable the
/// last synced, so every read reads them again, and four bytes for each and four more, until a commit made after a
/// sync names them durable; and then a read with nothing appended is as before.
///
/// With D2c, each sync that leaves every commit durable appends a record that vouches, of [`VOUCH`] bytes, so the last
/// record read again is that, and each synced commit appended is two records, four bytes more for the second. Written
/// before it was read: the commits not synced are read again with the vouch before them, and the sync that names
/// them durable appends one, read with the commit after it and that commit's.
#[test]
fn a_read_reads_again_what_no_record_vouches_was_synced_and_on_from_where_the_last_ended() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, SEGMENT, 1).expect("it is made");
    let mut n = 0u32;
    appended(&mut hold, &mut n, 40, true);
    assert!(hold.checkpoint().expect("it is taken").is_some());
    appended(&mut hold, &mut n, 20, true);
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, SEGMENT).expect("it opens");
    let opened = unlocked.journal_read();
    let read = |unlocked: &mut Unlocked<Mounted>| {
        let before = unlocked.journal_read();
        unlocked.read(|db| db.get(At::Writing, b"t", &key(7))).expect("it is read");
        unlocked.journal_read() - before
    };
    let idle: Vec<u64> = (0..5).map(|_| read(&mut unlocked)).collect();
    eprintln!("unlocked: the open read {opened} bytes of the journal; a read with nothing appended {idle:?}");
    assert!(idle.iter().all(|bytes| *bytes == idle[0]) && idle[0] < 200, "{idle:?}");
    for k in [1u32, 3, 10] {
        let base = read(&mut unlocked);
        // Each commit's record here is as long as the last, so a reading that ended where the last did reads as much.
        assert_eq!(base, idle[0], "it read on from where the last reading ended");
        let bytes_appended = appended(&mut hold, &mut n, k, true);
        let bytes = read(&mut unlocked);
        eprintln!(
            "unlocked: {k} commits appended, {bytes_appended} bytes: a read read {bytes}, with nothing appended {base}"
        );
        assert_eq!(bytes, base + bytes_appended + 8 * u64::from(k), "{k} commits, each with its vouch");
    }
    let base = read(&mut unlocked);
    let unsynced = appended(&mut hold, &mut n, 3, false);
    assert_eq!(read(&mut unlocked), base + unsynced + 12, "3 commits appended and not synced");
    let again: Vec<u64> = (0..3).map(|_| read(&mut unlocked)).collect();
    eprintln!("unlocked: 3 commits not synced, {unsynced} bytes: each read after read {again:?}");
    assert!(again.iter().all(|bytes| *bytes == unsynced + 20 + VOUCH), "{again:?}");
    hold.sync().expect("it syncs");
    let vouching = appended(&mut hold, &mut n, 1, true);
    assert_eq!(
        read(&mut unlocked),
        unsynced + vouching + 2 * VOUCH + 32,
        "the vouch and the three again, the sync's vouch, and the commit and its vouch"
    );
    assert_eq!(read(&mut unlocked), idle[0], "and then as before");
    assert_eq!(*asked.borrow(), BTreeMap::new());
}

/// A writer gone idle vouches for what it synced (`docs/track.md`, D2c): a hundred commits made and not synced, and
/// then a sync, which appends one record that carries the durable number, and syncs nothing more. Written before it
/// was read: the record is its header alone, 40 bytes, and is not on the medium; from the first read after it, each
/// read reads it again and eight bytes, 48, as a read with a closed writer's last record does, where without it every
/// read would read the hundred again; and a sync after, with nothing committed since, appends nothing.
#[test]
fn a_writer_gone_idle_vouches_for_what_it_synced_and_a_read_reads_one_record_again() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, SEGMENT, 1).expect("it is made");
    let mut n = 0u32;
    appended(&mut hold, &mut n, 40, true);
    assert!(hold.checkpoint().expect("it is taken").is_some());
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, SEGMENT).expect("it opens");
    let read = |unlocked: &mut Unlocked<Mounted>| {
        let before = unlocked.journal_read();
        unlocked.read(|db| db.get(At::Writing, b"t", &key(7))).expect("it is read");
        unlocked.journal_read() - before
    };
    read(&mut unlocked);
    let unsynced = appended(&mut hold, &mut n, 100, false);
    let unvouched: Vec<u64> = (0..2).map(|_| read(&mut unlocked)).collect();
    let (vouched, tail) = (hold.vouched(), hold.journal().tail());
    hold.sync().expect("it syncs");
    assert_eq!(hold.vouched(), vouched + 1, "one record vouches");
    let vouch = hold.journal().tail();
    assert_eq!((vouch.segment, vouch.at - tail.at), (tail.segment, VOUCH), "its header alone");
    let on_the_medium = machine.synced(Name::Segment(tail.segment)).expect("the segment is there");
    let at = usize::try_from(tail.at).expect("it is small");
    assert!(on_the_medium[at..at + 40].iter().all(|byte| *byte == 0), "the vouch is not synced by its sync");
    let first = read(&mut unlocked);
    let idle: Vec<u64> = (0..5).map(|_| read(&mut unlocked)).collect();
    eprintln!(
        "unlocked: 100 commits not synced, {unsynced} bytes: a read read {unvouched:?}; vouched, the first read \
         {first}, then {idle:?}"
    );
    assert!(unvouched.iter().all(|bytes| *bytes > unsynced), "unvouched, each read reads the hundred again");
    assert!(idle.iter().all(|bytes| *bytes == VOUCH + 8), "{idle:?}");
    hold.sync().expect("it syncs");
    assert_eq!((hold.vouched(), hold.journal().tail()), (vouched + 1, vouch), "a sync after appends nothing");
    assert_eq!(read(&mut unlocked), VOUCH + 8);
    assert_eq!(*asked.borrow(), BTreeMap::new());
}

/// Crafted: a read whose reading on comes to a segment a writer trimmed. Its open read into the first segment, and
/// the writer then committed values of 100,000 bytes through several more, a segment's worth each ten commits, and
/// took two checkpoints, trimming the journal below the commit of
/// the one before the newest, which lies past the segments the open read and the next. The segment the open read is
/// gone and is read through the descriptor it has; the next, named by its seal, is gone, and the read expired: only
/// a trim deletes a segment.
#[test]
fn a_read_whose_reading_on_comes_to_a_trimmed_segment_expired() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..20u32 {
        hold.transact(|db| db.put(b"t", &key(n), &[1; 900])).expect("it is committed");
    }
    assert!(hold.checkpoint().expect("it is taken").is_some());
    hold.sync().expect("it syncs");
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, LEAST).expect("it opens");
    let read_to = hold.journal().tail().segment;
    for round in 0..2u32 {
        for n in 0..30u32 {
            hold.transact(|db| db.put(b"t", &key(n), &[2 + round as u8; 100_000])).expect("it is committed");
        }
        assert!(hold.checkpoint().expect("it is taken").is_some());
    }
    hold.sync().expect("it syncs");
    let segments = machine.process().segments().expect("they are listed");
    eprintln!("unlocked: the open read to segment {read_to}; the journal keeps {segments:?}");
    assert!(segments[0] > read_to + 1, "the segment read to and the next are trimmed: {segments:?}");
    let before = unlocked.journal_read();
    let read = unlocked.read(|db| db.get(At::Writing, b"t", &key(7)));
    let bytes = unlocked.journal_read() - before;
    eprintln!("unlocked: the read read {bytes} bytes of the journal, and was answered {read:?}");
    assert!(matches!(read, Err(Error::Expired)), "{read:?}");
    assert!(bytes <= LEAST, "it read on, not again from where the journal is kept: {bytes} bytes");
    assert_eq!(*asked.borrow(), BTreeMap::new());
}

/// Crafted: a read whose last record a writer wrote over. A writer commits once past its last sync and the open reads
/// to that commit; the writer is killed, and the journal loses what it had not synced, as a loss of power leaves it; a
/// writer that opens then recovers, begins its epoch where the lost commit's record began, and takes two checkpoints.
/// Where the record that ended the open's reading began, there is a whole record that is another; read on past it, the
/// journal follows another chain and says nothing more; read again, it has the two checkpoints, and the read expired.
#[test]
fn a_read_whose_last_record_was_written_over_reads_the_journal_again() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, SEGMENT, 1).expect("it is made");
    for n in 0..20u32 {
        hold.transact(|db| db.put(b"t", &key(n), &n.to_le_bytes())).expect("it is committed");
    }
    assert!(hold.checkpoint().expect("it is taken").is_some());
    for n in 20..22u32 {
        hold.transact(|db| db.put(b"t", &key(n), &n.to_le_bytes())).expect("it is committed");
    }
    hold.sync().expect("it syncs");
    let synced = machine.bytes(Name::Segment(0)).expect("there is a segment");
    hold.transact(|db| db.put(b"t", &key(22), &22u32.to_le_bytes())).expect("it is committed");
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, SEGMENT).expect("it opens");
    assert_eq!(unlocked.read(|db| db.get(At::Writing, b"t", &key(22))), Ok(Some(22u32.to_le_bytes().to_vec())));
    machine.kill(hold.system().me());
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
    std::mem::forget(hold);
    let mut segment = machine.process().segment(0, false).expect("it is there").expect("it is there");
    segment.write(0, &synced).expect("what was not synced is lost");
    let mut opener = Hold::open(machine.process(), WHICH, SEGMENT).expect("it recovers");
    for round in 0..2u32 {
        for n in 0..5u32 {
            opener.transact(|db| db.put(b"u", &key(n), &[round as u8; 8])).expect("it is committed");
        }
        assert!(opener.checkpoint().expect("it is taken").is_some());
    }
    opener.sync().expect("it syncs");
    let read = unlocked.read(|db| db.get(At::Writing, b"t", &key(7)));
    assert!(matches!(read, Err(Error::Expired)), "{read:?}");
    assert_eq!(*asked.borrow(), BTreeMap::new());
}

/// A writer commits once past its last sync, a value of 2,000 bytes, and an open reads to that commit; the writer is
/// killed, and the journal loses what it had not synced; a writer that opens recovers, begins its epoch where the lost
/// commit began, commits a value `less` bytes shorter, and syncs. What it leaves: the open, what the open read, where
/// its reading ended, and where the recovering writer's tail is.
fn outlived(less: usize) -> (Machine, Unlocked<Mounted>, Asked, u64, Place, Place) {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, SEGMENT, 1).expect("it is made");
    let mut n = 0u32;
    appended(&mut hold, &mut n, 20, false);
    assert!(hold.checkpoint().expect("it is taken").is_some());
    appended(&mut hold, &mut n, 2, false);
    hold.sync().expect("it syncs");
    let synced = machine.bytes(Name::Segment(0)).expect("there is a segment");
    hold.transact(|db| db.put(b"t", &key(22), &[22; 2_000])).expect("it is committed");
    let ended = hold.journal().tail();
    let (mounted, asked) = Mounted::new(&machine);
    let unlocked = Unlocked::open(mounted, WHICH, SEGMENT).expect("it opens");
    let opened = unlocked.journal_read();
    machine.kill(hold.system().me());
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
    std::mem::forget(hold);
    let mut segment = machine.process().segment(0, false).expect("it is there").expect("it is there");
    segment.write(0, &synced).expect("what was not synced is lost");
    let mut opener = Hold::open(machine.process(), WHICH, SEGMENT).expect("it recovers");
    opener.transact(|db| db.put(b"t", &key(22), &vec![9; 2_000 - less])).expect("it is committed");
    opener.sync().expect("it syncs");
    let tail = opener.journal().tail();
    (machine, unlocked, asked, opened, ended, tail)
}

/// Crafted: a read whose reading again comes to where the last ended by other records. As [`outlived`], with the
/// recovering writer's value as much shorter as its epoch record and what else it wrote are long, taken from the same
/// commits made with a value no shorter, so that its records end where the open's reading did. Read again from the
/// place vouched for, the journal comes to that place by another chain, and is read again from the oldest segment
/// kept: as many bytes as the open read at least. What it says is answered, its checkpoint the newest.
#[test]
fn a_read_whose_reading_again_comes_to_its_end_by_other_records_reads_the_journal_again() {
    let (_, _, _, _, ended, longer) = outlived(0);
    assert_eq!(longer.segment, ended.segment, "in one segment");
    let less = usize::try_from(longer.at - ended.at).expect("a record's length");
    let (_machine, mut unlocked, asked, opened, ended, tail) = outlived(less);
    assert_eq!(tail, ended, "its records end where the open's reading did");
    let before = unlocked.journal_read();
    assert_eq!(unlocked.read(|db| db.get(At::Writing, b"t", &key(7))), Ok(Some(7u32.to_le_bytes().to_vec())));
    let bytes = unlocked.journal_read() - before;
    eprintln!("unlocked: {less} bytes shorter; read again, {bytes} bytes, where the open read {opened}");
    assert!(bytes >= opened, "the journal is read again: {bytes} bytes");
    assert_eq!(*asked.borrow(), BTreeMap::new());
}

/// Crafted (the reviewer, on #357): a read whose last record outlives the records before it. A writer syncs, then
/// commits a transaction long enough to cross into the next segment, and after it one small commit there; the open
/// reads to the small one. The system writes the next segment back of its own accord, and its write-back of the first
/// fails, giving up the sectors the long transaction was written to there: they read as the medium has them, zeros.
/// The writer is killed. A writer that opens recovers where the long transaction began and zeroes what lies past, the
/// next segment past its header among it, which it syncs only once it appends there; the system's write-back of those
/// zeros fails as well, after it took two checkpoints in the first segment, and they read as the medium has them: the
/// small commit as written. The record that ended the open's reading is whole and its chain as read, but the
/// journal before it is not what the open read, and the read expired.
#[test]
fn a_read_whose_last_record_outlived_the_records_before_it_expired() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, SEGMENT, 1).expect("it is made");
    for n in 0..20u32 {
        hold.transact(|db| db.put(b"t", &key(n), &n.to_le_bytes())).expect("it is committed");
    }
    assert!(hold.checkpoint().expect("it is taken").is_some());
    hold.sync().expect("it syncs");
    let long = hold.journal().tail();
    let mut n = 1_000u32;
    while hold.journal().tail().segment == 0 {
        hold.transact(|db| {
            for _ in 0..300u32 {
                db.put(b"t", &key(n), &[7; 100])?;
                n += 1;
            }
            Ok(())
        })
        .expect("it is committed");
    }
    let small = hold.journal().tail();
    hold.transact(|db| db.put(b"t", &key(22), &22u32.to_le_bytes())).expect("it is committed");
    assert_eq!((long.segment, small.segment), (0, 1), "the long transactions cross into the next segment");
    let (mounted, asked) = Mounted::new(&machine);
    let mut unlocked = Unlocked::open(mounted, WHICH, SEGMENT).expect("it opens");
    assert_eq!(unlocked.read(|db| db.get(At::Writing, b"t", &key(22))), Ok(Some(22u32.to_le_bytes().to_vec())));
    // The next segment is written back; the first's write-back fails, and what it gave up reads as the medium has it.
    let mut process = machine.process();
    process.segment(1, false).expect("it is there").expect("it is there").sync().expect("it is written back");
    let sector = 512u64;
    let mut first = process.segment(0, false).expect("it is there").expect("it is there");
    let from = long.at.div_ceil(sector) * sector;
    let len = first.len() - from;
    first.write(from, &vec![0; usize::try_from(len).expect("small")]).expect("given up");
    machine.kill(hold.system().me());
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
    std::mem::forget(hold);
    let medium = machine.bytes(Name::Segment(1)).expect("there is a segment");
    let mut opener = Hold::open(machine.process(), WHICH, SEGMENT).expect("it recovers");
    let zeroed = machine.bytes(Name::Segment(1)).expect("there is a segment");
    let at = usize::try_from(small.at).expect("small");
    assert!(zeroed[at..at + 64].iter().all(|byte| *byte == 0), "the recovery zeroed the next segment");
    for round in 0..2u32 {
        for n in 0..5u32 {
            opener.transact(|db| db.put(b"u", &key(n), &[round as u8; 8])).expect("it is committed");
        }
        assert!(opener.checkpoint().expect("it is taken").is_some());
    }
    opener.sync().expect("it syncs");
    let tail = opener.journal().tail();
    assert_eq!(tail.segment, 0, "the writer's records all lie in the first segment: {tail:?}");
    // Its zeros of the next segment, made again as it went, are not synced: it syncs a segment once it appends there.
    // The system's write-back of them fails, and they read as the medium has them.
    let mut next = process.segment(1, false).expect("it is there").expect("it is there");
    next.write(0, &medium).expect("given up");
    let read = unlocked.read(|db| db.get(At::Writing, b"t", &key(7)));
    assert!(matches!(read, Err(Error::Expired)), "{read:?}");
    assert_eq!(*asked.borrow(), BTreeMap::new());
}
