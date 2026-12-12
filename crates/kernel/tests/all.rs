//! The kernel crate's integration tests, one binary for them all: each file is a module, under the name and
//! at the path it had as a binary of its own, and each helper the files share is a module once, here. A file
//! under `tests/` that is in neither this list nor a `[[test]]` of the crate's own fails `cargo xtask check`.
//!
//! Built once, the kernel each of them is generic over is compiled once, where it was once a file: a mutant's
//! rebuild went from 345 s to 95 s on the runner the nightly's mutants run on.

#[path = "abandoned.rs"]
mod abandoned;
#[path = "account.rs"]
mod account;
#[path = "appends.rs"]
mod appends;
#[path = "attached.rs"]
mod attached;
#[path = "begun.rs"]
mod begun;
#[path = "between/mod.rs"]
mod between;
#[path = "by_parts.rs"]
mod by_parts;
#[path = "by_rows.rs"]
mod by_rows;
#[path = "chain/mod.rs"]
mod chain;
#[path = "changed.rs"]
mod changed;
#[path = "checkpoint.rs"]
mod checkpoint;
#[path = "commit.rs"]
mod commit;
#[path = "cursors.rs"]
mod cursors;
#[path = "epochs.rs"]
mod epochs;
// What a follow looked at is a count a build with checks keeps (`Db::costs`), which every case of it reads.
#[cfg(debug_assertions)]
#[path = "followed.rs"]
mod followed;
#[path = "gate2.rs"]
mod gate2;
#[path = "giving.rs"]
mod giving;
#[path = "group_sync.rs"]
mod group_sync;
#[path = "held.rs"]
mod held;
#[path = "hidden.rs"]
mod hidden;
#[path = "hooked/mod.rs"]
mod hooked;
#[path = "in_place.rs"]
mod in_place;
#[path = "joined.rs"]
mod joined;
#[path = "journal.rs"]
mod journal;
#[path = "laid.rs"]
mod laid;
#[path = "large.rs"]
mod large;
#[path = "leases.rs"]
mod leases;
#[path = "left.rs"]
mod left;
#[path = "lent.rs"]
mod lent;
#[path = "links.rs"]
mod links;
#[path = "listing.rs"]
mod listing;
#[path = "lockfile.rs"]
mod lockfile;
#[path = "long.rs"]
mod long;
#[path = "lost.rs"]
mod lost;
#[path = "maintainer.rs"]
mod maintainer;
#[path = "many.rs"]
mod many;
#[path = "membership.rs"]
mod membership;
#[path = "mends.rs"]
mod mends;
#[path = "moved.rs"]
mod moved;
#[path = "no_sync.rs"]
mod no_sync;
#[path = "one_sync.rs"]
mod one_sync;
#[path = "pages.rs"]
mod pages;
#[path = "plants.rs"]
mod plants;
#[path = "readers.rs"]
mod readers;
#[path = "recover.rs"]
mod recover;
#[path = "replay.rs"]
mod replay;
#[path = "restore_sizes.rs"]
mod restore_sizes;
#[path = "restored.rs"]
mod restored;
#[path = "restores.rs"]
mod restores;
#[path = "runs.rs"]
mod runs;
#[path = "shared.rs"]
mod shared;
#[path = "space.rs"]
mod space;
#[path = "spills.rs"]
mod spills;
#[path = "stays.rs"]
mod stays;
#[path = "store.rs"]
mod store;
#[path = "sync.rs"]
mod sync;
#[path = "tracked.rs"]
mod tracked;
#[path = "tree.rs"]
mod tree;
#[path = "unlocked.rs"]
mod unlocked;
#[path = "unwinds.rs"]
mod unwinds;
#[path = "vouched.rs"]
mod vouched;
#[path = "walked.rs"]
mod walked;
#[path = "whole.rs"]
mod whole;
