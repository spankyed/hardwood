//! The simulated system.
//!
//! The kernel asks everything of a system through `hardwood_kernel::system`, and this is the system every check
//! gives it: a file that is bytes in memory, that records each thing asked of it in order, and that refuses calls
//! as a seed says. A run of the kernel on it can be made again exactly, and a check can read afterward what the
//! kernel did and what a sync had covered.
//!
//! **What it is at stage 1, and no more.** A tree and a page store need a file that is read, written, grown and
//! synced, and error paths that are taken. So this refuses: a read, a write, a grow or a sync says no and has done
//! nothing, as the seam's contract says a refused call has. What it does not do yet is lie or lose: a write that
//! is kept in part, a sync that fails having written some, writes that are gone after a crash, a process that
//! dies. Those break a commit protocol, and arrive with one, at stage 2.
//!
//! **What a refused sync is here.** The contract lets a sync that fails leave any part of what was written on
//! the medium. Here it leaves none: what [`Sim::synced`] gives is as it was. The rest of what the contract allows
//! is stage 2's.

pub mod contract;

use std::cell::RefCell;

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
    /// Syncs.
    pub sync: u32,
}

impl Refusing {
    /// Every kind of call refused one time in `one_in`.
    pub fn every_call(seed: u64, one_in: u32) -> Refusing {
        Refusing { seed, copy_out: one_in, write: one_in, grow: one_in, sync: one_in }
    }

    fn one_in(&self, call: Call) -> u32 {
        match call {
            Call::CopyOut => self.copy_out,
            Call::Write => self.write,
            Call::Grow => self.grow,
            Call::Sync => self.sync,
        }
    }
}

/// The code a refusal that is the system's own carries: `EIO`, as a failed read or write gives on the systems
/// the kernel runs on.
pub const EIO: i32 = 5;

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
        Sim { bytes: Vec::new(), synced: Vec::new(), refusing, held_off: false, kept: RefCell::new(kept) }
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

    /// The file as the last sync that was not refused left it: empty if there has been none.
    pub fn synced(&self) -> &[u8] {
        &self.synced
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
        self.kept.borrow_mut().log.push((asked, did));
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
        if may.is_ok() {
            let start = at as usize;
            self.bytes[start..start + bytes.len()].copy_from_slice(bytes);
        }
        self.did(Asked::Write { at, bytes: bytes.to_vec() }, may)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        let at_fault = (len < self.len()).then_some(Fault::Shrinks { len, file: self.len() });
        // A length no memory could hold is a system with no room, as a disk too small is.
        let fits = usize::try_from(len).ok().filter(|len| *len <= isize::MAX as usize / 2);
        let at_fault = at_fault.or(fits.is_none().then_some(Fault::Full));
        let may = self.may(Call::Grow, at_fault, Fault::Full);
        if let (Ok(()), Some(len)) = (may, fits) {
            self.bytes.resize(len, 0);
        }
        self.did(Asked::Grow { len }, may)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        let may = self.may(Call::Sync, None, Fault::Io(EIO));
        if may.is_ok() {
            self.synced.clone_from(&self.bytes);
        }
        self.did(Asked::Sync, may)
    }
}
