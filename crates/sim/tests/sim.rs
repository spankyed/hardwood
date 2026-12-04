//! The simulated file keeps the seam's contract, records what was asked of it, and refuses as it is told to.

use hardwood_kernel::system::{Fault, File};
use hardwood_sim::{Asked, Call, EIO, Refusing, SECTOR, Sim, contract};

#[test]
fn the_simulated_file_keeps_the_seam_s_contract() {
    for seed in 1..=200 {
        contract::holds_for(Sim::new(), seed, 300);
    }
}

/// A file of sixteen bytes, 0 to 15, synced.
fn sixteen() -> Sim {
    let mut sim = Sim::new();
    sim.grow(16).expect("it grows");
    sim.write(0, &(0..16).collect::<Vec<u8>>()).expect("it is written");
    sim.sync().expect("it syncs");
    sim.forget_log();
    sim
}

#[test]
fn everything_asked_is_recorded_in_order_with_what_came_of_it() {
    let mut sim = sixteen();
    let mut two = [0; 2];
    assert_eq!(sim.copy_out(3, &mut two), Ok(()));
    assert_eq!(sim.write(14, &[7, 7]), Ok(()));
    let past = Fault::PastTheEnd { at: 15, len: 2, file: 16 };
    assert_eq!(sim.write(15, &[9, 9]), Err(past));
    assert_eq!(sim.grow(8), Err(Fault::Shrinks { len: 8, file: 16 }));
    assert_eq!(sim.grow(32), Ok(()));
    assert_eq!(sim.sync(), Ok(()));
    assert_eq!(
        sim.log(),
        [
            (Asked::CopyOut { at: 3, len: 2 }, Ok(())),
            (Asked::Write { at: 14, bytes: vec![7, 7] }, Ok(())),
            (Asked::Write { at: 15, bytes: vec![9, 9] }, Err(past)),
            (Asked::Grow { len: 8 }, Err(Fault::Shrinks { len: 8, file: 16 })),
            (Asked::Grow { len: 32 }, Ok(())),
            (Asked::Sync, Ok(())),
        ]
    );
    assert_eq!((sim.asked(Call::Write), sim.asked(Call::Grow), sim.asked(Call::Sync)), ((2, 1), (2, 1), (1, 0)));
    // A key compared where it lies is read through `copy_out`, and so is recorded as reads.
    sim.forget_log();
    assert_eq!(sim.compare(0, 4, &[0, 1, 2, 3]), Ok(std::cmp::Ordering::Equal));
    assert_eq!(sim.asked(Call::CopyOut), (1, 0));
}

#[test]
fn what_a_sync_covered_is_kept_apart_from_what_was_written_since() {
    let mut sim = sixteen();
    let synced = sim.bytes().to_vec();
    sim.write(0, &[0xff; 4]).expect("it is written");
    sim.grow(20).expect("it grows");
    assert_eq!(sim.synced(), synced);
    assert_eq!(sim.bytes().len(), 20);
    sim.sync().expect("it syncs");
    assert_eq!(sim.synced(), sim.bytes());
    assert!(Sim::new().synced().is_empty());
}

#[test]
fn a_refused_call_has_done_nothing_and_says_why() {
    let mut sim = sixteen();
    let before = (sim.bytes().to_vec(), sim.synced().to_vec());
    for call in [Call::CopyOut, Call::Write, Call::Grow, Call::Sync, Call::Write] {
        sim.refuse_next(call);
    }
    let mut into = [0xa5; 4];
    assert_eq!(sim.copy_out(0, &mut into), Err(Fault::Io(EIO)));
    assert_eq!(into, [0xa5; 4], "a refused read fills nothing");
    assert_eq!(sim.write(0, &[9; 4]), Err(Fault::Io(EIO)));
    assert_eq!(sim.grow(64), Err(Fault::Full));
    assert_eq!(sim.sync(), Err(Fault::Io(EIO)));
    assert_eq!(sim.write(8, &[9; 4]), Err(Fault::Io(EIO)), "asked twice, the next two are refused");
    assert_eq!((sim.bytes().to_vec(), sim.synced().to_vec()), before);
    // Each was refused once: the same calls are done now.
    assert_eq!(sim.copy_out(0, &mut into), Ok(()));
    assert_eq!(sim.write(0, &[9; 4]), Ok(()));
    assert_eq!(sim.grow(64), Ok(()));
    assert_eq!(sim.sync(), Ok(()));
    // A call that is at fault says its own fault, whether or not it was to be refused as well.
    sim.refuse_next(Call::Write);
    assert_eq!(sim.write(64, &[1]), Err(Fault::PastTheEnd { at: 64, len: 1, file: 64 }));
    assert_eq!(sim.write(0, &[1]), Ok(()), "the refusal asked for was spent on the call at fault");
}

