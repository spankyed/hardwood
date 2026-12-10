# Claims

<!-- Written by `cargo xtask claims --write` from `xtask/src/claims.rs` and the `// holds:` lines in the tree. `cargo xtask check` fails when this file is not what they give. -->

What the design says holds, by the stage whose gate needs it, and what in the tree holds each so far. [repository.md](repository.md) says how a claim comes to be held; [plan.md](plan.md) says what each stage builds.

Stage 2 is in progress.

## Stage 0 · Measure and model

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `baseline.durable-commit` | LMDB as elmdb v2 uses it is read for a small durable commit, alone and from four processes at once. | a record | `records/baseline.durable-commit.md` |
| `baseline.streamed-reply` | LMDB as elmdb v2 uses it is read for a streamed reply of 240 flushes ending at 19 KiB, as the app writes one today and as a caller would write one with no workaround. | a record | `records/baseline.streamed-reply.md` |
| `baseline.step` | LMDB as elmdb v2 uses it is read for an apack-state step with three nested units and ten handlers. | a record | `records/baseline.step.md` |
| `baseline.drop-index` | LMDB as elmdb v2 uses it is read for dropping a large index. | a record | `records/baseline.drop-index.md` |
| `baseline.range-count` | LMDB as elmdb v2 uses it is read for a count over a range. | a record | `records/baseline.range-count.md` |
| `baseline.point-read` | LMDB as elmdb v2 uses it is read for a point read among keys that share long prefixes. | a record | `records/baseline.point-read.md` |
| `journal.volume` | On a trace shaped like apack's production file, the journal's bytes per commit are below what the data file would have written for the same commits. | a record | `records/journal.volume.md` |
| `page.size` | The page size is chosen from readings at 4, 8 and 16 KiB on Apple Silicon. | a record | `records/page.size.md` |
| `commit.durable-prefix` | Any crash opens to a committed prefix no older than the last durable acknowledgement, with a writer dying at any step of commit, checkpoint or recovery. | a model | `crates/models/src/journal.rs` |
| `commit.durable-after-sync` | No commit is acknowledged durable, or published as durable by a recovery, before its journal record is synced, and a snapshot gives its sequence number, so output can be held until what it read is durable. | a model | `crates/models/src/held.rs`, `crates/models/src/journal.rs`, `crates/models/src/publish.rs` |
| `reclaim.no-reuse-under-holder` | No page is reused while a holder can read it: a reader, a lease, a checkpoint or a retained root. | a model | `crates/models/src/linking.rs`, `crates/models/src/reclaim.rs` |
| `stamp.covers-change` | Where `changed_since(range, S)` says no, the range holds what it held at snapshot S, across leaf removal, range delete and root swap. | a model | `crates/models/src/stamps.rs` |
| `checkpoint.stalled-blocks-none` | A checkpointer stalled or dead at any step keeps no other process from checkpointing. | a model | `crates/models/src/journal.rs` |
| `open.syncs-nothing` | An open syncs nothing, and where it has nothing to replay it writes nothing but zeros past where reading stopped, over what a write it found cut short left there. | a model | `crates/models/src/journal.rs` |
| `commit.unfinished-never-replayed` | A transaction whose commit record is missing is never replayed, in whole or in part, and what it wrote to the journal is written over. | a model | `crates/models/src/journal.rs` |
| `sequence.never-reissued` | A sequence number is never issued twice, across any recovery. | a model | `crates/models/src/journal.rs` |
| `replay.spares-staged-extents` | Replay never gives a commit an extent a staged value was written into, or one a writer still there is filling, a commit it replays reads what was linked there, a fall back included, and no extent is left held by a writer that is gone. | a model | `crates/models/src/staging.rs` |
| `os.barrier-fsync-cost.macos` | `F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS. | a record | `records/os.barrier-fsync-cost.macos.md` |
| `os.view-write.windows` | On Windows, a page written through a mapped view is what another process's view of the file holds. | a run on the system | `crates/probes/tests/views.rs` |
| `os.reserve-grow.windows` | On Windows, a reserved address range comes to cover a file that has grown without remapping what was mapped. | a run on the system | `crates/probes/tests/views.rs` |
| `os.lock-release.windows` | On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-release.windows` | On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here. | a record | `records/os.lock-release.windows.md` |
| `os.lock-per-open.linux` | On Linux, an open-file-description lock is refused to a second open of the file in the same process, is kept when another open of the file is closed, and is released soon after its process is killed, unless a child inherited the descriptor. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-per-open.macos` | On macOS, a `flock` lock is refused to a second open of the file in the same process, is kept when another open of the file is closed, and is released soon after its process is killed, unless a child inherited the descriptor. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-per-open.windows` | On Windows, a `LockFileEx` lock is refused to a second open of the file in the same process, is kept when another open of the file is closed, and is not kept by a child of the process that took it. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-shared.linux` | On Linux, an open-file-description lock is held shared by any number of opens, is refused exclusively while one of them holds it, is given exclusively once the last has unlocked it or soon after the last is killed, and held exclusively is refused to one that asks for it shared. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-shared.macos` | On macOS, a `flock` lock is held shared by any number of opens, is refused exclusively while one of them holds it, is given exclusively once the last has unlocked it or soon after the last is killed, and held exclusively is refused to one that asks for it shared. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-shared.windows` | On Windows, a `LockFileEx` lock is held shared by any number of opens, is refused exclusively while one of them holds it, is given exclusively once the last has unlocked it or soon after the last is killed, and held exclusively is refused to one that asks for it shared. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-unlock.linux` | On Linux, an open-file-description lock is free as soon as it is unlocked, whatever children its process is starting. One that is closed and not unlocked can stay held until a child that was being started has replaced itself. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-unlock.macos` | On macOS, a `flock` lock is free as soon as it is unlocked, whatever children its process is starting. One that is closed and not unlocked can stay held until a child that was being started has replaced itself. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-unlock.windows` | On Windows, a `LockFileEx` lock is free as soon as it is unlocked, whatever children its process is starting. | a run on the system | `crates/probes/tests/locks.rs` |
| `reader.expired-reads-nothing-reused` | A reader whose lease has expired never returns bytes of a page that was reused. | a model | `crates/models/src/reclaim.rs` |

