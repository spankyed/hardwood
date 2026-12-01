# Plan

The order of work, what closes each stage, what is still open, and what was decided against. [design.md](design.md)
is what is being built; [claims.md](claims.md) is each gate as the claims it needs held and what holds each so far.

## Where it stands

Stage 0 is in progress and nothing of the kernel is built. What exists is the repository itself (the ledger of
claims, the rules for what each crate may see, one command that checks all of it: [repository.md](repository.md))
and the protocol models of stage 0, which every claim that needs a model now has. The probes and the readings of
stage 0 are not started.

Nothing in the design has been benchmarked. Every speed claim is a consequence of the design, and stage 0 exists to
replace them with numbers.

The design has had one independent adversarial review and no implementation. That review found the first draft
unsound in six places: large commits, big values under replay, stamps under structural change, reissued sequence
numbers, index trees across a recovery, and the text tail as a read set. Each is fixed in the design. The models have since
checked four of those fixes, each by running the design without it: large commits, big values under replay, stamps
under structural change, and reissued sequence numbers. The other two, index trees across a recovery and the text
tail as a read set, have no model: they are claims of stage 4 and of elmdb's v3. The models also found the design
wrong or silent in eight more places, listed under [What the models found](#what-the-models-found).

## Two tracks, and the rule between them

The kernel is built here, alone. elmdb meets it once, as v3, after v2 has landed on LMDB.

**No elmdb code runs on the kernel before the kernel's last gate, and the kernel is never fitted to v2's storage
interface.** There is no adapter behind v2's `KvStore`, no stage where v2 runs on two backends, and no file format
that exists only to carry v2 across.

| When | The kernel, here | elmdb, in its own repository |
| --- | --- | --- |
| While v2 lands | Stages 0 to 2: measured, modelled, a tree, a commit protocol | v2 lands on LMDB, with LMDB's defects fixed on LMDB. Nothing in it changes for the kernel |
| Once v2 has landed | Stages 3 to 5, the ones shaped most by what a consumer needs | v3's design opens: how each layer is re-made on the kernel's primitives. It reads the kernel as built so far and can ask it to change |
| After stage 5's gate | Changes v3 asks for; stage 6 | v3 is built. One format change, and one migration: v2's `dump` into v3's `load` |

- **v2 never waits for the kernel and never depends on it.** If stage 5's gate is not met within the budget stage 0
  sets, elmdb stays on v2 over LMDB, which by then is a landed product, and libmdbx is the fallback to measure.
- **The kernel is not frozen at stage 5.** v3's design is the first real consumer, and what it finds wrong in the
  door or the format is changed here. The format freezes when v3 ships, not before.
- **v3 is elmdb's plan, not this one.** What this repository holds of it is what elmdb needs
  ([elmdb.md](elmdb.md)), and an exemplar of each need on the door.

Building alone has one risk: a kernel that meets no consumer until it is finished is shaped by guesses. Two things
stand in for the consumer until v3's design does:

- **Exemplars.** Each thing elmdb needs is a small program on the door that does it the way its consumer would: a
  step of three nested units undone by an error, a streamed reply as appends, a watch that must not miss, a feed read
  with a cursor kept in the same commit. A primitive whose exemplar is awkward to write has the wrong interface, and
  that is found at the stage that builds it. Each exemplar is also what is measured against LMDB's baseline.
- **LMDB itself**, as a second reference: the same sequences of operations on both, wherever both have the
  operation.

## Stages

Seven stages. No stage starts until the one before it has passed its gate, and a gate is a check, not a judgement.

| Stage | Builds | Gate: what must hold before the next stage starts |
| --- | --- | --- |
| 0 · Measure and model | LMDB baselines; protocol models first; what the design assumes of each system, probed | Baselines recorded. Models of commit, recovery, reclamation and stamps pass. Probes pass on each system |
| 1 · Tree and page store | Simulator, page store, tree with counts and summaries, savepoints, space | Matches an ordered-map reference and LMDB on random operations. Load-level fuzzer and mutation gate clean |
| 2 · Commit protocol | Journal, checkpoints, recovery, locks, reader slots and leases, wake, `durable(seq)`, the door | Every crash ordering opens to a durable prefix. `kill -9` at every commit step on three systems. A step, an output gate and several processes each work as an exemplar |
| 3 · Reads that know what they read | Tracked reads, changed-since, the journal as a feed with cursors, optimistic units | Tracked reads shown to miss nothing. A stamp never hides a change. A watch and a feed consumer each work as an exemplar |
| 4 · Big values and derived trees | Staged extents, stream-in and append; trees that are not journaled, brought forward by stamp; bulk load, scratch trees, root swap, maintenance commits; restore and reset as commits | Replay never allocates over a staged extent. A derived tree equals its rebuild after any crash. A streamed reply and a text index each work as an exemplar |
| 5 · The kernel, whole | The door's interface settled against v3's design; the format specification and golden files; `verify`, `stat` and `dump`; every baseline read again | Every claim held. Reads no slower and durable commits faster than LMDB's baselines |
| 6 · Ecosystem | A C ABI and a Node binding for the raw kernel; a buffer-pool page store; an LMDB importer | A second reader of the format passes the golden files |

- **Stages 0 to 2 need nothing from elmdb.** A tree and a commit protocol are right or wrong on their own.
- **Stages 3 and 4 are where a consumer shapes the kernel**, and they are the ones v3's design reads while they are
  built. They can start before that design opens; they do not close stage 5 without it.
- **Stage 5 is the decision point.** Its gate is what v3's build waits for.
- **Stage 6 waits for no one and blocks nothing.** It can run beside v3.

## How a gate is passed

`cargo xtask gate <stage>` lists every claim that stage and the ones before it need held and nothing holds yet, and
fails while there is one. The claims are in `xtask/src/claims.rs`; what holds each is found in the tree, never
written down ([repository.md](repository.md)).

A gate is passed by the change that raises `working_on` in `xtask/src/claims.rs`. From then on `cargo xtask check`
fails if any claim of a passed stage loses what held it.

Every gate is this repository's to hold, since nothing outside it runs on the kernel until the last one. The one
part a check here cannot compute is stage 5's "settled against v3's design": that is passed by v3's design saying, in
elmdb's repository, that the door and the format serve it as they are.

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

Stage 0 also sets the budget the kernel is held to: how long stage 5's gate may take before elmdb is said to stay on
LMDB.

### What the models found

The models are in `crates/models`, one file a protocol, each visiting every state within bounds its tests give.
Every rule of the design a model depends on is a field that can be turned off, and a test turns each off and asserts
the explorer finds the break. These are the places where the design as first written did not survive that, and what
it says now. Each is in [design.md](design.md).

| Where | What was wrong or unsaid | What the design says now | The test that shows it |
| --- | --- | --- | --- |
| Checkpoint | A checkpoint noted the committed commit and synced only the data file, so its meta could name a journal position the disk did not have. After a power loss the data file was ahead of its own journal, which recovery refuses | The journal is made durable through the checkpoint's commit before its meta is installed | `commit`: a checkpoint ahead of the durable journal is refused after a power loss |
| Checkpoint | "The meta is installed by compare-and-put of the checkpoint sequence number" loses the database under two checkpointers, in each of the three ways it can be read | An install is marked pending under the writer lock, and any process finishes a pending one before its own | `checkpoint`: three tests, one a reading |
| Durability | Which number a sync publishes as durable was not said. Publishing the one it finds when it returns acknowledges a record that is not on disk | It publishes the committed number it noted before it began | `commit`: a sync that publishes what it finds |
| Recovery | On the boot the processes died in, recovery read a meta from the page cache that had never reached the disk, then overwrote the only durable one | Recovery syncs both files before it reads them | `commit`: recovery that trusts the page cache |
| Recovery | What happens when the newest meta's pages do not verify was not said | The database is refused: the other meta's journal is gone, so it is no fallback | Stated; a crash cannot cause it once the data file is synced before the meta |
| Staged values | "An unlinked reservation is reclaimed at the next checkpoint" frees one that is still being filled | It is freed only when its writer is dead: by a commit while others live, and by recovery | `extents`: a checkpoint that frees every unlinked reservation |
| Staged values | Reserving the tail's extents once before replay is undone as soon as a freed reservation is in the tail. Withholding every extent the tail names leaves replay with nowhere to put a commit | An extent is kept for the record that names it while that record is still ahead | `extents`: reserving once is undone; keeping replay off every extent |
| Stamps | A root with one child left gives way to that child, whose page is older than the delete that caused it. Nothing said that counts as a root swap | The catalog's swap stamp moves whenever the root becomes a page the commit did not write | `stamps`: without the root swap stamp a collapsed root hides what was beside it |

One more thing the models show is a cost, not a fault. A large commit is published before any checkpoint holds it,
and replay cannot make it again. If every process dies in that window, it and every commit after it are lost with
the power on throughout. None of them was acknowledged durable, so no claim is broken; `commit` has a test that
records it, and what to do about the window is an open question below.

What the models do not cover: a failed sync or write, damage to the medium, merges of half-empty leaves, extents of
more than one unit, and more than two of anything.

## Open questions

Not claims yet: each needs a decision before it can be one.

- A large commit is visible and not recoverable until a checkpoint holds it. Whether it forces that checkpoint at
  once, or is not published until the checkpoint is durable, which would hold the writer lock across a sync for
  that one commit.
- Tail-merge exactness: that BM25 statistics and vector recall are the same with a tail as without.
- How long a reader lease should be, and whether expiry should be opt-in at first.
- One commit across two databases. The journal makes a prepare phase possible; whether apack wants it or would
  rather keep run history in the same file is undecided.
- Whether apack-terminal's `apack-wal` crate, an immutable segmented log already in Rust, can be the journal's
  segment layer.
- Fallible allocation throughout, or abort on out-of-memory.
- Whether Electron's Crashpad pre-empts the fault handler on macOS. It can only be answered inside Electron, so its
  check will live with elmdb's Node binding.
- OPFS `flush` states no power-loss guarantee. This bounds what the buffer-pool page store of stage 6 can promise.
- The name. `lmdb-rust` signals the lineage, and the file format and the commit model are not LMDB's. A rename is
  cheapest before anything depends on it.

## Decisions made in this repository

| Decision | Why | What would walk it back |
| --- | --- | --- |
| The kernel never runs under elmdb v2. elmdb meets it once, as v3, after v2 has landed (2026-11-30; the first plan put it behind v2's `KvStore` at a stage of its own) | That stage needed an adapter that copied values and transcoded keys, a replacement for v2's durability gate, and reader leases switched off: glue that ships, is deleted one stage later, and bends the door toward an interface made for LMDB. It also tied v2's landing to the kernel's schedule. Alone, the kernel is shaped by what a consumer needs and not by what v2 happens to call | v2 on LMDB proving unshippable for a reason only the kernel removes. Then the question is reopened with that reason named |
| Exemplars stand in for the consumer until v3's design exists | Without v2 running on it, nothing else would use the door before it is finished | None foreseen; v3's design adds to them and does not replace them |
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
| A pure-Rust copy-on-write tree is a multi-year project whose bugs dwarf LMDB's quirks (`v2-design.md`) | Build it, staged and alone, with elmdb on LMDB until v3 | The audit found the quirks are not small: three of six blockers were LMDB-interface defects | Stage 5's gate not met within the budget stage 0 sets; then elmdb stays on v2 over LMDB |
| libmdbx: licence unconfirmed | Apache-2.0 since v0.13 (May 2024) | Checked. It still isn't adopted: counts, stamps in branch entries, the journal and big values need ownership of the tree format | Stage 5's gate failing, as above. It is the best fallback |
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
