# elmdb on the kernel

Who the kernel is first built for: what elmdb needs of it, what elmdb pays today for LMDB's interface, and how elmdb
moves onto it, under v2 first and as v3 after. [design.md](design.md) is the kernel itself; the stages named here are
[plan.md](plan.md)'s.

## Verdict

Build one storage kernel that elmdb owns end to end, then re-layer elmdb on the kernel's native primitives as v3. The kernel first goes in underneath v2, with changes confined to the storage crate behind the `KvStore` seam, so v2 does not wait for v3.

The kernel keeps what LMDB gets right: a copy-on-write B+tree, read through `mmap`, one writer at a time, many processes on one file. It adds five things LMDB's interface cannot give, and each one deletes a layer elmdb builds by hand today.

| Kernel primitive | What it is | What it replaces in elmdb |
| --- | --- | --- |
| Commit journal | A small append-only file. A commit is durable when its journal record is. The data file is checkpointed in the background | The `synced.v2` sidecar, durable pins, grouped mode, `acknowledgeRestore`, the `commit_log` tree, the cross-process catch-up window |
| Stamped, summarized trees | Every page records the commit that wrote it. Every branch entry carries its subtree's entry count, and optionally a registered summary (min, max, exact integer sum, block-max) | Selectivity guesses in the planner, O(n) counts and offsets, the in-memory invalidation tiers, hand-rolled covering sums |
| Tracked reads | A read transaction that records every key range it touched | Per-operator `ReadSet` capture in the query engine, top-k watermarks, the proof burden that no read path forgot to record |
| Big immutable values | Values of any size, streamed in, stored in contiguous extents, read in place | The 4 KiB blob spill, posting-list bucketing, the sub-DB slot pool, a separate segment-file format |
| Output gate | Every commit returns a sequence number and `durable(seq)` | Strict versus grouped as a mode the caller must choose correctly |

On top of those, elmdb's heavy indexes (text, trigram, vector, rank) stop doing their expensive work inside every commit. A commit adds a few small keys to the index's delta tree, a background maintainer folds deltas into immutable segments, and reads merge the two, so text results stay exact at every snapshot.

Writes go down through one path and end at a journal record. Reads come up from the data file in place. Changes reach watches from the journal and from the tree's own stamps, not from code that mirrors the tree.