## Stage 1 · Tree and page store

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `commit.a-waiting-writer-commits` | A writer that waits for the writer lock commits at some time unless it dies, and a checkpointer that waits for it appends its record, once deaths stop, if the lock is given to each that waits. | a model | `crates/models/src/progress.rs` |
| `journal.old-end-is-deleted` | The journal's oldest segment, once it is not the only one and with no cursor holding it short of the retention cap, is deleted at some time, however fast commits come and the journal rolls, once deaths stop and if the writer lock is given to each that waits. | a model | `crates/models/src/progress.rs` |
| `open.every-opener-opens` | A process that begins to open is open at some time unless it dies, once deaths and restarts stop, if a lock that is waited for is given to each that waits. | a model | `crates/models/src/session.rs` |
| `open.recovers-or-joins` | A process has the database open only after a recovery that finished on a machine that has not restarted since, and no recovery runs while another process has it open, whatever the order of opens, deaths and restarts. | a model | `crates/models/src/session.rs` |
| `poison.recovers-with-processes-attached` | After a sync fails, recovery runs with every process still attached: no read is given that it had its hands on, no commit is made by a process attached before it or to a state it is part-way through, and it waits for no process that is idle. | a model | `crates/models/src/poison.rs` |
| `sync.failed-is-not-believed` | Nothing is acknowledged durable on the strength of a sync of bytes an earlier sync failed on: after a failed sync, every page since the last checkpoint and the journal's unsynced stretch are written again before a sync of them counts. | a model | `crates/models/src/failed_sync.rs` |
| `os.lock-file-removed.linux` | On Linux, a file is removed while other processes have it open, mapped and locked; they go on using it, and its name is gone at once. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-file-removed.macos` | On macOS, a file is removed while other processes have it open, mapped and locked; they go on using it, and its name is gone at once. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-file-removed.windows` | On Windows, a file every open of which shares deletion is removed while another process has it open and locked, and that process goes on using it. Whether it is removed while mapped is read here, and the design does not lean on it. | a run on the system | `crates/probes/tests/locks.rs` |
| `os.lock-range.windows` | On Windows, a `LockFileEx` lock refuses `ReadFile` and `WriteFile` of the bytes it covers to every other handle and leaves a mapped view alone; taken on a byte past the data, it refuses nothing but another lock. | a run on the system | `crates/probes/tests/views.rs` |
| `tree.matches-reference` | The tree answers as an ordered map does on any sequence of operations, savepoints and rollbacks included. | a simulation | `crates/checks/tests/kernel.rs` |
| `tree.matches-lmdb` | The tree answers as LMDB does on any sequence of operations both have. | a simulation | `crates/checks/tests/lmdb.rs`, only where `unix`: on every system by stage 5's gate |
| `summary.exact` | Counts and registered summaries equal a plain scan after any sequence of operations. | a simulation | `crates/checks/tests/kernel.rs` |
| `space.every-page-accounted` | Every page is exactly one of the file's own, reached from the newest commit, waiting, or free, and no page a held commit reaches is free. | a simulation | `crates/checks/tests/kernel.rs`, `crates/checks/tests/session.rs` |
| `space.said-as-a-chain` | What a commit says of the space is a chain of pages each a change: a writer that follows has what the newest commit said, a recovery to either checkpoint held reads no page of its chain written over, and every commit writes a page of it. | a model | `crates/models/src/space_log.rs` |
| `space.said-as-a-chain` | What a commit says of the space is a chain of pages each a change: a writer that follows has what the newest commit said, a recovery to either checkpoint held reads no page of its chain written over, and every commit writes a page of it. | a simulation | `crates/checks/tests/kernel.rs` |
| `space.chain-bounded` | A chain's pages after its whole and before the newest commit's are fewer than its whole's, and no page of it goes past the end of the file while a page is free. | a simulation | `crates/checks/tests/kernel.rs` |
| `space.commit-in-runs` | A commit's pages are taken from free space in runs: all in one where a free extent holds them, and in no more than the free space forces where none does. | a simulation | `crates/checks/tests/kernel.rs` |
| `hash.official-vectors` | BLAKE3 and CRC32C as the kernel has them give what their official test vectors give, at every length the vectors have. | a simulation | `crates/checks/tests/hashes.rs` |
| `file.any-bytes-safe` | No file contents cause a panic, undefined behaviour or an allocation the file's size does not bound. | a fuzz target | `fuzz/fuzz_targets/any_bytes.rs` |
| `format.golden` | Every on-disk encoding has golden bytes, and a changed byte without a version change fails. | a simulation | `crates/checks/tests/golden.rs` |
| `durable.answered-by-its-epoch` | A sequence number held through any number of recoveries is answered durable if and only if its commit is in the history: a number a recovery lost is never answered durable, nor a kept one lost. | a model | `crates/models/src/epochs.rs` |
| `durable.answered-by-a-sync` | A number held through a recovery is answered, durable or lost, by syncs alone, with nothing committed after it: a session a recovery began appends its epoch commit at its first sync if no write has. | a model | `crates/models/src/epochs.rs` |
| `reader.starts` | A reader that starts and is not stopped for a lease's time has its snapshot at some time, however long commits and expiries go on, if it and the writer are each run while they have a step to take. | a model | `crates/models/src/reclaim.rs` |
| `reader.lease-bounds-what-is-held` | No reader holds a snapshot back past its lease: a slot behind the newest commit whose lease has run out may be marked expired, one given to a reader that was starting and has not seen it among them. | a model | `crates/models/src/reclaim.rs` |

