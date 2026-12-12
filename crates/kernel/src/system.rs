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
//! **It is what each stage needs.** A tree and a page store need one file that is read, written, grown and
//! synced: that is [`File`], and stage 1's. Stage 2 has more than one process and more than one file, and asks
//! for them through [`System`]: the files of a database by what each is, the directory they are in, the lock
//! file's memory ([`Shared`]), locks, a wait and a wake, and a clock. Those are here before the code that asks
//! for them, which is the one place the seam runs ahead: two things are built to it at once, the kernel over
//! it and the simulated system under it, by two hands, and neither can be begun without it.
//!
//! **Every call of [`System`], [`Shared`] and [`File`] is a place a process can be stopped,** and the only
//! places, but for [`File::crc32c`], which reads no file and asks nothing of the system: it is the system's way of
//! taking a sum, of bytes the kernel already has. A process that dies is one whose call does not return: no line of the kernel runs after it, no error
//! is handed back to be handled, nothing is let go. So the kernel is never told that it is dead, and what it
//! leaves behind is whatever it had done by the call before. That is why shared memory is reached by calls and
//! not through a reference: between a load and a swap another process may run, and must be able to.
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

use crate::hash;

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

    /// The CRC32C of `input` after `before`, which is the CRC32C of everything before it, or 0 if nothing is: the
    /// format's [`hash::crc32c`], which this is. It is how the page store checks a page it reads, and a system with a
    /// faster way of taking the same sum puts it here, held to the format's on inputs drawn at random. It reads no
    /// file, and is no place a process is stopped.
    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        hash::crc32c(before, input)
    }

    /// Write `bytes` at `at`, over what is there.
    ///
    /// Within the file as this open last knew it, by its own growing and cutting and by the length it last asked
    /// ([`File::len`]), a system may write without asking the length again: another open cuts the file only under the
    /// writer lock, and the writer asks it as it takes the lock (`Store::measure`, a journal append's room). So a
    /// write past the end another open cut to, with the length not asked since, is the writer's mistake, and is
    /// refused on the simulated system, which always knows the length.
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

    /// [`File::grow`], where `was` is the file's length as the caller has just asked it, with nothing able to change
    /// it since: the data file grows only under the writer lock, and the store asks before it grows (W9). A system
    /// may take `was` for the length and not ask again; one that does not, and every file that only passes a call
    /// on, asks as [`File::grow`] does, which is what this does unless it is given another body.
    ///
    /// A `was` that is not the length is the caller's defect: grown from it, a file another had made longer could be
    /// set shorter. So it is held equal to an ask in a build with checks: here, through every file that does not
    /// give this another body, and by each that does, the system's and the simulation's.
    ///
    /// # Errors
    ///
    /// As [`File::grow`].
    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        debug_assert_eq!(was, self.len(), "grown from a length the file does not have, to {len}");
        self.grow(len)
    }

    /// Give the system back the room of the `len` bytes at `at`, which nothing is to read but as zeros: a hole
    /// punched. The file is as long as it was, and every byte of them reads as zero after, whether or not the system
    /// gave anything back. Here they are written with zeros, which gives nothing back and is a hole as far as a reader
    /// can tell; a system that punches holes does that instead.
    ///
    /// # Errors
    ///
    /// [`Fault::PastTheEnd`] if they are not all within the file, and nothing is then done. [`Fault::Io`] if the
    /// system could not, and some of them may then be zero.
    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        if at.checked_add(len).is_none_or(|end| end > self.len()) {
            return Err(Fault::PastTheEnd { at, len, file: self.len() });
        }
        let zeros = alloc::vec![0; ZEROS];
        let mut done = 0;
        while done < len {
            let now = (len - done).min(ZEROS as u64);
            self.write(at + done, &zeros[..now as usize])?;
            done += now;
        }
        Ok(())
    }

    /// Make the file `len` bytes long, which is no more than it has: what was past them is gone. Cut to the length it
    /// has, it is as it was, and that is no fault, as a grow to it is none.
    ///
    /// # Errors
    ///
    /// [`Fault::Shrinks`] if the file is never made shorter, as here, and it is then as long as it was: a system that
    /// can cut a file short does that instead. [`Fault::PastTheEnd`] if `len` is more than the file has, here too.
    /// [`Fault::Io`] if the system could not.
    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        let file = self.len();
        match len.cmp(&file) {
            core::cmp::Ordering::Greater => Err(Fault::PastTheEnd { at: len, len: 0, file }),
            core::cmp::Ordering::Equal => Ok(()),
            core::cmp::Ordering::Less => Err(Fault::Shrinks { len, file }),
        }
    }

    /// Put on the medium everything written to the file before this call.
    ///
    /// # Errors
    ///
    /// [`Fault::Io`] if the system says it could not. What is on the medium is then unknown.
    fn sync(&mut self) -> Result<(), Fault>;

    /// Whether [`File::sync`] puts anything on the medium. A file of a system whose sync returns without writing,
    /// design.md's `test_no_sync`, says not: what is written to it lasts a process's death and not a loss of power.
    /// A database is made as its data file says, and opened only through a data file that says what its maker's
    /// did (`store`, [`file::Header::syncs`](hardwood_format::file::Header::syncs)).
    fn syncs(&self) -> bool {
        true
    }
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

    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        (**self).crc32c(before, input)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        (**self).write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        (**self).grow(len)
    }

    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        (**self).grow_from(was, len)
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        (**self).punch(at, len)
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        (**self).cut(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        (**self).sync()
    }

    fn syncs(&self) -> bool {
        (**self).syncs()
    }
}

