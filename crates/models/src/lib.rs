//! The kernel's protocols as models small enough to visit every state of.
//!
//! A protocol is written here before the code that implements it: commit, checkpoint and recovery with a writer
//! dying at every step, the rule for reusing a page, what a stamp covers. A model names its states and the actions
//! between them and says what must hold; [`explore`] visits every state it can reach and gives the shortest way to
//! one where that fails.
//!
//! A test that holds a claim of `xtask/src/claims.rs` says so with a `// holds: <claim>` line above it, which is
//! how the claim comes to have a model (`docs/repository.md`).

pub mod explore;
