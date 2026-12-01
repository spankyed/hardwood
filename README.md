# hardwood

A storage kernel in Rust, in LMDB's lineage: a copy-on-write B+tree read in place through a map, one writer at a
time, many processes on one set of files. It adds what LMDB's interface cannot give: a commit journal as the point
of durability, trees that carry counts, summaries and the commit that last changed each page, reads that record what
they touched, and values of any size read in place.

It is built alone, first for [elmdb](https://github.com/spankyed/elmdb), which moves onto it as its v3, and is meant
to serve projects that are not elmdb.

**It is built in stages, and stores nothing yet that outlives the process.** What is built is the tree and its page store, on a
simulated file, with the root of the database held in memory: the file it writes to is in memory too, and nothing reads one
back. Nothing can open a database from a file: that is the
commit journal, checkpoints and recovery, which are stage 2, and the door (`Db::open`) comes with them.
[docs/plan.md](docs/plan.md) says which stage is in progress and what closes it, and
[docs/claims.md](docs/claims.md) says what holds each claim so far.

What is here:

- `crates/format`: every on-disk layout, and the two hash functions, BLAKE3 cut to 128 bits and CRC32C.
- `crates/kernel`: the tree over a page store, with named trees, counts and summaries, savepoints and free space,
  as a machine over a narrow seam to the system. It sees no system: no file, clock, thread or randomness.
- `crates/reference`: the same contract as the simplest program that meets it, an ordered map for each tree.
- `crates/sim`: a file in memory that records what was asked of it and refuses calls from a seed.
- `crates/checks`: the kernel held to the reference and to LMDB on operations drawn from a seed, its file walked
  without it, every layout held to bytes written by hand, and the hashes held to their official vectors. Each was
  written by someone other than the code's author.
- `fuzz/`: any bytes given to everything that reads a file.
- `crates/models`: every protocol of the design as a model, checked in every state it can reach, for what must
  never happen and for what must come to pass.
- `crates/probes`: what the design assumes of Linux, macOS and Windows, as tests run on each.
- `crates/measure`: the readings, LMDB as elmdb uses it among them, that the kernel is to be measured against.

| Read | For |
| --- | --- |
| [docs/design.md](docs/design.md) | What the kernel is |
| [docs/plan.md](docs/plan.md) | The stages, what closes each, what is open, what was decided against |
| [docs/claims.md](docs/claims.md) | Everything the design claims, and what holds each so far |
| [docs/elmdb.md](docs/elmdb.md) | What elmdb needs of it, and how elmdb moves onto it |
| [docs/repository.md](docs/repository.md) | Why the repository is shaped as it is |

```bash
cargo xtask check
```

runs everything CI runs.

```bash
cargo xtask gate <stage>
```

says what a stage's gate still needs.

It is not file-compatible with LMDB, and it is not a server or a SQL engine.

Licensed under either of [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
