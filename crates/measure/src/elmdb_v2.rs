//! What elmdb v2 asks of LMDB for what a consumer asks of it, call by call.
//!
//! A baseline replays a trace on "LMDB as elmdb v2 uses it", and elmdb is not built here. So this lowers each
//! thing a consumer does (make a row, change one, link two, unlink them, destroy one, read one, write a text that
//! carries indexes) to the gets, puts, deletes and cursor walks elmdb's engine makes for it, with keys and values
//! of elmdb's sizes, in elmdb's order, under the child transactions elmdb opens. It was read from elmdb at
//! `3d2793da` (`crates/elmdb-engine/src/commit.rs` and `row.rs`, `crates/elmdb-projections/src/text.rs` and
//! `trigram.rs`), and each method says what it follows.
//!
//! It is done in two parts, so that only elmdb's side is timed. [`ElmdbV2::plan`] turns a commit of the trace into
//! a [`Plan`]: every call LMDB will get, with its key and its value or what its value is made from. That is where
//! the trace's values are filled and its texts cut into terms, and a reading does it before its clock starts.
//! [`ElmdbV2::run`] makes the calls, and compresses and decompresses where elmdb does.
//!
//! What it is not: elmdb. Values have elmdb's sizes and compression and not its encodings, nothing is decoded, no
//! hook runs, no text is tokenized under the clock, and the processor time of the engine above these calls is left
//! out. A baseline taken through it is a floor for what elmdb pays.
//!
//! What is assumed, and a reading through it has to say:
//! - The index on status is one value index over the rows of every type, in one pooled database. Whether the
//!   app's `"indexes": ["status"]` compiles to exactly that was not determined.
//! - The sizes of a text index's shared values are formulas over what this has put in the same bucket, not
//!   elmdb's encodings: a block 18 bytes and 3 a document, positions 1 byte and 8 a document and 1.5 an
//!   occurrence. The cursor walks that recompute a term's bounds are left out.
//! - A trigram's bitmap is 16 bytes and 2 a document.
//! - The child transaction that flushes indexes is opened for every write, whether or not an index has work.
//! - Each write a caller makes (a create, a set, a link, an unlink, a destroy) is a batch of its own.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::CStr;
use std::io;

use crate::lmdb::{Database, Env, Writing};
use crate::trace::{Commit, MESSAGE, Op, Part, SEGMENT, Tree, Value, trigrams_across};

/// The commit of elmdb this follows.
pub const ELMDB: &str = "3d2793da";
/// A field is kept in a database of its own once its encoding is over this (`INLINE_BLOB_THRESHOLD`).
const SPILL: usize = 4096;
/// A row's payload is compressed from this size up, if that shrinks it.
const COMPRESS_ROW: usize = 256;
/// A text index's stored document is compressed from this size up.
const COMPRESS_DOCUMENT: usize = 128;
/// What a row carries before its external id and its payload.
const ROW_HEADER: usize = 40;
/// The commit log keeps this many commits (`COMMIT_LOG_WINDOW`).
const LOG_WINDOW: u64 = 4096;
/// A value index keeps a value's holders under the value itself while there are no more than this many.
const INLINE_HOLDERS: usize = 256;
/// The one kind of link a trace makes.
const LINK_KIND: [u8; 2] = [0, 1];

/// One of elmdb's databases in the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Db {
    /// A row for each entity, under its key as a native integer.
    Entities,
    /// An entity's key under its external id.
    ExtId,
    /// The next key of each kind.
    Sequences,
    /// Adjacency: the list of each type, and three keys a link.
    Adj,
    /// A link, under its key as a native integer.
    Relations,
    /// The schema's epoch, the commit sequence, each index's state.
    Meta,
    /// What each of the last commits touched.
    CommitLog,
    /// A field too large for its row.
    Blobs,
    /// The value index on a row's status: a pooled slot.
    ValueIndex,
    /// The text index on a message's text: a pooled slot.
    TextIndex,
    /// The trigram index on a message's text: a pooled slot.
    TrigramIndex,
}

/// Each database's name in the environment, and whether its keys are native integers. Indexes are elmdb's pooled
/// slots, which it names `p_000` and up.
const DATABASES: [(Db, &CStr, bool); 11] = [
    (Db::Entities, c"entities", true),
    (Db::ExtId, c"ext_id", false),
    (Db::Sequences, c"sequences", false),
    (Db::Adj, c"adj", false),
    (Db::Relations, c"relations", true),
    (Db::Meta, c"meta", false),
    (Db::CommitLog, c"commit_log", false),
    (Db::Blobs, c"blobs", false),
    (Db::ValueIndex, c"p_000", false),
    (Db::TextIndex, c"p_001", false),
    (Db::TrigramIndex, c"p_002", false),
];

/// One thing asked of LMDB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Begin a child of the innermost transaction.
    Child,
    /// Commit the innermost child into its parent.
    CommitChild,
    /// Get the value under a key.
    Get(Db, Vec<u8>),
    /// Get a large field and decompress it.
    Unpack(Db, Vec<u8>),
    /// Put a value under a key.
    Put(Db, Vec<u8>, Vec<u8>),
    /// Put a value under a key that must not be there.
    PutIfAbsent(Db, Vec<u8>, Vec<u8>),
    /// Put `head` and then `body`, the body compressed at zstd level 1 when it is `from` bytes or more.
    Pack {
        /// The database.
        db: Db,
        /// The key.
        key: Vec<u8>,
        /// What is put as it is, before the body.
        head: Vec<u8>,
        /// What is compressed.
        body: Vec<u8>,
        /// The least size of body that is compressed.
        from: usize,
        /// Whether the body's length, four bytes, is put before it when it is compressed, and the body is left as
        /// it is when compressing does not shrink it: so for a row and a large field, and not for a document.
        framed: bool,
    },
    /// Delete a key.
    Delete(Db, Vec<u8>),
    /// Walk every key that begins with a prefix, by a cursor.
    Walk(Db, Vec<u8>),
}

