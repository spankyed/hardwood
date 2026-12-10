//! The kernel held to LMDB, on the operations both have.
//!
//! The reference is an ordered map written for this repository, by the one who wrote these checks. LMDB is
//! neither: it is what elmdb runs on today, written by others and run for years. Where the kernel, the reference
//! and LMDB all answer alike, a misreading of what an ordered store does that the kernel and the reference share
//! would have to be LMDB's as well.
//!
//! **What both have.** A write that is begun, committed or given up, one at a time; marks in it, which LMDB has
//! as child transactions; commits held to read from, which LMDB has as read transactions; put, put if absent,
//! delete, get; and rows read in order between two bounds, from either end, which LMDB has as a cursor. Counting
//! a range is the same cursor, counted. LMDB has no compare and put, no delete of a range, no rename or swap of
//! trees, no rank or select, and no summary or hash kept: those are held to the reference alone.
//!
//! **Trees.** A tree here is its rows in one LMDB database under a start that is the tree's own: a byte of one,
//! the length of the name, the name. A name with a byte of zero before it and nothing under it says the tree is
//! there, which is what makes a tree with no rows a tree. So making a tree, dropping one and naming them are
//! puts, deletes and a cursor over one database, in LMDB's transactions; they are not LMDB's named databases,
//! whose handles are not to be opened by one transaction while another that opened one is live, as a commit
//! held while a write makes a tree would have it. A tree made with a layout is made with none: LMDB keeps none.
//!
//! LMDB is linked on Linux, macOS and Windows, and this is held on all three.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::{fs, io};

use hardwood_checks::kernel::{Kernel, lift};
use hardwood_checks::{Drawing, Subject, differs, draw, shrinks, shrunk};
use hardwood_measure::lmdb::{Database, Env, Reading, Writing};
use hardwood_reference::{Answer, At, Kind, Layout, Op, Range, Refusal};

/// The kinds of operation both have.
const KINDS: [Kind; 17] = [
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
    Kind::Put,
    Kind::InsertIfAbsent,
    Kind::Delete,
    Kind::Trees,
    Kind::Get,
    Kind::Scan,
    Kind::Count,
];

/// LMDB as a subject. The environment and its transactions live on a thread of their own, which is asked each
/// operation and answers it: a transaction borrows its environment, and the two are kept together there.
struct Lmdb {
    asks: Option<Sender<Op>>,
    answers: Receiver<Result<Answer, String>>,
    serving: Option<JoinHandle<()>>,
}

impl Lmdb {
    fn new() -> Lmdb {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let name = format!("lmdb-subject-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let (asks, asked) = channel();
        let (answer, answers) = channel();
        let serving = std::thread::spawn(move || serve(dir, asked, answer));
        Lmdb { asks: Some(asks), answers, serving: Some(serving) }
    }
}

impl Subject for Lmdb {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        let gone = || "the thread LMDB is on has ended".to_string();
        self.asks.as_ref().expect("it is asked until it is dropped").send(op.clone()).map_err(|_| gone())?;
        self.answers.recv().map_err(|_| gone())?
    }
}

impl Drop for Lmdb {
    fn drop(&mut self) {
        // With no one left to ask, the thread ends its transactions, closes the environment and removes it.
        self.asks.take();
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
    }
}

