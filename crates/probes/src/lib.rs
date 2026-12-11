//! What the design assumes of each system, as programs that run on it.
//!
//! `docs/design.md` leans on things an operating system does: that a file lock belongs to the open that took it and
//! is released when its process dies, that bytes written through a mapped view are what another process's view
//! holds.
//! Each of those is a probe here, a test that does the thing on the system it is about and fails if the system does
//! not behave as assumed. CI runs them on Linux, macOS and Windows.
//!
//! This crate holds the little `unsafe` each probe needs to call its system. The kernel's own calls will live in
//! their own crate when it exists; nothing here is shipped.
//!
//! A test that holds a claim of `xtask/src/claims.rs` says so with a `// holds: <claim>` line above it.

use std::fs::File;
use std::io;

pub mod dying;
pub mod ordered;

/// Take the lock the design uses on this system on `file`, exclusively and without waiting: an
/// open-file-description lock on Linux and `flock` on other Unix systems, over the whole file, and `LockFileEx` on
/// Windows, over one byte past the data (`PAST_THE_DATA`).
///
/// `Ok(false)` if another open of the file holds it, exclusively or shared.
pub fn try_lock(file: &File) -> io::Result<bool> {
    lock::try_lock(file, false)
}

/// Take the same lock shared, without waiting: any number of opens may hold it so, and none exclusively meanwhile.
///
/// `Ok(false)` if another open of the file holds it exclusively.
pub fn try_lock_shared(file: &File) -> io::Result<bool> {
    lock::try_lock(file, true)
}

/// Let go of whichever of those locks this open of `file` holds.
///
/// Closing the file is not the same thing. These locks belong to the open, and on Unix a child the process is
/// starting holds a copy of the open from its start until it replaces itself, so the lock of a file that is closed
/// and not unlocked can stay held for that long.
pub fn unlock(file: &File) -> io::Result<()> {
    lock::unlock(file)
}

/// Where the design's locks are taken on Windows: one byte, far past anything a file holds.
///
/// A `LockFileEx` lock is not only a lock. It refuses `ReadFile` and `WriteFile` of the range it covers to every
/// other handle, and a process's own lock file is also where its reader slots are. A lock may cover bytes a file
/// does not have, so it is taken where there is nothing to read.
#[cfg(windows)]
pub const PAST_THE_DATA: u64 = 1 << 62;

/// Take a `LockFileEx` lock over `len` bytes of `file` from `from`, without waiting. `Ok(false)` if another open
/// holds a lock there that this one cannot be held beside.
#[cfg(windows)]
pub fn try_lock_range(file: &File, from: u64, len: u64, shared: bool) -> io::Result<bool> {
    lock::try_lock_range(file, from, len, shared)
}

/// Let go of the lock this open of `file` holds over exactly that range.
#[cfg(windows)]
pub fn unlock_range(file: &File, from: u64, len: u64) -> io::Result<()> {
    lock::unlock_range(file, from, len)
}

/// Let a process this one starts inherit the file's descriptor, which the design never does: a file is opened
/// close-on-exec, and this takes that away so a probe can show what it is for.
#[cfg(unix)]
pub fn let_children_inherit(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for as long as `file` is borrowed, and setting its flags to none, which
    // clears close-on-exec, touches nothing else.
    let set = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) };
    if set == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(target_os = "linux")]
