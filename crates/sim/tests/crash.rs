//! The simulated file's crashes and failed syncs, held to what a system promises and no more.

use hardwood_kernel::system::File;
use hardwood_sim::{SECTOR, Sim, Syncing, crash};

const LIMIT: usize = 1 << 16;

fn grown(len: usize) -> Sim {
    let mut file = Sim::new();
    file.keep_crashes();
    file.grow(len as u64).expect("it grows");
    file.sync().expect("it syncs");
    file
}

#[test]
fn a_file_with_nothing_unsynced_is_left_as_it_was_synced() {
    let mut file = grown(4 * SECTOR);
    file.write(10, b"kept").expect("written");
    file.sync().expect("synced");
    let every = crash::every(&file, LIMIT).expect("one");
    assert_eq!(every, vec![file.synced().to_vec()]);
    assert_eq!(&every[0][10..14], b"kept");
}

/// Two sectors written since the sync: each is left as the medium had it or as written, the four together.
#[test]
fn sectors_written_since_a_sync_are_left_each_either_way() {
    let mut file = grown(4 * SECTOR);
    file.write(0, b"first").expect("written");
    file.write(2 * SECTOR as u64, b"second").expect("written");
    let every = crash::every(&file, LIMIT).expect("four");
    assert_eq!(every.len(), 4);
    let seen: Vec<(bool, bool)> =
        every.iter().map(|bytes| (&bytes[..5] == b"first", &bytes[1024..1030] == b"second")).collect();
    for both in [(false, false), (true, false), (false, true), (true, true)] {
        assert!(seen.contains(&both), "{both:?} is not among {seen:?}");
    }
}

/// A sector written twice is left as the medium had it, as the first write left it, or as the second did; and a
/// sector is whole as one of those, never part of one and part of another.
#[test]
fn a_sector_written_twice_is_left_as_any_one_write_left_it_and_whole() {
    let mut file = grown(SECTOR);
    file.write(0, &[1; SECTOR]).expect("written");
    file.write(0, &[2; SECTOR]).expect("written");
    let every = crash::every(&file, LIMIT).expect("three");
    assert_eq!(every, vec![vec![0; SECTOR], vec![1; SECTOR], vec![2; SECTOR]]);
}

/// One write across a sector's edge is two sectors, each kept or not apart: the write is torn at the edge.
#[test]
fn a_write_across_two_sectors_can_be_torn_at_the_edge() {
    let mut file = grown(2 * SECTOR);
    file.write(SECTOR as u64 - 2, &[7; 4]).expect("written");
    let every = crash::every(&file, LIMIT).expect("four");
    let torn = every.iter().any(|bytes| bytes[SECTOR - 1] == 7 && bytes[SECTOR] == 0);
    let other = every.iter().any(|bytes| bytes[SECTOR - 1] == 0 && bytes[SECTOR] == 7);
    assert!(torn && other, "the two halves are not kept apart");
}

/// A record appended by one write that spans sectors can be left with its first sector new and its second old,
/// or the other way round: a torn record, which a reader of the journal must take as not whole.
#[test]
fn one_write_over_several_sectors_can_be_left_with_any_of_them_and_not_the_rest() {
    let mut file = grown(3 * SECTOR);
    let record: Vec<u8> = (0..2 * SECTOR + 100).map(|at| (at % 251) as u8 + 1).collect();
    file.write(200, &record).expect("written");
    let every = crash::every(&file, LIMIT).expect("eight");
    assert_eq!(every.len(), 8, "three sectors, each kept or not");
    let kept =
        |bytes: &Vec<u8>, sector: usize| bytes[sector * SECTOR..(sector + 1) * SECTOR].iter().any(|byte| *byte != 0);
    for pattern in 0..8_usize {
        let wanted = [pattern & 1 != 0, pattern & 2 != 0, pattern & 4 != 0];
        assert!(
            every.iter().any(|bytes| (0..3).map(|sector| kept(bytes, sector)).eq(wanted)),
            "no crash keeps exactly the sectors {wanted:?}"
        );
    }
}

/// A grow not synced may be kept or not; what was written in it only where it is.
#[test]
fn a_grow_since_the_sync_may_be_lost_with_what_was_written_in_it() {
    let mut file = grown(SECTOR);
    file.grow(3 * SECTOR as u64).expect("grows");
    file.write(2 * SECTOR as u64, b"late").expect("written");
    let every = crash::every(&file, LIMIT).expect("some");
    let lengths: Vec<usize> = every.iter().map(Vec::len).collect();
    assert!(lengths.contains(&SECTOR) && lengths.contains(&(3 * SECTOR)), "{lengths:?}");
    assert!(
        every.iter().all(|bytes| bytes.len() == SECTOR || bytes[1024..1028] == *b"late" || bytes[1024..1028] == [0; 4])
    );
}

/// What a drawn crash gives is one of what every crash gives, and the same for the same seed.
#[test]
fn a_crash_drawn_from_a_seed_is_one_that_can_happen() {
    let mut file = grown(8 * SECTOR);
    for (at, byte) in [(0, 1), (700, 2), (1500, 3), (3000, 4), (700, 5)] {
        file.write(at, &[byte; 40]).expect("written");
    }
    let every = crash::every(&file, LIMIT).expect("some");
    for seed in 0..200 {
        let one = crash::drawn(&file, seed);
        assert!(every.contains(&one), "seed {seed} gave a file no crash leaves");
        assert_eq!(one, crash::drawn(&file, seed));
    }
    assert!(crash::how_many(&file, 3).is_none());
}

