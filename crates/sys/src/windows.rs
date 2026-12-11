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
    ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED, HANDLE, NTSTATUS,
    STATUS_DELETE_PENDING, STATUS_FILE_DELETED,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileDispositionInfo, FileDispositionInfoEx, FlushFileBuffers, GetFileInformationByHandle,
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, SetFileInformationByHandle, UnlockFileEx,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
use windows_sys::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForSingleObject};
use windows_sys::Win32::System::WindowsProgramming::QueryInterruptTimePrecise;

/// Where every lock is taken: one byte, far past anything a file holds. A `LockFileEx` lock refuses reads and writes
/// of the range it covers to every other handle, and a process's own file is also where its reader slots are.
const PAST_THE_DATA: u64 = 1 << 62;

/// Give back the room of `len` bytes at `at`, the file as long as it was: the file is made sparse, which once made
/// it stays, and the range is zeroed, which in a sparse file deallocates what of it is whole allocation units.
pub(crate) fn punch(file: &File, at: u64, len: u64) -> io::Result<()> {
    let handle = file.as_raw_handle();
    let mut returned = 0;
    // SAFETY: the handle is open for as long as `file` is borrowed; with no buffers the call reads and writes
    // nothing of this process's but `returned`, and it is synchronous, the file not being opened for overlapped I/O.
    let sparse = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if sparse == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = at.checked_add(len).and_then(|end| i64::try_from(end).ok());
    let (Ok(from), Some(to)) = (i64::try_from(at), end) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let zero = FILE_ZERO_DATA_INFORMATION { FileOffset: from, BeyondFinalZero: to };
    let size = std::mem::size_of::<FILE_ZERO_DATA_INFORMATION>() as u32;
    // SAFETY: as above, and `zero` is a valid `FILE_ZERO_DATA_INFORMATION` of `size` bytes that the call only reads.
    let zeroed = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_ZERO_DATA,
            (&raw const zero).cast(),
            size,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if zeroed == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// What a volume that is read-only answers a change: `ERROR_WRITE_PROTECT`.
pub(crate) const READ_ONLY: i32 = 19;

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

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The status this thread's last call that failed was told, which its error code was made from.
    fn RtlGetLastNtStatus() -> NTSTATUS;
}

/// Whether a call just made failed because the name it was given is no file's: there is none by it, or the one there is
/// being deleted. From when a deletion is asked to when the handle it was asked of closes, and on some file systems to
/// when the last handle does, the name is there and nothing opens it. The system answers that with the code it answers
/// a user who may not open a file with; the status the code was made from tells them apart.
pub(crate) fn gone(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::NotFound {
        return true;
    }
    if error.raw_os_error().map(|code| code as u32) != Some(ERROR_ACCESS_DENIED) {
        return false;
    }
    // SAFETY: the call takes nothing and only reads this thread's own.
    matches!(unsafe { RtlGetLastNtStatus() }, STATUS_DELETE_PENDING | STATUS_FILE_DELETED)
}

/// Whether `path` names the file `file` is an open of: the same volume and file index. A file deleted while open may
/// keep its name until its last handle closes, and cannot be opened again under it, which is no name for it.
pub(crate) fn same(file: &File, path: &Path) -> io::Result<bool> {
    let named = match options().read(true).open(path) {
        Ok(named) => named,
        Err(error) if gone(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(identity(&named)? == identity(file)?)
}

/// Give the file `from` names the name `to`, which no file has, keeping it the same file: a link, then the old name
/// removed. A link on NTFS is a name of the same file, which a lock taken on any open of it holds.
/// [`io::ErrorKind::AlreadyExists`] if `to` is there, with nothing renamed. (On Unix a rename moves a node that a link
/// would not keep (#318); here a file open without sharing deletion could not be renamed, and the link is what was.)
///
/// Once the link is made the name is this file's, whatever the remove that follows is answered: a remove refused
/// leaves the file a second name, `.new`, that nobody lists and that is held by this process's lock, and the first
/// opener to find that lock free tidies it (`tidy`). Refusing then would leave the name taken by this process's own
/// file, and every later ask of its own lock refused.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// Remove the file `path` names, as `std::fs::remove_file` does but for one thing: a read-only file is refused, for
/// permission, where std ignores the attribute. The name goes at once where the file system deletes as POSIX does,
/// though another process keeps the file open or mapped; where it does not, the delete is the old one, which a file
/// mapped elsewhere refuses for permission too. Those refusals are what `forget` renames a file out of the listing
/// for and what the tidy leaves for later, and the attribute is the one of them a test can make on every file system
/// (#334).
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let file = options().access_mode(DELETE).open(path)?;
    let posix =
        FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS };
    // SAFETY: the handle is open for the call, and the size is that of what is pointed at, which lives across it.
    let done = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const posix).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if done != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    let unsupported = [ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_INVALID_FUNCTION];
    if !error.raw_os_error().is_some_and(|code| unsupported.contains(&(code as u32))) {
        return Err(error);
    }
    let old = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: as above.
    let done = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const old).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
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

/// How long a wait sleeps at most, in milliseconds, whatever it was given: it comes back after a while whatever
/// happens, since a wake can be lost and the numbers are the truth.
const A_WHILE: u64 = 100;

