# baseline.step

LMDB as elmdb v2 uses it is read for an apack-state step with three nested units and ten handlers.

**Reading: a step of 10 handlers took 317.6 µs at the median of 200 with nothing synced, and 10.80 ms sealed as a strict commit.**

| | |
| --- | --- |
| What was timed | One step, from beginning its write transaction to its commit, and for the sealed row to the return of the sync that seals it. A step is 10 handlers, each making one repository command that makes a row or changes one. Each level is an LMDB child transaction, as a savepoint is in elmdb v2: one for the handler, one for the command, one the engine wraps the command's batch in, and one it begins and commits to flush its indexes, so 40 children in all under the step's own transaction. A row made is a get and a put of the sequence, the external id put if absent, the row and its place in the list of its type; a row changed is read twice and put again; an index entry made or moved is, for each value, a get and a put of the value's count and of the bucket of 256 entity keys the row is in. The step ends with the commit sequence, the commit log's entry and its trim. The step is made by the trace, and what it asks of LMDB planned, before the clock starts |
| Asked of LMDB | Counted, over every step of both runs: at the mean a step is 49.6 gets, 42.4 puts of 3055 bytes in all, 0.0 deletes and 40 child transactions |
| The file | The trace's, loaded first: 68600 rows, of which 7500 are messages whose text carries a text index and a trigram index, as the app's does; 1614 keys in the index on status, 3894513 in the text index and 31146 in the trigram index |
| Nothing synced | 317.6 µs at the median, 537.6 µs for nine in ten, 2.47 ms at most |
| Sealed as a strict commit | 10.80 ms at the median, 13.81 ms for nine in ten, 25.93 ms at most |
| Program | `hardwood-measure`, in `crates/measure` |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Follows | elmdb at `3d2793da`: `crates/elmdb-engine/src/commit.rs` and `row.rs` for what a commit puts, `crates/elmdb-projections/src/text.rs` and `trigram.rs` for the indexes on a text, `crates/elmdb-lmdb/src/txn.rs` for a savepoint as a child transaction |
| Trace | `Shape::APACK`, seed 0x68617264776f6f64 |
| Command | `cargo run --release -p hardwood-measure -- all --record --loaded` |
| Commit | `d35e491` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Volume | /dev/disk3s5 (apfs) |
| Load | 15.22, 17.96, 36.13 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

This is what elmdb v2 asks of LMDB for a step, with elmdb's sizes and none of elmdb's own work above it, so it is a floor. Three things are assumed. The index on status is one value index over the rows of every type; whether the app's schema compiles to exactly that was not determined. The fourth child transaction, the one for flushing indexes, is included though it was not confirmed that elmdb opens it when no index has anything pending. And what a handler writes is the trace's: one row of 60 to 310 bytes, half of them changes to a row that is there. apack-state's own checks run on an older elmdb, where a level is an undo log inside one transaction and not a child transaction; this follows the newer.
