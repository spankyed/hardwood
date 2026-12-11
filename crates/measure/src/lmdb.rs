//! LMDB, opened and written the way elmdb v2 does it, for the baselines.
//!
//! elmdb v2 (`crates/elmdb-lmdb/src/env.rs` there) opens LMDB with `MDB_NOTLS`, `MDB_NOSYNC` and `MDB_NORDAHEAD`,
//! a map of 16 GiB, 512 named databases and 512 readers, and on macOS builds it with POSIX semaphores. With
//! `MDB_NOSYNC` a commit syncs nothing; v2 makes one durable afterwards by calling `mdb_env_sync` with force
//! (`crates/elmdb-storage/src/durability.rs`). This is that, and nothing of elmdb above it.

use std::ffi::{CStr, CString};
use std::ops::Bound;
use std::path::Path;
use std::{io, ptr};

use lmdb_master_sys as ffi;

/// The map elmdb v2 asks for on a 64-bit system.
pub const MAP_SIZE: usize = 16 << 30;
/// The named databases and the readers elmdb v2 allows.
pub const MAX_DBS: u32 = 512;
/// The readers elmdb v2 allows.
pub const MAX_READERS: u32 = 512;

/// An LMDB environment with one named database open in it.
pub struct Env {
    env: *mut ffi::MDB_env,
    dbi: ffi::MDB_dbi,
    page_size: usize,
}

fn checked(code: core::ffi::c_int) -> io::Result<()> {
    if code == 0 {
        return Ok(());
    }
    // SAFETY: `mdb_strerror` gives a pointer to a string that is never freed, for any code.
    let said = unsafe { CStr::from_ptr(ffi::mdb_strerror(code)) };
    Err(io::Error::other(format!("LMDB: {}", said.to_string_lossy())))
}

impl Env {
    /// Open the environment in the directory `dir`, making it and the database `rows` if they are not there.
    pub fn open(dir: &Path) -> io::Result<Env> {
        // LMDB takes the path as bytes: a Unix path's own, and on Windows UTF-8, which it widens itself.
        #[cfg(unix)]
        let bytes = std::os::unix::ffi::OsStrExt::as_bytes(dir.as_os_str()).to_vec();
        #[cfg(not(unix))]
        let bytes = dir.to_str().ok_or_else(|| io::Error::other("LMDB: a path that is not UTF-8"))?.as_bytes().to_vec();
        let path = CString::new(bytes).map_err(io::Error::other)?;
        let mut env = ptr::null_mut();
        // SAFETY: `env` is somewhere to put the new environment.
        checked(unsafe { ffi::mdb_env_create(&raw mut env) })?;
        // From here the environment is closed if anything fails.
        let mut opened = Env { env, dbi: 0, page_size: 0 };
        // SAFETY: the environment was made above and is not open yet, which is when these three may be set; the
        // path is a terminated string that outlives the call.
        unsafe {
            checked(ffi::mdb_env_set_mapsize(env, MAP_SIZE))?;
            checked(ffi::mdb_env_set_maxdbs(env, MAX_DBS))?;
            checked(ffi::mdb_env_set_maxreaders(env, MAX_READERS))?;
            checked(ffi::mdb_env_open(
                env,
                path.as_ptr(),
                ffi::MDB_NOTLS | ffi::MDB_NOSYNC | ffi::MDB_NORDAHEAD,
                0o600,
            ))?;
        }
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open; a write transaction with no parent is begun, the database opened in
        // it by a terminated name, and the transaction committed, after which the handle stays valid.
        unsafe {
            checked(ffi::mdb_txn_begin(env, ptr::null_mut(), 0, &raw mut txn))?;
            if let Err(error) = checked(ffi::mdb_dbi_open(txn, c"rows".as_ptr(), ffi::MDB_CREATE, &raw mut opened.dbi))
            {
                ffi::mdb_txn_abort(txn);
                return Err(error);
            }
            checked(ffi::mdb_txn_commit(txn))?;
        }
        // SAFETY: `MDB_stat` is integers, for which all zeroes is a value, and the call fills it in.
        let mut stat: ffi::MDB_stat = unsafe { std::mem::zeroed() };
        // SAFETY: the environment is open and `stat` is somewhere to put what it reports.
        checked(unsafe { ffi::mdb_env_stat(env, &raw mut stat) })?;
        opened.page_size = stat.ms_psize as usize;
        Ok(opened)
    }

