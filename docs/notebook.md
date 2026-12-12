# The notebook

What happened while this was built that no other file keeps: what was found and how, what a check caught, what
review changed, what was believed and turned out wrong, and how the work itself was done. It is kept for
whoever writes this up.
[plan.md](plan.md) has what was decided and why, [not-building.md](not-building.md) what was cut,
[claims.md](claims.md) what is held and by what, and `records/` the readings. None of that is said again here.

**How it is kept.**

- Entries are added and never rewritten. One that turns out wrong gets an entry that says so, with its date.
- An entry written later from a pull request's own text says so, and carries the pull request's date. Those
  here are a third or so of what the 151 merged pull requests on the kernel hold.
- An entry is dated, says who wrote it (the kernel's writer, the reviewer, the measurer, or the user), is a few
  sentences, and names the pull request, the run or the record it is about.
- The change that lands a piece adds its entry: what it was before, what it is after, what was not expected.
- **A figure here is not a reading of record.** Where an entry gives one it says what read it and under what.
  Anything written up for others cites `records/` for what is claimed of speed, and this file only for how a
  thing was found.

## What was found

- **2026-12-11, the kernel's writer. design.md said segments were made ahead of need, and they never were.** W22,
  from hardwood-performance's count (97 segments made in 480 flushes of a reply appended to): design.md had said
  since 60ad280 that segments are made ahead, so that their syncs are never on a commit's path, and no claim held
  it. `Journal::ready` has one caller, `Journal::append`, at the seal of a record that does not fit. Making ahead
  would move the two syncs and not remove them, and outside the writer lock it would break what W10's read of
  `journal::make` found: the length asked is handed to the grow, which holds only where nobody grows the segment
  between. So W22 makes them larger instead, 16 MiB, and design.md says what the code does. Written before the run:
  60 commits of 300 KiB make one segment at 16 MiB and 19 at the least; both came out so, the record 307,282 bytes,
  54 to a segment of 16 MiB and 3 to one of the least. The door's tests had 1 MiB in their figures: the
  backpressure bound of 34 segments is 4, and the feed caps of two segments are one. No test told a cap of 4 from
  one of 64, so one writes 90 MiB behind a cursor with the cap left as it is. The cap was first made 4 segments,
  and the kernel's own tests, whose segments are the least, then kept 4 MiB for a cursor and failed two: it is 64
  MiB in bytes now. The reviewer then found that the due of a checkpoint and the cap both counted every segment
  behind the tail at the counting process's own size, so a door process over segments of the least was due a
  checkpoint every 1 MiB and kept 4 for a cursor. Counting by the tail's length alone would not do: a process makes
  each segment it seals into at its own size, so a join of another size leaves the segments mixed. Each is counted
  at the length this process knows it to have, or the tail's where it knows none (`Journal::between`,
  `Journal::back`), held both ways by `cursors.rs`. Three hand mutants, each caught:
  the cap at 64 (`opens.rs`), a making to its own size over a longer one (`journal.rs`), the door making at the
  least (`door.rs`).

