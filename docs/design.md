# Design

What the kernel is, with no history. [plan.md](plan.md) has the order of work and what was decided against;
[elmdb.md](elmdb.md) what elmdb needs of the kernel and how it moves onto it; [claims.md](claims.md) what of this a
check holds so far. None of it is built.

One storage kernel: a copy-on-write B+tree read in place through a map, one writer at a time, many processes on one
set of files, and a commit journal as the point of durability. Three files: the data file, the journal, the lock
file.

## Principles

Every choice below is held to these eight rules. Each one names the class of bug it removes.

1. **Three shapes, one file.** Mutable data lives in the B+tree, immutable bulk in big values inside that tree, and history in the journal. Nothing else is built. A fourth shape has to name the call sites it deletes.
2. **One path for each job.** One write path, and recovery replays through it. One rebuild path. One function decides what a field holds. One codec in both directions. A second path is where the audit's bugs lived.
3. **The journal is the truth; everything else is a view of it.** The data file is a checkpointed view. Indexes are derived views. Watches, sync cursors and backups read the same record a commit wrote.
4. **Wrong states don't compile or can't be written.** An environment that is still recovering hands out no transactions. A tree whose layout this build does not know opens read-only. A write that would collide with a reserved namespace is rejected at the wire.
5. **No option can corrupt.** No `NOSYNC`, no writable map, no `NOLOCK`, no map size, no reader limit, no comparator the caller must remember. The defaults are the safe configuration, and there is no unsafe one except a named test mode.
6. **Every answer has one value.** A score, a sum or a page of results is a pure function of the snapshot and the query. It doesn't depend on plan, limit, cursor history or evaluation order.
7. **Every ordering, not a likely one.** Crash states, process deaths and schedules are enumerated where that is feasible and seeded where it isn't. A failure names its seed.
8. **A dead process leaves nothing behind.** Every cross-process lock is one the kernel releases on death. No state needs a human to acknowledge it.

## The kernel: file, pages and trees

A database is one data file of fixed-size pages, a journal beside it, and a lock file for coordination. All mutable data lives in one kind of tree.

**Files**

- **Data file.** A header written once, with a magic value, the format version and the page size, then pages. The header is the head of the first page, the rest of which is zero, so page 0 is never a tree's. A file whose first page is all zeros is a database not yet made, and it is made again. The header is the last thing a making writes, after the journal's first segment and the directory are on the medium, so a making cut short anywhere leaves a file with no header, and one with a header always has its journal. A making is under the recovery lock, and one that finds a header leaves what is there. It also says which database the file is of: sixteen bytes the system draws once, when the database is made, that every journal segment and the lock file carry too. Nothing else ties a data file to its journal but lying beside it, and an open refuses files that disagree, naming both, where a file restored beside a newer journal would otherwise be read until a checksum happened to object. An unknown version is refused. It holds nothing that says where the database is; that is the journal's. Page size is chosen at creation and doesn't follow the OS. It is 4 KiB unless a database is made with another: a small page writes least for a commit, and with a commit's pages in runs it is also the one a checkpoint syncs fastest (`page.size`).
- **Journal.** Segment files, each a run of chained records. It is the only root: commits, checkpoints and the start of each session are records in it. [Commit, durability and recovery](#commit-durability-and-recovery) covers it.
- **Lock file.** Shared memory holding the current commit's roots (the catalog's root page and height in one word, the rest in words only a writer reads), an in-progress word that also says which of two copies of the writer's words is in use, reader slots, the committed, durable and checkpoint sequence numbers, the session's epoch, a generation with the poison flag as one of its bits, the extents leased to writers and by which, and a wake word. Reached only through atomics.

**Pages**

- **Header:** kind, entry count, a checksum, and the *stamp*: the sequence number of the commit that wrote the page. Sixteen bytes. The checksum is CRC32C of the page as it lies. Whether a page is to be believed is the page store's to decide, once for a page in a session, the first time it reads it, and for recovery and `verify`: a read that goes down through a page holds what it reads to the page and does not checksum it again. What a parent says of a child, its checksum and its stamp, is held against the child's header on every read, which is two compares and is what tells a page left at its earlier content. A page a reader kept is not the file: a page's number is used again once what was in it is freed, so one kept that is not the child is dropped and read again, and only a page fresh from the file counts. A page from the file that is not whole, or is whole and is not the child its parent has, is an error on that read and poisons the environment, as a fault under a read does: nothing more is read or written, the damaged page is not written over, and it is never a panic.
- **A page number is 48 bits**, which is a zebibyte of data file at 4 KiB: nothing a caller can reach, so there is still nothing to size and no error for a file that is full of pages.
- **Branch entry:** separator key, child page, and six facts: the child's checksum, its stamp, an interval stamp that moves whenever the key interval this entry covers changes, its entry count, its content hash, and its summary if the tree has one. Copy-on-write already rewrites the parent whenever a child changes, so these cost no extra page writes. They cost fifty bytes a branch entry and the summary's width beside the separator, which lowers fanout; prefix compression is what pays for that. The count and the content hash are in every entry, and not kept as one total for the tree, for the operation that removes keys without visiting them: a range delete cuts whole subtrees and has to say how many keys went and take what they hashed to out of the total, and it has both from the entries of what it cut. A branch's first separator is a fence: the separator its parent holds for it, and empty down the leftmost spine. A search never compares it; it makes a branch one way to write and lets a walk hold every branch to its parent. A branch stores the prefix its separators share once, as a leaf does, and a separator is a key as a cell has one, going on elsewhere if it is long. What a summary's bytes mean is the tree's layout; a branch page says only how wide they are, so it can be read with nothing but itself.
- **Leaf:** the prefix all its keys share is stored once. A slot for each cell says where the cell is, and a cell is what of a key follows the prefix, and its value. A prefix is at most an eighth of a page, and a cell keeps at most an eighth of a page of a key and a quarter of a page of a value, so two always fit, and a key goes on elsewhere only from a cell that is full of it, so a leaf has one way to be written; what is longer lies in pages of its own, with its length and its hash in the cell. That is how a key of any length is a key. Branch separators are truncated to the shortest key that still separates. elmdb's keys are composites that share long prefixes (tag, type, field), so this raises fanout directly.
- **Keys** are compared as bytes, with no 511-byte limit. Order-preserving codecs for numbers, strings and tuples ship with the kernel, so no caller registers a comparator.

**Trees**

- **Catalog.** A tree of named trees. An entry holds the root, a layout field and the creating commit, with what a branch's entry holds of a child said of the root: its checksum and stamp, the count, the content hash and the summary of the whole tree, and how many levels the tree has. Every way down is held to that height: a page so many levels below the root is a branch and the last a leaf, so a page of the wrong kind is an error on the path it is on and never a descent of the wrong length, and every leaf is as far down as every other. A branch left with one child is still a branch unless it is the root, which gives way to its child. A tree that holds nothing has no root, and that is the one way to write an empty tree. The layout field says which summaries the tree carries. Only the built-in ones exist, and the field is there so that summaries a caller registers could be added later without touching trees that exist. There is no handle table and no tree limit.
- **How full a page is.** What a write leaves needing more than one page is cut so that its last two pages are as full as each other, and what it leaves filling less than half a page is joined, at the commit, to the page before it under the same parent, which is read and written again with it. So a page is written at least about half full unless it is alone under its parent. The end of a tree is the exception both ways: its last page at each level is filled before the next is begun and is not joined to anything, so rows put in order fill their pages and a row put at the end writes one leaf.
- **Counts, always.** Every tree answers `count(range)`, `rank(key)` and `select(n)` in O(log n). That gives exact selectivity to a planner, O(log n) offsets, medians and uniform samples.
- **Summaries.** A summary is a fixed-size value with a `lift(key, value)` and an associative `combine`. The built-in ones are all there are: min and max of a fixed-width field of up to sixteen bytes, exact 128-bit integer sum of one of up to eight, block-max for postings, and the content hash every tree carries, which is what a journal record's hash is made from. A scan can skip any subtree its summary rules out.
- **Changed-since.** A parent's stamp is the newest stamp beneath it, so `changed_since(range, seq)` prunes every subtree at or below `seq`. It finds what changed in O(changed × log n) with no log at all. It reads two more stamps, because a subtree's own stamp misses two kinds of change. An entry whose interval stamp is newer than `seq` counts as changed over its whole range: a removed leaf or a subtree a range delete cut out leaves a neighbouring entry covering its keys, and that neighbour's page was not rewritten. And each catalog entry records the commit that last made its root a page that commit did not write: a tree swapped in, and also a root with one child left giving way to that child, whose page is older than the delete that caused it.

**Values**

