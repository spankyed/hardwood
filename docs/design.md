# Design

What the kernel is, with no history. [plan.md](plan.md) has the order of work and what was decided against;
[elmdb.md](elmdb.md) what elmdb needs of the kernel and how it moves onto it; [claims.md](claims.md) what of this a
check holds so far. None of it is built.

One storage kernel: a copy-on-write B+tree read in place through a map, one writer at a time, many processes on one
set of files, and a commit journal as the point of durability. Three files: the data file, the journal, the lock
file.

## Principles

Every choice below is held to these eight rules. Each one names the class of bug it removes.

1. **Three shapes, one file.** Mutable data lives in the B+tree, immutable bulk in big values inside that tree, and history in the journal. Nothing else is built. A fourth shape has to name the call sites it deletes.
2. **One path for each job.** One write path, and recovery replays through it. One rebuild path. One function decides what a field holds. One codec in both directions. A second path is where the audit's bugs lived.
3. **The journal is the truth; everything else is a view of it.** The data file is a checkpointed view. Indexes are derived views. Watches, sync cursors and backups read the same record a commit wrote.
4. **Wrong states don't compile or can't be written.** An environment that is still recovering hands out no transactions. A tree whose summary function isn't registered opens read-only. A write that would collide with a reserved namespace is rejected at the wire.
5. **No option can corrupt.** No `NOSYNC`, no writable map, no `NOLOCK`, no map size, no reader limit, no comparator the caller must remember. The defaults are the safe configuration, and there is no unsafe one except a named test mode.
6. **Every answer has one value.** A score, a sum or a page of results is a pure function of the snapshot and the query. It doesn't depend on plan, limit, cursor history or evaluation order.
7. **Every ordering, not a likely one.** Crash states, process deaths and schedules are enumerated where that is feasible and seeded where it isn't. A failure names its seed.
8. **A dead process leaves nothing behind.** Every cross-process lock is one the kernel releases on death. No state needs a human to acknowledge it.

## The kernel: file, pages and trees

A database is one data file of fixed-size pages, a journal beside it, and a lock file for coordination. All mutable data lives in one kind of tree.

**Files**