/// How many bytes an answer copies out at a time.
pub const PIECE: usize = 64;

/// How many zeros [`File::punch`] writes at a time where the system punches no hole.
const ZEROS: usize = 64 << 10;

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
    /// The lock file's memory is there with `has` words, and `asked` were asked for: it was made by a kernel that
    /// lays it out otherwise.
    Words {
        /// How many were asked for.
        asked: u64,
        /// How many it has.
        has: u64,
    },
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
            Fault::Words { asked, has } => {
                write!(f, "the lock file's memory has {has} words, and {asked} were asked for")
            }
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

    /// Bytes that are written, and cut by nothing: what `File`'s defaults are tried on.
    struct Written(alloc::vec::Vec<u8>);

    impl File for Written {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            Bytes(&self.0).copy_out(at, into)
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            if let Some(fault) = Fault::past_the_end(at, bytes.len(), self.len()) {
                return Err(fault);
            }
            self.0[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }

        fn grow(&mut self, _: u64) -> Result<(), Fault> {
            Err(Fault::Full)
        }

        fn sync(&mut self) -> Result<(), Fault> {
            Ok(())
        }
    }

    /// A punch where the system punches no hole is zeros written, more than one write's worth; one that runs past the
    /// end does nothing; and a file is cut short by nothing.
    #[test]
    fn a_hole_is_zeros_where_nothing_punches_one_and_nothing_past_the_end() {
        let len = 3 * super::ZEROS + 10;
        let mut file = Written(alloc::vec![7; len]);
        assert_eq!(file.punch(5, (2 * super::ZEROS + 3) as u64), Ok(()));
        let zeroed = 5..5 + 2 * super::ZEROS + 3;
        assert!(file.0.iter().enumerate().all(|(at, byte)| *byte == if zeroed.contains(&at) { 0 } else { 7 }));
        let before = file.0.clone();
        // Past the end by a byte, in more than one write's worth.
        let (at, over) = ((len - super::ZEROS - 4) as u64, (super::ZEROS + 5) as u64);
        assert_eq!(file.punch(at, over), Err(Fault::PastTheEnd { at, len: over, file: len as u64 }));
        assert_eq!(file.0, before, "nothing of it is zeros");
        assert_eq!(file.punch(u64::MAX, 2).map_err(|_| ()), Err(()));
        assert_eq!(file.cut(4), Err(Fault::Shrinks { len: 4, file: len as u64 }));
        assert_eq!(file.cut(len as u64), Ok(()), "cut to the length it has");
        assert_eq!(file.cut(len as u64 + 1), Err(Fault::PastTheEnd { at: len as u64 + 1, len: 0, file: len as u64 }));
        assert_eq!(file.0, before);
    }

    /// A hole may run to the file's last byte, as a write may.
    #[test]
    fn a_hole_may_end_where_the_file_ends() {
        let mut file = Written(alloc::vec![7; 10]);
        assert_eq!(file.punch(6, 4), Ok(()));
        assert_eq!(file.0, [7, 7, 7, 7, 7, 7, 0, 0, 0, 0]);
    }

    /// A file that is lent punches a hole as its owner would.
    #[test]
    fn a_lent_file_punches_a_hole() {
        let mut file = Written(alloc::vec![7; 6]);
        assert_eq!(<&mut Written as File>::punch(&mut &mut file, 1, 3), Ok(()));
        assert_eq!(file.0, [7, 0, 0, 0, 7, 7]);
    }

    /// A file that is lent refuses a cut as its owner would.
    #[test]
    fn a_lent_file_is_cut_as_its_owner_is() {
        let mut file = Written(alloc::vec![7; 6]);
        assert_eq!(<&mut Written as File>::cut(&mut &mut file, 2), Err(Fault::Shrinks { len: 2, file: 6 }));
        assert_eq!(<&mut Written as File>::cut(&mut &mut file, 6), Ok(()));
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

/// Which lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lock {
    /// The writer lock: held by the one process that appends to the journal.
    Writer,
    /// The recovery lock: held by an opener while it asks whether anyone is there, and while it recovers.
    Recovery,
    /// The sync lock: held by the one process that syncs the journal, or a checkpoint's data file, at a time. It is
    /// only ever tried, without waiting, and it is taken under the writer lock or with none, never before it
    /// (`docs/design.md`, Group sync).
    Sync,
    /// This process's own lock, which it holds exclusively for as long as it has the database open.
    Own,
    /// The own lock of the process of this number. It is only ever tried, shared and without waiting, to ask
    /// whether that process is there.
    Of(u64),
}

