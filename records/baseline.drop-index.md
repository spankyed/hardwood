# baseline.drop-index

LMDB as elmdb v2 uses it is read for dropping a large index.

**Reading: emptying an index of 1000000 entries took 120.5 µs at the median of 5.**

| | |
| --- | --- |
| What was timed | `mdb_drop` of a named database with the database kept, and the commit of that transaction, which is how elmdb empties an index. The commit is not synced. The index has 1000000 entries, each an 8-byte value under a 32-byte key, and is filled again and flushed before each of the 5 times |
| One emptying | 120.5 µs at the median, 134.7 µs for nine in ten, 134.7 µs at most |
| The tree before it | 1000000 entries in 3068 leaf pages under 9 branch pages, 3 levels deep, and 0 pages of values too large for a leaf |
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

LMDB empties a database by walking its branch pages to hand every page back, so the cost grows with the index, and here that is a few branch pages for some thousands of leaves, which is why it is quick. These values are 8 bytes, which is its good case: where values are too large for a leaf it reads every leaf as well, so this is not what dropping anything costs. An index never holds such values. Five times is few; the spread is in the row above.