    /// The size of a page, which LMDB takes from the system: 16 KiB on Apple Silicon, 4 KiB on most others.
    pub fn page_size(&self) -> usize {
        self.page_size
    }

    /// Put every key and value in one transaction and commit it. With `MDB_NOSYNC` nothing is synced.
    pub fn commit(&self, puts: &[(&[u8], &[u8])]) -> io::Result<()> {
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open, and only this thread writes through it.
        checked(unsafe { ffi::mdb_txn_begin(self.env, ptr::null_mut(), 0, &raw mut txn) })?;
        for (key, value) in puts {
            let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
            let mut value = ffi::MDB_val { mv_size: value.len(), mv_data: value.as_ptr().cast_mut().cast() };
            // SAFETY: the transaction is live, the database handle is this environment's, and LMDB copies the
            // key and the value out of the two slices, which it only reads, before the call returns.
            let put = checked(unsafe { ffi::mdb_put(txn, self.dbi, &raw mut key, &raw mut value, 0) });
            if let Err(error) = put {
                // SAFETY: the transaction is live and is not used again.
                unsafe { ffi::mdb_txn_abort(txn) };
                return Err(error);
            }
        }
        // SAFETY: the transaction is live; committing ends it whether it succeeds or fails.
        checked(unsafe { ffi::mdb_txn_commit(txn) })
    }

    /// Another named database of this environment, made if it is not there. elmdb keeps each index in one.
    pub fn database(&self, name: &std::ffi::CStr) -> io::Result<Database> {
        let mut txn = ptr::null_mut();
        let mut dbi = 0;
        // SAFETY: the environment is open; the database is opened by a terminated name in a write transaction
        // that is then committed, after which the handle stays valid for as long as the environment is open.
        unsafe {
            checked(ffi::mdb_txn_begin(self.env, ptr::null_mut(), 0, &raw mut txn))?;
            if let Err(error) = checked(ffi::mdb_dbi_open(txn, name.as_ptr(), ffi::MDB_CREATE, &raw mut dbi)) {
                ffi::mdb_txn_abort(txn);
                return Err(error);
            }
            checked(ffi::mdb_txn_commit(txn))?;
        }
        Ok(Database(dbi))
    }

    /// A named database whose keys are integers of the system's word, compared as numbers: elmdb keeps its rows in
    /// one, under the entity's key.
    pub fn database_of_integers(&self, name: &std::ffi::CStr) -> io::Result<Database> {
        let mut txn = ptr::null_mut();
        let mut dbi = 0;
        // SAFETY: as in `database`, with the flag that says how its keys compare.
        unsafe {
            checked(ffi::mdb_txn_begin(self.env, ptr::null_mut(), 0, &raw mut txn))?;
            let opened = ffi::mdb_dbi_open(txn, name.as_ptr(), ffi::MDB_CREATE | ffi::MDB_INTEGERKEY, &raw mut dbi);
            if let Err(error) = checked(opened) {
                ffi::mdb_txn_abort(txn);
                return Err(error);
            }
            checked(ffi::mdb_txn_commit(txn))?;
        }
        Ok(Database(dbi))
    }