- **Inline** up to a quarter of a page.
- **Big values** above that: a header listing extents, each with its own checksum. They are written through a streaming writer straight to their extents, stored contiguously when asked, read in place, and appended to by rewriting only the last chunk. The app's `Message.blocks` is 141 MB across 7.5k rows and is rewritten whole about 41 times per streamed reply today.

**Operations**

`get`, `put`, insert-if-absent, compare-and-put, `delete`, cursors in both directions, and four that LMDB lacks:

- `delete_range` in O(log n): whole subtrees are cut out and queued for reclamation.
- Sorted bulk load that builds a tree bottom-up at full fill.
- Tree drop, rename and root swap in O(1).
- Stream-in and append for big values.

Left out on purpose: duplicate-sort trees, caller-supplied comparators, page compression and page encryption. The last two would break reading in place.

## Commit, durability and recovery

A commit is visible when its roots are published and durable when its journal record is synced. The two are separate on purpose.

The journal is the only root. A commit, a checkpoint and the start of a session are each a record in it, and nothing that says where the database is gets written anywhere else. So nothing recovery depends on is ever written over: it is superseded by an append, and deleted only once the record that supersedes it is durable.

**Where the roots live.** The current commit's roots are published in the lock file's shared memory. The data file holds pages and no meta. A checkpoint is a journal record that says the data file, synced, holds the tree as of some commit, and carries that commit's roots.

- **A reader finds its tree in one word.** A commit's roots are more words than one, and a reader that read them while a writer published the next would have part of each. So the catalog's root page and its height are one word of the lock file, which is all a reader needs to begin a descent; the root's checksum, stamp, count and content hash are in words a writer reads, under the writer lock. The root page carries its own checksum and stamp.
- **The root is stored before the committed number, and loaded after the slot holds a number.** A reader whose slot holds a number loads the root word and reads the commit it is of, which is never older than the number it holds: the committed number only rises, and no number is published before its root. Holding the older keeps the newer whole, since what a commit frees is reused only once no holder is older than that commit. A writer that stored the number first would let a reader hold the new number and load the old root, which the next look can reuse; a reader that loaded the root with the number, before its slot held anything, would read what was newest then, and a writer that gives it a snapshot gives it a later one (`reclaim.rs`, both shown).
- **A reader's snapshot is the commit its root page is stamped with**, the newest that changed anything. What it lets out waits for the durable number to reach that, and a watch is its read set and that.

**Commit**, under the writer lock, with no sync:

1. Set the in-progress word in the lock file.
2. Write the dirty pages into the data file. They are copy-on-write pages that nothing reaches yet, so a writer that stops here has done nothing, and a write that fails here is an ordinary error on that transaction.
3. Append the commit's record to the journal: its sequence number, the exact keys written, any structural operation with its full range, the content hash below, and a checksum chained to the previous record.
4. Publish: write the commit's words into the copy not in use (its sequence number, the journal's tail and the chain hash before it, the catalog's root, the content hash), switch the copy in use in the in-progress word, which stays set, store the root word and the committed number from that copy, then clear the in-progress word, bump the wake word, release the lock.

- The writer lock is never held across a sync, so write throughput across processes is bounded by CPU, not by the disk.
- The record is the commit point. A writer that finds the in-progress word set first stores the root word and the committed number again from the copy in use, then reads the journal from that copy's tail. It writes over a record there that is not whole. A whole one it replays through the normal write path, as recovery would, then publishes, and clears the word. A dead writer that had not switched published nothing, the root word included, so nothing says where its pages are: they are free space that nothing refers to.
- **The writer's words are kept twice, and the root word follows the switch.** They are many words, and a writer can die between any two stores; one copy written in place would be left part old and part new. Written into the copy not in use and published by one store, the switch, they are whole whichever step the writer dies at. The root word is stored only after the switch: stored before it, it would name a tree whose writer may die unpublished, and the next writer, replaying that commit, would count the tree's place as free and write there while a reader read it. A writer that died after its switch and before its root word has published to the next writer and not to readers, and the next writer's first stores finish that (`publish.rs`, each shown needed).
- Writing the pages first is what makes a failed page write an ordinary error. It happens before the commit point, where a failure after the record would leave the outcome unknown.
- A failure while the record is being appended poisons the environment, and the caller is told the outcome is unknown: the record may be whole on disk, and then it is a commit.

**No commit is too large.** Content is in the journal, in as many chained records as it takes, or it is in staged extents that a record names. A record never spans segments: a large transaction is a series of ordinary records, the last of which is its commit, and the journal can leave a segment between any two of them. A record is at most 1 MiB, and an operation is never cut between two, so a value whose put does not fit in one record is staged. The length a record states is read before the checksum that covers it, and a torn one is believed no further than that. Without its commit record the earlier ones are dead. They are never replayed, and they are written over: by the next writer if their writer died, by the next session if every process did. A transaction that edits a great deal in place pays for it in journal bytes, once. Anything built whole (a bulk load, a restore, a reset, an index segment) is staged.

**Every record carries a content hash**: a hash of the keys and values of every tree as of its commit. It is kept incrementally, added to on insert and subtracted from on delete, and it is a built-in summary (`lift` is a hash of the key and value, `combine` is a wrapping add), so a range delete or a drop subtracts a whole subtree in O(log n). Replay recomputes it and compares at every record, which makes "replay gives the live state" something every recovery checks. A mismatch is a kernel bug, and recovery refuses to open past it.

**Two functions, each for what it is good at.** The chain hash, the content hash's `lift` and a link's checksum of its extents are BLAKE3 with its output cut to 128 bits. A record's own checksum and a page's are CRC32C. Both are written in this tree from their published specifications, scalar and without `unsafe`, and held to the official test vectors, which someone other than their author fetches.

- One 128-bit function for all three means one set of vectors and one place to be wrong. It needs no key, and it is collision resistant, so the content hash is never weak in its `lift`.
- The content hash is for finding damage and a replay that went wrong. It is not for keeping out someone who chooses the keys: a sum of lifts is not that, whatever the lift.
- CRC32C is what tells a torn or rotted record or page from a whole one, at a few bytes of it and a fraction of the time. What it cannot tell, a page left at its earlier valid content, the parent's copy of it does.
- Scalar BLAKE3 is of the order of a gigabyte a second, and about a tenth of a microsecond for a small row. A commit does not notice. A bulk load and a large staged value might, a 64 MiB value being tens of milliseconds of hashing, and a reading of either at stage 5 that shows it is what would bring vector code in.

Replay is logical, not bit for bit: it is free to lay pages out and allocate differently from the first time. Page layout is therefore no part of the journal's format, and a new build can replay a tail an older one wrote.

**Durability**, outside the lock:

- A process that needs durability notes the committed sequence number, syncs the journal, and publishes the number it noted as durable. It never publishes the number it finds when the sync returns: a commit published while the sync ran may not be on disk. One sync covers every commit published before it began. That is group commit across processes, which LMDB cannot do.
- It notes under the writer lock, for as long as it takes to read them, as the checkpointer does: the committed number and where its record ends, which are in the copy in use, and where the durable number's record ends, which the lock file keeps in one word beside it. There it opens what it has not of the segments between, and appends again what it cannot vouch for. The sync and the publishing are outside the lock, so syncs still group.
- A commit is acknowledged by a sync its own process issued, or by one from a process that had the journal open before the record was appended. Linux reports a writeback error once per open descriptor, so a later opener's sync could miss it.
- **A process vouches for a record only through a descriptor that was open when the record was written**, and a sync publishes the newest commit it noted as far as its process vouches for every record from the durable number on. Each descriptor of a segment knows the committed number when it was opened, and one more where a commit may have been in progress then.
- **A stretch no living process vouches for is appended again.** A process whose sync would stop at a record written before it opened the journal appends again every record from the durable number on, before it syncs, as recovery after a failed sync does; its own write is one its sync is told of. **Appended again** is the same records, byte for byte, at the same offsets: the stretch from where the durable number's record ends to the tail is written again where it lies, under the writer lock, through this process's descriptors, with the chain unchanged. Nothing anyone reads moves, so it is safe while other processes read and tail the journal. A stretch that cannot be read back whole and in order as far as the committed tail is not this case: what the system gave up on was evicted, and that is a failed sync (`failed_sync.rs`), which poisons the session. Without it, a stretch appended by a process that is gone and never synced it, every other having opened the journal since, is never durable, and nor is any checkpoint after it, so the journal is never trimmed (`vouch.rs`: never, after nine steps; a sync that publishes what it noted and appends nothing again acknowledges a lost record in six).
- `commit` returns `{ seq, durable }`. Waiting on `durable` before returning is strict mode. Not waiting is all that grouped mode ever was.
- **What is read is let out once it is durable.** A snapshot gives its sequence number and the lock file gives the durable one. **A snapshot's sequence number is the stamp of the root it read, not the number its slot holds** ([Where the roots live](#commit-durability-and-recovery)): a reader that holds N and reads M after it lets its output out once M is durable, since let out at N's it would pass on what M wrote before M is. A reader that passes on what it read before the durable number has reached its snapshot's has passed on what a power loss can take back. The durable number in the lock file is all it has to go by, so nothing publishes that number ahead of a sync, a recovery included.
- Syncs run back to back while unsynced commits exist. The durability lag is about two sync times, not v1's one second: on an M1 Pro an `F_FULLFSYNC` inside space already there took 3.03 ms at the median and 4.24 ms for nine in ten (`os.barrier-fsync-cost.macos`).
- Sync is `F_FULLFSYNC` on macOS, `fdatasync` on Linux, `FlushFileBuffers` on Windows. `F_BARRIERFSYNC` can be offered as a named weaker level once measured. It orders writes but doesn't promise they are on disk.
- No commit's durability rests on the data file. Its sync matters to checkpoints alone.