**v2 or v3.** Three of the audit's blockers on [PR 273](https://github.com/spankyed/elmdb/pull/273) (grouped rollback, the missing periodic sync, the macOS dead writer) are defects of LMDB's interface. The kernel removes them under v2 by replacing what sits behind `KvStore`. Everything in the table's right-hand column needs changes in elmdb's layers 1 to 4 and a new file format. That is v3. [v2 or v3](#v2-or-v3) has the split and what it means for the review fixes in flight.

## What elmdb needs

elmdb is a small-data, many-small-commits, several-process database. apack's production file is 292 MB with 68.6k entities, written one step at a time. The design is sized for that, not for terabytes.

This census covers v1 on `main`, v2 at `367829c4`, and the consumers: apack-state, apack-link and the app's monorepo.

| Need | Evidence | Today |
| --- | --- | --- |
| Many small commits, cheap and durable | apack-state commits once per step that wrote. A streamed reply commits about 41 times in 10 s | v2 strict: 91 commits/s, 10.1 ms median. v1: durable up to 1 s after commit. apack-state lists "a step that must be on disk before it answers" as not built |
| Nested units, synchronous, undone by a throw | apack-state nests three deep: step, handler, repository command | An LMDB nested transaction plus four cloned delta batches per level |
| Several processes on one file | The app's API process writes; `apack db` and backups open beside it; agents are subprocesses | A killed writer blocks all writers on macOS in v2 |
| Hearing other processes' commits | The app calls `onFoundElsewhere` and `changedElsewhere`, debounced 250 ms; a refresh costs 148 ms at 11,000 notes | v1 had a FIFO wake. v2 has none; the host polls |
| Live queries that never miss | One watch site serves every window; apack-state holds a step's output until its views show it | Read sets recorded by each operator; three in-memory tiers; a 4,096-commit window across processes |
| A change feed with cursors | The SDK's projections read `changedSince` 500 at a time and store their cursor in the same unit | v1 had it. v2 reserves the storage and exposes no API |
| Large, growing values | `Message.blocks` is 141 MB in 7.5k rows; a field may reach 64 MiB; replies are streamed | Rewritten whole on every change; spilled past 4 KiB; reading 16 MiB cost 2.68 GB at the JS boundary |
| Search committed with the data | BM25, prefix, phrase, trigram, fuzzy; vectors from 10k to 2M chunks; 197 relation-traversal call sites; rank | Every index is updated inside every commit: 1.3 to 1.8 ms per text-indexed write |
| Counts, offsets, aggregates | `count`, pagination, sum, min, max, group-by | The planner stores no statistics; most counts iterate; `after` is never turned into a seek |
| Backup, restore, reset and bulk load while open | Backup screen; `replaceWith`; `reset`; `bulkLoad`; dump and load | v2 keeps backup, dump and load and drops the rest |
| A file that stays small | v1 recorded 1,330 MB of file for 526 MB of data, and an idle reader growing a file 32 times over | 905 B per note against SQLite's 185 B; the file never shrinks |
| An open that needs no human | A power cut must not need `acknowledgeRestore` to proceed safely | v2 reports and waits; grouped mode may not open at all |
| Seven targets and a sandbox | macOS and Linux (glibc, musl) on x64 and arm64, Windows x64; the macOS App Sandbox; read-only mounts | Named semaphores on macOS; read-only mounts refused |

Stated future needs the design should leave cheap:

- **Durable outbox and kept state.** apack-state's deferred docs want what a step says, and each state's data, written as rows in the step's own unit.
- **Idempotency keys with expiry**, from apack-link's deferred remote-windows note.
- **Incremental views and incremental backup**, both designed in elmdb's roadmap and waiting on a measured cost.
- **Optimistic units that span an `await`**, designed in v1's roadmap.
- **A third database in a worker thread** for the code index: about 636,000 keys and a 500 MB budget.
- **One commit across two databases.** The app keeps run history in a second database, and apack-state's plan notes that LMDB has no first phase for a two-phase commit.

## What today's stack pays for LMDB's interface

Most of v2's storage-facing code exists to work around something LMDB's interface doesn't offer. Each row is a workaround read in v2 at `367829c4`, and the kernel primitive that makes it unnecessary.

| LMDB gives | So v2 carries | With the kernel |
| --- | --- | --- |
| Keys up to 511 bytes | A long-value partition in the value index (caps at 448 and 502 bytes). One long entry makes every equality and range scan that partition and turns off the ordered, covering, sum and group-by fast paths. Sort keys cut at 240 bytes with ties settled by re-reading rows. Terms over 128 bytes dropped | No key limit; the partitions go |
| Large values rewritten whole, in contiguous runs | A 4 KiB blob spill, a 16 KiB row cap, a vector quantization chosen to dodge overflow pages | Big values, read in place, appended in place |
| No counts or summaries | 256-key posting buckets with promote and demote rules. A planner with no statistics. Counts that iterate. A block-max search that scans every block header of a term before it starts | Counts and summaries in every branch entry |
| A fixed table of tree handles | A pool of 480 reusable slots, a slot-swap routine, a publish gate, re-opening handles when another process changes the schema | A catalog tree; drop and swap in O(1) |
| A fixed map | The map gate, `grow_map`, retry loops at six call sites, adoption of another process's resize. Hooks can't be re-run, so a full map surfaces as an error | One reservation, never remapped |
| No ordering without a sync per commit | The durable pin, the `synced.v2` sidecar, boot ids, `acknowledgeRestore`: 1,378 lines in `durability.rs`. No bound on retained pages | The journal and checkpoints |
| Sync under the write lock, twice | 91 strict commits a second. Group commit only among threads of one process | One sync per group, outside the lock, across processes |
| Nested transactions at about 3 MiB each | A nested transaction per `transact`, per hook round and per group-commit member | Undo marks |
| No report of what a commit wrote | The engine keeps before and after rows; invalidation recomputes index keys from them; a 1,024-entry ring in memory and a 4,096-commit JSON log on disk, trimmed on every commit | Dirty ranges in the journal; stamps in the tree |
| No range delete; drops that walk pages | Key-by-key trims and purges | `delete_range` and lazy drops |
| Semaphores for the write lock | The macOS dead-writer wedge; closing databases at exit so named semaphores don't leak | Kernel-released file locks |
| A reader table behind a lock | A fresh read transaction per read, taking two locks and a `get` | One atomic store |
| Borrows that end at the next write | Fifteen copy-out sites in projections; collect-then-delete loops | The same rule, but range operations remove most of the loops |
| No scratch space | `check()` rebuilds into an in-memory map whose cursor copies the whole map each time it opens | Scratch trees |

## elmdb on top

Each elmdb layer gets smaller, and its hot path changes shape.

| Layer | What it becomes | What changes algorithmically |
| --- | --- | --- |
| `elmdb-storage` | A thin trait over trees, transactions, savepoints and tracked reads | The durability gate, map gate, pins, sidecar and slot pool are deleted, not ported |
| `elmdb-engine`: rows | Fields laid out so one field is read without decoding the row. Large fields are big values with an `Append` op | A single-field read stops decompressing the whole row (4.02 µs in v2 against 1.11 µs in v1). A streamed reply writes its new bytes, not the whole text again |
| `elmdb-engine`: commits | Primary rows plus synchronous indexes, then one journal record | Auto ids come from a namespace explicit ids can't use. `commit_log` is gone. `changedSince` and cursors return, backed by the journal |
| `elmdb-engine`: graph | Adjacency entries already hold the far node and weight | A walk stops fetching the relation row per edge. Degree is `count(range)` |
| `elmdb-projections`: value, unique, order | One key per posting: field value, then entity key | No buckets, no long partition, no cut sort keys. Unique on any kind is insert-if-absent on a canonical hash |
| `elmdb-projections`: text, trigram, rank | A delta tree plus materialized segments | A text-indexed write adds a few small keys where it rewrites posting blocks today (1.3 to 1.8 ms) |
| `elmdb-vec` | Graph and quantized vectors in an aligned segment; a small delta scanned directly | A neighbour fetch is offset arithmetic, not a `get` of a 1.7 KB node. A back-link stops rewriting a whole node |
| `elmdb-query` | Plans from exact range counts. Read sets from the tracked transaction | `count`, offsets and `after` become seeks. Min, max and integer sum read summaries. Intersections leapfrog cursors and skip by summary. Float sums use exact summation, so every plan gives the same bits |
| `elmdb-invalidation` | An interval index stabbed by dirty ranges | The tiers, the commit ring and the catch-up window are deleted. Cross-process watches work with no host polling |
| `elmdb` facade | `transact`, optimistic transactions, `durable(seq)`, incremental backup, restore and reset as commits | Load builds trees bottom-up at full fill |
| `elmdb-node` | Binary results; wake built in | One copy per result. No semaphore cleanup at exit |
| `@elmdb/ears` | One watch pump per handle, owned by the binding | Two engines on one handle can't unregister each other's watches |
| apack-state | `transact` unchanged | It can hold what a step says until `durable(seq)`, which is the output gate its plan defers. Outbox rows and kept state cost one journal append |

Two effects on size: prefix compression, full-fill loads and the end of bucket overhead attack v2's 905 bytes per note; hole punching and the vacuum let the file shrink.

## v2 or v3

Both. The kernel fits under v2 with changes confined to the storage crate, and the gains that come from owning the stack need a redesign of the layers above it. v2 hasn't shipped, so "v3" here means that second format and redesign, whatever number it ships under.

| Step | What changes | What it buys |
| --- | --- | --- |
| Under v2, storage crate only | The kernel implements `KvStore`. An adapter copies values into a transaction arena and transcodes integer keys, because the trait hands out byte slices and the door doesn't. The durability gate sits above the trait and compares root hashes at open, so it is replaced, not kept. The LMDB-only methods become no-ops. Reader leases stay off. The adapter's copies count against the kernel in this step's read measurements | The three interface blockers from the audit go away structurally: grouped rollback, the missing periodic sync, the macOS dead writer. Also no map-full errors, lazy drops, cheap savepoints, a format version |
| Inside v2, same public API | Reads go through the door, so every reader in the upper crates is ported. The journal replaces `commit_log`. Wake is built in. `changedSince` and cursors return | The LMDB wrapper and the storage scaffolding are deleted. Cross-process watches stop needing a host poll |
| v3 | New tree features reach the layers: counts and summaries in the planner, tracked reads, postings as plain keys, the new row layout, materialized indexes, binary results, `durable(seq)`, optimistic transactions | Everything in [elmdb on top](#elmdb-on-top) |

**What this means for the review fixes in flight on PR 273.** Some fixes outlive LMDB and some are deleted with it. Spending the excellent version of a fix on code the kernel removes is the one waste this plan can prevent.

| Fix | Outlives the kernel? | So on LMDB, do |
| --- | --- | --- |
| Auto ids, unique on unordered kinds, score determinism, Extra-field resolution, the value codec, watch-pump ownership, group-commit isolation | Yes | The structural fix now |
| Grouped-mode rollback, periodic sync, freelist backpressure | No | Port v1's mechanism, which v2 only half carried over: the synced record that holds the meta page itself, the restore at open, the sync timer and the retention bound. v1 wrote and modelled all four. Strict-only isn't an option for apack, whose steps cost 45 µs unsynced and 10 ms strict. On the kernel this all becomes `durable(seq)` |
| macOS dead writer | No | Port v1's `writer.lock`, which is already written and proven |
| Map-guard hardening, the Windows read-only remap, backup sub-DB discovery | No | The minimal correct patch |

That split is a recommendation. It depends on how soon the kernel reaches the first row above, which [the stages](plan.md#stages) put behind two gates.

## What gets deleted

The measure of this plan is how much of elmdb stops existing. Line counts are from v2 at `367829c4`.

| Deleted | Size | Replaced by |
| --- | --- | --- |
| `elmdb-lmdb`, and the C library under it | 4,784 lines of wrapper with the only FFI in the workspace; 11,533 lines of `mdb.c` | The kernel |
| `durability.rs`: sidecar, pins, boot ids, recovery classes, `acknowledgeRestore` | 1,378 lines | Journal, checkpoints, one recovery procedure |
| Map gate, `grow_map`, resize adoption, map-full retry loops | Six retry sites plus the gate | One reservation |
| Slot pool, slot swap, publish gate, handle re-opening | 164 lines in `slot.rs`, plus call sites | The catalog tree |
| `commit_log` and its per-commit trim; the in-memory commit ring | A JSON put and two trims on every commit | The journal |
| The invalidation index in `elmdb-invalidation`: tiers, commit ring, cross-process catch-up. The watch scheduler stays | Part of the crate's 6,637 lines | An interval index over tracked read sets |
| Per-operator read-set recording and top-k watermarks in `elmdb-query` | Spread through the executor | Tracked reads |
| Blob spill, the long-value partition, cut sort keys, posting buckets | About 160, 150 and 70 lines, plus the bucket rules | Big values, unlimited keys, counts |
| The plan cache | 384 entries that execution doesn't use | Exact counts make planning cheap |
| Semaphore cleanup at exit; the macOS `posix-sem` build feature | `exit.rs` paths | File locks |
| The OpenLDAP licence notice and the C toolchain in the build | Per-platform notices | Pure Rust |

The three rules in elmdb's `CLAUDE.md` that exist to contain LMDB (one LMDB crate, commits through one choke point, sync primitives by policy) become properties of the kernel's API instead of checks in `xtask`.
