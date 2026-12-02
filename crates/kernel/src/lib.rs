//! The storage kernel: a machine that has memory and nothing else.
//!
//! It cannot open a file, read a clock, start a thread or draw a random number, because it is compiled against
//! none of them. What it needs of a system it asks through [`system`], which the real system and the simulated
//! one both answer, so every run of it can be made again from a seed.
//!
//! So far it is that seam, a commit by any process ([`commit`]), the journal over it ([`journal`]), the lock file's memory ([`lockfile`]), the page store over it ([`store`]), which of its pages are free ([`space`]), the tree
//! over both ([`tree`]), and the two functions it tells bytes apart by ([`hash`], which is `format`'s). `docs/plan.md` has what each stage adds.

#![no_std]

extern crate alloc;

pub mod commit;
pub mod journal;
pub mod lockfile;
pub mod readers;
pub mod space;
pub mod store;
pub mod system;
pub mod tracked;
pub mod tree;

pub use hardwood_format::hash;
