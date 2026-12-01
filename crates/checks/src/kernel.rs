//! The kernel as a subject: each operation of the contract turned into the kernel's calls, and what they return
//! into the contract's answers.
//!
//! This is all that stands between the kernel and the reference, and it is kept thin on purpose: it decides
//! nothing the kernel should. Where the kernel has no call for an operation yet, the operation is not among
//! [`KINDS`] and is not drawn.
//!
//! **A failure is not an answer.** A page the kernel found damaged, or anything else it could not do that the
//! contract has no refusal for, is reported as a failure of the subject, which is always a difference.
//!
//! **A call the system refused is made again.** The simulated file can be told to refuse calls from a seed
//! ([`Kernel::refusing`]). The kernel's rule is that a call the system refuses has changed nothing and may be
//! made again, so that is what this does with an operation the kernel could not finish for that reason: asks it
//! again, with the system refusing nothing more until it is through. So each operation is stopped once, at a
//! call the seed chose, and not for ever by one refusal in every few calls. If the rule holds, the answer is the
//! one the reference gives and everything read afterward is the same. If a refusal part-way left something
//! changed, a commit half written or a node taken apart, then the second asking answers differently or a later
//! read does, and the harness reports it like any other difference.

use hardwood_kernel::store;
use hardwood_kernel::tree::{self, Db, Error};
use hardwood_reference::{Answer, At, Field, Kind, Layout, Op, Refusal};
use hardwood_sim::{Refusing, Sim};

use crate::Subject;

/// The kinds of operation the kernel has so far.
pub const KINDS: [Kind; 23] = [
    Kind::Begin,
    Kind::Commit,
    Kind::Abort,
    Kind::Hold,
    Kind::LetGo,
    Kind::Create,
    Kind::Drop,
    Kind::Rename,
    Kind::Swap,
    Kind::Put,
    Kind::InsertIfAbsent,
    Kind::CompareAndPut,
    Kind::Delete,
    Kind::DeleteRange,
    Kind::Trees,
    Kind::Get,
    Kind::Scan,
    Kind::Count,
    Kind::Rank,
    Kind::Select,
    Kind::Sum,
    Kind::LeastAndGreatest,
    Kind::ContentHash,
];

/// What the content hash is a sum of, for the reference to be given: the kernel's own.
pub fn lift(key: &[u8], value: &[u8]) -> u128 {
    tree::lift(key, value)
}

/// The kernel over a simulated file, answering as the contract asks.
pub struct Kernel {
    db: Db<Sim>,
    /// How many times an operation was asked again because the system refused a call under it.
    again: u64,
    /// How many times one operation may be stopped before refusing is held off for it.
    stops: u32,
}

impl Kernel {
    /// A database just made, in an empty simulated file of pages of `page_size` bytes.
    ///
    /// # Panics
    ///
    /// If the kernel will not make one: nothing here refuses it.
    pub fn new(page_size: u32) -> Kernel {
        let db = Db::create(Sim::new(), page_size, *b"held to the ref.").expect("an empty file takes a database");
        Kernel { db, again: 0, stops: 1 }
    }

    /// The same, over a file that refuses calls as `refusing` says from here on. The database is made first, so
    /// that every run begins from the same file.
    pub fn refusing(page_size: u32, refusing: Refusing) -> Kernel {
        let mut kernel = Kernel::new(page_size);
        kernel.db.store_mut().file_mut().refuse(refusing);
        kernel
    }

    /// The same, with an operation stopped up to `stops` times before it is let through: what the first try of a
    /// commit left in the file, pages taken and some written, is there when the second is stopped too.
    pub fn refusing_each(page_size: u32, refusing: Refusing, stops: u32) -> Kernel {
        Kernel { stops, ..Kernel::refusing(page_size, refusing) }
    }