    /// Begin a write transaction, inside which child transactions can be begun as elmdb begins one for each
    /// level of a nested unit.
    pub fn write(&self) -> io::Result<Writing<'_>> {
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open, and only this thread writes through it.
        checked(unsafe { ffi::mdb_txn_begin(self.env, ptr::null_mut(), 0, &raw mut txn) })?;
        Ok(Writing { env: self, open: vec![txn] })
    }

    /// The database `rows`, which [`Env::commit`] writes.
    pub fn rows(&self) -> Database {
        Database(self.dbi)
    }

    /// Put every key and value into `database` in one transaction and commit it.
    pub fn commit_into(&self, database: Database, puts: &[(&[u8], &[u8])]) -> io::Result<()> {
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open, and only this thread writes through it.
        checked(unsafe { ffi::mdb_txn_begin(self.env, ptr::null_mut(), 0, &raw mut txn) })?;
        for (key, value) in puts {
            let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
            let mut value = ffi::MDB_val { mv_size: value.len(), mv_data: value.as_ptr().cast_mut().cast() };
            // SAFETY: as in `commit`: a live transaction, this environment's handle, and two slices LMDB copies
            // out of before the call returns.
            let put = checked(unsafe { ffi::mdb_put(txn, database.0, &raw mut key, &raw mut value, 0) });
            if let Err(error) = put {
                // SAFETY: the transaction is live and is not used again.
                unsafe { ffi::mdb_txn_abort(txn) };
                return Err(error);
            }
        }
        // SAFETY: the transaction is live; committing ends it whether it succeeds or fails.
        checked(unsafe { ffi::mdb_txn_commit(txn) })
    }

    /// Empty `database` in a transaction of its own and commit it: `mdb_drop` with the database kept, which is how
    /// elmdb empties an index.
    pub fn empty(&self, database: Database) -> io::Result<()> {
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open, and only this thread writes through it.
        checked(unsafe { ffi::mdb_txn_begin(self.env, ptr::null_mut(), 0, &raw mut txn) })?;
        // SAFETY: the transaction is live and the handle is this environment's; zero keeps the database open.
        if let Err(error) = checked(unsafe { ffi::mdb_drop(txn, database.0, 0) }) {
            // SAFETY: the transaction is live and is not used again.
            unsafe { ffi::mdb_txn_abort(txn) };
            return Err(error);
        }
        // SAFETY: the transaction is live; committing ends it whether it succeeds or fails.
        checked(unsafe { ffi::mdb_txn_commit(txn) })
    }

    /// Begin a read transaction: a snapshot, as an elmdb query reads under.
    pub fn read(&self) -> io::Result<Reading<'_>> {
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open, and with `MDB_NOTLS` a read transaction belongs to no thread.
        checked(unsafe { ffi::mdb_txn_begin(self.env, ptr::null_mut(), ffi::MDB_RDONLY, &raw mut txn) })?;
        Ok(Reading { txn, env: self })
    }

    /// Flush the environment to disk, as elmdb v2 does to make a commit durable: `mdb_env_sync` with force, which
    /// on macOS is `F_FULLFSYNC` of the data file.
    pub fn sync(&self) -> io::Result<()> {
        // SAFETY: the environment is open.
        checked(unsafe { ffi::mdb_env_sync(self.env, 1) })
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // SAFETY: the environment was made by `mdb_env_create`, no transaction of it is live, and it is not used
        // again.
        unsafe { ffi::mdb_env_close(self.env) };
    }
}

/// A named database of an environment.
#[derive(Clone, Copy, Debug)]
pub struct Database(ffi::MDB_dbi);

/// The shape of a database's tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// Levels from the root to a leaf, both counted.
    pub depth: usize,
    /// Branch pages.
    pub branches: u64,
    /// Leaf pages.
    pub leaves: u64,
    /// Pages of values too large for a leaf.
    pub overflow: u64,
    /// Entries.
    pub entries: u64,
}

impl Shape {
    /// As a record says it.
    pub fn said(&self) -> String {
        format!(
            "{} entries in {} leaf pages under {} branch pages, {} levels deep, and {} pages of values too large for a leaf",
            self.entries, self.leaves, self.branches, self.depth, self.overflow
        )
    }
}

/// The bytes LMDB gave a pointer to and a length of.
///
/// # Safety
///
/// `val` is one LMDB filled in, and what it points to is not written or freed while the slice is used.
unsafe fn bytes<'a>(val: &ffi::MDB_val) -> &'a [u8] {
    if val.mv_size == 0 {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(val.mv_data.cast::<u8>(), val.mv_size) }
}