## Stage 2 · Commit protocol

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `commit.durable-prefix` | Any crash opens to a committed prefix no older than the last durable acknowledgement, with a writer dying at any step of commit, checkpoint or recovery. | a simulation | `crates/checks/tests/crash.rs` |
| `commit.durable-after-sync` | No commit is acknowledged durable, or published as durable by a recovery, before its journal record is synced, and a snapshot gives its sequence number, so output can be held until what it read is durable. | a simulation | `crates/checks/tests/attached.rs`, `crates/checks/tests/session.rs` |
| `reclaim.no-reuse-under-holder` | No page is reused while a holder can read it: a reader, a lease, a checkpoint or a retained root. | a simulation | `crates/checks/tests/attached.rs`, `crates/checks/tests/leases.rs` |
| `checkpoint.stalled-blocks-none` | A checkpointer stalled or dead at any step keeps no other process from checkpointing. | a simulation | `crates/checks/tests/attached.rs` |
| `checkpoint.vouches-for-its-pages` | A checkpoint rests on no page whose write-back failed and was told to nobody living: what was answered durable is there after the pages are let go of, whichever process took however many checkpoints since. | a model | `crates/models/src/pages.rs` |
| `checkpoint.vouches-for-its-pages` | A checkpoint rests on no page whose write-back failed and was told to nobody living: what was answered durable is there after the pages are let go of, whichever process took however many checkpoints since. | a simulation | `crates/checks/tests/attached.rs` |
| `recovery.finds-what-was-published` | While at most one published checkpoint does not verify since the last fall back, a recovery finds one that does, and starts from none whose pages are another commit's: a checkpoint never published hides none that was, and is believed by nobody. | a model | `crates/models/src/stands.rs` |
| `recovery.finds-what-was-published` | While at most one published checkpoint does not verify since the last fall back, a recovery finds one that does, and starts from none whose pages are another commit's: a checkpoint never published hides none that was, and is believed by nobody. | a simulation | `crates/checks/tests/attached.rs` |
| `open.syncs-nothing` | An open syncs nothing, and where it has nothing to replay it writes nothing but zeros past where reading stopped, over what a write it found cut short left there. | a simulation | `crates/checks/tests/opening.rs` |
| `commit.unfinished-never-replayed` | A transaction whose commit record is missing is never replayed, in whole or in part, and what it wrote to the journal is written over. | a simulation | `crates/checks/tests/session.rs` |
| `sequence.never-reissued` | A sequence number is never issued twice, across any recovery. | a simulation | `crates/checks/tests/session.rs` |
| `open.recovers-or-joins` | A process has the database open only after a recovery that finished on a machine that has not restarted since, and no recovery runs while another process has it open, whatever the order of opens, deaths and restarts. | a simulation | `crates/checks/tests/opening.rs` |
| `poison.recovers-with-processes-attached` | After a sync fails, recovery runs with every process still attached: no read is given that it had its hands on, no commit is made by a process attached before it or to a state it is part-way through, and it waits for no process that is idle. | a simulation | `crates/checks/tests/attached.rs` |
| `sync.failed-is-not-believed` | Nothing is acknowledged durable on the strength of a sync of bytes an earlier sync failed on: after a failed sync, every page since the last checkpoint and the journal's unsynced stretch are written again before a sync of them counts. | a simulation | `crates/checks/tests/attached.rs`, `crates/checks/tests/session.rs` |
| `replay.equals-live` | Recovering from any checkpoint and the journal after it gives the keys and values of the live state. | a simulation | `crates/checks/tests/session.rs` |
| `durable.answered-by-its-epoch` | A sequence number held through any number of recoveries is answered durable if and only if its commit is in the history: a number a recovery lost is never answered durable, nor a kept one lost. | a simulation | `crates/checks/tests/attached.rs`, `crates/checks/tests/session.rs` |
| `durable.answered-by-a-sync` | A number held through a recovery is answered, durable or lost, by syncs alone, with nothing committed after it: a session a recovery began appends its epoch commit at its first sync if no write has. | a simulation | `crates/checks/tests/attached.rs` |
| `reader.expired-reads-nothing-reused` | A reader whose lease has expired never returns bytes of a page that was reused. | a simulation | `crates/checks/tests/readers.rs` |
| `death.leaves-nothing` | A process killed at any step of commit, checkpoint or recovery, with others waiting, leaves nothing a person must clear, on Linux, macOS and Windows. | a run on the system | `crates/probes/tests/kill.rs` |
| `tracked.misses-nothing` | If running a tracked read again after a commit gives a different result, its ranges meet that commit's dirty ranges. | a model | `crates/models/src/tracked.rs` |
| `use.step` | An apack-state step, three units nested and undone by an error, is one write with savepoints. | an exemplar | `crates/exemplars/tests/step.rs` |
| `use.output-gate` | What a step says is held until `durable(seq)` and released by it, with no mode chosen at open. | an exemplar | `crates/exemplars/tests/output_gate.rs` |
| `use.several-processes` | A writer, readers and a backup in separate processes share one database, and each hears the others' commits without polling. | an exemplar | `crates/exemplars/tests/several_processes.rs` |
| `use.count-and-page` | A count, an offset and the page after a cursor are each a seek. | an exemplar | `crates/exemplars/tests/count_and_page.rs` |

