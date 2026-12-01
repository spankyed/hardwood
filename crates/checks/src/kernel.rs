//! The kernel as a subject: each operation of the contract turned into the kernel's calls, and what they return
//! into the contract's answers.
//!
//! This is all that stands between the kernel and the reference, and it is kept thin on purpose: it decides
//! nothing the kernel should. Where the kernel has no call for an operation yet, the operation is not among
//! [`KINDS`] and is not drawn. Two things it does itself, and says so:
//!
//! - **A hold is kept here.** Until the kernel frees pages every commit is there to read, and a hold is a name
//!   for one: a handle and the number of the commit it was given at. A read at a handle that holds nothing is
//!   refused here, as the contract refuses it, and never asked of the kernel. When the kernel has holds of its
//!   own, this goes.
//! - **A failure is not an answer.** A page the kernel could not read, or found damaged, is reported as a
//!   failure of the subject, which is always a difference: the file is in memory and refuses nothing here.

use std::collections::BTreeMap;

use hardwood_kernel::tree::{self, Db, Error};
use hardwood_reference::{Answer, At, Kind, Op, Refusal};
use hardwood_sim::Sim;

use crate::Subject;

/// The kinds of operation the kernel has so far.
pub const KINDS: [Kind; 11] = [
    Kind::Begin,
    Kind::Commit,
    Kind::Abort,
    Kind::Hold,
    Kind::LetGo,
    Kind::Put,
    Kind::Delete,
    Kind::Trees,
    Kind::Get,
    Kind::Scan,
    Kind::Count,
];

/// What the content hash is a sum of, for the reference to be given: the kernel's own.
pub fn lift(key: &[u8], value: &[u8]) -> u128 {
    tree::lift(key, value)
}

/// The kernel over a simulated file, answering as the contract asks.
pub struct Kernel {
    db: Db<Sim>,
    /// The commit each handle holds.
    held: BTreeMap<u64, u64>,
    handles: u64,
}

impl Kernel {
    /// A database just made, in an empty simulated file of pages of `page_size` bytes.
    ///
    /// # Panics
    ///
    /// If the kernel will not make one: nothing here refuses it.
    pub fn new(page_size: u32) -> Kernel {
        let db = Db::create(Sim::new(), page_size, *b"held to the ref.").expect("an empty file takes a database");
        Kernel { db, held: BTreeMap::new(), handles: 0 }
    }

    /// The database, for a check to look at its file.
    pub fn db(&self) -> &Db<Sim> {
        &self.db
    }

    /// Where the kernel reads for a read of the contract's, or the refusal of a handle that holds nothing.
    fn at(&self, at: At) -> Result<tree::At, Refusal> {
        match at {
            At::Writing => Ok(tree::At::Writing),
            At::Newest => Ok(tree::At::Newest),
            At::Held(handle) => {
                self.held.get(&handle).map(|commit| tree::At::Commit(*commit)).ok_or(Refusal::NoSuchHold)
            }
        }
    }
}

/// What the kernel returned as an answer: a refusal the contract has, or a failure that is no answer.
fn answered<T>(returned: Result<T, Error>, answer: impl FnOnce(T) -> Answer) -> Result<Answer, String> {
    match returned {
        Ok(returned) => Ok(answer(returned)),
        Err(Error::NoWrite) => Ok(Answer::Refused(Refusal::NoWrite)),
        Err(Error::WriteOpen) => Ok(Answer::Refused(Refusal::WriteOpen)),
        Err(failed) => Err(format!("{failed:?}")),
    }
}

impl Subject for Kernel {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        let db = &mut self.db;
        match op {
            Op::Begin => answered(db.begin(), |()| Answer::Done),
            Op::Commit => answered(db.commit(), Answer::Committed),
            Op::Abort => answered(db.abort(), |()| Answer::Done),
            Op::Hold => {
                self.handles += 1;
                self.held.insert(self.handles, db.newest());
                Ok(Answer::Held(self.handles))
            }
            Op::LetGo(handle) => Ok(match self.held.remove(handle) {
                Some(_) => Answer::Done,
                None => Answer::Refused(Refusal::NoSuchHold),
            }),
            Op::Put { tree, key, value } => answered(db.put(tree, key, value), Answer::Was),
            Op::Delete { tree, key } => answered(db.delete(tree, key), Answer::Was),
            Op::Trees { at } => match self.at(*at) {
                Ok(at) => answered(self.db.trees(at), Answer::Names),
                Err(refusal) => Ok(Answer::Refused(refusal)),
            },
            Op::Get { at, tree, key } => match self.at(*at) {
                Ok(at) => answered(self.db.get(at, tree, key), Answer::Value),
                Err(refusal) => Ok(Answer::Refused(refusal)),
            },
            Op::Scan { at, tree, range, backward, limit } => match self.at(*at) {
                Ok(at) => answered(self.db.scan(at, tree, range, *backward, *limit), Answer::Pairs),
                Err(refusal) => Ok(Answer::Refused(refusal)),
            },
            Op::Count { at, tree, range } => match self.at(*at) {
                Ok(at) => answered(self.db.count(at, tree, range), Answer::Number),
                Err(refusal) => Ok(Answer::Refused(refusal)),
            },
            other => Err(format!("the kernel has no {:?} yet, and it was asked for one", other.kind())),
        }
    }
}
