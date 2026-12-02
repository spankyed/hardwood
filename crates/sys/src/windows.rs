//! The calls of the real system on Windows.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL, ERROR_INVALID_FUNCTION,
    ERROR_IO_PENDING, ERROR_LOCK_VIOLATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FlushFileBuffers, GetFileInformationByHandle, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    UnlockFileEx,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

/// Where every lock is taken: one byte, far past anything a file holds. A `LockFileEx` lock refuses reads and writes
/// of the range it covers to every other handle, and a process's own file is also where its reader slots are.
const PAST_THE_DATA: u64 = 1 << 62;

/// Whether an error code is the system having no room.
pub(crate) fn is_full(code: i32) -> bool {
    matches!(code as u32, ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL)
}

/// How a file of the database is opened: sharing reading, writing and deletion with every other open, so that a
/// gone process's own file can be removed while another has it open to ask.
pub(crate) fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    options
}

pub(crate) fn read_at(file: &File, mut into: &mut [u8], mut at: u64) -> io::Result<()> {
    while !into.is_empty() {
        match file.seek_read(into, at)? {
            0 => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            read => {
                into = &mut into[read..];
                at += read as u64;
            }
        }
    }
    Ok(())
}

pub(crate) fn write_at(file: &File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(io::Error::from(io::ErrorKind::WriteZero)),
            written => {
                bytes = &bytes[written..];
                at += written as u64;
            }
        }
    }
    Ok(())
}

/// Which file an open is of: its volume and its index on it, as the system has them.
fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
    // SAFETY: all zeroes is a `BY_HANDLE_FILE_INFORMATION`, which the call only writes.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for as long as `file` is borrowed, and `info` outlives the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

/// Whether `path` names the file `file` is an open of: the same volume and file index. A file deleted while open may
/// keep its name until its last handle closes, and cannot be opened again under it, which is no name for it.
pub(crate) fn same(file: &File, path: &Path) -> io::Result<bool> {
    let named = match options().read(true).open(path) {
        Ok(named) => named,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) if error.raw_os_error().map(|code| code as u32) == Some(ERROR_ACCESS_DENIED) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(identity(&named)? == identity(file)?)
}

/// Flush the directory's own entries, where the file system allows a directory to be flushed: on NTFS a file made or
/// deleted is in its journal already, and one that refuses the flush is let be.
pub(crate) fn sync_directory(dir: &Path) -> io::Result<()> {
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir);
    let dir = match opened {
        Ok(dir) => dir,
        Err(error) if error.raw_os_error().map(|code| code as u32) == Some(ERROR_ACCESS_DENIED) => return Ok(()),
        Err(error) => return Err(error),
    };
    // SAFETY: the handle is open for as long as `dir` is borrowed.
    if unsafe { FlushFileBuffers(dir.as_raw_handle()) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_INVALID_FUNCTION | ERROR_ACCESS_DENIED) => Ok(()),
        _ => Err(error),
    }
}

/// Map the first `len` bytes of `file` shared, readable and writable: a view of a file mapping, which every process
/// that maps the file shares.
pub(crate) fn map(file: &File, len: usize) -> io::Result<*mut c_void> {
    let size = len as u64;
    // SAFETY: the file handle is open for as long as `file` is borrowed; the security attributes and the name may be
    // null; the size is passed as its high and low halves.
    let section = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READWRITE,
            (size >> 32) as u32,
            size as u32,
            std::ptr::null(),
        )
    };
    if section.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the section was just made and is open; the view is of its first `len` bytes, which it has.
    let view = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, len) };
    let failed = view.Value.is_null().then(io::Error::last_os_error);
    // SAFETY: the section's handle is open and not used after: a view keeps its section alive.
    unsafe { CloseHandle(section) };
    match failed {
        Some(error) => Err(error),
        None => Ok(view.Value),
    }
}

pub(crate) fn unmap(at: *mut c_void, _: usize) {
    // SAFETY: the address is a view `map` gave, and nothing reaches it after: every word of it is reached through
    // the mapping's owner, which is what is dropping it.
    unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at }) };
}

pub(crate) fn now() -> u64 {
    // SAFETY: the call takes nothing and only reads the system's count.
    unsafe { GetTickCount64() }
}

/// Where a range starts, as the lock calls are told it.
fn starting(from: u64) -> OVERLAPPED {
    // SAFETY: `OVERLAPPED` is integers and a null handle, for which all zeroes is a value.
    let mut at: OVERLAPPED = unsafe { std::mem::zeroed() };
    at.Anonymous.Anonymous.Offset = from as u32;
    at.Anonymous.Anonymous.OffsetHigh = (from >> 32) as u32;
    at
}

/// Take the lock of a file: `LockFileEx` of one byte past the data.
pub(crate) fn take(file: &File, shared: bool, wait: bool) -> io::Result<bool> {
    let kind = if shared { 0 } else { LOCKFILE_EXCLUSIVE_LOCK };
    let immediately = if wait { 0 } else { LOCKFILE_FAIL_IMMEDIATELY };
    let mut at = starting(PAST_THE_DATA);
    // SAFETY: the handle is open for as long as `file` is borrowed, and `at` outlives the call, which completes before
    // it returns because the handle was not opened for overlapped use.
    let taken = unsafe { LockFileEx(file.as_raw_handle(), kind | immediately, 0, 1, 0, &raw mut at) };
    if taken != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_LOCK_VIOLATION | ERROR_IO_PENDING) if !wait => Ok(false),
        _ => Err(error),
    }
}

pub(crate) fn unlock(file: &File) -> io::Result<()> {
    let mut at = starting(PAST_THE_DATA);
    // SAFETY: the handle is open for as long as `file` is borrowed, and `at` outlives the call.
    let done = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &raw mut at) };
    if done != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // A lock that is not held is no fault.
    match error.raw_os_error().map(|code| code as u32) {
        Some(windows_sys::Win32::Foundation::ERROR_NOT_LOCKED) => Ok(()),
        _ => Err(error),
    }
}

/// A moment's sleep and back, unless the word has already changed: the waiter looks again. A named event for each
/// word is owed (`docs/plan.md`).
pub(crate) fn wait(word: &AtomicU64, while_it_holds: u64) {
    if word.load(Ordering::SeqCst) == while_it_holds {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

pub(crate) fn wake(_: &AtomicU64) {}
