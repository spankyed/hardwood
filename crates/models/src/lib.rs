//! The kernel's protocols as models small enough to visit every state of.
//!
//! A protocol is written here before the code that implements it. A model names its states and the actions between
//! them and says what must hold; [`explore`] visits every state it can reach and gives the shortest way to one
//! where that fails.
//!
//! - [`commit`]: commit, durability, checkpoint and recovery, with a process dying or the power going at any step.
//! - [`checkpoint`]: two checkpointers installing a meta at once.
//! - [`reclaim`]: when a page may be reused, under readers, leases, the checkpoint and retained roots.
//! - [`stamps`]: what `changed_since` may conclude from a stamp.
//! - [`extents`]: a big value's reserved extents under replay.
//!
//! Each rule a model depends on is a field of its `Protocol`, and a test runs the model without it to show the
//! rule is needed. A test that holds a claim of `xtask/src/claims.rs` says so with a `// holds: <claim>` line above
//! it, which is how the claim comes to have a model (`docs/repository.md`).

pub mod checkpoint;
pub mod commit;
pub mod explore;
pub mod extents;
pub mod reclaim;
pub mod stamps;