mod lock {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    pub(crate) fn try_lock(file: &File, shared: bool) -> io::Result<bool> {
        // SAFETY: `flock` is a struct of integers, for which all zeroes is a value. Zero is also what an
        // open-file-description lock requires of `l_pid`, and with `l_start` and `l_len` zero the lock covers the file.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = if shared { libc::F_RDLCK } else { libc::F_WRLCK } as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        // SAFETY: the descriptor is open for as long as `file` is borrowed, and `lock` is a valid `flock` that the
        // call only reads.
        let taken = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &raw const lock) };
        if taken == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EAGAIN | libc::EACCES) => Ok(false),
            _ => Err(error),
        }
    }

    pub(crate) fn unlock(file: &File) -> io::Result<()> {
        // SAFETY: as in `try_lock`: all zeroes is a `flock`, and one that covers the file.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_UNLCK as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        // SAFETY: the descriptor is open for as long as `file` is borrowed, and `lock` is a valid `flock` that the
        // call only reads.
        let done = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &raw const lock) };
        if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod lock {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    pub(crate) fn try_lock(file: &File, shared: bool) -> io::Result<bool> {
        let kind = if shared { libc::LOCK_SH } else { libc::LOCK_EX };
        // SAFETY: the descriptor is open for as long as `file` is borrowed, and `flock` takes nothing else.
        let taken = unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) };
        if taken == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EWOULDBLOCK) => Ok(false),
            _ => Err(error),
        }
    }

    pub(crate) fn unlock(file: &File) -> io::Result<()> {
        // SAFETY: the descriptor is open for as long as `file` is borrowed, and `flock` takes nothing else.
        let done = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

#[cfg(windows)]
mod lock {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, ERROR_LOCK_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    use super::PAST_THE_DATA;

    /// Where a range starts, as the two calls are told it.
    fn starting(from: u64) -> OVERLAPPED {
        // SAFETY: `OVERLAPPED` is integers and a null handle, for which all zeroes is a value.
        let mut at: OVERLAPPED = unsafe { std::mem::zeroed() };
        at.Anonymous.Anonymous.Offset = from as u32;
        at.Anonymous.Anonymous.OffsetHigh = (from >> 32) as u32;
        at
    }

    pub(crate) fn try_lock(file: &File, shared: bool) -> io::Result<bool> {
        try_lock_range(file, PAST_THE_DATA, 1, shared)
    }

    pub(crate) fn unlock(file: &File) -> io::Result<()> {
        unlock_range(file, PAST_THE_DATA, 1)
    }

    pub(crate) fn try_lock_range(file: &File, from: u64, len: u64, shared: bool) -> io::Result<bool> {
        // A lock that is not asked for as exclusive is shared.
        let kind = if shared { 0 } else { LOCKFILE_EXCLUSIVE_LOCK };
        let mut at = starting(from);
        // SAFETY: the handle is open for as long as `file` is borrowed, and `at` outlives the call, which
        // completes before it returns because the handle was not opened for overlapped use.
        let taken = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                kind | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                len as u32,
                (len >> 32) as u32,
                &raw mut at,
            )
        };
        if taken != 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_LOCK_VIOLATION | ERROR_IO_PENDING) => Ok(false),
            _ => Err(error),
        }
    }

    pub(crate) fn unlock_range(file: &File, from: u64, len: u64) -> io::Result<()> {
        let mut at = starting(from);
        // SAFETY: the handle is open for as long as `file` is borrowed, and `at` outlives the call.
        let done = unsafe { UnlockFileEx(file.as_raw_handle(), 0, len as u32, (len >> 32) as u32, &raw mut at) };
        if done != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

/// A file mapped into this process on a Unix system, for the probes that need one to be.
#[cfg(unix)]
pub mod maps {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    /// The first `len` bytes of a file, mapped shared and for reading.
    pub struct Map {
        at: *mut libc::c_void,
        len: usize,
    }

    impl Map {
        /// Map the first `len` bytes of `file`, which it has.
        pub fn of(file: &File, len: usize) -> io::Result<Map> {
            // SAFETY: the system chooses the address, the descriptor is open for as long as `file` is borrowed,
            // and a mapping that fails is reported and not used.
            let at = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0)
            };
            if at == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Map { at, len }) }
        }

        /// The byte at `offset`.
        ///
        /// # Panics
        ///
        /// If it is not in the map.
        pub fn byte(&self, offset: usize) -> u8 {
            assert!(offset < self.len);
            // SAFETY: the offset was checked to lie inside the mapping, which is readable until `self` drops.
            unsafe { self.at.cast::<u8>().add(offset).read_volatile() }
        }
    }

    impl Drop for Map {
        fn drop(&mut self) {
            // SAFETY: the range is the one `mmap` gave, and nothing reads it after this.
            unsafe { libc::munmap(self.at, self.len) };
        }
    }
}

