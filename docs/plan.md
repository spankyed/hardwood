# Plan

The order of work, what closes each stage, what is still open, and what was decided against. [design.md](design.md)
is what is being built; [claims.md](claims.md) is each gate as the claims it needs held and what holds each so far.

## Where it stands

Stage 0 is in progress and nothing of the kernel is built. What exists is the repository itself: the ledger of
claims, the rules for what each crate may see, the explorer the protocol models will be written on, and one command
that checks all of it ([repository.md](repository.md)).

Nothing in the design has been benchmarked. Every speed claim is a consequence of the design, and stage 0 exists to
replace them with numbers.

The design has had one independent adversarial review and no implementation. That review found the first draft
unsound in six places: large commits, big values under replay, stamps under structural change, reissued sequence
numbers, index trees across a recovery, and the text tail as a read set. It also found one overclaim: that nothing
above elmdb's storage trait changes under v2. Each is fixed in the design. None of the fixes has been checked by a
model yet, and that is the first work of stage 0.

## Stages

The kernel is built in eight stages. No stage starts until the one before it has passed its gate, and a gate is a
check, not a judgement.

| Stage | Builds | Gate: what must hold before the next stage starts |
| --- | --- | --- |
| 0 · Measure and model | LMDB baselines; protocol models first; what the design assumes of each system, probed | Baselines recorded. Models of commit, recovery, reclamation and stamps pass |
| 1 · Tree and page store | Door, simulator, tree, savepoints, space | Matches a `BTreeMap` model and LMDB on random operations. Load-level fuzzer and mutation gate clean |
| 2 · Commit protocol | Journal, checkpoints, recovery, locks, wake | Every crash ordering opens to a durable prefix. `kill -9` at every commit step on three systems |
| 3 · Under v2, storage crate only | Adapter behind elmdb's `KvStore`; LMDB selectable | The whole v2 suite passes on both backends. Reads no slower, durable commits faster than LMDB |
| 4 · Inside v2 | Door through readers; journal as the feed | LMDB wrapper deleted. `changedSince` and cross-process wake work with no host polling |
| 5 · v3: trees reach the layers | Counts, tracked reads, rows, binary results | Paged, limited and unpaged answers agree bitwise. Tracked reads shown to miss nothing |
| 6 · v3: materialized indexes | Deltas, segments, optimistic units | Folded and unfolded answers agree bitwise. Heavy index writes leave the commit path |
| 7 · Ecosystem | Format spec, C ABI, buffer-pool page store | A second reader of the format passes the golden files |

Stage 3 is the first point where elmdb runs on the kernel, and LMDB stays the shipping backend until that gate
passes.

- **Stages 0 to 2 touch nothing in elmdb.** They are the kernel, its simulator and its models. v2's review fixes
  proceed in parallel.
- **Stage 3 is the decision point.** If its gate isn't met within a budget set at stage 0, elmdb stays on LMDB with
  v1's mechanisms, and libmdbx is the fallback to measure.
- **Stages 5 and 6 ship separately.** Stage 5 changes the file format once; stage 6 adds index kinds without changing
  primary data.
- **Each stage deletes something.** Stage 3 makes elmdb's durability scaffolding dead code, stage 4 removes it and
  the LMDB wrapper, stage 5 removes the invalidation tiers, stage 6 removes in-commit index maintenance.

## How a gate is passed

`cargo xtask gate <stage>` lists every claim that stage and the ones before it need held and nothing holds yet, and
fails while there is one. The claims are in `xtask/src/claims.rs`; what holds each is found in the tree, never
written down ([repository.md](repository.md)).

A gate is passed by the change that raises `working_on` in `xtask/src/claims.rs`. From then on `cargo xtask check`
fails if any claim of a passed stage loses what held it.

Not every gate is this repository's to hold. These parts are checks in elmdb's repository, and a stage is not passed
until they pass there:

- Stage 3: the whole v2 suite on both backends.
- Stage 4: the LMDB wrapper deleted; `changedSince` and cross-process wake with no host polling.
- Stage 5: paged, limited and unpaged answers agreeing bit for bit.
- Stage 6: folded and unfolded answers agreeing bit for bit; heavy index writes off the commit path; a maintenance
  commit never changing a query's answer.

From stage 1 on, mutation testing over the kernel is part of every gate: a surviving mutant is killed by a check or
listed with its reason.

## Stage 0

Three kinds of work, each a set of claims in [claims.md](claims.md):

- **Readings**, on this Mac and on Linux, of LMDB as elmdb v2 uses it: a small durable commit alone and from four
  processes; a streamed reply; an apack-state step; dropping a large index; a count over a range; a point read. Then
  the two that decide parts of the design: journal bytes per commit on a trace shaped like apack's production file,
  and the page size.
