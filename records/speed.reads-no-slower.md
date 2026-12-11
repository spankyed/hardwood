# speed.reads-no-slower

A point read and a range scan through the door are no slower than LMDB's baselines.

**Reading: A point read inside one snapshot 1.6 µs on the door against 1.8 µs on LMDB (0.89 of LMDB's); A point read with a snapshot begun and ended around it 1.7 µs on the door against 3.1 µs on LMDB (0.56 of LMDB's); A count over 100000 keys 17.5 µs on the door against 1.15 ms on LMDB (0.02 of LMDB's); A scan of 100000 rows 4.37 ms on the door against 4.66 ms on LMDB (0.94 of LMDB's).**

| | |
| --- | --- |
| What was timed | On each, what `baseline.point-read` and `baseline.range-count` read of LMDB, the two taking turns round by round. A point read is of a row chosen at random among 1000000, each a 100-byte value under a 48-byte key whose first 36 bytes every key shares: 1000 of them make a round, read inside one snapshot, and 1000 others each with a snapshot of its own, and a round's time is divided by 1000. LMDB's read sums the bytes it finds where they lie, and so does the door's, which a closure is given them for. A count and a scan are of a range of 100000 keys of an index of 1000000 entries, each an 8-byte value under a 32-byte key whose first 24 bytes every key shares, from a start chosen at random each round: LMDB's count steps a cursor over every key, as elmdb counts, and the door's is its own; each scan copies every row out. 200 rounds are kept. LMDB is filled in commits of ten thousand and the door by a load planted in one write, and every row of both is read once before anything is timed, so both files are in memory |
| Program | `hardwood-measure`, in `crates/measure` |
| The door | `hardwood`, in `crates/hardwood`, opened with no options: every sync it makes is made |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Command | `cargo run --release -p hardwood-measure -- speed-reads --record --loaded` |
| Commit | `e33edcf` |
| Machine | Apple M1 (Virtual), VirtualMac2,1; a runner hosted by GitHub, image `macos26`: a virtual machine, whose disk is its host's to flush and whose neighbours are not in the load below |
| System | macOS 26.7.3 (25G342) |
| Volume | /dev/disk2s5 (apfs) |
| Load | 0.58, 3.67, 6.56 over the last 1, 5 and 15 minutes, on 3 cores |
| Read | 2026-12-11 |
| A point read inside one snapshot | The door: 1.6 µs at the median, 2.1 µs for nine in ten, 8.6 µs at most. LMDB: 1.8 µs at the median, 2.5 µs for nine in ten, 8.3 µs at most. It holds. |
| A point read with a snapshot begun and ended around it | The door: 1.7 µs at the median, 2.2 µs for nine in ten, 8.7 µs at most. LMDB: 3.1 µs at the median, 5.1 µs for nine in ten, 13.3 µs at most. It holds. |
| A count over 100000 keys | The door: 17.5 µs at the median, 28.8 µs for nine in ten, 435.1 µs at most. LMDB: 1.15 ms at the median, 1.46 ms for nine in ten, 4.59 ms at most. It holds. |
| A scan of 100000 rows | The door: 4.37 ms at the median, 7.56 ms for nine in ten, 27.18 ms at most. LMDB: 4.66 ms at the median, 7.89 ms for nine in ten, 30.58 ms at most. It holds. |

This is the door's read path against LMDB's on the same keys, the same rounds and the same load. Each figure is held to the claim by its median, the door's no more than LMDB's; the spread is in its row. Both files are in memory, so it is a reading of search and copying, not of the disk.
