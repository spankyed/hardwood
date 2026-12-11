//! The simulated system.
//!
//! The kernel asks everything of a system through `hardwood_kernel::system`, and this is the system every check
//! gives it: a file that is bytes in memory, that records each thing asked of it in order, and that refuses calls
//! as a seed says. A run of the kernel on it can be made again exactly, and a check can read afterward what the
//! kernel did and what a sync had covered.
//!
//! **Refusing.** A read, a write, a grow, a cut or a sync says no and has done nothing, as the seam's contract says a
//! refused call has, as a seed says or as a check asks. A punch that says no has zeroed some of what it was asked to,
//! a sector at a time as the seed says, which is as much as the seam's contract leaves it.
//!
//! **Crashing** ([`crash`]). What a crash leaves of a file is what was synced, and of everything written since, any
//! part a sector at a time: each sector is as the last sync left it or as any write since left it, and the file is
//! as long as the last sync left it or as any grow since made it. That is what a system promises and no more, and
//! [`crash::every`] gives each such file where they are few enough, and [`crash::drawn`] one from a seed. A punch is
//! a write of zeros to a crash: each sector it reaches is left as it was or zeroed. A cut is a length the file has had:
//! a crash may leave it as long as it was before, with the bytes it had there. A file
//! keeps what a crash needs only once told to ([`Sim::keep_crashes`]), so a long run that never syncs keeps nothing
//! more than it did.
//!
//! **Syncs that fail and syncs that lie** ([`Syncing`]). A sync refused here writes nothing, unless the file is
//! told to fail as Linux does: then it writes some of what was dirty, marks the rest clean without writing it, and
//! the next sync succeeds with those bytes never written. They are still read back until [`Sim::evict`] says the
//! system has let them go. A sync that lies says it wrote and wrote nothing.

pub mod contract;
pub mod crash;
pub mod machine;
pub mod schedule;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use hardwood_kernel::system::{Fault, File};

/// One thing that was asked of the file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Asked {
    /// `len` bytes copied out from `at`.
    CopyOut {
        /// Where from.
        at: u64,
        /// How many.
        len: usize,
    },
    /// Bytes written at `at`.
    Write {
        /// Where to.
        at: u64,
        /// What.
        bytes: Vec<u8>,
    },
    /// The file made `len` bytes long.
    Grow {
        /// How long.
        len: u64,
    },
    /// `len` bytes from `at` made a hole.
    Punch {
        /// Where from.
        at: u64,
        /// How many.
        len: u64,
    },
    /// The file cut short to `len` bytes.
    Cut {
        /// How long.
        len: u64,
    },
    /// Everything written put on the medium.
    Sync,
}

/// A kind of call, for saying which are refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    /// [`File::copy_out`].
    CopyOut,
    /// [`File::write`].
    Write,
    /// [`File::grow`].
    Grow,
    /// [`File::punch`].
    Punch,
    /// [`File::cut`].
    Cut,
    /// [`File::sync`].
    Sync,
}

impl Asked {
    /// Which kind of call it was.
    pub fn call(&self) -> Call {
        match self {
            Asked::CopyOut { .. } => Call::CopyOut,
            Asked::Write { .. } => Call::Write,
            Asked::Grow { .. } => Call::Grow,
            Asked::Punch { .. } => Call::Punch,
            Asked::Cut { .. } => Call::Cut,
            Asked::Sync => Call::Sync,
        }
    }
}

/// How often each kind of call is refused though nothing is wrong with it: one time in this many, by a seed, and
/// never if this is zero.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Refusing {
    /// What the refusals are drawn from. The same seed and the same calls give the same refusals.
    pub seed: u64,
    /// Reads.
    pub copy_out: u32,
    /// Writes.
    pub write: u32,
    /// Grows.
    pub grow: u32,
    /// Punches.
    pub punch: u32,
    /// Cuts.
    pub cut: u32,
    /// Syncs.
    pub sync: u32,
}

impl Refusing {
    /// Every kind of call refused one time in `one_in`.
    pub fn every_call(seed: u64, one_in: u32) -> Refusing {
        Refusing { seed, copy_out: one_in, write: one_in, grow: one_in, punch: one_in, cut: one_in, sync: one_in }
    }

