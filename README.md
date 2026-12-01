# hardwood

A storage kernel in Rust, in LMDB's lineage: a copy-on-write B+tree read in place through a map, one writer at a
time, many processes on one set of files. It adds what LMDB's interface cannot give: a commit journal as the point
of durability, trees that carry counts, summaries and the commit that last changed each page, reads that record what
they touched, and values of any size read in place.

It is built alone, first for [elmdb](https://github.com/spankyed/elmdb), which moves onto it as its v3, and is meant
to serve projects that are not elmdb.

**The kernel itself is not built yet.** Stage 0, measuring and modelling, is in progress. What is here: the design
and the plan; models of its protocols, each checked in every state it can reach (`crates/models`); tests of what it
assumes of Linux, macOS and Windows, run on each (`crates/probes`); and the programs that read LMDB as elmdb uses it,
for the kernel to be measured against (`crates/measure`). [docs/claims.md](docs/claims.md) says how much of stage 0
is held.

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
cargo xtask gate 0
```

says what stage 0's gate still needs.

It is not file-compatible with LMDB, and it is not a server or a SQL engine.

Licensed under either of [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
