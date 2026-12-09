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

- **2026-12-08, the measurer. A checksum a byte at a step was half of a point read.** A point read through the
  door took about 22 µs where LMDB's took about 1; about 11 µs of it was CRC32C over a 4 KiB page, one table, a
  byte at a step, and a point read meets four pages. Eight tables brought a page to about 2.3 µs and the
  processor's instruction to about 0.5 µs (scratch program, an Apple M-series, under load). #251 and #256; the
  decision is in plan.md. Found by timing the parts of one read, after a reading of the whole had said only
  "slow".
- **2026-12-08, the measurer. The floor of a point read on this format is LMDB's.** With the pages above the
  leaf kept and the leaf copied and its sum taken by the instruction, a point read came to 0.9 to 1.2 µs in a
  scratch program against LMDB's 1.1. So summing every page costs nothing that shows against a map that sums
  none, once the sum is the instruction's and a page is summed once. Everything between 9.6 µs and that floor
  is work the design does not ask for: a store opened for each reader, a page copied twice, a page's structure
  walked at each read.
- **2026-12-08, the measurer. An unsynced step was 11 to 13 times LMDB's, and none of it was the design.** A
  step of ten handlers with nothing synced: about 3.9 ms on the door, 0.25 to 0.34 ms on LMDB (processor time on
  the thread, 200 steps, a fifth-scale copy of the app's store). 3.2 ms was the commit. Of that, 1.3 ms was
  saying what changed in the free space, by reading all of it twice and comparing; 1.4 ms was building the
  commit's pages twice, once to count them; and the directory was listed to begin every write. A commit of one
  row cost 1.5 ms on that file and 0.11 ms on an empty one: the cost grew with the file and not with the
  change. What each piece is and what is done about it is [track.md](track.md), W1 to W6.
- **2026-12-08, the measurer. Every cost found grew with something the operation did not touch.** The free
  list, the directory, the rows of a leaf beside the one changed. A reading finds such a cost only once it is
  slow, and only on the file it was read on. That is why the bounds became claims counted on the simulated
  system (`cost.*`, #257) and not only records.
- **2026-12-08, the measurer. A leaf changed in place is the writer's leaf, byte for byte.** A row put into a
  copy of a page where it lies, the cells below moved and the slots after it rewritten, gave exactly the bytes
  `leaf::Writer` lays for the same rows in 18,833 of 18,833 cases over 6,474 leaves of the door's own file
  (scratch program; the prefix standing). It costs about 1.4 µs a leaf against about 45 µs for turning the page
  into rows and laying it out again. So the format's "one way to write a leaf" does not have to mean one piece
  of code that writes it.
- **2026-12-08, the measurer. What sits above the door can cost more than the door.** In elmdb's v3 build on
  the door, each get crossed to an owner thread and back (5 to 10 µs each), and each read of the engine was a
  snapshot of its own. Neither is this repository's, and both were larger than anything in the kernel's read
  path once the checksum was fixed. #204.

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