## Stage 3 · Reads that know what they read

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `stamp.covers-change` | Where `changed_since(range, S)` says no, the range holds what it held at snapshot S, across leaf removal, range delete and root swap. | a simulation | `crates/checks/tests/owed.rs`, `crates/checks/tests/tracked.rs` |
| `tracked.misses-nothing` | If running a tracked read again after a commit gives a different result, its ranges meet that commit's dirty ranges. | a simulation | `crates/checks/tests/tracked.rs` |
| `feed.passes-nothing` | A consumer reading the journal after its cursor is given every commit after it, or is told the journal no longer holds them; none processes a commit twice; and one whose cursor is within the cap is never told so. | a model | `crates/models/src/feed.rs` |
| `feed.passes-nothing` | A consumer reading the journal after its cursor is given every commit after it, or is told the journal no longer holds them; none processes a commit twice; and one whose cursor is within the cap is never told so. | a simulation | `crates/checks/tests/feed.rs` |
| `use.live-query` | A watch runs again when what it read changed and at no other time, whichever process made the change. | an exemplar | `crates/exemplars/tests/live_query.rs` |
| `use.feed-cursor` | A consumer reads the feed 500 changes at a time and keeps its cursor in the commit that holds what it derived: each change is processed once. | an exemplar | `crates/exemplars/tests/feed_cursor.rs` |