<a id="a-sync-that-fails"></a>**A sync that fails ends the session.** A sync that returns an error has done more than not write. A system may mark the pages it gave up on as clean, and Linux reports the failure once and then forgets it, so a second sync of the same bytes can succeed without writing them. What it marked clean is still in its cache, where a reader finds it, until it is evicted; after that the file gives what was there before. So nothing is ever acknowledged on the strength of a later sync of what an earlier one failed on, and nothing is read from a file whose sync has failed until it has been recovered.

- The process whose sync failed sets the poison flag. While it is set no commit is made and no read is given.
- **The unsynced stretch is appended again.** The journal's tail goes back to the durable sequence number its last record carries, and the records after it are read by their chain like any others and appended again, so the system has them to write once more. It is the tail rule, not an exception to it.
- **What cannot be read is gone.** A record of that stretch that the system gave up on and has since evicted ends the chain, and every commit from there on is lost. Those are commits a reader may have seen; none was acknowledged durable. Recovery begins a new epoch, as any session does, since sequence numbers may have been lost with them.
- **Replay writes every page since the checkpoint again.** It goes through the normal write path, and has to: a copy-on-write tree never writes a page twice, so a page the system gave up on is otherwise never given to it again, and until it is, the map can give that page as it was before its commit.
- Both files are written through descriptors opened afresh, and the first sync of the session after recovery is of bytes the system has been given again. If that sync fails too, the device is failing and the database stays closed.
- **The limit that is left.** A failure to write back is not known until the next sync of that file, which for the data file is the next checkpoint. Between the failure and that sync a reader can be given a page as it was before. LMDB has the same limit.
- This does nothing for a sync that returns success and has not written: that is a device that lies, and no check here finds it but a checkpoint that does not verify.

**Sessions and epochs.** A session is the processes that have the database open, from the first that found no other alive until the last is gone. A session's first record is an epoch record, one more than any the journal holds, and it is synced before the session's first commit, its epoch commit, begins. Sequence numbers carry the epoch, so no sequence number or stamp is ever issued twice, even when unsynced commits were lost. A sequence number is 64 bits, the epoch in its upper half and the commit's place in the epoch in its lower, so it orders as the two do and a stamp is eight bytes. A session that makes more commits than half of that holds begins a new epoch where it stands, with a record as any epoch begins. A session that only reads appends nothing.

**A number is answered by its own epoch.** Whether a sequence number is durable is a comparison with the durable number only within one epoch. A recovery after a failed sync runs with processes attached, and one of them may hold the number of a commit the recovery lost: a commit it made and is waiting on, or a snapshot whose output it has not let out. Every number of the new epoch is after every number of the old one, so by comparison that number is durable, and it is not. So the answer has three values, durable, lost, and not yet, and goes by the number's own epoch:

- **Each epoch's first commit is its epoch commit**, which says where the epoch before it in the history ended, the place of its last commit, and puts that end into a tree of the kernel's own, the epochs tree. Replay applies it as any commit. It is appended once the epoch record is synced, and not with it: the epoch record numbers nothing, and nothing of an epoch is numbered before the epoch is durable. A commit numbered with the record would be a number a loss of power can take, and the next session, finding no record of that epoch, would begin it again and give the number to another commit. A writer that dies once the lock file says the epoch is begun and before its epoch commit is published leaves the newest commit of the epoch before: the next writer, under the writer lock, finds the epoch commit whole at the tail and takes it as any commit, or begins the epoch again, record and commit, before its own write. An epoch record nothing was published past is written over as any record at the tail is; no number of its epoch was given.
- **A recovery with processes attached appends the epoch record, syncs it, appends the epoch commit and syncs that**, since what they hold is answered by it. A session begun by a recovery that found nobody there does so at its first write, as before, since nobody holds a number from before; a session that only reads appends nothing.
- **A number of the current epoch** is durable once the durable number is not before it.
- **A number of an earlier epoch** is answered by an end only once the epoch commit that says it is durable. Until then a recovery may have kept commits it could read and the system never wrote, and a loss of power can still take them, and the end with them. Then the number is durable if its place is not past its epoch's end, and lost if it is, or if a durable epoch commit of a later epoch follows its epoch and says nothing of it: its epoch did not reach the history. It is never compared with a number of another epoch.
- The epochs tree is a tree of the kernel's own, as every tree whose name begins with a zero byte is, which the door refuses from a caller. Each entry is an epoch, the place of its last commit in the history, and the epoch whose epoch commit said so: what says when it is believed.
- The epochs tree outlives the lock file and the journal's trimming, so a process that held a number while it was expired, let the database go and attached again is answered rightly, whoever was there meanwhile. It grows by one entry a session.

**Anything big is staged**, so its bytes never enter the journal and never hold the writer lock:

1. Lease the extents: mark them in the lock file, under the writer lock. Nothing is journaled.
2. Fill and sync them outside the lock.
3. Link them in one small journaled commit, whose record names the extents and their checksums. The lease ends.

- **A lease is in the lock file and nowhere else.** It is no part of the tree, the journal or a checkpoint. A writer that dies gives it up with its own lock. After a crash the lock file isn't read, so an extent that was leased and never linked is simply free. No record reserves an extent, and none has to free one.
- **A lease is never taken from a live process.** Nothing fences its writes, so an extent taken back could still be written into. A stalled writer holds what it leased, and `stat` reports it.
- **A recovery with processes attached leaves their leases.** After a sync has failed the writers are still there, and one that is part-way through a value goes on filling its extent: it does not look at the flag until it next wants the writer lock. So this recovery reads the leases in the lock file, as a recovery after a crash does not, keeps each one whose process still holds its own lock, and replay allocates around them. The writer is expired with every other process. Its link is refused under the writer lock, and its lease goes when it lets the database go, or dies.
- **Replay keeps an extent for the link that names it.** An ordinary record names no pages, so replay allocates again and may choose differently. An extent that a link record still to be replayed names is given to nothing else.
- **A freed extent waits as any freed page does.** It is not given out again until the commit that freed it is at or before the checkpoint before the newest. Given out at once, a new value's bytes are written under a link the journal still holds. Given out after one checkpoint, they are written under a commit a fall back replays: recovery may start from the checkpoint before, and a commit it replays from there can read what was staged. An append reads a value's last chunk, and an edit reads the pages of a tree that was built aside. For a value no commit reads again one checkpoint would do, and the wait is the same for all.
- **A checkpoint holds what was freed at or before its commit.** What is freed while its data is synced and before its record is appended is no part of it: its tree still links that value.
- The same three moves stage a subtree: a bulk load, a restore, a reset or an index segment is built aside in leased extents and linked by a root swap.
- **What is staged is only as durable as its own sync.** The journal can replay every other commit from its record. A link's record names extents, and what is in them was written once and synced once. The checkpoint before the newest covers a checkpoint's sync that lied; nothing covers a fill's.

**The journal's files.** The journal is a chain of records in numbered segment files. Every record, whatever its kind, carries the chain hash of the one before it, the epoch of the session that appended it, and the durable sequence number known when it was appended. Recovery reads the last: what a record says was durable when it was appended was covered by a sync that succeeded, and everything after it is the stretch not known durable ([a sync that fails](#a-sync-that-fails)). It is also there so that damage past the point reading stops can one day be told from a crash, which a field added later could not do for files that already exist.

