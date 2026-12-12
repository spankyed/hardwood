//! The checks crate's integration tests, one binary for them all: each file is a module, under the name and
//! at the path it had as a binary of its own, and each helper the files share is a module once, here. A file
//! under `tests/` that is in neither this list nor a `[[test]]` of the crate's own fails `cargo xtask check`.
//!
//! Built once, the kernel each of them is generic over is compiled once, where it was once a file: a mutant's
//! rebuild went from 345 s to 95 s on the runner the nightly's mutants run on.

#[path = "appends.rs"]
mod appends;
#[path = "attached.rs"]
mod attached;
#[path = "bytes.rs"]
mod bytes;
#[path = "counted/mod.rs"]
mod counted;
#[path = "crash.rs"]
mod crash;
#[path = "damage.rs"]
mod damage;
#[path = "expired.rs"]
mod expired;
#[path = "feed.rs"]
mod feed;
#[path = "format.rs"]
mod format;
#[path = "golden.rs"]
mod golden;
#[path = "group_sync.rs"]
mod group_sync;
#[path = "harness.rs"]
mod harness;
#[path = "hashes.rs"]
mod hashes;
#[path = "journal.rs"]
mod journal;
#[path = "kernel.rs"]
mod kernel;
#[path = "laid.rs"]
mod laid;
#[path = "leases.rs"]
mod leases;
#[path = "links.rs"]
mod links;
#[path = "listing.rs"]
mod listing;
#[path = "lmdb.rs"]
mod lmdb;
#[path = "measured.rs"]
mod measured;
#[path = "opening.rs"]
mod opening;
#[path = "owed.rs"]
mod owed;
#[path = "panics.rs"]
mod panics;
#[path = "readers.rs"]
mod readers;
#[path = "rounds.rs"]
mod rounds;
#[path = "segments.rs"]
mod segments;
#[path = "session.rs"]
mod session;
#[path = "slots.rs"]
mod slots;
#[path = "snapshots.rs"]
mod snapshots;
#[path = "spills.rs"]
mod spills;
#[path = "staged.rs"]
mod staged;
#[path = "starting.rs"]
mod starting;
#[path = "tracked.rs"]
mod tracked;
#[path = "units.rs"]
mod units;
#[path = "watched/mod.rs"]
mod watched;
#[path = "written.rs"]
mod written;