/// The rows of `database` whose keys are within `range`, as `txn` sees them, by a cursor: in rising order from
/// the range's start or, `backward`, in falling order from its end, and no more than `limit` of them.
fn rows(
    txn: *mut ffi::MDB_txn,
    database: Database,
    range: (Bound<&[u8]>, Bound<&[u8]>),
    backward: bool,
    limit: usize,
) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut rows = Vec::new();
    if limit == 0 {
        return Ok(rows);
    }
    let (from, to) = if backward { (range.1, range.0) } else { range };
    let mut cursor = ptr::null_mut();
    // SAFETY: the caller's transaction is live and the handle is its environment's.
    checked(unsafe { ffi::mdb_cursor_open(txn, database.0, &raw mut cursor) })?;
    let mut key = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
    let mut value = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
    // SAFETY: the cursor is open in a live transaction. LMDB reads the key it is given where the step sets the
    // cursor at one, and writes back a pointer and a length for the key and the value it stops at.
    let step =
        |key: &mut ffi::MDB_val, value: &mut ffi::MDB_val, op| unsafe { ffi::mdb_cursor_get(cursor, key, value, op) };
    let onward = if backward { ffi::MDB_PREV } else { ffi::MDB_NEXT };
    // The first row within the bound it starts from. `MDB_SET_RANGE` stops at the first key at or after the one
    // given: going backward that is one too far unless it is the bound itself and the bound is within the range,
    // and where there is no such key the last of all is the first to read.
    let mut got = match from {
        Bound::Unbounded => step(&mut key, &mut value, if backward { ffi::MDB_LAST } else { ffi::MDB_FIRST }),
        Bound::Included(at) | Bound::Excluded(at) => {
            key = ffi::MDB_val { mv_size: at.len(), mv_data: at.as_ptr().cast_mut().cast() };
            let outside = matches!(from, Bound::Excluded(_));
            match step(&mut key, &mut value, ffi::MDB_SET_RANGE) {
                ffi::MDB_NOTFOUND if backward => step(&mut key, &mut value, ffi::MDB_LAST),
                // SAFETY: LMDB stopped at a key and gave a pointer to it, valid until the cursor moves.
                0 if backward && (outside || unsafe { bytes(&key) } > at) => step(&mut key, &mut value, ffi::MDB_PREV),
                // SAFETY: as above.
                0 if !backward && outside && unsafe { bytes(&key) } == at => step(&mut key, &mut value, ffi::MDB_NEXT),
                other => other,
            }
        }
    };
    while got == 0 {
        // SAFETY: LMDB stopped at a row and gave pointers to its key and its value, valid until the cursor
        // moves, and both are copied out before it does.
        let (at, held) = unsafe { (bytes(&key), bytes(&value)) };
        let past = match (to, backward) {
            (Bound::Unbounded, _) => false,
            (Bound::Included(end), false) => at > end,
            (Bound::Excluded(end), false) => at >= end,
            (Bound::Included(end), true) => at < end,
            (Bound::Excluded(end), true) => at <= end,
        };
        if past {
            got = ffi::MDB_NOTFOUND;
            break;
        }
        rows.push((at.to_vec(), held.to_vec()));
        if rows.len() == limit {
            got = ffi::MDB_NOTFOUND;
            break;
        }
        got = step(&mut key, &mut value, onward);
    }
    // SAFETY: the cursor was opened above and is not used again.
    unsafe { ffi::mdb_cursor_close(cursor) };
    if got != ffi::MDB_NOTFOUND {
        checked(got)?;
    }
    Ok(rows)
}

/// A read transaction, ended when it is dropped.
pub struct Reading<'env> {
    txn: *mut ffi::MDB_txn,
    env: &'env Env,
}