/// The same calls made of a file that refuses from a seed: what each came to.
fn run(refusing: Refusing) -> (Vec<Result<(), Fault>>, Sim) {
    let mut sim = Sim::refusing(refusing);
    let mut came = Vec::new();
    for round in 0..200_u64 {
        came.push(sim.grow(sim.len() + 8));
        let at = sim.len().saturating_sub(8);
        came.push(sim.write(at, &[round as u8; 4]));
        came.push(sim.copy_out(at, &mut [0; 4]));
        came.push(sim.sync());
    }
    (came, sim)
}

#[test]
fn refusals_come_from_the_seed_and_the_same_seed_gives_the_same_ones() {
    let (first, sim) = run(Refusing::every_call(7, 5));
    let (again, _) = run(Refusing::every_call(7, 5));
    let (other, _) = run(Refusing::every_call(8, 5));
    assert_eq!(first, again);
    assert_ne!(first, other);
    // About one call in five of each kind, and none of a kind that is never to be.
    for call in [Call::CopyOut, Call::Write, Call::Grow, Call::Sync] {
        let (asked, refused) = sim.asked(call);
        assert_eq!(asked, 200);
        assert!((15..=70).contains(&refused), "{refused} of 200 {call:?} refused");
    }
    let (_, only_writes) = run(Refusing { seed: 7, write: 2, ..Refusing::default() });
    assert_eq!(only_writes.asked(Call::Sync).1, 0);
    assert_eq!(only_writes.asked(Call::Grow).1, 0);
    assert!(only_writes.asked(Call::Write).1 > 50);
    // Told to refuse no more, it refuses nothing that is not at fault.
    let (_, mut sim) = run(Refusing::every_call(3, 2));
    sim.refuse_no_more();
    sim.forget_log();
    for _ in 0..50 {
        assert_eq!(sim.grow(sim.len() + 1), Ok(()));
        assert_eq!(sim.sync(), Ok(()));
    }
}

#[test]
fn a_file_too_long_for_memory_is_a_system_with_no_room() {
    let mut sim = sixteen();
    assert_eq!(sim.grow(u64::MAX), Err(Fault::Full));
    assert_eq!(sim.len(), 16);
}

/// A system that breaks the contract in one way, so that the check of the contract is seen to find it.
struct Wrong {
    sim: Sim,
    how: How,
}

#[derive(Clone, Copy)]
enum How {
    /// A write leaves its last byte unwritten.
    DropsAByte,
    /// A read past the end is cut to what there is, and not refused.
    ReadsShort,
    /// A grown file is not zero where it grew.
    GrowsDirty,
    /// A refused read has filled its buffer first.
    FillsThenRefuses,
    /// A punch leaves its last byte as it was.
    PunchesShort,
    /// A cut says it was done and leaves the file as long as it was.
    CutsNothing,
}

impl File for Wrong {
    fn len(&self) -> u64 {
        self.sim.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        match (self.how, Fault::past_the_end(at, into.len(), self.len())) {
            (How::ReadsShort, Some(_)) => {
                into.fill(0);
                Ok(())
            }
            (How::FillsThenRefuses, Some(fault)) => {
                into.fill(0);
                Err(fault)
            }
            _ => self.sim.copy_out(at, into),
        }
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        match self.how {
            How::DropsAByte if bytes.len() > 1 && Fault::past_the_end(at, bytes.len(), self.len()).is_none() => {
                self.sim.write(at, &bytes[..bytes.len() - 1])
            }
            _ => self.sim.write(at, bytes),
        }
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        let was = self.sim.len();
        self.sim.grow(len)?;
        if matches!(self.how, How::GrowsDirty) && len > was {
            self.sim.write(was, &[1])?;
        }
        Ok(())
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        match self.how {
            How::PunchesShort if len > 1 && at + len <= self.len() => self.sim.punch(at, len - 1),
            _ => self.sim.punch(at, len),
        }
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        match self.how {
            How::CutsNothing if len <= self.len() => Ok(()),
            _ => self.sim.cut(len),
        }
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.sim.sync()
    }
}