    fn one_in(&self, call: Call) -> u32 {
        match call {
            Call::CopyOut => self.copy_out,
            Call::Write => self.write,
            Call::Grow => self.grow,
            Call::Punch => self.punch,
            Call::Cut => self.cut,
            Call::Sync => self.sync,
        }
    }
}

/// The code a refusal that is the system's own carries: `EIO`, as a failed read or write gives on the systems
/// the kernel runs on.
pub const EIO: i32 = 5;

/// How many bytes a write reaches the medium in at once: a crash keeps all of a sector as one write left it or
/// none of it. 512, the least any disk the kernel runs on writes, so that what holds here holds of every larger one.
pub const SECTOR: usize = 512;

/// What a sync does when it does not do what it should.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Syncing {
    /// A refused sync writes nothing and changes nothing: it can be asked again. As stage 1's checks have it.
    #[default]
    Refused,
    /// A refused sync writes some of what was dirty and marks the rest clean without writing it, as Linux does: the
    /// next sync succeeds and does not write them, and they are read back as written until [`Sim::evict`].
    AsLinux,
    /// Every sync says it wrote, and writes nothing: a device that lies.
    Lies,
}

/// What only a `&self` call changes: the log, and where the refusals have got to.
#[derive(Clone, Debug)]
struct Kept {
    log: Vec<(Asked, Result<(), Fault>)>,
    drawn: u64,
    /// Kinds of call to refuse the next of, whatever the seed says.
    next: Vec<Call>,
    /// How many calls of any kind are let through before one is refused, if one is to be.
    after: Option<u64>,
}

/// A file in memory.
#[derive(Clone, Debug)]
pub struct Sim {
    bytes: Vec<u8>,
    synced: Vec<u8>,
    /// Each sector written since the last sync that wrote it, and every way a write since has left it, in order.
    unsynced: BTreeMap<u64, Vec<Vec<u8>>>,
    /// Every length the file has had since the last sync, that one first.
    lengths: Vec<u64>,
    /// Sectors a failed sync marked clean and did not write: read as written until they are let go.
    dropped: BTreeSet<u64>,
    syncing: Syncing,
    /// Whether every write since a sync is kept, for a crash to choose among. Off, a crash cannot be asked of
    /// the file, and a run that never syncs keeps nothing it does not need.
    keeps_crashes: bool,
    /// Whether what is asked is kept.
    keeps_log: bool,
    refusing: Refusing,
    /// Whether refusing by the seed is held off for now.
    held_off: bool,
    kept: RefCell<Kept>,
}

impl Default for Sim {
    fn default() -> Sim {
        Sim::new()
    }
}

impl Sim {
    /// An empty file that refuses nothing that is not at fault.
    pub fn new() -> Sim {
        Sim::refusing(Refusing::default())
    }

    /// An empty file that refuses as `refusing` says.
    pub fn refusing(refusing: Refusing) -> Sim {
        let kept = Kept { log: Vec::new(), drawn: refusing.seed, next: Vec::new(), after: None };
        Sim {
            bytes: Vec::new(),
            synced: Vec::new(),
            unsynced: BTreeMap::new(),
            lengths: vec![0],
            dropped: BTreeSet::new(),
            syncing: Syncing::default(),
            keeps_crashes: false,
            keeps_log: true,
            refusing,
            held_off: false,
            kept: RefCell::new(kept),
        }
    }

    /// Refuse from here as `refusing` says, its seed begun afresh. What was to be refused next by request still is.
    pub fn refuse(&mut self, refusing: Refusing) {
        self.refusing = refusing;
        self.kept.get_mut().drawn = refusing.seed;
    }

    /// Hold off refusing by the seed, or take it up again where it left off. While it is held off no number is
    /// drawn, so what is refused afterward is what would have been had the calls between not been made. A check
    /// that makes a refused operation again holds it off for that, so that one operation is stopped once and
    /// not, by one refusal in every few calls, for ever.
    pub fn hold_off(&mut self, held_off: bool) {
        self.held_off = held_off;
    }

