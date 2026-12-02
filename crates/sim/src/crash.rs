//! What a crash leaves of a file.
//!
//! A system promises that what a sync covered is on the medium. Of what was written after, it promises nothing:
//! a crash may keep any of it, in any order, so long as each sector is whole as one write or another left it.
//! The file's length is as the last sync left it or as any grow since made it. [`every`] gives each file a crash
//! can leave, where they are few enough to give, and [`drawn`] gives one of them from a seed where they are not.
//!
//! A sector written more than once since a sync can be left as any of those writes left it, not only the last:
//! a later write of the same sector may be the one the system had not yet sent when the power went.

use crate::Sim;

/// How many files a crash can leave of `file`, if that is no more than `limit`.
///
/// # Panics
///
/// If the file was not told to [keep crashes](Sim::keep_crashes): it would answer as if nothing were unsynced.
#[must_use]
pub fn how_many(file: &Sim, limit: usize) -> Option<usize> {
    assert!(file.keeps_crashes(), "a crash is asked of a file that does not keep what one may leave");
    let (_, ways) = file.ways();
    ways.iter().try_fold(file.lengths(), |many, ways| many.checked_mul(*ways).filter(|many| *many <= limit))
}

/// Every file a crash can leave of `file`, if there are no more than `limit` of them: those as long as each
/// length it has had since its last sync, each sector written since as the medium had it or as each write since
/// left it.
#[must_use]
pub fn every(file: &Sim, limit: usize) -> Option<Vec<Vec<u8>>> {
    let many = how_many(file, limit)?;
    let (_, ways) = file.ways();
    let mut files = Vec::with_capacity(many);
    for mut which in 0..many {
        let length = which % file.lengths();
        which /= file.lengths();
        let versions: Vec<usize> = ways
            .iter()
            .map(|ways| {
                let version = which % ways;
                which /= ways;
                version
            })
            .collect();
        files.push(file.after_a_crash(length, &versions));
    }
    Some(files)
}

/// One file a crash can leave of `file`, drawn from `seed`.
///
/// # Panics
///
/// As [`how_many`].
#[must_use]
pub fn drawn(file: &Sim, seed: u64) -> Vec<u8> {
    assert!(file.keeps_crashes(), "a crash is asked of a file that does not keep what one may leave");
    let mut drawn = seed;
    let mut below = |bound: usize| {
        // splitmix64, as everywhere here.
        drawn = drawn.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = drawn;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((mixed ^ (mixed >> 31)) % bound as u64) as usize
    };
    let length = below(file.lengths());
    let (_, ways) = file.ways();
    let versions: Vec<usize> = ways.iter().map(|ways| below(*ways)).collect();
    file.after_a_crash(length, &versions)
}
