//! What the kernel asks of a system.
//!
//! This is the seam `docs/repository.md` names: everything of a system the kernel uses is asked for here, and a
//! system is anything that answers. There are two. The real one maps a file and syncs it. The simulated one keeps
//! a file in memory and records what was asked of it, so that a check can say what a crash would have left.
//!
//! **The kernel is given no reference into a file.** A file can be truncated or replaced under a map by another
//! process, and bytes read through a reference could then change under the code that holds it, or fault. So the
//! kernel never borrows a file's bytes: it has them copied out, or asks for an answer about them. An answer is
//! computed by the system where the bytes are, which for the real system is in the map, without a copy.
//!
//! **It is what stage 1 needs, and each stage adds to it.** A tree and a page store need one file that is read,
//! written, grown and synced. Locks, a second file, shared memory, a clock and a wake are stage 2's, and are not
//! here until the code that asks for them is.
//!
//! **What every system must do, and a check may rely on:**
//!
//! - A read gives what the last write of each byte put there, whether or not it was synced, and zero for a byte
//!   the file grew by and nothing has written.
//! - A read or a write that would pass the end of the file is refused with [`Fault::PastTheEnd`], and reads and
//!   writes nothing. A file changes its length only by [`File::grow`].
//! - A call that is refused has done nothing, with one exception: a [`File::sync`] that fails may have put any
//!   part of what was written on the medium, and the kernel treats the file as `docs/design.md` says a file
//!   whose sync failed is treated.
//! - Nothing is done that was not asked for. A system does not sync on its own account in a way a check can see,
//!   and the simulated one does not at all.
//!
//! What a system does not promise is what is on the medium after a crash, beyond that a sync which returned
//! `Ok` had put there everything written before it was called. What the simulated system leaves of the rest is
//! the simulator's to choose, every way it can.

use core::cmp::Ordering;
use core::fmt;

/// One file, as the kernel uses it.
///
/// An offset and a length are in bytes. The kernel reads and writes whole pages and parts of them; a system is
/// told nothing of pages.
pub trait File {
    /// How many bytes the file has.
    fn len(&self) -> u64;

    /// Whether the file has no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copy the `into.len()` bytes at `at` out of the file.
    ///
    /// # Errors
    ///
    /// [`Fault::PastTheEnd`] if they are not all within the file, and `into` is then as it was. [`Fault::Io`] if
    /// the system could not read them.
    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault>;

    /// How the `len` bytes at `at` compare with `with`, byte by byte and then by length, as slices compare.
    ///
    /// This is a key compared where it lies. It answers exactly as copying the bytes out and comparing them
    /// would, and a system may do that.
    ///
    /// # Errors
    ///
    /// As [`File::copy_out`].
    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault>;

    /// Write `bytes` at `at`, over what is there.
    ///
    /// # Errors
    ///
    /// [`Fault::PastTheEnd`] if they are not all within the file, and nothing is then written. [`Fault::Io`] if
    /// the system could not write them.
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault>;

    /// Make the file `len` bytes long, every new byte zero.
    ///
    /// # Errors
    ///
    /// [`Fault::Shrinks`] if `len` is less than the file has: a file is never made shorter here. [`Fault::Full`]
    /// if the system has no room, and the file is then as long as it was.
    fn grow(&mut self, len: u64) -> Result<(), Fault>;

    /// Put on the medium everything written to the file before this call.
    ///
    /// # Errors
    ///
    /// [`Fault::Io`] if the system says it could not. What is on the medium is then unknown.
    fn sync(&mut self) -> Result<(), Fault>;
}

/// Why a system refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    /// A read or a write of `len` bytes at `at` is not within a file of `file` bytes.
    PastTheEnd {
        /// Where it began.
        at: u64,
        /// How many bytes it was of.
        len: u64,
        /// How long the file is.
        file: u64,
    },
    /// A file of `file` bytes was asked to be `len` bytes, which is fewer.
    Shrinks {
        /// The length asked for.
        len: u64,
        /// How long the file is.
        file: u64,
    },
    /// The system has no room for the file to grow.
    Full,
    /// The system failed, and this is its own code for how: an `errno`, or what `GetLastError` gave. The kernel
    /// reports it and decides nothing by it.
    Io(i32),
}

impl Fault {
    /// The fault of `len` bytes at `at` in a file of `file` bytes, if they are not all within it.
    ///
    /// Every system refuses the same reads and writes, so the test is here for each of them to use.
    #[must_use]
    pub fn past_the_end(at: u64, len: usize, file: u64) -> Option<Fault> {
        let len = len as u64;
        match at.checked_add(len) {
            Some(end) if end <= file => None,
            _ => Some(Fault::PastTheEnd { at, len, file }),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Fault::PastTheEnd { at, len, file } => write!(f, "{len} bytes at {at} are not within a file of {file}"),
            Fault::Shrinks { len, file } => write!(f, "a file of {file} bytes cannot be made {len}"),
            Fault::Full => write!(f, "the system has no room"),
            Fault::Io(code) => write!(f, "the system failed with {code}"),
        }
    }
}

impl core::error::Error for Fault {}

#[cfg(test)]
mod tests {
    use super::Fault;

    #[test]
    fn what_is_within_a_file_is_what_ends_at_or_before_its_end() {
        assert_eq!(Fault::past_the_end(0, 0, 0), None);
        assert_eq!(Fault::past_the_end(8, 0, 8), None);
        assert_eq!(Fault::past_the_end(0, 8, 8), None);
        assert_eq!(Fault::past_the_end(4, 4, 8), None);
        assert_eq!(Fault::past_the_end(4, 5, 8), Some(Fault::PastTheEnd { at: 4, len: 5, file: 8 }));
        assert_eq!(Fault::past_the_end(9, 0, 8), Some(Fault::PastTheEnd { at: 9, len: 0, file: 8 }));
        // An offset and a length whose sum is past what a `u64` holds are past the end of any file.
        let far = Fault::past_the_end(u64::MAX, 2, u64::MAX);
        assert_eq!(far, Some(Fault::PastTheEnd { at: u64::MAX, len: 2, file: u64::MAX }));
    }
}