    /// Refuse the next call of this kind, whatever the seed says. Asked twice, the next two.
    pub fn refuse_next(&mut self, call: Call) {
        self.kept.get_mut().next.push(call);
    }

    /// Refuse one call, of whatever kind it is: the one with `after` calls before it, counted from now. `None`
    /// takes that back, if it has not come yet. It is how an operation is stopped at each of its calls in turn.
    pub fn refuse_after(&mut self, after: Option<u64>) {
        self.kept.get_mut().after = after;
    }

    /// Whether a call asked for by [`Sim::refuse_after`] is still to come.
    pub fn is_to_refuse(&self) -> bool {
        self.kept.borrow().after.is_some()
    }

    /// Stop refusing: from here only a call that is at fault is refused.
    pub fn refuse_no_more(&mut self) {
        self.refusing = Refusing::default();
        self.kept.get_mut().next.clear();
        self.kept.get_mut().after = None;
    }

    /// The file's bytes as they are, written or not yet synced alike.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// What is surely on the medium: everything a sync has written. Empty if nothing has been.
    pub fn synced(&self) -> &[u8] {
        &self.synced
    }

    /// Keep, from here, what a crash may leave of every write. Asked of a file that has been written and not
    /// synced, a crash is then of what was written from here on, the rest taken as on the medium.
    pub fn keep_crashes(&mut self) {
        self.keeps_crashes = true;
    }

    /// Begin the file's draws afresh from `seed`: the refusals a seed makes, and which sectors a sync that fails as
    /// Linux does writes and which it drops. Two files told two seeds draw apart.
    pub fn draw_from(&mut self, seed: u64) {
        self.refusing.seed = seed;
        self.kept.get_mut().drawn = seed;
    }

    /// What a sync does when it does not do what it should, from here.
    pub fn sync_as(&mut self, syncing: Syncing) {
        self.syncing = syncing;
    }

    /// The system lets go of what it held of the file and did not write: a sector a failed sync dropped is read
    /// from here as the medium has it.
    pub fn evict(&mut self) {
        for sector in std::mem::take(&mut self.dropped) {
            let (start, end) = self.sector(sector);
            let end = end.min(self.bytes.len());
            for at in start..end {
                self.bytes[at] = self.synced.get(at).copied().unwrap_or(0);
            }
        }
    }

    /// The bytes a sector spans.
    fn sector(&self, sector: u64) -> (usize, usize) {
        let start = sector as usize * SECTOR;
        (start, start + SECTOR)
    }

    /// The sector as the file now has it, as many bytes of it as the file has.
    fn sector_now(&self, sector: u64) -> Vec<u8> {
        let (start, end) = self.sector(sector);
        self.bytes[start..end.min(self.bytes.len())].to_vec()
    }

    /// Sectors changed since the last sync, as the file now has them: each is left by a crash as it was or as now.
    fn written(&mut self, sectors: std::ops::RangeInclusive<u64>) {
        for sector in sectors {
            self.dropped.remove(&sector);
            if self.keeps_crashes {
                let now = self.sector_now(sector);
                self.unsynced.entry(sector).or_default().push(now);
            } else {
                self.unsynced.entry(sector).or_default();
            }
        }
    }

    /// Write `sector`, as the file now has it, to the medium.
    fn put_on_the_medium(&mut self, sector: u64) {
        let (start, end) = self.sector(sector);
        // A sector a cut left past the end is no part of the file.
        if start >= self.bytes.len() {
            return;
        }
        let end = end.min(self.bytes.len());
        if self.synced.len() < end {
            self.synced.resize(end, 0);
        }
        self.synced[start..end].copy_from_slice(&self.bytes[start..end]);
    }

    /// Every sector written and not yet synced, and how many ways each can be after a crash: as the medium has
    /// it, or as each write since left it.
    pub(crate) fn ways(&self) -> (Vec<u64>, Vec<usize>) {
        let sectors: Vec<u64> = self.unsynced.keys().copied().collect();
        let ways = self.unsynced.values().map(|versions| versions.len() + 1).collect();
        (sectors, ways)
    }

