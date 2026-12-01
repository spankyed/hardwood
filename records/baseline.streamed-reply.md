# baseline.streamed-reply

LMDB as elmdb v2 uses it is read for a streamed reply of 240 flushes ending at 19 KiB, as the app writes one today and as a caller would write one with no workaround.

**Reading: at least: a reply of 240 flushes took 368.23 ms as the app writes one and 3.83 s appended to, at the median of 5 with nothing synced; sealed as a strict commit at every flush, 4.25 s and 80.89 s. It is a floor, since the rows of the text's two indexes are put and no text is tokenized under the clock: elmdb v2's own figure is 1.3 to 1.8 ms for each write of an indexed text.**

| | |
| --- | --- |
| What was timed | Each flush of a reply, from beginning its write transaction to its commit, and for the sealed rows to the return of the sync that seals it; a reply is the sum of its 240 flushes. The commit that makes the message is not timed. Written as the app writes one (`appendMessageText`), a flush reads the message, makes a segment row, links it to the message and reads the message's segments; when there are 32 of them, and when the reply ends, it also reads the text, sets it whole, and unlinks and destroys each segment: a fold. Appended to, a flush sets the text whole with what arrived at its end, since elmdb v2 has no append. A text over 4,096 bytes is kept apart from its row, compressed, and setting it reads and decompresses what was there. Setting it also keeps its two indexes: the text index removes every term the text had and inserts every term it has, and the trigram index adds what the text had not held. A flush is made by the trace, and what it asks of LMDB planned, before the clock starts |
| As the app writes one, asked of LMDB | Counted: at the mean a flush is 194 gets, 130 puts of 10.2 KiB in all, 43 deletes and 10.1 child transactions; of those the two indexes on the text are 154 gets and 117 puts of 9.5 KiB |
| As the app writes one, nothing synced | A reply, of 5: 368.23 ms at the median, 422.92 ms for nine in ten, 422.92 ms at most. A flush that folds nothing, of 1160: 148.1 µs at the median, 350.8 µs for nine in ten, 4.14 ms at most; a flush that folds, of 40: 34.20 ms at the median, 51.79 ms for nine in ten, 77.21 ms at most |
| As the app writes one, sealed | A reply, of 5: 4.25 s at the median, 5.42 s for nine in ten, 5.42 s at most. A flush that folds nothing, of 1160: 4.86 ms at the median, 7.96 ms for nine in ten, 23.24 ms at most; a flush that folds, of 40: 361.21 ms at the median, 516.60 ms for nine in ten, 659.25 ms at most |
| Appended to, asked of LMDB | Counted: at the mean a flush is 3517 gets, 3143 puts of 112.5 KiB in all, 369 deletes and 4.0 child transactions; of those the two indexes on the text are 3508 gets and 3139 puts of 103.0 KiB |
| Appended to, nothing synced | A reply, of 5: 3.83 s at the median, 4.01 s for nine in ten, 4.01 s at most. A flush that folds nothing, of 1200: 15.47 ms at the median, 24.56 ms for nine in ten, 46.05 ms at most |
| Appended to, sealed | A reply, of 5: 80.89 s at the median, 87.68 s for nine in ten, 87.68 s at most. A flush that folds nothing, of 1200: 301.25 ms at the median, 539.11 ms for nine in ten, 916.43 ms at most |
| The file | The trace's, loaded first: 68600 rows, of which 7500 are messages whose text carries a text index and a trigram index; 3894513 keys in the text index and 31146 in the trigram index |
| Program | `hardwood-measure`, in `crates/measure` |
| LMDB | `lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of 16384 bytes, which it takes from the system |
| Follows | elmdb at `3d2793da`: `crates/elmdb-engine/src/commit.rs` and `row.rs` for what a commit puts, `crates/elmdb-projections/src/text.rs` and `trigram.rs` for the indexes on a text; and the app's `appendMessageText` and `foldMessageText` for what a flush does |
| Trace | `Shape::APACK`, seed 0x68617264776f6f64 |
| Command | `cargo run --release -p hardwood-measure -- all --record` |
| Commit | `ab7cebf` |
| Machine | Apple M1 (Virtual), VirtualMac2,1; a runner hosted by GitHub, image `macos26`: a virtual machine, whose disk is its host's to flush and whose neighbours are not in the load below |
| System | macOS 26.7.2 (25G332) |
| Volume | /dev/disk2s5 (apfs) |
| Load | 0.44, 6.38, 11.34 over the last 1, 5 and 15 minutes, on 3 cores |
| Read | 2026-12-01 |

This is what elmdb v2 asks of LMDB for a reply, with elmdb's sizes and none of elmdb's own work above it. What is timed is LMDB's calls and the compressing and decompressing of rows and texts. What is not: cutting a text into terms and trigrams, encoding an index's values, the cursor walks that recompute a term's bounds, hooks, and the engine above the calls. What is assumed: the sizes of the text index's shared values, which are formulas over what was put in the same bucket of 128 entities (a block 18 bytes and 3 a document, positions 1 byte and 8 a document and 1.5 an occurrence) and a trigram's bitmap, 16 bytes and 2 a document; that each write the app makes is a batch of its own with the two child transactions elmdb opens for one; and the trace: a text of made-up words with the vocabulary of prose, which zstd takes to 2.4 times smaller where prose goes further, and flushes of 80 bytes or so. The app does not run on elmdb v2 today: it pins v1, and the way it writes a reply was made to get around what setting a text whole cost there.
