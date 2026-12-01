# baseline.point-read

LMDB as elmdb v2 uses it is read for a point read among keys that share long prefixes.

**Reading: a point read took 1.2 µs at the median inside one read transaction, and 2.4 µs with a read transaction begun and ended around it.**

| | |
| --- | --- |
| What was timed | One `mdb_get` of a row chosen at random, and a pass over the bytes it found. The tree has 1000000 rows, each a 100-byte value under a 48-byte key whose first 36 bytes every key shares. Every row is read once before anything is timed, so the file is in memory. A round is 1000 reads and its time is divided by that; 200 rounds are kept of each kind, the two kinds taking turns |
| Inside one read transaction | 1.2 µs at the median, 1.4 µs for nine in ten, 6.9 µs at most |
| With a read transaction around each read | 2.4 µs at the median, 2.7 µs for nine in ten, 9.9 µs at most |
| The tree | 1000000 entries in 9804 leaf pages under 36 branch pages, 3 levels deep, and 0 pages of values too large for a leaf |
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

This is the read under any elmdb query that fetches a row by its key: LMDB's own search and nothing of elmdb's decoding above it. With the file in memory it is a measure of the tree's depth and of key comparison, which is what prefix compression and a different page size would change.