- **Models before code**: commit, checkpoint and recovery with a writer dying at every step; the reclamation rule
  with reader leases, checkpoints and retained roots; what a stamp covers under leaf removal and range delete; early
  lock release. Kimura and colleagues (SIGMOD 2013) show early lock release can return wrong results when a reader
  externalizes data that isn't durable yet. The output gate is the defence, and the API has to make a snapshot's
  sequence number visible for it to work.
- **Probes** of what the design assumes of each system: hole punching under a live mapping on macOS and Windows; on
  Windows, writing through a view, growing a reserved range without remapping, and how long `LockFileEx` takes to
  release after a death; that a file lock belongs to its open on each system; what `F_BARRIERFSYNC` costs.

Stage 0 also sets the budget stage 3 is held to.

## Open questions

Not claims yet: each needs a decision before it can be one.

- Tail-merge exactness: that BM25 statistics and vector recall are the same with a tail as without.
- How long a reader lease should be, and whether expiry should be opt-in at first.
- One commit across two databases. The journal makes a prepare phase possible; whether apack wants it or would
  rather keep run history in the same file is undecided.
- Whether apack-terminal's `apack-wal` crate, an immutable segmented log already in Rust, can be the journal's
  segment layer.
- Fallible allocation throughout, or abort on out-of-memory.
- Whether Electron's Crashpad pre-empts the fault handler on macOS. It can only be answered inside Electron, so its
  check will live with elmdb's Node binding.
- OPFS `flush` states no power-loss guarantee. This bounds what the buffer-pool page store of stage 7 can promise.
- The name. `lmdb-rust` signals the lineage, and the file format and the commit model are not LMDB's. A rename is
  cheapest before anything depends on it.

## Decisions made in this repository

| Decision | Why | What would walk it back |
| --- | --- | --- |
| Protocol models are Rust, visited by an explorer in this repository (`crates/models`), not TLA+ or P | A counterexample is a list of actions in the language the simulator is written in, so it can be replayed against the kernel as a test. Models run in `cargo test` with no second toolchain, and the explorer has no dependency | A property that needs fairness or liveness, which the explorer cannot state. Then that one model is written in TLA+ beside its Rust twin |
| The ledger is Rust (`xtask/src/claims.rs`), not a data file | The compiler checks its shape, and the tooling stays free of a parser and so of every dependency | Another tool needing to read it. `docs/claims.md` is the rendering for readers |
| What holds a claim is found in the tree, never declared | A declared status drifts; a found one cannot say more than is there | None foreseen |
| A crate appears at the stage that needs it | An empty crate states a shape nothing has tested | None foreseen |

## Decisions reversed from the earlier design