/// How many of each thing a plan asks of LMDB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Child transactions begun.
    pub children: usize,
    /// Gets, those that decompress what they get included.
    pub gets: usize,
    /// Puts.
    pub puts: usize,
    /// Deletes.
    pub deletes: usize,
    /// Cursor walks.
    pub walks: usize,
    /// The bytes of the values put, before any is compressed.
    pub put_bytes: usize,
}

impl std::ops::AddAssign for Counts {
    fn add_assign(&mut self, other: Counts) {
        self.children += other.children;
        self.gets += other.gets;
        self.puts += other.puts;
        self.deletes += other.deletes;
        self.walks += other.walks;
        self.put_bytes += other.put_bytes;
    }
}

/// Everything one commit asks of LMDB, in order, inside one write transaction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// Each thing asked.
    pub acts: Vec<Act>,
}

impl Plan {
    /// How many of each thing it asks.
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for act in &self.acts {
            match act {
                Act::Child => counts.children += 1,
                Act::CommitChild => {}
                Act::Get(..) | Act::Unpack(..) => counts.gets += 1,
                Act::Put(_, _, value) | Act::PutIfAbsent(_, _, value) => {
                    counts.puts += 1;
                    counts.put_bytes += value.len();
                }
                Act::Pack { head, body, .. } => {
                    counts.puts += 1;
                    counts.put_bytes += head.len() + body.len();
                }
                Act::Delete(..) => counts.deletes += 1,
                Act::Walk(..) => counts.walks += 1,
            }
        }
        counts
    }
}

/// A row this has put: its key, and the text it holds if it is a message.
#[derive(Debug, Clone)]
struct Row {
    key: u64,
    external: Vec<u8>,
    text: Value,
}

/// What the text index holds of one bucket of 128 entities: how many of them have a document, and for each term
/// how many hold it and how often in all.
#[derive(Debug, Clone, Default)]
struct Bucket {
    documents: usize,
    terms: HashMap<u32, (usize, usize)>,
}

