//! The kernel as a subject: each operation of the contract turned into the kernel's calls, and what they return
//! into the contract's answers.
//!
//! This is all that stands between the kernel and the reference, and it is kept thin on purpose: it decides
//! nothing the kernel should. Where the kernel has no call for an operation yet, the operation is not among
//! [`KINDS`] and is not drawn.
//!
//! **A failure is not an answer.** A page the kernel could not read, or found damaged, is reported as a
//! failure of the subject, which is always a difference: the file is in memory and refuses nothing here.

use hardwood_kernel::tree::{self, Db, Error};
use hardwood_reference::{Answer, At, Kind, Op, Refusal};
use hardwood_sim::Sim;

use crate::Subject;

/// The kinds of operation the kernel has so far.
pub const KINDS: [Kind; 13] = [
    Kind::Begin,
    Kind::Commit,
    Kind::Abort,
    Kind::Hold,
    Kind::LetGo,
    Kind::Put,
    Kind::InsertIfAbsent,
    Kind::CompareAndPut,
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
}

impl Kernel {
    /// A database just made, in an empty simulated file of pages of `page_size` bytes.
    ///
    /// # Panics
    ///
    /// If the kernel will not make one: nothing here refuses it.
    pub fn new(page_size: u32) -> Kernel {
        let db = Db::create(Sim::new(), page_size, *b"held to the ref.").expect("an empty file takes a database");
        Kernel { db }
    }

    /// The database, for a check to look at its file.
    pub fn db(&self) -> &Db<Sim> {
        &self.db
    }
}

/// Where the kernel reads for a read of the contract's.
fn at(at: At) -> tree::At {
    match at {
        At::Writing => tree::At::Writing,
        At::Newest => tree::At::Newest,
        At::Held(handle) => tree::At::Held(handle),
    }
}

/// What the kernel returned as an answer: a refusal the contract has, or a failure that is no answer.
fn answered<T>(returned: Result<T, Error>, answer: impl FnOnce(T) -> Answer) -> Result<Answer, String> {
    match returned {
        Ok(returned) => Ok(answer(returned)),
        Err(Error::NoWrite) => Ok(Answer::Refused(Refusal::NoWrite)),
        Err(Error::WriteOpen) => Ok(Answer::Refused(Refusal::WriteOpen)),
        Err(Error::NoSuchHold) => Ok(Answer::Refused(Refusal::NoSuchHold)),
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
            Op::Hold => Ok(Answer::Held(db.hold())),
            Op::LetGo(handle) => answered(db.let_go(*handle), |()| Answer::Done),
            Op::Put { tree, key, value } => answered(db.put(tree, key, value), Answer::Was),
            Op::InsertIfAbsent { tree, key, value } => answered(db.insert_if_absent(tree, key, value), Answer::Did),
            Op::CompareAndPut { tree, key, expected, new } => {
                answered(db.compare_and_put(tree, key, expected.as_deref(), new.as_deref()), Answer::Did)
            }
            Op::Delete { tree, key } => answered(db.delete(tree, key), Answer::Was),
            Op::Trees { at: read } => answered(db.trees(at(*read)), Answer::Names),
            Op::Get { at: read, tree, key } => answered(db.get(at(*read), tree, key), Answer::Value),
            Op::Scan { at: read, tree, range, backward, limit } => {
                answered(db.scan(at(*read), tree, range, *backward, *limit), Answer::Pairs)
            }
            Op::Count { at: read, tree, range } => answered(db.count(at(*read), tree, range), Answer::Number),
            other => Err(format!("the kernel has no {:?} yet, and it was asked for one", other.kind())),
        }
    }
}
