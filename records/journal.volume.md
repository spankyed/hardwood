# journal.volume

On a trace shaped like apack's production file, the journal's bytes per commit are below what the data file would have written for the same commits.

**Reading: a step's commit put 2532 bytes in the journal and would have written 373.9 KiB of pages at 16 KiB; a commit of a streamed reply put 807 bytes and would have written 112.0 KiB. No commit's pages were less than 28 times its record at any of the three page sizes.**

| | |
| --- | --- |
| What was counted | Nothing was timed: both sides are counted. For each commit, the bytes of the journal record that would hold it, and the bytes of the pages a copy-on-write tree would write for it: every leaf an operation lands in, every branch above one up to the root, one page of each large value appended to, and one page of catalog. The file is loaded first and its pages are not counted |
| A step | Over 1000 commits, a step of ten handlers put 2532 bytes in the journal at the mean and 3384 at most, and would have written 131.4 KiB of pages at 4 KiB (53 times the record at the mean, 31 times at the least); 224.2 KiB of pages at 8 KiB (91 times the record at the mean, 59 times at the least); 373.9 KiB of pages at 16 KiB (151 times the record at the mean, 107 times at the least) |
| A streamed reply | Over 2050 commits, a commit of a streamed reply put 807 bytes in the journal at the mean and 1281 at most, and would have written 36.0 KiB of pages at 4 KiB (46 times the record at the mean, 29 times at the least); 56.0 KiB of pages at 8 KiB (71 times the record at the mean, 45 times at the least); 112.0 KiB of pages at 16 KiB (142 times the record at the mean, 90 times at the least) |
| The trace | `Shape::APACK`, seed 0x68617264776f6f64: 68600 entities of which 7500 are messages, loaded, then 1000 steps and 50 replies of 41 commits. The tree of rows: 3386 leaves under 2 levels of branch at 4 KiB; 1664 leaves under 2 levels of branch at 8 KiB; 825 leaves under 2 levels of branch at 16 KiB |
| Sizes assumed | Each on the side that makes the journal look worse: a record's header 96 bytes and 8 an operation, every put journaled as its whole value; a page's header 32 bytes, a leaf entry 8, a branch entry 64, a large value 32 in its leaf; leaves loaded full; a value inline up to a quarter of a page |
| Program | `hardwood-measure`, in `crates/measure` |
| Command | `cargo run --release -p hardwood-measure -- journal-volume --record` |
| Commit | `39564fd` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Load | 22.71, 27.00, 27.13 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

This is arithmetic on a trace, not a reading of the kernel, which is not built. It says the journal is the smaller thing to sync by a wide margin on commits of this shape, and that the margin does not depend on the sizes still open. It does not say what either costs in time. The page counts leave out free-space bookkeeping and leaves that merge, both of which would add to the pages. The trace's assumed parameters are the size of an ordinary row, one indexed field a row, half of a step's handlers changing a row that is there, and no index on a message's large field: with one, a reply's record would hold the index's changes too, and so would its pages.