/// Milliseconds since the system started, rounded down, never set back, and counting while it is suspended: a wait
/// for a commit given a time that spans a suspend answers none as soon as the machine wakes past its time. The
/// interrupt time, read precisely, in hundreds of nanoseconds: the tick count is the same clock read at the timer's
/// interrupt, up to a tick of about 15.6 ms behind, so that a wait read from it ran out up to a tick before its time
/// (`a_wait_past_the_system_s_tenth_of_a_second_answers_none_no_sooner_than_it_was_told`, on the CI's Windows).
/// Both count from the system's start and count while it is suspended, so a process that reads the tick count, of an
/// older build, and one that reads this, on one lock file, agree to within a tick: a lease is read across processes
/// that may not be of one build.
pub(crate) fn now() -> u64 {
    let mut hundreds = 0;
    // SAFETY: the call writes the count to the one `u64` it is given, which lives for the call.
    unsafe { QueryInterruptTimePrecise(&mut hundreds) };
    hundreds / 10_000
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

/// What a wait sleeps on: an event of the system's for each word, named from the database's directory so that
/// every process that has it open has the same one, and reset by hand. A waiter resets it, looks at the word, and
/// sleeps on it if the word is as it was; a waker sets it once the word is changed. A wake that comes between one
/// waiter's reset and another's sleep is lost to the second, which sleeps until its timeout: a lost wake costs
/// delay and nothing else (`docs/design.md`, Wake).
pub(crate) struct Waker {
    /// The events' names, but for the word.
    name: String,
    /// The event of each word asked for so far, as a handle.
    events: std::sync::Mutex<std::collections::HashMap<usize, usize>>,
}

impl Waker {
    pub(crate) fn new(dir: &Path) -> Waker {
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        // FNV-1a of the directory's path: a name the system allows, the same for every process.
        let hash = dir
            .to_string_lossy()
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
        Waker { name: format!("Local\\hardwood-{hash:016x}"), events: std::sync::Mutex::default() }
    }

    fn event(&self, word: usize) -> io::Result<HANDLE> {
        let mut events = self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(handle) = events.get(&word) {
            return Ok(*handle as HANDLE);
        }
        let name: Vec<u16> = format!("{}-{word}", self.name).encode_utf16().chain([0]).collect();
        // SAFETY: the name is nul-terminated and outlives the call; the security attributes may be null. The event
        // is reset by hand and begins unset, and one of the name already made is opened as it is.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        events.insert(word, handle as usize);
        Ok(handle)
    }

    pub(crate) fn wait(&self, index: usize, word: &AtomicU64, while_it_holds: u64, at_most: u64) -> io::Result<()> {
        let event = self.event(index)?;
        // SAFETY: the handle is open until `self` drops.
        unsafe { ResetEvent(event) };
        if word.load(Ordering::SeqCst) != while_it_holds {
            return Ok(());
        }
        // A wait comes back after a while whatever happens, since a wake can be lost: the numbers are the truth.
        // SAFETY: the handle is open until `self` drops.
        unsafe { WaitForSingleObject(event, at_most.min(A_WHILE) as u32) };
        Ok(())
    }

    pub(crate) fn wake(&self, index: usize, _: &AtomicU64) -> io::Result<()> {
        let event = self.event(index)?;
        // SAFETY: the handle is open until `self` drops.
        unsafe { SetEvent(event) };
        Ok(())
    }
}

impl Drop for Waker {
    fn drop(&mut self) {
        let events = self.events.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        for handle in events.values() {
            // SAFETY: each handle was made by `event` and is closed once, here.
            unsafe { CloseHandle(*handle as HANDLE) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};

    use hardwood_kernel::system::{How, Lock, System};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    use super::{gone, options, same};
    use crate::{Directory, own, segment_name, unnamed};

    fn fresh(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hardwood-deleting-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("it is made");
        dir
    }

    /// A file whose deletion has been asked and whose handle is open: its name is there, and nothing opens it.
    fn deleting(path: &Path) -> File {
        let file = options().access_mode(DELETE).open(path).expect("it opens");
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle is open, and the size is that of what is pointed at.
        let asked = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        assert_ne!(asked, 0, "{}", io::Error::last_os_error());
        file
    }

    #[test]
    fn a_name_being_deleted_is_gone_and_one_that_may_not_be_opened_is_not() {
        let dir = fresh("gone");
        let path = dir.join("file");
        let held = File::create(&path).expect("it is made");
        let asked = deleting(&path);
        let error = options().read(true).open(&path).expect_err("nothing opens it");
        assert!(gone(&error), "{error}");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(matches!(same(&held, &path), Ok(false)));
        drop((asked, held));
        let error = options().read(true).open(&path).expect_err("it is not there");
        assert!(gone(&error), "{error}");
        // A directory opened as a file is refused with the same code.
        let error = options().read(true).open(&dir).expect_err("it is a directory");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!gone(&error), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Every file that may be removed as another process opens the database is being removed: it opens, and finds each
    /// of them gone.
    #[test]
    fn a_database_whose_gone_files_are_being_deleted_is_opened_and_they_are_gone() {
        let dir = fresh("opens");
        let names = [unnamed(7), own(7), segment_name(3)];
        for name in &names {
            File::create(dir.join(name)).expect("it is made");
        }
        let asked: Vec<File> = names.iter().map(|name| deleting(&dir.join(name))).collect();
        let mut opened = Directory::open(&dir).expect("it opens");
        assert_eq!(opened.lock(Lock::Own, How::Exclusive, true), Ok(true));
        assert_eq!(opened.lock(Lock::Of(7), How::Shared, false), Ok(true));
        assert_eq!(opened.forget(7), Ok(()));
        assert_eq!(opened.unlock(Lock::Of(7)), Ok(()));
        assert!(matches!(opened.slots(7, 0, 8), Ok(None)));
        assert!(matches!(opened.segment(3, false), Ok(None)));
        assert_eq!(opened.delete_segment(3), Ok(()));
        drop(asked);
        assert_eq!(opened.others(), Ok(Vec::new()));
        drop(opened);
        let _ = fs::remove_dir_all(&dir);
    }
}
