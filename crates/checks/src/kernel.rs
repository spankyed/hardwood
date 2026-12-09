//! The kernel as a subject: each operation of the contract turned into the kernel's calls, and what they return
//! into the contract's answers.
//!
//! This is all that stands between the kernel and the reference, and it is kept thin on purpose: it decides
//! nothing the kernel should. The kernel has a call for every operation there is.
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

use std::collections::{BTreeMap, BTreeSet};

use hardwood_format::branch::Child;
use hardwood_format::seq::Seq;
use hardwood_format::space::{self, Before};
use hardwood_kernel::store;
use hardwood_kernel::tree::{self, Db, Error};
use hardwood_reference::{Answer, At, Field, Kind, Layout, Op, Reference, Refusal};
use hardwood_sim::{Asked, Refusing, Sim};

use crate::Subject;
use crate::runs::{self, Taken};
use crate::walk::{self, Said, Walked};

/// The kinds of operation the kernel has: every one there is.
pub const KINDS: [Kind; 27] = [
    Kind::Begin,
    Kind::Commit,
    Kind::Abort,
    Kind::Hold,
    Kind::LetGo,
    Kind::Savepoint,
    Kind::Rollback,
    Kind::Release,
    Kind::Create,
    Kind::Drop,
    Kind::Rename,
    Kind::Swap,
    Kind::Put,
    Kind::Append,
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
    /// The handles that hold a commit and the number of the commit each holds, for the walk to read each of.
    held: BTreeMap<u64, u64>,
    /// Whether nothing but reads has been asked since a commit was answered: what the kernel goes on with is then
    /// what that commit wrote.
    committed: bool,
}

impl Kernel {
    /// A database just made, in an empty simulated file of pages of `page_size` bytes.
    ///
    /// # Panics
    ///
    /// If the kernel will not make one: nothing here refuses it.
    pub fn new(page_size: u32) -> Kernel {
        let db = Db::create(Sim::new(), page_size, *b"held to the ref.").expect("an empty file takes a database");
        Kernel { db, again: 0, stops: 1, held: BTreeMap::new(), committed: false }
    }

