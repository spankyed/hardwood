# speed.durable-commit-faster

A small durable commit, alone and from four processes, is faster than LMDB's baseline.

**Reading: A small durable commit alone 4.07 ms on the door against 8.97 ms on LMDB (0.45 of LMDB's); A small durable commit from 4 processes at once 16.03 ms on the door against 30.96 ms on LMDB (0.52 of LMDB's); from 4 at once, 236 commits a second between them on the door and 124 on LMDB.**

| | |
| --- | --- |
| What was timed | On each, what `baseline.durable-commit` reads of LMDB: one commit, from beginning its write to the return of what makes it durable, putting one row, a 100-byte value under a 20-byte key, into a tree of 100000 such rows; then the same from 4 processes at once. LMDB's is made durable as elmdb's durability gate makes a strict commit: under a file lock, `mdb_env_sync` with force, a slot written to a file beside the data, and that file synced. The door's is `Db::write` and then `Db::wait_durable` of its commit, answered durable. LMDB's run comes first and the door's after, each in a directory of its own; the first 20 rounds of each run are not kept, and 200 are |
| Program | `hardwood-measure`, in `crates/measure` |
| The door | `hardwood`, in `crates/hardwood`, opened with no options: every sync it makes is made |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Command | `cargo run --release -p hardwood-measure -- speed-durable-commit --record --loaded` |
| Commit | `f7a3670` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Volume | /dev/disk3s5 (apfs) |
| Load | 10.67, 10.68, 12.15 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-10 |
| A small durable commit alone | The door: 4.07 ms at the median, 5.08 ms for nine in ten, 11.76 ms at most. LMDB: 8.97 ms at the median, 12.46 ms for nine in ten, 20.12 ms at most. It holds. |
| A small durable commit from 4 processes at once | The door: 16.03 ms at the median, 20.03 ms for nine in ten, 41.89 ms at most. LMDB: 30.96 ms at the median, 56.04 ms for nine in ten, 158.13 ms at most. It holds. |

This is a commit made durable on each, against the same clock: on LMDB two syncs, the data file and the slot, and on the door what its journal needs. Each figure is held to the claim by its median, the door's less than LMDB's; the spread is in its row. The rates count every commit of all the processes, the ones not kept included, over the time from telling them to go until the last had finished.
