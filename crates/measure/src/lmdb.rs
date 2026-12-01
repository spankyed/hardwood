//! LMDB, opened and written the way elmdb v2 does it, for the baselines.
//!
//! elmdb v2 (`crates/elmdb-lmdb/src/env.rs` there) opens LMDB with `MDB_NOTLS`, `MDB_NOSYNC` and `MDB_NORDAHEAD`,
//! a map of 16 GiB, 512 named databases and 512 readers, and on macOS builds it with POSIX semaphores. With
//! `MDB_NOSYNC` a commit syncs nothing; v2 makes one durable afterwards by calling `mdb_env_sync` with force
//! (`crates/elmdb-storage/src/durability.rs`). This is that, and nothing of elmdb above it.

use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt as _;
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

fn checked(code: libc::c_int) -> io::Result<()> {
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
        let path = CString::new(dir.as_os_str().as_bytes()).map_err(io::Error::other)?;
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