impl Reading<'_> {
    /// The length of the value under `key` and the sum of its bytes, so that every page of it is read; `None` if
    /// there is no such key.
    pub fn get(&self, database: Database, key: &[u8]) -> io::Result<Option<(usize, u64)>> {
        let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
        let mut value = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
        // SAFETY: the transaction is live, the handle is its environment's, and LMDB only reads the key.
        let got = unsafe { ffi::mdb_get(self.txn, database.0, &raw mut key, &raw mut value) };
        if got == ffi::MDB_NOTFOUND {
            return Ok(None);
        }
        checked(got)?;
        // SAFETY: LMDB gave a pointer into its map and a length, valid until the transaction ends, which is
        // after this borrow of it; nothing writes the map through this environment while it is read here.
        let bytes = unsafe { std::slice::from_raw_parts(value.mv_data.cast::<u8>(), value.mv_size) };
        Ok(Some((bytes.len(), bytes.iter().map(|byte| u64::from(*byte)).sum())))
    }

    /// The value under `key`, copied out; `None` if there is no such key.
    pub fn value(&self, database: Database, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
        let mut value = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
        // SAFETY: the transaction is live, the handle is its environment's, and LMDB only reads the key.
        let got = unsafe { ffi::mdb_get(self.txn, database.0, &raw mut key, &raw mut value) };
        if got == ffi::MDB_NOTFOUND {
            return Ok(None);
        }
        checked(got)?;
        // SAFETY: LMDB gave a pointer into its map and a length, valid until the transaction ends, and the
        // bytes are copied out before this returns.
        Ok(Some(unsafe { bytes(&value) }.to_vec()))
    }

    /// The rows of `database` whose keys are within `range`, by a cursor: in rising order from the range's
    /// start or, `backward`, in falling order from its end, and no more than `limit` of them.
    pub fn scan(
        &self,
        database: Database,
        range: (Bound<&[u8]>, Bound<&[u8]>),
        backward: bool,
        limit: usize,
    ) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        rows(self.txn, database, range, backward, limit)
    }

    /// How many keys of `database` are at or after `from` and before `to`: a cursor set at the first and stepped
    /// over each, which is how elmdb counts where it has no shorter way.
    pub fn count(&self, database: Database, from: &[u8], to: &[u8]) -> io::Result<u64> {
        let mut cursor = ptr::null_mut();
        // SAFETY: the transaction is live and the handle is its environment's.
        checked(unsafe { ffi::mdb_cursor_open(self.txn, database.0, &raw mut cursor) })?;
        let mut key = ffi::MDB_val { mv_size: from.len(), mv_data: from.as_ptr().cast_mut().cast() };
        let mut value = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
        let mut count = 0;
        let mut step = ffi::MDB_SET_RANGE;
        let counted = loop {
            // SAFETY: the cursor is open in a live transaction. LMDB reads the key it is given on the first step
            // and writes back a pointer into its map and a length on every step.
            let got = unsafe { ffi::mdb_cursor_get(cursor, &raw mut key, &raw mut value, step) };
            if got == ffi::MDB_NOTFOUND {
                break Ok(count);
            }
            if let Err(error) = checked(got) {
                break Err(error);
            }
            // SAFETY: LMDB gave a pointer into its map and a length, valid until the cursor moves.
            let at = unsafe { std::slice::from_raw_parts(key.mv_data.cast::<u8>(), key.mv_size) };
            if at >= to {
                break Ok(count);
            }
            count += 1;
            step = ffi::MDB_NEXT;
        };
        // SAFETY: the cursor was opened above and is not used again.
        unsafe { ffi::mdb_cursor_close(cursor) };
        counted
    }

    /// The shape of `database`'s tree as LMDB reports it: its depth, its branch pages, its leaf pages, the pages
    /// of values too large for a leaf, and its entries.
    pub fn shape(&self, database: Database) -> io::Result<Shape> {
        // SAFETY: `MDB_stat` is integers, for which all zeroes is a value, and the call fills it in.
        let mut stat: ffi::MDB_stat = unsafe { std::mem::zeroed() };
        // SAFETY: the transaction is live, the handle is its environment's, and `stat` is somewhere to write.
        checked(unsafe { ffi::mdb_stat(self.txn, database.0, &raw mut stat) })?;
        Ok(Shape {
            depth: stat.ms_depth as usize,
            branches: stat.ms_branch_pages as u64,
            leaves: stat.ms_leaf_pages as u64,
            overflow: stat.ms_overflow_pages as u64,
            entries: stat.ms_entries as u64,
        })
    }

    /// The environment this reads.
    pub fn env(&self) -> &Env {
        self.env
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        // SAFETY: the transaction was begun by `Env::read`, is live, and is not used again.
        unsafe { ffi::mdb_txn_abort(self.txn) };
    }
}