/// One thing a caller asks of elmdb, as the trace's operations come to it.
enum Call<'a> {
    /// Read a row.
    Read(&'a [u8]),
    /// Read a row's text.
    ReadText(&'a [u8]),
    /// Read the rows linked from one.
    Linked(&'a [u8]),
    /// Make or change a row, with its text if that is written, and its index entries.
    Write { key: &'a [u8], value: Value, text: Option<Value>, entries: Vec<&'a Op> },
    /// Link two rows.
    Link(&'a [u8]),
    /// Unlink two rows.
    Unlink(&'a [u8]),
    /// Destroy a row.
    Destroy(&'a [u8]),
}

/// elmdb v2's databases in one environment, and what it would know between commits.
pub struct ElmdbV2<'env> {
    env: &'env Env,
    databases: Vec<(Db, Database)>,
    /// Whether a message's text carries a text index and a trigram index.
    indexed: bool,
    /// Each row by the number the trace gave it.
    rows: HashMap<u64, Row>,
    /// Each link's key by the numbers of its two ends.
    links: BTreeMap<(u64, u64), u64>,
    next_key: u64,
    next_link: u64,
    seq: u64,
    touched: Vec<u64>,
    /// The text index: a number for each term, how many documents hold each, and each bucket.
    term_ids: HashMap<Vec<u8>, u32>,
    term_documents: Vec<usize>,
    buckets: HashMap<u64, Bucket>,
    /// The trigram index: how many entities of a block hold each trigram.
    trigram_holders: HashMap<([u8; 3], u64), usize>,
    /// The value index: for each status, how many entities of each range of 256 keys hold it.
    status_holders: HashMap<Vec<u8>, BTreeMap<u64, usize>>,
}

fn be(number: u64) -> [u8; 8] {
    number.to_be_bytes()
}

/// The number the trace gave a row, which every key about it ends with.
fn number_of(key: &[u8]) -> io::Result<u64> {
    let last = key.len().checked_sub(8).and_then(|at| key.get(at..)).ok_or_else(|| unknown("a key", key))?;
    Ok(u64::from_be_bytes(last.try_into().expect("eight bytes")))
}

/// The numbers of the two ends of a link, from the key at its source: the last sixteen bytes but for the stroke
/// between them.
fn ends_of(key: &[u8]) -> io::Result<(u64, u64)> {
    let to = number_of(key)?;
    let from = key.len().checked_sub(17).map(|at| &key[at..at + 8]).ok_or_else(|| unknown("a link", key))?;
    Ok((u64::from_be_bytes(from.try_into().expect("eight bytes")), to))
}

fn unknown(what: &str, key: &[u8]) -> io::Error {
    io::Error::other(format!("elmdb's lowering does not know {what}: {}", String::from_utf8_lossy(key)))
}

/// The type of a row, from its key in the trace: what is between `row/` and the stroke before its number.
fn kind_of(key: &[u8]) -> &[u8] {
    key.get(4..key.len().saturating_sub(9)).unwrap_or_default()
}

/// A text's terms in order of spelling, each with the places it is at, counted in words.
fn document(text: &[u8]) -> BTreeMap<&[u8], Vec<u32>> {
    let mut terms: BTreeMap<&[u8], Vec<u32>> = BTreeMap::new();
    let words = text.split(|byte| !byte.is_ascii_alphabetic()).filter(|word| !word.is_empty());
    for (place, word) in words.enumerate() {
        terms.entry(word).or_default().push(place as u32);
    }
    terms
}

fn varint(mut number: u32, into: &mut Vec<u8>) {
    while number >= 0x80 {
        into.push(number as u8 | 0x80);
        number >>= 7;
    }
    into.push(number as u8);
}

/// A document as the text index stores it, before it is compressed: each term, how often, and where.
fn stored(document: &BTreeMap<&[u8], Vec<u32>>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (term, places) in document {
        bytes.extend_from_slice(term);
        bytes.push(0);
        varint(places.len() as u32, &mut bytes);
        let mut last = 0;
        for place in places {
            varint(place - last, &mut bytes);
            last = *place;
        }
    }
    bytes
}

/// What [`Act::Pack`] puts: `head`, then `body`, compressed at zstd level 1 if it is `from` bytes or more, and
/// `framed`, its length before it where it is compressed and the body as it is where compressing does not shrink it.
///
/// # Errors
///
/// What zstd refused.
pub fn packed(head: &[u8], body: &[u8], from: usize, framed: bool) -> io::Result<Vec<u8>> {
    let mut value = head.to_vec();
    if body.len() >= from {
        let packed = zstd::bulk::compress(body, 1)?;
        if !framed {
            value.extend_from_slice(&packed);
        } else if packed.len() + 4 < body.len() || from == 0 {
            value.extend_from_slice(&(body.len() as u32).to_be_bytes());
            value.extend_from_slice(&packed);
        } else {
            value.extend_from_slice(body);
        }
    } else {
        value.extend_from_slice(body);
    }
    Ok(value)
}

/// What [`Act::Unpack`] does with what it found: one byte, the length the field has, and the field at zstd level 1,
/// which is what [`Act::Pack`] puts for one, decompressed.
///
/// # Errors
///
/// What zstd refused.
pub fn unpacked(held: &[u8]) -> io::Result<()> {
    match held {
        [_, a, b, c, d, packed @ ..] => {
            let len = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
            zstd::bulk::decompress(packed, len).map(|_| ())
        }
        _ => Ok(()),
    }
}

/// The name a database has in the environment, which a reading of the door names its tree by.
#[must_use]
pub fn name(db: Db) -> &'static CStr {
    DATABASES.iter().find(|(held, ..)| *held == db).expect("every database is named").1
}

/// A put of `bytes` bytes, or a delete where nothing is left to put.
fn put_or_delete(db: Db, key: Vec<u8>, bytes: Option<usize>) -> Act {
    match bytes {
        Some(bytes) => Act::Put(db, key, vec![0; bytes]),
        None => Act::Delete(db, key),
    }
}

impl<'env> ElmdbV2<'env> {
    /// Open elmdb's databases in `env`, making them if they are not there. `indexed` is whether a message's text
    /// carries a text index and a trigram index.
    pub fn open(env: &'env Env, indexed: bool) -> io::Result<ElmdbV2<'env>> {
        let mut databases = Vec::with_capacity(DATABASES.len());
        for (db, name, integers) in DATABASES {
            databases.push((db, if integers { env.database_of_integers(name)? } else { env.database(name)? }));
        }
        Ok(ElmdbV2 {
            env,
            databases,
            indexed,
            rows: HashMap::new(),
            links: BTreeMap::new(),
            next_key: 1,
            next_link: 1,
            seq: 0,
            touched: Vec::new(),
            term_ids: HashMap::new(),
            term_documents: Vec::new(),
            buckets: HashMap::new(),
            trigram_holders: HashMap::new(),
            status_holders: HashMap::new(),
        })
    }

    fn database(&self, db: Db) -> Database {
        self.databases.iter().find(|(held, _)| *held == db).expect("every database is opened").1
    }

    /// How many commits have been planned through this.
    pub fn commits(&self) -> u64 {
        self.seq
    }

    /// How many rows `entities` holds, by a cursor over it.
    pub fn entities(&self) -> io::Result<u64> {
        self.env.read()?.count(self.database(Db::Entities), &0_u64.to_ne_bytes(), &u64::MAX.to_ne_bytes())
    }

    /// How many keys each of the three indexes holds: on a row's status, and on a message's text by term and by
    /// trigram.
    pub fn indexes(&self) -> io::Result<[u64; 3]> {
        let reading = self.env.read()?;
        let all = |db| reading.count(self.database(db), &[0], &[0xff; 9]);
        Ok([all(Db::ValueIndex)?, all(Db::TextIndex)?, all(Db::TrigramIndex)?])
    }

    /// What one commit of the trace asks of LMDB, as elmdb makes it: a child transaction for each unit inside the
    /// outermost, and the engine's own two for each write. A plan is made once and run once, in the order made:
    /// making it is what moves on what this knows of the file.
    pub fn plan(&mut self, commit: &Commit) -> io::Result<Plan> {
        self.planned(commit, true)
    }

    /// The plan of a commit that loads the file, which is not a reading: the same calls with no child
    /// transactions, as a bulk load makes them.
    pub fn plan_of_a_load(&mut self, commit: &Commit) -> io::Result<Plan> {
        self.planned(commit, false)
    }

    fn planned(&mut self, commit: &Commit, nested: bool) -> io::Result<Plan> {
        let mut acts = Vec::new();
        self.begin(&mut acts);
        self.parts(&mut acts, &commit.parts, nested)?;
        self.end(&mut acts);
        Ok(Plan { acts })
    }

    /// Make a plan's calls in one write transaction and commit it. Not synced.
    pub fn run(&self, plan: &Plan) -> io::Result<()> {
        let mut writing = self.env.write()?;
        for act in &plan.acts {
            self.act(&mut writing, act)?;
        }
        writing.commit()
    }

    /// Plan a commit and run it.
    pub fn commit(&mut self, commit: &Commit) -> io::Result<()> {
        let plan = self.plan(commit)?;
        self.run(&plan)
    }

    /// Plan a commit of the load and run it.
    pub fn load(&mut self, commit: &Commit) -> io::Result<()> {
        let plan = self.plan_of_a_load(commit)?;
        self.run(&plan)
    }

    fn act(&self, writing: &mut Writing<'_>, act: &Act) -> io::Result<()> {
        match act {
            Act::Child => writing.child(),
            Act::CommitChild => writing.commit_child(),
            Act::Get(db, key) => writing.get(self.database(*db), key).map(|_| ()),
            Act::Unpack(db, key) => writing.read(self.database(*db), key, unpacked)?.unwrap_or(Ok(())),
            Act::Put(db, key, value) => writing.put(self.database(*db), key, value),
            Act::PutIfAbsent(db, key, value) => writing.put_if_absent(self.database(*db), key, value).map(|_| ()),
            Act::Pack { db, key, head, body, from, framed } => {
                writing.put(self.database(*db), key, &packed(head, body, *from, *framed)?)
            }
            Act::Delete(db, key) => writing.delete(self.database(*db), key).map(|_| ()),
            Act::Walk(db, prefix) => writing.walk(self.database(*db), prefix).map(|_| ()),
        }
    }

    /// What begins every commit (commit.rs:2296-2309): the schema's epoch and the commit sequence are read.
    fn begin(&mut self, acts: &mut Vec<Act>) {
        self.touched.clear();
        acts.push(Act::Get(Db::Meta, b"schema_epoch".to_vec()));
        acts.push(Act::Get(Db::Meta, b"commit_seq".to_vec()));
    }

    /// What ends every commit (commit.rs:2500-2517): the sequence is put, the commit log gets its entry (a little
    /// JSON naming up to 64 of the entities touched, and no row data), the maintenance sequence is read, and the
    /// log entry a window back is deleted.
    fn end(&mut self, acts: &mut Vec<Act>) {
        self.seq += 1;
        acts.push(Act::Put(Db::Meta, b"commit_seq".to_vec(), be(self.seq).to_vec()));
        let named: Vec<String> = self.touched.iter().take(64).map(u64::to_string).collect();
        let entry = format!(
            "{{\"seq\":{},\"schema_epoch\":1,\"types\":[1],\"rels\":[],\"keys\":[{}]}}",
            self.seq,
            named.join(",")
        );
        acts.push(Act::Put(Db::CommitLog, Self::log_key(self.seq), entry.into_bytes()));
        acts.push(Act::Get(Db::Meta, b"maint_seq".to_vec()));
        if self.seq > LOG_WINDOW {
            acts.push(Act::Delete(Db::CommitLog, Self::log_key(self.seq - LOG_WINDOW)));
        }
    }

    fn log_key(seq: u64) -> Vec<u8> {
        [&[0x01][..], &be(seq)].concat()
    }

    fn parts(&mut self, acts: &mut Vec<Act>, parts: &[Part], nested: bool) -> io::Result<()> {
        let mut ops: Vec<&Op> = Vec::new();
        for part in parts {
            match part {
                Part::Op(op) => ops.push(op),
                Part::Unit(inside) => {
                    self.calls(acts, &std::mem::take(&mut ops), nested)?;
                    // A unit is a savepoint, which in elmdb v2 is a child transaction.
                    if nested {
                        acts.push(Act::Child);
                    }
                    self.parts(acts, inside, nested)?;
                    if nested {
                        acts.push(Act::CommitChild);
                    }
                }
            }
        }
        self.calls(acts, &ops, nested)
    }

    /// The operations of a unit as the calls a caller makes of elmdb, and each call planned.
    ///
    /// The trace gives a row, its text and its index entries as operations of their own, where a caller makes one
    /// call: a text written just before its row is put, or just after, is that put's, and index entries are the
    /// put's before them. The two keys of a link are one link.
    fn calls(&mut self, acts: &mut Vec<Act>, ops: &[&Op], nested: bool) -> io::Result<()> {
        let refused = |op: &Op| io::Error::other(format!("elmdb's lowering has no {op:?}"));
        let mut calls: Vec<Call<'_>> = Vec::new();
        let mut waiting: Option<(&[u8], Value)> = None;
        for op in ops.iter().copied() {
            match op {
                Op::Get { tree: Tree::Rows, key } => calls.push(Call::Read(key)),
                Op::Get { tree: Tree::Large, key } => calls.push(Call::ReadText(key)),
                Op::Scan { tree: Tree::Edges, prefix } => calls.push(Call::Linked(prefix)),
                Op::Put { tree: Tree::Rows, key, value } => {
                    let text = match waiting.take() {
                        Some((field, text)) if number_of(field)? == number_of(key)? => Some(text),
                        Some(_) => return Err(refused(op)),
                        None => None,
                    };
                    calls.push(Call::Write { key, value: *value, text, entries: Vec::new() });
                }
                Op::Put { tree: Tree::Large, key, value } | Op::Append { tree: Tree::Large, key, then: value, .. } => {
                    match calls.last_mut() {
                        Some(Call::Write { key: row, text: text @ None, .. }) if number_of(row)? == number_of(key)? => {
                            *text = Some(*value);
                        }
                        _ if waiting.is_none() => waiting = Some((key.as_slice(), *value)),
                        _ => return Err(refused(op)),
                    }
                }
                Op::Put { tree: Tree::Index, .. } | Op::Delete { tree: Tree::Index, .. } => match calls.last_mut() {
                    Some(Call::Write { entries, .. }) => entries.push(op),
                    _ => return Err(refused(op)),
                },
                Op::Put { tree: Tree::Edges, key, .. } if key.starts_with(b"edge/out/") => calls.push(Call::Link(key)),
                Op::Delete { tree: Tree::Edges, key } if key.starts_with(b"edge/out/") => {
                    calls.push(Call::Unlink(key));
                }
                // The key at a link's other end is the same link.
                Op::Put { tree: Tree::Edges, .. } | Op::Delete { tree: Tree::Edges, .. } => {}
                Op::Delete { tree: Tree::Rows, key } => calls.push(Call::Destroy(key)),
                other => return Err(refused(other)),
            }
        }
        if let Some((field, _)) = waiting {
            return Err(unknown("a text written with no put of its row", field));
        }
        for call in calls {
            match call {
                Call::Read(key) => self.read(acts, key)?,
                Call::ReadText(key) => self.read_text(acts, key)?,
                Call::Linked(prefix) => self.linked(acts, prefix)?,
                Call::Write { key, value, text, entries } => self.write(acts, nested, key, value, text, &entries)?,
                Call::Link(key) => self.link(acts, nested, key)?,
                Call::Unlink(key) => self.unlink(acts, nested, key)?,
                Call::Destroy(key) => self.destroy(acts, nested, key)?,
            }
        }
        Ok(())
    }

    fn row(&self, number: u64, key: &[u8]) -> io::Result<&Row> {
        self.rows.get(&number).ok_or_else(|| unknown("a row that was never put", key))
    }

    /// A write's two savepoints begin: the engine wraps a batch in one (`exec_batch_and_flush`).
    fn batch(acts: &mut Vec<Act>, nested: bool) {
        if nested {
            acts.push(Act::Child);
        }
    }

    /// The batch is done and the engine opens one more to flush what it left for the indexes
    /// (`flush_projections`). Whether that one opens when no index has anything pending was not confirmed; it is
    /// included.
    fn flush(acts: &mut Vec<Act>, nested: bool) {
        if nested {
            acts.push(Act::Child);
        }
    }

    fn done(acts: &mut Vec<Act>, nested: bool) {
        if nested {
            acts.push(Act::CommitChild);
            acts.push(Act::CommitChild);
        }
    }

    /// A row read by its id: the id is looked up and the row got.
    fn read(&self, acts: &mut Vec<Act>, key: &[u8]) -> io::Result<()> {
        let row = self.row(number_of(key)?, key)?;
        acts.push(Act::Get(Db::ExtId, row.external.clone()));
        acts.push(Act::Get(Db::Entities, row.key.to_ne_bytes().to_vec()));
        Ok(())
    }

    /// A row's text read: the row, and the text from `blobs`, decompressed, when it is kept there.
    fn read_text(&self, acts: &mut Vec<Act>, field: &[u8]) -> io::Result<()> {
        let row = self.row(number_of(field)?, field)?;
        acts.push(Act::Get(Db::ExtId, row.external.clone()));
        acts.push(Act::Get(Db::Entities, row.key.to_ne_bytes().to_vec()));
        if row.text.len as usize > SPILL {
            acts.push(Act::Unpack(Db::Blobs, Self::field_key(row.key)));
        }
        Ok(())
    }

    /// The rows linked from one, read: its links walked, and each row at the far end got.
    fn linked(&self, acts: &mut Vec<Act>, prefix: &[u8]) -> io::Result<()> {
        let source =
            prefix.len().checked_sub(9).map(|at| &prefix[at..at + 8]).ok_or_else(|| unknown("a walk", prefix))?;
        let number = u64::from_be_bytes(source.try_into().expect("eight bytes"));
        let row = self.row(number, prefix)?;
        acts.push(Act::Get(Db::ExtId, row.external.clone()));
        acts.push(Act::Walk(Db::Adj, Self::links_from(row.key)));
        for ((_, to), _) in self.links.range((number, 0)..=(number, u64::MAX)) {
            acts.push(Act::Get(Db::Entities, self.row(*to, prefix)?.key.to_ne_bytes().to_vec()));
        }
        Ok(())
    }

    /// The 10-byte key of a row's one large field in `blobs`: the entity's key and the field's number.
    fn field_key(entity: u64) -> Vec<u8> {
        [&be(entity)[..], &[0, 1]].concat()
    }

    /// The key of an entity in the list of its type: 11 bytes, and nothing under it.
    fn listed(entity: u64) -> Vec<u8> {
        [&[0x05, 0, 1][..], &be(entity)].concat()
    }

    /// What the keys of a row's links out begin with: 11 bytes.
    fn links_from(entity: u64) -> Vec<u8> {
        [&[0x01][..], &be(entity), &LINK_KIND].concat()
    }

    /// A row as elmdb stores it, for size (row.rs:225-240): what is put as it is, and what is compressed.
    ///
    /// A 40-byte header and the external id are as they are. After them is the payload: 8 bytes a field of
    /// directory, then each field, a string 5 bytes and itself, an integer 9. An ordinary row has one string. A
    /// segment has where it goes in the text and what it holds. A message has a string and its text, which is in
    /// the row while it is no more than 4,096 bytes and 9 bytes of where it is once it is more. The payload is
    /// compressed at zstd level 1 if it is 256 bytes or more and that shrinks it, with its length before it.
    fn encoded(row: &Row, kind: &[u8], value: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut head = vec![0; ROW_HEADER];
        head.extend_from_slice(&row.external);
        let mut body = Vec::new();
        let string = |body: &mut Vec<u8>, bytes: &[u8]| {
            body.extend_from_slice(&[0; 5]);
            body.extend_from_slice(bytes);
        };
        if kind == SEGMENT.as_bytes() {
            body.extend_from_slice(&[0; 16 + 9]);
            string(&mut body, value);
        } else if kind == MESSAGE.as_bytes() {
            body.extend_from_slice(&[0; 16]);
            string(&mut body, value);
            if row.text.len as usize > SPILL {
                body.extend_from_slice(&[0; 9]);
            } else {
                string(&mut body, &row.text.fill());
            }
        } else {
            body.extend_from_slice(&[0; 8]);
            string(&mut body, value);
        }
        (head, body)
    }

    /// A row put, with its text if that is written and its index entries: made if the row is new (`Create`,
    /// commit.rs:2601-2702), changed if it is there (`Patch`, commit.rs:3030-3067).
    fn write(
        &mut self,
        acts: &mut Vec<Act>,
        nested: bool,
        key: &[u8],
        value: Value,
        text: Option<Value>,
        entries: &[&Op],
    ) -> io::Result<()> {
        let number = number_of(key)?;
        let kind = kind_of(key);
        Self::batch(acts, nested);
        let had = self.rows.get(&number).map(|row| row.text);
        if had.is_none() {
            if kind == SEGMENT.as_bytes() {
                // The app does not name a segment: elmdb generates its id from a sequence (commit.rs:2552-2575).
                // The get of `ext_id` below is of that candidate.
                acts.push(Act::Get(Db::Sequences, b"\x01id".to_vec()));
                acts.push(Act::Put(Db::Sequences, b"\x01id".to_vec(), be(self.next_key).to_vec()));
            }
            acts.push(Act::Get(Db::ExtId, key.to_vec()));
            acts.push(Act::Get(Db::Sequences, b"\x01entity".to_vec()));
            let entity = self.next_key;
            self.next_key += 1;
            acts.push(Act::Put(Db::Sequences, b"\x01entity".to_vec(), be(self.next_key).to_vec()));
            acts.push(Act::PutIfAbsent(Db::ExtId, key.to_vec(), be(entity).to_vec()));
            self.rows.insert(number, Row { key: entity, external: key.to_vec(), text: Value::new(0, 0) });
        } else {
            // A patch reads the row, and reads it again to list the fields it keeps in `blobs`
            // (commit.rs:3040-3046).
            let entity = self.rows[&number].key.to_ne_bytes().to_vec();
            acts.push(Act::Get(Db::ExtId, key.to_vec()));
            acts.push(Act::Get(Db::Entities, entity.clone()));
            acts.push(Act::Get(Db::Entities, entity));
        }
        let entity = self.rows[&number].key;
        self.touched.push(entity);
        let was = had.unwrap_or(Value::new(0, 0));
        if let Some(text) = text {
            // A large field is written whole, which is the only way elmdb v2 writes one (row.rs:617-639): the
            // one that was there is read and decompressed, and the new one put as one byte, its length, and all
            // of it at zstd level 1.
            let field = Self::field_key(entity);
            if was.len as usize > SPILL {
                acts.push(Act::Unpack(Db::Blobs, field.clone()));
            }
            if text.len as usize > SPILL {
                acts.push(Act::Pack {
                    db: Db::Blobs,
                    key: field,
                    head: vec![0x01],
                    body: text.fill(),
                    from: 0,
                    framed: true,
                });
            } else if was.len as usize > SPILL {
                acts.push(Act::Delete(Db::Blobs, field));
            }
            self.rows.get_mut(&number).expect("it was put above").text = text;
        }
        let (head, body) = Self::encoded(&self.rows[&number], kind, &value.fill());
        acts.push(Act::Pack {
            db: Db::Entities,
            key: entity.to_ne_bytes().to_vec(),
            head,
            body,
            from: COMPRESS_ROW,
            framed: true,
        });
        if had.is_none() {
            acts.push(Act::Put(Db::Adj, Self::listed(entity), Vec::new()));
        }

        Self::flush(acts, nested);
        if !entries.is_empty() {
            acts.push(Act::Get(Db::Meta, Self::index_state(0)));
        }
        for entry in entries {
            match entry {
                Op::Put { key, .. } => self.value_index(acts, entity, key, true)?,
                Op::Delete { key, .. } => self.value_index(acts, entity, key, false)?,
                other => return Err(io::Error::other(format!("not an index entry: {other:?}"))),
            }
        }
        if let Some(text) = text.filter(|text| self.indexed && kind == MESSAGE.as_bytes() && *text != was) {
            let (old, new) = (was.fill(), text.fill());
            self.text_index(acts, entity, &old, &new);
            self.trigram_index(acts, entity, &old, &new);
        }
        Self::done(acts, nested);
        Ok(())
    }

    /// An entity put into the value index under a value, or taken out (`elmdb-projections/src/value.rs`,
    /// `insert_posting` 458-500, `apply_delta` 659-675).
    ///
    /// Under the value alone is either every entity that holds it, 3 bytes and 8 a holder, while no more than 256
    /// do; or, past that, 9 bytes of how many. Past that the holders are in buckets, one for each range of 256
    /// entity keys, a byte a holder. So an entry is a get and a put of the value's own key and, for a value many
    /// hold, of one bucket. A value's 257th holder moves them all into buckets, and its fall back to 256 moves
    /// them back.
    fn value_index(&mut self, acts: &mut Vec<Act>, entity: u64, key: &[u8], holds: bool) -> io::Result<()> {
        const DB: Db = Db::ValueIndex;
        // The value is what the trace's key has between its last two strokes, before the row's number.
        let before = key.len().checked_sub(9).map(|at| &key[..at]).ok_or_else(|| unknown("an index entry", key))?;
        let value = before.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
        // A string in a key: a tag, its bytes, and two bytes that end it.
        let encoded = [&[0x05][..], value, &[0, 0]].concat();
        let main = [&[0x01][..], &encoded].concat();
        let bucket_of = |range: u64| [&[0x05][..], &encoded, &be(range)].concat();
        let ranges = self.status_holders.entry(value.to_vec()).or_default();
        let before: usize = ranges.values().sum();
        let here = ranges.entry(entity >> 8).or_default();
        *here =
            if holds { *here + 1 } else { here.checked_sub(1).ok_or_else(|| unknown("an entry to take out", key))? };
        let here = *here;
        if here == 0 {
            ranges.remove(&(entity >> 8));
        }
        let after = if holds { before + 1 } else { before - 1 };
        acts.push(Act::Get(DB, main.clone()));
        if before > INLINE_HOLDERS || after > INLINE_HOLDERS {
            acts.push(Act::Get(DB, bucket_of(entity >> 8)));
        }
        if after > INLINE_HOLDERS && before <= INLINE_HOLDERS {
            // The 257th holder: every holder goes into the bucket of its range.
            for (range, holders) in ranges.iter() {
                acts.push(Act::Put(DB, bucket_of(*range), vec![0; *holders]));
            }
        } else if after <= INLINE_HOLDERS && before > INLINE_HOLDERS {
            // Back to 256: the buckets go, and the holders are under the value again.
            acts.push(Act::Walk(DB, [&[0x05][..], &encoded].concat()));
            for range in ranges.keys().copied().chain((here == 0).then_some(entity >> 8)) {
                acts.push(Act::Delete(DB, bucket_of(range)));
            }
        } else if after > INLINE_HOLDERS {
            acts.push(put_or_delete(DB, bucket_of(entity >> 8), (here > 0).then_some(here)));
        }
        let under = if after > INLINE_HOLDERS { 9 } else { 3 + 8 * after };
        acts.push(put_or_delete(DB, main, (after > 0).then_some(under)));
        Ok(())
    }

    /// The key of an index's build state in `meta`, which each index gets before it does anything: 14 bytes.
    fn index_state(index: u32) -> Vec<u8> {
        [&b"idx_state:"[..], &index.to_be_bytes()].concat()
    }

    fn term_id(&mut self, term: &[u8]) -> u32 {
        if let Some(id) = self.term_ids.get(term) {
            return *id;
        }
        let id = self.term_documents.len() as u32;
        self.term_ids.insert(term.to_vec(), id);
        self.term_documents.push(0);
        id
    }

    /// The text index kept for a text that changed (`elmdb-projections/src/text.rs`, `apply_delta` 1104-1142).
    ///
    /// It does not diff: every term of the old text is removed (956-1032) and every term of the new one inserted
    /// (1034-1101). Each is a get and a put of the term's block, its positions and its dictionary entry, where a
    /// block and positions are shared with the 127 other entities of the bucket. The sizes of those shared values
    /// are formulas over what this has put in the bucket: see the module's assumptions.
    fn text_index(&mut self, acts: &mut Vec<Act>, entity: u64, old: &[u8], new: &[u8]) {
        const DB: Db = Db::TextIndex;
        let bucket = entity >> 7;
        let tagged = |tag: u8, rest: &[u8]| [&[tag][..], rest].concat();
        let of_term = |tag: u8, term: &[u8]| [&[tag][..], term, &[0], &be(bucket)].concat();
        let (stats, stored_at, lengths) = (vec![0x00], tagged(0x03, &be(entity)), tagged(0x04, &be(bucket)));
        acts.push(Act::Get(Db::Meta, Self::index_state(1)));
        acts.push(Act::Get(DB, stats.clone()));
        acts.push(Act::Get(DB, stored_at.clone()));
        for (text, inserting) in [(old, false), (new, true)] {
            if text.is_empty() {
                continue;
            }
            let document = document(text);
            let held = self.buckets.entry(bucket).or_default();
            held.documents = if inserting { held.documents + 1 } else { held.documents - 1 };
            let documents = held.documents;
            acts.push(Act::Get(DB, lengths.clone()));
            acts.push(put_or_delete(DB, lengths.clone(), (documents > 0).then_some(2 + 9 * documents)));
            for (term, places) in &document {
                let id = self.term_id(term);
                let held = self.buckets.entry(bucket).or_default().terms.entry(id).or_default();
                *held =
                    if inserting { (held.0 + 1, held.1 + places.len()) } else { (held.0 - 1, held.1 - places.len()) };
                let (holders, occurrences) = *held;
                let everywhere = &mut self.term_documents[id as usize];
                *everywhere = if inserting { *everywhere + 1 } else { *everywhere - 1 };
                let some = holders > 0;
                acts.push(Act::Get(DB, of_term(0x02, term)));
                acts.push(put_or_delete(DB, of_term(0x02, term), some.then_some(18 + 3 * holders)));
                acts.push(Act::Get(DB, of_term(0x05, term)));
                acts.push(put_or_delete(
                    DB,
                    of_term(0x05, term),
                    some.then_some(1 + 8 * holders + occurrences * 3 / 2),
                ));
                acts.push(Act::Get(DB, tagged(0x01, term)));
                acts.push(put_or_delete(DB, tagged(0x01, term), (*everywhere > 0).then_some(16)));
            }
            if inserting {
                acts.push(Act::Pack {
                    db: DB,
                    key: stored_at.clone(),
                    head: Vec::new(),
                    body: stored(&document),
                    from: COMPRESS_DOCUMENT,
                    framed: false,
                });
            } else {
                acts.push(Act::Delete(DB, stored_at.clone()));
            }
        }
        acts.push(Act::Put(DB, stats, vec![0; 26]));
    }

    /// The trigram index kept for a text that changed (`elmdb-projections/src/trigram.rs`, 268-300).
    ///
    /// It does diff: the entity's list of trigrams is read, and for each trigram the text has gained or lost its
    /// bitmap and its count are got and put; then the entity's whole list is put. A trigram is three bytes of the
    /// text in a row, spaces and punctuation with the rest, as elmdb cuts one.
    fn trigram_index(&mut self, acts: &mut Vec<Act>, entity: u64, old: &[u8], new: &[u8]) {
        const DB: Db = Db::TrigramIndex;
        let block = entity >> 16;
        let list = [&[0x03][..], &be(entity)].concat();
        acts.push(Act::Get(Db::Meta, Self::index_state(2)));
        acts.push(Act::Get(DB, list.clone()));
        acts.push(Act::Get(DB, [&[0x04][..], &be(entity)].concat()));
        let (was, is): (BTreeSet<[u8; 3]>, BTreeSet<[u8; 3]>) = (trigrams_across(old), trigrams_across(new));
        if was == is {
            return;
        }
        let changed = is
            .difference(&was)
            .map(|trigram| (trigram, true))
            .chain(was.difference(&is).map(|trigram| (trigram, false)));
        for (trigram, gained) in changed {
            let holders = self.trigram_holders.entry((*trigram, block)).or_default();
            *holders = if gained { *holders + 1 } else { *holders - 1 };
            let holders = *holders;
            let bitmap = [&[0x01][..], trigram, &[0], &be(block)].concat();
            let count = [&[0x02][..], trigram].concat();
            acts.push(Act::Get(DB, bitmap.clone()));
            acts.push(put_or_delete(DB, bitmap, (holders > 0).then_some(16 + 2 * holders)));
            acts.push(Act::Get(DB, count.clone()));
            acts.push(put_or_delete(DB, count, (holders > 0).then_some(4)));
        }
        acts.push(put_or_delete(DB, list, (!is.is_empty()).then_some(4 + 4 * is.len())));
    }

    /// A link made (commit.rs:2892-2975): each end's id looked up and its row got, the link's key taken from its
    /// sequence, the link put, and three keys of adjacency (`write_adj_entries`, 3252-3263): at the source, at the
    /// target, and by kind. The rows at its ends are not put again.
    fn link(&mut self, acts: &mut Vec<Act>, nested: bool, key: &[u8]) -> io::Result<()> {
        let (from, to) = ends_of(key)?;
        let (source, target) = (self.row(from, key)?.clone(), self.row(to, key)?.clone());
        Self::batch(acts, nested);
        acts.push(Act::Get(Db::ExtId, source.external));
        acts.push(Act::Get(Db::ExtId, target.external));
        acts.push(Act::Get(Db::Entities, source.key.to_ne_bytes().to_vec()));
        acts.push(Act::Get(Db::Entities, target.key.to_ne_bytes().to_vec()));
        acts.push(Act::Get(Db::Sequences, b"\x01rel".to_vec()));
        let link = self.next_link;
        self.next_link += 1;
        acts.push(Act::Put(Db::Sequences, b"\x01rel".to_vec(), be(self.next_link).to_vec()));
        acts.push(Act::Put(Db::Relations, link.to_ne_bytes().to_vec(), vec![0; 35]));
        for (adjacent, value) in Self::adjacent(source.key, target.key, link) {
            acts.push(Act::Put(Db::Adj, adjacent, value));
        }
        self.links.insert((from, to), link);
        self.touched.extend([source.key, target.key]);
        Self::flush(acts, nested);
        Self::done(acts, nested);
        Ok(())
    }

    /// The three keys of adjacency a link has, and what is under each: at its source and at its target the far
    /// end and a weight, 16 bytes under a key of 19; by kind nothing, under a key of 11.
    fn adjacent(source: u64, target: u64, link: u64) -> [(Vec<u8>, Vec<u8>); 3] {
        let far = |end: u64| [&be(end)[..], &[0; 8]].concat();
        [
            ([&Self::links_from(source)[..], &be(link)].concat(), far(target)),
            ([&[0x02][..], &be(target), &LINK_KIND, &be(link)].concat(), far(source)),
            ([&[0x03][..], &LINK_KIND, &be(link)].concat(), Vec::new()),
        ]
    }

    /// A link's own removal (`delete_edge_by_key`, commit.rs:3265-3280): the link is got, its three keys of
    /// adjacency and itself are deleted, and the row at each end is got, for hooks.
    fn remove_link(&mut self, acts: &mut Vec<Act>, from: u64, to: u64) {
        let Some(link) = self.links.remove(&(from, to)) else { return };
        let (source, target) = (self.rows[&from].key, self.rows[&to].key);
        acts.push(Act::Get(Db::Relations, link.to_ne_bytes().to_vec()));
        for (adjacent, _) in Self::adjacent(source, target, link) {
            acts.push(Act::Delete(Db::Adj, adjacent));
        }
        acts.push(Act::Delete(Db::Relations, link.to_ne_bytes().to_vec()));
        acts.push(Act::Get(Db::Entities, source.to_ne_bytes().to_vec()));
        acts.push(Act::Get(Db::Entities, target.to_ne_bytes().to_vec()));
        self.touched.extend([source, target]);
    }

    /// Two rows unlinked (commit.rs:2976-3004): each end's id looked up and its row got, then a cursor over every
    /// link of that kind the source has, keeping those to the target, and each of those removed.
    fn unlink(&mut self, acts: &mut Vec<Act>, nested: bool, key: &[u8]) -> io::Result<()> {
        let (from, to) = ends_of(key)?;
        let (source, target) = (self.row(from, key)?.clone(), self.row(to, key)?.clone());
        Self::batch(acts, nested);
        acts.push(Act::Get(Db::ExtId, source.external));
        acts.push(Act::Get(Db::Entities, source.key.to_ne_bytes().to_vec()));
        acts.push(Act::Get(Db::ExtId, target.external));
        acts.push(Act::Get(Db::Entities, target.key.to_ne_bytes().to_vec()));
        acts.push(Act::Walk(Db::Adj, Self::links_from(source.key)));
        self.remove_link(acts, from, to);
        Self::flush(acts, nested);
        Self::done(acts, nested);
        Ok(())
    }

    /// A row destroyed (commit.rs:2862-2891): its id looked up and its row got; a cursor for fields that refer to
    /// it, one for its links out and one for its links in, each link found removed; the row got again; and its
    /// id, its place in the list of its type and the row deleted.
    fn destroy(&mut self, acts: &mut Vec<Act>, nested: bool, key: &[u8]) -> io::Result<()> {
        let number = number_of(key)?;
        let row = self.row(number, key)?.clone();
        let entity = row.key.to_ne_bytes().to_vec();
        Self::batch(acts, nested);
        acts.push(Act::Get(Db::ExtId, row.external.clone()));
        acts.push(Act::Get(Db::Entities, entity.clone()));
        for tag in [0x04, 0x01, 0x02] {
            acts.push(Act::Walk(Db::Adj, [&[tag][..], &be(row.key)].concat()));
        }
        let left: Vec<(u64, u64)> =
            self.links.keys().copied().filter(|(from, to)| *from == number || *to == number).collect();
        for (from, to) in left {
            self.remove_link(acts, from, to);
        }
        acts.push(Act::Get(Db::Entities, entity.clone()));
        acts.push(Act::Delete(Db::ExtId, row.external));
        acts.push(Act::Delete(Db::Adj, Self::listed(row.key)));
        acts.push(Act::Delete(Db::Entities, entity));
        if row.text.len as usize > SPILL {
            acts.push(Act::Delete(Db::Blobs, Self::field_key(row.key)));
        }
        self.touched.push(row.key);
        self.rows.remove(&number);
        Self::flush(acts, nested);
        Self::done(acts, nested);
        Ok(())
    }
}
