//! Readings: what a thing costs on a machine, written down with the conditions it was read under.
//!
//! A speed is not a claim a test can hold: it moves with the machine. So a claim about one needs a record, a file in
//! `records/` named for the claim, that says what was read, how, on what, at which commit and under what load
//! (`docs/repository.md`). The `hardwood-measure` program takes a reading and writes its record.
//!
//! Nothing here is timed under `cargo test`. The tests are of the arithmetic and of what a record looks like.
//!
//! A reading taken on a loaded machine is not worth keeping, so the program refuses to write a record unless the
//! machine is [quiet](conditions::Conditions::quiet), and every record carries the load it was read under.

pub mod conditions;
#[cfg(unix)]
pub mod door;
#[cfg(unix)]
pub mod elmdb_v2;
pub mod heap;
pub mod layout;
#[cfg(unix)]
pub mod lmdb;
pub mod record;
pub mod timing;
pub mod trace;
