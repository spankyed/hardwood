//! What the kernel asks of a system.
//!
//! This is the seam `docs/repository.md` names: everything of a system the kernel uses is asked for here, and a
//! system is anything that answers. There are two. The real one maps a file and syncs it. The simulated one keeps
//! a file in memory and records what was asked of it, so that a check can say what a crash would have left.
//!
//! **The kernel is given no reference into a file.** A file can be truncated or replaced under a map by another
//! process, and bytes read through a reference could then change under the code that holds it, or fault. So the
//! kernel never borrows a file's bytes: it has them copied out, or asks for an answer about them.
//!
//! **A system writes five things:** [`File::len`], [`File::copy_out`], [`File::write`], [`File::grow`] and
//! [`File::sync`]. An answer about bytes, such as [`File::compare`], is written here once, over `copy_out`, so
//! the answer every check runs is the answer the kernel ships with, and none is logic in the one crate that
//! holds `unsafe` and that no simulation runs. A system may put its own in an answer's place for speed, on a
//! reading that asks for it, and it is then held to this one on offsets, lengths and bytes drawn at random.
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
//!   writes nothing. One of no bytes is allowed anywhere up to the end, the end itself included, and refused past
//!   it. A file changes its length only by [`File::grow`].
//! - Growing a file to the length it has is no fault and does nothing. [`Fault::Shrinks`] is for less.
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

    /// How the `len` bytes at `at` compare with `with`, byte by byte and then by length, as slices compare: a
    /// key compared where it lies.
    ///
    /// It copies out [`PIECE`] bytes at a time. That is part of what the kernel asks of a system and not a detail
    /// of how: a check that replays a seed must see the calls it saw, so a seed is kept with the piece it was
    /// kept under.
    ///
    /// # Errors
    ///
    /// As [`File::copy_out`] of all `len` bytes, though it stops reading at the first that differs: a key that
    /// does not lie within the file is refused whatever it is compared with.
    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        if let Some(fault) = Fault::past_the_end(at, len, self.len()) {
            return Err(fault);
        }
        let mut piece = [0; PIECE];
        let both = len.min(with.len());
        let mut done = 0;
        while done < both {
            let now = (both - done).min(PIECE);
            self.copy_out(at + done as u64, &mut piece[..now])?;
            match piece[..now].cmp(&with[done..done + now]) {
                Ordering::Equal => done += now,
                differs => return Ok(differs),
            }
        }
        Ok(len.cmp(&with.len()))
    }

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
    /// [`Fault::Shrinks`] if `len` is less than the file has: a file is never made shorter here. The length it
    /// has is no fault. [`Fault::Full`] if the system has no room, and the file is then as long as it was.
    fn grow(&mut self, len: u64) -> Result<(), Fault>;

    /// Put on the medium everything written to the file before this call.
    ///
    /// # Errors
    ///
    /// [`Fault::Io`] if the system says it could not. What is on the medium is then unknown.
    fn sync(&mut self) -> Result<(), Fault>;
}

/// A file that is lent is a file: whoever lends it has it again when the borrower is done, or has failed.
impl<F: File + ?Sized> File for &mut F {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        (**self).copy_out(at, into)
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        (**self).compare(at, len, with)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        (**self).write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        (**self).grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        (**self).sync()
    }
}

/// How many bytes an answer copies out at a time.
pub const PIECE: usize = 64;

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
    use core::cmp::Ordering;

    use super::{Fault, File, PIECE};

    /// Some bytes that are only ever read, for an answer to be asked of.
    struct Bytes<'b>(&'b [u8]);

    impl File for Bytes<'_> {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            match Fault::past_the_end(at, into.len(), self.len()) {
                Some(fault) => Err(fault),
                None => {
                    into.copy_from_slice(&self.0[at as usize..at as usize + into.len()]);
                    Ok(())
                }
            }
        }

        fn write(&mut self, _: u64, _: &[u8]) -> Result<(), Fault> {
            Err(Fault::Io(0))
        }

        fn grow(&mut self, _: u64) -> Result<(), Fault> {
            Err(Fault::Full)
        }

        fn sync(&mut self) -> Result<(), Fault> {
            Ok(())
        }
    }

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

    /// Every stretch of a file against every stretch of another run of bytes, where the two agree for a while
    /// and differ at places on both sides of where one piece ends and the next begins.
    #[test]
    fn a_key_compared_where_it_lies_compares_as_the_bytes_copied_out_would() {
        let mut lies = [0u8; 3 * PIECE];
        for (at, byte) in lies.iter_mut().enumerate() {
            *byte = (at % 7) as u8;
        }
        let file = Bytes(&lies);
        let mut asked = 0;
        for differs_at in [0, 1, PIECE - 1, PIECE, PIECE + 1, 2 * PIECE, 3 * PIECE - 1, 3 * PIECE] {
            for change in [-1i16, 0, 1] {
                let mut with = lies;
                if differs_at < with.len() {
                    with[differs_at] = (i16::from(with[differs_at]) + 3 + change) as u8;
                }
                for at in [0, 1, PIECE - 1, PIECE] {
                    for len in [0, 1, PIECE - 1, PIECE, PIECE + 1, 2 * PIECE] {
                        for with_len in [0, 1, len.saturating_sub(1), len, len + 1] {
                            let with = &with[at..(at + with_len).min(with.len())];
                            let answer = file.compare(at as u64, len, with);
                            assert_eq!(answer, Ok(lies[at..at + len].cmp(with)), "{at} {len} {differs_at}");
                            asked += 1;
                        }
                    }
                }
            }
        }
        assert!(asked > 2000);
        assert_eq!(file.compare(0, 0, &[]), Ok(Ordering::Equal));
        assert_eq!(file.compare(lies.len() as u64, 0, &[1]), Ok(Ordering::Less));
    }

    #[test]
    fn a_key_that_does_not_lie_within_the_file_is_refused_whatever_it_is_compared_with() {
        let file = Bytes(&[1, 2, 3]);
        let past = Fault::PastTheEnd { at: 2, len: 2, file: 3 };
        // Even where the first byte would have settled it.
        assert_eq!(file.compare(2, 2, &[9]), Err(past));
        assert_eq!(file.compare(2, 2, &[]), Err(past));
        assert_eq!(file.compare(4, 0, &[]), Err(Fault::PastTheEnd { at: 4, len: 0, file: 3 }));
    }
}