fn serve(dir: PathBuf, asked: Receiver<Op>, answer: Sender<Result<Answer, String>>) {
    let _ = fs::remove_dir_all(&dir);
    match fs::create_dir_all(&dir).and_then(|()| Env::open(&dir)) {
        Ok(env) => {
            let mut served =
                Served { env: &env, rows: env.rows(), write: None, held: BTreeMap::new(), handles: 0, commits: 0 };
            for op in asked {
                let said = served.answer(&op).map(|said| said.unwrap_or_else(Answer::Refused));
                if answer.send(said.map_err(|failed| failed.to_string())).is_err() {
                    break;
                }
            }
        }
        Err(failed) => {
            for _ in asked {
                let _ = answer.send(Err(format!("LMDB was not opened: {failed}")));
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The key that says a tree is there.
fn there(tree: &[u8]) -> Vec<u8> {
    [&[0][..], tree].concat()
}

/// What every key of a tree's rows starts with.
fn start(tree: &[u8]) -> io::Result<Vec<u8>> {
    let len = u8::try_from(tree.len()).map_err(|_| io::Error::other("a name of more than 255 bytes"))?;
    Ok([&[1, len][..], tree].concat())
}

/// The first key after every key that starts with `start`.
fn after(start: &[u8]) -> Vec<u8> {
    let mut after = start.to_vec();
    while let Some(last) = after.pop() {
        if last < u8::MAX {
            after.push(last + 1);
            break;
        }
    }
    after
}

/// Where a read is made: a read transaction, or the write.
enum View<'a, 'env> {
    Read(&'a Reading<'env>),
    Write(&'a Writing<'env>),
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

impl View<'_, '_> {
    fn get(&self, rows: Database, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        match self {
            View::Read(reading) => reading.value(rows, key),
            View::Write(writing) => writing.read(rows, key, <[u8]>::to_vec),
        }
    }

    fn scan(
        &self,
        rows: Database,
        range: (Bound<&[u8]>, Bound<&[u8]>),
        backward: bool,
        limit: usize,
    ) -> io::Result<Rows> {
        match self {
            View::Read(reading) => reading.scan(rows, range, backward, limit),
            View::Write(writing) => writing.scan(rows, range, backward, limit),
        }
    }

    /// The rows of a tree within a range of its keys, as the tree's keys.
    fn within(&self, rows: Database, tree: &[u8], range: &Range, backward: bool, limit: usize) -> io::Result<Rows> {
        let start = start(tree)?;
        let under = |key: &Vec<u8>| [&start[..], key].concat();
        let (first, last) = (range.0.as_ref().map(under), range.1.as_ref().map(under));
        let end = after(&start);
        let first = match &first {
            Bound::Included(key) => Bound::Included(&key[..]),
            Bound::Excluded(key) => Bound::Excluded(&key[..]),
            Bound::Unbounded => Bound::Included(&start[..]),
        };
        let last = match &last {
            Bound::Included(key) => Bound::Included(&key[..]),
            Bound::Excluded(key) => Bound::Excluded(&key[..]),
            Bound::Unbounded => Bound::Excluded(&end[..]),
        };
        let found = self.scan(rows, (first, last), backward, limit)?;
        Ok(found.into_iter().map(|(key, value)| (key[start.len()..].to_vec(), value)).collect())
    }
}

/// What the thread holds: the environment, the write if one is open, and the commits held.
struct Served<'env> {
    env: &'env Env,
    rows: Database,
    write: Option<Writing<'env>>,
    held: BTreeMap<u64, Reading<'env>>,
    handles: u64,
    commits: u64,
}

impl<'env> Served<'env> {
    /// Read at `at`, with what `read` makes of the view.
    fn read<T>(&self, at: At, read: impl FnOnce(&View<'_, 'env>) -> io::Result<T>) -> io::Result<Result<T, Refusal>> {
        match at {
            At::Writing => match &self.write {
                Some(writing) => read(&View::Write(writing)).map(Ok),
                None => Ok(Err(Refusal::NoWrite)),
            },
            At::Newest => read(&View::Read(&self.env.read()?)).map(Ok),
            At::Held(handle) => match self.held.get(&handle) {
                Some(reading) => read(&View::Read(reading)).map(Ok),
                None => Ok(Err(Refusal::NoSuchHold)),
            },
        }
    }

    fn answer(&mut self, op: &Op) -> io::Result<Result<Answer, Refusal>> {
        let rows = self.rows;
        // Everything that is not a write is answered first.
        match op {
            Op::Begin => {
                if self.write.is_some() {
                    return Ok(Err(Refusal::WriteOpen));
                }
                self.write = Some(self.env.write()?);
                return Ok(Ok(Answer::Done));
            }
            Op::Hold => {
                self.handles += 1;
                self.held.insert(self.handles, self.env.read()?);
                return Ok(Ok(Answer::Held(self.handles)));
            }
            Op::LetGo(handle) => {
                return Ok(self.held.remove(handle).map(|_| Answer::Done).ok_or(Refusal::NoSuchHold));
            }
            Op::Trees { at } => {
                let names = self.read(*at, |view| {
                    view.scan(rows, (Bound::Included(&[0]), Bound::Excluded(&[1])), false, usize::MAX)
                })?;
                return Ok(
                    names.map(|names| Answer::Names(names.into_iter().map(|(key, _)| key[1..].to_vec()).collect()))
                );
            }
            Op::Get { at, tree, key } => {
                let key = [&start(tree)?[..], key].concat();
                return Ok(self.read(*at, |view| view.get(rows, &key))?.map(Answer::Value));
            }
            Op::Scan { at, tree, range, backward, limit } => {
                let found = self.read(*at, |view| view.within(rows, tree, range, *backward, *limit))?;
                return Ok(found.map(Answer::Pairs));
            }
            Op::Count { at, tree, range } => {
                let found = self.read(*at, |view| view.within(rows, tree, range, false, usize::MAX))?;
                return Ok(found.map(|found| Answer::Number(found.len() as u64)));
            }
            _ => {}
        }
        let Some(mut writing) = self.write.take() else { return Ok(Err(Refusal::NoWrite)) };
        let said = match op {
            Op::Commit => {
                while writing.depth() > 0 {
                    writing.commit_child()?;
                }
                writing.commit()?;
                self.commits += 1;
                return Ok(Ok(Answer::Committed(self.commits)));
            }
            Op::Abort => return Ok(Ok(Answer::Done)),
            Op::Savepoint => writing.child().map(|()| Ok(Answer::Mark(writing.depth()))),
            Op::Rollback(mark) | Op::Release(mark) => {
                if *mark == 0 || *mark > writing.depth() {
                    Ok(Err(Refusal::NoSuchMark))
                } else {
                    // A mark is a child transaction: going back to it undoes it and those inside it, and
                    // letting it go commits them into what they are in.
                    let mut ended = Ok(());
                    while writing.depth() >= *mark && ended.is_ok() {
                        match op {
                            Op::Rollback(_) => writing.abort_child(),
                            _ => ended = writing.commit_child(),
                        }
                    }
                    ended.map(|()| Ok(Answer::Done))
                }
            }
            Op::Create { tree, .. } => {
                start(tree).and_then(|_| writing.put_if_absent(rows, &there(tree), &[])).map(|made| match made {
                    true => Ok(Answer::Done),
                    false => Err(Refusal::TreeThere),
                })
            }
            Op::Drop { tree } => (|| {
                let start = start(tree)?;
                let all = (Bound::Included(&start[..]), Bound::Excluded(&after(&start)[..]));
                for (key, _) in writing.scan(rows, all, false, usize::MAX)? {
                    writing.delete(rows, &key)?;
                }
                Ok(Ok(Answer::Was(writing.delete(rows, &there(tree))?)))
            })(),
            Op::Put { tree, key, value } => (|| {
                let key = [&start(tree)?[..], key].concat();
                let was = writing.read(rows, &key, |_| ())?.is_some();
                writing.put_if_absent(rows, &there(tree), &[])?;
                writing.put(rows, &key, value)?;
                Ok(Ok(Answer::Was(was)))
            })(),
            Op::InsertIfAbsent { tree, key, value } => (|| {
                let did = writing.put_if_absent(rows, &[&start(tree)?[..], key].concat(), value)?;
                if did {
                    writing.put_if_absent(rows, &there(tree), &[])?;
                }
                Ok(Ok(Answer::Did(did)))
            })(),
            Op::Delete { tree, key } => start(tree)
                .and_then(|start| writing.delete(rows, &[&start[..], key].concat()))
                .map(|was| Ok(Answer::Was(was))),
            other => Err(io::Error::other(format!("LMDB has no {other:?}"))),
        };
        self.write = Some(writing);
        said
    }
}

/// The kernel and LMDB, each asked every operation: what they answer, if they answer alike.
struct Both<K: Subject = Kernel> {
    kernel: K,
    lmdb: Lmdb,
}

impl Both {
    fn new() -> Both {
        Both { kernel: Kernel::new(4096), lmdb: Lmdb::new() }
    }
}

impl<K: Subject> Subject for Both<K> {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        let (kernel, lmdb) = (self.kernel.ask(op), self.lmdb.ask(op));
        if kernel == lmdb {
            return kernel;
        }
        let brief = |said: String| if said.len() <= 300 { said } else { format!("{} ...", &said[..300]) };
        Err(format!(
            "the kernel answers {} and LMDB answers {}",
            brief(format!("{kernel:?}")),
            brief(format!("{lmdb:?}"))
        ))
    }
}

/// Operations drawn from `seed` that both have: a tree is made with no layout.
fn drawn(seed: u64, steps: usize, drawing: &Drawing) -> Vec<Op> {
    let plain = |op| match op {
        Op::Create { tree, .. } => Op::Create { tree, layout: Layout::default() },
        other => other,
    };
    draw(seed, steps, drawing, lift).into_iter().map(plain).collect()
}

/// Hold the kernel, LMDB and the reference to each other over operations drawn from each of `seeds`.
fn hold(drawing: &Drawing, seeds: std::ops::RangeInclusive<u64>, steps: usize) {
    for seed in seeds {
        let ops = drawn(seed, steps, drawing);
        let Some(found) = differs(&Both::new, &ops, drawing, lift) else { continue };
        assert!(shrinks(), "seed {seed}: the kernel, LMDB and the reference do not answer alike.\n{found}");
        let small = shrunk(&Both::new, &ops, drawing, lift);
        let each = Drawing { sweep_every: 1, ..drawing.clone() };
        let difference = differs(&Both::new, &small, &each, lift).expect("what it shrank to still differs");
        let listed: Vec<String> = small.iter().map(|op| format!("  {:.300}", format!("{op:?}"))).collect();
        panic!(
            "seed {seed}: the kernel, LMDB and the reference do not answer alike. {} operations show it, of {steps} \
             drawn:\n{}\n{difference}",
            small.len(),
            listed.join("\n")
        );
    }
}

/// A drawing of the kinds both have, with no key longer than LMDB takes: 511 bytes, the tree's start among them.
fn of(drawing: Drawing) -> Drawing {
    Drawing { long_key_one_in: 0, ..drawing }
}

// holds: tree.matches-lmdb
#[test]
fn the_kernel_answers_as_lmdb_on_small_trees_that_meet() {
    hold(&of(Drawing::of(&KINDS)), 1..=40, 400);
}

// holds: tree.matches-lmdb
#[test]
fn the_kernel_answers_as_lmdb_under_marks_six_deep() {
    hold(&of(Drawing::nested(&KINDS)), 1..=20, 600);
}

// holds: tree.matches-lmdb
#[test]
fn the_kernel_answers_as_lmdb_on_trees_several_levels_deep() {
    hold(&of(Drawing::deep(&KINDS)), 1..=3, 6_000);
}

// holds: tree.matches-lmdb
#[test]
fn the_kernel_answers_as_lmdb_on_hundreds_of_trees() {
    hold(&of(Drawing::many_trees(&KINDS)), 1..=2, 4_000);
}

/// A kernel that reads one row too few from the end of a tree: what a cursor set one place wrong does.
struct OneShort(Kernel);

impl Subject for OneShort {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        match (self.0.ask(op)?, op) {
            (Answer::Pairs(mut rows), Op::Scan { backward: true, range: (_, Bound::Excluded(_)), .. }) => {
                rows.pop();
                Ok(Answer::Pairs(rows))
            }
            (answer, _) => Ok(answer),
        }
    }
}

/// The check is held to itself: a kernel that is wrong where LMDB is not is found to differ from LMDB, in a
/// few operations.
#[test]
fn a_kernel_that_reads_one_row_too_few_is_found_by_lmdb() {
    let drawing = of(Drawing::of(&KINDS));
    let make = || Both { kernel: OneShort(Kernel::new(4096)), lmdb: Lmdb::new() };
    let found = (1..=40).find_map(|seed| {
        let ops = drawn(seed, 400, &drawing);
        differs(&make, &ops, &drawing, lift).map(|_| shrunk(&make, &ops, &drawing, lift))
    });
    let small = found.expect("it is found within forty seeds");
    let each = Drawing { sweep_every: 1, ..drawing.clone() };
    let difference = differs(&make, &small, &each, lift).expect("what it shrank to still differs");
    // A read of a commit held needs every hold before the one it reads: those are not taken away.
    let besides = small.iter().filter(|op| **op != Op::Hold).count();
    assert!(besides <= 6, "it shrank to {besides} operations besides holds:\n{difference}");
    assert!(format!("{difference}").contains("the kernel answers"), "{difference}");
}