/// A write transaction and the child transactions open inside it, innermost last. Whatever of it is not committed
/// when it is dropped is undone.
pub struct Writing<'env> {
    env: &'env Env,
    open: Vec<*mut ffi::MDB_txn>,
}

impl Writing<'_> {
    /// The innermost transaction, which is the one every read and write goes through.
    fn innermost(&self) -> *mut ffi::MDB_txn {
        *self.open.last().expect("a write transaction is open until it is committed")
    }

    /// How many child transactions are open inside the outermost.
    pub fn depth(&self) -> usize {
        self.open.len() - 1
    }

    /// Begin a child of the innermost transaction: what elmdb v2 does for a savepoint.
    pub fn child(&mut self) -> io::Result<()> {
        let mut txn = ptr::null_mut();
        // SAFETY: the environment is open and the parent is this transaction's live innermost one.
        checked(unsafe { ffi::mdb_txn_begin(self.env.env, self.innermost(), 0, &raw mut txn) })?;
        self.open.push(txn);
        Ok(())
    }

    /// Commit the innermost child into its parent.
    ///
    /// # Panics
    ///
    /// If no child is open: the outermost is committed by [`Writing::commit`].
    pub fn commit_child(&mut self) -> io::Result<()> {
        assert!(self.depth() > 0, "there is no child transaction to commit");
        let child = self.open.pop().expect("a child is open");
        // SAFETY: the child is live and innermost; committing ends it whether it succeeds or fails.
        checked(unsafe { ffi::mdb_txn_commit(child) })
    }

    /// Undo the innermost child and everything done in it.
    ///
    /// # Panics
    ///
    /// If no child is open.
    pub fn abort_child(&mut self) {
        assert!(self.depth() > 0, "there is no child transaction to undo");
        let child = self.open.pop().expect("a child is open");
        // SAFETY: the child is live and innermost, and is not used again.
        unsafe { ffi::mdb_txn_abort(child) };
    }

    /// The length of the value under `key`, as this transaction sees it; `None` if there is no such key.
    pub fn get(&self, database: Database, key: &[u8]) -> io::Result<Option<usize>> {
        self.read(database, key, <[u8]>::len)
    }

    /// What `with` makes of the value under `key`, read where LMDB holds it; `None` if there is no such key.
    pub fn read<T>(&self, database: Database, key: &[u8], with: impl FnOnce(&[u8]) -> T) -> io::Result<Option<T>> {
        let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
        let mut value = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
        // SAFETY: the transaction is live, the handle is its environment's, and LMDB only reads the key.
        let got = unsafe { ffi::mdb_get(self.innermost(), database.0, &raw mut key, &raw mut value) };
        if got == ffi::MDB_NOTFOUND {
            return Ok(None);
        }
        checked(got)?;
        if value.mv_size == 0 {
            return Ok(Some(with(&[])));
        }
        // SAFETY: LMDB gave a pointer to the value and its length, valid until this transaction next writes, and
        // `with` returns before anything else is asked of it.
        Ok(Some(with(unsafe { std::slice::from_raw_parts(value.mv_data.cast::<u8>(), value.mv_size) })))
    }

    /// The rows of `database` whose keys are within `range`, as this transaction sees them: as
    /// [`Reading::scan`].
    pub fn scan(
        &self,
        database: Database,
        range: (Bound<&[u8]>, Bound<&[u8]>),
        backward: bool,
        limit: usize,
    ) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        rows(self.innermost(), database, range, backward, limit)
    }

    /// Walk every key that begins with `prefix`, by a cursor, reading each. How many there were.
    pub fn walk(&self, database: Database, prefix: &[u8]) -> io::Result<u64> {
        let mut cursor = ptr::null_mut();
        // SAFETY: the transaction is live and the handle is its environment's.
        checked(unsafe { ffi::mdb_cursor_open(self.innermost(), database.0, &raw mut cursor) })?;
        let mut key = ffi::MDB_val { mv_size: prefix.len(), mv_data: prefix.as_ptr().cast_mut().cast() };
        let mut value = ffi::MDB_val { mv_size: 0, mv_data: ptr::null_mut() };
        let mut count = 0;
        let mut step = ffi::MDB_SET_RANGE;
        let walked = loop {
            // SAFETY: the cursor is open in a live transaction. LMDB reads the key it is given on the first step
            // and writes back a pointer and a length on every step.
            let got = unsafe { ffi::mdb_cursor_get(cursor, &raw mut key, &raw mut value, step) };
            if got == ffi::MDB_NOTFOUND {
                break Ok(count);
            }
            if let Err(error) = checked(got) {
                break Err(error);
            }
            // SAFETY: LMDB gave a pointer to the key and its length, valid until the cursor moves.
            let at = unsafe { std::slice::from_raw_parts(key.mv_data.cast::<u8>(), key.mv_size) };
            if !at.starts_with(prefix) {
                break Ok(count);
            }
            count += 1;
            step = ffi::MDB_NEXT;
        };
        // SAFETY: the cursor was opened above and is not used again.
        unsafe { ffi::mdb_cursor_close(cursor) };
        walked
    }

    fn put_with(&mut self, database: Database, key: &[u8], value: &[u8], flags: core::ffi::c_uint) -> core::ffi::c_int {
        let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
        let mut value = ffi::MDB_val { mv_size: value.len(), mv_data: value.as_ptr().cast_mut().cast() };
        // SAFETY: the transaction is live, the handle is its environment's, and LMDB copies the key and the value
        // out of the two slices, which it only reads, before the call returns.
        unsafe { ffi::mdb_put(self.innermost(), database.0, &raw mut key, &raw mut value, flags) }
    }

    /// Put `value` under `key`, over whatever was there.
    pub fn put(&mut self, database: Database, key: &[u8], value: &[u8]) -> io::Result<()> {
        checked(self.put_with(database, key, value, 0))
    }

    /// Put `value` under `key` unless the key is there already. Whether it was put.
    pub fn put_if_absent(&mut self, database: Database, key: &[u8], value: &[u8]) -> io::Result<bool> {
        match self.put_with(database, key, value, ffi::MDB_NOOVERWRITE) {
            ffi::MDB_KEYEXIST => Ok(false),
            other => checked(other).map(|()| true),
        }
    }

    /// Delete `key`. Whether it was there.
    pub fn delete(&mut self, database: Database, key: &[u8]) -> io::Result<bool> {
        let mut key = ffi::MDB_val { mv_size: key.len(), mv_data: key.as_ptr().cast_mut().cast() };
        // SAFETY: the transaction is live, the handle is its environment's, and LMDB only reads the key; a null
        // value deletes whatever is under it.
        match unsafe { ffi::mdb_del(self.innermost(), database.0, &raw mut key, ptr::null_mut()) } {
            ffi::MDB_NOTFOUND => Ok(false),
            other => checked(other).map(|()| true),
        }
    }

    /// Commit the outermost transaction. With `MDB_NOSYNC` nothing is synced.
    ///
    /// # Panics
    ///
    /// If a child is still open: elmdb commits or undoes every level before the outermost.
    pub fn commit(mut self) -> io::Result<()> {
        assert_eq!(self.depth(), 0, "a child transaction is still open");
        let outermost = self.open.pop().expect("the outermost transaction is open");
        // SAFETY: the transaction is live and has no child; committing ends it whether it succeeds or fails.
        checked(unsafe { ffi::mdb_txn_commit(outermost) })
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        // Innermost first: LMDB requires a child to be ended before its parent.
        while let Some(txn) = self.open.pop() {
            // SAFETY: each is a live transaction of this struct's own that nothing else ends.
            unsafe { ffi::mdb_txn_abort(txn) };
        }
    }
}
