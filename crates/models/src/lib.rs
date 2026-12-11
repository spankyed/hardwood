//! The kernel's protocols as models small enough to visit every state of.
//!
//! A protocol is written here before the code that implements it. A model names its states and the actions between
//! them and says what must hold; [`explore`] visits every state it can reach and gives the shortest way to one
//! where that fails.
//!
//! - [`folding`]: folding an index's delta into segments, with rows written and the index built again meanwhile.
//! - [`giving`]: giving space back to the system, with commits and fills going on.
//! - [`held`]: durability with a write held open: a sync beside it, then its commit or its abort.
//! - [`idle`]: a writer that goes idle vouching for what it synced, once, with syncs and writes beside it.
//! - [`journal`]: commit, durability, checkpoint and recovery, with a process dying or the power going at any step.
//! - [`staging`]: a staged value's extents under replay and under a fall back.
//! - [`linking`]: leases and links in a session that goes on, with a writer dying at any step.
//! - [`space_log`]: what a commit says of the space as a chain of pages, followed and recovered.
//! - [`session`]: which process recovers at open and which joins, under two locks.
//! - [`poison`]: recovery after a failed sync, with processes still attached.
//! - [`shared_store`]: a process's readers sharing one open page store, with the file written, grown, punched and cut
//!   under it, a page written wrong, and a recovery.
//! - [`feed`]: the journal as a feed, consumers with cursors, and a trim that keeps it for them up to a cap.
//! - [`failed_sync`]: what a sync that fails leaves unwritten, and how nothing is acknowledged on it.
//! - [`publish`]: how a commit is published in the lock file, with its writer dying at any step.
//! - [`reclaim`]: when a page may be reused, under readers, leases, the checkpoint and retained roots.
//! - [`stands`]: which of the journal's checkpoint records a recovery may start from.
//! - [`stamps`]: what `changed_since` may conclude from a stamp.
//! - [`tracked`]: what a tracked read records, against what a commit says it changed.
//! - [`mod@unit`]: a unit held across calls, read at a snapshot and checked as it becomes a write.
//! - [`vouch`]: whose sync says a commit is durable, and a stretch no living process can vouch for.
//!
//! A model is in three parts ([`explore::Parted`]): what the system holds, what the checks keep to judge it by,
//! and how much of a run's bounds is spent. A step of the protocol is given the first alone.
//!
//! Each rule a model depends on is a field of its `Protocol`, and a test runs the model without it to show the
//! rule is needed. A test that holds a claim of `xtask/src/claims.rs` says so with a `// holds: <claim>` line above
//! it, which is how the claim comes to have a model (`docs/repository.md`).

pub mod epochs;
pub mod explore;
pub mod failed_sync;
pub mod feed;
pub mod folding;
pub mod giving;
pub mod group_sync;
pub mod held;
pub mod idle;
pub mod journal;
pub mod linking;
pub mod membership;
pub mod pages;
pub mod poison;
pub mod progress;
pub mod publish;
pub mod read_only;
pub mod reclaim;
pub mod room;
pub mod session;
pub mod shared_store;
pub mod space_log;
pub mod staging;
pub mod stamps;
pub mod stands;
pub mod tracked;
pub mod unit;
pub mod vouch;
