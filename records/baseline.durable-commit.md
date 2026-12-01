# baseline.durable-commit

LMDB as elmdb v2 uses it is read for a small durable commit, alone and from four processes at once.

**Reading: alone, a small durable commit took 9.95 ms at the median of 200; from 4 processes at once it took 38.31 ms at the median, 90 commits a second between them.**

| | |
| --- | --- |
| What was timed | One commit, from beginning its write transaction to the return of the sync that seals it. The commit puts one row, a 100-byte value under a 20-byte key, into a tree of 100000 such rows, with LMDB opened `MDB_NOSYNC` as elmdb opens it. It is then made durable the way elmdb's durability gate does for a strict commit: under a file lock that holds other processes out, `mdb_env_sync` with force, a 4096-byte slot written to a file beside the data, and that file synced. The first 20 rounds of each run are not kept |
| Alone | 9.95 ms at the median, 15.97 ms for nine in ten, 28.08 ms at most |
| From 4 processes at once | 38.31 ms at the median, 75.07 ms for nine in ten, 353.38 ms at most; 90 commits a second between them, which is every commit of all 4, the ones not kept included, over the time from telling them to go until the last had finished, so fewer than 4 were committing toward the end |
| Program | `hardwood-measure`, in `crates/measure` |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Follows | elmdb at `dbee3136`: `crates/elmdb-lmdb/src/env.rs` for how LMDB is opened, `crates/elmdb-storage/src/durability.rs` for how a commit is made durable |
| Command | `cargo run --release -p hardwood-measure -- durable-commit --record --loaded` |
| Commit | `ab7cebf` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Volume | /dev/disk3s5 (apfs) |
| Load | 72.95, 57.49, 48.49 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

This is LMDB with elmdb's settings and elmdb's two syncs for a durable commit, and nothing of elmdb above them: no rows packed, no indexes kept, no commit log. A commit through elmdb itself costs more. It is the floor a kernel under elmdb is compared with. Two things elmdb's gate does while sealing are left out, each small beside two syncs: it reads the active meta page, and it reads both slots of the file beside the data before it writes one.
