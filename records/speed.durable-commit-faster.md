# speed.durable-commit-faster

A small durable commit, alone and from four processes, is faster than LMDB's baseline.

**Reading: A small durable commit alone 1.18 ms on the door against 2.60 ms on LMDB (0.45 of LMDB's); A small durable commit from 4 processes at once 2.88 ms on the door against 7.50 ms on LMDB (0.38 of LMDB's); from 4 at once, 1145 commits a second between them on the door and 529 on LMDB.**

| | |
| --- | --- |
| What was timed | On each, what `baseline.durable-commit` reads of LMDB: one commit, from beginning its write to the return of what makes it durable, putting one row, a 100-byte value under a 20-byte key, into a tree of 100000 such rows; then the same from 4 processes at once. LMDB's is made durable as elmdb's durability gate makes a strict commit: under a file lock, `mdb_env_sync` with force, a slot written to a file beside the data, and that file synced. The door's is `Db::write` and then `Db::wait_durable` of its commit, answered durable. LMDB's run comes first and the door's after, each in a directory of its own; the first 20 rounds of each run are not kept, and 200 are |
| Program | `hardwood-measure`, in `crates/measure` |
| The door | `hardwood`, in `crates/hardwood`, opened with no options: every sync it makes is made |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Command | `cargo run --release -p hardwood-measure -- speed-durable-commit --record --loaded` |
| Commit | `1e05929` |
| Machine | Apple M1 (Virtual), VirtualMac2,1; a runner hosted by GitHub, image `macos26`: a virtual machine, whose disk is its host's to flush and whose neighbours are not in the load below |
| System | macOS 26.7.2 (25G332) |
| Volume | /dev/disk2s5 (apfs) |
| Load | 0.75, 15.11, 13.85 over the last 1, 5 and 15 minutes, on 3 cores |
| Read | 2026-12-08 |
| A small durable commit alone | The door: 1.18 ms at the median, 1.48 ms for nine in ten, 2.06 ms at most. LMDB: 2.60 ms at the median, 4.50 ms for nine in ten, 34.74 ms at most. It holds. |
| A small durable commit from 4 processes at once | The door: 2.88 ms at the median, 4.44 ms for nine in ten, 11.22 ms at most. LMDB: 7.50 ms at the median, 10.00 ms for nine in ten, 70.93 ms at most. It holds. |

This is a commit made durable on each, against the same clock: on LMDB two syncs, the data file and the slot, and on the door what its journal needs. Each figure is held to the claim by its median, the door's less than LMDB's; the spread is in its row. The rates count every commit of all the processes, the ones not kept included, over the time from telling them to go until the last had finished.