/// A file mapped into this process on Windows, the two ways the design maps one.
#[cfg(windows)]
pub mod views {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER,
        MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS,
        PAGE_READWRITE, UnmapViewOfFile, VirtualAlloc2, VirtualFree,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// A section over the first `len` bytes of `file`, for reading and writing. The caller closes it.
    fn section(file: &File, len: u64) -> io::Result<HANDLE> {
        // SAFETY: the file handle is open for as long as `file` is borrowed; the security attributes and the name
        // may be null; the size is passed as its high and low halves.
        let section = unsafe {
            CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READWRITE,
                (len >> 32) as u32,
                len as u32,
                std::ptr::null(),
            )
        };
        if section.is_null() { Err(io::Error::last_os_error()) } else { Ok(section) }
    }

    /// The first `len` bytes of a file, mapped where the system chose.
    pub struct View {
        section: HANDLE,
        at: MEMORY_MAPPED_VIEW_ADDRESS,
        len: usize,
    }

    impl View {
        /// Map the first `len` bytes of `file`.
        pub fn of(file: &File, len: usize) -> io::Result<View> {
            let section = section(file, len as u64)?;
            // SAFETY: `section` is a section just made, of at least `len` bytes from offset zero.
            let at = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, len) };
            if at.Value.is_null() {
                let error = io::Error::last_os_error();
                // SAFETY: `section` is a handle this function made and has given to no one.
                unsafe { CloseHandle(section) };
                return Err(error);
            }
            Ok(View { section, at, len })
        }

        /// Write `bytes` through the view at `offset`.
        ///
        /// # Panics
        ///
        /// If they do not fit in the view.
        pub fn write(&mut self, offset: usize, bytes: &[u8]) {
            assert!(offset.checked_add(bytes.len()).is_some_and(|end| end <= self.len));
            // SAFETY: the range was checked to lie inside the view, which is mapped read-write until `self` drops,
            // and `bytes` cannot overlap a mapping this struct alone holds the address of.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.at.Value.cast::<u8>().add(offset), bytes.len())
            };
        }

        /// Copy `len` bytes out of the view at `offset`.
        ///
        /// # Panics
        ///
        /// If the range does not lie in the view.
        pub fn read(&self, offset: usize, len: usize) -> Vec<u8> {
            assert!(offset.checked_add(len).is_some_and(|end| end <= self.len));
            let mut bytes = vec![0; len];
            // SAFETY: the range was checked to lie inside the view, which stays mapped until `self` drops, and
            // `bytes` is a fresh allocation of `len` bytes.
            unsafe { std::ptr::copy_nonoverlapping(self.at.Value.cast::<u8>().add(offset), bytes.as_mut_ptr(), len) };
            bytes
        }
    }

    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: the view and the section are this struct's own, and nothing refers to them after it is gone.
            unsafe {
                UnmapViewOfFile(self.at);
                CloseHandle(self.section);
            }
        }
    }

    /// A range of address space reserved ahead of a file, which the file is mapped into a chunk at a time as it
    /// grows: what "one reservation, never remapped" needs of Windows.
    pub struct Reserved {
        base: *mut c_void,
        chunk: usize,
        chunks: usize,
        sections: Vec<HANDLE>,
    }

    impl Reserved {
        /// Reserve room for `chunks` chunks of `chunk` bytes, which must be a multiple of the system's allocation
        /// granularity (64 KiB).
        pub fn new(chunk: usize, chunks: usize) -> io::Result<Reserved> {
            // SAFETY: a null process is this one and a null address lets the system choose; a placeholder reserves
            // address space and commits nothing, so nothing is readable or writable through it yet.
            let base = unsafe {
                VirtualAlloc2(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    chunk * chunks,
                    MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                    PAGE_NOACCESS,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if base.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Reserved { base, chunk, chunks, sections: Vec::new() })
        }

        /// Where the reservation starts. It does not move.
        pub fn base(&self) -> usize {
            self.base as usize
        }

        /// How many bytes of the file are mapped so far.
        pub fn mapped(&self) -> usize {
            self.sections.len() * self.chunk
        }

        /// Map the file's next chunk straight after the ones already mapped, leaving those as they are. The file
        /// must already be long enough.
        ///
        /// # Panics
        ///
        /// If the reservation is full.
        pub fn map_next(&mut self, file: &File) -> io::Result<()> {
            let index = self.sections.len();
            assert!(index < self.chunks, "the reservation is full");
            // SAFETY: `index * chunk` is inside the reservation, by the check above.
            let at = unsafe { self.base.byte_add(index * self.chunk) };
            if index + 1 < self.chunks {
                // Split this chunk off the placeholder that covers the rest of the reservation.
                // SAFETY: `at` starts a placeholder this struct reserved and has mapped nothing into, and it is
                // longer than `chunk`.
                let split = unsafe { VirtualFree(at, self.chunk, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) };
                if split == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let section = section(file, ((index + 1) * self.chunk) as u64)?;
            // SAFETY: `at` is a placeholder of exactly `chunk` bytes, which the view replaces; the section covers
            // the file through the end of this chunk.
            let view = unsafe {
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    at,
                    (index * self.chunk) as u64,
                    self.chunk,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if view.Value.is_null() {
                let error = io::Error::last_os_error();
                // SAFETY: `section` is a handle this function made and has given to no one.
                unsafe { CloseHandle(section) };
                return Err(error);
            }
            assert_eq!(view.Value, at, "a view that replaces a placeholder is mapped at the placeholder");
            self.sections.push(section);
            Ok(())
        }

        /// Write `bytes` at `offset` from the start of the reservation.
        ///
        /// # Panics
        ///
        /// If they do not lie in what is mapped.
        pub fn write(&mut self, offset: usize, bytes: &[u8]) {
            assert!(offset.checked_add(bytes.len()).is_some_and(|end| end <= self.mapped()));
            // SAFETY: the range was checked to lie in chunks that are mapped read-write until `self` drops.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.cast::<u8>().add(offset), bytes.len()) };
        }

        /// Copy `len` bytes out at `offset` from the start of the reservation.
        ///
        /// # Panics
        ///
        /// If the range does not lie in what is mapped.
        pub fn read(&self, offset: usize, len: usize) -> Vec<u8> {
            assert!(offset.checked_add(len).is_some_and(|end| end <= self.mapped()));
            let mut bytes = vec![0; len];
            // SAFETY: the range was checked to lie in chunks that stay mapped until `self` drops, and `bytes` is a
            // fresh allocation of `len` bytes.
            unsafe { std::ptr::copy_nonoverlapping(self.base.cast::<u8>().add(offset), bytes.as_mut_ptr(), len) };
            bytes
        }
    }

    impl Drop for Reserved {
        fn drop(&mut self) {
            for (index, section) in self.sections.iter().enumerate() {
                // SAFETY: each chunk mapped is a view of this struct's own, at the address it was mapped at, and
                // its section is this struct's own handle.
                unsafe {
                    let at = MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base.byte_add(index * self.chunk) };
                    UnmapViewOfFile(at);
                    CloseHandle(*section);
                }
            }
            if self.sections.len() < self.chunks {
                // SAFETY: what is left of the reservation is one placeholder that starts here, and nothing was
                // ever mapped into it.
                unsafe { VirtualFree(self.base.byte_add(self.mapped()), 0, MEM_RELEASE) };
            }
        }
    }
}