## Stage 4 · Staged values and space

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `replay.spares-staged-extents` | Replay never gives a commit an extent a staged value was written into, or one a writer still there is filling, a commit it replays reads what was linked there, a fall back included, and no extent is left held by a writer that is gone. | a simulation | `crates/checks/tests/staged.rs` |
| `os.punch-hole-under-map.macos` | On macOS, punching a hole in a file leaves a live shared mapping of it valid and every other page as it was. | a run on the system | `crates/probes/tests/punch.rs` |
| `os.punch-hole-under-map.windows` | On Windows, zeroing a range of a sparse file leaves a live mapped view of it valid and every other page as it was. | a run on the system | `crates/probes/tests/punch.rs` |
| `value.append-writes-its-tail` | An append to a value longer than a cell writes what it adds, the value's last page and a head, and now and then merges runs it wrote before: never the pages the value had before it was first appended to, and over many appends no more than twice the pages added times the logarithm of their number. | a simulation | `crates/checks/tests/appends.rs` |
| `use.streamed-reply` | A streamed reply is 240 appends to one value that ends at 19 KiB, each a commit that writes its new bytes. | an exemplar | `crates/exemplars/tests/streamed_reply.rs` |
| `use.text-index` | A text-indexed write adds small keys to a delta tree, a fold moves them into a segment, and every answer is the same bits before the fold and after. | an exemplar | `crates/exemplars/tests/text_index.rs` |
| `use.restore-while-open` | Backup, restore, reset and bulk load each run while other processes have the database open. | an exemplar | `crates/exemplars/tests/restore_while_open.rs` |

