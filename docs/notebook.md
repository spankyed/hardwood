# The notebook

What happened while this was built that no other file keeps: what was found and how, what a check caught, what
was believed and turned out wrong, and how the work itself was done. It is kept for whoever writes this up.
[plan.md](plan.md) has what was decided and why, [not-building.md](not-building.md) what was cut,
[claims.md](claims.md) what is held and by what, and `records/` the readings. None of that is said again here.

**How it is kept.**

- Entries are added and never rewritten. One that turns out wrong gets an entry that says so, with its date.
- An entry is dated, says who wrote it (the kernel's writer, the reviewer, the measurer, or the user), is a few
  sentences, and names the pull request, the run or the record it is about.
- The change that lands a piece adds its entry: what it was before, what it is after, what was not expected.
- **A figure here is not a reading of record.** Where an entry gives one it says what read it and under what.
  Anything written up for others cites `records/` for what is claimed of speed, and this file only for how a
  thing was found.

## What was found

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

## What a check caught

For the kernel's writer and the reviewer to fill from their own work: a defect a model found before the code
was written, a survivor of a mutant run that showed a test checked nothing, a property no run could break. Each
with what kind of check it was, and whether a test of the ordinary kind would have found it.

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