- **It is written only at its tail.** The tail is where the next record goes. It starts again where reading stopped after a crash, and at the head of each segment the journal moves into. A transaction that has no commit record, because its writer died or it gave up part-way, is gone over: the tail goes back to where it began, and what it wrote is written over, never stepped past. Everything from the tail on is dead: it stays where it was until it is written over, and the chain hash keeps any of it from being read as part of the history.
- **The chain leaves a segment by a seal record** and is read into the next segment only through one. Without it, dead records in what is left of an old segment would hide the segment after it.
- **A segment is used only once its creation is synced into its directory.** Segments are made ahead of need, so that sync is never on a commit's path. One used before then can be gone after a power loss, with every commit acknowledged in it. Its header, which says the database and its number, is written and synced before its creation is. So a segment whose header is not whole is one whose making was cut short, and nothing was ever written into it: it can only be the highest, and it is not read. Any other segment of the run whose header is not whole is damage, and the journal is refused.
- **Segments are made one at a time.** The next is not made until the last one's creation is synced. A creation that is not synced may be there after a power loss or not, as a deletion may, and two made at once could leave the second without the first. Made one at a time, the segments that are there are always consecutive at the top.
- **Reading starts at the run of consecutive segments that ends at the highest-numbered one.** Deleting a segment, like making one, reaches the disk only with a sync of the directory, so after a power loss a deleted segment can be back. One that is back the other side of a gap is no part of the journal, and a reader that started at the lowest segment it found would stop there and lose everything after it.
- **Reading may begin in the middle of the chain.** The first record read is taken on its own checksum, and every one after it must follow the one before. That is sound because a segment is written only from its head or from where reading stopped, so every record before a live record in its segment is live too.
- **Nothing is known that is not read.** A checkpoint record carries its commit's sequence number and roots. Where to start, which checkpoint to take and the newest epoch all come from the segments that are there. No pointer to any of them is kept anywhere.
- Segments wholly before the record of the commit that pages are reusable up to are deleted.

**Checkpoint**, in the background:

1. Under the writer lock, for as long as it takes to read them, note the committed commit C and its words from the copy in use: its number, its roots, its content hash, and where its free space is written. Unlocked, the copy can be written again under it by the commit after next, which writes the other copy and switches back; and at step 3 it is no longer C's, since commits come while the data file syncs.
2. Sync the data file.
3. Once C is published durable, and under the writer lock, append a checkpoint record for C, unless a checkpoint as new is already published. The append is under the in-progress word as a writer's is, since it can be torn as any can: a checkpointer that dies in it leaves the word set, and the next to take the lock writes over a record that is not whole and leaves one that is, which publishes nothing by being there. The wait is for the durable number to reach C, which only rises, so it ends however fast commits come; waiting instead for a moment when nothing committed is undurable would be waiting for something that comes and goes, and a writer that commits after every sync could keep a checkpoint from ever being taken and the journal from ever being trimmed.
4. Sync the journal through that record, and publish the checkpoint.
5. Pages become reusable up to the commit of the *previous* checkpoint, and segments wholly before that commit's record become deletable. The checkpointer deletes them, as the last step of the checkpoint that made them so; one that dies first leaves them to the next checkpoint. A feed's cursor holds back from this the segments from the one where the transaction before its first unprocessed commit ends, so that commit is read whole, up to the retention cap and no further: a consumer that falls behind the cap is told so and rebuilds from the tree, so no consumer keeps the journal's old end for ever. The trim point is the commit's record, not the checkpoint's: commits made while the data file was syncing lie between the two, and replay needs them. Since segments are deleted whole, the journal can begin inside a transaction whose first records are gone: a reading of it from its head (each commit after one seen, for a watch or a feed) holds its first commit as whole only if it read the end of a transaction before it, and otherwise holds only what comes after. Replay starts from a checkpoint's place, which is the end of a transaction.

- **A checkpoint can't be ahead of its journal.** Its record follows C's own, so the sync that makes it durable has made C durable.
- **A checkpoint record is of a durable commit.** It is not appended until C is published durable, by a sync like any other, which the checkpointer issues if nobody has. This is for the open after every process has died with the machine still up. Recovery then reads the journal from the page cache, where a checkpoint record may be one that no sync ever covered, and it publishes the checkpoint's commit as durable without syncing anything. Appended only after C's own record is on disk, a checkpoint record tells the truth about C whether it has reached the disk itself or not. In strict mode C is durable before its caller returns, and the rule costs nothing.
- **Two checkpointers need no protocol between them.** Appends are serialized by the writer lock, the checkpoint of the newest commit wins, and a late record for an older commit says nothing new. A checkpointer that stalls or dies at any step blocks no other.
- **The previous checkpoint is kept.** The journal is trimmed, and pages reused, up to the commit of the checkpoint before the newest. If the newest does not verify, because a sync of the data file returned without writing, recovery starts from the one before and replays further, and nothing acknowledged is lost. The price is one more interval of journal and of freed pages. It covers one such checkpoint. It does not cover a kernel that records every checkpoint before its sync: the next checkpoint would trim to one that was never synced.
- **Backpressure.** A checkpoint is forced when retained pages or journal size pass a bound. This is v1's `max(16 MiB, file/4)` rule, built in.

**Recovery** runs under the recovery lock when an opener finds no live process, or finds the poison flag. It syncs nothing:

1. Read the journal from the head of its newest run of segments, through each seal, to the first record that is not whole or does not follow the one before it.
2. Take the newest checkpoint it records whose commit's record was read and whose pages verify: walk every page stamped since the checkpoint before it, against the checksum and stamp its parent holds. That is one interval of writes, not the whole file. If it does not verify, take the checkpoint before it. If neither does, the database is refused.
3. Replay every record after that checkpoint, in order, through the normal write path, keeping each extent a link still ahead names, and comparing the content hash at each record.
4. Open. What is published as durable is the checkpoint's commit, or the durable number the last record read carries if that is later: that number was published once a sync had returned, so its commit is on the disk, even when the record that carries it was read from the page cache. The session's first sync finds the rest. So a session that only reads lets out what was durable before the crash without a sync of its own. Pages are reusable up to where they were before the crash: the checkpoint before the newest one the journal records, which after a fall back is the one recovery started from.

- **A fall back gives out what the run before could.** The checkpoint that did not verify was that run's newest, and it may have given out an extent on the strength of it, to a value whose link is in the tail. A recovery that counted only the checkpoint it took would have that extent still waiting when it replayed the link. The checkpoint it took is kept whole all the same: nothing freed after its commit is given out.
- **Recovery because of the flag does not wait for anyone.** When a sync has failed, every process is still there with the database open, and some are doing nothing and will not look at a flag until they next act. So the lock file carries a generation, and a process is attached under one. Every recovery raises it, the one that found nobody included, and it is never set back. The process that finds the flag takes the recovery lock and the writer lock and recovers; as recovery ends it raises the generation and clears the flag, in one store: the flag is a bit of the generation's word.
  - The flag is kept until recovery has ended. It covers the recovery itself, since nothing is given or committed while it is set, and a recovery that dies part-way leaves it set, which is what tells the next process there is one to finish.
  - A read ends by checking the flag and the generation, as it ends by checking its own slot, and is refused if the flag is set or the generation has moved. That is one load of the word and one compare with the generation its process attached under, which a set flag fails as a moved generation does.
  - A writer checks both once it holds the writer lock, and does not commit if either is against it.
  - A process attached under an old generation is expired. It lets the database go and attaches again by the ordinary way in. An idle one harms nothing and finds out when it next acts.
  - The recovery publishes in place: the writer's words into the copy not in use and the switch, the root word, the committed number and the checkpoints. The lock file is not laid out again, since that would set the generation back. It appends again the stretch after the durable number, begins the new epoch with its record and its epoch commit, syncs both and publishes that commit durable, and only then raises the generation and clears the flag. The process that recovered is attached under the new generation and goes on.
  - The slots of an expired process's readers are left to their leases. Their reads are refused by the generation, and what they hold back they hold for a lease at most.
  - This recovery takes no checkpoint newer than the one the session stands on, whose number the lock file holds. If that one does not verify, a lie found only now that the system has dropped what it gave up on, it takes the one before, which is whole and holds nothing leased, since a freed extent waits for the checkpoint before the newest. After a fall back, the checkpoint that did not verify is still the newest the journal records, and the session's tree was replayed from the one before it and need not be laid out as that one was: an extent that checkpoint has a page in can be free now, and leased. Its pages may verify by then, because replay wrote the missing ones again where they were. A recovery that took it would hold as a page an extent a writer is filling.
- **A checkpoint that did not verify is tried again by the next recovery that finds nobody there.** Whether it verifies is a matter of what the pages hold when they are read, and what its sync lied about may have reached the disk since. With nobody there nothing is leased, so nothing is being filled that its tree could hold.
- **An open after a clean close does nothing.** A clean close ends in a checkpoint, so the next open finds nothing to replay, writes nothing and syncs nothing.
- **Recovery can read the page cache.** On the boot the processes died in, what it reads may not be on disk yet. That is safe because nothing it writes, and nothing the session after it writes, can undo what the disk holds.
- **The first write of a session pays for the session.** The epoch record, its sync and the epoch commit come before the first commit, under the writer lock, so that whoever writes next finds the epoch not begun, or its record on the medium. Writers that come at the session's start wait for that sync, once a session. An open that only reads never pays.
- **A data file can't be opened without its journal**, which is where its roots are. `export` writes a database out as one self-contained file for handing to someone else.