/// How a lock is held.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum How {
    /// With any number of others that hold it so.
    Shared,
    /// Alone.
    Exclusive,
}

/// The lock file's memory: words that every process with the database open reads and writes, and nothing else.
///
/// A word is reached only by these calls, each of which is whole: no other process's call falls inside one.
/// Between two of them any number of other processes' calls may fall, which is the point of there being a
/// [`Shared::swap`].
///
/// **What every system must do:**
///
/// - The memory is one for all the processes that have the database open on one machine, for as long as any of
///   them does. A process that dies leaves it as it was at that process's last call.
/// - After every process is gone and the machine has restarted, it holds anything: zeros, or what some of it
///   was at some time. The kernel does not read it then before it has written it (`docs/design.md`, Opening).
/// - A word that does not exist is a fault of the kernel's, not of the system's: it panics.
/// - It is of use to the process it was handed to and to no other, and to that one only while it lives: a call
///   through one whose process is gone does nothing and answers nothing that means anything.
/// - Every load, store, swap and add is sequentially consistent with every other, in every process: no load passes
///   a store made before it. A taker of the writer lock stores why it holds it and then loads the durable number,
///   and a sync stores the durable number and then loads why the lock is held; with either load passing its own
///   store, each could miss the other, and a commit made durable be left unvouched while both had looked
///   (`docs/track.md`, D2c).
pub trait Shared {
    /// How many words there are.
    fn words(&self) -> usize;
    /// What a word holds.
    fn load(&self, word: usize) -> u64;
    /// Make a word hold `value`.
    fn store(&self, word: usize, value: u64);
    /// Make a word hold `new` if it holds `current`, and say what it held: `Ok` if that was `current` and the
    /// word was changed, `Err` if it was something else and the word is as it was.
    ///
    /// # Errors
    ///
    /// What the word held, when that was not `current`.
    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64>;
    /// Add to a word, wrapping, and say what it held before.
    fn add(&self, word: usize, more: u64) -> u64;
}

/// One process's hold on one database: its files, the directory they are in, the lock file, locks, a wait and a
/// clock.
///
/// The database is a directory the system knows and the kernel does not. The kernel asks for a file by what it
/// is, the data file or a journal segment by its number, and is never given a path.
///
/// **What every system must do, and a check may rely on:**
///
/// - **A file handed out is this process's descriptor of a file every process shares.** What one process
///   writes another reads. A sync that fails is told to each descriptor that was open when what it could not
///   write was written, once, and to none opened after: that is what Linux does, and the design's rule for
///   whose sync is believed rests on it.
/// - **A file exists once it is made, and is gone once it is deleted, for every process at once.** Neither
///   outlasts a loss of power until [`System::sync_directory`] has returned: before that a file made, the data
///   file as much as a segment, may be gone, and a segment deleted may be back, each on its own.
/// - **A segment deleted while a process has it open is still read through the descriptors open then**, as it
///   was when it was deleted, and is not there for any call of [`System::segment`] after.
/// - **A lock is held from the call that gave it until it is unlocked or its process is gone.** A dead
///   process's locks are let go by the system at some later time, each on its own, in no order.
/// - **Each process has a number, [`System::me`], that no other process of this database has or ever had**: it
///   is not the system's own number for the process, which is used again. Its own lock is a file of that number,
///   which is what [`System::others`] finds and [`Lock::Of`] tries. It is found only once its process has held its
///   lock: a file found unlocked is a gone process's, and is forgotten.
/// - **A lock that is waited for is given to each that waits**, at some time, however often others take it and
///   let it go in between. No system promises this in writing; the design assumes it and says so.
/// - **[`System::wait`] may return for no reason.** Whoever waits looks at the word again.
/// - **[`System::now`] never goes back**, and is the same clock for every process on the machine.
pub trait System {
    /// A descriptor of a file.
    type File: File;
    /// The lock file's memory.
    type Shared: Shared;

    /// The data file, made if it is not there. Made, it stays across a loss of power only once
    /// [`System::sync_directory`] has returned.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn data(&mut self) -> Result<Self::File, Fault>;

    /// The numbers of the journal segments there are, in order.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn segments(&self) -> Result<alloc::vec::Vec<u64>, Fault>;