    /// A kernel whose writes spill what they have in memory once they have more than `bound` nodes there: so
    /// that what a write spilled is read, kept, freed and accounted for in every run that uses it.
    pub fn bounded(page_size: u32, bound: usize) -> Kernel {
        let mut kernel = Kernel::new(page_size);
        kernel.db.set_bound(bound);
        kernel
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

    /// Walk the file without the kernel, from the newest commit and from each commit held, and hold every page
    /// to `space.every-page-accounted` by what the kernel says is free and what it says waits.
    ///
    /// # Errors
    ///
    /// What the walk found that is not as a tree is, or the first page that is not accounted for once.
    pub fn account(&self) -> Result<Walked, String> {
        let file = self.db.store().file().bytes();
        let root = |at| match self.db.root(at) {
            Ok(root) => Ok(root.map(|root| (root.child, root.height))),
            Err(failed) => Err(format!("the kernel would not say a root: {failed:?}")),
        };
        let newest = walk::walk(file, root(tree::At::Newest)?).map_err(|what| format!("the newest commit: {what}"))?;
        let mut held = Vec::new();
        for handle in self.held.keys() {
            let walked = walk::walk(file, root(tree::At::Held(*handle))?);
            held.push(walked.map_err(|what| format!("the commit handle {handle} holds: {what}"))?);
        }
        // What the file's space is, as the newest commit wrote it: read from the file and held to its hash, and
        // not taken from the kernel's memory. Before anything is committed, there is nothing written to read.
        let written = self.written_space(file)?;
        // Asked anywhere but right after a commit, what waits and what is free have moved on from what it wrote, and
        // the kernel is asked: the blob is held to it, and to its hash, only right after one.
        let (end, free, mut queued, dropped) = match &written {
            Some(read) if self.committed => (read.end, read.free.clone(), read.waiting.clone(), read.dropped.clone()),
            _ => {
                let space = self.db.space();
                (self.db.store().end(), space.free().collect(), space.queued().collect(), self.db.dropped().collect())
            }
        };
        // What the kernel goes on with is what it wrote, right after a commit and until anything but a read is asked:
        // a hold let go releases what waits without a commit, and a write that is open takes pages it spills.
        if written.is_some() && self.committed {
            let space = self.db.space();
            let mut memory: Vec<(u64, (u64, u64))> = space.queued().collect();
            memory.sort_unstable();
            queued.sort_unstable();
            let kept: Vec<(u64, u64)> = space.free().collect();
            let dropped_now: Vec<_> = self.db.dropped().collect();
            if (self.db.store().end(), &kept, &memory, &dropped_now) != (end, &free, &queued, &dropped) {
                return Err("the space the newest commit wrote is not the space the kernel goes on with".into());
            }
        }
        let chain = written.as_ref().map(|read| read.chain.clone()).unwrap_or_default();
        walk::chain_bounded(&chain)?;
        let space = chain.into_iter().map(|(page, _)| page).collect();
        let mut said = Said { end, free, waiting: BTreeSet::new(), space };
        let mut wait = |page: u64, why: &str| match said.waiting.insert(page) {
            true => Ok(()),
            false => Err(format!("page {page} waits twice: the second time {why}")),
        };
        // Nothing waits that nothing holds, but what the newest commit stopped using, which the next commit
        // frees. What a commit stopped using is wanted by the commits before it, so it waits only while one of
        // those is held: its commit's number is past the oldest commit held, or the newest if none is.
        let oldest = self.oldest_held();
        let newest_seq = u64::from_le_bytes(self.db.seq(tree::At::Newest).expect("it is there").to_bytes());
        for (commit, (first, pages)) in queued {
            // What the newest commit stopped using waits for the next, which frees it.
            if commit <= oldest && commit != newest_seq {
                return Err(format!(
                    "pages {first} to {} wait for commit {commit}, and the oldest commit held is {oldest}",
                    first + pages
                ));
            }
            for page in first..first + pages {
                wait(page, "in the queue")?;
            }
        }
        for (commit, child, levels) in dropped {
            let under = walk::pages_under(file, &child, levels);
            for page in under.map_err(|what| format!("a subtree commit {commit} stopped using: {what}"))? {
                wait(page, "under a subtree yet to be taken apart")?;
            }
        }
        // What the write that is open has spilled is its own, and of nothing committed.
        for page in self.db.spilled_pages().to_vec() {
            wait(page, "spilled by the write that is open")?;
        }
        walk::accounted(&newest, &held, &said)?;
        Ok(newest)
    }

    /// What a commit made now would have to take its pages from: the pages that are free, and those that wait
    /// for a commit nothing holds any longer, which a commit frees as it begins; and the end of the file.
    pub fn free_for_a_commit(&self) -> Taken {
        let space = self.db.space();
        let oldest = self.oldest_held();
        let waiting = space.queued().filter(|(commit, _)| *commit <= oldest).map(|(_, extent)| extent);
        let pages: BTreeSet<u64> =
            space.free().chain(waiting).flat_map(|(first, pages)| first..first + pages).collect();
        Taken { free: runs::extents(&pages), end: self.db.store().end(), ..Taken::default() }
    }

    /// The oldest commit anything holds, the newest if nothing is, as what waits is keyed: by the commit's
    /// sequence number, one number ordered as the numbers are.
    fn oldest_held(&self) -> u64 {
        let key = |at| u64::from_le_bytes(self.db.seq(at).expect("it is held").to_bytes());
        self.held.keys().map(|handle| key(tree::At::Held(*handle))).min().unwrap_or(key(tree::At::Newest))
    }

    /// The newest commit's space, read from the file along its chain: the newest page where the commit says it is
    /// and held to its hash, and each before it held to the checksum and the stamp the page after it names, to the
    /// chain's first, in as many pages as the commit says; then what each says, done from the first: none before
    /// anything is committed.
    fn written_space(&self, file: &[u8]) -> Result<Option<WrittenSpace>, String> {
        let Some(spill) = self.db.space_of(tree::At::Newest).map_err(|failed| format!("{failed:?}"))? else {
            return Ok(None);
        };
        let size = self.db.store().page_size();
        let count = spill.len / size as u64;
        // Newest first.
        let mut pages: Vec<(u64, &[u8])> = Vec::new();
        let (mut at, mut named) = (spill.page.get(), None);
        loop {
            if pages.len() as u64 >= count {
                return Err(format!("the newest commit's chain is longer than the {count} pages it says"));
            }
            let start = at as usize * size;
            let bytes = file
                .get(start..start + size)
                .ok_or_else(|| format!("the newest commit's chain, at page {at}, is past the end of the file"))?;
            let read = space::read(bytes).map_err(|why| format!("the chain's page {at}: {why}"))?;
            let held = match named {
                None => hardwood_format::hash::Blake3::of(bytes) == spill.hash,
                Some(Before { checksum, stamp, .. }) => {
                    u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")) == checksum && read.stamp == stamp
                }
            };
            if !held {
                return Err(format!("the chain's page {at} is not what the page after it names"));
            }
            pages.push((at, bytes));
            match read.before {
                Some(before) => (at, named) = (before.page.get(), Some(before)),
                None => break,
            }
        }
        if pages.len() as u64 != count {
            return Err(format!("the newest commit's chain is {} pages, and it says {count}", pages.len()));
        }
        let (mut end, mut free, mut waiting, mut dropped) = (0, BTreeSet::new(), BTreeSet::new(), Vec::new());
        let mut chain = Vec::new();
        for (at, bytes) in pages.into_iter().rev() {
            let read = space::read(bytes).expect("it was read");
            let wrong = |what: &str| format!("the chain's page {at} {what}");
            end = read.end;
            for extent in read.free_out() {
                free.remove(&extent).then_some(()).ok_or_else(|| wrong("frees what was not free"))?;
            }
            for extent in read.free_in() {
                free.insert(extent).then_some(()).ok_or_else(|| wrong("says free what was"))?;
            }
            for entry in read.waiting_out() {
                waiting.remove(&entry).then_some(()).ok_or_else(|| wrong("ends a wait that was not"))?;
            }
            for entry in read.waiting_in() {
                waiting.insert(entry).then_some(()).ok_or_else(|| wrong("begins a wait that was"))?;
            }
            for out in read.dropped_out() {
                let had = dropped.len();
                dropped.retain(|kept: &(u64, Child, u8)| *kept != out);
                if dropped.len() + 1 != had {
                    return Err(wrong("takes out a dropped subtree that was not"));
                }
            }
            dropped.extend(read.dropped_in());
            chain.push((at, read.stamp));
        }
        Ok(Some(WrittenSpace {
            end,
            free: free.into_iter().collect(),
            waiting: waiting.into_iter().collect(),
            dropped,
            chain,
        }))
    }

    /// The free extents the newest commit's space says there are, read from the file: none before anything
    /// is committed.
    ///
    /// # Errors
    ///
    /// What is wrong with the space as written.
    pub fn newest_free(&self) -> Result<Option<Vec<(u64, u64)>>, String> {
        Ok(self.written_space(self.db.store().file().bytes())?.map(|read| read.free))
    }

    /// The pages of the chain the newest commit says its space in, its first first, each with the commit that
    /// wrote it: none before anything is committed.
    ///
    /// # Errors
    ///
    /// What is wrong with the space as written.
    pub fn newest_chain(&self) -> Result<Vec<(u64, Seq)>, String> {
        Ok(self.written_space(self.db.store().file().bytes())?.map(|read| read.chain).unwrap_or_default())
    }

    /// The pages of the chain the newest commit wrote itself.
    ///
    /// # Errors
    ///
    /// What is wrong with the space as written.
    pub fn newest_space(&self) -> Result<Vec<u64>, String> {
        let newest = self.db.seq(tree::At::Newest).expect("the newest commit is there");
        let chain = self.newest_chain()?;
        Ok(chain.into_iter().filter(|(_, stamp)| *stamp == newest).map(|(page, _)| page).collect())
    }

    /// The pages the file was asked to write since its log was last forgotten, as each write's first page and
    /// how many: what a commit took, to go with what was free for it. What the newest commit says of the space
    /// is not among them: it is written after the commit's pages, where its own rule puts it.
    pub fn written(&self) -> Vec<(u64, u64)> {
        let page = self.db.store().page_size() as u64;
        let writes = self.db.store().file().log().into_iter().filter_map(|(asked, did)| match (asked, did) {
            (Asked::Write { at, bytes }, Ok(())) => Some((at / page, (bytes.len() as u64).div_ceil(page))),
            _ => None,
        });
        let space = self.newest_space().unwrap_or_default();
        writes.filter(|(first, _)| !space.contains(first)).collect()
    }

    /// The database, for a check to say what its file refuses next.
    pub fn db_mut(&mut self) -> &mut Db<Sim> {
        &mut self.db
    }
}

/// A commit's space as it was written in the file.
struct WrittenSpace {
    end: u64,
    free: Vec<(u64, u64)>,
    waiting: Vec<(u64, (u64, u64))>,
    dropped: Vec<(u64, Child, u8)>,
    /// The chain's pages, its first first, each with the commit that wrote it.
    chain: Vec<(u64, Seq)>,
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
        Err(Error::NoSuchMark) => Ok(Answer::Refused(Refusal::NoSuchMark)),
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
        let answer = self.asked(op);
        if !op.kind().reads() {
            self.committed = matches!(answer, Ok(Answer::Committed(_)));
        }
        answer
    }
}