| Failure | What the kernel does | What callers see |
| --- | --- | --- |
| A writer dies mid-commit, others alive | The in-progress word is set. The next writer writes over a record at the tail that is not whole, or replays and publishes a whole one, then clears the word | Readers never saw it. A whole record is a commit |
| Every process dies, the power stays on | Recovery, as above, from the page cache | Every commit a reader could have seen is there |
| The power goes | Recovery, as above | Every commit acknowledged durable is there, plus any later ones whose records reached disk in order |
| A sync of the journal fails | The poison flag is set, and no commit is made and no read given while it is. The next process to act recovers, with the others still attached: it replays from the checkpoint the session stands on and appends the journal's unsynced stretch again before any sync of it is believed | An error on that commit. Every other process is refused at its next operation and attaches again. Nothing is acknowledged that the failed sync was to cover. Commits of the unsynced stretch are lost if the system has dropped their records, though readers may have seen them |
| A checkpoint's sync of the data file fails | The checkpoint is not recorded and the flag is set. Recovery replays from the checkpoint before, which writes every page since again | The same. Until the failure was found, at that sync, a reader may have been given a page as it was before its commit |
| A page write fails | Nothing: the record was not appended | An error on that transaction |
| An append to the journal fails | Poison, as above | "Committed or unknown", never "aborted" |
| A checkpoint's sync of the data file returns without writing | The checkpoint does not verify, and recovery starts from the one before | Nothing: a longer open after the next crash |
| A staged value's sync returns without writing, and the power goes | Nothing can. The bytes were in no record, which is what staging is for, and its link is a commit like any other | The value is linked and its bytes are not there: a read of it fails its extent's checksum and says so. For a tree built aside, a bulk load or a restore, it is the tree |
| Disk full | Both files grow by preallocated chunks, so most failures arrive before a commit starts | `STORAGE_FULL` on that transaction |

Three things this removes:

- **Checkpoint metas.** There is no second root to keep in step with the journal, no pair of slots to alternate between, and no in-place write that a crash can tear.
- **Boot ids.** If any process is alive, the machine hasn't rebooted and the page cache is whole. If none is, recovery runs, and it costs one checkpoint interval of replay.
- **A page left at its earlier, valid content.** v1's notes rejected page checksums because a page's own checksum can't see this tear. A checksum held by the parent can.

On Windows a file is read the way it is written. Microsoft documents that views of one file are coherent with each other, in one process and between processes, and that a view and a `ReadFile` or `WriteFile` of the same file need not be; files on another machine are the exception to the first, and open refuses those unless asked. So the data file is written and read through views alone, by the writer, by readers, by recovery and by export and backup, and the journal through file calls alone. Whether one process's flush covers another process's view writes there is unverified, so until it is, each writer flushes its own.

Precedent: WiredTiger pairs no-overwrite checkpoints with a journal replayed from the last checkpoint. PostgreSQL records its checkpoints in the write-ahead log and makes segments ahead of need. TigerBeetle checks replicas' storage against each other byte for byte; the content hash here is the logical form of that check, which leaves layout free.

## Concurrency

Every cross-process wait is on a lock the kernel releases at death, or on a word in shared memory. There are no named semaphores.

**What is assumed of a lock that is waited for.** That one who waits for it is given it at some time, however often others take it and let it go in between. With that, every process that begins to open is open, or dead, at some time, once deaths and restarts stop. While they go on it need not be: each death in the middle of opening is a recovery for the next opener, under the recovery lock, so a process that crashes every time it opens can keep another behind recovery after recovery whatever the locks promise. Without it, two processes that open and close in turn can keep a third from the recovery lock for ever: it is free now and then, and never when the third looks. No system the kernel runs on promises an order among those waiting for a file lock, so this is an assumption and is written as one; a wait that is a blocking call and not a loop of tries is what makes it as good as the system's own queue.

**Locks**

- **Writer lock.** `flock` on macOS, an open-file-description lock on Linux, `LockFileEx` on Windows. macOS only made open-file-description locks public in macOS 14, so `flock` is the portable choice there.
- **Close-on-exec, always.** These locks belong to the open file description, so a spawned child that inherited the descriptor would keep the lock alive after its parent died. apack's agents are children of the process that has the database open.
- **Unlocked, then closed.** A lock is let go by unlocking it. Closing is not enough: a child the process is starting holds a copy of every descriptor from its start until it replaces itself, close-on-exec or not, and for that long a lock that was only closed is still held. In the probe, with children started in a loop, between one such lock in twenty and one in four was still held on Linux and on macOS, differing from run to run; none was on Windows.
- **A lock can read as held for a moment after its holder is dead.** There is no unlock after a death: the same child holds the copy until it replaces itself, and Windows says only that a dead process's locks are released in a time that depends on the system. So a refusal says that a holder was there a moment ago, and nothing is decided from one that would be unsafe if the holder were already gone. Waiting longer for the writer lock, keeping a dead reader's slot a little longer, and joining a database whose last process has just died are safe: the machine has not restarted, and no recovery has begun. A dead process's locks also go one at a time and in no order, so it passes through holding any one of them alone.
- **Not across a fork.** A process that forks and does not replace itself has a copy of every lock for as long as it lives. A database is not used in the child of a fork, as LMDB says of itself, and is closed before one.
- **One lock per file.** Each lock is its own small file, because flock has no byte ranges and POSIX range locks drop when any descriptor in the process closes. The set is: writer, recovery, and one of its own for each process that has the database open. Nothing is leased to prevent duplicate work: two checkpoints at once, or two folds, are safe, and the second finds nothing to add.
- **A process's own lock says it is there.** It holds it exclusively for as long as it has the database open; the same file holds its reader slots. Whether anyone is there is asked by trying each of those locks shared: being refused one means an exclusive holder, and only a process that has the database open is ever that. The files are found by listing the directory they are in, since the lock file's own table of them is not trusted before recovery, and one whose lock is given belongs to a process that is gone and is removed. A process makes a new file each time it opens, under a name that is never used twice, so not its process id alone: an asker that dies in the moment it holds a lock shared leaves that lock held, and a file used again would keep its owner waiting for it. It gives the file that name only once it holds the file's lock: under it unlocked while its process is still starting, the file would be a gone process's to anyone who asked, and forgotten.
- **Removing a file is tidying.** A file that was listed and is gone when it is opened belonged to a process that has closed, and reads as free. A file that cannot be removed yet is left for the next opener: everything is decided by the locks, and nothing by which files are there. On Windows every open of these files shares deletion, without which a file another process has open cannot be removed at all.
- **On Windows a lock is taken past the data.** A `LockFileEx` lock refuses `ReadFile` and `WriteFile` of the bytes it covers to every other handle, and a process's own lock file is also where its reader slots are. So every lock there is one byte far past anything the file holds, which a lock may cover and nothing reads.
- **Nobody takes a lock in order to ask.** The first design had one liveness lock that every process held shared, and asked by trying to take it exclusively. An opener that found nobody then held it, and if it died there, the next opener was refused by a dead process's lock and could not tell that from a live process's shared one: it joined a database nobody had recovered. A try for a lock shared leaves nothing behind that refuses another asker. It also leaves no step from exclusive to shared, which `flock` makes by dropping the lock first.
- **An opener asks under the recovery lock, and keeps it until it holds its own.** One that finds nobody recovers; one that is refused joins; each then takes its own lock, and only then lets the recovery lock go. Asked without the recovery lock, two openers each find nobody and one recovers under the other. Let go early, an opener holds nothing that says it is there, and the next finds nobody and recovers under it. And an opener takes its own lock last: two that held theirs from the start would each be what the other found. Every open takes the recovery lock, briefly.
- **One environment per file per process.** A process-wide registry keyed by the directory's path, with every link and `..` taken out, hands every opener the same environment. Two paths to one directory, as a bind mount gives, are two environments, each a process of its own to the kernel: safe, at the cost of a second hold. A second open in the same process, or from a worker thread, just works. The app's planned code index wants exactly that. At stage 2 it is one per thread (plan.md, Owed).

**Readers**