    /// The journal segment of a number: made, with no bytes, if `make` and it is not there. Nothing, if it is
    /// not there and is not to be made.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault>;

    /// Delete a journal segment. One that is not there is no fault.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn delete_segment(&mut self, number: u64) -> Result<(), Fault>;

    /// Make every segment made stay made and every segment deleted stay gone, across a loss of power.
    ///
    /// # Errors
    ///
    /// What the system could not do. The directory is then as a failed [`File::sync`] leaves a file: nothing
    /// is known of what stayed.
    fn sync_directory(&mut self) -> Result<(), Fault>;

    /// The lock file's memory, of `words` words: made, all zero, if it is not there.
    ///
    /// # Errors
    ///
    /// [`Fault::Words`] if it is there with another number of words, and what the system could not do.
    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault>;

    /// Process `of`'s reader slots: block `block` of its own lock file's memory, of `words` words. Made, all
    /// zero, for this process ([`System::me`]) if it is not there; for another process, nothing if its own lock
    /// file or that block is not there. A process asks for its own only once it holds its own lock, as every process
    /// that attaches does: before that, what a system answers is its own. A process makes block `n + 1` when every
    /// slot of the blocks it has is in use, and a writer reads blocks from 0 until there is none.
    ///
    /// A block made while a writer reads them is all zero, so a writer that read past the last before it was made
    /// saw only what an empty slot shows: the reader start (`docs/design.md`, Readers) covers a slot marked after
    /// the writer looked at it. So making a block needs no lock.
    ///
    /// A process's blocks are gone with its own lock file when it is [forgotten](System::forget), but one already
    /// handed out goes on reaching them, as a mapping of a file deleted under it does. After a restart a block
    /// holds anything, as [`System::shared`]'s memory does. A dead process's blocks are there to be read until it
    /// is forgotten.
    ///
    /// # Errors
    ///
    /// [`Fault::Words`] if the block is there with another number of words, and what the system could not do.
    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault>;

    /// This process's number.
    fn me(&self) -> u64;

    /// The numbers of the processes whose own lock files are there, this one's not among them, in order. A
    /// process that is gone is among them until its file is [forgotten](System::forget).
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn others(&self) -> Result<alloc::vec::Vec<u64>, Fault>;

    /// Delete the own lock file of a process that is gone: one whose lock [`Lock::Of`] was given to this
    /// process, which holds it still. One that is not there is no fault.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn forget(&mut self, other: u64) -> Result<(), Fault>;

    /// Take a lock, and say whether it was given. With `wait`, the call returns only once it is given: the
    /// process sleeps until then, and is not run. Without, it returns at once, and `false` is that another
    /// holds it in a way that refuses this.
    ///
    /// A lock this process holds is not asked for again, in the way it is held or the other: the systems the
    /// kernel runs on each do something else with that, one lets go and asks again, one changes it where it is,
    /// one cannot, and two processes that each wait to hold alone what both hold shared wait for ever. The
    /// design never needs it, so asking is a fault of the kernel's.
    ///
    /// # Panics
    ///
    /// If this process holds the lock.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault>;

    /// Let a lock go. One that is not held is no fault.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn unlock(&mut self, which: Lock) -> Result<(), Fault>;

    /// Sleep while a word of the lock file's memory holds `while_it_holds`: return once it holds something
    /// else, or has been [woken](System::wake), or `at_most` milliseconds have gone by, or for no reason. It is
    /// never asked for none: a wait whose time is up is answered without a sleep ([`Hold::wait_for`]).
    ///
    /// [`Hold::wait_for`]: crate::commit::Hold::wait_for
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault>;

    /// Wake every process that waits on a word.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    fn wake(&self, word: usize) -> Result<(), Fault>;

    /// The time, in milliseconds from some moment the system chooses. Only the difference of two is anything.
    fn now(&self) -> u64;
}

/// A system that is lent is a system: whoever lends it has it again when the borrower is done, or has died.
impl<S: System + ?Sized> System for &mut S {
    type File = S::File;
    type Shared = S::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        (**self).data()
    }

    fn segments(&self) -> Result<alloc::vec::Vec<u64>, Fault> {
        (**self).segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        (**self).segment(number, make)
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        (**self).delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        (**self).sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        (**self).shared(words)
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        (**self).slots(of, block, words)
    }

    fn me(&self) -> u64 {
        (**self).me()
    }

    fn others(&self) -> Result<alloc::vec::Vec<u64>, Fault> {
        (**self).others()
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        (**self).forget(other)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        (**self).lock(which, how, wait)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        (**self).unlock(which)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        (**self).wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        (**self).wake(word)
    }

    fn now(&self) -> u64 {
        (**self).now()
    }
}