/// Linux: a sync that fails writes some of what was dirty and marks the rest clean. The next sync succeeds and
/// does not write it, and it is read back as written until the system lets it go.
#[test]
fn a_failed_sync_as_linux_has_it_loses_what_it_marked_clean() {
    let mut lost_one = false;
    for seed in 0..64 {
        let mut file = grown(8 * SECTOR);
        file.sync_as(Syncing::AsLinux);
        for sector in 0..8 {
            file.write((sector * SECTOR) as u64, &[9; 8]).expect("written");
        }
        file.refuse(hardwood_sim::Refusing { seed, sync: 1, ..Default::default() });
        assert!(file.sync().is_err(), "the sync fails");
        file.refuse_no_more();
        file.sync().expect("the next sync succeeds");
        assert!(file.bytes().chunks(SECTOR).all(|sector| sector[..8] == [9; 8]), "read back as written");
        // Nothing is left unsynced, so every crash leaves what is on the medium: some sectors never written.
        let after = crash::every(&file, LIMIT).expect("one");
        assert_eq!(after, vec![file.synced().to_vec()]);
        let missing = file.synced().chunks(SECTOR).filter(|sector| sector[..8] != [9; 8]).count();
        lost_one |= missing > 0;
        file.evict();
        assert_eq!(file.bytes(), file.synced(), "once let go, what is read is what the medium has");
    }
    assert!(lost_one, "no seed lost a sector");
}

/// A sync that lies writes nothing, and every crash may still lose all of it.
#[test]
fn a_sync_that_lies_leaves_everything_to_be_lost() {
    let mut file = grown(2 * SECTOR);
    file.sync_as(Syncing::Lies);
    file.write(0, b"said to be safe").expect("written");
    file.sync().expect("it says so");
    let every = crash::every(&file, LIMIT).expect("two");
    assert!(every.iter().any(|bytes| bytes[..4] == [0; 4]), "nothing was lost");
}

/// A crash is not asked of a file that kept nothing for one.
#[test]
#[should_panic(expected = "does not keep")]
fn a_crash_of_a_file_that_keeps_none_is_refused() {
    let mut file = Sim::new();
    file.grow(SECTOR as u64).expect("grows");
    file.write(0, b"x").expect("written");
    let _ = crash::every(&file, LIMIT);
}

/// The file is still held to the seam's contract.
#[test]
fn the_crashing_file_keeps_the_contract() {
    for seed in 0..50 {
        let mut file = Sim::new();
        file.keep_crashes();
        hardwood_sim::contract::holds_for(file, seed, 300);
    }
}

/// A cut since the sync may be undone by a crash: the file is left as long as it was, with what it had there, or as
/// short as the cut made it. Synced, the cut is kept.
#[test]
fn a_cut_since_the_sync_may_be_undone_with_what_was_past_it() {
    let mut file = grown(4 * SECTOR);
    file.write(3 * SECTOR as u64, b"tail").expect("written");
    file.sync().expect("it syncs");
    file.cut(SECTOR as u64).expect("it is cut");
    assert_eq!(file.len(), SECTOR as u64);
    let every = crash::every(&file, LIMIT).expect("some");
    let lengths: Vec<usize> = every.iter().map(Vec::len).collect();
    assert!(lengths.contains(&SECTOR) && lengths.contains(&(4 * SECTOR)), "{lengths:?}");
    assert!(every.iter().all(|bytes| bytes.len() == SECTOR || bytes[3 * SECTOR..3 * SECTOR + 4] == *b"tail"));
    file.sync().expect("it syncs");
    assert_eq!(file.synced().len(), SECTOR, "a cut synced is on the medium");
    assert_eq!(crash::every(&file, LIMIT).expect("one"), [vec![0; SECTOR]]);
}

/// A sector written since the sync and then cut away comes back with the length a crash may leave, as any of the
/// ways it was written; synced, nothing of it is put on the medium.
#[test]
fn a_sector_cut_away_before_its_sync_is_never_synced() {
    let mut file = grown(SECTOR);
    file.grow(3 * SECTOR as u64).expect("grows");
    file.write(2 * SECTOR as u64, b"late").expect("written");
    file.cut(SECTOR as u64).expect("it is cut");
    let every = crash::every(&file, LIMIT).expect("some");
    assert!(every.iter().any(|bytes| bytes.len() == 3 * SECTOR && bytes[2 * SECTOR..2 * SECTOR + 4] == *b"late"));
    file.sync().expect("it syncs");
    assert_eq!(file.synced(), &[0; SECTOR][..]);
}

/// A punch since the sync is a write of zeros to a crash: each sector it reaches is left as it was or zeroed, and a
/// sector it reaches in part keeps the rest of its bytes either way.
#[test]
fn a_punch_since_the_sync_leaves_each_sector_as_it_was_or_zeroed() {
    let mut file = grown(3 * SECTOR);
    file.write(0, &[7; 3 * SECTOR]).expect("written");
    file.sync().expect("it syncs");
    file.punch(SECTOR as u64 - 10, SECTOR as u64 + 20).expect("it is punched");
    let mut now = vec![7; 3 * SECTOR];
    now[SECTOR - 10..2 * SECTOR + 10].fill(0);
    assert_eq!(file.bytes(), &now[..]);
    let every = crash::every(&file, LIMIT).expect("some");
    assert_eq!(every.len(), 8, "three sectors, each either way");
    for bytes in &every {
        for sector in 0..3 {
            let (old, new) = (&[7; SECTOR][..], &now[sector * SECTOR..(sector + 1) * SECTOR]);
            let left = &bytes[sector * SECTOR..(sector + 1) * SECTOR];
            assert!(left == old || left == new, "sector {sector}");
        }
    }
    assert!(every.contains(&now) && every.contains(&vec![7; 3 * SECTOR]));
}
