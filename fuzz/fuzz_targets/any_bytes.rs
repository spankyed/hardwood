//! Any bytes, given to everything that reads a file.
//!
//! What is held, and how bytes are made to get past a checksum, is said where the code is:
//! `hardwood_checks::bytes`. Run with a limit on any one allocation, which is the part of the claim that only
//! the fuzzer's allocator can hold:
//!
//! ```text
//! cargo +nightly fuzz run any_bytes -- -malloc_limit_mb=16 -max_len=65600
//! ```
#![no_main]

use libfuzzer_sys::fuzz_target;

// holds: file.any-bytes-safe
fuzz_target!(|data: &[u8]| hardwood_checks::bytes::any_bytes(data));
