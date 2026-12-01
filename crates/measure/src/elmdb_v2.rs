//! What elmdb v2 puts into LMDB for what a consumer asks of it, operation by operation.
//!
//! A baseline replays a trace on "LMDB as elmdb v2 uses it", and elmdb is not built here. So this lowers each
//! thing a consumer does (make a row, change one, move an index entry, write a large field) to the gets, puts and
//! deletes elmdb's engine makes for it, with keys and values of elmdb's sizes, in elmdb's order, and nests child
//! transactions as elmdb does for each level of a unit. It was read from elmdb at `3d2793da`
//! (`crates/elmdb-engine/src/commit.rs` and `row.rs`), and each method says what it follows.
//!
//! What it is not: elmdb. Values have elmdb's sizes and compression and not its encodings, nothing is decoded, no
//! hook runs, and the processor time of the engine above these calls is left out. A baseline taken through it is
//! a floor for what elmdb pays.

use std::collections::HashMap;
use std::io;

use crate::lmdb::{Database, Env, Writing};
use crate::trace::{Commit, Op, Part, Tree};

/// The commit of elmdb this follows.
pub const ELMDB: &str = "3d2793da";
/// A field is kept in a database of its own once its encoding is over this (`INLINE_BLOB_THRESHOLD`).
const SPILL: usize = 4096;
/// A row's payload is compressed from this size up, if that shrinks it.
const COMPRESS_ROW: usize = 256;
/// What a row carries before its payload.
const ROW_HEADER: usize = 40;
/// The commit log keeps this many commits (`COMMIT_LOG_WINDOW`).
const LOG_WINDOW: u64 = 4096;

/// elmdb v2's databases in one environment, and what it remembers between commits.
pub struct ElmdbV2<'env> {
    env: &'env Env,
    entities: Database,
    ext_id: Database,
    sequences: Database,
    adj: Database,
    meta: Database,
    commit_log: Database,
    blobs: Database,
    index: Database,
    /// The entity key of each external id: what `ext_id` holds, kept here since a get gives only a length.
    keys: HashMap<Vec<u8>, u64>,
    next_key: u64,
    seq: u64,
    touched: Vec<u64>,
}

fn zstd(bytes: &[u8]) -> io::Result<Vec<u8>> {
    zstd::bulk::compress(bytes, 1)
}