    /// The file after a crash: as long as the `length`th length it has had since its last sync, and each sector
    /// written since as the medium had it (`0`) or as the write that many after the sync left it.
    pub(crate) fn after_a_crash(&self, length: usize, versions: &[usize]) -> Vec<u8> {
        let len = self.lengths[length] as usize;
        let mut bytes = self.synced.clone();
        bytes.resize(len, 0);
        for ((sector, written), version) in self.unsynced.iter().zip(versions) {
            if *version == 0 {
                continue;
            }
            let start = *sector as usize * SECTOR;
            let left = &written[*version - 1];
            for (at, byte) in left.iter().enumerate() {
                if let Some(into) = bytes.get_mut(start + at) {
                    *into = *byte;
                }
            }
        }
        bytes
    }

    /// Whether it keeps what a crash may leave.
    pub(crate) fn keeps_crashes(&self) -> bool {
        self.keeps_crashes
    }

    /// How many lengths the file has had since its last sync.
    pub(crate) fn lengths(&self) -> usize {
        self.lengths.len()
    }

    /// Everything asked, in order, and whether each was done.
    pub fn log(&self) -> Vec<(Asked, Result<(), Fault>)> {
        self.kept.borrow().log.clone()
    }

    /// How many calls of a kind were asked, and how many of those were refused.
    pub fn asked(&self, call: Call) -> (usize, usize) {
        let kept = self.kept.borrow();
        let of_kind = kept.log.iter().filter(|(asked, _)| asked.call() == call);
        of_kind.fold((0, 0), |(asked, refused), (_, did)| (asked + 1, refused + usize::from(did.is_err())))
    }

    /// Keep nothing of what is asked from here: a machine's files are asked for as long as its run lasts, and what a
    /// write was asked to write is as much again as the file.
    pub fn keep_no_log(&mut self) {
        self.keeps_log = false;
        self.kept.get_mut().log = Vec::new();
    }

    /// Forget what was asked so far. What is refused next does not change.
    pub fn forget_log(&mut self) {
        self.kept.get_mut().log.clear();
    }

    /// Whether this call is refused though nothing is wrong with it: because it was asked for by
    /// [`Sim::refuse_next`], or by the seed. A number is drawn for every call of a kind that is ever refused by
    /// the seed, so that what is refused turns on the calls made and not on which were at fault.
    fn refuses(&self, call: Call) -> bool {
        let mut kept = self.kept.borrow_mut();
        let one_in = self.refusing.one_in(call);
        let by_seed = one_in != 0 && !self.held_off && {
            // splitmix64: the same on every system.
            kept.drawn = kept.drawn.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = kept.drawn;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (mixed ^ (mixed >> 31)).is_multiple_of(u64::from(one_in))
        };
        let counted = match kept.after {
            Some(0) => {
                kept.after = None;
                true
            }
            Some(after) => {
                kept.after = Some(after - 1);
                false
            }
            None => false,
        };
        if counted {
            return true;
        }
        match kept.next.iter().position(|next| *next == call) {
            Some(at) => {
                kept.next.remove(at);
                true
            }
            None => by_seed,
        }
    }

    /// Record a call and what came of it, and give that back.
    fn did(&self, asked: Asked, did: Result<(), Fault>) -> Result<(), Fault> {
        if self.keeps_log {
            self.kept.borrow_mut().log.push((asked, did));
        }
        did
    }

    /// What comes of a call before it is done: a fault of its own, or a refusal, or nothing against it.
    fn may(&self, call: Call, at_fault: Option<Fault>, refusal: Fault) -> Result<(), Fault> {
        // Drawn first, so that the seed's place moves the same whether or not the call was at fault.
        let refused = self.refuses(call);
        match at_fault {
            Some(fault) => Err(fault),
            None if refused => Err(refusal),
            None => Ok(()),
        }
    }
}

