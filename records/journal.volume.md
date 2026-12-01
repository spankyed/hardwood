# journal.volume

On a trace shaped like apack's production file, the journal's bytes per commit are below what the data file would have written for the same commits.

**Reading: a step's commit put 2526 bytes in the journal and would have written 373.5 KiB of pages at 16 KiB. A flush of a streamed reply put 1174 bytes and would have written 451.1 KiB, written as an append; written as the app writes one today, in segments folded every 32, 1422 bytes and 210.0 KiB. The least any commit's pages were of its record, at any of the three page sizes, was 16.6 times.**

| | |
| --- | --- |
| What was counted | Nothing was timed: both sides are counted. For each commit, the bytes of the journal record that would hold it, and the bytes of the pages a copy-on-write tree would write for it: every leaf an operation lands in, every branch above one up to the root, the last page of each large value appended to and every page of one put whole, and one page of catalog. A commit's operations are the caller's and, for a text that carries an index, the keys an engine on the kernel would add for it. The file is loaded first and its pages are not counted |
| A step | Over 1000 commits, a step of ten handlers put 2526 bytes in the journal at the mean and 3264 at most, and would have written 132.4 KiB of pages at 4 KiB (54 times the record at the mean, 33.3 times at the least); 226.5 KiB of pages at 8 KiB (92 times the record at the mean, 58.2 times at the least); 373.5 KiB of pages at 16 KiB (151 times the record at the mean, 88.7 times at the least) |
| A reply, appended to | Over 4800 commits, a flush that appends to the message's text put 1174 bytes in the journal at the mean and 2853 at most, and would have written 159.8 KiB of pages at 4 KiB (139 times the record at the mean, 16.6 times at the least); 253.5 KiB of pages at 8 KiB (221 times the record at the mean, 27.1 times at the least); 451.1 KiB of pages at 16 KiB (394 times the record at the mean, 54.3 times at the least) |
| A reply, as the app writes one | Over 4800 commits, a flush that makes a segment, one in 32 folding them into the text, put 1422 bytes in the journal at the mean and 42899 at most, and would have written 86.3 KiB of pages at 4 KiB (62 times the record at the mean, 30.1 times at the least); 134.7 KiB of pages at 8 KiB (97 times the record at the mean, 50.4 times at the least); 210.0 KiB of pages at 16 KiB (151 times the record at the mean, 82.5 times at the least) |
| The trace | `Shape::APACK`, seed 0x68617264776f6f64: 68600 entities of which 7500 are messages, loaded, then 1000 steps and 20 replies of 240 flushes written each way. The tree of rows: 3397 leaves under 2 levels of branch at 4 KiB; 1669 leaves under 2 levels of branch at 8 KiB; 827 leaves under 2 levels of branch at 16 KiB |
| Sizes assumed | Each on the side that makes the journal look worse: a record's header 96 bytes and 8 an operation, every put journaled as its whole value, a text put whole at a fold included; a page's header 32 bytes, a leaf entry 8, a branch entry 64, a large value 32 in its leaf; a value inline up to a quarter of a page. On neither side: leaves are loaded full, which has operations share a leaf more often and has a leaf split at the first insert that grows it |
| Program | `hardwood-measure`, in `crates/measure` |
| Command | `cargo run --release -p hardwood-measure -- journal-volume --record` |
| Commit | `cd3162c` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Load | 70.73, 48.05, 33.80 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

This is arithmetic on a trace, not a reading of the kernel, which is not built. It says the journal is the smaller thing to sync by a wide margin on commits of these shapes, and that the margin does not depend on the sizes still open. It does not say what either costs in time. The page counts leave out free-space bookkeeping and leaves that merge, both of which would add to the pages. What is assumed, besides the sizes: the size of an ordinary row, one indexed field a row, half of a step's handlers changing a row that is there, and what an index on a text keeps, which is elmdb's to design: here a key for each term of what a flush added and one for each trigram the text had not held, with nothing folded away.