impl<'env> ElmdbV2<'env> {
    /// Open elmdb's databases in `env`, making them if they are not there. The index is one of elmdb's pooled
    /// slots, which it names `p_000` and up.
    pub fn open(env: &'env Env) -> io::Result<ElmdbV2<'env>> {
        Ok(ElmdbV2 {
            env,
            entities: env.database_of_integers(c"entities")?,
            ext_id: env.database(c"ext_id")?,
            sequences: env.database(c"sequences")?,
            adj: env.database(c"adj")?,
            meta: env.database(c"meta")?,
            commit_log: env.database(c"commit_log")?,
            blobs: env.database(c"blobs")?,
            index: env.database(c"p_000")?,
            keys: HashMap::new(),
            next_key: 1,
            seq: 0,
            touched: Vec::new(),
        })
    }

    /// How many commits have been made through this.
    pub fn commits(&self) -> u64 {
        self.seq
    }

    /// One commit of the trace, as elmdb makes it: a write transaction for the outermost unit, a child
    /// transaction for each unit inside it, and the engine's own two for each command. Not synced.
    pub fn commit(&mut self, commit: &Commit) -> io::Result<()> {
        let mut writing = self.env.write()?;
        self.begin(&writing)?;
        self.parts(&mut writing, &commit.parts)?;
        self.end(&mut writing)?;
        writing.commit()
    }

    fn parts(&mut self, writing: &mut Writing<'_>, parts: &[Part]) -> io::Result<()> {
        for part in parts {
            match part {
                Part::Op(op) => self.op(writing, op)?,
                Part::Unit(inside) => {
                    // A unit is a savepoint, which in elmdb v2 is a child transaction.
                    writing.child()?;
                    if inside.iter().all(|part| matches!(part, Part::Op(_))) {
                        // A unit of operations alone is a repository command. The engine wraps its batch in a
                        // savepoint of its own (`exec_batch_and_flush`), and opens one more to flush what the
                        // batch left for its indexes (`flush_projections`). Whether that last one opens when
                        // no index has anything pending was not confirmed; it is included.
                        writing.child()?;
                        self.parts(writing, inside)?;
                        writing.child()?;
                        writing.commit_child()?;
                        writing.commit_child()?;
                    } else {
                        self.parts(writing, inside)?;
                    }
                    writing.commit_child()?;
                }
            }
        }
        Ok(())
    }

    /// What begins every commit: the schema's epoch and the commit sequence are read.
    fn begin(&mut self, writing: &Writing<'_>) -> io::Result<()> {
        self.touched.clear();
        writing.get(self.meta, b"schema_epoch")?;
        writing.get(self.meta, b"commit_seq")?;
        Ok(())
    }

    /// What ends every commit: the sequence is put, the commit log gets its entry (a little JSON naming up to 64
    /// of the entities touched, and no row data), the maintenance sequence is read, and the log entry a window
    /// back is deleted.
    fn end(&mut self, writing: &mut Writing<'_>) -> io::Result<()> {
        self.seq += 1;
        writing.put(self.meta, b"commit_seq", &self.seq.to_be_bytes())?;
        let named: Vec<String> = self.touched.iter().take(64).map(u64::to_string).collect();
        let entry = format!(
            "{{\"seq\":{},\"schema_epoch\":1,\"types\":[1],\"rels\":[],\"keys\":[{}]}}",
            self.seq,
            named.join(",")
        );
        writing.put(self.commit_log, &Self::log_key(self.seq), entry.as_bytes())?;
        writing.get(self.meta, b"maint_seq")?;
        if self.seq > LOG_WINDOW {
            writing.delete(self.commit_log, &Self::log_key(self.seq - LOG_WINDOW))?;
        }
        Ok(())
    }

    fn log_key(seq: u64) -> [u8; 9] {
        let mut key = [0x01; 9];
        key[1..].copy_from_slice(&seq.to_be_bytes());
        key
    }

    /// One operation of the trace.
    fn op(&mut self, writing: &mut Writing<'_>, op: &Op) -> io::Result<()> {
        match op {
            Op::Put { tree: Tree::Rows, key, value } => self.row(writing, key, &value.fill()),
            Op::Put { tree: Tree::Large, key, value } | Op::Append { tree: Tree::Large, key, then: value, .. } => {
                self.large(writing, key, &value.fill())
            }
            Op::Put { tree: Tree::Index, key, .. } => {
                // A value index reads the entry for the field's value and puts it with this entity added.
                writing.get(self.index, key)?;
                writing.put(self.index, key, &[0; 8])
            }
            Op::Delete { tree: Tree::Index, key } => {
                writing.get(self.index, key)?;
                writing.delete(self.index, key).map(|_| ())
            }
            other => Err(io::Error::other(format!("elmdb's lowering has no {other:?}"))),
        }
    }

    /// A row put: made if its external id is new (`Create`, commit.rs:2601-2702), changed if it is there (`Patch`,
    /// commit.rs:3030-3067).
    fn row(&mut self, writing: &mut Writing<'_>, external: &[u8], value: &[u8]) -> io::Result<()> {
        writing.get(self.ext_id, external)?;
        let key = match self.keys.get(external) {
            Some(key) => {
                // A patch reads the whole row before it writes it again.
                writing.get(self.entities, &key.to_ne_bytes())?;
                *key
            }
            None => {
                writing.get(self.sequences, b"\x01entity")?;
                let key = self.next_key;
                self.next_key += 1;
                writing.put(self.sequences, b"\x01entity", &self.next_key.to_be_bytes())?;
                writing.put_if_absent(self.ext_id, external, &key.to_be_bytes())?;
                // The entity's place in the list of its type: an 11-byte key and nothing under it.
                let mut listed = [0x05; 11];
                listed[3..].copy_from_slice(&key.to_be_bytes());
                writing.put(self.adj, &listed, &[])?;
                self.keys.insert(external.to_vec(), key);
                key
            }
        };
        self.touched.push(key);
        writing.put(self.entities, &key.to_ne_bytes(), &Self::encoded_row(external, value)?)
    }

    /// A row as elmdb stores it, for size: a 40-byte header, then the external id, 8 bytes for its one declared
    /// field and the field, that payload compressed at zstd level 1 if it is 256 bytes or more and shrinks
    /// (row.rs:225-240).
    fn encoded_row(external: &[u8], value: &[u8]) -> io::Result<Vec<u8>> {
        let mut payload = Vec::with_capacity(external.len() + 8 + value.len());
        payload.extend_from_slice(external);
        payload.extend_from_slice(&[0; 8]);
        payload.extend_from_slice(value);
        if payload.len() >= COMPRESS_ROW {
            let compressed = zstd(&payload)?;
            if compressed.len() < payload.len() {
                payload = compressed;
            }
        }
        let mut row = vec![0; ROW_HEADER];
        row.extend_from_slice(&payload);
        Ok(row)
    }

    /// A large field written whole, which is the only way elmdb v2 writes one (row.rs:617-639): over 4,096 bytes
    /// it goes to `blobs` under a 10-byte key as one byte, its length, and all of it at zstd level 1, after the
    /// blob that was there is read and decompressed. Under that it is inside the row, which the row's own put
    /// carries.
    fn large(&mut self, writing: &mut Writing<'_>, field: &[u8], value: &[u8]) -> io::Result<()> {
        let key = self.field_key(field);
        if value.len() <= SPILL {
            return Ok(());
        }
        if writing.get(self.blobs, &key)?.is_some() {
            // The old value is read and decompressed before the new one replaces it. What is decompressed here is
            // the new value's own compressed form, which is the same work to within the bytes added.
            let was = zstd(value)?;
            zstd::bulk::decompress(&was, value.len())?;
        }
        let mut blob = vec![0x01];
        blob.extend_from_slice(&(value.len() as u32).to_be_bytes());
        blob.extend_from_slice(&zstd(value)?);
        writing.put(self.blobs, &key, &blob)
    }

    /// The 10-byte key of a field in `blobs`: the entity's key and the field's number.
    fn field_key(&mut self, field: &[u8]) -> [u8; 10] {
        let next = self.keys.len() as u64 + 1_000_000_000;
        let entity = *self.keys.entry(field.to_vec()).or_insert(next);
        let mut key = [0; 10];
        key[..8].copy_from_slice(&entity.to_be_bytes());
        key[9] = 1;
        key
    }

    /// How many rows `entities` holds, by a cursor over it.
    pub fn entities(&self) -> io::Result<u64> {
        self.env.read()?.count(self.entities, &0_u64.to_ne_bytes(), &u64::MAX.to_ne_bytes())
    }
}
