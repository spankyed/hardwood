# baseline.drop-index

LMDB as elmdb v2 uses it is read for dropping a large index.

**Reading: emptying an index of 1000000 entries took 142.8 µs at the median of 5.**

| | |
| --- | --- |
| What was timed | `mdb_drop` of a named database with the database kept, and the commit of that transaction, which is how elmdb empties an index. The commit is not synced. The index has 1000000 entries, each an 8-byte value under a 32-byte key, and is filled again and flushed before each of the 5 times |
| One emptying | 142.8 µs at the median, 671.7 µs for nine in ten, 671.7 µs at most |
| The tree before it | 1000000 entries in 3068 leaf pages under 9 branch pages, 3 levels deep, and 0 pages of values too large for a leaf |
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

LMDB empties a database by walking its branch pages to hand every page back, so the cost grows with the index, and here that is a few branch pages for some thousands of leaves, which is why it is quick. These values are 8 bytes, which is its good case: where values are too large for a leaf it reads every leaf as well, so this is not what dropping anything costs. An index never holds such values. Five times is few; the spread is in the row above.
