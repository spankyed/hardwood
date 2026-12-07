//! A sequence number.
//!
//! A commit has one, and a page carries the one of the commit that wrote it, as its stamp. It is the epoch it was
//! issued in and its place in that epoch, in one 64-bit number that orders as the two do: an epoch is a session,
//! or the rest of a session whose numbers ran out, and each begins with a record of its own. So no number is
//! issued twice, whatever was lost with a crash.

/// A sequence number: an epoch in its upper half and a place in the epoch in its lower.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Seq(u64);

impl Seq {
    /// The database before anything was committed.
    pub const NONE: Seq = Seq(0);

    /// How many bytes one is stored in.
    pub const BYTES: usize = 8;

    /// The number of `epoch` at `place`.
    #[must_use]
    pub const fn new(epoch: u32, place: u32) -> Seq {
        Seq(((epoch as u64) << 32) | place as u64)
    }

    /// The epoch it was issued in.
    #[must_use]
    pub const fn epoch(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// Its place in that epoch.
    #[must_use]
    pub const fn place(self) -> u32 {
        self.0 as u32
    }

    /// The one after it in its epoch, or `None` if the epoch has no more: the next is then the first of a new
    /// epoch.
    #[must_use]
    pub const fn next(self) -> Option<Seq> {
        match self.place().checked_add(1) {
            Some(place) => Some(Seq::new(self.epoch(), place)),
            None => None,
        }
    }

    /// As it is stored.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; Seq::BYTES] {
        self.0.to_le_bytes()
    }

    /// As it was stored. Every eight bytes are one.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; Seq::BYTES]) -> Seq {
        Seq(u64::from_le_bytes(bytes))
    }

    /// As a key: big-endian, so that the bytes order as the numbers do, the epoch first. Not as it is stored
    /// ([`Seq::to_bytes`]).
    #[must_use]
    pub const fn to_be_bytes(self) -> [u8; Seq::BYTES] {
        self.0.to_be_bytes()
    }

    /// As a key gave it ([`Seq::to_be_bytes`]). Every eight bytes are one.
    #[must_use]
    pub const fn from_be_bytes(bytes: [u8; Seq::BYTES]) -> Seq {
        Seq(u64::from_be_bytes(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::Seq;

    #[test]
    fn numbers_order_by_epoch_and_then_by_place() {
        assert!(Seq::NONE < Seq::new(0, 1));
        assert!(Seq::new(0, u32::MAX) < Seq::new(1, 0));
        assert!(Seq::new(1, 9) < Seq::new(2, 1));
        assert_eq!((Seq::new(7, 9).epoch(), Seq::new(7, 9).place()), (7, 9));
    }

    #[test]
    fn an_epoch_runs_out_and_says_so() {
        assert_eq!(Seq::new(3, 4).next(), Some(Seq::new(3, 5)));
        assert_eq!(Seq::new(3, u32::MAX).next(), None);
    }

    #[test]
    fn the_bytes_of_one() {
        let seq = Seq::new(0x0102_0304, 0x0506_0708);
        assert_eq!(seq.to_bytes(), [0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
        assert_eq!(Seq::from_bytes(seq.to_bytes()), seq);
    }

    #[test]
    fn the_bytes_of_one_as_a_key_order_as_the_numbers_do() {
        let seq = Seq::new(0x0102_0304, 0x0506_0708);
        assert_eq!(seq.to_be_bytes(), [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
        assert_eq!(Seq::from_be_bytes(seq.to_be_bytes()), seq);
        let numbers =
            [Seq::NONE, Seq::new(0, 1), Seq::new(0, 256), Seq::new(0, u32::MAX), Seq::new(1, 0), Seq::new(2, 1)];
        for pair in numbers.windows(2) {
            assert!(pair[0].to_be_bytes() < pair[1].to_be_bytes(), "{:?} before {:?}", pair[0], pair[1]);
        }
    }
}