impl File for Sim {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        let at_fault = Fault::past_the_end(at, into.len(), self.len());
        let may = self.may(Call::CopyOut, at_fault, Fault::Io(EIO));
        if may.is_ok() {
            let at = at as usize;
            into.copy_from_slice(&self.bytes[at..at + into.len()]);
        }
        self.did(Asked::CopyOut { at, len: into.len() }, may)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        let at_fault = Fault::past_the_end(at, bytes.len(), self.len());
        let may = self.may(Call::Write, at_fault, Fault::Io(EIO));
        if may.is_ok() && !bytes.is_empty() {
            let start = at as usize;
            self.bytes[start..start + bytes.len()].copy_from_slice(bytes);
            self.written(at / SECTOR as u64..=(at + bytes.len() as u64 - 1) / SECTOR as u64);
        }
        self.did(Asked::Write { at, bytes: bytes.to_vec() }, may)
    }

    /// Bytes within the file made a hole: zeros, as a write of them would be. Refused, it has zeroed some of its
    /// sectors as the seed says, and the rest are as they were.
    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        let at_fault = at.checked_add(len).is_none_or(|end| end > self.len()).then_some(Fault::PastTheEnd {
            at,
            len,
            file: self.len(),
        });
        let may = self.may(Call::Punch, at_fault, Fault::Io(EIO));
        if at_fault.is_none() && len > 0 {
            let (first, last) = (at / SECTOR as u64, (at + len - 1) / SECTOR as u64);
            let mut drawn = self.kept.borrow().drawn;
            for sector in first..=last {
                if may.is_err() {
                    drawn = drawn.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    if drawn >> 63 == 0 {
                        continue;
                    }
                }
                let (start, end) = self.sector(sector);
                self.bytes[start.max(at as usize)..end.min((at + len) as usize)].fill(0);
                self.written(sector..=sector);
            }
            if may.is_err() {
                self.kept.get_mut().drawn = drawn;
            }
        }
        self.did(Asked::Punch { at, len }, may)
    }

    /// The file cut short: what was past `len` is gone, until a crash, which may leave the length it had before and
    /// what was there.
    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        let at_fault = (len > self.len()).then_some(Fault::PastTheEnd { at: len, len: 0, file: self.len() });
        let may = self.may(Call::Cut, at_fault, Fault::Io(EIO));
        if may.is_ok() {
            self.bytes.truncate(len as usize);
            if self.lengths.last() != Some(&len) {
                self.lengths.push(len);
            }
        }
        self.did(Asked::Cut { len }, may)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        let at_fault = (len < self.len()).then_some(Fault::Shrinks { len, file: self.len() });
        // A length no memory could hold is a system with no room, as a disk too small is.
        let fits = usize::try_from(len).ok().filter(|len| *len <= isize::MAX as usize / 2);
        let at_fault = at_fault.or(fits.is_none().then_some(Fault::Full));
        let may = self.may(Call::Grow, at_fault, Fault::Full);
        if let (Ok(()), Some(len)) = (may, fits) {
            self.bytes.resize(len, 0);
            if self.lengths.last() != Some(&(len as u64)) {
                self.lengths.push(len as u64);
            }
        }
        self.did(Asked::Grow { len }, may)
    }

    /// [`File::grow`], with `was` held to the length: one that is not is a defect of the caller's, which a system
    /// that takes it for the length would grow from (W9).
    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        assert_eq!(was, self.len(), "grown from a length the file does not have, to {len}");
        self.grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        let may = self.may(Call::Sync, None, Fault::Io(EIO));
        match (may, self.syncing) {
            (Ok(()), Syncing::Lies) => {}
            (Ok(()), _) => {
                // What is dirty is written. A sector a failed sync dropped is not: it is clean to the system.
                for sector in std::mem::take(&mut self.unsynced).into_keys() {
                    self.put_on_the_medium(sector);
                }
                self.synced.resize(self.bytes.len(), 0);
                self.lengths = vec![self.bytes.len() as u64];
            }
            (Err(_), Syncing::AsLinux) => {
                // Some of what was dirty is written, as a seed says, and the rest is marked clean unwritten.
                let mut drawn = self.kept.borrow().drawn;
                for sector in std::mem::take(&mut self.unsynced).into_keys() {
                    drawn = drawn.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    if drawn >> 63 == 1 {
                        self.put_on_the_medium(sector);
                    } else {
                        self.dropped.insert(sector);
                    }
                }
                self.kept.get_mut().drawn = drawn;
                // Whether the length reached the medium is not known: a crash may still leave any of them.
            }
            (Err(_), _) => {}
        }
        self.did(Asked::Sync, may)
    }
}
