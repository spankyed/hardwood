# baseline.point-read

LMDB as elmdb v2 uses it is read for a point read among keys that share long prefixes.

**Reading: a point read took 1.4 µs at the median inside one read transaction, and 2.8 µs with a read transaction begun and ended around it.**

| | |
| --- | --- |
| What was timed | One `mdb_get` of a row chosen at random, and a pass over the bytes it found. The tree has 1000000 rows, each a 100-byte value under a 48-byte key whose first 36 bytes every key shares. Every row is read once before anything is timed, so the file is in memory. A round is 1000 reads and its time is divided by that; 200 rounds are kept of each kind, the two kinds taking turns |
| Inside one read transaction | 1.4 µs at the median, 1.6 µs for nine in ten, 2.0 µs at most |
| With a read transaction around each read | 2.8 µs at the median, 3.2 µs for nine in ten, 4.5 µs at most |
| The tree | 1000000 entries in 9804 leaf pages under 36 branch pages, 3 levels deep, and 0 pages of values too large for a leaf |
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

This is the read under any elmdb query that fetches a row by its key: LMDB's own search and nothing of elmdb's decoding above it. With the file in memory it is a measure of the tree's depth and of key comparison, which is what prefix compression and a different page size would change.