    /// How many times an operation was asked again because the system refused a call under it.
    pub fn asked_again(&self) -> u64 {
        self.again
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

/// The reference's layout as the kernel's. The two are kept as two types on purpose, so that what a sound field
/// is is said twice and compared here, and not once and agreed with itself.
fn of_layout(layout: Layout) -> tree::Layout {
    let field = |field: Field| tree::Field { at: field.at, width: field.width };
    tree::Layout { sum: layout.sum.map(field), least_and_greatest: layout.least_and_greatest.map(field) }
}

/// What the kernel returned as an answer: a refusal the contract has, or a failure that is no answer.
fn answered<T>(returned: Result<T, Error>, answer: impl FnOnce(T) -> Answer) -> Result<Answer, Failed> {
    match returned {
        Ok(returned) => Ok(answer(returned)),
        Err(Error::NoWrite) => Ok(Answer::Refused(Refusal::NoWrite)),
        Err(Error::WriteOpen) => Ok(Answer::Refused(Refusal::WriteOpen)),
        Err(Error::NoSuchHold) => Ok(Answer::Refused(Refusal::NoSuchHold)),
        Err(Error::NoSuchTree) => Ok(Answer::Refused(Refusal::NoSuchTree)),
        Err(Error::TreeThere) => Ok(Answer::Refused(Refusal::TreeThere)),
        Err(Error::FieldUnsound) => Ok(Answer::Refused(Refusal::FieldUnsound)),
        Err(Error::ValueLacksField) => Ok(Answer::Refused(Refusal::ValueLacksField)),
        Err(Error::NoSuchSummary) => Ok(Answer::Refused(Refusal::NoSuchSummary)),
        Err(Error::Store(store::Error::System(_))) => Err(Failed::Refused),
        Err(failed) => Err(Failed::Otherwise(format!("{failed:?}"))),
    }
}

/// Why the kernel did not answer.
enum Failed {
    /// The system refused a call under the operation: the operation is to be asked again.
    Refused,
    /// Anything else, which is no answer of the contract's.
    Otherwise(String),
}

impl Subject for Kernel {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        for _ in 0..self.stops {
            match self.once(op) {
                Ok(answer) => return Ok(answer),
                Err(Failed::Otherwise(failed)) => return Err(failed),
                Err(Failed::Refused) => self.again += 1,
            }
        }
        self.db.store_mut().file_mut().hold_off(true);
        let through = self.once(op);
        self.db.store_mut().file_mut().hold_off(false);
        match through {
            Ok(answer) => Ok(answer),
            Err(Failed::Refused) => Err("the system refused it again, with refusing held off".to_string()),
            Err(Failed::Otherwise(failed)) => Err(format!("asked again after a refusal: {failed}")),
        }
    }
}

impl Kernel {
    /// Ask the kernel once.
    fn once(&mut self, op: &Op) -> Result<Answer, Failed> {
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
            Op::DeleteRange { tree, range } => answered(db.delete_range(tree, range), Answer::Number),
            Op::Create { tree, layout } => answered(db.create_tree(tree, of_layout(*layout)), |()| Answer::Done),
            Op::Drop { tree } => answered(db.drop_tree(tree), Answer::Was),
            Op::Rename { from, to } => answered(db.rename(from, to), |()| Answer::Done),
            Op::Swap { one, other } => answered(db.swap(one, other), |()| Answer::Done),
            Op::Trees { at: read } => answered(db.trees(at(*read)), Answer::Names),
            Op::Get { at: read, tree, key } => answered(db.get(at(*read), tree, key), Answer::Value),
            Op::Scan { at: read, tree, range, backward, limit } => {
                answered(db.scan(at(*read), tree, range, *backward, *limit), Answer::Pairs)
            }
            Op::Count { at: read, tree, range } => answered(db.count(at(*read), tree, range), Answer::Number),
            Op::Rank { at: read, tree, key } => answered(db.rank(at(*read), tree, key), Answer::Number),
            Op::Select { at: read, tree, n } => answered(db.select(at(*read), tree, *n), Answer::Pair),
            Op::Sum { at: read, tree, range } => answered(db.sum(at(*read), tree, range), Answer::Sum),
            Op::LeastAndGreatest { at: read, tree, range } => {
                answered(db.least_and_greatest(at(*read), tree, range), Answer::LeastAndGreatest)
            }
            Op::ContentHash { at: read, tree } => answered(db.content_hash(at(*read), tree), Answer::Hash),
            other => {
                Err(Failed::Otherwise(format!("the kernel has no {:?} yet, and it was asked for one", other.kind())))
            }
        }
    }
}
