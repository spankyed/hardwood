//! The storage kernel: a machine that has memory and nothing else.
//!
//! It cannot open a file, read a clock, start a thread or draw a random number, because it is compiled against
//! none of them. What it needs of a system it asks through [`system`], which the real system and the simulated
//! one both answer, so every run of it can be made again from a seed.
//!
//! So far it is that seam and the two functions it tells bytes apart by ([`hash`], which is `format`'s). `docs/plan.md` has what each
//! stage adds.

#![no_std]

pub mod system;

pub use hardwood_format::hash;
