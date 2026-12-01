# baseline.range-count

LMDB as elmdb v2 uses it is read for a count over a range.

**Reading: a count over 100000 keys took 1.12 ms at the median of 200, which is 11 ns a key.**

| | |
| --- | --- |
| What was timed | A cursor set at the first key of the range and stepped over every key to its end, counting, which is how elmdb counts where it has no shorter way. The index has 1000000 entries, each an 8-byte value under a 32-byte key whose first 24 bytes every key shares; the range is 100000 of them, from a start chosen at random each round. The whole index is walked once before anything is timed |
| One count | 1.12 ms at the median, 1.26 ms for nine in ten, 2.18 ms at most |
| Program | `hardwood-measure`, in `crates/measure` |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Follows | elmdb at `dbee3136`, for how LMDB is opened and read |
| Command | `cargo run --release -p hardwood-measure -- all --record` |
| Commit | `ab7cebf` |
| Machine | Apple M1 (Virtual), VirtualMac2,1; a runner hosted by GitHub, image `macos26`: a virtual machine, whose disk is its host's to flush and whose neighbours are not in the load below |
| System | macOS 26.7.2 (25G332) |
| Volume | /dev/disk2s5 (apfs) |
| Load | 0.44, 6.38, 11.34 over the last 1, 5 and 15 minutes, on 3 cores |
| Read | 2026-12-01 |

LMDB keeps no count below a database's total, so a count over part of one costs a step for every key in it. A tree that carries counts in its branches answers the same question in the depth of the tree.