## Stage 5 · The kernel, whole

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `stamp.yes-is-owed` | Where `changed_since(range, S)` says yes, the range meets a leaf written since S, or an entry whose keys changed since S: by a split, a neighbour removed or cut out, a join written as one page, or a root swapped or giving way. | a model | `crates/models/src/stamps.rs` |
| `stamp.yes-is-owed` | Where `changed_since(range, S)` says yes, the range meets a leaf written since S, or an entry whose keys changed since S: by a split, a neighbour removed or cut out, a join written as one page, or a root swapped or giving way. | a simulation | `crates/checks/tests/owed.rs` |
| `open.writes-nothing` | An open of a directory whose system refuses every write, growth, lock file and sync answers reads of the newest commit made durable, a writer killed before its close among them, and asks the system for none of those; every write through it is refused. A read during which a writer through another mount moved its checkpoints past the read's is answered that it expired, and a read that met a page written wrong under a checkpoint still the newest or the one before is answered that the page is damaged: never the one for the other. | a model | `crates/models/src/read_only.rs` |
| `open.writes-nothing` | An open of a directory whose system refuses every write, growth, lock file and sync answers reads of the newest commit made durable, a writer killed before its close among them, and asks the system for none of those; every write through it is refused. A read during which a writer through another mount moved its checkpoints past the read's is answered that it expired, and a read that met a page written wrong under a checkpoint still the newest or the one before is answered that the page is damaged: never the one for the other. | a simulation | nothing yet |
| `reader.believes-what-it-summed` | A live reader, through the store its hold's readers share, is answered only whole pages of its snapshot, and is never refused a page for want of room or read past the end of the file. A page is spared its sum only where its parent names the checksum and the stamp summed whole there, so one written wrong at a number used again is summed when it is read. A page that rots after it was summed is not held: it is not summed again while it is believed. | a model | `crates/models/src/shared_store.rs` |
| `reader.believes-what-it-summed` | A live reader, through the store its hold's readers share, is answered only whole pages of its snapshot, and is never refused a page for want of room or read past the end of the file. A page is spared its sum only where its parent names the checksum and the stamp summed whole there, so one written wrong at a number used again is summed when it is read. A page that rots after it was summed is not held: it is not summed again while it is believed. | a simulation | nothing yet |
| `reader.damage-refuses-what-reaches-it` | A page that fails its sum refuses the reads that reach it and no others: a live reader is answered the damage, any other that it expired, and nothing is poisoned of the store its hold's readers share. | a model | `crates/models/src/shared_store.rs` |
| `reader.damage-refuses-what-reaches-it` | A page that fails its sum refuses the reads that reach it and no others: a live reader is answered the damage, any other that it expired, and nothing is poisoned of the store its hold's readers share. | a simulation | nothing yet |
| `unit.reads-hold` | A unit held across calls becomes a write only if no commit since its snapshot changed what it read, by the journal while it holds those commits and by stamps after; a unit whose snapshot expired reads nothing more; a second unit of a thread that writes while the first holds the writer is refused; and one dropped is given up. | a model | `crates/models/src/unit.rs` |
| `unit.reads-hold` | A unit held across calls becomes a write only if no commit since its snapshot changed what it read, by the journal while it holds those commits and by stamps after; a unit whose snapshot expired reads nothing more; a second unit of a thread that writes while the first holds the writer is refused; and one dropped is given up. | a simulation | `crates/checks/tests/units.rs` |
| `speed.reads-no-slower` | A point read and a range scan through the door are no slower than LMDB's baselines. | a record | nothing yet |
| `speed.durable-commit-faster` | A small durable commit, alone and from four processes, is faster than LMDB's baseline. | a record | `records/speed.durable-commit-faster.md` |
| `speed.step-and-reply` | The step and the streamed reply, as their exemplars, are faster than LMDB's baselines for them. | a record | nothing yet |
| `cost.commit-by-what-it-changed` | What a commit does is bounded by what it changed and never by the file: the pages it writes, the sums it takes, the rows it hashes and the free extents it looks at are each bounded by the pages and the rows it changed, with the tree's height where a path is walked, whatever the file's size, the free extents it holds, the pages that wait and the rows it left alone. | a simulation | nothing yet |
| `cost.page-written-once` | A write writes a page it changed no more than once at each spill and once at its commit, sums it once each time it writes it, and gives the system pages that lie one after another in one call. | a simulation | nothing yet |
| `cost.write-begins-without-a-listing` | A write begins without asking the system which processes there are, unless one has attached or gone since a writer last asked: what beginning costs does not grow with the files in the directory or the journal's segments. | a model | `crates/models/src/membership.rs` |
| `cost.write-begins-without-a-listing` | A write begins without asking the system which processes there are, unless one has attached or gone since a writer last asked: what beginning costs does not grow with the files in the directory or the journal's segments. | a simulation | nothing yet |
| `durable.one-sync-at-a-time` | Across processes one sync of the journal is in flight at a time, but for one a holder that died began, and a commit waited for is answered in under two syncs however many processes wait; the durable number is never past what the medium holds, and no sync is begun that notes nothing past it. | a model | `crates/models/src/group_sync.rs` |
| `durable.one-sync-at-a-time` | Across processes one sync of the journal is in flight at a time, but for one a holder that died began, and a commit waited for is answered in under two syncs however many processes wait; the durable number is never past what the medium holds, and no sync is begun that notes nothing past it. | a simulation | nothing yet |
| `cost.one-sync-a-round` | A round of waiting for durability asks the system to sync each journal segment the commits it makes durable lie in, once, and the data file not at all, however many commits that is; a commit asks for no sync of its own, and a checkpoint's syncs are the checkpoint's. | a simulation | nothing yet |
| `cost.snapshot-opens-nothing` | A snapshot begun in a process that has begun one before opens no file and maps none. | a simulation | nothing yet |

## Withdrawn

| Claim | Said | Why it is not claimed |
| --- | --- | --- |
| `derived.equals-rebuild` | A tree that is not journaled, brought forward by stamp after any crash, equals its rebuild from the trees it is derived from. | Every tree is journaled now, so none is brought forward after a crash. That an index equals its rebuild is elmdb's to check. |
| `format.second-reader` | A second reader, written from the format specification alone, passes the golden files. | It was the gate of a stage that is not being built until someone asks for what it held. The format specification and the golden files are still built, in stage 5. |