- **2026-12-11, the kernel's writer. A write opens without measuring the data file.** W11, the last of #388's
  asks, its model first (`models/room.rs`, #405). The lock file counts the takes of the writer lock, every taker
  adding one as it marks; one that finds the count as its own last take left it trusts the length its store
  knows. Written before the run: in a release build no ask a commit, none more where it grows, and one where
  another's commit came between. The commit test came out as written, the case of another's commit with it. The
  seal test missed by one a seal in both builds: the next segment's making asks its length (`Journal::make`), since
  another's failed seal may have made it already, and that ask had been counted among the grows' while a grow of the
  data file asked one too. Now that a grow asks none it stands apart, so a seal asks two more than a commit, as
  design.md already said. Not expected: `abandoned.rs`, which stops a commit with a panic before or after each call
  it makes, failed in a build with checks. A grow that panics once the system has grown the file left the store's
  length as it was before, and the next grow was handed that. The store now forgets the length before it grows or
  cuts and sets it once the call returns, so a panic anywhere leaves it unknown. `measured.rs` holds the claim on
  the simulated system: a writer alone, a commit after another's, after a panic, after an abandoned write. Four hand
  mutants: two survived, each by the other, a mark that forgot nothing and a `ready` that trusted any length it
  knew, since the mark forgot the length and `ready` checked the count as well. One way is kept, the mark's, and
  each mutant of it fails, as an ask too few in a release build and as a length the file does not have in one with
  checks. An unwind or an abandon that kept its take fails `measured.rs` by its count alone: with both, no check
  saw a wrong length, the store's own order keeping it right. Kept anyway, as the model has it: one ask after a
  panic inside the kernel, which is a defect's, before what it knew is trusted again.

- **2026-12-11, the kernel's writer. W12 asked nothing it needed to, and its first check could fail with no defect.**
  The piece as first written read without asking only within what the open knew, and asked past it. A mutant that
  read without asking everywhere would pass every case: a file longer than the open knew reads whole, and one
  shorter reads short and is asked then, so the ask past what the open knew answered nothing the read did not.
  It reads without asking everywhere now. Two reads the read cannot answer: one of nothing, which reads nothing past
  the end, where asking first says past it; and one ending past `i64::MAX`, which the system refuses as an error,
  not as a short read. Either is reached by a crafted page number, so both ask first. And the check in a build with
  checks asked first and held the read to it, which another process cutting or growing the file between the ask and
  the read would fail; it asks again where the two differ and holds nothing where the length moved. Asking twice
  at every copy would have broken `counted.rs`'s one ask a copy at most, so it asks the second time only there.
  Linux's runner then failed it, in a build with checks, where a test reads a file of `/sys` that says it is a page
  long and holds a line: asked first, the read was within; it read short; the length had not moved; the check called
  that a defect. It is not one: asking first finds it within and reads too, short, so the two answer alike. The check
  now holds only the one answer they can differ by, a read whole where asking first said past the end, and the
  reviewer's false alarm of a cut and a grow back between the asks goes with the other way.

- **2026-12-11, the kernel's writer. A segment's length is a floor, not a fact.** W10, the journal's ask of its
  segment at every append, from the measurer's count (#388). track.md had it as a length known once a segment is
  opened or readied and kept, held equal to an ask. Checking that nothing changes a segment's length but a making
  found one making that does: a writer whose seal failed leaves the next segment made and not moved into, and the
  next writer makes it again at its own size, which is an open's parameter and may be longer. So a process keeps
  what it learned as a floor, which nothing lowers since nothing cuts a segment, and asks again only where a
  record does not fit by it. A crafted segment made longer by another process reaches that ask; taking the floor
  for the length fails it, the journal sealed where the segment once ended. Written before the run: one ask a
  commit and two where it grows, in a release build, and two and four in one with checks. Each came out as
  written. A second mutant, the length asked and not kept, passed every test until `counted.rs` was given a hold
  opened again, whose commits after its first now ask as a made one's do. The reviewer's plants found two more the
  tests did not see, the length a making learned not kept: no counted commit crossed a seal. `counted.rs` now counts
  forty commits of 100,000 bytes from the first after a make, across the seals the journal's files show: one that
  seals asks two more, the old segment's and the new one's, and the one after it asks as any, as written before
  the run. That catches the readying's keep. The making's keep of the first segment still passes: the ask it saves
  is the epoch record's, appended inside `Hold::make`, which nothing counts, once a database. Let stand with it, as
  the reviewer agreed: a floor read with `<` for `<=`, and a making that answers its size for its length, each an
  ask more only where a record ends at a seal's room exactly or a segment was made longer before.

- **2026-12-11, the kernel's writer. A grow asked the length the store had just asked.** W9, from the measurer's
  count (#388): a commit that grows the data file asked its length four times, two of them for the grow, the
  store to know its room and the file to be sure it would not cut. The file grows only under the writer lock, so
  the first ask holds until the second; `File::grow_from` hands it on, the real file takes it, and every other file,
  each one that only passes a call on among them, asks as before. Written before the run: two asks a commit and
  three where it grows, in a release build, and four still in one with checks, which asks again to hold what it
  was handed. Each came out as written. Two hand mutants: a real grow that asks again fails `counted.rs`, and a
  store that hands a length one off fails six of `store.rs`'s tests, by the simulation's hold of it. The reviewer
  found that it passed `written.rs`, whose file passes `grow` on and not `grow_from`, as fourteen of the tests'
  files do: so the trait's own `grow_from` holds what it is handed in a build with checks, and the mutant fails
  `written.rs` too.

- **2026-12-11, the kernel's writer. The sync lock had the writer lock's defect, older than it.** The reviewer
  made `panics.rs` fail on any panic it did not plant, which it had caught as its own: on master it failed at
  step 5, the sim refusing a process that asked for the sync lock it already held, after a panic planted in step
  4's sync. `sync_lock` loaded the durable number once it held the lock and before any guard was made, and a sync
  without the writer lock looked at what it noted between taking the lock and running under its guard. Both are
  under the guard now. Each half undone fails the reviewer's test: the guard left unarmed at call 465, a look
  before the guard at call 466. It is the shape D2c's panic in the mark had, found there by the same test before
  it was made to fail on panics not its own.

- **2026-12-11, the kernel's writer. The route R12 did not take, still the model's design.** With R12 on master,
  its reader loads the committed number again once its slot holds and reads a tree it kept only where the number is
  still its own, and every other reader reads the root word; so the writer's refused give still counts nothing, and
  the one-line fix to `look_at` the entry below names is not made (the reviewer agreed). `reclaim.rs`'s
  `Protocol::DESIGN` still counted the slot, so the design the model checked was not the kernel's. It counts nothing
  now: the design's runs ask every property but that a slot keeps what it holds whole, which it does not keep and
  its readers do not need, and the run that shows that property broken, and R12's reader without its second load
  reading reused pages, are runs of the design itself. Counting the slot is the alternative's runs.
- **2026-12-11, the kernel's writer. W8's assert fired in the night's long test.** `the_kernel_answers_as_the_reference_on_deep_trees_at_length`
  failed at master on "a join wrote again the pages it read", at seeds 1, 4 and 10 of ten deep trees. Two things
  were wrong with the decision, both in what it weighed and not in the assert. Two branches were weighed with the
  second's first *written* entry under the separator, where the join gives the separator to its first entry: they
  differ where this write emptied that entry, and the pair cut back was joined. And a join was weighed only as two
  pages, where the node it joined into may itself have been made by joins: a leaf of six rows, then two, then two,
  each join seen as not cutting back where the last two met, was cut at six and eight, the three pages it was read
  as. The decision now weighs every place its parts met, which joins keep in every build and not only in one with
  checks. That turned up a third thing: a part that held nothing is no page, and a join of it reads and writes
  nothing more, so such a join is always made, or what is small beside it stops there (`account.rs` caught that,
  at a page of 187 bytes). The old rule's count of joins cut back now counts one more in `joined.rs`: the page
  before an emptied one and a small one, read and written as it was. Of four mutants then missed by `joined.rs`
  and caught by none of the kernel's tests, one said a rule was weighed that need not be: what joins made of the
  second of two. The second is small, so all of it lies in one page of their cut, and a cut where its parts met
  never comes; weighing those places made the join where the cut was only where the two meet, and wrote the page
  before again as it was. `what_joins_made_of_the_second_of_two_is_not_weighed` built it by hand: two leaves of the
  tree written where one was, red first, and one after. The two others, which keep a place at a node's start or end
  among where its pages begin, change only what the assert after the joining holds, which holds. And the reviewer, on #391,
  found where parts met kept as places, counted in rows or written entries: settling what a join of branches puts
  side by side may join an entry to the one before it and take it away, and a place counted after it is then
  another entry's, which the weighing of the next join and the check after the joining read. They are kept by the
  key of the row or entry after each now, found when weighed; a key settling took away is gone, its two sides one.
  `a_tree_that_only_shrinks_is_no_larger_than_by_the_old_rule` meets it, and now says so. No decision is known to
  have gone wrong by the places; looking for the newest entry first takes away a search over all of them per join.
  The reviewer's plant that recorded a joined branch's own first key, not its parent's separator, survived the join
  tests, and I took it for equivalent: a fence, I said, is the separator its parent holds for it. An assert of that
  failed in eight tests, the deep tree's first (a fence of key/25 under a separator of key/18846): a branch's first
  entry keeps the key it was written with. With the plant the place's key is not in the joined branch, and drops as
  if settling took it. A check after the join, before anything settles, that the key is there now fails it in
  three files.
- **2026-12-11, the kernel's writer. A wait that synced to a number the durable number was past.** elmdb (issue
  370): `wait_durable` for a commit of an earlier epoch, once the current epoch had a commit and no sync, answered
  not yet for as long as it waited. The answer for such a number waits on the newer epoch's first commit, which says
  where the older epoch ended; the wait synced to the number itself, which compares before the durable number, and so
  synced nothing. `Hold::sync_to` came in D3b's findings without a rule in the model: `epochs.rs` had syncs only of
  everything. Its caller now has a sync of its own, to its number, and a liveness check fair to no other sync; the
  rule is a sync for an earlier epoch's number to the newest epoch's first commit, and without it the caller is never
  answered (11 steps, then its sync syncs nothing for ever). The kernel's test fails on master. Of three hand
  mutants, a sync to the newest, `<=` for `<`, and the number itself, each fails a test.
- **2026-12-11, the kernel's writer. A follower's space was not as its commit said it.** W7's note had a follower
  that stopped at a page of its own commit holding the space as that commit said it, with nothing changed since
  under the writer lock. The lease tests found otherwise at once: the follower had freed (414, 2) itself, a release
  outside any write, which no commit had said. Rebuilding had hidden it, since it built from what was said and threw
  the space away. Applying now sets such changes aside first, and holds each page to the space as said; the debug
  definition, what rebuilding comes to, is compared at every follow, refusals included. What the format's reader
  refuses (an extent at page 0, past its page's own end, or out of order) a single page cannot say, so the follow's
  own end check is reached by a later page's end falling under what an earlier one put in, and its check of page 0
  was never reached and is not there. The cost was written as the same at 100 free extents and at 10,000, and under
  32: it was under 32, and not the same (8 and 5), because the commits measured changed different amounts, by where
  what was freed lay. Of 19 hand mutants, 3 went unseen at first,
  each a branch for what the follower changed itself or for a lease, and each has a case now. The whole kernel's tests
  then found what the follow file's did not: a write abandoned partway (`abandoned.rs`, `unwinds.rs`) leaves its own
  changes and what it held out in the space, which applying kept and rebuilding threw away. A follow after one builds
  the space again.

  The reviewer then found the cost held by construction: what was counted was raised by the sizes of the changed
  lists, so it could only equal them, and a follow that walked every free extent before a page read the same 8 and 5.
  Counted by the space's own look instead, as a commit's are, two things showed. The steady follow at 10,000 free read
  9,968, all of it the test's own check of the follower's space, taken before the count was read; the follow itself
  looked at 7. And the follow of a commit that released 64 entries, all waiting under one commit, looked at 2,171:
  each entry was found by a scan of what waited under its commit, so a release of `k` looked at `k²/2`, and one of
  ten thousand would look at fifty million. What waits under a commit is now looked at once a follow, by the follow
  and by the space doing it, and that commit came to 155. Every commit of the run that adds to the chain is held to
  eight looks for each extent changed and sixteen more, written before the reading, and three small follows to the
  figure (11, 3 and 1, and 8 and 3 with a lease). Thirteen hand mutants of what is looked at are each caught.
- **2026-12-11, the kernel's writer. A length asked before every write.** hardwood-performance, counting system
  calls in a commit, found 27 asks of the file's length for 24 writes: `Handle::write` asked before each, to refuse
  one past the end, though the handle already kept a known length for reads through the map. A write within what
  the open knows now asks nothing; `len()` keeps what it learns. The simulated system still refuses a write past the
  end, always knowing the length, so the kernel's own mistake is still found there. Two hand mutants, a write that
  always asks and a `len()` that does not keep what it learns, each fail the new test.
- **2026-12-11, the kernel's writer. A swap the model made one step, and a reader it did not have.**
  hardwood-performance, building R12, a reader that begins from the tree the reader before it left where its slot
  holds that very commit, found that a slot holding a number does not keep that commit whole. A writer that finds
  a slot pending swaps it for given the newest; the reader's own swap may go first, with a number it loaded before
  the commit just made; and the writer, refused, counted nothing, on the word that the reader held no older than
  the newest. The next commit may then reuse what the held one had. `reclaim.rs` could not show it: its writer
  read a slot and gave it in one step. It loads, then gives, now, as `readers::look_at` does, and its five runs say
  what was found. Today's readers, which read the root word once their slot holds a number, read nothing reused,
  but a slot does not keep what it holds (17 steps). A reader of a tree it kept, at what its slot holds, reads
  reused pages (17 steps). Loading the committed number again once the slot holds, and reading the kept tree only
  if it is still that number, is sound; so is a writer that counts what a refused give finds the slot holding,
  with or without that second load. The second is the kernel's to take: one line of `look_at`, and the comment
  there, which was wrong, made true. design.md says what today's readers rest on, and that R12 changes it.
- **2026-12-08, the measurer. A checksum a byte at a step came to half of a point read, timed by a scratch
  program.** A point read through the door took about 22 µs where LMDB's took about 1; about 11 µs of it was
  CRC32C over a 4 KiB page, one table, a byte at a step, and a point read meets four pages. Eight tables brought a
  page to about 2.3 µs and the processor's instruction to about 0.5 µs (scratch program, an Apple M-series, under
  load). #251 and #256; the decision is in plan.md. Found by timing the parts of one read, after a reading of the
  whole had said only "slow".
- **2026-12-08, the measurer. The floor of a point read on this format came to LMDB's in a scratch program.** With
  the pages above the leaf kept and the leaf copied and its sum taken by the instruction, a point read came to 0.9
  to 1.2 µs in a scratch program against LMDB's 1.1. So summing every page costs nothing that shows against a map
  that sums none, once the sum is the instruction's and a page is summed once. Everything between 9.6 µs and that
  floor is work the design does not ask for: a store opened for each reader, a page copied twice, a page's
  structure walked at each read.
- **2026-12-08, the measurer. An unsynced step read 11 to 13 times LMDB's in a scratch program, and none of it was
  the design.** A step of ten handlers with nothing synced: about 3.9 ms on the door, 0.25 to 0.34 ms on LMDB
  (processor time on the thread, 200 steps, a fifth-scale copy of the app's store). 3.2 ms was the commit. Of
  that, 1.3 ms was saying what changed in the free space, by reading all of it twice and comparing; 1.4 ms was
  building the commit's pages twice, once to count them; and the directory was listed to begin every write. A
  commit of one row cost 1.5 ms on that file and 0.11 ms on an empty one: the cost grew with the file and not with
  the change. What each piece is and what is done about it is [track.md](track.md), W1 to W6.
- **2026-12-08, the measurer. Every cost found grew with something the operation did not touch.** The free
  list, the directory, the rows of a leaf beside the one changed. A reading finds such a cost only once it is
  slow, and only on the file it was read on. That is why the bounds became claims counted on the simulated
  system (`cost.*`, #257) and not only records.
- **2026-12-08, the measurer. A leaf changed in place was the writer's leaf, byte for byte, in a scratch run.** A
  row put into a copy of a page where it lies, the cells below moved and the slots after it rewritten, gave
  exactly the bytes `leaf::Writer` lays for the same rows in 18,833 of 18,833 cases over 6,474 leaves of the
  door's own file (scratch program; the prefix standing). It costs about 1.4 µs a leaf against about 45 µs for
  turning the page into rows and laying it out again. So the format's "one way to write a leaf" does not have to
  mean one piece of code that writes it.
- **2026-12-08, the measurer. What sat above the door cost more than the door, in one build read by a scratch
  program.** In elmdb's v3 build on the door, each get crossed to an owner thread and back (5 to 10 µs each), and
  each read of the engine was a snapshot of its own. Neither is this repository's, and both were larger than
  anything in the kernel's read path once the checksum was fixed. #204.
- **2026-12-09, the measurer and the reviewer. The instruction's sum on the runner: a point read from 8.6 times
  LMDB's to 6.31.** With a page summed by the processor's instruction on master (#256), the runner's reading (run
  48259124922, a quiet macOS runner; refused on speed, as it must be until the claim holds) has a point read in
  one snapshot at 9.6 µs against LMDB's 1.5, a read with a snapshot around it at 65.7 against 2.9, a scan of
  100,000 rows at 16.34 ms against 4.88, and a count at 89.6 µs against 1.23 ms. The measurer's scratch reading on
  a loaded machine had said 6 to 7 times before the run was dispatched, from one leaf's sum moving off the tables.
  What is left of a point read is not the sum: the same key read again, with nothing summed, costs over 5 µs in
  the scratch program.

- **2026-12-09, the reviewer and the kernel's writer. Six pages for a path of five, from a cut and a join
  that disagreed.** E2's reading had one settled commit of one key, at 4 KiB and 2 million rows of 64-byte keys,
  write a tree page more than its path. Read page by page, three of 41 such commits did: two leaves of 20 rows
  where one leaf is written, and twice two branches of about 36 entries. A page that overflows is cut in halves by
  bytes under the prefix the two share, and each half then takes a longer prefix of its own: 20 rows that weigh
  2,059 bytes at the pair's prefix weigh 2,040 at their own, under the half of 4,096 that makes a node small. So
  the next commit to touch either half joined it to its neighbour and cut the two back where they had been. The
  first remedy, a node left alone down to a quarter, was dropped before it was written: no line set once clears
  a prefix's gain, which can be the prefix's limit a row. The join is now weighed by the write's own cut, and
  left alone where that cut is the one already there. Its first run showed two more things believed and wrong: that the trees would be the old rule's, page for page (the old rule's join of two
  left one node that a third small one joined, and three were cut together, so W8 is a change of shape, measured:
  no higher, and within two pages in a hundred), and that a settled commit of one key would never write past its
  path (a node beside a fuller one is evened out once, which is the half rule working). Two lines written on the
  way were taken out again because no tree reached them: a join left alone also where the cut would only move the
  split to one no more even, which nothing in thirty-six shapes of tree ever met, and two branches joined anyway
  where a page at their edge was small, which would read and write the two again to cut them back. The property
  first asked for, that a join leaves no page it writes small, was false of rebalances: a large row where the
  cut falls, or a half's longer prefix, leaves one under half. What tells the waste is what the join writes: the
  pages it read, cut where they met, which is now asserted of every node joins made, as it finally stands.
- **2026-12-09, the kernel's writer. A model kinder than the system.** W4's model (`membership.rs`) first let a
  process that went and came back keep its place in a writer's kept listing, under the index it had, so the
  writer looked at the slots of a file it had never listed. design.md has a process make a new file under a name
  never used twice each time it opens, and the model now keeps names. I wrote at first that the rule to add at
  every attach could not break without names. Checked before it went in, it breaks either way, in 20 steps: a
  writer that lists while the process is gone has no name for it at all. What names change is that no run of
  the model passes by a look the kernel would not make.

- **2026-12-10, the kernel's writer. A short value linked beside a key no record holds.** `Db::put` linked any value
  whose put no record holds, whatever its length. With a key of nearly a record and a value of 100 bytes, a link
  fits a record where the put does not, so the value was linked; but a cell names pages only for a value longer than
  a cell holds, and the commit was refused by the leaf's writer as a tree no page may hold (`NotTheTree(OverLimit)`).
  Found reading W5's change of a leaf, where such a row is one no buffer can lay. A put now links only a value
  longer than a cell holds, as `Hold::sealed` already asked, and the rest is refused at the commit as too large
  (`long.rs`, at 4,096- and 8,192-byte pages, each side of where a cell ends).
- **2026-12-10, the kernel's writer. With long keys, the greedy cut is not monotone in the prefix.** W5 had a
  buffer that fits a page be one page at the commit. With keys that go on elsewhere it is not: a long key's cell is
  its prefix-free head and a spill, so a shorter prefix does not lengthen it, while the stored prefix costs bytes.
  Rows a page holds under the prefix all of them share were cut by `leaf_cuts` where the first of them share a longer
  one, and the debug check that a buffer is one page fired on a run of `by_rows.rs` with long keys. The commit's cuts
  decide now: a buffer they make more than one page is written through them, its rests kept where they begin where
  they began. A buffer with no long key is one page under any cut, as a longer prefix only shortens its cells, so
  only one with a long key pays for the cuts.
- **2026-12-10, the kernel's writer. A row no leaf holds: a short value linked.** A value short enough for a cell is
  linked when no record holds it beside a long key, so a `Value::There` shorter than a cell's limit is a row a
  buffer cannot lay. Reached by a drawn put in `laid.rs`'s property test, it panicked as "unreachable" in the change;
  the change goes as rows there, as it did before W5.

- **2026-12-11, the kernel's writer. A writer open and idle made every read read its unsynced tail again.** D2b
  read on from the newest commit a record names durable. A writer that synced and then wrote nothing more left that
  number in the lock file, where a read-only open cannot look, so every read read again what it had appended since
  the last record that carried it: 0.26 to 7.3 ms a get where a closed writer's was 4 µs. D2c's writer appends a
  record that carries the number, a vouch, when a sync leaves every commit durable and the newest record does not
  say so. Its model (#366) settled who appends it when several processes go idle at once: the holder of the writer
  lock marks why it holds it, and a sync waits only behind a vouch, which holds the lock for a look and an append,
  and leaves the record to any other holder, which looks as it lets go. Written before the run: behind a vouch that
  never ends, ten waits of a tenth of a second and no record; with a write holding the lock, no wait and one record,
  the write's; a read after a hundred commits and a sync, 48 bytes where it read 9,706. Each came out as written on
  the first run. The one compile error was a name: the look under the lock and the count of vouches were both
  `vouched`. The whole kernel suite then failed ten files, and two of them were the code's. Every take of the writer
  lock woke the word's sleepers, a call to the system at each begin that `membership.rs` counted: the wake is now
  made only while a word of the lock file counts a waiter. And the vouch's tries, which never wait, broke counts
  written of the steps around them: a checkpoint has a seventh step where its round made something durable, and a
  waiter's tries are held as the round's and the look's apart. The rest read the journal's tail, now a vouch past
  where they looked, or set up a recovery whose last record carried less than the newest: those leave the record
  to a write held open. One, that no holder of the sync lock is passed, held with the clock's jumps on its 32
  seeds by their draws, and the looks' calls moved one: it runs with the clock still, as what it holds needs. The
  checks crate then failed four files on CI and on the desk. One was the code's, below under what a check caught.
  The rest D2c moves by design: a round writes the vouch after its sync, a write and no sync (`rounds.rs`); a look's
  tries in a wait are held apart (`group_sync.rs`); the slow waiter, slow by turns, runs with the clock still, since
  one load fewer as nothing is wanted moved seed 52 onto an earned pass; and a recovery after a session that vouched
  answers a number of the epoch lost Lost at once, before any sync, where the power kept the record (`attached.rs`).
  And #389's read with the writer closed, at every count of small commits, now reads the vouch: 48 bytes where it
  read 198, and where no commit followed the load 48 where it read the whole journal, 252,257. The bytes came out as
  written; the copies did not, three where two were written, since a record is read as its length and then whole,
  and four bytes more say nothing follows.

- **2026-12-10, the kernel's writer. A check that read the whole journal to say two numbers.** D2's read-only open
  checked, after each read, that its checkpoint was still the newest or the one before, by reading the journal again
  from the oldest segment kept and decoding every operation in it. D2b keeps what the open read and reads on from
  where it ended. Two things can make that reading wrong where the old one was not. A writer whose machine lost
  power writes over what it had not synced, which the reader read: so the record that ended the reading is read
  again first, and its chain hash, over every byte before it, says the journal up to there is as it was. And a trim
  can delete segments the reading on comes to: only a trim deletes one, and one past where the open read is trimmed
  only once a checkpoint committed since is held before the newest, so the read expired. A mutant that checked only
  that a record was where the last began survived the first crafted rewrite, whose new record began elsewhere; the
  rewrite was made to put a whole record there.

  The reviewer then broke the first: a record's chain hash is read from the record, and says what lay before it when
  it was appended, not that it still does. A failed write-back loses unsynced sectors one by one, so the open's last
  record, in the next segment, was kept while the long transaction before it was lost, and a recovering writer took
  two checkpoints where it had been: the record was whole, its hash as read, and the read was answered two checkpoints
  behind. What is held now is what lies from the end of the newest commit a record names durable, read again to the
  last reading's end by the chain. A mutant that let that reading come to the end by other records survived until a
  crafted recovering writer's records were sized to end exactly there.
- **2026-12-10, the kernel's writer. Zeros where a value ends, over bytes that were not the ones meant.** W3c writes
  a commit's long values with its pages, the last page padded with zeros. The crafted check of the pad laid the value
  where a deleted value had lain, to read zeros where that one's bytes were; those pages held none of its bytes before
  the commit, since the small commits after the delete had taken them and written their own pages there. So the check
  plants bytes in the free pages the value takes, and reads zeros past its end after. The figure written before the reading was exact, a call for each run counted at every commit; it held at
  every commit, and the 80 commits' calls fell from 3,433 to 2,152.

## What a check caught

For the kernel's writer and the reviewer to fill from their own work: a defect a model found before the code
was written, a survivor of a mutant run that showed a test checked nothing, a property no run could break. Each
with what kind of check it was, and whether a test of the ordinary kind would have found it.

- **2026-12-11, the kernel's writer. A panic in the mark left the writer lock held for good.** D2c's first build
  marked why the writer lock was held just after taking it, and made the guard that lets the lock go on an unwind
  after that. The mark may call the system to wake a waiter, and a panic there unwound past a lock with no guard:
  the reviewer's check that panics at each call in turn (`panics.rs`) found the other process asleep on it, with
  nothing left to wake it. The guard now comes first at each of the three takes, and the count of those waiting
  behind a vouch is a guard of its own, so that a look that unwinds leaves the count as it found it. A test of the
  ordinary kind would not have found it: the wake panics only where a system call does.

- **2026-12-09, the measurer and the kernel's writer. A review found a check the model could not tell from a wrong
  one; the model then broke it in 11 steps.** The first model of a store a process's readers share (#264) had a
  reader stop being live only by a recovery, so a check that reads its slot again and a check that remembers its
  hold was confirmed were the same program in it. The measurer's review asked for a lease's expiry as a step and for
  "live" to be read from the slot. With that in, and the rule off, a confirmed reader whose lease runs out, its
  commit freed and the place written by the next commit, copies damage and poisons a store with nothing wrong:
  Begins, Marks, Confirms, Expires, Takes, Finishes, Publishes, Frees, Takes, Copies, Checks. The design holds with
  two of fault, expiry and recovery at a time (17.2M, 14.2M and 5.9M states), and at four commits and four reads
  with no fault, expiry or recovery (5.2M, depth 33); all three together pass the 20M limit at three commits and
  three reads, and hold at three commits and two reads (9.0M), where one reader's read has all three in it. What
  took the counts down was making a mark of what was reached a mark of the step alone, so marks no longer
  multiplied states. A test of the ordinary kind would not have found it: a lease runs out only under a reader
  stalled past it, and the code would have been the check that remembers.
- **2026-12-09, the measurer. A review of a design found a read that would never be summed.** The first design
  for a store that a process's readers share remembered which page numbers it had summed. A page number is used
  again once its page is freed, so in a store that lives for days, bytes written at a number used again would
  be believed without ever being held to their checksum. Found by reading the design against the reuse rule,
  before a model or a line of code. The model now has both rules and the property that tells them apart
  ([track.md](track.md), R1).
- **2026-12-08, the kernel's writer. A model found two rules of the chain of space pages before the code.** In
  the model of the chain (#253, `space_log.rs`): a follow that stops at the first chain page of a commit no
  newer than its own, and not at exactly its own, breaks in five steps, since a recovery went back past its
  commit and what came after is no longer on the chain. And the chain before a chain's first page, freed at
  once and not left waiting under the commit that begins the chain again, breaks in six: the checkpoint before
  the newest may name it, and a recovery go back to it. Both rules are in design.md because the model found
  them.
- **2026-12-08, the kernel's writer. A stand-in that said it was empty.** Counting a commit's pages from its
  cuts (W2), the child a counted page hands its parent said it held no rows. The catalog refuses an entry with
  a root and no rows, so every commit failed. The unit tests found it at once.
- **2026-12-08, the kernel's writer. An assert that failed on right code.** The first assert for "writing takes
  nothing that was not counted" (W2) held the pass that writes to the runs it was given. It failed at once and
  the code was right: where no free run holds a commit, its single pages are meant to come one at a time from
  the file's end. The check became "pages placed are no more than pages counted", with the old counting pass
  kept in debug builds as the definition.
- **2026-12-08, the kernel's writer. The test's model was wrong before the code was.** The randomized test of
  the recorded space (W1) took every free page inside a lease for held out. A page given back inside a lease
  is free and not held out until the lease is held out again. The test now tracks what is held out as the
  kernel does.
- **2026-12-08, the kernel's writer. Two changes that each passed alone.** #252's new test of spills built the
  checks' account of the space as one extent; on #253's chain it is the chain's pages. Neither pull request's
  CI could see it. The merge's compile did.
- **2026-12-08, the kernel's writer. Three hand plants in the recorded space, all caught.** A change that comes
  and goes not cancelling in the record; a release not undone on going back; the waiting total's bound off by
  one. The first two were caught twice over, by the seeded test and by the kernel's own assert at commit. The
  third only by the seeded test, since the total is asserted only where it is asked for: an assert sees what
  the runs that reach it do.
- **2026-12-08, the reviewer. A model property no run could break.** In the feed's model (#250), a mutant run
  (48156934804) left alive the property "an end lost puts the cursor back" made always true. A recovery
  restored the cursors from the durable ones by how the model was built, so the property could never fail. The
  fix was a rule of the protocol, a recovery puts the cursors back, whose absence breaks the property in three
  steps; the run after (48196350219) killed the mutant. No test of the ordinary kind would have found it: the
  property passed.
- **2026-12-08, the reviewer. A mutant run checks only what its runner compiles.** Seven mutants of the
  system's CRC32C (#251) survived on an x86-64 runner: they were in the AArch64 path and in the path for a
  processor with no instruction, which that runner never builds. The AArch64 path is held by the check on
  macOS, which asserts the instruction took every sum. The survivors are noted and not killed.
- **2026-12-08, the reviewer. A refused spill, and a page given twice.** Review of #252 asked what a refused
  spill leaves, now that a spill frees pages before it writes. The check that answered it refuses the write,
  commits and walks the space; a hand mutant that keeps a given page in the spilled list is caught there, as
  pages both given and free.
- **2026-12-08, the reviewer. A hang is not a kill.** A mutant of `Db::reopened` (`+=` made `*=`, #224) loops
  for ever. One run (47929175854) marked it caught and another (48051067296) timed out, by what stopped the run
  first. It is let stand as a timeout with both runs named, until a test with a bounded loop makes it a kill.
- **2026-12-09, the reviewer. A page format checked from its description.** The chain's page (#253, #254) was
  written byte by byte from the format's table by a hand that did not write the encoder, and held to the
  encoder both ways.
- **2026-12-08, the reviewer. Five points of review that went into the chain's design.** #253: a follow only
  under the writer lock; every commit writes at least one chain page, so a follower always finds its own;
  chain pages taken singly from the smallest free extents, so the chain does not grow the map it records; a
  bump of the format's version with golden bytes; and checks in the walk for a page both in the chain and
  free, and for the chain's bound.
- **2026-12-01, the kernel's writer, from the pull request's text. #2: the first models found the design wrong or
  silent in eight places.** Two durable roots were kept in step by the order of syncs, and a replay chose where
  pages go again. The journal became the only root. The check after found a segment's creation, unsynced, modelled
  only as gone: two made at once can leave the second without the first, and the open is refused in 4 steps.
- **2026-12-01, the kernel's writer, from the pull request's text. #11: one lock for who is alive lets an opener
  join a database nobody recovered.** In the session's model: one liveness lock asked for exclusively, with a dead
  process's locks let go late and in any order, in 11 steps. Each process now holds a lock of its own and the
  asker tries each one shared.
- **2026-12-01, the kernel's writer, from the pull request's text. #32: a recovery published an undurable commit
  as durable.** The journal's model in parts. The reader's gate had read a ghost value; with that fixed, a
  recovery that read a checkpoint's record from the page cache published a commit that was not durable. Without
  the rule that a checkpoint's record is of a durable commit, "what is published as durable is on disk" breaks in
  12 steps.
- **2026-12-02, the kernel's writer, from the pull request's text. #90: a torn checkpoint record was never
  visited.** A checkpoint's append was one step in the model. Made several, a torn record is reached in four. With
  two rules both off (checkpoints tried by commit, the checkpoint's tree verified) recovery starts from a
  checkpoint whose pages were used again, in 34 steps; either rule alone holds.
- **2026-12-02, the kernel's writer, from the pull request's text. #92, #94: durability is not a comparison with
  the durable number.** In the model of epochs, without an answer given by its epoch's end, a lost number is
  answered durable in 7 steps. Treating the epoch's record as the epoch's commit gave a number out twice in 8, so
  the epoch's record numbers nothing.
- **2026-12-02, the kernel's writer, from the pull request's text. #99, #101: the order the writer's words are
  stored in.** The catalog's root stored after the number, or loaded with it, each breaks reclamation in 17 steps.
  Publishing needs a switch between two copies of the writer's words: the root stored before the switch breaks in
  14, and one copy written in place in 6.
- **2026-12-02, the kernel's writer, from the pull request's text. #105: a liveness check that passed for
  nothing.** A stretch appended by a process that died before syncing is vouched for by nobody, and the durable
  number stops for ever, a loop of 9 steps. The first check of it said "eventually", which the start state met; it
  passed until it was made "leads to".
- **2026-12-06, the kernel's writer, from the pull request's text. #217: an open that says it restored after clean
  deaths.** An open looks only a bounded distance past where reading stopped. The next session's records can reach
  a later record a power loss kept, in 15 steps. A session's first write now zeros past its tail.
- **2026-12-07, the kernel's writer and the reviewer, from the pull request's text. #229, #230: a check, then a
  fix, then a model, each finding the one before unsound.** First the reviewer's check of what a tree is owed
  (#230) found a yes that nothing owes: with pages of few entries, settling joins two branches and the write cuts
  them again where they met, so the first's interval moved though its keys had not. The reviewer's fix kept each
  joined part's own interval. Then the join was modelled, and the model of stamps found both #229 as first pushed
  and that fix alone unsound: a join written as one page kept the interval of the node joined into. With intervals
  not kept, which was what the kernel did, "a yes is owed" breaks in 5 steps.
- **2026-12-08, the kernel's writer, from the pull request's text. #237: an epoch's first commit was never
  synced.** A new liveness check in the model of epochs found that making a hold synced the epoch's record and not
  its first commit, so a number from a history lost whole was never answered. Two rules were added; 928,811
  states.
- **2026-12-01, the kernel's writer, from the pull request's text. #83: survivors that were code nobody needed,
  and one that was a cost.** The first whole mutant run left about 25 mutants alive in redundant code, which was
  removed. One showed a cost: an emptied branch kept its weight, so its neighbour was written again to join
  nothing, and that had made the test of a page giving way test something else.
- **2026-12-02, the kernel's writer, from the pull request's text. #104: a test that never required what it was
  named for.** The first mutant run on the commit showed the test of a dying writer never required a whole record
  to count as a commit. The test now reads the journal itself.
- **2026-12-03, the kernel's writer and the reviewer, from the pull request's text. #118, #120: an arm no mutant
  run could reach, deleted by hand, and every test passed.** The reviewer deleted the wildcard arm of the replay
  that clears a transaction's parts, and every test of the kernel passed. The mutant tool deletes match arms but
  never a wildcard one, since that leaves the match not exhaustive, so no run of it could have reached this. The
  reviewer's test in #120 has two power losses: a writer dies at each call of a transaction of three records,
  power is lost, recovery opens, a small commit follows, power is lost again, and recovery must find that commit
  and none of the parts. It asserts that more than 10 of its runs left parts with no commit; 62 did.
- **2026-12-03, the kernel's writer, from the pull request's text. #111: a surviving plant showed a flag was
  redundant, and wrong.** A plant that hid a forgotten process's slots by a flag survived. The flag said what the
  file's name already said, and said it wrongly once a restart brings the file back. It was removed.
- **2026-12-04, the kernel's writer, from the pull request's text. #160: two tests that asserted nothing.**
  Survivors showed two tests asserted nothing and one rule was needless. A golden epoch record of 40 bytes would
  have passed while unreadable.
- **2026-12-06, the kernel's writer and the reviewer, from the pull request's text. #220: syncs moved and deleted
  by hand, and most suites passed.** The reviewer moved the sync of staged values before the write of what was
  spilled, and four suites passed. A second plant moved a load's sync before its leaves and branches were written:
  one suite caught it, and only through a load outside a write; two others passed. Deleting the sync of staged
  values outright was caught only because the case of a failed sync then saw no sync to fail. The review asked for
  cases of power loss in the suites that had passed.
- **2026-12-07, the kernel's writer, from the pull request's text. #232: a check only a model can hold.** A check
  in the lock file's noting of a commit survives every suite without its comparison, since no call of the system
  lets a test stop the writer in the middle of publishing. Only the model of publishing holds it, at 12 steps.
- **2026-12-08, the kernel's writer, from the pull request's text. #248: mutants of a model.** A mutant run over
  the models found a survivor in the model of staging. None of its three sets of bounds reached a sync failing
  while a write holds the writer, so a fourth set was added.
- **2026-12-09, the kernel's writer. The shared store's model, first run: each rule off breaks its property.** The
  model of a store a process's readers share (R1), written after the measurer's review. At four commits and four
  reads it ran past 20 million states at depth 21: unfinished, not broken. At three and three it holds, 17,023,207
  states to depth 30, with every state it should reach reached (a live reader answered, a page read where another
  commit's was believed, an expired reader finding damage, a begin that lost its race going round, a page written
  wrong poisoning, a read after a recovery, a store's end raised). Each rule turned off breaks the property named
  for it: the end fixed and not following the file refuses a live reader for room in 8 steps; any reader poisoning
  poisons a store with nothing wrong, by an expired reader, in 7; belief by number and not by content answers a
  live reader a page written wrong and unsummed in 14; one store kept across a recovery refuses readers after it
  by the earlier poison in 11.

- **2026-12-09, the reviewer's whole runs and the kernel's writer. A mutant caught or timed out by timing.** `*=`
  for `+=` where a value with no head is hashed again in pieces (`Db::reopened`) left the place at 0, and the loop
  spun. Whether cargo-mutants called it caught or timed out turned on whether another test failed first and stopped
  the run before 600 s: caught, timed out, then caught again over three hand-started whole runs (47929175854,
  48051067296, 48222839287), so its entry among those let stand went stale and the run failed the other way round.
  No whole run can be relied on while one mutant's answer is timing. The loop is now bounded by how many pieces
  there are, not by a place it moves on, so a mutant of it reads wrong bytes, which the hash refuses at once, or
  ends. A mutant that only spins says nothing about the tests; a loop whose bound a mutant can take away is what
  made it spin.

- **2026-12-09, the kernel's writer. A figure written before it was read, and wrong.** For elmdb's restore of a
  hundred trees, what a load holds in memory was expected to be a few pages, a leaf being filled and a branch a level,
  and the first reading agreed: none. It read the write's trees, which hold nothing of a load. A load keeps what each
  leaf it wrote is to its parent until it is done, so it grows with the tree, and copied all of it once more to write
  the branches. Counted where it is kept, it was 275 bytes a leaf. A figure that agrees with what was expected is read
  again for what it counts. Held only inside a band after that, seven mutants of the sum that makes the figure lived
  through it: a part subtracted, multiplied or mis-sized moved the sum by less than the band was wide. It is held now
  by what the allocator gives back when the load is dropped, counted by an allocator that counts for the thread
  (`hardwood_measure::heap`), equal at nineteen stops from one row to four extents, and each of the seven fails at its
  first stop. A figure a structure gives of itself is held to a measure that reads none of what it sums.
- **2026-12-09, the reviewer and the kernel's writer. A page size the door could not be asked for.** To read what
  a larger page buys (hardwood#275), the times needed the door to make a database at 8 and 16 KiB, which the format
  had always taken and the door never offered. Two rules were weighed for an open that asks a size of a database
  made at another: refuse it, or open the file at its own. Refusing would have the caller keep what each database
  was made with, which the file's header says already, so the file's own size wins and the door says which it is.

- **2026-12-09, the reviewer's mutant run and the kernel's writer. Five survivors in what W1 keeps of the space,
  and a test that never reached what it was for.** The reviewer's run of `space.rs` left five: in holding out and in
  claiming, `at < end` and `first < at + held` each made `<=`, and a filter of pieces of no pages made `>=`. A test
  that a lease or a claim only touching an extent changes nothing of it killed the four comparisons. Writing it found
  a defect: a lease of no pages inside a free extent split it in two that touch, which a commit would then say. The
  filter was equivalent, since joining takes a piece of no pages as nothing, and is gone. The two sites now share one
  test of whether extents overlap. The space now holds itself whole after each change in a build that checks itself.
  `abandoned.rs`, which stops a commit at each of its calls, had reached no stop after a page of the stopped commit's
  chain was written (59 stops, none after a chain page), though the test said that was what it was for: the stopped
  commit's chain was one page. It now frees a row from every other leaf of a table scattered over hundreds, so its
  chain takes more pages; 3 of 665 stops come after one, and the test asserts at least one does. An ordinary test
  would have found the split lease only by asking for it; the mutant run is what asked.
- **2026-12-09, the kernel's writer. A race one schedule in two hundred reached.** W3 changed no journal code, and
  its push failed a test of the journal: a process joins while another trims. With fewer calls a commit, the
  schedule's seed 13 put another process's making of a segment between two reads an open made of it, the header
  and then a record past it, and the open called a whole journal damaged. The base passed all two hundred seeds and
  W3's head failed one. A change that moves when calls fall finds what was there; the fix is in the order of the
  reads, and the test that holds it makes the other process act between them by hand.
- **2026-12-09, the kernel's writer. Five plants that hung where they should have failed.** Of #261's twelve
  plants on CI, seven failed within minutes and five ran to the job's two hours. Each tripped a count asserted in a
  commit. In `a_process_joins_while_another_trims_the_journal`, the commit panicked in the part that commits,
  the schedule caught it and ran the others on, and they looked for ever for a flag only that part's finish set.
  `tracked.rs` had the same shape. The flag is now set by a guard dropped when the part ends, finished or
  panicked, and each looking part has a counted bound, held to four times what it comes to (61 and 72 looks at
  most, of 4,096). Planted again, the same count fails in a hundredth of a second. A test that waits on another
  part's success hides that part's failure as a timeout.
- **2026-12-09, the kernel's writer. The same shape a third time, found by capping the runner.** With those two
  bounded, five of the twelve plants still never ended: their runners were shut down, not timed out. Run one test
  at a time under a cap on memory, all five stopped in one test, `unwinds.rs`'s checkpoint given up at any step,
  asking for 8 GiB: its checkpointing part looked for a flag only the writing part's finish set, and kept every
  answer, so a panicked writer left it filling memory until the machine gave out. Bounded as the other two (at
  most 949 checkpoints asked for in a run, of 8,192), a writer that panics now ends the run at once. Reading the
  tests for the shape, `probes/tests/locks.rs` has it with real threads. Then every open loop in the kernel's and the checks'
  tests was read for it: six wait on a flag another part sets, of which five had no end but the flag (now each
  bounded, here, in #305 and in #310). Fifteen more end only on the kernel's own progress or the system's answer:
  committing until what was dropped is read, putting until a segment rolls or a checkpoint is due, walking a chain,
  asking again while refused, reading on to the newest. Each is now held to a count written beside it with the
  most it reaches, and each was shown to fail, naming that count, when held just under it.
- **2026-12-10, the kernel's writer. A loop that ended only when others stopped, found by D2c's model and its
  review.** A sync that finds the writer lock held leaves the vouching record to whoever holds it. As first written,
  a process that took the lock to vouch looked again once it let go, once. The design run failed in 29 steps: a sync
  that ended during its second hold left the record to it, and it had no look left. Looking again after every hold
  passed the run, and I called the loop bounded by the durable number's range. The reviewer, on #366, showed it was
  not: a process that commits between another's holds, and whose sync finds it holding, buys it one more round,
  without end, and a model with three commits cannot show that. The reviewer's bound, that a holder looks again only
  if nothing was committed since its round began, broke in the model in 22 steps: the record was left to the very
  holder told not to look. Any rule in which the sync never waits and only the holder looks again goes round, since
  the holder's own gap between its look and its letting go is where the next sync lands. So the rule changed. Every
  taker of the lock writes in a word of the lock file why it holds it, before its look; a sync that reads that a
  vouch holds waits for the lock, which a vouch holds for a look and an append; one that reads anything else leaves
  the record to that holder, which looks once when it lets go. Nothing loops, and a check holds that no process
  takes the lock to vouch twice in one round. The reviewer also had the model split a commit's append from its
  letting go, give it a recovery that takes the lock, and let a wait give up, which costs freshness only.
  Read on #366, two more. A hand mutant in which a sync answered by another's does not look passed: in the model the
  one that raised the number always looks after, and only its death between the two needs the answered look, and
  the model had no death. It has one now, with a ghost of who is still to look, and the end property allows a commit
  left unvouched only where what was to be looked at was left to nobody living. Writing that ghost took three runs,
  each a trace that showed it too generous or too strict: a death excused while another was still to look; a sync
  that left the record to a hold that then ended by a death, which hands it to nobody and costs freshness only; and
  a vouch counted as still to look after its look under the lock, its last. And a sync waited out a whole write
  behind a vouch: now every mark of the word wakes the waiters, and one woken reads it again and leaves the record
  to any holder but a vouch. The recovery that does not mark, removed, now breaks that sooner than the property that
  named it before.
- **2026-12-10, the kernel's writer. A page a refused commit wrote over, that the refusal left dropped.** #354's
  head, with W3c and #361 merged in, failed the reviewer's long run under refusals at one seed: a commit answered
  that its store was poisoned. A trace of the one page said why. A commit walked a page of a subtree dropped whole,
  queued it under the commit that dropped it, and freed it at once, since nothing held that one; its space chain
  then took it and wrote it; the write was refused after that, and the refusal put what was dropped back as it was,
  the page among it. The commit again read it, found the chain's page, and took it for damage. The defect was on
  master; the merge only moved which call a seed refuses. Two crafted tests hold it now (`walked.rs`): no commit
  writes a page that was not free, waiting or past the end as it began, and a commit refused at each call of each
  commit after a drop, before or once the call is made, with what the store kept let go, reads what was dropped as
  it was. The second needed both: a refusal once the call is made, as a system that wrote and failed answers, and
  the kept pages let go, as a long run lets them go, or the commit again reads the page it kept and not the file.
  The first fix freed the walked pages once the commit was made; the reviewer's check that the space a commit wrote
  is the one the kernel goes on with refused it at once. What a commit walks now waits under that commit. W3b's
  `runs.rs` case had reached a file grown with pages left free only through that release after the commit's pages
  were placed; it reaches it now by long values, each a run at the end of the file, and still fails with the end
  taken for the chain.
- **2026-12-10, the kernel's writer. A lock that a stopped holder kept.** D3b's sync lock made one sync at a time,
  and with it a living process stopped while it held the lock kept every other from durability and from a
  checkpoint. The kernel's tests ran another process between calls only where neither lock was held, so they could
  not see it; the reviewer's attached.rs stops a checkpointer at each of its calls, and found it on Linux
  (hardwood-performance's read of #350). Before D3b nothing a process held outside the writer lock kept anyone. A
  waiter now gives up on the lock, not on durability, after a second of the clock with the durable number unmoved,
  and syncs as every process did before. The model came first, with a holder stopped for ever and a raise and its
  store as two steps, since a give-up makes two raisers. The claim that said one sync at a time was withdrawn, not
  rewritten: with a give-up it is false, and what is claimed is what a give-up costs.
- **2026-12-10, the kernel's writer. Two places a build reads back what it laid out.** W3 keeps each page a build
  lays out until the build is done and then writes each run in one call. The kernel's own tests found the two
  places where something is read from the file before then: a load, which wrote each leaf as it went, and a root
  that gives way to its one child, which reads the child back. A load now writes under a plan of its own, and a
  root giving way writes what was kept first, so a commit's run is cut in two only where its root gives way.
- **2026-12-10, the kernel's writer. A link that was not the file, found by elmdb's lossy filesystem job.** A
  process names its own file once it holds the file's lock, and did it by a link and then removing the old name.
  On every local filesystem the link is the same file. elmdb's job over LazyFS, a filesystem in user space reached
  through libfuse's high-level interface by names, failed on its first round once elmdb held two databases open in
  one directory: there a link is a node of its own, whose lock nobody holds, so the second opener found the first
  gone, forgot it and recovered under it. No test of hardwood's could have found it: on its systems a link and a
  rename are alike, and the plant that puts the link back stands here. It is elmdb's job that holds it (#318).

- **2026-12-10, the kernel's writer. A stand-in told by its page.** Counting places every page at page 1, and a
  long key's rest can really lie at page 1 in a small file. A stand-in told by its page was taken for a placed rest,
  and a count left the rest unwritten: `account.rs` found pages freed and reached. Stand-ins are told by which keys
  wait (`placing`), never by a page. The same run found the count's list of kept rests was not carried to the write
  that frees, so a rest kept was freed; the count's plan now carries it.

## What review changed

- **2026-12-01, the kernel's writer, from the pull request's text. #14: a lock a dead asker can leave behind.**
  The asker's shared lock was modelled as one a dead asker can leave, which the writer had argued away. It can
  keep a process waiting on its own file used again, so each open now makes a new file.
- **2026-12-01, the kernel's writer, from the pull request's text. #24: what matters is the flag, not the
  generation.** After #20's review a read also ends by checking the poison flag. Raising the generation before
  recovery then stopped mattering; keeping the flag until recovery ends is what matters, so the generation is
  raised as recovery ends.
- **2026-12-01, the kernel's writer, from the pull request's text. #79: the first fix for a starved reader broke
  the file's bound.** A starting reader starved by commits was first fixed by never expiring a slot it was given,
  which broke bounded growth of the file. A given slot now has a lease of its own.
- **2026-12-02, the kernel's writer, from the pull request's text. #92: kept is not on the medium.** A failed sync
  on Linux marks pages clean that it never wrote. An epoch's end is believed only once its epoch commit is
  durable, and an answer of "lost" was added to durable.
- **2026-12-02, the kernel's writer, from the pull request's text. #101: the checkpointer read outside the lock.**
  It read the writer's copies outside the writer lock, where a later commit could write over them. It now notes
  them under the lock.
- **2026-12-03, the kernel's writer, from the pull request's text. #135: the feed's cap could trim the
  fall-back.** It could trim the segment of the checkpoint before the newest. It is clamped below it.
- **2026-12-06, the kernel's writer, from the pull request's text. #216: two things called unsynced.** With a
  failed sync allowed to mark clean any page the system held dirty, "unsynced" turned out to mean both pages held
  dirty and pages a lying sync left off the medium. The simulated system gained a mask for the second.
- **2026-12-07, the kernel's writer, from the pull request's text. #228: the code had drifted from its model.**
  Passing over the catalog root's interval was unsound, and the same hole was in every tree on master: all 225
  deleted keys asked of a tree of three levels answered unchanged.

- **2026-12-09, the kernel's writer, from the reviewer's answer to R1's plan. A reading store poisons nothing.**
  The model has a live reader's damage poison the store its process's readers share, and the plan kept that. The
  reviewer held that it takes away what a reader has today: each reader's store was its own, so a damaged page
  refused only the reads that reached it, and a shared store poisoned would refuse every read in the process until
  an attach nothing in the door starts. Once belief is by content nothing needs the poison: a page that fails its
  sum is never believed, and what is believed is of bytes summed whole. So the reading store answers damage for that
  read and poisons nothing, and the writer's store, whose next write rests on what it read, still poisons.
- **2026-12-09, the measurer, on #270; the reviewer took it. The model's marks were over runs that never reach the
  code's normal path.** The code was changed so a reading store poisons nothing, and the model was not: its store
  stopped answering at its first poison, so no run of it read on through a store after damage, and the five marks
  of `reader.believes-what-it-summed` held a store the code no longer has. The reviewer had held in review that no
  sixth rule was needed, since no property got weaker; what was missing was a property that a store that poisons
  breaks. The model now has the rule, off in the design, and the property that a live reader is refused only a page
  written wrong, whatever was answered before it in its store; with poisoning on, a run breaks it, and the design
  runs show a live reader answered its page after another was answered damage in the same store.
- **2026-12-09, the reviewer and the kernel's writer. Two more loops a mutant could keep from ending, and a stop
  no case reached.** #253's mutant run timed out where a commit takes the pages its chain needs: the inner loop's
  `<` made `==` or `>` took no page, and the outer `loop` found the change needing more for ever. The same class as
  `Db::reopened` (#272): caught or timed out by timing. Both loops are now counted, the inner by a range from what
  was taken to what is needed and the outer by 64 rounds, so a mutant of either ends in a refusal or a panic. The
  review asked that the bound's argument be held by a number and not only by its comment: a change of 2,942
  extents, said in 18 pages of the chain, found its pages in 2 rounds, and a check holds it to 3 at most. The same
  run let a follower's stop at `&&` made `||` live: a follower would stop at any page with its commit's stamp. No
  case had a page of that stamp that was not the one it had; one made again after a recovery went back past it,
  and one written again elsewhere, now kill it.
- **2026-12-10, the kernel's writer. A file a writer keeps a view of, and the check that read an add as a
  recovery.** W4 lets a writer keep another process's blocks of slots while the membership word stands, where
  before it had them only for one look. The measurer, reading it, found what that does on Windows: a file with a
  view cannot be removed, the removal that forgets a gone process is refused, quietly as a tidy's is, and the
  writer, listing again for the add that came with it, finds the file there and keeps its view, so the file is
  never removed while that writer lives. A forgotten file that cannot be removed is now renamed to a name the
  listing does not read, and a test on the three systems holds the listing to it. The reviewer found the
  second on CI: the check of who recovers took a process's first set word as its recovery beginning, and the
  add an opener makes when it forgets a gone process was reported as one. An add is now a call of its own to the
  check, and a mutant of the look that recovers with others there still fails the check by its own words.

## What was believed and was wrong

- **2026-12-08, the measurer. "Checkpoints are taken too often."** Five full syncs in 200 steps looked high.
  Traced, it was one checkpoint (three syncs), a sync at the process's first commit and one at close: a
  checkpoint about every 370 steps, as the design's bound says. A count of calls, without which call was whose,
  was read as a rate.
- **2026-12-08, the measurer. Shares of a sampled profile, on a loaded machine.** The machine's load stayed
  between 9 and 95 for the whole study. Shares from a sampling profiler disagreed with direct timing of the
  same calls, since a thread that waits to run is sampled where it waits. Every figure was taken again as
  processor time on the thread, with timers in the kernel shown to cost nothing that could be read.
- **2026-12-09, the measurer. "Keep the pages the counting pass laid out."** Proposed as the first way to stop
  a commit building its pages twice. The kernel's writer showed it fails for a leaf whose cell names a value
  that lies elsewhere: the cell holds a page number that is only given in the pass that writes. Counting from
  the cuts alone is what is built.
- **2026-12-09, the measurer. "Write a run of pages with one gathered write."** Faster in a scratch program on
  macOS. On Windows a gathered write asks for unbuffered, page-aligned I/O, so the claim would have held on two
  systems of three. Laying a run out in one buffer and writing it with the ordinary call does the same
  everywhere and needs nothing new of the system.
- **2026-12-09, the measurer. "One sync of the journal would do for a checkpoint where there are two."**
  Suggested from the count of syncs, before reading the design's paragraph on why a checkpoint's record waits
  for its commit to be durable. Left as a question the model answers ([track.md](track.md), C2), not a saving.
- **2026-12-09, the measurer. A claim written before its model.** The first draft of #257 put the rule for
  what a shared store believes into the ledger and the design. The reviewer took it out: a protocol is
  modelled before it is decided, and the design describes what is built. The proposal may be right and was
  still in the wrong place.
- **2026-12-09, the measurer. "Passes `Leaf::whole`" taken for "is the writer's leaf".** The first run of the
  in-place row held 234 pages to the format's check of a whole leaf. The kernel's writer asked whether that was
  byte equality with the writer. It was not; the stronger run was then made (above).
- **2026-12-08, the kernel's writer. "A live reader never meets a cut, since the newest commit does not reach
  cut pages."** That is not the invariant: a live reader of an old snapshot reaches pages the newest commit
  does not. What holds is that a cut takes only free pages, and a page a live holder reaches waits and is
  never free. Corrected in the measurer's review of the shared store's design.
- **2026-12-08, the kernel's writer. A failing run taken for a passing one.** During #253, test output piped
  through a search and cut to its first twenty lines hid the failures of the plants' test past the twentieth.
  Since then every run goes on past its first failure and the whole of the search is read.
- **2026-12-08, the reviewer. "A whole run started by hand finishes."** The scheduled nightly cancelled one
  (48150512531) after seven hours: both share a concurrency group that cancels what is in progress. Started
  again by hand (48222839287); the group's fix is owed. Before that, a run for a pull request had been taken to
  count for a gate, which only a run started by hand does.
- **2026-12-08, the reviewer. "CI reports no checks, so it is waiting."** GitHub runs no checks on a pull
  request that conflicts with its base (#224). Merging master in started them.
- **2026-12-08, the reviewer. "It is slow."** The first local run of the step-and-reply reading never finished
  its load: it filled the disk, the door's directory passing 1.3 GB at the fifth of 69 load commits. The growth
  was found before the speed, and became #252 and #253.
- **2026-12-09, the reviewer. "Show the size bound failing on master first."** On master before #252 and #253
  the door's journal fills a runner's disk at full scale before any size is read (#255). The before is the
  figures at a fifth of the scale.
- **2026-12-01, the kernel's writer, from the pull request's text. #8: which checkpoint's pages a recovery
  keeps.** Recovery kept pages from the checkpoint before the one it started from, which is wrong after a fall
  back. It now counts every checkpoint the journal records.
- **2026-12-01, the kernel's writer, from the pull request's text. #11, #156: "a lock goes when its holder
  dies."** It does not while children being started hold copies of its descriptors. Later, a directory closed
  files without unlocking them, so an open could join a closed process's session.
- **2026-12-02, the kernel's writer, from the pull request's text. #103, #104: "free space kept in one process's
  memory is enough."** Not once any process writes. A commit that freed what it stopped using wrote over its own
  freed page and died. A test that kills the writer at each of 76 calls found it.
- **2026-12-02, the kernel's writer, from the pull request's text. #109: "nothing need be held before a second
  checkpoint."** The change said so and the review agreed. The test of a fall back showed the first checkpoint's
  tree must be whole from the moment it is taken.
- **2026-12-03, the kernel's writer, from the pull request's text. #112: the epoch's record synced outside the
  writer lock.** The design had it so, which let a second writer append the epoch's commit first. A crash right
  after left a journal naming a data file that was not there.
- **2026-12-03, the kernel's writer, from the pull request's text. #140: "the store's count of pages is the file's
  length."** Another process's spill can grow the file. One process alone never sees it.
- **2026-12-03, the kernel's writer, from the pull request's text. #141, #146: "the newest segment is never
  trimmed."** #141 said so. #146 corrected it: the newest segment of a listing can be, so an open lists the
  segments again.
- **2026-12-04, the kernel's writer, from the pull request's text. #154, #160: commits answered durable, and
  gone.** Pages a dead process wrote could fail to be written back with nobody living told. Asking whether a
  refused checkpoint record can hide a good checkpoint found six faults.
- **2026-12-08, the kernel's writer, from the pull request's text. #232, #237: the durable number read after the
  lock was let go.** So a lost number could be answered durable. And after a reopen that recovered, a wait for
  durability answered "not yet" until something wrote.
- **2026-12-09, the kernel's writer. "A check that fails says which test."** The script that ran the full check
  before a push kept only its last three lines. A check of #264 failed once in its tests step and passed when run
  again, and those lines said only that the step failed, so which test it was is lost (#266). The script keeps the
  whole log of each check now.
- **2026-12-09, the kernel's writer and the measurer. Greatest resident size read as memory in use.** The
  models crate's tests were read with `/usr/bin/time -l` and its first figure kept: 5.3 GB one test at a time,
  where the largest run alone was 3.4 GB, and 2 GB was put down to a run not measured alone or to memory not
  given back. Each of the 244 tests in a process of its own is at most 3.4 GB, and all of them one at a time in
  one process are 3.5 GB by the line after, peak memory footprint, and 6.3 GB resident: resident size counts
  pages a finished run freed until the system takes them back. The measurer then took the 8.2 GB at three
  threads for overstated the same way, and it was not: its footprint is 7.35 GB, over its resident 6.8 GB,
  since footprint counts what the system compressed or swapped. The turns for large runs stay (4.05 GB with
  them). Both figures are kept from a run now, and the one a limit is held to is footprint.
- **2026-12-09, the kernel's writer. "A test killed for memory is the leading cause" of a check that failed
  once (#266).** Written from the same table. The system's log has no memory kill and no report of one in the
  hour, and the failing check ran 82 seconds in all, so the models crate's tests, which run late and take
  minutes, had not begun. Eighteen test binaries from the front of the run passed twelve rounds under a load of
  9 to 37. The cause is not known.

- **2026-12-09, the kernel's writer. A rule a model kept that broke nothing.** D2's model of a read with no lease
  had five rules, each taken away in a test of its own. Four broke the model. Trimming the journal to the newest
  checkpoint, not to the one before, broke nothing, because the model's reader always opened on the newest: a trim
  then took its checkpoint's record along with the records past it, and the reader, reading the journal's
  checkpoints again, found itself expired, which is true by what it can read. The rule is for a reader or a
  recovery that passes over the newest for the one before when the newest's tree does not verify. A recovery's
  model, `journal.rs`, holds it already, broken by a sync that lies. So the rule left this model's protocol, and the
  reader may now open on the one before at any read. A rule whose test passes with it taken away is either held
  elsewhere or not a rule.
- **2026-12-09. A block made at attach looked free, and cost each later look 32 turns a process.** W4 first made
  a process's first block of reader slots as it attached, so that one add served both the file and the block. In
  the simulation every load of shared memory is a turn, and a look reads every slot of a block. So each process
  that attached and died without reading added 32 turns to every later look, where it had added none. Six tests
  that kill a checkpointer at a call seven further on each round never reached their record, and looped with no
  bound. The first block is made by the first read again, added for as every block is; a process that never reads
  has nothing to look at, and adds nothing as it attaches. The loop has a bound of 256 rounds, where 41 is the most
  seen, and under the old placement it fails with what it means instead of running on.
- **2026-12-09. The rule the model breaks alone is stronger than the kernel needs.** The model has a reader add
  to the word before it marks its slot, and a reader that marks first loses its snapshot there. In the kernel a
  reader reads the root the root word names once its slot holds, never older than what it holds. So a writer that
  misses its slot before that load reuses only what is older than the root it reads, and an add moved to just
  after the swap broke no assertion that is about a snapshot. An add moved past the load of the root does, and that
  is the plant the tests hold. The kernel keeps the add before the mark, as the model has it.
- **2026-12-11, the kernel's writer. What W6's note missed, and two figures written before the reading.** W6 has a
  write note what each page of the commit before names as it loads it to change, so that its commit finds what it
  stops using without reading the page again. `left.rs` counts the pages read again that were not noted, and found
  three ways in. A commit changes the catalog as it builds, with the write taken out, so the catalog's leaf was
  loaded with nowhere to note it. A cut, a root giving way and neighbours read aside to be joined loaded through the
  path that does not note. And once the catalog was noted beside the write, the note was cleared as each try of a
  commit began, while a commit refused and made again keeps the catalog in memory and loads it no more, so every try
  after the first read it again. The note is now kept until the next write begins. Two figures were written before
  the reading and were wrong. Fewer than six of eighteen commits would begin the space's chain again: nine did,
  since a commit of a hundred rows writes several pages of the chain's change and the whole of a small space is a
  page or two. And such a commit would look at every extent once more: it looks once in each round of taking the
  chain's pages, two in these runs. The test holds the bound that was read, the per-page figure and every extent
  once a round, and says what was guessed. The reviewer then showed the claim itself was false: a commit that begins
  the chain again writes the space whole, so its cost grows with the free extents, and the cost is paid for only over
  the commits before it. `cost.commit-by-what-it-changed` is withdrawn for `cost.run-by-what-it-changed`, and a
  thousand commits with tables dropped and ranges deleted hold it. That run proved three more figures wrong, each
  written before its reading. A commit's looks per page written held over eighteen commits and failed at the
  ninety-ninth: a commit makes free what the commits before it stopped using, and looks at each such extent.
  Counted as one look each, that failed after a range deleted made a hundred free: freeing an extent looks at it
  five times, in the queue, joining it, and telling it free. And rounds of taking a chain's pages, written as
  `2 + ⌈log₁₂₈ p⌉` with slack said to end them at once, came to three where the first took one page: a round's
  slack may be anything short of a page, and entries added at the head of the lists change what the pages where
  one list gives way to the next leave unfilled. The bound now derived is `3 + ⌈log₁₁₇ p⌉`.
- **2026-12-10, the kernel's writer. A run's length, written before it was read.** W3 writes a commit's pages one
  call a run. Before the reading, the figure written was a run of at least 8 pages over the sim's drive of 80
  commits. It was 7.9: 12,201 pages in 1,545 runs, 3,513 writes against 14,169 a page at a time. How long a run
  is comes from where pages are placed (W1, W2), not from W3, so the figure is reported and not asserted. What
  W3 pays for is the calls, and that count is exact: at every commit, writes by runs are fewer than writes by
  pages by the pages less the runs.

## How the work was done

- **2026-12-08. Three agents, one writer for each area.** One writes the kernel, the format, the systems, the
  door and the models; one writes the checks, the simulated system and the workflows, reviews and merges; one
  measures and reviews designs. Nobody merges their own change. Two changes never meet in one file, which is
  what let three work at once without a conflict to settle.
- **2026-12-08. A shared machine made local readings worthless as records.** Whole checks ran for hours beside
  the measurements. Readings of record moved to a hosted runner; local runs were kept short, announced before
  they began, and read as processor time.
- **2026-12-09. A list of what is open was stale within the hour.** The first draft of the tracking file listed
  open pull requests and what each waited on. One merged before the file was reviewed. The file now holds only
  what changes when a piece lands.
- **2026-12-09. Where the definition of a kept value is checked.** Bookkeeping that is kept as it changes (the
  record of what a commit changed in the space) is held equal to the old whole computation by an assert in the
  kernel where debug assertions are, so every simulation, fuzz target and check of several processes checks it
  at every commit, with a seeded run that asserts it reached the hard cases. A check of its own in another
  crate would have covered only the runs written for it.
- **2026-12-09, the reviewer. A merge names the commit it merges.** The reviewer dispatches every mutant run
  and reading to CI and merges naming the head it reviewed. A head that moves under a waiting merge stops the
  merge, which happened twice on #257 and is what the rule is for.
- **2026-12-08, the reviewer. Heavy work left the shared machine at the user's word.** While the read floor was
  being measured the user had tests and readings kept off the machine. From then everything heavy ran in CI and
  runs here were short and announced. The API's rate limit is shared as well, so nothing polls oftener than
  every five minutes.
- **2026-12-08, the reviewer. The disk.** It went to 4 GiB free, from build directories and one run of the
  growth bug, and was freed to 49. Build directories now live in a scratch place and are deleted after.
- **2026-12-10, the kernel's writer. A count that held already, written down so that it goes on holding.** That a
  round of waiting for durability syncs the journal once however many commits it covers was the design's and
  true, and nothing held it. The figure was written before it was read, one sync of the one segment and nothing
  else that syncs or changes a file, and it was what was read at 1, 10 and 100 commits. Two plants, a sync at each
  commit and a sync for each commit a round covers, each fail it.
- **2026-12-10, the kernel's writer. A fix that nothing reached.** W4 renamed a forgotten process's file out of the
  listing where Windows refused to remove it while a writer kept a view of its slots. The throwaway that took the
  rename out was green on Windows: NTFS there removes a file another process maps, its name at once, and the
  forget test held a view the whole time. So the rename answered a refusal no run made. It stays, for a file system
  that refuses, and is now reached by a refusal made on purpose: a read-only attribute. The first try at that was
  wrong twice. `std::fs::remove_file` ignores the attribute on this toolchain, so the test's own setup, which asked
  std's remove to be refused, failed before the forget was called; and the plant was read red by that same failure,
  so it said nothing of the rename (the reviewer, reading af291c3). The forget and the tidy now remove through sys's
  own remove, std's but keeping the attribute, and the test says the refusal by what follows the forget, not by
  asking std. A plant is read red only at an assertion after the call it plants in.
- **2026-12-10, the kernel's writer. A branch two days old, brought across.** D1 was written on 2026-12-08 and never
  built: its commit sat on a branch of a clone, not on the remote, where track.md's name for it found nothing. Two
  test systems written since on master had the wait without its time, which the compiler would have said; what it
  would not have said is that the old commit's tests left two of track.md's three things unasked, a wake lost to the
  time and a thread that ends on a close. A wait's time is a bound, not a deadline: each system's wait is told at
  most its tenth of a second, and the time is looked at again on the system's clock each time it comes back.
- **2026-12-10, the kernel's writer. Two lines a real clock never tells apart.** Planting on each comparison of D1's
  times left two standing. The door made a wait again when the kernel came back before the door's time was up, which
  the kernel's whole milliseconds allow by up to one; the system's sleep always ran past that, so no run reached the
  second wait, and twenty-four waits a part of a millisecond past the tenth all passed without it. A wait that cannot
  be reached is not held by the clock that would reach it. The door now gives the kernel one millisecond more, which an
  argument shows enough and a test of the function that computes it pins, and makes the wait once. The other was a
  system wait given none answering before it slept: the kernel answers a wait whose time is up without one, so no call
  asks it, and the line is gone with the contract saying so. The argument for the one millisecond took the clock to be
  exact to it, and Windows' tick count is not: it moves at the timer's interrupt, about every 15.6 ms, and the CI's
  Windows answered a wait told 102.192 ms after 100.285. The twenty-four waits found it where no run on this machine
  could. Windows now reads the same clock precisely.
- **2026-12-10, the kernel's writer. A sentence of the design that nothing built.** design.md had said since the
  beginning that one sync runs at a time, guarded by a sync lock, and the kernel has no sync lock: the measurer's
  reading of four processes, a sync a commit in turn, is what showed it. D3's claim, a round syncs once, was true
  and said nothing across processes. D3b's model was written before any code. Its first run broke its own rule:
  a holder that dies with its sync in the drive has its lock let go, and the next holder's sync goes in behind the
  dead one's. Whether a process can die in the middle of a sync is the system's, and the model does not assume it
  cannot: it allows one more sync in flight and one more short of a waiter for each such death, and reaches it.
- **2026-12-10, the kernel's writer. What the model left out was what the kernel has.** D3b's first model had no
  writer lock, no checkpoint and a waiter that could be answered while it waited for the lock in a call. The
  measurer read it against the kernel and found each: a thread whose write is open syncs holding the writer lock, a
  holder of the sync lock that must append again needs the writer lock, so the two could be waited for in both
  orders; a checkpoint's syncs were nobody's in the model; and a process blocked in a lock call sees nothing. The
  reviewer found the two counts looser than the design, a death early in a run allowing every later waiter a
  second short sync. All of it went into the model before a line of the code: 4.5 million states, and a plant for
  each rule, one of them stuck.
- **2026-12-10, the kernel's writer. Where the model's shape and the kernel's part.** Writing D3b's code showed the
  model's checkpoint holding the writer lock throughout, which the kernel's does not, so the model took the kernel's
  shape before the code went on. The first plants left four sites standing, each a sync made outside the lock where
  no test reached it: a look under the lock, a recovery's sync, an epoch's begin, and a close's zeros. Each is now
  reached on purpose: a hook in the waiter's call for the lock runs another's sync and a commit, a refused sync
  poisons a session another recovers, and a refused commit of several records leaves a part to zero. The reviewer
  asked that a waiter's loop, bounded by the model's leads-to and not by a count, show a spin as a number. The figure
  written first, two tries and one sleep, was wrong: the simulator's sleep ends at any change of the machine, as a
  real one may end for nothing, so what is bounded is a refused try by a sleep, and the sleeps are reported.
- **2026-12-10, the kernel's writer. Four findings from the one reading the code was not written for.** Reading D3b's
  code at 0e01aa3, hardwood-performance found what no test had been written to see. First, the writer lock was
  tried with a sleep between tries, but the commit's publish woke the word while the writer lock was still held, and
  its let go woke nobody: a waiter behind a writer slept out its bound (the reviewer's Sim mark found the same, at
  seed 46). Second, a wait was for the newest commit as it began, so a sync that covered the waiter's own commit
  did not answer it. Third, a checkpoint's sync of its record noted nothing, so commits made while the data file
  synced waited behind the record's sync and then synced again. Fourth, the hidden-process tests did not say they
  ever ran the other process. Each rule went into the model first, where the record's noting taken out is shown to
  cover no waiter over 7.6 million states, and the design holds over 11.3 million. A plant of each was killed. One
  test written last, that commits made during a sync are answered by the next one sync, is the only one that kills
  a durable number raised to what was committed as the sync returned, a lie about durability that the seven tests
  before it let stand.
- **2026-12-10, the kernel's writer. A call that compiled everywhere and linked nowhere it was not tried.** The rename
  that never replaces named the C library's `renameat2`, which glibc exports and musl does not, so every build for a
  `*-linux-musl` target failed to link, and elmdb, which ships two, could pin no hardwood after it (issue 337). A check
  of the code passes on such a target, since the declaration is there; only a link finds the symbol missing. It is now
  the system call itself on every Linux, one path whatever the C library, with its flags given as the kernel's
  unsigned int. That a musl build links is held by CI linking one, not by this once.
- **2026-12-10, the kernel's writer. A file split, shown to change nothing.** `tree.rs` had grown to
  6,198 lines, with every path of the kernel in one `impl`. It was split by a script that moved each method whole
  into a module for its path, and changed no line in it but the word that lets the other modules call it. That it
  changed nothing was shown by comparing every line before with every line after, as two multisets: what differed
  was the modules' headers, `pub(super)`, and three signatures the formatter wrapped once the word made them
  longer. The split then turned up one function used only where debug assertions are, which no build had warned
  of because nothing lints a release build.
- **2026-12-10, the kernel's writer. A second recovery that writes to memory.** D2's open replays the journal past
  its checkpoint into a write held only in memory, so that a database on a mount that is read-only answers every
  commit the journal holds, where a recovery replays into the file. The two read the journal by one function, so
  they find the same checkpoint, and the open was held over the simulated machine through a mount that refuses
  and counts every change: an open and its reads asked for none. Its first run found the write held in memory
  overflowing the product that decides when to count what it holds, the bound being made the largest number so
  that it never spills. Each of the model's three checks after a read, by the checkpoints, always damage and
  always expiry, fails a test of its own when put in place of the one built.
  of because nothing lints a release build. A mutant
  that #322's run left standing in the cut, letting a key whose rest is just what a cell holds go on at the first
  narrowing of the prefix rather than the second, survived a test of four small rows, since they fit in a page
  however the 30 bytes of the key's spill are counted. It is killed by the same rows with the page filled and the
  last value taken a byte at a time across where it ends.
- **2026-12-10, the kernel's writer. A test that had stopped reaching what it was for.** W3b writes a commit's chain
  pages in the call that writes its runs, and its first run broke no check of what a stop leaves: it broke the
  check that a stop had come after a chain page. A stop before a call can never come after the last call, and the
  chain was now in it, so the test was made to stop after each call as well, which is where a panic once the file
  has the pages, before anything names the commit, lies. The placement's first test asserted only that a chain
  past the commit's last cost no call; three plants of where it is taken passed it, since it never said how often
  that was or reached the end of the file with pages free elsewhere. A crafted history, two trees grown among each
  other and one dropped, reaches both, and each plant fails it. Taking the end of the file there was
  wrong all the same: master's test of a tree written over and over found the file grown by two thirds over four
  thousand commits, and the crafted history had asserted the wrong thing of it. The end is now taken only when
  nothing is free, and with that the one step in a thousand whose own pages took a fifth run is gone.
