# baseline.range-count

LMDB as elmdb v2 uses it is read for a count over a range.

**Reading: a count over 100000 keys took 1.02 ms at the median of 200, which is 10 ns a key.**

| | |
| --- | --- |
| What was timed | A cursor set at the first key of the range and stepped over every key to its end, counting, which is how elmdb counts where it has no shorter way. The index has 1000000 entries, each an 8-byte value under a 32-byte key whose first 24 bytes every key shares; the range is 100000 of them, from a start chosen at random each round. The whole index is walked once before anything is timed |
| One count | 1.02 ms at the median, 1.07 ms for nine in ten, 3.46 ms at most |
| Program | `hardwood-measure`, in `crates/measure` |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Follows | elmdb at `dbee3136`, for how LMDB is opened and read |
| Command | `cargo run --release -p hardwood-measure -- all --record --loaded` |
| Commit | `d35e491` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Volume | /dev/disk3s5 (apfs) |
| Load | 15.22, 17.96, 36.13 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

LMDB keeps no count below a database's total, so a count over part of one costs a step for every key in it. A tree that carries counts in its branches answers the same question in the depth of the tree.
