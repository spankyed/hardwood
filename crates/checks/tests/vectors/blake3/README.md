# BLAKE3's official test vectors

`test_vectors.json` is `test_vectors/test_vectors.json` of <https://github.com/BLAKE3-team/BLAKE3>, as it is at
commit `3d2992d47ca48a023da9f20dd458d1dadc3ab895`, unchanged: 31,922 bytes, SHA-256
`dcb91ea8accc77e6d6e632af7cdc1a99a9f3ae78cf648da595c7d064db32f624`. That repository gives it under CC0 1.0 or
Apache 2.0, at the taker's choice.

It is data. `crates/checks/tests/hashes.rs` reads it and holds the kernel's BLAKE3 to it, and holds the file to
the size and the lengths said here.