This plan supersedes parts of [elmdb-lmdb Rewrite Design](https://claude.ai/artifact/Wnk9qygzETexTdKTGyE54i) and answers three rejections recorded in elmdb's own docs. Each row says what changed and what would change it back.

| Earlier position | Now | Why | What would walk it back |
| --- | --- | --- | --- |
| No write-ahead log (rewrite design) | A commit journal is the durability point | The objection was to a log readers must consult, which breaks reading in place. This journal is never on the read path. It buys small durable commits, sync outside the lock, group commit across processes, and one record that serves recovery, watches, cursors and replication | Measured journal volume on apack's real workload exceeding what the data file would have written |
| "A log of batches beside LMDB" rejected: a replay must make the same ids, times and codes again, and still needs the pin and the restore (v1, `synced-commit.md`) | Journal records are key-level results, not batches | A replay re-makes nothing: ids and times are already in the keys and values. The pin and the restore are native to the kernel | None foreseen |
| "A log of writes" rejected: 8.2 GB of log for 142 MB of values (v1, `change-log.md`) | The journal is trimmed at each checkpoint, and an append is journaled as its new bytes | That figure was a log kept as history, of a streamed text rewritten whole on every chunk. Neither holds here | Consumers needing long retention; then cap it and fall back to stamps |
| Page checksums rejected: they miss a page left at its earlier valid content (v1) | Checksums and stamps are held by the parent | A page's own checksum can't see a stale page; its parent's record of it can | None foreseen |
| One sync per commit, a synced flag on metas, grouped as a mode (rewrite design) | One journal sync per group; the data file synced per checkpoint; `durable(seq)` replaces modes | The data file no longer needs a sync on the commit path | Journal reversal above |
| Recovery picks the newest meta whose root verifies and steps back on a later failure (rewrite design) | Checkpoint, verified delta, replay, all before the first read | The earlier rule could serve reads from a tree with a torn page below the root | None; the earlier rule was unsound |
| A change ring stored as a tree (rewrite design) | The journal | An append-only file is the right shape for append-only data | Journal reversal above |
| Sealed files typed by kernel guarantee (mapped-storage design) | Segments are big values inside the data file | One file, atomic with the commit, no orphan files, one backup. The typed sealed-file design stays valid for standalone use | A consumer that needs plain slices over immutable data |
| Boot ids to tell a reboot from a restart (v1, v2, rewrite design) | None | A live process implies no reboot; no live process means recover | Recovery proving too slow to run at every cold open |
| A pure-Rust copy-on-write tree is a multi-year project whose bugs dwarf LMDB's quirks (`v2-design.md`) | Build it, staged, with LMDB kept as the shipping backend until gates pass | The audit found the quirks are not small: three of six blockers were LMDB-interface defects | Stage 2's gates not met after a fixed budget; then stay on LMDB with v1's mechanisms |
| libmdbx: licence unconfirmed | Apache-2.0 since v0.13 (May 2024) | Checked. It still isn't adopted: counts, stamps in branch entries, the journal and big values need ownership of the tree format | Stage 2 failing, as above. It is the best fallback |
| redb: closest prior art | Still not a fit | It gained multi-writer modes in 4.5.0 (Nov 2026) and has no mmap by decision | Reading in place no longer mattering |

## Sources

Read locally:

- elmdb v2 at `367829c4` (`feat/elmdb-v2`, PR 273) and v1 at `9aafb09b` (`main`), including `docs/roadmap/synced-commit.md`, `docs/roadmap/change-log.md` and `docs/architecture/v2-design.md`.
- apack-state (`docs/plan.md`, `docs/guarantees.md`, `docs/deferred/`), apack-link, apack-orderings and the app monorepo's plan docs.
- LMDB `mdb.c` as vendored by `lmdb-master-sys 0.2.6`.

Opened for the platform and prior-art checks:

- [xnu fcntl(2)](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/fcntl.2) and [fsync(2)](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/fsync.2): `F_BARRIERFSYNC`, `F_FULLFSYNC`, `F_PUNCHHOLE`, open-file-description locks.
- [futex(2)](https://man.archlinux.org/man/futex.2.en), [os\_sync\_wait\_on\_address](https://developer.apple.com/documentation/os/os_sync_wait_on_address), and [WaitOnAddress across processes](https://devblogs.microsoft.com/oldnewthing/20160823-00/?p=94145).
- [fallocate(2)](https://man.archlinux.org/man/fallocate.2.en) and the kernel's [filesystem locking rules](https://github.com/torvalds/linux/blob/master/Documentation/filesystems/locking.rst) for hole punching.
- [CreateFileMapping](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-createfilemappingw), which states that a mapped file and `WriteFile` aren't necessarily coherent; [LockFileEx](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex).
- [PostgreSQL's fsync errors page](https://wiki.postgresql.org/wiki/Fsync_Errors) and [LWN on errseq](https://lwn.net/Articles/752063/).
- [libmdbx `mdbx.h`](https://github.com/erthink/libmdbx/blob/master/mdbx.h) for `SAFE_NOSYNC` and steady commits; [WiredTiger logging](https://source.wiredtiger.com/develop/arch-logging.html) and [block manager](https://source.wiredtiger.com/develop/arch-block.html).
- [CouchDB views](https://docs.couchdb.org/en/stable/ddocs/views/intro.html) for reduce values in inner nodes; [btrfs `ctree.c`](https://github.com/torvalds/linux/blob/master/fs/btrfs/ctree.c) and the [OpenZFS hole-birth FAQ](https://openzfs.readthedocs.io/en/latest/Project%20and%20Community/FAQ%20hole%20birth.html) for generation stamps.
- [Durable Objects output gates](https://blog.cloudflare.com/durable-objects-easy-fast-correct-choose-three/); [Aether](https://infoscience.epfl.ch/record/149436/files/vldb10aether.pdf) for early lock release.
- [redb design](https://github.com/cberner/redb/blob/master/docs/design.md) and [changelog](https://github.com/cberner/redb/blob/master/CHANGELOG.md); [Tantivy architecture](https://github.com/quickwit-oss/tantivy/blob/main/ARCHITECTURE.md); [FreshDiskANN](https://arxiv.org/abs/2105.09613).
- [FileSystemSyncAccessHandle](https://developer.mozilla.org/en-US/docs/Web/API/FileSystemSyncAccessHandle) for OPFS.