- **Data file.** Two alternating checkpoint metas at the head, then pages. Each meta carries a magic value, a format version and the journal position it pairs with; an unknown version is refused, and so is a file with pages but no valid meta. Page size is chosen at creation and doesn't follow the OS.
- **Journal.** Append-only segment files. [Commit, durability and recovery](#commit-durability-and-recovery) covers it.
- **Lock file.** Shared memory holding the current commit's roots, an in-progress word, reader slots, the committed, durable and checkpoint sequence numbers, a checkpoint install that is pending, a poison flag and a wake word. Reached only through atomics.

**Pages**

- **Header:** kind, entry count, a checksum, and the *stamp*: the sequence number of the commit that wrote the page.
- **Branch entry:** separator key, child page, and five facts: the child's checksum, its stamp, an interval stamp that moves whenever the key interval this entry covers changes, its entry count, and its summary if the tree has one. Copy-on-write already rewrites the parent whenever a child changes, so these cost no extra page writes. They do cost about 40 bytes per branch entry, which lowers fanout; prefix compression is what pays for that.
- **Leaf:** the prefix all its keys share is stored once. Branch separators are truncated to the shortest key that still separates. elmdb's keys are composites that share long prefixes (tag, type, field), so this raises fanout directly.
- **Keys** are compared as bytes, with no 511-byte limit. Order-preserving codecs for numbers, strings and tuples ship with the kernel, so no caller registers a comparator.

**Trees**

- **Catalog.** A tree of named trees. An entry holds the root, the flags (journaled or derived), the summary id and the creating commit. There is no handle table and no tree limit.
- **Counts, always.** Every tree answers `count(range)`, `rank(key)` and `select(n)` in O(log n). That gives exact selectivity to a planner, O(log n) offsets, medians and uniform samples.
- **Summaries, when registered.** A summary is a fixed-size value with a `lift(key, value)` and an associative `combine`. Built in: min and max of a fixed-width field, exact 128-bit integer sum, and block-max for postings. A scan can skip any subtree its summary rules out. A summary id carries a version, and a tree whose id and version aren't registered in this process opens read-only.
- **Changed-since.** A parent's stamp is the newest stamp beneath it, so `changed_since(range, seq)` prunes every subtree at or below `seq`. It finds what changed in O(changed × log n) with no log at all. It reads two more stamps, because a subtree's own stamp misses two kinds of change. An entry whose interval stamp is newer than `seq` counts as changed over its whole range: a removed leaf or a subtree a range delete cut out leaves a neighbouring entry covering its keys, and that neighbour's page was not rewritten. And each catalog entry records the commit that last made its root a page that commit did not write: a tree swapped in, and also a root with one child left giving way to that child, whose page is older than the delete that caused it.

**Values**

- **Inline** up to about a quarter of a page.
- **Big values** above that: a header listing extents, each with its own checksum. They are written through a streaming writer straight to their extents, stored contiguously when asked, read in place, and appended to by rewriting only the last chunk. The app's `Message.blocks` is 141 MB across 7.5k rows and is rewritten whole about 41 times per streamed reply today.

**Operations**

`get`, `put`, insert-if-absent, compare-and-put, `delete`, cursors in both directions, and four that LMDB lacks:

- `delete_range` in O(log n): whole subtrees are cut out and queued for reclamation.
- Sorted bulk load that builds a tree bottom-up at full fill.
- Tree drop, rename and root swap in O(1).
- Stream-in and append for big values.

Left out on purpose: duplicate-sort trees, caller-supplied comparators, page compression and page encryption. The last two would break reading in place.

## Commit, durability and recovery

A commit is visible when its roots are published and durable when its journal record is synced. The two are separate on purpose, and one recovery procedure covers every failure.

**Where the roots live.** The data file holds two alternating checkpoint metas and nothing per commit. The current commit's roots are published in the lock file's shared memory. There is no ring of metas for commits to wrap around and overwrite a checkpoint.

**Commit**, under the writer lock, with no sync:

1. Set the in-progress word in the lock file.
2. Append the commit's record to the journal: its sequence number, the exact keys written in journaled trees, the leaf ranges replaced in trees that aren't journaled, any structural operation with its full range, and a checksum chained to the previous record.
3. Write the dirty pages into the data file.
4. Publish the new roots and the committed sequence number, clear the in-progress word, bump the wake word, release the lock.

- The writer lock is never held across a sync, so write throughput across processes is bounded by CPU, not by the disk.
- A failure after step 2 poisons the environment, and the caller is told the outcome is unknown. A complete record is a commit, and the next opener will replay it; reporting "aborted" would be a lie.

**Durability**, outside the lock:

- A process that needs durability notes the committed sequence number, syncs the journal, and publishes the number it noted as durable. It never publishes the number it finds when the sync returns: a commit published while the sync ran may not be on disk. One sync covers every commit published before it began. That is group commit across processes, which LMDB cannot do.
- A commit is acknowledged by a sync its own process issued, or by one from a process that had the journal open before the record was appended. Linux reports a writeback error once per open descriptor, so a later opener's sync could miss it.
- `commit` returns `{ seq, durable }`. Waiting on `durable` before returning is strict mode. Not waiting is all that grouped mode ever was.
- Syncs run back to back while unsynced commits exist. The durability lag is about two sync times (4 ms each on an M1 Pro), not v1's one second.
- Sync is `F_FULLFSYNC` on macOS, `fdatasync` on Linux, `FlushFileBuffers` on Windows. `F_BARRIERFSYNC` can be offered as a named weaker level once measured. It orders writes but doesn't promise they are on disk.

**Big values are staged**, so their bytes never enter the journal and never hold the writer lock:

1. Reserve the extents in a small journaled commit.
2. Fill and sync them outside the lock.
3. Link them to their key in a second journaled commit.

An ordinary commit's record names no pages: replay allocates again and may choose differently. So during replay an extent that a record still to be replayed names is given to nothing but that record, and replay can't put pages over a value's bytes. Reserving the named extents once before replay starts is not enough: a reservation freed part-way through the tail would hand its extent to the next replayed commit, ahead of the record that reserves it again.

A reservation that is never linked is freed only when its writer is dead. While other processes live, the next writer that finds the reservation's owner gone frees it in a journaled commit of its own. Recovery frees every one left when replay ends, since it runs only when no process is. A checkpoint carries reservations as they are: freeing one that is still being filled would give its extent to someone else.

**Checkpoint**, in the background:

1. Note the committed sequence number C and its roots.
2. Make the journal durable through C: wait for the durable sequence number to reach C, or sync. A meta must never name a journal position the disk doesn't have, or a power loss leaves a data file its own journal doesn't reach, which recovery refuses.
3. Sync the data file.
4. Install the other checkpoint meta with C's roots, the journal position and the chain hash at C, as below.
5. Journal segments at or before C become deletable.

**Installing a meta** is three moves, and only the first is the checkpointer's alone:

1. Under the writer lock: if no install is pending and the published checkpoint is still the one this checkpoint started from, write the meta that does not hold the newest durable checkpoint and mark the install pending in the lock file. Otherwise give up; another checkpoint got there first.
2. Sync the meta.
3. Publish the checkpoint sequence number and clear the mark. Only then is the journal trimmed.

Any process that finds an install pending finishes it first: sync, publish, clear, trim. So a checkpointer that stalls or dies at any step blocks no other, and a meta is never overwritten while it is the only durable one or about to become it. Comparing the checkpoint sequence number alone does not give that, wherever the compare is put: published at the write, the next checkpoint overwrites the only meta on disk; published after the sync, two checkpoints write the same meta and the older can win; compared only at the publish, a late write tears the newest durable meta.

- **Pin rule.** Pages reachable from the newest durable checkpoint aren't reused until a newer one is durable.
- **Backpressure.** A checkpoint is forced when retained pages or journal size pass a bound. This is v1's `max(16 MiB, file/4)` rule, built in.
- **Large commits are barriers.** A commit over a size bound writes a record with no operations. Nothing at or after it is acknowledged durable until a checkpoint at or after it is durable, and replay stops at a barrier that has no such checkpoint. So a commit is acknowledged once the journal is durable through it and the newest checkpoint is at or after the last large commit at or before it. Until that checkpoint a large commit is published and cannot be made again: if every process dies first, it and every commit after it are gone, with the power on or off.
- **Leases are advisory.** A checkpoint lease only prevents duplicate work. What keeps two checkpoints safe is the install above, and it is also why a stalled checkpointer blocks nobody.

**Recovery** runs under the recovery lock when an opener finds no live process and no clean-close mark, or finds the poison flag:

1. Sync the journal and the data file as they are. On the boot the processes died in, recovery reads the page cache, which can hold a meta that never reached the disk. Trusting it and then writing the other meta would overwrite the only one the disk has.
2. Take the newest checkpoint meta whose own checksum verifies.
3. Walk every page stamped since the previous checkpoint and verify it against the checksum and stamp its parent holds. That is one interval of writes, not the whole file. A meta that verifies over pages that don't is damage, not a crash, because the data file was synced before the meta was written. The database is refused: the other meta is no fallback, since its journal has been trimmed.
4. Check that the journal continues from the position and chain hash the meta names. A data file copied without its journal after an unclean exit is refused, not opened silently at the checkpoint.
5. Replay the tail in order through the normal write path, keeping every extent a record still ahead names for that record, and stopping at the first broken link or at a barrier. What lies past the stop is discarded. A discarded record can still be on disk after a later crash; the chain hash is what keeps it from being replayed onto a history it doesn't belong to.
6. Start a new epoch. Sequence numbers carry an epoch that recovery advances durably, so no sequence number or stamp is ever issued twice, even when unsynced commits were lost.
7. Bring index trees forward from their watermarks, as [Derived indexes](#derived-indexes) describes.
8. Write a fresh checkpoint, by the same steps as any other, and open only once its meta is synced. It carries the new epoch, and the journal behind it is trimmed at the open; a database opened on an unsynced checkpoint is refused after the next power loss.

| Failure | What the kernel does | What callers see |
| --- | --- | --- |
| A writer dies mid-commit, others alive | The in-progress word is set. The next writer discards a torn record at the tail, or writes a complete one's pages and publishes it, then clears the word | Readers never saw it. A complete record is a commit |
| Every process dies, same boot or not | Recovery, as above | Every commit acknowledged durable is there, plus any later ones whose records reached disk in order |
| A sync fails | Poison flag for every process; no further commits; recovery at next open | An error on that commit. Nothing later is acknowledged |
| A write fails after the record was appended | Poison, as above | "Committed or unknown", never "aborted" |
| Disk full | Both files grow by preallocated chunks, so most failures arrive before a commit starts | `STORAGE_FULL` on that transaction. Copy-on-write filesystems and punched holes can still fail at write time; that is the row above |

Two things this removes:

- **Boot ids.** If any process is alive, the machine hasn't rebooted and the page cache is whole. If none is, recovery runs, and it costs one checkpoint interval of replay.
- **A page left at its earlier, valid content.** v1's notes rejected page checksums because a page's own checksum can't see this tear. A checksum held by the parent can.

On Windows the writer writes through a mapped view, because Microsoft documents that `WriteFile` and a mapped view aren't necessarily coherent. Whether one process's flush covers another process's view writes there is unverified, so until it is, each writer flushes its own.

Precedent: WiredTiger pairs no-overwrite checkpoints with a journal replayed from the last checkpoint. libmdbx's `SAFE_NOSYNC` rolls back to its last steady commit and pins it like a reader.

## Concurrency

Every cross-process wait is on a lock the kernel releases at death, or on a word in shared memory. There are no named semaphores.

**Locks**

- **Writer lock.** `flock` on macOS, an open-file-description lock on Linux, `LockFileEx` on Windows. macOS only made open-file-description locks public in macOS 14, so `flock` is the portable choice there.
- **Close-on-exec, always.** These locks belong to the open file description, so a spawned child that inherited the descriptor would keep the lock alive after its parent died.
- **Leases.** Leases for checkpointing and maintenance only prevent duplicate work. A maintainer's result is installed by compare-and-put under the writer lock, and a checkpoint's by its own install; either way a stalled holder blocks nobody. Each lock is its own small file, because flock has no byte ranges and POSIX range locks drop when any descriptor in the process closes. The set is: writer, recovery, a liveness lock every process holds shared for its lifetime, and one per process for its reader slots.
- **One environment per file per process.** A process-wide registry keyed by device and inode hands every opener the same environment. A second open in the same process, or from a worker thread, just works. The app's planned code index wants exactly that.

**Readers**

- **Slots.** Each process claims a block of reader slots once, held by that process's own lock file. Starting a read is one atomic store and a re-check; ending it stores zero. Blocks are added on demand, so there is no reader limit to hit.
- **Idle readers hold nothing.** A pooled read transaction pins no snapshot between uses. v1 recorded an idle cached reader growing a 1.6 MB file to 52 MB; that can't happen here.
- **Reader leases.** A snapshot older than its lease is marked expired by the writer, which may then reuse its pages. Every read operation ends with one atomic check of its own slot, so an expired reader gets `SNAPSHOT_EXPIRED`, never stale bytes. File growth is bounded even when a caller forgets a snapshot. Every error path and the fault handler check the slot first, so an expired reader that lands on a reused or punched page reports expiry and poisons nothing. Backups don't use leases; they take a retained root.
- **Oldest reader.** Computed once per write transaction, not once per page allocation.

**Writers**

- **`transact` stays synchronous and pessimistic.** It takes the writer lock at its first write, as apack-state's plan requires, and a unit that wrote nothing commits nothing.
- **Optimistic transactions, opt in.** The caller's code runs on a tracked snapshot with writes buffered. Commit takes the lock, checks the read ranges by stamp, applies the buffer and commits, or returns `CONFLICT`. No user code runs under the cross-process lock, and a transaction may span an `await`. v1's roadmap designed this and never built it.

**Group sync.** One sync runs at a time, guarded by a sync lock. Waiters wait on the durable sequence number.

**Wake.** A shared futex on Linux, `os_sync_wait_on_address` with its shared flag on macOS 14.4 and later, a named event on Windows. Older macOS falls back to v1's mailbox design: a FIFO per listener, no sockets, safe in a sandbox. A wake carries no data. The sequence numbers are the truth, so a lost wake costs delay and nothing else.

## Free space, savepoints and retained roots

One rule decides when a page may be reused, and everything that needs old pages kept is expressed as a holder under that rule.

**Reclamation**

- **Garbage queue.** Freed extents wait in a queue keyed by the commit that freed them.
- **The rule.** An entry is reusable once it is older than every holder: the oldest unexpired reader, the newest durable checkpoint, and every retained root.
- **Free-extent tree.** Keyed by page number, merging neighbours on insert, with a size index so a contiguous run for a big value is an O(log n) lookup.
- **Drops and range deletes** queue a subtree's root and return. Later commits walk and free it in bounded batches.

**Retained roots**

A retained root is a named, durable pin on one snapshot, and it reports how many bytes it is holding back.

- The checkpoint is one.
- A running backup is one. An incremental backup waits for its snapshot to be durable, then copies only pages stamped since the previous backup. Stamps carry the epoch, so a stamp is never reused.
- A named snapshot for history or branching would be one. Nothing needs it yet; it costs nothing to leave possible.

**Restore, replace and reset are commits.** A restore loads into new trees, then swaps roots in one commit. Readers in other processes finish on the old snapshot, and the old trees are dropped lazily. This replaces v1's `replaceWith`, `adoptReplacement` and `DATA_REPLACED` epoch, and the CLI's `db-write.lock`. A reset is a drop.

**Giving space back**

- At a checkpoint, free extents over a threshold are hole-punched: `fallocate` with `PUNCH_HOLE` on Linux, `F_PUNCHHOLE` on APFS, a sparse-file zero range on Windows. Only pages no holder can read are punched.
- An incremental vacuum moves a few pages per commit from the file's tail into holes, then truncates. Copy-on-write makes a move an ordinary write.
- Punching under a live mapping is documented for Linux only. On macOS and Windows it is tested before it is enabled; the vacuum works without it.

**Savepoints**

- A savepoint is a mark in an undo log over one dirty-page table. Its cost is the pages changed inside it. Rolling back also truncates the pending journal record to the mark.
- apack-state nests three deep on every step: the step, each handler, each repository command. v2 gives each level an LMDB nested transaction of about 3 MiB.
- Dirty pages come from a bounded pool, and a large transaction spills as a whole.

**Scratch trees.** A tree can be created as scratch: not journaled, and dropped at recovery. Sorts, checks and staged loads use them. v1's roadmap wanted scratch files with quotas and cleanup after a hard exit; inside the file, cleanup is automatic.

## Reads

Every read goes through one door that never creates a Rust reference into the map, so the engine stays memory-safe whatever happens to the file. [Sound Zero-Copy Mapped Storage](https://claude.ai/artifact/9aY1MzifcHP7puG9c11C1J) has the full design; this section adds what owning the stack changes.

- **The door.** `Mapped<'txn>` is the only type that touches mapped bytes. Structural values are read once, validated, and used from the copy. A fault becomes an error through an exception table and poisons the environment.
- **Kernels.** Work on payload bytes happens in a small set of audited kernels: compare, prefix match, checksum, copy out, posting-block decode, and distance over aligned quantized vectors. Code above them is safe Rust and computes on mapped bytes without copying them.
- **One copy to JavaScript.** A result crosses to JS as one binary buffer in the wire format writes already use. A 16 MiB bytes value costs 16 MiB to read, where the audit measured 2.68 GB, and a `Date` or `Uint8Array` comes back as what was written.
- **One reservation, never remapped.** The file is mapped once into a large reserved range and grows inside it. There is no map-full error and no resize protocol between processes. Windows needs its own path, reserving address space and mapping the file in sections as it grows; that path is unverified.
- **A seam under the door.** Page access goes through a `PageStore` with three implementations: the map, the simulator, and a buffer pool for hosts with no `mmap`. Nothing above the door can tell them apart, because nothing above it holds a reference. The buffer pool is what would run in a browser worker over OPFS, which offers read and write at an offset and a flush. It isn't built first; the seam is fixed from day one because the simulator already needs it.
- **Read-only media.** A database opened without its lock file reads the newest checkpoint and nothing newer, and re-checks the checkpoint sequence after each operation. That stays safe when a writer exists through another mount. v1 refused read-only mounts.
- **Open checks.** Open refuses network filesystems, FUSE and synced folders unless asked, and records device, inode and size so a replaced or truncated file is detected.

## Change detection

"What changed" gets three kernel answers, one per job, and elmdb maintains none of them.

| Answer | Where it comes from | Cost | Who uses it |
| --- | --- | --- | --- |
| Dirty ranges | Each journal record lists the exact keys written in journaled trees, the leaf ranges replaced in other trees, and the full range of any range delete, drop or root swap | Free at commit | Watch fan-out, in this process and in others tailing the journal |
| Stamps | `changed_since(range, seq)` on the tree itself | O(log n) when nothing changed | A process that just opened or fell behind the journal; incremental backup; the proof that fan-out missed nothing |
| Records | The journal's key-level operations for journaled trees | Sequential read | Sync cursors, replication, derived-index maintenance, point-in-time restore |

**Tracked reads.** A read transaction opened as tracked records every key range it touches: gets, seeks, scans, counts and summary lookups, merged as they accumulate. A missing key records the gap it fell in, so inserts are caught. A scan that stops early records only what it read, so a top-k or limited query gets the right watermark without any watermark code. Planner probes run in an untracked scope, so asking how many rows a plan would touch doesn't make a watch depend on them.

The read set of a query is then a fact the kernel reports, not something each operator must remember to record. A watch is that read set plus the snapshot's sequence number.

**Invalidation becomes one rule.** A watch is stale when any of its ranges has a stamp newer than its snapshot. Fan-out is an interval index of watch ranges, stabbed by each commit's dirty ranges. It is exact to the key for journaled trees, as v2's read sets are today. Only the stamp check is conservative: a leaf is one unit, and so is an entry whose interval moved. elmdb already drops a re-run whose result hash is unchanged. It cannot miss, because both sides are produced by the tree, not by code that mirrors it.

**Other processes.** They tail the journal for dirty ranges. One that falls behind the journal's retention checks its watches by stamp. Nothing falls back to invalidating everything, and there is no 4,096-commit window.

**Consumers with cursors.** A consumer stores the sequence number it has processed in a tree, in the same commit as what it derived. That is exactly-once processing. The app's SDK projections already work this way on v1's `changedSince`, `checkpoint` and `setCheckpoint`, which v2 removed.

**Retention.** A journal segment is kept until it is checkpointed and every registered cursor has passed it, up to a size cap. A consumer past the cap is told so and rebuilds from the tree.

**Wake.** Each commit bumps the wake word in the lock file. Waiters block on it where the platform allows and otherwise poll it, which is one atomic load.

## Derived indexes

Indexes split into two classes by what they cost a commit. Cheap ones are updated in full inside it. Heavy ones take a small delta inside it, and a background maintainer does the expensive part.

| Class | Indexes | In the commit | In the background |
| --- | --- | --- | --- |
| Synchronous | Unique, value, collation order | Every entry. Unique has to be | Nothing |
| Materialized | Text, trigram, vector, rank | A few small keys in the index's delta tree, plus the entity's forward record | Folding the delta into immutable segments; merging segments |

**One function.** Every index change is `apply(entity, old forward record, new row)`. A commit calls it for the rows it writes. Catch-up calls it for the entities on primary leaves stamped since the index's watermark, and a rebuild is catch-up from a watermark of zero. There is no second path, and none of them reads the journal, so trimming the journal can't strand an index.

**The delta tree.** Ordinary small keys, such as term then entity, or a pending vector. A watch's dependence on it is a tracked key range like any other, exact to the term.

**Segments.** Big immutable values. Posting blocks keep their maxima as (term frequency, length) pairs, not scores, so they stay valid while collection statistics move. Exact document lengths and the forward record are kept, because exact BM25 has to subtract a changed document's old terms.

**Reads.** A query merges the segments with the delta tree at its snapshot, and the delta wins. Collection statistics merge the same way.

- Text and trigram results are identical to those of a fully folded index.
- Vector search is approximate in segments and exact in the delta, so a fold can change its results. A fold counts as a change for vector watches.

**Maintenance commits.** A fold or a merge changes how an index is stored, not what it means. Such commits are flagged, and watch fan-out skips them for the exact indexes. The rebuild check below is what earns that flag.

**The maintainer.** Any process may run it.

- A lease only prevents duplicate work. The result is installed by compare-and-put of the watermark under the writer lock, so a stalled lease holder blocks nobody.
- Segment bytes are written outside the writer lock, as staged big values.
- When a delta passes a size bound, the next writer folds a bounded slice itself after its commit returns, never on the commit path.

**Recovery.** Index trees aren't journaled. After a recovery each is at its checkpoint state with its watermark, and open brings it forward by stamp through `apply`. Replaying the creation or root swap of an index resets it to empty at watermark zero. Synchronous indexes are journaled with the rows they index.

**Check.** A check rebuilds into scratch space and compares the two as logical streams: term, entity, frequency, positions. It doesn't compare bytes, because tier-merged segments and a one-shot build lay the same content out differently.

**Layout for computing in place.** A vector segment stores quantized vectors at aligned, fixed offsets with the graph beside them, so a neighbour fetch is offset arithmetic and a distance is one kernel call on mapped bytes.

Precedent: Lucene and Tantivy segments for text; FreshDiskANN and LanceDB for vectors.

## Verification

Every guarantee has a check that fails if the guarantee breaks, and the protocol models are written before the code they model. The models of commit, checkpoint and recovery, of two checkpointers, of reclamation, of stamps and of staged values are in `crates/models`, and each rule above that a model was run without is a test there.

| Guarantee | Held by |
| --- | --- |
| Any crash opens to a committed prefix no older than the last durable acknowledgement | A simulator that models page and journal writes one by one. Between syncs it enumerates which unsynced writes survive and where one tears: exhaustively for small windows, seeded beyond, and a failure names its seed |
| Replay equals live | After every test sequence, and for every checkpoint position in it, recovering from checkpoint plus journal gives the same keys and values as the live state |
| A stamp never hides a change | Property: if `changed_since(range, S)` says no, the range's contents equal snapshot S. Removed leaves, range deletes and root swaps are the hard cases, and interval stamps exist for them. ZFS shipped send bugs in its equivalent (hole birth times) |
| Tracked reads miss nothing | Property: if re-running a tracked read after a commit gives a different result, its ranges intersect that commit's dirty ranges. Proven once in the kernel, not once per query operator |
| Counts and summaries are exact | Compared against a plain scan after random operations; associativity of each registered summary is property-tested when it is registered |
| No page is reused while a holder can read it | A model of the reclamation rule with readers, leases, checkpoints and retained roots, every state of it visited (`crates/models`). In tests, page accounting: every page is exactly one of meta, reachable from a held root, queued, or free |
| An expired reader never returns reused bytes | loom and shuttle over the slot protocol and the end-of-operation check |
| Memory-safe on any file contents | A fuzzer that chooses the value of every individual load; Kani on the door's arithmetic; Miri over the simulated door |
| The format doesn't drift | Golden bytes for every on-disk encoding. A changed byte without a version bump fails |
| Derived indexes equal a rebuild | Rebuild into scratch and compare logical streams. Corrupt one random byte in any index and the check must fail |
| Every answer has one value | For exact indexes, scores and results compared bitwise: folded against unfolded, with a limit against without, paged against unpaged |
| Behaviour matches LMDB where both apply | The same operation sequences run against the LMDB wrapper and a `BTreeMap` model |
| Nothing is left behind by a death | `kill -9` at every step of commit, checkpoint and recovery, with other processes waiting, on Linux, macOS and Windows |
| Tests that mean something | Mutation testing over the kernel; a survivor is killed or listed with its reason |

Real faults run in CI as well: sync failures injected with device-mapper targets, LazyFS for lost and torn writes, truncation under readers, and flipped bits.

Three properties came out of the adversarial review and get their own checks: a sequence number is never issued twice across a recovery; replay never allocates over a staged extent; a maintenance commit never changes a query's answer.

The JS-visible async edges (watch delivery, sync completion, maintainer progress) take an injected clock and scheduler, so apack-orderings can enumerate their interleavings the way it already does for apack-state's row checks.

## Ecosystem

The kernel is a standalone crate that knows nothing about elmdb, with an API whose defaults are the safe configuration.

```rust
let db = Db::open(path)?;                      // safe to call; durable by default; nothing to size
let notes = db.tree("notes", Tree::new().summary(Count))?;

let commit = db.write(|tx| {
    tx.put(&notes, key, value)?;
    let mark = tx.savepoint();
    if tx.insert(&notes, other, value)?.existed() { tx.rollback_to(mark); }
    Ok(())
})?;                                           // -> Commit { seq, durable }
commit.durable.wait()?;                        // or don't: that is the whole durability setting

let (page, reads) = db.read_tracked(|tx| tx.range(&notes, lo..hi).take(20).collect())?;
db.changed_since(&reads, page_seq)?;           // did anything this read touched change?
db.changes(cursor)?;                           // the journal, from a cursor
```

**Errors a caller can never get**, because nothing in the design produces them: map full, readers full, bad reader slot, map resized, too many trees, transaction full, key too long, a comparator mismatch, a stale reader holding the file open.

**What a caller cannot configure wrongly:** there is no flag that trades away integrity. The only unsafe mode is named `test_no_sync` and stamps the file so a normal open refuses it.

**What ships with it**

- **A format specification** with golden files, so the format is a document and not an implementation.
- **`verify`, `stat` and `dump` tools.** `stat` reports space by holder: readers, checkpoint, retained roots, garbage.
- **A C ABI and a Node binding** for the raw kernel, so it serves projects that aren't elmdb.
- **An LMDB importer** as a separate tool that reads through liblmdb and bulk-loads.
- **Order-preserving codecs** for integers, floats, strings and tuples: the encodings `elmdb-wire` already has.

**What it doesn't try to be:** file-compatible with LMDB, a server, or a SQL engine.

**Licence.** MIT or Apache-2.0, with no C dependency and no third-party notice to ship.

**The name.** `lmdb-rust` signals the lineage. Two things argue for a name of its own before others depend on it: the file format isn't LMDB's, and the journal makes the commit model different from LMDB's in the one way LMDB users rely on most.
