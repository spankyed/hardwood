# Claims

<!-- Written by `cargo xtask claims --write` from `xtask/src/claims.rs` and the `// holds:` lines in the tree. `cargo xtask check` fails when this file is not what they give. -->

What the design says holds, by the stage whose gate needs it, and what in the tree holds each so far. [repository.md](repository.md) says how a claim comes to be held; [plan.md](plan.md) says what each stage builds.

Stage 0 is in progress.

## Stage 0 · Measure and model

0 of 24 held.

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `baseline.durable-commit` | LMDB as elmdb v2 uses it is read for a small durable commit, alone and from four processes at once. | a record | nothing yet |
| `baseline.streamed-reply` | LMDB as elmdb v2 uses it is read for a streamed reply: 41 appends to a 19 KiB field. | a record | nothing yet |
| `baseline.step` | LMDB as elmdb v2 uses it is read for an apack-state step with three nested units and ten handlers. | a record | nothing yet |
| `baseline.drop-index` | LMDB as elmdb v2 uses it is read for dropping a large index. | a record | nothing yet |
| `baseline.range-count` | LMDB as elmdb v2 uses it is read for a count over a range. | a record | nothing yet |
| `baseline.point-read` | LMDB as elmdb v2 uses it is read for a point read among keys that share long prefixes. | a record | nothing yet |
| `journal.volume` | On a trace shaped like apack's production file, the journal's bytes per commit are below what the data file would have written for the same commits. | a record | nothing yet |
| `page.size` | The page size is chosen from readings at 4, 8 and 16 KiB on Apple Silicon. | a record | nothing yet |
| `commit.durable-prefix` | Any crash opens to a committed prefix no older than the last durable acknowledgement, with a writer dying at any step of commit, checkpoint or recovery. | a model | nothing yet |
| `commit.durable-after-sync` | No commit is acknowledged durable before its journal record is synced, and a snapshot gives its sequence number, so output can be held until what it read is durable. | a model | nothing yet |
| `reclaim.no-reuse-under-holder` | No page is reused while a holder can read it: a reader, a lease, a checkpoint or a retained root. | a model | nothing yet |
| `stamp.covers-change` | Where `changed_since(range, S)` says no, the range holds what it held at snapshot S, across leaf removal, range delete and root swap. | a model | nothing yet |
| `sequence.never-reissued` | A sequence number is never issued twice, across any recovery. | a model | nothing yet |
| `replay.spares-staged-extents` | Replay never allocates over an extent a staged big value has reserved. | a model | nothing yet |
| `os.barrier-fsync-cost.macos` | `F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS. | a record | nothing yet |
| `os.punch-hole-under-map.macos` | On macOS, punching a hole in a file leaves a live shared mapping of it valid and every other page as it was. | a run on the system | nothing yet |
| `os.punch-hole-under-map.windows` | On Windows, zeroing a range of a sparse file leaves a live mapped view of it valid and every other page as it was. | a run on the system | nothing yet |
| `os.view-write.windows` | On Windows, a page written through a mapped view is what another process's view and a later `ReadFile` give. | a run on the system | nothing yet |
| `os.reserve-grow.windows` | On Windows, a reserved address range comes to cover a file that has grown without remapping what was mapped. | a run on the system | nothing yet |
| `os.lock-release.windows` | On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here. | a run on the system | nothing yet |
| `os.lock-release.windows` | On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here. | a record | nothing yet |
| `os.lock-per-open.linux` | On Linux, an open-file-description lock is refused to a second open of the file in the same process, and is released when its process is killed. | a run on the system | nothing yet |
| `os.lock-per-open.macos` | On macOS, a `flock` lock is refused to a second open of the file in the same process, and is released when its process is killed. | a run on the system | nothing yet |
| `os.lock-per-open.windows` | On Windows, a `LockFileEx` lock is refused to a second open of the file in the same process. | a run on the system | nothing yet |

## Stage 1 · Tree and page store

0 of 6 held.

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `tree.matches-reference` | The tree answers as an ordered map does on any sequence of operations, savepoints and rollbacks included. | a simulation | nothing yet |
| `tree.matches-lmdb` | The tree answers as LMDB does on any sequence of operations both have. | a simulation | nothing yet |
| `summary.exact` | Counts and registered summaries equal a plain scan after any sequence of operations. | a simulation | nothing yet |
| `space.every-page-accounted` | Every page is exactly one of meta, reachable from a held root, queued, or free. | a simulation | nothing yet |
| `file.any-bytes-safe` | No file contents cause a panic, undefined behaviour or an allocation the file's size does not bound. | a fuzz target | nothing yet |
| `format.golden` | Every on-disk encoding has golden bytes, and a changed byte without a version change fails. | a simulation | nothing yet |

## Stage 2 · Commit protocol

0 of 9 held.

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `commit.durable-prefix` | Any crash opens to a committed prefix no older than the last durable acknowledgement, with a writer dying at any step of commit, checkpoint or recovery. | a simulation | nothing yet |
| `commit.durable-after-sync` | No commit is acknowledged durable before its journal record is synced, and a snapshot gives its sequence number, so output can be held until what it read is durable. | a simulation | nothing yet |
| `reclaim.no-reuse-under-holder` | No page is reused while a holder can read it: a reader, a lease, a checkpoint or a retained root. | a simulation | nothing yet |
| `stamp.covers-change` | Where `changed_since(range, S)` says no, the range holds what it held at snapshot S, across leaf removal, range delete and root swap. | a simulation | nothing yet |
| `sequence.never-reissued` | A sequence number is never issued twice, across any recovery. | a simulation | nothing yet |
| `replay.spares-staged-extents` | Replay never allocates over an extent a staged big value has reserved. | a simulation | nothing yet |
| `replay.equals-live` | Recovering from any checkpoint and the journal after it gives the keys and values of the live state. | a simulation | nothing yet |
| `reader.expired-reads-nothing-reused` | A reader whose lease has expired never returns bytes of a page that was reused. | a simulation | nothing yet |
| `death.leaves-nothing` | A process killed at any step of commit, checkpoint or recovery, with others waiting, leaves nothing a person must clear, on Linux, macOS and Windows. | a run on the system | nothing yet |

## Stage 3 · Under v2, storage crate only

0 of 2 held.

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `speed.reads-no-slower` | Behind elmdb v2's storage seam, reads are no slower than LMDB's. | a record | nothing yet |
| `speed.durable-commit-faster` | Behind elmdb v2's storage seam, a durable commit is faster than LMDB's. | a record | nothing yet |

## Stage 5 · v3: trees reach the layers

0 of 1 held.

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `tracked.misses-nothing` | If running a tracked read again after a commit gives a different result, its ranges meet that commit's dirty ranges. | a simulation | nothing yet |

## Stage 7 · Ecosystem

0 of 1 held.

| Claim | Says | Needs | Held by |
| --- | --- | --- | --- |
| `format.second-reader` | A second reader, written from the format specification alone, passes the golden files. | a simulation | nothing yet |
