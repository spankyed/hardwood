//! The seam's contract, as something any system can be held to.
//!
//! `hardwood_kernel::system` says what every system must do. [`holds_for`] does those things to a file and to
//! plain bytes kept beside it, drawn from a seed, and panics with the seed and the step where the two part. The
//! simulated file is held to it here, and the real one will be by the crate that holds it: one statement of the
//! contract, and every system run through it.

use hardwood_kernel::system::{Fault, File};

/// A small generator, so that a failure names the seed it came from.
struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }
}

/// Hold a file that refuses nothing but what is at fault to the contract, over `steps` calls drawn from `seed`.
///
/// # Panics
///
/// Where the file does other than the contract says, with the seed and the step.
pub fn holds_for<F: File>(mut file: F, seed: u64, steps: usize) {
    let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut kept: Vec<u8> = Vec::new();
    assert_eq!(file.len(), 0, "seed {seed}: a new file has no bytes");
    assert!(file.is_empty(), "seed {seed}: a new file is empty");
    for step in 0..steps {
        let said = |what: &str| format!("seed {seed}, step {step}: {what}");
        let len = kept.len() as u64;
        // An offset within the file, at its end, or a little past it; a length that may reach past the end.
        let at = drawn.below(len + 4);
        let many = drawn.below(48) as usize;
        let past = Fault::past_the_end(at, many, len);
        match drawn.below(10) {
            0 | 1 => {
                let grown = len + drawn.below(200);
                assert_eq!(file.grow(grown), Ok(()), "{}", said("a file grows, and to the length it has"));
                kept.resize(grown as usize, 0);
            }
            2 if len > 0 => {
                let shorter = drawn.below(len);
                let shrinks = Fault::Shrinks { len: shorter, file: len };
                assert_eq!(file.grow(shorter), Err(shrinks), "{}", said("a file is never made shorter"));
            }
            3 | 4 => {
                let bytes: Vec<u8> = (0..many).map(|_| drawn.below(256) as u8).collect();
                let did = file.write(at, &bytes);
                assert_eq!(did.err(), past, "{}", said("a write is refused only past the end"));
                if past.is_none() {
                    kept[at as usize..at as usize + many].copy_from_slice(&bytes);
                }
            }
            5 => assert_eq!(file.sync(), Ok(()), "{}", said("a sync of a file that refuses nothing is done")),
            6 => {
                // Compared with what is there, with that and a byte more, with that less its last byte, and with
                // that but one byte of it changed: each answers as the bytes copied out and compared would.
                let there: Vec<u8> =
                    kept.get(at as usize..at as usize + many).map_or_else(|| vec![0; many], <[u8]>::to_vec);
                let mut longer = there.clone();
                longer.push(0);
                let shorter = there[..many.saturating_sub(1)].to_vec();
                let mut other = there.clone();
                if many > 0 {
                    let changed = drawn.below(many as u64) as usize;
                    other[changed] = other[changed].wrapping_add(1 + drawn.below(255) as u8);
                }
                for with in [&there, &longer, &shorter, &other] {
                    let answered = file.compare(at, many, with);
                    match past {
                        Some(fault) => assert_eq!(answered, Err(fault), "{}", said("a compare past the end")),
                        None => assert_eq!(answered, Ok(there.cmp(with)), "{}", said("a compare where the bytes lie")),
                    }
                }
            }
            7 => {
                // A hole within the file reads as zeros after, and the file is as long as it was.
                let many = many as u64;
                let did = file.punch(at, many);
                let past = at.checked_add(many).is_none_or(|end| end > len).then_some(Fault::PastTheEnd {
                    at,
                    len: many,
                    file: len,
                });
                assert_eq!(did.err(), past, "{}", said("a punch is refused only past the end"));
                if past.is_none() {
                    kept[at as usize..(at + many) as usize].fill(0);
                }
            }
            8 => {
                // Cut to a length the file has or less, it is that long, or, of a system that never makes a file
                // shorter, refused as that and as long as it was; cut past the end, refused as past it.
                let to = drawn.below(len + 4);
                match (file.cut(to), to.cmp(&len)) {
                    (Ok(()), core::cmp::Ordering::Less | core::cmp::Ordering::Equal) => kept.truncate(to as usize),
                    (Err(Fault::Shrinks { len: asked, file: was }), core::cmp::Ordering::Less) => {
                        assert_eq!((asked, was), (to, len), "{}", said("why a cut was refused"));
                    }
                    (Err(fault), core::cmp::Ordering::Greater) => {
                        assert_eq!(
                            fault,
                            Fault::PastTheEnd { at: to, len: 0, file: len },
                            "{}",
                            said("a cut past the end")
                        );
                    }
                    (did, _) => panic!("{}", said(&format!("a cut from {len} to {to} bytes answered {did:?}"))),
                }
            }
            _ => {}
        }
        // After every call: the length is what growing made it, and every read is of the last write of each
        // byte, zero where nothing was written, synced or not. A read past the end is refused and leaves what it
        // was to fill as it was.
        assert_eq!(file.len(), kept.len() as u64, "{}", said("the file's length"));
        assert_eq!(file.is_empty(), kept.is_empty(), "{}", said("whether it is empty"));
        let len = kept.len() as u64;
        let at = drawn.below(len + 4);
        let mut into = vec![0xa5; drawn.below(64) as usize];
        match (file.copy_out(at, &mut into), Fault::past_the_end(at, into.len(), len)) {
            (Ok(()), None) => {
                assert_eq!(into, kept[at as usize..at as usize + into.len()], "{}", said("what a read gave"));
            }
            (Err(fault), Some(past)) => {
                assert_eq!(fault, past, "{}", said("why a read past the end was refused"));
                assert!(into.iter().all(|byte| *byte == 0xa5), "{}", said("a refused read wrote into its buffer"));
            }
            (did, past) => panic!("{}", said(&format!("a read answered {did:?} where the contract says {past:?}"))),
        }
    }
    let mut whole = vec![0; kept.len()];
    assert_eq!(file.copy_out(0, &mut whole), Ok(()), "seed {seed}: the whole file is read");
    assert_eq!(whole, kept, "seed {seed}: the file at the end");
    // No bytes at exactly the end are within the file, and past it they are not.
    let end = kept.len() as u64;
    assert_eq!(file.copy_out(end, &mut []), Ok(()), "seed {seed}");
    assert_eq!(file.write(end, &[]), Ok(()), "seed {seed}");
    assert_eq!(file.copy_out(end + 1, &mut []), Err(Fault::PastTheEnd { at: end + 1, len: 0, file: end }));
    assert_eq!(file.write(end + 1, &[]), Err(Fault::PastTheEnd { at: end + 1, len: 0, file: end }));
}