#[test]
fn the_check_of_the_contract_finds_a_system_that_breaks_it() {
    for how in
        [How::DropsAByte, How::ReadsShort, How::GrowsDirty, How::FillsThenRefuses, How::PunchesShort, How::CutsNothing]
    {
        let found = (1..=20).any(|seed| {
            let wrong = Wrong { sim: Sim::new(), how };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| contract::holds_for(wrong, seed, 300))).is_err()
        });
        assert!(found, "a system that breaks the contract passed the check of it");
    }
}

#[test]
fn one_call_is_refused_by_how_many_come_before_it_whatever_kind_it_is() {
    let mut sim = sixteen();
    sim.refuse_after(Some(2));
    assert_eq!(sim.copy_out(0, &mut [0; 2]), Ok(()));
    assert_eq!(sim.write(0, &[1]), Ok(()));
    assert!(sim.is_to_refuse());
    assert_eq!(sim.sync(), Err(Fault::Io(EIO)));
    assert!(!sim.is_to_refuse());
    assert_eq!(sim.sync(), Ok(()));
    // Taken back before it comes, nothing is refused.
    sim.refuse_after(Some(0));
    sim.refuse_after(None);
    assert_eq!(sim.grow(32), Ok(()));
}

/// A punch and a cut are recorded as asked. A refused cut has done nothing; a refused punch has zeroed some of its
/// sectors and left the rest, and across seeds some of each.
#[test]
fn a_refused_cut_does_nothing_and_a_refused_punch_zeroes_some_of_its_sectors() {
    let mut sim = Sim::new();
    sim.grow(8 * SECTOR as u64).expect("it grows");
    sim.write(0, &[7; 8 * SECTOR]).expect("it is written");
    sim.forget_log();
    sim.refuse_next(Call::Cut);
    assert_eq!(sim.cut(SECTOR as u64), Err(Fault::Io(EIO)));
    assert_eq!(sim.len(), 8 * SECTOR as u64);
    assert_eq!(
        sim.cut(9 * SECTOR as u64),
        Err(Fault::PastTheEnd { at: 9 * SECTOR as u64, len: 0, file: 8 * SECTOR as u64 })
    );
    assert_eq!(
        sim.punch(4 * SECTOR as u64, 5 * SECTOR as u64),
        Err(Fault::PastTheEnd { at: 4 * SECTOR as u64, len: 5 * SECTOR as u64, file: 8 * SECTOR as u64 })
    );
    assert_eq!(sim.bytes(), &[7; 8 * SECTOR][..], "a punch past the end does nothing");
    let log: Vec<_> = sim.log().into_iter().map(|(asked, _)| asked).collect();
    assert_eq!(log[0], Asked::Cut { len: SECTOR as u64 });
    assert_eq!(log[2], Asked::Punch { at: 4 * SECTOR as u64, len: 5 * SECTOR as u64 });
    assert_eq!(sim.asked(Call::Cut), (2, 2));
    let (mut zeroed, mut kept) = (false, false);
    for seed in 0..16 {
        let mut sim = Sim::new();
        sim.grow(8 * SECTOR as u64).expect("it grows");
        sim.write(0, &[7; 8 * SECTOR]).expect("it is written");
        sim.draw_from(seed);
        sim.refuse_next(Call::Punch);
        assert_eq!(sim.punch(0, 8 * SECTOR as u64), Err(Fault::Io(EIO)));
        for sector in sim.bytes().chunks(SECTOR) {
            assert!(sector == [0; SECTOR] || sector == [7; SECTOR], "a sector is zeroed whole or left");
            zeroed |= sector == [0; SECTOR];
            kept |= sector == [7; SECTOR];
        }
    }
    assert!(zeroed && kept);
}