- **Slots.** Each process claims a block of reader slots once, held by that process's own lock file. Starting a read is three steps and no loop: mark the slot as pending, load the committed sequence number, and swap the mark for that number. A writer looks at the slots once in a transaction, one at a time, and a slot it finds pending it swaps for the newest commit: it gives the reader its snapshot. The reader's own swap is then refused, it sees what it was given, and it takes it by a second swap, of the whole word, from given that snapshot to holding it. That swap is refused only if the writer has marked the slot expired in between, and then the reader begins again; a store that did not look would put the reader's word over the writer's mark and have it read at a snapshot whose pages may be gone. So a slot is empty, pending, given, held or expired, and starting is a mark, a load and a swap, and after a refused swap one more. Whichever swap went through chose, and both choices are safe. If the reader's did, no look came between its mark and its swap, and the last look before the mark could free only what is older than anything the reader could then load. If the writer's did, the newest commit is whole at that look and held by the slot from then. No commit landing at any moment makes a reader begin again, which the load, store and check again that LMDB uses does. Ending a read stores zero. Blocks are added on demand, so there is no reader limit to hit.

What a reader reads is the root it loads once its slot holds a number ([Where the roots live](#commit-durability-and-recovery)), which is never older than anything a look has let go. So the start's rules are not what keeps a read whole: run without each of them, a reader that reads that root is never given reused bytes. They keep the number in the slot the commit read and a starting reader from beginning again; which of them the start needs once roots are read so is an open question ([plan.md](plan.md#open-questions)).
- **A slot is two words.** One is its state, changed only by a swap of the whole word: empty, pending, expired, or given or holding a snapshot, whose number is in the same word with its epoch cut to 30 bits. The epoch is told again as the newest with those bits that is not past the newest commit's, which a live reader's always is, since its epoch is the session's or the one before. The other word is when its lease began, stored before the swap that starts the lease: by the reader before it marks the slot and before it takes what it was given, by the writer before it gives. So a writer reads a lease no older than the state it read, or one of the reader's run before, which only expires early. A writer marks expired only a holder behind the newest commit, and a reader that starts again holds a number no older than that: so its swap never marks a reader that began after it looked. A writer stops looking at its own process's blocks at those it has made, since asking for one makes it.
- **A reader reads through a tree of its own.** It reads the commit the root word names, held to the root page's own checksum, over a descriptor of the data file of its own. Followed in the writer's tree, a commit had there without its space would be taken by the next write as followed, and the space not loaded.
- **Idle readers hold nothing.** A pooled read transaction pins no snapshot between uses. v1 recorded an idle cached reader growing a 1.6 MB file to 52 MB; that can't happen here.
- **Reader leases, on by default.** A snapshot older than its lease is marked expired by the writer, which may then reuse its pages. Every read operation ends with one atomic check of its own slot and of the generation, so an expired reader gets `SNAPSHOT_EXPIRED`, never stale bytes. File growth is bounded even when a caller forgets a snapshot. A slot a writer gave a snapshot has a lease of its own, counted from when it was given, and the reader's taking it starts a lease afresh, so a reader given a snapshot late in that lease is not expired at its first read. A reader that reaches its swap within a lease of being given is started; one that does not, a process paused or a thread parked that long, finds its slot expired and begins again. So a slot is never marked expired the moment a commit has put it behind, which would let a writer give a reader a snapshot, commit, and expire it before the reader has looked, every time, and make a loop of the steps that have none; and a reader that stops between its mark and its swap holds a snapshot back for one lease and no longer, as a reader that stops anywhere else does. Every error path and the fault handler check the slot first, so an expired reader that lands on a reused or punched page reports expiry and poisons nothing. Backups don't use leases; they take a retained root.
- **Oldest reader.** Computed once per write transaction, not once per page allocation.

**Writers**

- **`transact` stays synchronous and pessimistic.** It takes the writer lock at its first write, as apack-state's plan requires, and a unit that wrote nothing commits nothing.

**Group sync.** One sync runs at a time, guarded by a sync lock. Waiters wait on the durable sequence number.

**Wake.** A shared futex on Linux, `os_sync_wait_on_address` with its shared flag on macOS 14.4 and later, a named event on Windows. Older macOS falls back to v1's mailbox design: a FIFO per listener, no sockets, safe in a sandbox. A wake carries no data. The sequence numbers are the truth, so a lost wake costs delay and nothing else. On Windows the event is named in the session's own namespace (`Local\`), which does not reach a process of another logon session, such as a service: such a process sleeps to its timeout and looks again, which costs it delay and nothing else.

## Free space, savepoints and retained roots

One rule decides when a page may be reused, and everything that needs old pages kept is expressed as a holder under that rule.

**Reclamation**

- **Garbage queue.** Freed extents wait in a queue keyed by the commit that freed them.
- **The rule.** An entry is reusable once it is older than every holder: the oldest unexpired reader, the checkpoint before the newest durable one, and every retained root. Before there is a checkpoint before the newest, the newest is held in its place: it becomes the one before when the next is taken, which trims the journal up to its commit, and only a tree kept whole from when it was taken is one a recovery can fall back to. Before there is any checkpoint nothing is held: a recovery then replays from the empty database, which reads no page, and the journal is kept whole for it.
- **Free-extent tree.** Keyed by page number, merging neighbours on insert, with a size index so a contiguous run for a big value is an O(log n) lookup.
- **A commit's pages are taken in runs.** A commit is given its pages one after another from the smallest free extent that holds them all, and where none does, from the largest first. It is never given the lowest free page each time. The smallest extent that holds them all needs their count, which is known only when the commit is made, so a page is given its place at commit and not when it is first dirtied: until then it is in the dirty pool with no place. A checkpoint syncs every page written since the one before, and what that sync costs turns on where those pages lie far more than on how large they are (`page.size`). The size index is what finds the extent, and taking the smallest that fits leaves the long ones for big values.
- **Where no extent holds a commit, its values and its other pages are placed apart**, because they want opposite things. A key or a value too big for a cell lies in pages one after another, and each such run is kept first, the longest first, from the smallest free extent that holds it or else the end of the file: so a value leaves the long extents alone. The commit's other pages, which go one at a time, are then given the largest extents left, largest first, and are put into them in that order: so they lie in as few places as what is free allows, which is what a checkpoint's sync pays for. The values are kept theirs first, or the single pages would break up the extents they need.
- **What a commit stops using is found when the commit is made**, and not as the write goes. A page the write read into memory is written again somewhere else, so it and what it spilled are no longer used; a page the write still has as a page is used, with all under it; and a page it neither has nor read went whole. So a write that is given up, or goes back to a mark, has nothing to undo, and a commit that fails has freed nothing.
- **What a commit says of the space is written whole after its trees, and named with its roots.** Its free extents, what waits and for which commit, the subtrees dropped and not yet read, and how far pages have been given out are one run of pages, which the commit's words in the lock file and its checkpoint record name. A writer in any process has the space it builds on from there, and a recovery has it from its checkpoint's: kept in one process's memory, a writer in another could give out pages the first one's commits still use. It is given its pages last, from the smallest free extent that holds it as the space then is, or else the end of the file. Taking them only shortens an extent or uses one up, so it never needs more than it was given, and what it says is so with its own pages taken; the rest of its last page is zeros. The run the commit before named waits as any page that commit stopped using.
- **What a commit stops using is freed by a later commit, never by itself.** A commit frees, as it begins, what the commits up to the newest stopped using that no holder can read. What it stops using itself is what the newest commit reads, and the newest is all any reader or any other writer knows of until this one is published; its writer may die before then, and the newest is still the commit. Freed at once, a page of it could hold this commit's own space when the writer died, under every reader of the commit that is still the newest.
- **Drops and range deletes** queue a subtree's root and return. Later commits walk and free it in bounded batches. Until a subtree has been walked its pages wait under it, as the queue's do, with the commit that dropped it.

**Retained roots**

A retained root is a named, durable pin on one snapshot, and it reports how many bytes it is holding back.

- The checkpoint before the newest is one, since recovery may have to start from it.
- A running backup is one, and what it produces is the self-contained file `export` writes, since a data file can't be opened alone. An incremental backup waits for its snapshot to be durable, then copies only pages stamped since the previous backup. Stamps carry the epoch, so a stamp is never reused.
- A named snapshot for history or branching would be one. Nothing needs it yet; it costs nothing to leave possible.

**Restore, replace and reset are commits.** A restore loads into new trees, then swaps roots in one commit. Readers in other processes finish on the old snapshot, and the old trees are dropped lazily. This replaces v1's `replaceWith`, `adoptReplacement` and `DATA_REPLACED` epoch, and the CLI's `db-write.lock`. A reset is a drop.

**Giving space back**

- At a checkpoint, free extents over a threshold are hole-punched: `fallocate` with `PUNCH_HOLE` on Linux, `F_PUNCHHOLE` on APFS, a sparse-file zero range on Windows. Only pages no holder can read are punched.
- An incremental vacuum moves a few pages per commit from the file's tail into holes, then truncates. Copy-on-write makes a move an ordinary write.
- Punching under a live mapping is documented for Linux only. On macOS and Windows it is tested before it is enabled; the vacuum works without it.

**Savepoints**

- A savepoint is the write's trees as they were when it was set. A changed node in memory is shared, and copied only where it is changed, so a mark shares every node with the write until the write changes it: setting one costs a count for each tree the write has touched, and what it holds after that is the nodes changed inside it. Nothing is logged to be undone, and going back is having those trees again. Rolling back also takes the journal's tail back to the mark, when the transaction has written records already.
- apack-state nests three deep on every step: the step, each handler, each repository command. v2 gives each level an LMDB nested transaction of about 3 MiB.
- Dirty pages come from a bounded pool, and a large transaction spills as a whole. A changed page has no place in the file until its commit, since a place is chosen when the count is known and a parent needs its child's checksum: until then it is a node in memory.
  - **A spill.** The bound is looked at every 64 operations, so a write may pass it by what that many bring into memory: it is not a hard limit. When the nodes a write has in memory pass the bound, every one is packed and written as a commit writes them, from runs given as a commit's are, and the write's trees then hold them as pages with their checksums. The write goes on from there, and its next change of such a page reads it back. The pages are the write's own: reached by nothing published, so a writer that dies leaves them as free space nothing refers to, as it does any page it wrote. What the write had read of the commit before is noted as read, as if it were still in memory, so that the commit frees it.
  - **The write's own pages are freed at once.** When it commits, every page it spilled that its trees no longer reach, through the pages it spilled, is free at once: no reader or other writer ever knew of one. A page of the commit before that a spilled page still has as a child is used, as one the write has as a page is. Given up, every page it spilled is free; gone back to a mark, every page it spilled after the mark is, since a mark's trees are in memory and reach none of them.
  - **A mark is not spilled.** It holds what the write's trees were in memory when it was set, which a spill does not change; what it holds is outside the bound.
  - **A spill the system refuses changes nothing.** The pages it took are free again, the write is as it was in memory, and the next operation tries again: a spill is for memory, and no operation fails for one.


## Reads

Every read goes through one door that never creates a Rust reference into the map, so the engine stays memory-safe whatever happens to the file. [Sound Zero-Copy Mapped Storage](https://claude.ai/artifact/9aY1MzifcHP7puG9c11C1J) has the full design; this section adds what owning the stack changes.

- **The door.** `Mapped<'txn>` is the only type that touches mapped bytes. Structural values are read once, validated, and used from the copy. A fault becomes an error through an exception table and poisons the environment.
- **Kernels.** Work on payload bytes happens in a small set of audited kernels: compare, prefix match, checksum, copy out, posting-block decode, and distance over aligned quantized vectors. Code above them is safe Rust and computes on mapped bytes without copying them.
- **What read in place means.** Bytes are read in place when a kernel is given where they lie in the map and computes on them there, and nothing is copied out first: a key compared, a checksum taken, a distance summed. It never means a reference handed to the caller. So a big value is read in place by a kernel walking its extents, each held to its own checksum before it is believed, and a vector segment by the distance kernel at an offset; what the caller gets is the kernel's answer, or one copy.
- **One copy to JavaScript.** A result crosses to JS as one binary buffer in the wire format writes already use. A 16 MiB bytes value costs 16 MiB to read, where the audit measured 2.68 GB, and a `Date` or `Uint8Array` comes back as what was written.
- **One reservation, never remapped.** The file is mapped once into a large reserved range and grows inside it. There is no map-full error and no resize protocol between processes. Windows needs its own path, reserving address space and mapping the file in sections as it grows; that path is unverified.
- **A seam under the door.** Page access goes through a `PageStore` with two implementations: the map and the simulator. Nothing above the door can tell them apart, because nothing above it holds a reference. The seam is fixed from day one because the simulator needs it.
- **Read-only media.** A database opened without its lock file reads the newest checkpoint its journal records and nothing newer. Pages are reusable only up to the checkpoint before the newest, so such a reader is safe on the newest checkpoint or the one before it, and has to move on when a second newer one appears. That stays safe when a writer exists through another mount. v1 refused read-only mounts.
- **Open checks.** Open refuses network filesystems, FUSE and synced folders unless asked, and records device, inode and size so a replaced or truncated file is detected.

## Change detection

"What changed" gets three kernel answers, one per job, and elmdb maintains none of them.

| Answer | Where it comes from | Cost | Who uses it |
| --- | --- | --- | --- |
| Dirty ranges | Each journal record lists the exact keys written, the full range of any range delete, and the whole of any tree it makes, drops, names again or swaps: both names of a rename, and both trees of a swap. It also lists, as names of the catalog, the name of any tree it makes or drops and both names of a rename or a swap. A tree made by the first thing put into it is recorded as made, before the put, so that its name is among them | Free at commit | Watch fan-out, in this process and in others tailing the journal |
| Stamps | `changed_since(range, seq)` on the tree itself | O(log n) when nothing changed | A process that just opened or fell behind the journal; incremental backup; the proof that fan-out missed nothing |
| Records | The journal's key-level operations | Sequential read | Sync cursors, replication, derived-index maintenance, point-in-time restore |

**Tracked reads.** A read transaction opened as tracked records every key range it touches: gets, seeks, scans, counts and summary lookups, merged as they accumulate. Each read also records its tree's name in the catalog, since its answer is of the tree being there and of its layout even where it asks of no key. A missing key records the gap it fell in, so inserts are caught. A scan that stops early records only what it read, so a top-k or limited query gets the right watermark without any watermark code. A read of a tree that is not there records what it asked of that name all the same, so the tree's making is caught: a tree made holds nothing and writes no key, and a read of it answers otherwise than one of no tree, which is why a tree made or named again is dirty whole. A drop is dirty whole for the same reason. A listing of the trees is a read of the catalog's names and of no tree's keys: it records the range of names it lists, whether a tree has the name or not, and a make, a drop or a rename is dirty in the catalog at the name or names it changes, so a put leaves a listing alone. A range delete and a swap leave every tree they touch there, so the keys they take away or move would be enough; their full range is listed because it is short, where those keys are as many as the trees hold. Planner probes run in an untracked scope, so asking how many rows a plan would touch doesn't make a watch depend on them.

The read set of a query is then a fact the kernel reports, not something each operator must remember to record. A watch is that read set plus the snapshot's sequence number.

**The kernel reports; it does not match.** It says what a read touched and what a commit changed. Matching the two, which is an interval index of watch ranges stabbed by each commit's dirty ranges, is the consumer's: elmdb's here. A watch is stale when any of its ranges has a stamp newer than its snapshot. The dirty ranges are exact to the key. Only the stamp check is conservative: a leaf is one unit, and so is an entry whose interval moved. It cannot miss, because both sides are produced by the tree, not by code that mirrors it.

**Other processes.** They tail the journal for dirty ranges. One that falls behind the journal's retention checks its watches by stamp. Nothing falls back to invalidating everything, and there is no 4,096-commit window.

**Consumers with cursors.** A consumer stores the sequence number it has processed in a tree, in the same commit as what it derived. That is exactly-once processing. The app's SDK projections already work this way on v1's `changedSince`, `checkpoint` and `setCheckpoint`, which v2 removed.

**Retention.** A journal segment is kept until it is checkpointed and every registered cursor has passed it, up to a size cap. A consumer past the cap is told so and rebuilds from the tree.

**Wake.** Each commit bumps the wake word in the lock file. Waiters block on it where the platform allows and otherwise poll it, which is one atomic load.

## Derived indexes

Indexes split into two classes by what they cost a commit. Cheap ones are updated in full inside it. Heavy ones take a small delta inside it, and a background maintainer does the expensive part.

| Class | Indexes | In the commit | In the background |
| --- | --- | --- | --- |
| Synchronous | Unique, value, collation order | Every entry. Unique has to be | Nothing |
| Materialized | Text, trigram, vector, rank | A few small keys in the index's delta tree, plus the entity's forward record | Folding the delta into immutable segments; merging segments |

**One function.** Every index change is `apply(entity, old forward record, new row)`. A commit calls it for the rows it writes, and what it writes to the index is journaled with them. Building an index over data that is already there calls it for every entity, into a tree built aside in leased extents; the entities on primary leaves stamped since the build began are then caught up, and the tree is linked. A rebuild is that same build. There is no second path.

**The delta tree.** Ordinary small keys, such as term then entity, or a pending vector. A watch's dependence on it is a tracked key range like any other, exact to the term.

**Segments.** Big immutable values. Posting blocks keep their maxima as (term frequency, length) pairs, not scores, so they stay valid while collection statistics move. Exact document lengths and the forward record are kept, because exact BM25 has to subtract a changed document's old terms.

**Reads.** A query merges the segments with the delta tree at its snapshot, and the delta wins. Collection statistics merge the same way.

- Text and trigram results are identical to those of a fully folded index.
- Vector search is approximate in segments and exact in the delta, so a fold can change its results. A fold counts as a change for vector watches.

**Maintenance commits.** A fold or a merge changes how an index is stored, not what it means. Such commits are flagged, and watch fan-out skips them for the exact indexes. The rebuild check below is what earns that flag.

**The maintainer.** Any process may run it.

- Nothing stops two from folding the same slice. The result is installed by compare-and-put of the watermark under the writer lock, so the second finds nothing to install and a stalled one blocks nobody.
- Segment bytes are written outside the writer lock, as staged big values.
- When a delta passes a size bound, the next writer folds a bounded slice itself after its commit returns, never on the commit path.

**Recovery.** Index trees are journaled like any other. The delta keys a commit writes are in its record, and a fold's record links the staged segment and deletes the keys it folded. Replay leaves each index where the journal left it, and nothing has to be brought forward.

**Check.** A check rebuilds aside, in leased extents, and compares the two as logical streams: term, entity, frequency, positions. It doesn't compare bytes, because tier-merged segments and a one-shot build lay the same content out differently.

**Layout for computing in place.** A vector segment stores quantized vectors at aligned, fixed offsets with the graph beside them, so a neighbour fetch is offset arithmetic and a distance is one kernel call on mapped bytes.

Precedent: Lucene and Tantivy segments for text; FreshDiskANN and LanceDB for vectors.

## Verification

Every guarantee has a check that fails if the guarantee breaks, and the protocol models are written before the code they model. The models of the journal (commit, checkpoint and recovery), of staged values, of opening, of recovery after a failed sync and of what such a sync leaves unwritten, of reclamation, of stamps and of tracked reads are in `crates/models`, and each rule above that a model was run without is a test there.

| Guarantee | Held by |
| --- | --- |
| Any crash opens to a committed prefix no older than the last durable acknowledgement | A simulator that models page and journal writes one by one. Between syncs it enumerates which unsynced writes survive and where one tears: exhaustively for small windows, seeded beyond, and a failure names its seed |
| Replay equals live | After every test sequence, and for every checkpoint position in it, recovering from checkpoint plus journal gives the same keys and values as the live state. In the field, every recovery checks it against each record's content hash |
| A stamp never hides a change | Property: if `changed_since(range, S)` says no, the range's contents equal snapshot S. Removed leaves, range deletes and root swaps are the hard cases, and interval stamps exist for them. ZFS shipped send bugs in its equivalent (hole birth times) |
| Tracked reads miss nothing | Property: if re-running a tracked read after a commit gives a different result, its ranges intersect that commit's dirty ranges. Proven once in the kernel, not once per query operator: a model of the tree's calls and every commit, every state of it visited (`crates/models`) |
| Counts and summaries are exact | Compared against a plain scan after random operations; associativity of each built-in summary is property-tested |
| No page is reused while a holder can read it | A model of the reclamation rule with readers, leases, checkpoints and retained roots, every state of it visited (`crates/models`). In tests, page accounting: every page is exactly one of meta, reachable from a held root, queued, or free |
| An expired reader never returns reused bytes | loom and shuttle over the slot protocol and the end-of-operation check |
| Memory-safe on any file contents | A fuzzer that chooses the value of every individual load; Kani on the door's arithmetic; Miri over the simulated door |
| The format doesn't drift | Golden bytes for every on-disk encoding. A changed byte without a version bump fails |
| Derived indexes equal a rebuild | Rebuild aside and compare logical streams. Corrupt one random byte in any index and the check must fail |
| Every answer has one value | For exact indexes, scores and results compared bitwise: folded against unfolded, with a limit against without, paged against unpaged |
| Behaviour matches LMDB where both apply | The same operation sequences run against the LMDB wrapper and a `BTreeMap` model |
| Nothing is left behind by a death | `kill -9` at every step of commit, checkpoint and recovery, with other processes waiting, on Linux, macOS and Windows |
| Tests that mean something | Mutation testing over the kernel; a survivor is killed or listed with its reason |

Real faults run in CI as well: sync failures injected with device-mapper targets, LazyFS for lost and torn writes, truncation under readers, and flipped bits.

Three properties came out of the adversarial review and get their own checks: a sequence number is never issued twice across a recovery; replay never allocates over a staged extent; a maintenance commit never changes a query's answer.

The JS-visible async edges (watch delivery, sync completion, maintainer progress) take an injected clock and scheduler, so apack-orderings can enumerate their interleavings the way it already does for apack-state's row checks.

## Ecosystem

The kernel is a standalone crate that knows nothing about elmdb, with an API whose defaults are the safe configuration.

```rust
let db = Db::open(path)?;                      // safe to call; durable by default; nothing to size
let notes = db.tree("notes", Tree::new().summary(Count))?;

let commit = db.write(|tx| {
    tx.put(&notes, key, value)?;
    let mark = tx.savepoint();
    if tx.insert(&notes, other, value)?.existed() { tx.rollback_to(mark); }
    Ok(())
})?;                                           // -> Commit { seq, durable }
commit.durable.wait()?;                        // or don't: that is the whole durability setting
                                               // -> Durable, or Lost: a recovery after a failed sync lost it

let (page, reads) = db.read_tracked(|tx| tx.range(&notes, lo..hi).take(20).collect())?;
db.changed_since(&reads, page_seq)?;           // did anything this read touched change?
db.changes(cursor)?;                           // the journal, from a cursor
```

**The door as stage 2 has it** (`crates/hardwood`), for what stage 2's exemplars need: a step, an output gate, several processes, and a count, an offset and a page each a seek. Tracked reads, `changed_since` and the feed are stage 3's.

- **`Db::open(path)`** opens the database in a directory, made if it is not there, through the real system. It joins the session somebody has open or recovers it. A second open of the same directory in the same process is handed the same database (One environment per file per process).
- **`db.write(|tx| ..)`** is one commit of whatever the closure did, answered with what it answered and the commit's number; an error from the closure gives the write up. **`tx.unit(|tx| ..)`** is a nested unit, a savepoint gone back to if the unit fails and released if it does not, nested as deep as the caller nests. A tree is made by the first write into it; a name that begins with a zero byte is refused, being the kernel's own.
- **`db.read(|snap| ..)`** reads one snapshot, and answers with the number of the commit it read: what its output is let out at. A snapshot that expires under the read is answered as expired, whatever the closure answered. **`snap.pages_read()`** is how many pages the snapshot has read from the file, so that a seek is seen to be one. **`db.durable(seq)`** answers durable, lost or not yet; **`db.wait_durable(seq)`** syncs and answers durable or lost. Nothing is chosen at open.
- **`db.wait_for_commit(after)`** sleeps until a commit after `after` is published by any process, on the wake word.
- **At stage 3:** `db.read_tracked(|snap| ..)` answers also with every range the read touched, a watch's ranges; `db.changes(after)` gives each commit after `after` with the ranges it changed, or nothing if the journal no longer holds them all; `snap.changed_since(tree, range, since)` asks the stamps, for a watch that fell behind; and `tx.advance(name, seq)` puts a feed consumer's cursor in the commit that holds what it derived, which `snap.cursor(name)` reads. A consumer that rebuilds does so in that write and puts its cursor at `tx.reads_from()`, the commit the write reads from.
- **A session told it is poisoned is recovered by the door**, before the call is made again; a call refused because its process is expired attaches again first. Each is done only where nothing of the caller's has run: the check that refuses comes before the closure.
- **A database is one thread's.** The kernel's tree shares nodes by reference counts that are not atomic, so the door's database is not sent between threads; a second thread opens its own, which the registry does not share across threads.

**Errors a caller can never get**, because nothing in the design produces them: map full, readers full, bad reader slot, map resized, too many trees, transaction full, key too long, a comparator mismatch, a stale reader holding the file open.

**What a caller cannot configure wrongly:** there is no flag that trades away integrity. The only unsafe mode is named `test_no_sync` and stamps the file so a normal open refuses it.

**What ships with it**

- **A format specification** with golden files, so the format is a document and not an implementation.
- **`verify`, `stat`, `dump` and `export` tools.** `stat` reports space by holder: readers, checkpoints, retained roots, leases, garbage. `export` writes a database as one self-contained file.
- **Order-preserving codecs** for integers, floats, strings and tuples: the encodings `elmdb-wire` already has.

**What it doesn't try to be:** file-compatible with LMDB, a server, or a SQL engine.

**Licence.** MIT or Apache-2.0, with no C dependency and no third-party notice to ship.

**The name.** Hardwood. It was planned as `lmdb-rust`; the file format and the commit model are not LMDB's, so it has a name of its own. LMDB is the lineage, not the interface.