impl Kernel {
    fn asked(&mut self, op: &Op) -> Result<Answer, String> {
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
            Op::Hold => {
                let handle = db.hold();
                self.held.insert(handle, db.newest());
                Ok(Answer::Held(handle))
            }
            Op::LetGo(handle) => {
                let let_go = db.let_go(*handle);
                if let_go.is_ok() {
                    self.held.remove(handle);
                }
                answered(let_go, |()| Answer::Done)
            }
            Op::Savepoint => answered(db.savepoint(), Answer::Mark),
            Op::Rollback(mark) => answered(db.rollback(*mark), |()| Answer::Done),
            Op::Release(mark) => answered(db.release(*mark), |()| Answer::Done),
            Op::Put { tree, key, value } => answered(db.put(tree, key, value), Answer::Was),
            Op::Append { tree, key, bytes } => answered(db.append(tree, key, bytes), Answer::Was),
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
        }
    }
}

/// Stop every operation of a list at every one of its calls in turn, and hold the kernel to the reference at
/// each stop. How many stops were made.
///
/// A rate refuses some call of some operation. The call that matters is one particular call of one operation,
/// and a rate may never fall on it. This asks the question of each: for each operation, and for each number of
/// calls the system could let through before refusing one, the list is asked afresh up to that operation, the
/// system is told to refuse the call with so many before it, and the operation is asked. If it was stopped,
/// everything a read can see is held to what the reference has, which has not been asked the operation; the
/// operation is asked again and answers as the reference does; and everything is read once more. When an
/// operation gets through without reaching the call to be refused, it has no more calls to stop it at.
///
/// With `cold`, the kernel forgets every page it keeps before each operation that is to be stopped, so that the
/// operation reads from the file and is stopped at each of those reads too.
///
/// # Errors
///
/// Where the kernel was not the reference: the operation, how many calls were let through, and what differed.
pub fn stopped_at_every_call(page_size: u32, ops: &[Op], kinds: &[Kind], cold: bool) -> Result<u64, String> {
    let mut stops = 0;
    for (nth, op) in ops.iter().enumerate() {
        for through in 0.. {
            let said = |what: &str| format!("operation {nth}, {op:?}, stopped after {through} calls: {what}");
            let (mut reference, mut kernel) = (Reference::new(lift), Kernel::new(page_size));
            for before in &ops[..nth] {
                let answers = (reference.ask(before), kernel.once(before).ok());
                if answers.1.as_ref() != Some(&answers.0) {
                    return Err(said(&format!("with nothing refused, {before:?} is not as the reference")));
                }
            }
            let same = |reference: &mut Reference, kernel: &mut Kernel, when: &str| {
                for read in crate::sweep(reference, kinds) {
                    let answers = (reference.ask(&read), kernel.once(&read).ok());
                    if answers.1.as_ref() != Some(&answers.0) {
                        let (expected, got) = answers;
                        return Err(format!(
                            "{when}, {read:?} answers {got:?} where the reference answers {expected:?}"
                        ));
                    }
                }
                Ok(())
            };
            if cold {
                // Everything the kernel kept is forgotten, so the operation reads its pages from the file, as one
                // asked of a database just opened would: each of those reads is one it can be stopped at.
                kernel.db.forget();
            }
            let put_off = kernel.db.put_off();
            kernel.db.store_mut().file_mut().refuse_after(Some(through));
            let first = kernel.once(op);
            let reached = !kernel.db.store().file().is_to_refuse();
            kernel.db.store_mut().file_mut().refuse_after(None);
            match first {
                Err(Failed::Otherwise(failed)) => return Err(said(&failed)),
                Err(Failed::Refused) => {
                    stops += 1;
                    same(&mut reference, &mut kernel, "stopped, and before it is asked again")
                        .map_err(|what| said(&what))?;
                    let answers = (reference.ask(op), kernel.once(op).ok());
                    if answers.1.as_ref() != Some(&answers.0) {
                        let (expected, got) = answers;
                        return Err(said(&format!(
                            "asked again it answers {got:?} where the reference answers {expected:?}"
                        )));
                    }
                    same(&mut reference, &mut kernel, "asked again and through").map_err(|what| said(&what))?;
                }
                Ok(answer) => {
                    if answer != reference.ask(op) {
                        return Err(said("it got through and is not as the reference"));
                    }
                    // A call refused that the kernel answered past is allowed in one case, which the kernel
                    // counts: a commit, once made, could not read a page of a subtree an earlier commit dropped
                    // and left it for the next. The subtree is then still waiting to be taken apart.
                    let was_put_off =
                        *op == Op::Commit && kernel.db.put_off() == put_off + 1 && kernel.db.dropped().next().is_some();
                    if reached && !was_put_off {
                        // The call was refused and the kernel went on as if it had not been.
                        return Err(said("a call was refused under it and it answered all the same"));
                    }
                    if !reached {
                        break;
                    }
                    // The one read a commit may put off was refused: the commit is made, and has more calls to
                    // be stopped at.
                    stops += 1;
                }
            }
        }
    }
    Ok(stops)
}
