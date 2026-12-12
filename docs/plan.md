# Plan

The order of work, what closes each stage, what is still open, and what was decided against. [design.md](design.md)
is what is being built; [claims.md](claims.md) is each gate as the claims it needs held and what holds each so far;
[track.md](track.md) is what is left, piece by piece in the order it is to be done, each with what to change and
what closes it.

## Where it stands

Stages 0 and 1 have passed their gates. Stages 2, 3 and 4 hold every claim they need, and `cargo xtask gate 2`, `gate 3`
and `gate 4` pass, but none is passed yet: `working_on` is still 2, since the only whole run the mutants stand on is the
one of 2026-12-02 at d9fdd34, from before most of what stage 4 wrote. Each is passed by the change that raises
`working_on` past it and names a whole run, started by hand, at a commit after #180, the nightly in 48 shards. Stage 5
is being built meanwhile, and its gate still needs 3 claims held (`cargo xtask gate 5`): two speed records, that
reads are no slower than LMDB's baselines and that a step with its streamed reply is faster (`speed.reads-no-slower`,
`speed.step-and-reply`); and `tree.matches-lmdb` held on Windows, which links no LMDB, as on the other two. A durable
commit is faster (`speed.durable-commit-faster`, read with LMDB beside it on a hosted runner: 0.45 of LMDB's time alone
and 0.38 from four processes). Reads are not yet: read beside LMDB, a point read was 16 times LMDB's time inside one
snapshot and some 80 times with a snapshot begun around it, and a scan of 100,000 rows 4 times; a count held. With
CRC32C by tables (#251) a point read was 8.6 times LMDB's, read by hand, and with a page summed by the processor's
instruction (#256) the runner read it at 6.31 times (run 48259124922: 22.8 times with a snapshot begun around it, a
scan 3.35 times, a count held). A step with its streamed reply is not yet
either: read beside LMDB at a fifth of the file's scale with the record said once a key (#252) and the space said as a
chain (#253), a step was 15 times LMDB's time with nothing synced and 1.10 made durable, and a reply 1.40 to 14.6
times. Its reading holds the data files too, since a door faster than LMDB that grows its file without bound is not the
store claimed: the door's no longer than LMDB's and a quarter, after the load and after the steps, and the steps
growing it no more than LMDB's, a quarter of LMDB's, and 16 MiB. In that run it was 336 MB against 345 MB, and the
steps grew it by 256 KB, where before the two changes it was 1.55 GB after the load and 3.4 GB after the steps.

The kernel is a page store, a tree over it with counts and summaries, savepoints, and free space. The journal's records
and a segment's header are laid out (`format::journal`), and the journal is written and read over the system (`kernel::journal`): appended at its
tail, sealed into the next segment, read from the newest run. The lock file's memory is laid out (`kernel::lockfile`).
A commit by any process is made through them (`kernel::commit`): the writer lock, the in-progress word, the record
as the commit point, the commit published by a switch, and a dead writer's commit mended; and a sync publishes as durable
what its process vouches for, appending again what it cannot. A new database begins its first epoch with an
epoch record and an epoch commit, and a number is answered durable, lost or not yet by its own epoch. A checkpoint
is taken as design.md's steps say, its record naming its commit's roots and space, and the one before the newest
is held and the journal kept from its commit's record. A database is opened by joining the session somebody has
open, or by recovering one nobody has: from the newest checkpoint whose tree verifies or the one before, the journal
after it replayed and held to each record's content hash. A reader holds a snapshot by a slot of its process's own,
given by a writer's look when it is starting and marked expired once its lease runs out behind the newest commit,
and reads the commit the root word names. A sync that fails poisons the session, and a process recovers it with
the others attached: the stretch appended again, a new epoch begun and synced, and the generation raised, which
expires every other process until it attaches again. A transaction larger than a record is a series of records,
parts and then its commit. A read can record every range it touches, a commit says what it changed, and a process
reads the commits after one it has seen with what each changed, or asks the stamps whether a range changed since a
commit. [Stage 1](#stage-1) says what was built, what it found and what it
changed. Beside it are the repository itself (the ledger of claims, the rules for what each crate may see, one
command that checks all of it: [repository.md](repository.md)), the protocol models of stage 0, its probes, which
pass on Linux, macOS and Windows (`crates/probes`), and its nine readings in `records/`:
[what the readings found](#what-the-readings-found).

Of stage 4, on master: an extent is leased under the writer lock and filled outside it, and a commit links what was
written there into a tree, which replay never gives to another commit (`crates/checks/tests/staged.rs`). A value
longer than a cell stays where it lies until it is put again, and one longer than 1,024 bytes is lifted by its own
hash (the format's version 3). A value appended to lies in runs a head page lists, merged as a binary counter
carries, and its hash is resumed from the head (version 4). Open as pull requests:
- a kept read, whose slot no writer expires (#182);
- a tree built aside and planted by one commit (version 5, #183);
- a seal that refuses a value whose last page is not zero past its length (#184);
- a commit that maintains (version 6, #185);
- giving space back by punching holes and cutting the file short (#186, #187).

The vacuum is not built.

Nothing of the kernel has been benchmarked: it is written to be right before it is fast, and what that leaves is
in [Owed](#owed). Every speed claim for it is still a consequence of the design. What stage 0 has replaced with
numbers is the other side of each: what LMDB costs as elmdb v2 uses it. On Linux and macOS, on 64-bit x86 and Arm,
the data file is read through a map, each page copied out of it as `pread` copied one (Decisions, the map); on
Windows and every other target it is read with `pread`. No kernel computes on the map in place.

The design has had one independent adversarial review, and of its implementation the first stage. That review
found the first draft unsound in six places: large commits, big values under replay, stamps under structural change, reissued sequence
numbers, index trees across a recovery, and the text tail as a read set. Each was fixed in the design.

The models then found the design wrong or silent in eight more places, and those eight had two causes. The commit
protocol was redesigned to remove both, modelled again, and is what [design.md](design.md) now describes: the
journal is the only root, nothing is too large for it, and replay is checked by a content hash.
[What the models found](#what-the-models-found) has both rounds. Two of the review's six points, index trees across
a recovery and the text tail as a read set, still have no model: they are claims of stage 4 and of elmdb's v3.

## Two tracks, and the rule between them

The kernel is built here, alone. elmdb meets it once, as v3, after v2 has landed on LMDB.

**No elmdb code runs on the kernel before the kernel's last gate, and the kernel is never fitted to v2's storage
interface.** There is no adapter behind v2's `KvStore`, no stage where v2 runs on two backends, and no file format
that exists only to carry v2 across.

| When | The kernel, here | elmdb, in its own repository |
| --- | --- | --- |
| While v2 lands | Stages 0 to 2: measured, modelled, a tree, a commit protocol | v2 lands on LMDB, with LMDB's defects fixed on LMDB. Nothing in it changes for the kernel |
| Once v2 has landed | Stages 3 to 5, the ones shaped most by what a consumer needs | v3's design opens: how each layer is re-made on the kernel's primitives. It reads the kernel as built so far and can ask it to change |
| After stage 5's gate | Changes v3 asks for | v3 is built. One format change, and one migration: v2's `dump` into v3's `load` |

- **v2 never waits for the kernel and never depends on it.** If stage 5's gate is not met within the budget stage 0
  sets, elmdb stays on v2 over LMDB, which by then is a landed product, and libmdbx is the fallback to measure.
- **The kernel is not frozen at stage 5.** v3's design is the first real consumer, and what it finds wrong in the
  door or the format is changed here. The format freezes when v3 ships, not before.
- **v3 is elmdb's plan, not this one.** What this repository holds of it is what elmdb needs
  ([elmdb.md](elmdb.md)), and an exemplar of each need on the door.

Building alone has one risk: a kernel that meets no consumer until it is finished is shaped by guesses. Two things
stand in for the consumer until v3's design does:

- **Exemplars.** Each thing elmdb needs is a small program on the door that does it the way its consumer would: a
  step of three nested units undone by an error, a streamed reply as appends, a watch that must not miss, a feed read
  with a cursor kept in the same commit. A primitive whose exemplar is awkward to write has the wrong interface, and
  that is found at the stage that builds it. Each exemplar is also what is measured against LMDB's baseline.
- **LMDB itself**, as a second reference: the same sequences of operations on both, wherever both have the
  operation.

## Stages

Six stages. No stage starts until the one before it has passed its gate, and a gate is a check, not a judgement.

| Stage | Builds | Gate: what must hold before the next stage starts |
| --- | --- | --- |
| 0 · Measure and model | LMDB baselines; protocol models first; what the design assumes of each system, probed | Baselines recorded. Models of the journal, staged values, reclamation and stamps pass. Probes pass on each system |
| 1 · Tree and page store | Simulator, page store, tree with counts and summaries, savepoints, space | Matches an ordered-map reference and LMDB on random operations. Load-level fuzzer and mutation gate clean |
| 2 · Commit protocol | Journal, checkpoints, recovery, locks, reader slots and leases, wake, `durable(seq)`, the door | Every crash ordering opens to a durable prefix. `kill -9` at every commit step on three systems. A step, an output gate and several processes each work as an exemplar |
| 3 · Reads that know what they read | Tracked reads, changed-since, the journal as a feed with cursors | Tracked reads shown to miss nothing. A stamp never hides a change. A watch and a feed consumer each work as an exemplar |
| 4 · Staged values and space | Leased extents, stream-in and append; bulk load, root swap, maintenance commits; restore and reset as commits; giving space back by punching holes and by the vacuum | Replay never allocates over a staged value. The probes for punching a hole under a live mapping pass on macOS and Windows. A streamed reply and a text index each work as an exemplar |
| 5 · The kernel, whole | Reads: a page searched in its bytes and not turned into rows, then the mapped door, each page copied out of it as `pread` copies one now, both before any speed is recorded, and kernels that search the map in place only if a speed record asks for them; a reading past memory; the door's interface settled against v3's design; the format specification and golden files; `verify`, `stat`, `dump` and `export`; every baseline read again | Every claim held. Reads no slower and durable commits faster than LMDB's baselines |

- **Stages 0 to 2 need nothing from elmdb.** A tree and a commit protocol are right or wrong on their own.
- **Stages 3 and 4 are where a consumer shapes the kernel**, and they are the ones v3's design reads while they are
  built. They can start before that design opens; they do not close stage 5 without it.
- **v3's build does not wait for stage 5.** It is built on the door as the door stands, and what it finds shapes
  stage 5, whose gate is where the door and the format are settled against it.
- **There is no stage after it.** What was once a sixth stage (a C interface, a raw Node binding, a buffer-pool page
  store, an LMDB importer) is not being built until someone asks: [not-building.md](not-building.md).

## Scope

What the kernel has, stated so that none of it is cut for want of saying, and what it reserves room for.
[not-building.md](not-building.md) is what it does not have.

**Built:**

- Several processes writing, one at a time, and any number reading. That is parity with LMDB and with elmdb today.
- Reader expiry, on by default. elmdb's needs record an idle reader growing a file 32 times over; off by default
  would make that the default.
- `changed_since`, in stage 3. The journal as a feed fails a consumer that falls behind the point it is trimmed to,
  and the stamps are what it falls back on.
- Giving space back to the system, by punching holes and by the vacuum, in stage 4.
- Tracked reads, counts, big values with append, savepoints, and a wake across processes.

**Reserved in the format now**, because neither can be added cheaply to files that exist:

- A layout field in each catalog entry, so that summaries a caller registers could be added later without touching
  existing trees. Only the built-in summaries ship.
- The durable sequence number known at append, in every journal record. Nothing reads it yet. It is what would
  let damage past the point reading stops be told from a crash, once how damage is handled is decided.

## How a gate is passed

`cargo xtask gate <stage>` lists every claim that stage and the ones before it need held and nothing holds yet, and
fails while there is one. The claims are in `xtask/src/claims.rs`; what holds each is found in the tree, never
written down ([repository.md](repository.md)).

A gate is passed by the change that raises `working_on` in `xtask/src/claims.rs`. From then on `cargo xtask check`
fails if any claim of a passed stage loses what held it.

Every gate is this repository's to hold, since nothing outside it runs on the kernel until the last one. The one
part a check here cannot compute is stage 5's "settled against v3's design": that is passed by v3's design saying, in
elmdb's repository, that the door and the format serve it as they are.

A protocol has a model before its stage starts: the ledger asks for the model by the gate of the stage before the
one that builds it. The first design passed an adversarial review and then failed its models in eight places, so no
review stands in for one.

A check too long for every push is marked `#[ignore]` with what it takes said in the mark, and is run every night
on master by the nightly tier (`.github/workflows/nightly.yml`), which also runs the fuzz target for twenty
minutes from the corpus the nights before left, Miri over the format, the simulated file and the
kernel, the crates that hold `unsafe` under AddressSanitizer, and every mutant of the format and the kernel
against their tests and the harness's. A gate's pull request names the whole run it stands on. Some of those mutants are also run by hand
on a runner (`.github/workflows/mutants.yml`): one file's, or those a pattern names in it, against the same tests and
limits. It is how a mutant a night missed is tried again, and a test written to kill it held to it, without a desk's
machine running mutants for hours.

**What a whole run is.** A run of the nightly workflow in which every job passes, every mutant is run, and each one
missed or timed out is let stand (`mutants/let-stand.txt`). The workflow runs on its schedule and whenever it is
started by hand (`gh workflow run nightly.yml`), which takes a few hours. A gate, and done, stand on one started by
hand at the commit that needs it; the scheduled nights only find faults to mend, with what they found kept as below.

- **Done** is stage 5's gate passing on Linux, macOS and Windows, and one whole run at that commit, started by hand
  once the gate passes. It is what v3's cutover goes ahead on. Nothing after it is counted.

**What ever failed is kept.** A fuzz input that fails is kept as the night's artifact and becomes a case in
`crates/checks/tests/bytes.rs`; a seed of the harness that fails becomes a case, with the operations it shrank
to, in the test file of the claim it failed (`crates/checks/tests/`). Both are then run on every push, and so
every night.

**What is not in the tier yet.** The replay of a crash at the level of blocks, on Linux, and the simulator's
long seeds for the commit protocol: stage 2, with the journal. Miri runs the kernel's own tests and not those
in `crates/kernel/tests`, which are hours under it, nor those of its own built on trees of many levels, each of
them hours there too and marked so.

From stage 1 on, mutation testing over the kernel is part of every gate: a surviving mutant is killed by a check or
listed with its reason. The nightly tier runs every mutant of the format and the kernel. What its last whole run
missed or timed out on is `mutants/missed.txt`, written from that run with the commit it mutated; what may stand is
`mutants/let-stand.txt`, written by hand, each mutant with why. `cargo xtask gate` fails from stage 1 on unless
every mutant missed is let stand, every one let stand was missed, each says why, and the commit that was mutated
is one the gate's commit comes after. A mutant is named as the tool names it with its line and column taken out,
so an entry does not go stale when lines move.

## Stage 0

Three kinds of work, each a set of claims in [claims.md](claims.md):

- **Readings**, on this Mac and on Linux, of LMDB as elmdb v2 uses it: a small durable commit alone and from four
  processes; a streamed reply; an apack-state step; dropping a large index; a count over a range; a point read. Then
  the two that decide parts of the design: journal bytes per commit on a trace shaped like apack's production file,
  and the page size.
- **Models before code**: commit, checkpoint and recovery with a writer dying at every step; the reclamation rule
  with reader leases, checkpoints and retained roots; what a stamp covers under leaf removal and range delete; early
  lock release. Kimura and colleagues (SIGMOD 2013) show early lock release can return wrong results when a reader
  externalizes data that isn't durable yet. The output gate is the defence, and the API has to make a snapshot's
  sequence number visible for it to work.
- **Probes** of what the design assumes of each system: on Windows, writing through a view, growing a reserved range without remapping, and how long `LockFileEx` takes to
  release after a death; that a file lock belongs to its open on each system; what `F_BARRIERFSYNC` costs.

### What the readings found

All nine were read on a desk, an Apple M1 Pro, at one commit. No desk came quiet while stage 0 ran, so each was
recorded with the load it was read under, 15 on ten cores, which its record says.

- **A hosted runner's flush is not a flush.** The readings were first taken on a runner GitHub hosts, which did come
  quiet. Its `F_FULLFSYNC` took 452 µs, less than its `F_BARRIERFSYNC`; on the desk the same call takes 3.03 ms
  against 450 µs. So nothing that turns on a sync is kept from a runner, and none of these records is one.
- **A small durable commit on LMDB as elmdb v2 makes one is 7.99 ms alone, and 129 a second from four processes.**
  elmdb v2 reads 10.1 ms and 91 of its own. It is two full flushes a commit, and what a journal with one sync a
  group is to beat.
- **A reply appended to costs about sixteen times one written as the app writes it**, 2.70 s against 164 ms for 240
  flushes with nothing synced, and nearly all of it is the text index taking every term out and putting every term
  back. Sealed at every flush it is 12.8 s against 2.71 s. Both are floors: no text is cut into terms under the
  clock.
- **The journal is the smaller thing to sync by 16 times at the least**, counted, at every page size.
- **Where a commit's pages are put matters more than how large they are.** A hundred steps' pages synced in 15.8,
  21.1 and 29.5 ms at 4, 8 and 16 KiB when each commit's pages lay in a run, and in 68, 60 and 54 ms scattered.
  The tree is as deep at all three. So the page is 4 KiB and the allocator takes a commit's pages in runs
  ([design.md](design.md), Free space), which `space.commit-in-runs` holds it to at stage 1.
- A point read is 1.2 µs, a count 10 ns a key, emptying an index of a million entries 121 µs, and a step of ten
  handlers 318 µs with nothing synced and 10.8 ms sealed: what stage 5 reads the kernel beside.

Each is read again at stage 5 on one machine, the kernel beside LMDB. A reading here is a baseline, not a bar.

Stage 0 also sets the budget the kernel is held to: how long stage 5's gate may take before elmdb is said to stay on
LMDB.

### What the models found

The models are in `crates/models`, one file a protocol, each visiting every state within bounds its tests give.
Every rule of the design a model depends on is a field that can be turned off, and a test turns each off and asserts
the explorer finds the break. Every model is in three parts the compiler keeps apart (`explore::Parted`):
what the system holds, what the checks keep to judge it by, and how much of a run's bounds is spent, so that no
step can read what only a check should know.

**The first round** modelled the design as it stood after the review: two checkpoint metas in the data file, a
journal beside them, large commits as barriers, and reserved extents. It did not survive in eight places:

| Where | What was wrong or unsaid |
| --- | --- |
| Checkpoint | Its meta could name a journal position the disk did not have, and recovery then refused the database |
| Checkpoint | "Installed by compare-and-put of the checkpoint sequence number" lost the database under two checkpointers, in each of the three ways it can be read |
| Durability | Which number a sync publishes was not said, and publishing the one it finds when it returns acknowledges a record that is not on disk |
| Recovery | On the boot the processes died in, it trusted a meta that had never reached the disk and overwrote the only durable one |
| Recovery | What happens when the newest meta's pages do not verify was not said |
| Staged values | "An unlinked reservation is reclaimed at the next checkpoint" freed one that was still being filled |
| Staged values | Reserving the tail's extents once before replay was undone by a freed reservation, and withholding all of them left replay with nowhere to put a commit |
| Stamps | A root that gives way to its one remaining child was not counted as a root swap |

It also showed a cost. A large commit was published before any checkpoint held it and could not be replayed, so if
every process died in that window it was lost, with every commit after it, power on or off. And it had a flaw of
its own: it let the next writer finish a dead writer's large commit, whose record had nothing to finish it from.

**Two causes ran through those.** There were two durable roots, the metas and the journal, kept in step by an order
of syncs. And replay decided again where a commit's pages went, so rules were needed to keep it off what it must
not touch. The second round removed the first cause and shrank the second:

| Change | What it removes |
| --- | --- |
| The journal is the only root: a checkpoint is a record in it | The metas, their alternation, the install protocol between checkpointers, a meta ahead of its journal, recovery overwriting the only durable meta |
| No commit is too large: content is in a record of any size, or in staged extents a record names | Barriers, their rule for acknowledgement, the window in which a large commit could be lost, the record nobody could finish |
| Pages are written before the record | "Committed or unknown" after a failed page write, which now fails before the commit point |
| A staged value's extents are leased in the lock file, not reserved by a record | The reservation left by a dead writer, the commit that frees it, and both ways replay went wrong around it |
| An epoch record starts each session, synced before its first commit | The checkpoint recovery had to write and sync before it could open |
| Every record carries a content hash, and replay compares it | Replay that is only believed to give the live state |
| The catalog entry is stamped like any branch entry | The root swap and the root collapse as cases of their own |

What the second round's models found, each now a rule in [design.md](design.md) with a test that removes it:

| Where | What the model showed | The test |
| --- | --- | --- |
| Journal segments | The chain must leave a segment by a seal record. Otherwise what did not verify in the rest of an old segment hides the next one, and commits acknowledged there are unreachable | `journal`: a segment left without a seal |
| Journal segments | A segment used before its creation is synced takes acknowledged commits with it | `journal`: a segment used before its creation is synced |
| Sessions | The epoch record must be synced before the session's first commit, or the same epoch starts twice | `journal`: an epoch record not synced before the first commit |
| Checkpoints | Keeping the previous checkpoint covers one checkpoint that does not verify. It does not cover a kernel that records every checkpoint before its sync | `journal`: a sync of the data file that lies; a checkpoint recorded before its sync every time |
| Commit | A transaction too large for one record is a series of records, the last its commit. One with no commit record must be gone over from where it began, or its records are joined to the next commit's | `journal`: a tail left past an unfinished transaction |
| Journal segments | A segment whose creation was not synced can be there after a power loss, as a deleted one can be back. Two made at once then leave a gap, and the newest run is an empty segment with the database behind it. Found in review | `journal`: two segments made at once |
| Journal segments | A deleted segment can be back after a power loss, and a reader that starts at the lowest segment there is stops at it and loses everything after. Found in review: the model had been handing the reader its starting point | `journal`: a reader that starts at the lowest segment |
| Commit | The writer that finds a dead writer's whole record has no roots to publish, since the dead writer published none and a record names no pages. It replays the record. Found in review: in the model a commit was only a number | `journal`: a process dying at any step, where a dead writer's record is replayed |
| Staged values | An extent given out as soon as it is freed is overwritten under a link the journal still holds | `staging`: an extent given out as soon as it is freed |
| Staged values | Replay must keep an extent for the link still ahead that names it, across any number of recoveries of one tail | `staging`: replay that keeps nothing back |
| Staged values | What the second checkpoint of a freed extent's wait is for. After one, every recovery replays the delete, and a value no commit reads again is safe. A fall back replays the commits before the delete too, and one that reads the value finds another's bytes | `staging`: an extent given out after one checkpoint; one checkpoint is enough where no commit reads a value |
| Checkpoints | A checkpoint must count toward that wait from its commit, not from its record. A value deleted while the checkpoint was being taken is still linked in its tree | `staging`: a checkpoint counted for what was freed while it was taken |
| Recovery | "Pages stay unreusable from the checkpoint before the one recovery started from" gave out less after a fall back than the run before had. An extent that run gave out, to a value whose link is in the tail, was still waiting when replay linked it. Recovery counts every checkpoint the journal records | `staging`: a fall back that forgets the newest checkpoint |
| The explorer | The staging model visits one state for those that differ only in which extent or writer is which. That every state there is has its stand-in among the states visited, and nothing else is visited, is a test, and each part of the state left out of the renaming fails it. Checked independently in review first | `staging`: the states visited stand for every state there is |
| A failed sync | Modelled with a system that forgets what it gave up on and may evict it: the design's rule held, and its first statement left two things out. The unsynced stretch is read from the cache of the file whose sync failed, so a record may be gone, and the commits from there are lost though readers saw them. And a checkpoint is recorded only once the journal is synced after the data file, which the first model of this left out and broke on. Found in review and by the model | `failed_sync`: a recovery that keeps commits past a record it could not read |
| A failed sync | Raising the generation before recovery begins is not something the protocol depends on once a read checks the flag. What it depends on is the flag being kept until recovery has ended: cleared as recovery begins, a read ends inside the recovery and is given | `poison`: a flag cleared as recovery begins |
| The explorer | Moving a model to three parts found two places where one read what it could not know. `poison` let a process attach only to a state that was whole, which is the model's knowledge, not a word in the lock file. `failed_sync` let a sync run only while a caller had been told less than was committed, where the kernel knows only what the lock file has as durable. Neither changed what holds | `explore`: a model in three parts |
| Staged values | A recovery after a failed sync runs with the writers still there, and one part-way through a value goes on filling its extent. A recovery that reads no leases, as one after a crash reads none, gives that extent to a commit it replays. It keeps the lease of each process whose own lock is held. Found in review, before the model had the case | `staging`: a recovery that drops the leases of the attached |
| Recovery | With the leases kept, the model broke where nobody had looked. After a fall back, the checkpoint that did not verify is still the newest the journal records, and replay from the one before it may put a commit's page somewhere else. The extent that checkpoint has the page in is free, and a writer leases it. A sync fails; the checkpoint's missing page was written again by replay, so it verifies now; and a recovery that chooses its checkpoint again takes it, with a leased extent as a page. A recovery with processes attached starts from the checkpoint the session stands on, which the lock file says. Two commits were needed to see it: with one, 26,656,752 states held without the rule | `staging`: a recovery with a writer attached that chooses its checkpoint again |
| Recovery | The rule as first written was the session's own checkpoint and no other. Asked what happens when that one does not verify at a recovery with a writer attached, with the system dropping pages it gave up on so that a lie is found only then, the model takes the one before and meets no lease there. The rule is that none newer is taken. Asked in review | `staging`: a recovery under a writer finds its own checkpoint does not verify |
| The explorer | Moving `staging` to three parts changed no count of states: 1,381,228, 4,103,109 and 6,659,119 as before. Its steps had stopped on two flags that only the checks should know, an extent given twice and a value misread, and now go on past them. A fall back and a failed sync with two writers is the first model too large for every push, at 5.7 GB then and 10.7 GB and 44,762,803 states since a failed sync may mark clean what it did not drop (2026-12-07; found when it passed the cap of 40,000,000 in the nightly's long job). It is run there (`--ignored`), under a cap of its own of 55,000,000, which a runner's 16 GB holds: it is what the explorer's work on scale is for | `staging`: a recovery with two writers attached and a fall back |
| Durability | Moving `journal` to three parts found its reader's output gate reading what the checks remember a caller was told, across every crash, where a reader has only the durable number in the lock file. Read from the lock file, the gate opened on a commit that was on no disk. A checkpoint had synced the data file and appended its record; every process died with the machine up; recovery read that record from the page cache and published its commit as durable; a reader released; the power went. A checkpoint's record is now appended only once its commit is published durable, so a checkpoint record tells the truth about its commit whether or not it reached the disk itself. That the lock file's durable number is on disk is a check of its own, which the first model lacked | `journal`: a checkpoint record of a commit not yet durable |
| The explorer | `reclaim` and `stamps` moved with nothing found and no count changed. `journal`'s counts moved, with the gate and with a reader that is a process and dies with the rest; every run without a rule breaks the property it broke before. Its checks are in one table, each with its name, and the most states a run visits is written once | `journal`: the tests' `ALWAYS` and `STEPS` |
| Readers | A reader that starts by loading the committed number, storing it and checking it again begins again whenever a commit lands between, and with commits that go on for ever the explorer gives the round that keeps it out: one commit inside each try, seven moves. Asked in review whether a mark in the slot could take the loop out, the model was given three things a writer might make of the mark. Not counted, it breaks in 15 steps. Counted as a reader of the commit that was newest when the write before began, which was the proposal, it breaks in 21: a reader that stalls between its load and its swap is seen by look after look, and the number it is counted at rises past what it chose. Swapped by the writer for the newest commit, it holds, with the writer's look taken one slot at a time and readers moving between. That is the design now. The round and the liveness wait for the model with commits for ever | `reclaim`: a mark that is not counted; a mark counted at the look before |
| Opening | Who recovers and who joins was one step in the journal model. Modelled with the recovery lock and a liveness lock held shared, the design's order of taking and letting go held, though not for the reason the design gave | `session`: the three orderings that break |
| Opening | A lock outlives its holder: a process that dies has each of its locks let go later and in no order. The liveness lock asked for exclusively then fails. An opener that finds nobody holds it, dies, and its recovery lock goes first; the next opener is refused by the dead and joins what nobody recovered. Each process now holds a lock of its own exclusively and is asked about by a try for it shared, which leaves nothing behind that refuses another asker. Found in review, from a probe that failed on master | `session`: an asker that takes a lock and dies; the same with locks that go when their holder does, which holds |
| Locks | A lock is not let go by closing it while the process is starting a child, which holds a copy of every descriptor until it replaces itself. Between one closed lock in twenty and one in four was still held on Linux and on macOS, differing from run to run, and none on Windows. Found in review, by a probe that failed on master one run in several | `probes`: `os.lock-unlock` on each system |

And what they show holds that the first design could not: two checkpointers with no protocol between them; an open
that syncs nothing and, after a clean close, writes nothing; every commit a reader saw surviving every process
dying; no extent left held by a writer that is gone.

What the models do not cover: a failed write, a sync of the journal that lies, a sync of a staged value's bytes that
lies (which nothing recovers from: [design.md](design.md), the failure table), damage to the medium, a record that spans segments, merges of half-empty leaves, extents of more than one unit, a fall back
past two checkpoints that do not verify, and more than two or three of anything. The
content hash is a check made at run time, not an ordering, so no model has it.

## Stage 1

The gate: the tree matches an ordered-map reference and LMDB on random operations; the load-level fuzzer and the
mutation gate are clean. Its twenty claims are in [claims.md](claims.md), each with what holds it.

### What was built

- **`format`**: the data file's header, a page's header, the leaf, the branch, the catalog entry, sequence
  numbers, BLAKE3 and CRC32C written in the tree from their published descriptions.
- **`kernel`**: the seam to a system (`system::File`); the page store over it, which believes a page once and
  poisons itself on damage; the tree, with put, delete, range delete, scans, counts, rank and select, sums and
  least and greatest, a content hash, a catalog of named trees that are made, dropped, renamed and swapped; marks
  in a write; and free space, which finds what a commit stops using, queues it under the commit, frees it once
  nothing holds an older one, and places a commit's pages in runs.
- **Around it, by the session that did not write it**: an ordered-map reference; a simulated file that refuses
  calls from a seed; a harness that draws operations from a seed, asks the kernel and the reference the same and
  shrinks a difference; a walk of the file that uses none of the kernel; LMDB as a second subject; a fuzz body
  over the readers and the store; and a nightly tier.

Whoever writes a thing does not write what it is held to. That rule is why most of what follows was found.

### What the stage found

In the kernel and the format, each fixed with the check that would have caught it:

- **A swap of two trees, refused part-way, lost a tree from the write.** Found by the harness with the system
  refusing calls from a seed.
- **A range delete stopped at a later read had already cut earlier pages.** Found by reading, after the swap, and
  not by any check then written: refusals by rate never fell on that read. Every operation is now stopped at every
  one of its calls in turn, warm and with everything forgotten first.
- **A branch left with one child was written as that child, so leaves lay at two depths.** Found when a tree's
  height was added to its catalog entry; every descent is held to the height since, and the walk holds it from
  outside.
- **A commit's values went to the end of the file with free pages behind them**, because single pages had used up
  the long runs: the file grew by 5 pages with 196 free. The cure, each page into the smallest run with room,
  scattered a tree's own pages: six in five places with three extents of two free. Values and single pages are now
  counted and placed apart. The first was found by a test of the implementer's, the second by the check of
  `space.commit-in-runs`.
- **A tree written over and over grew without end**: 280 pages at 150 commits, 870 at 600, with the keys all there
  by 150. Nothing joined a small leaf to its neighbour. Found by accounting for pages over a long run.
- **A small leaf joined to a leaf that held nothing stayed small**, because what a node was joined to was not looked
  at again. Found by holding every page with a sibling to being at least two fifths full.
- **A write of no bytes** was asked of the system before any spilled bytes shorter than a page. Seen in the log of
  writes the runs check reads.
- **A page was "whole" whose slots said one cell twice.** Found by the fuzz body. A whole page is now byte for byte
  what the writer writes of its cells.
- **Memory was taken on a page's word**, for bytes a cell said lay elsewhere, before the file was asked whether it
  held them. Found by review, ahead of the fuzzer: at this stage no bytes in a file can reach the tree, since a
  page is read only if its checksum is what its parent says, up to a root held in memory. It is Owed to stage 2.

In the design, by a model, before any code of it:

- **A reader that starts could be kept starting for ever.** The reclaim model was run with commits that do not
  stop and asked whether a reader that starts has its snapshot. A writer could give a starting reader a snapshot,
  commit, and mark the slot expired before the reader had looked, every time. The first cure, never expiring a
  given slot unseen, let a reader stopped mid-start hold a snapshot back for ever, which review found. A given
  slot has a lease of its own, and the reader takes what it was given by a second swap.

In the checks, each of which would have hidden something:

- The first drawings made only shallow trees: where kinds that take things away are drawn as often as the rest,
  nothing grows.
- Refusals by rate missed the range delete. Stopping every operation at every call found it.
- A kernel that has run a list keeps its pages, so its reads ask the system for nothing and cannot be stopped.
  `Db::forget` is there for a check until a database can be opened again.
- The first check of runs told a value from the shape of the writes and misread a value of two pages. The walk now
  says which pages are a value's.
- The first fuzz body asked for every page with a wrong parent, which poisons the store at page 1: nothing after
  was tested, until a planted bug survived and showed it.
- The gate counted a claim as held on a system that never compiled its check. A mark in a file compiled only
  somewhere now holds only what the ledger says it may.
- `docs/claims.md`, which is generated, was once merged as text into a table that was wrong.

By the mutants, once every one of the format's and the kernel's was run against the checks (1,358 of them):

- **Code that did nothing.** A flag for the leftmost page in count, summary and the range cut, a level handed
  down the writers and never read, a drop before a keep that replaces, a line of the hash that fed only output
  the kernel does not have. Each was a place a mutant changed and no answer did. They are gone.
- **A join to nothing.** A branch whose leaves had all been emptied still counted as small, so the branch beside
  it was read and written again to be joined to it. It had also turned the test of a page that gives way into a
  test of something else, which is how a mutant that frees such a page under a held commit got through.
- **What the checks did not ask.** That a read reads the pages it needs and no others; that a page number used
  again for a torn page is damage and not taken on its header's word; that one page believed does not make
  another believed; that a row exactly at a cell's limits is packed as it is; that a root at page 0 is not
  written. Each is asked now.

What is left stands in `mutants/let-stand.txt`, each with why: loops that never end, equivalents, costs, and
two that change a field nothing reads until stage 3.

A check is not evidence until a planted fault has failed it. Each of these failed by a fault put in before it
was believed: the harness, the oldest of them, by eight wrong subjects that each had to be found and shrunk;
the walk by a test that damages the file it walks; LMDB as a subject by a kernel made wrong in the test; the
check of runs and the fuzz body on copies with a fault planted; and the implementer's own tests of space and
of joining by mutants applied by hand and taken back.

What agreed without a finding, which is also a result: every encoder with bytes written by hand from its
description; CRC32C with RFC 3720's vectors and with one written a bit at a time, at every length to three pages;
BLAKE3 with its 35 official vectors, however the bytes arrive; and the kernel with LMDB on every run.

### What it changed in the design

Each is a row of [the decisions table](#decisions-made-in-this-repository) with why and what would walk it back,
and is in [design.md](design.md).

- The page is 4 KiB and a commit's pages are taken in runs, placed when the commit is made.
- The chain hash, content hash and link checksum are BLAKE3 cut to 128 bits; a page's own checksum is CRC32C.
- A sequence number is 64 bits, an epoch and a place; a page number is 48; the header carries a database's
  identity; page 0 is never a tree's; a file whose first page is zeros is a database not yet made.
- A branch's first separator is a fence, and every branch entry carries its child's count and content hash, which
  is what lets a range be deleted and a tree dropped without reading it. A tree's height is in its catalog entry.
- A page is believed once by the store, and what is kept is the page, not the file.
- A reader starts by marking its slot, loading and swapping, and is given the newest commit by the writer if it
  is still marked: it no longer loops. A slot the writer gave has a lease from when it was given, and the reader
  takes it by a second swap of the whole word, refused if the writer has expired it in between.
- A savepoint is the write's trees as they were, their nodes shared with the write. There is no undo log.
- What a commit stops using is found when the commit is made, and a subtree that goes whole is read a few pages
  a commit by the commits after. The one read a commit may put off is that one.
- Where no free extent holds a commit, its values are kept runs of their own first and its other pages fill the
  largest extents left.
- A page that overflows is cut in halves, one under half full is joined to the one before it, and the end of a
  tree is filled and left alone.

### What it leaves

[Owed](#owed) has each with the stage that pays it. The ones a reader of the gate should know: `tree.matches-lmdb`
is held on macOS and Linux and not on Windows until stage 5; no file's bytes reach the tree until a database is
opened from one at stage 2; what is free is kept in memory; and nothing of the kernel has been timed.

## Open questions

Not claims yet: each needs a decision before it can be one.

- What keeping the previous checkpoint costs in journal and in freed pages held back, on an apack-shaped trace.
- How a new segment's creation is made durable on each system. A sync of the directory does it on Linux and macOS;
  what Windows promises needs finding out, since no probe can show durability.
- A sync that lies: returns success and has not written. A sync that fails is decided ([design.md](design.md), A sync that fails ends the session); one that lies is found only by a checkpoint that does not verify, and the journal has no such check.
- How damage to the medium is handled at all. Every record carries the durable sequence number known when it was
  appended, reserved for this: a whole record past the point reading stopped, saying the missing one was durable,
  shows damage where today the session writes over the evidence. Nothing reads the field yet.
- Whether a file lock that is waited for is given to each that waits, on each system. The design assumes it ([design.md](design.md), Concurrency), the model of opening shows what happens without it (an opener kept from the recovery lock for ever by two that open and close in turn), and no system documents an order among waiters. A probe can show that starving one is hard or easy to do; it cannot show it never happens. So it is a record and not a pass, read at stage 2 with the lock call the kernel uses: two processes take and let go with no gap, a third blocks once, and its wait is read over many trials with the two holding for nothing, for a few microseconds, and for about an open's time. What would walk the design back to a queue of its own in shared memory is written into the record before the reading: a waiter kept out longer than an open may take, at a rate a real program reaches.
- Which rules the reader's start needs once a reader reads the root it loads after its slot holds a number
  (`reclaim.rs`). Run without the given snapshot, the check again, the mark counted, or the swap that takes what it
  was given, such a reader is never given reused bytes: what each rule was for was a reader reading at the number
  its slot holds. A start of a load, a store and the root, with a lease from the store, may be all it needs, and
  would leave the writer nothing to give. It is decided at K7 with a model of that start, liveness included, and
  until then the start is as designed. W4's writer, which skips the listing while the membership word stands, does
  not wait on it (`membership.rs`, 2026-12-09): what W4 needs of a start is that a reader's slot is written only
  after its process added to the word, and that what it reads is no older than a number loaded after that write.
  The start as designed marks, then loads; the one weighed here stores, then loads the root. Either reads what a
  writer that did not look at it reuses nothing of.
  R12 (2026-12-11) is a reader that does read at the number its slot holds, where it has that commit's tree from
  the reader before it: it loads the committed number again once its slot holds and takes the tree only if the
  number has not moved. That is the check again, kept for the one path, and it does not rest on what a writer
  gives: so it holds under either start. `reclaim.rs` holds it (`Root::AsHeldWhereNewest`, #373).
- Whether a page is larger than 4 KiB for a database of apack's shape ([track.md](track.md), E2 and The floor). A
  reply flush touches 120 pages of 4 KiB where LMDB touches 81 of 16 KiB: half again as many pages and a third
  of the bytes. What a page costs whatever its size is paid more often, and what it costs by the byte less. It
  is decided by E2's reading once W5 and W6 have a page's cost near its floor: today's 27 µs a page says nothing
  of what the floor's would.
- Tail-merge exactness: that BM25 statistics and vector recall are the same with a tail as without.
- Whether Electron's Crashpad pre-empts the fault handler on macOS. It can only be answered inside Electron, so its
  check will live with elmdb's Node binding.

## Owed

What a stage left for a later one on purpose, each with the stage whose gate it is paid by.

- **A unit that writes holds off every sync.** `Hold::sync` notes the committed number and where its record ends
  under the writer lock, so while a unit holds the writer every other thread's and process's `wait_durable` waits for
  it, and on the unit's own thread is refused `WriteOpen`. A closure's write held the lock for its own run; a unit
  holds it across its caller's calls, an await among them. apack-state's durability gate is what meets it: it lets
  out at D with one group sync while steps go on, so step N+1's unit is open while step N waits for D, and waits as
  long as that unit is held (found reviewing #225). LMDB's writer holds off writers, not syncs. What is noted is the
  last commit and its record's end, which an open write does not move, so a sync is to note them without waiting
  for the writer: under the lock this thread holds where its own unit writes, appending again what it cannot vouch
  for no later than where the open write began (`Open.began`, from which the write is given up), and elsewhere
  without the lock where nothing is to be appended again. Modelled first, as durability with a write held open: a
  sync while it is open, then its commit or its abort. Stage 5's gate waits on it. Built (2026-12-06): the model
  first, twice. `publish.rs` gains a sync that notes without the lock, the committed number, the copy in use and the
  number again, against a writer that writes the copy's number before its tail (242,060 states); one that does not
  read the number again takes another commit's tail in 21 steps, and one that does not match it to the copy's in 12.
  `held.rs` is durability with a write held open: syncs on the writer's thread under its lock and elsewhere without
  it, the write committed or aborted, failures and deaths, nothing durable lost or uncommitted (1,986,304 states)
  and every commit made durable while a write stays open, or the session poisoned (275,253). A writer whose sync
  notes what its write has appended publishes records the write then gives up, in five steps; and with every sync
  taking the lock to note, a commit is never made durable while a write stays open (12 steps). Then the kernel: `Hold::sync` notes under the write its own thread holds
  open, and otherwise with `LockFile::noted` without the lock where `Journal::vouches`, under the lock only where it
  does not. Making `Hold::durable` lock-free too found its own hole, which was there before: the durable number was
  read after the writer lock was let go, so a recovery between had it of an epoch the asker did not know of
  (Decisions). A process that joined while a commit after the durable one may have been appended cannot vouch for
  that commit's record until it has had the writer lock once, so its sync waits for a unit that writes until then;
  `a_unit_that_writes_does_not_hold_off_another_s_sync` writes once first.
- **A unit that writes holds off staging.** `Hold::lease` and `Hold::end_lease` take the writer lock, so a value is
  staged, or one let go is ended, on the unit's own thread only before its first write or after it ends, and other
  threads and processes wait for the unit to end to stage or to load aside. Decided (2026-12-07) to stay so, and not
  owed before the gate: see Decisions. Inside its write the unit puts a long value from pages of the write's own
  (#220), and elmdb's write path stages its large values before its unit writes; `Db::begin` says it.
- **The real system does not wake on macOS before 14.4.** A wait sleeps on a futex on Linux, on the wait on an
  address on macOS from 14.4, and on a named event on Windows. On an older macOS it sleeps a millisecond and
  returns, which the contract allows and costs a commit's waiters that much: design.md's mailbox for it is to
  come. Stage 5, where what a wait costs is read. Every system the gates run on wakes.
- **A door database is not shared across threads.** design.md's one environment per file per process is one per
  thread for now: the tree's nodes are shared by `Rc`. Stage 5, with the code index's worker thread.
- **The bound on a write's nodes in memory is chosen, not measured.** A write spills its nodes once it has more in
  memory than 16 MiB of pages would hold (`tree::BOUND`), and how often it counts, an eighth of that, is fixed. What a spill costs
  against what it saves has not been read. A commit reads back every page it spilled that it still reaches, to find
  what it stops using under them, so a write of 141 MB is read once more to commit; a bulk load built aside
  ([`Db::load`](../crates/hardwood/src/lib.rs)) writes no page of the write's and is read back once, as it is sealed.
  Stage 5, where what a commit costs is read.
- **What a write did is in memory until it commits.** A write keeps every operation it did, its values with it, to
  cut into records at its commit and to go back to a mark (`tree::Write::done`), and a spill does not let go of it:
  a write of 141 MB has 141 MB there. The bound is of the nodes alone. A row of a few bytes also takes more in
  memory than the bound counts. What is built whole is staged (a load holds a leaf's rows and an entry for each leaf,
  and its plant is one operation); a write that puts that much is what is left. Stage 5, where what a commit costs is
  read.
- **What a kept read holds back is not reported.** design.md has `stat` say what a running backup holds; a kept
  slot is told from the others only by its word for when its lease began, and nothing reads that out yet. Stage 5,
  with `stat`.
- **A key no record holds is refused.** A record is at most 1 MiB and an operation is never cut between records
  (`format::journal`). A value no record holds is written into pages of the write's own and linked, and bytes
  appended are added a record's worth at a time (Long values inside a write), but an operation whose key alone a
  record cannot hold is refused with the write (`TooLarge`). So is a put of a value a cell holds beside a key that
  with it no record holds, since only a value longer than a cell holds may lie in pages of its own (2026-12-10; it
  was linked and its commit refused as a tree no page may hold). Stage 5, with v3's design, if a caller needs keys
  that long.
- **A write that puts or loads inside itself syncs the data file once for each.** Each long value and each load
  inside a write is synced and read back on its own, so the door's case of 68 long values in one write is 68 syncs.
  One sync of everything the write took, then each read-back, before the second look, would hold them all. Stage 5,
  where commits are measured.
- **What is free is punched again at each checkpoint.** Nothing remembers what was punched, so a free extent is leased
  and punched again until it is given out. The call is cheap where the system makes a hole of a hole, and the default
  `File::punch`, which writes zeros, is for the simulator. Stage 5, where what a checkpoint costs is read.
- **The simulated file cuts no file short, and the wrapped files punch by writing zeros.** `Sim`, the machine's
  `Descriptor`, `DyingFile`, `WatchedFile` and `PanickingFile` take `File`'s defaults. So the cut is checked over the
  real system alone (`crates/hardwood/tests/giving.rs`), and the simulation draws no cut. Stage 4.
- **The vacuum is not built.** Giving space back punches holes and cuts free pages off the end; nothing moves pages
  from the tail into holes. Stage 4.
- **What is read of a value is all of it.** A value in runs is held to one hash over all its bytes, so a read of
  part of it, the end of a streamed reply, reads it whole to check it. A checksum for each run, or for each
  chunk, is what a read of a part would be held to. Stage 5, where reads are measured.
- **How often a read of what was dropped was put off is not reported.** A commit, once made, reads some of what
  earlier commits dropped whole; a read the system refuses there is put off and not lost, since the subtree
  stays among those dropped and the next commit reads it. The kernel counts each (`Db::put_off`), and nothing
  tells a caller. Stage 5, with `stat`.
- **A value in pages of its own is written again whenever its leaf is.** A leaf read into memory holds its
  values whole, and written again it spills each of them again, changed or not: a put beside a large value
  costs that value's pages. Stage 4, with big values, where a value's pages are named and left where they lie.
- **A commit is cut twice.** Its pages are counted before they are placed, since the smallest free extent
  that holds them is found by their count. Counting finds where each changed leaf and branch is cut and what of
  it lies in pages of its own, and lays out, hashes, seals and sums nothing; but the cuts are found again when it
  is written, each in one pass over the rows. Stage 5, where what a commit costs is read.
- **A leaf cut or joined at the commit is hashed again from its rows.** A leaf's content hash is a sum of its rows'
  lifts. A leaf a write holds as its page's bytes carries it, moved by each change, and a commit that writes it as
  one page hashes none of its rows (W5, 2026-12-10; `moved.rs`). One the commit cuts into more than one page, two it
  joins, and every leaf on the path of rows still lift every row, changed or not, as each page's hash is said apart.
  Stage 5, where what a commit costs is read.
- **What a commit stops using is found by walking the commit before again**, along every page the write read
  (`left`), where the write could note each page as it replaces it ([track.md](track.md), W6).
- **The catalog's pages are not joined.** Its entries are of one size and a tree made or dropped is rare, so
  it does not grow as a tree of rows did, but nothing holds it to how many pages its names need. Stage 5, with
  the rest of how many pages a tree needs.
- **Joining is of what a write has in memory, to the page before it under the same parent.** A page alone
  under its parent stays as small as it is, and a page is never joined to one under another branch. A tree of
  40,000 rows with nine in ten deleted was 170 pages when they were deleted in one write and 242 when a
  hundred at a time, for rows that need 157; which of the two limits the 72 pages are, nothing has read.
  Stage 5.
- **A small node whose neighbour the cut would give back is still read.** A join the write would cut back
  where the two meet is left alone, so a commit of one key over a settled tree writes its path
  ([track.md](track.md), W8); but which of the two cuts the pair would make is known only by reading the
  neighbour, so a commit that touches such a half reads a page beside its path, which the store most often
  holds already. Saving it would take the page saying it is a settled half (a change to the format), or
  smallness weighed at a prefix the parent gives (which changes shapes). Neither is taken until the step's
  reading says what the read costs. Since 2026-12-11 a join is weighed against every page what it joins was read
  as, where joins made the first, and not the last two alone, and the separator falls on the entry the join gives it;
  a group of one page is never left alone (the night's long test found both, `docs/notebook.md`).
- **No bytes of a file reach the tree yet.** `file.any-bytes-safe` is held for the format's readers and the
  store (`hardwood_checks::bytes`, and the target in `fuzz/`). A `Db` reads a page only if its checksum is what
  its parent says, up to a root the kernel holds in memory, so nothing a fuzzer writes reaches a load, a
  spilled value, a scan or a commit's reads: for the tree the claim holds of nothing. Stage 2, where the
  journal gives a root from the file: the target then has a second arm, a `Db` opened over such bytes and asked
  every read.

- **A reader maps the lock file again and starts with nothing in memory.** A hold's readers share one store, opened by the first read of an attachment (design.md, Readers; track.md, R1), so a second snapshot opens no data file, and what one reader summed another is spared where its parent names it. Each `Hold::read` still maps the lock file and finds a free slot by looking at each of its process's slots in turn, so `cost.snapshot-opens-nothing` is not held: that is R4's. Stage 5, where reads are measured.
- **The tree as first written is right before it is fast.** A point read searches each page on its path in its
  bytes and copies out only the value it finds (Decisions, a page searched in its bytes). A scan, a count, a rank
  and a write still turn each page into rows in memory, every key put together from the page's prefix and every
  value copied: a point read that way was 78 µs where LMDB's was 1.5 µs (Decisions, the read path). Each page a
  point read searches is held whole first, every cell and its keys' order, a pass over the page at every read
  where a page believed once would be one; a key that lies in part elsewhere is read whole, into an allocation, to
  be held, and read again by the search wherever a probe ties with all its cell holds. A leaf a write changes is
  held as its page's bytes and changed there (W5, 2026-12-10), and only one cut or joined at the commit is hashed
  again from its rows; a branch a write changes is still held as entries.
  `space.every-page-accounted` says where every page is and nothing of how many a tree should need: no claim
  says that yet. Stage 5, where reads are held to LMDB's and the format is fixed ([track.md](track.md), W5 for a
  write and R3 to R9 for reads).
- **A check by stamps is as fine as the root's entries, not a leaf.** Every page a commit writes is given its
  commit's number for its interval stamp as well as its stamp, so below a root no entry is newer by its stamp and
  not by its interval, and `changed_since` answers at the root's entries without reading below them. In a tree of
  three levels, one key changed answers changed for keys some thirty leaves away, everything under the same entry
  of the root (found reviewing #224's let-stand of `- with +` in `Db::changed_under`, which this makes equivalent).
  It is sound, and costs a unit refused past the journal, or a watch run again, for a change anywhere under that
  entry. It falls short of design.md, which says a leaf is one unit and so is an entry whose interval moved, so
  stage 5's gate waits on it. The entry's interval is to be kept where its page is written again over the keys it
  covered, and moved only where those keys change: a split, a join, a neighbour emptied, a range delete cutting a
  subtree, a root giving way. `stamps.rs` models it first, and states the bound as well as soundness: a yes for a
  range at S means the range meets a leaf written since S or an entry whose interval moved since S. Files written
  before carry their commit's number for every interval, which stays sound under the rule and is only coarse until
  those pages are written again, so the format's version does not move. A check in `crates/checks` holds the bound
  (one key changed, a split, a range delete) and kills `- with +` and `- with /` in `Db::changed_under`. Stage 5,
  after the door's unit, `Tx::seq` and the absent tree. Built (2026-12-06): the model first
  (`Protocol::intervals_kept`, and the claim `stamp.yes-is-owed`, which the kernel as it was breaks), then the
  kernel, where a node read into memory carries the interval its parent's entry had for it (`Read`) and keeps it when
  written back as one page, and a node made in memory, and one in memory that takes the keys of a neighbour a range
  delete cut out, do not. The check is
  `crates/checks/tests/owed.rs`: writes drawn over trees of two levels to five, every commit's pages read from the
  file without the kernel, and each yes held to a page that owes it, as of every commit kept; it kills both mutants.
  It found a move the model does not make, as `stamps.rs` has no join: a branch `settle` joins to the one before it,
  which `write_branches` cuts again where they met, is written as two pages, and each takes the commit's interval
  though neither's keys moved. With pages of few entries the two are joined and cut again at each commit that writes
  under the second, so the first's interval moves at every one of them. Modelling the join found the other half: #229
  had a join written as one page keep the interval of the node joined into, reasoning that the other's children
  cover the keys they covered; but the other's interval may say what its children do not, keys it took from a
  neighbour cut out or emptied, which its last child came to cover unwritten. Kept, a range of those keys is answered
  unchanged since before the cut. `stamps.rs` joins what a commit wrote with what is beside it, written as one page
  or cut anywhere into two that fit; a join that keeps the interval of the one joined into hides a change (a directed
  case, as the run of every commit cannot build a branch of three beside a root that does not give way within eight
  keys), and one cut where it met that moves both is a yes nothing owes, in 6 steps. In the kernel a joined node's
  interval is none, and each part it was joined from keeps its own (`Read::parts`, the reviewer's), which a neighbour
  cut out beside it clears; each page written from it takes the newest interval of the parts whose keys it covers
  (`kept`), and the commit's where one of those has none. A page over keys of both took the commit's at first: sound,
  and a yes for every key under it, though the join moves no key between children. In `stamps.rs` a page joined over
  two is owed as of the newer one's interval, and taking the commit's is a yes nothing owes
  (`a_join_takes_the_newer`); files written before stay sound, and coarse where such a page is not written again.
  `a_branch_that_took_a_neighbour_s_keys_joined_as_one_page_has_changed_them` fails without the move;
  `a_join_written_again_takes_the_newest_interval_of_the_parts_each_page_covers` holds `kept` to its rule; and
  `a_join_a_refused_commit_left_has_changed_the_keys_of_one_cut_out_beside_it` holds the clearing, which only a
  commit refused after its join, the write going on, reaches: the kernel gives such a write up, the tree does not.
- **A join cut again where it met is written for nothing.** With pages of few entries, two branches `settle` joins
  are cut again by `write_branches` where they met at each commit that writes under the second: the first is read and
  written though nothing of it changed (`crates/checks/tests/owed.rs`, seed 4). It costs a page a commit in such a
  tree and nothing in soundness or precision since the fix above. A join whose cut would fall where the two met could
  be left unmade; that needs the cut known before the join. Stage 5, with the reading of pages written a commit.
- **Nothing has been read past memory.** Every reading so far is of a file the system holds whole. A map read past
  memory is where it does worst (Decisions, the read path): the system evicts as it chooses, a fault blocks, and
  an eviction stops every core. Stage 5, a reading of the point read and the scan on a file larger than the
  machine's memory, through the map and through `pread`.
- **A page another process cuts off within a system page still mapped reads as zeros.** A read through the map
  asks the system the file's length only past the length it last saw (Decisions, the map). A page wholly past the
  end faults and is told as past the end, as `pread` tells it; but where the system's page is larger than the
  database's (16 KiB on macOS on Arm), the database pages cut off inside the last system page the file still
  reaches read as zeros, and are told as damaged, poisoning the store, where `pread` says they are past the end.
  No read a snapshot makes reaches them, since a cut takes only what is free and no lower than what is leased, so
  what differs is how a read that should not have been made is named. Stage 5, with the door's interface.
- **The map's handler runs on two of its four targets.** The handler and the copy (`crates/sys/src/mapped.rs`) are run
  by `crates/sys/tests/mapped.rs`, which reads and faults through them, and faults in children where the handler
  before is the system's, a plain one and one given the fault's information, and signals raised in children where it
  is the system's or a plain one for that signal alone, on Linux on x86 and macOS on Arm, where CI runs. Linux on Arm
  and macOS on x86, whose signal contexts are read by branches of their own, were compiled and assembled by hand and
  are run nowhere. No plant of the handler, the copy's way out or the chaining to the handler before is run on a
  machine of ours, since they raise real signals: their mutants are run by the mutants workflow in CI, on Linux on x86
  (#222). Stage 5.
- **The map's handler is not held in a JS host.** A host's runtime puts handlers of its own, and what the
  crate's tests show of one put before it is not shown of these: Node's handler for WebAssembly's traps is put
  before this one, which is the order that sends a trap to it; a handler left pointing into a library that was
  unloaded, which the chain would call; and on macOS a crash reporter, Electron's, that takes `EXC_BAD_ACCESS` as
  a Mach exception before it is a signal, so that a fault in the copy may never reach the handler. A probe in Node
  and in Electron, each faulting in the copy and outside it, says. Stage 5, with v3's host.
- **Windows reads with `pread`.** The map there reserves address space and maps the file in sections as it
  grows, a path design.md's One reservation calls unverified, with its own fault handling (an in-page exception
  and a vectored handler). Stage 5.
- **On Windows a mapped file is not cut short.** Windows refuses to set a file shorter while any process has it
  mapped: `SetEndOfFile` asks every view unmapped and every mapping closed first. Once reads are through the map
  (Decisions, the read path), a cut there is refused, which is no error, and space is given back by punching
  alone; the vacuum, which ends in a cut, moves pages there for nothing. Whether a cut waits for a moment no
  process has the file mapped, or the vacuum is off on Windows, is decided with the map. Stage 5.
- **Checkpoints are not taken in the background.** The door takes one in the write that passes the bound of journal or
  of pages waiting (`Hold::wants_checkpoint`, design.md's Backpressure) and one when a process that wrote closes, so
  that write pays for a sync of the data file; a process that did not write syncs the journal as it closes if the newest
  commit is not durable (`Hold::close`). design.md has a checkpointer in the background. Stage 5, where what a commit
  costs is read.
- **What v3 asks of the door.** elmdb's seam (spankyed/elmdb#308, `docs/v3/seam.md` at a1f0d697) uses only names the
  door has, and asks for more. Each is decided here and built where it says; none changes what is built so far.
  - **A read that becomes a write.** One tracked snapshot at S, held across many reads without the writer; at its
    first write the writer is taken at W, and the unit is refused if a commit in (S, W] changed a range it read,
    absent keys and scanned gaps among them: by the journal's ranges while it holds (S, W], and by stamps once it
    does not. A refusal of its own, which a caller tells from every other. The door builds it from `read_tracked` and
    `changes`, and the kernel is not changed. Stage 5, with the door's interface.
  - **Threads, and a wait that ends.** v3 wants worker threads for queries, checks, maintenance and the cross-process
    wake: a second consumer of the door database that is one thread's (Decisions), with the code index's worker
    thread. And `wait_for_commit` takes a time it waits no longer than, answering none at it, so that a close stops a
    thread blocked there by the next time it wakes. A wait that a close interrupts at once is not built: a deadline
    is a call, and an interrupt is a second wake. Stage 5, with threads. The wait is built (D1, 2026-12-10), the
    threads not: `Db::wait_for_commit(after, within)` answers the commit after `after`, or none once `within` has gone by,
    and a commit there is however little time is given. The kernel's `Hold::wait_for` takes the time in milliseconds
    of the system's clock, and the system's `wait` the most it may sleep, which each system's wait takes as its
    timeout where it is less than the tenth of a second it sleeps at most anyway (the futex, the wait on an address,
    the named event) and the simulator as a time on its clock past which the wait is ready. The kernel's clock is read
    in whole milliseconds rounded down, so its time can run out up to one sooner than the caller's: the door rounds
    what is left up and gives one more, so a wait answers none no sooner than it was told and is made once. Hand
    plants on each comparison of a time were each failed by a test, but two whose lines no test can tell from their
    absence on a real clock, and those lines are gone: a wait made again when the kernel came back first, which the
    system's sleep always outlasted, and a system wait given none answering at once, which the kernel never asks. `crates/hardwood/tests/door.rs`,
    `crates/kernel/tests/commit.rs` (under the schedule, every order of sixteen seeds), `crates/sys/tests/directory.rs`
    and `crates/sim/tests/machine.rs` hold it; a wait whose time ran out as a commit was made loses no commit, the
    next answering it at once (`commit.rs`, thirty-two orders, both outcomes reached), and a thread blocked in a wait
    ends within its time of being told its database is closing (`door.rs`).
  - **Reads without a copy of each row.** A point read and a scan that hand a closure each key and value as bytes of
    the page's copy for the length of the call, a scan stopped by the closure and started from a key. A borrow kept
    past the call is not offered: nothing holds a reference into the map (Decisions, the read path), and a closure is
    what holds to that. Stage 5, with a page searched in its bytes. Built (R9 and E3, 2026-12-11, #274):
    `Snap::get_with` and `Snap::scan_with`, and `Tx`'s, over the kernel's `Db::get_with` and `Db::scan_with`, with
    `get` and `scan` written over those. A get's closure answers what the get answers; a scan's answers
    `ControlFlow`, and the scan what it broke with. A scan is started from a key by its range's start. Counted
    (`crates/measure/tests/walks.rs`): 2,000 gets by closure, found and not, ask the allocator nothing where a get
    asks once for the value it answers; a scan of 10,000 rows asks once, for where each key is put together, where
    `scan` asks 20,017 times.
  - **Many keys in one descent.** Keys given in order, answered together by going down the tree once: what elmdb
    asks when it reads the rows an index named, or a unit's keys. Stage 5, after a page is walked in its bytes.
    Built (E4, 2026-12-11): `Snap::get_many_with` and `Tx::get_many_with` over the kernel's
    `Db::get_many_with`, each key answered to a closure as `get_with` gives a value. Keys out of order are
    refused. Counted (`crates/kernel/tests/many.rs`): each page on the keys' paths is gone into once, and a
    leaf's cells one after another are found in one look each.
  - **A cursor ended.** A write that removes a feed's cursor, so that the journal is no longer kept for it, beside
    the compare-and-set that moves it. The journal keeps each commit's number and ranges and nothing more: v3 keeps
    its own feed's rows in a tree of its own, written in the commit they are of and pruned against its cap. A payload
    carried by the journal is not offered: the journal would be a second place a commit's data lies, kept by a rule
    other than the tree's. Stage 5, with the door's interface. Built (2026-12-08): `Tx::end_cursor(name, after)`,
    the kernel's `Db::end_cursor`, removes the cursor's row from where the consumer read it, refused `CursorMoved`
    if it is elsewhere or gone, and the trim, which reads the cursors the newest commit holds, keeps nothing for it
    after. `feed.rs` has it first: two consumers that may each end, with a recovery that loses what is not durable,
    hold every claim the feed held and that no trim keeps the journal for a consumer whose end the database holds;
    an end lost puts the cursor back and is refused where the consumer read it elsewhere; and an end that put the
    cursor back at none, the other way to write it, keeps the journal for the gone up to the cap. `cursors.rs` and
    `door.rs` hold it in the kernel and the door: the journal kept from the oldest cursor left, the commits after an
    ended one no longer all there, an end refused from anywhere else and once ended, and a consumer of the name
    beginning again with none.
  - **A read-only open, numbers, the vacuum when asked, and a backup.** An open that makes no file and writes
    nothing at all, wherever the directory is: a recovery replayed into memory and no slot (D2, the door's
    `ReadOnly`, which has nothing that writes, and the kernel's `Unlocked`). A reader that is to be held back by
    writers, and never expire, opens with `Db` and reads. Its model is
    `crates/models/src/read_only.rs` (D2): such a read is safe on the newest checkpoint or the one before, and is
    answered what it read, that it expired or that a page is damaged by a check of the journal after the read.
    That check reads on from where the last reading ended, again from the oldest segment kept only where a writer
    wrote over the record that ended it (D2b; the reviewer, on #352, found it reading the whole journal each read).
    A writer gone idle vouches for what it synced by a record of its own, so that beside a writer open and idle a
    read reads that record again and no more (D2c).
    `open.writes-nothing` is due by the model and by `Sim`. `stat`'s numbers: the file's
    length, pages kept, free and waiting, the journal's length, and readers. `Db::vacuum`, a step taken when asked,
    once the vacuum is in. And a hot backup is a kept read (`Db::read_kept`) exported, which `export` says. An export
    of a database made with `test_no_sync` is one too: its file begins as the database's does. Stage 5, with
    `verify`, `stat`, `dump` and `export`; the vacuum's call once it lands.
- **What v3's write path asks besides** (hardwood#204, from v3's write path spiked over the door: spankyed/elmdb,
  `spike/hardwood-v3-write-path` at bd044c4f). Each is decided here and built at stage 5 with the door's interface.
  - **A unit held, and not only a closure.** elmdb-node drives a unit from JavaScript one call at a time, and a closure
    cannot be held across calls. `Db::begin` gives a unit owned by the caller: it reads at one tracked snapshot,
    becomes a write at its first write as the read that becomes a write does (above), and has every call of a write,
    savepoints set, released and rolled back to by the caller, a commit and an abort. One dropped without either is
    aborted. `Db::write`, `Db::read_tracked` and `Tx::unit` are that unit begun, run and ended, so there is one way a
    write is made. The kernel's `Hold::transact` is split the same way, into a write begun under the writer lock and
    one committed or given up; the lock is held across the calls, as it is across a closure now. A unit left open
    holds the writer lock while it is open, as an LMDB write transaction does, and the door does not bound it. Its
    snapshot's slot has a lease counted from when it was given (Decisions, 2026-12-01), which a unit held across
    calls may outlive: until its first write, its next read and its first write are then refused as the snapshot
    expired, and the caller begins again; from its first write it reads the write and holds no slot. A unit that
    writes while another unit of the same database holds the writer lock is refused, with a refusal of its own
    (a write already open): the door borrows the kernel for each call, so it would otherwise wait on a lock its own
    thread holds, and never return. A read inside a write is a snapshot beside it (below); this is a write inside
    one. `unit.rs` has it, before its code: two units of one thread, another process committing, the journal trimmed
    past any commit and a snapshot's slot that expires, two keys of three values each, with stamps as coarse as one
    leaf over both. A unit that becomes a write read what the newest commit holds, no thread waits on itself, and only
    a write holds the writer, over about 900,000 states; the journal refuses a unit whose reads changed, stamps refuse
    one whose reads held, and a unit becomes a write after commits it did not read. Each rule left out breaks one:
    without the check, or with a check that passes once the journal no longer holds (S, W], a unit writes over what
    changed, in four and six steps; a read of an expired snapshot is of pages used again and, its key unchanged since,
    passes the check, in five; a second writer of a thread that waits waits for ever, in four; and a unit dropped and
    not given up holds the writer with nobody to let it go, in three. The first write after an expiry is refused as
    well as the read, though the reads before it were of the snapshot while it held: the model does not need it, and
    it is kept so that a unit's snapshot is whole or the unit begins again, which is all a caller has to know.
    Built (2026-12-06): the kernel's `Hold::transact` is a write opened under the writer lock and closed, committed or
    given up, and `Hold::begin`, `Hold::commit`, `Hold::give_up` and `Hold::abandon` are the same two halves with the
    lock held between calls; while a write is open, whatever else of the process would take the lock is refused
    `WriteOpen` rather than waiting on it. The door's `Unit` reads through its snapshot's reader with tracking on, and at
    its first write hands the reader to the kernel's `Hold::begin_from`, which takes the writer and checks what was
    read against `Hold::changes`, or the stamps where those are gone, as the live query's exemplar does a watch, and
    gives the write up if it refuses. The check was the door's at first; it is the kernel's (2026-12-07) so that a
    simulation drives it on the simulated system, which the door is not generic over (below, Decisions). `Db::write` is a unit that writes from its start. `Db::read` and
    `Db::read_tracked` are a unit that never writes, by the same reader, and are not rebuilt on the `Unit` value: what
    one would add is a snapshot that cannot write, which they are already. A unit's first write takes the writer and
    then asks whether its slot holds its snapshot still, so that no look expires it after the answer.
    `crates/hardwood/tests/unit.rs` and four checks of `crates/kernel/tests/commit.rs` hold what is built: a unit's
    snapshot expired by a later look, its session poisoned, and its session recovered by another thread, among them.
  - **Reads inside a write, cursors, and lists.** The door's database borrows the kernel for each call and not for a
    whole closure, so a read begun inside a write is a snapshot of the newest commit, beside the write, and does not
    panic. What the write reads of its own is the unit's: every read a snapshot has, a feed's cursor among them, and
    each sees what the write wrote. Both list the cursors and the trees by name, from the kernel's `cursors` and
    `trees`, leaving out the kernel's own (a name beginning with a zero byte).
  - **A write's own number.** `Tx::seq` is the number the write commits as, if it commits: the kernel has it before
    the write is run. Reading a commit after the one read from, as the spike does, is wrong at the end of an epoch.
    `Seq::to_be_bytes` and `Seq::from_be_bytes` are a number as a key, in big-endian bytes, which order as the
    numbers do, epoch first. `Seq::to_bytes` stays little-endian, as the format stores it. Built (2026-12-06):
    `Tx::seq` asks the tree what its write is to be committed as, which the kernel gave it as the write began, after
    any epoch commit; inside a write it is always the one after `Tx::reads_from`, and what is wrong is a number worked
    out before the write. `a_write_asked_what_it_commits_as_says_so_at_an_epoch_s_end` (`crates/kernel/tests/epochs.rs`)
    and `a_write_says_the_number_it_commits_as` (`crates/hardwood/tests/unit.rs`) hold it.
  - **Errors a caller can tell apart.** The door's `Error` has a variant of its own for each refusal a caller acts on:
    an outcome unknown, no lease to be had, a value too large, a tree already there, rows out of order, a unit refused
    for what a commit changed (above), a write already open (above), a snapshot expired (begin again), a database
    poisoned that the door could not recover (open it again), and a database that does not verify. What else the kernel
    refuses is one variant that says what it was and is not matched further. The kernel's error types are not
    re-exported, as that would make every variant the kernel adds part of the door. The enum is `#[non_exhaustive]`.
    Built (2026-12-07): `Unknown`, `NoLease`, `TooLarge`, `TreeThere`, `OutOfOrder`, `Changed`, `WriteOpen`,
    `Expired`, `Poisoned`, and for what an open finds `NotHardwood`, `UnknownVersion` and `Damaged`, which is also a
    database that does not verify: a page not whole or not what its parent says, read at any time, and whose text
    says which page and what was wrong. A file with no room to grow is `Full`: the system's disk full or quota
    reached (ENOSPC, EDQUOT, and Windows' disk-full codes), or the 2^48 pages a page number reaches, as design.md's
    failure table has it (found in review: it was `Other` at first, which a caller cannot match). A system's other
    refusals are `Io` by their kind. The rest is `Other(Refused)`, whose text says what it was and which has no accessor:
    a mark not set, a unit used once ended, a value linked twice, each a caller's mistake and not acted on.
    `TooLarge` is an operation no record holds, which since long values are written in a write's own pages (#220)
    nothing the door offers makes; it stays, as the kernel answers it. `a_caller_is_told_each_refusal_it_acts_on_apart`
    holds what each kernel refusal is told as, `an_open_tells_a_file_not_hardwood_s_one_of_another_version_and_one_damaged`
    an open of each such file, which it makes nothing over, and `a_value_staged_while_every_lease_is_held_is_told_there_is_none`
    the leases running out.
  - **Commits that maintain, at a unit's check.** A unit that becomes a write passes over a commit that says it
    maintains (`Ranges::maintains`) if the unit said when begun that it reads what an index answers and not how the
    index is stored. A fold changes no answer, so v3's units, which read through an index, are not refused by its
    maintenance. A fold reads the stored rows it rewrites, so another fold refuses it, as it must. The vacuum's step
    and the steps that move nothing (#194) change no key and no name, so no read meets them
    (`steps_that_move_nothing_meet_no_read`). The epoch's first commit changes only the kernel's own tree of epoch
    ends, which no unit reads, and is kept so. Where the check is by stamps, the journal no longer holding the
    commits since the snapshot, a step of the vacuum moves pages and changes their stamps: a unit may be refused
    there that the journal would have passed, which costs it a try again and never passes a write that should be
    refused.
  - **An absent tree, at a check by stamps.** `changed_since` answers for a tree that is not there or holds nothing by
    its name's entry in the catalog, which holds the tree's root: any commit that changes the tree writes a new root, so
    writes the entry again, one that empties it, makes, drops, renames, swaps or plants it among them. It is changed
    only if that entry is. A check holds a tree emptied after the snapshot to be answered changed. A range of names
    (`Ranges::of_catalog`) is answered from the catalog's pages, as any tree's keys are, the catalog being a tree. So a
    unit or a watch that read a tree that was not there is not answered changed at every check by stamps. Built
    (2026-12-06): the kernel's `changed_since` answers a tree with no root by `names_changed_since` over its one name,
    which asks the catalog's pages from its root, the root's interval being the commit that last had it give way; what
    the open write touched has changed, and a commit with no catalog has changed every name. The door's
    `Snap::names_changed_since` asks it, and a unit's check by stamps asks it of every name it read but those of trees
    whose keys it read, which their keys answer.
    `where_the_catalog_says_no_the_names_hold_what_they_held` (`crates/kernel/tests/tracked.rs`) holds it sound over
    hundreds of trees drawn from seeds, then dropped from the last down so that the catalog gives way at each level,
    each commit asked against commits before it;
    `past_the_journal_a_unit_that_found_a_tree_absent_is_refused_only_once_it_is_made` holds it at the door.
  - **A write that changes nothing commits nothing.** A write that did nothing, or whose units rolled back all it did,
    is given up: no number is taken, no record appended, and nothing woken. The door answers the number its reads were
    of: the newest commit for a closure write, whose reads are under the lock; for a unit, S, the number it read at, if
    it never wrote, and W, where it took the writer, if it wrote and rolled it all back. A unit that never wrote is not
    checked against (S, W]: it read one snapshot and changed nothing, so it is serializable at S as it is. One that
    wrote was checked at its first write, and its reads after are of the write. v2's contract is that an empty unit does
    not advance the number, and a commit of nothing costs a record and a wake. The kernel tells it by what the write did
    (`done`), which a rollback cuts back. A write that says it maintains is not empty, so the vacuum's steps and the
    steps that move nothing are made. Built (2026-12-07): `Hold::close_write`, which every write of a caller's ends in
    and an epoch commit does not, gives up a write whose closure answered `Ok` with nothing done, no load's sync
    failed, and answers the newest commit, clearing the commit in progress as a give-up does. A load's sync that failed under
    such a write ends the session all the same, as it does under any write. An epoch commit that ends
    no epoch does nothing too, and is made, as it is the epoch's first. `a_write_that_does_nothing_commits_nothing`
    (`crates/kernel/tests/commit.rs`) and `a_write_that_changes_nothing_commits_nothing` (`crates/hardwood/tests/unit.rs`)
    hold it. A delete, a range cut or a drop that finds nothing does nothing, as the tree records none of them. A put
    undone by a delete in the same write is two things done and is committed. The vacuum's steps (#194)
    each say they maintain, so are made, those that move nothing among them.
  - **What reads with a closure do.** As the reads without a copy above: on a snapshot and on a unit, the unit's
    seeing what it wrote; forward and in reverse; between bounds each included or excluded as given; a value spilled
    to pages of its own given whole, read into one buffer for the call, the only copy made; and a tracked read
    records the range up to the key the closure stopped at, not a batch read ahead. Built so (2026-12-11), each
    held by `crates/hardwood/tests/door.rs` against a list of the rows and `crates/kernel/tests/tracked.rs`. One
    buffer is what a value that lies in one run asks for; a value with a head, one that was appended to, asks also
    for its head's page and the list of its runs, as every read of it does.
  - **Long values inside a write.** `Tx::put` takes a value of any length. One whose put no journal record holds
    (`Record::OPS`, about 1 MiB) was to be staged by the door through a lease taken while the write is open, and
    linked inside it. It is not leased: it is written into pages of the write's own, as a load inside a write is (a
    restore of many trees, below), synced, read back and linked, and the record names where it lies (Decisions,
    2026-12-06, values too long for a record). A write that puts as many long values as there are lease entries would
    otherwise be refused `NoLease`, for the reason a restore was; and the door's write is a closure given the tree
    alone, which does not reach the lock file a lease is taken in. What the write took is the write's, given back by
    an abort and by the commit for what no link or plant it makes names, so there is no lease for the door to end when
    a write is given up. Bytes appended that no record holds are appended a record's worth at a time in the same
    write. `Db::stage` stays outside a write: a value streamed a piece at a time inside one, too large to hold in
    memory, waits for a call site. Built: the tree's `Db::put` links a value longer than a cell holds whose put exceeds `Record::OPS` from pages
    it takes as the write's own (the lowest free extent that holds it, or the end of the file), synced and read back
    against its hash, with a failed sync kept for the kernel as a load's is; `Db::append`
    cuts what no record holds into a record's worth each, all or none; `linked` lets a link through on what the write
    took, as a plant; and a write that took any of its own looks at the flag again before its first record.
    `crates/kernel/tests/long.rs` holds it: a value three times a record linked with no lease, its record naming it and
    holding none of it, read by another process and after a replay; what was taken free once the value is taken away,
    put over, rolled back past or given up; a failed sync answered and ignored; the second look; a writer that dies at
    each call of a write that puts one, mended where its record is whole; and appends of three records' worth to a
    value and to a key with none. The door's case puts 68 such values, more than there are leases, in one write. The
    models hold it by a load inside a write (`linking.rs`), whose extent a record names as a link's does, and by a
    value staged inside a write (`staging.rs`), whose lease stands for the write's own space.
  - **What an open says it restored** (hardwood#204, 2026-12-06). `Db::restored` is the commit a recovery in this
    process's open came back to, if it found a write cut short past the journal's tail: the bytes where reading stopped,
    and up to a record's most (1 MiB and its header) past them, are not all zeros. It is nothing for an open that joined
    a session, and for one that found zeros there, as a clean close leaves. Evidence is all it goes by: a loss that left
    no trace in that stretch is not reported, and a number a caller holds is answered durable, lost or not yet by its
    own epoch, as before. For an open after a clean close to find zeros, whatever was written before, the stretch past
    the tail is zeros whenever no write is cut short. Today dead bytes stay past the tail until they are written over
    (design.md, The journal's files), so a recovery followed by a shorter write would leave the end of the longer one
    there to be reported again. So each place the tail goes back zeros what lies past it to the end of what is dead, by
    punching or by writing zeros where a punch is refused: a recovering open that found a write cut short zeros to the
    end of its segment and every segment after it, before it is handed out, and so does a mend that writes over parts
    with no commit or a record that is not whole, since neither knows where what was cut short ends; a writer that goes
    back over its own transaction given up zeros to the furthest byte it wrote. And a session's first write zeros past
    its tail the same way, before its epoch record: an open looks only a record's most past where reading stopped, and a
    power loss can keep a later record of a write it cut while taking the ones before it, so what lies further on, in
    that segment or past a seal in the next, may be what was cut, and the session's records would reach it. Each zeroing
    of a later segment starts past its header, never at its first byte. None of the zeros is synced when it is written,
    the session's included: they reach the disk with the next sync of their segment (the epoch record's sync for the
    record's own segment, and no other), which comes before any record after them is durable, and a process that zeroed
    and has not synced the segment since syncs it as it closes. So a clean close after a recovery that wrote nothing
    else leaves the zeros on the disk, and a power loss after it does not bring the cut back to be reported again; one
    before the close does, as the crash it is. An open that finds nothing cut short writes nothing still;
    `open.syncs-nothing` is said with that exception, which the model holds. `journal.rs` has it: an open says it
    restored only when a crash since the last open cut a write short, or the power took zeros not yet on disk; says so
    whenever every process dying cut one; and says nothing after a clean close, whatever came before it and whether or
    not the power went after. It holds through writers that die and give up, every process dying, one and two power
    losses and a seal, over about 3.6 million states in twelve runs, looking one, two and three positions past where
    reading stops and the whole rest of the segment; while an open is under way nothing but zeros lies further than four
    positions past there, which the runs hold, so every window sees what one of these does. A record written over
    anything but zeros leaves what follows it not zeros there, since it may be shorter. Each zeroing left out breaks it:
    without the open's, an open after a session that only read and a clean close says it again, in eight steps; without
    the mend's, in seven; the give-up's, six; the close's sync, nine, with a second power loss; and without the
    session's, an open after every process died with nothing cut says it restored, in fifteen. Built: `Db::restored` and
    `Hold::restored`; the journal's `cut_past`, `zero_past`, `give_up` and `sync_zeros`, which punch whole blocks and
    write zeros over the rest and where a punch is refused; and `Hold::close`, what the door's close does. A zeroing the
    system refuses is let go, and the open or the write goes on: what it leaves the next open may say it restored, which
    is the trigger the decision names. Writing the code found that the model's clean close syncs the journal whenever
    the newest commit is not the checkpoint's, where the door's took a checkpoint only if its thread wrote: a process
    that recovered another's unsynced commits and only read left them unsynced at its close, and an open after a loss of
    power then said it restored after a clean close. A close that takes no checkpoint now syncs the journal if the
    newest commit is not durable (Decisions). `crates/kernel/tests/restored.rs` holds it over a writer that dies at each
    call of a transaction of several records across seals, one refused at each of its calls to the journal, the mend of
    each, and a mend where the epoch has no place left; with each zeroing and each sync of the close left out, a case of
    it fails. The door's case punches a real file. Once segments grow by preallocated chunks (design.md's Disk full
    row), punching the rest of a segment hands the chunk back, so the zeroing must then keep the allocation: write
    zeros, or zero a range without punching it.
  - **A restore of many trees** (hardwood#204, 2026-12-06). A whole-database restore plants 30 to 60 trees in its one
    commit, growing to 80 to 100, the largest 200 to 300 MB. Leasing as it grows, a load of 300 MB holds 14 leases until
    its plant, and a restore holds every tree's against 64 for every process together: it is refused `NoLease`. This is
    the case Decisions (2026-12-04, a tree built aside) named: a restore's loads run inside the write that plants them,
    which holds the writer lock, and take their extents from the write's own space as a spill does, leasing none. No
    other writer can be given them while the write holds the lock, and once its record is appended replay holds them out
    by the plant's record, as it does a link's. As a load outside a write is, each is synced and read back before the
    plant's record is appended. Then, before the record is appended, the write looks at the poison flag again, and is
    refused if it is set, as raising the durable number looks again after its sync (`commit.rs`, `sync_through`). A
    write looks once, as it begins, and a restore holds its turn for as long as it loads, while another process's sync
    of what it filled runs outside the lock: if that sync fails it may mark the restore's pages clean unwritten, so the
    restore's own sync succeeds without writing them, its read-back verifies from the cache, and its plant would name
    extents holding what was there before. A load outside a write is covered by the look its plant's turn begins with,
    and a value staged inside a write (above) by the same second look as a load. `staging.rs` has it whole, with the
    page cache and the disk apart: a write holds the writer lock from a value's lease to its link, a sync that fails
    meanwhile may mark clean whatever the OS held dirty, the value among it, though the disk does not have it (not what
    a sync that lied left in the device's cache, which the OS already holds clean), the recovery waits for the lock, and
    the value is read back before its link. Without the second look the value is linked, the recovery replays the link,
    and after a power loss it is not there, in ten steps; with it, about four million states in two sizes hold.
    `linking.rs` has another process's sync of what it filled fail while a write held open holds its turn, marking what
    that write filled and has not synced clean: without the second look a restore plants it in nine steps, and a write
    that staged a value inside it links it in ten. A load takes the lowest free extent of at least 256 pages (1 MiB),
    cut to what it asks, and grows the file only when none is free below: a restore of hundreds of MB placed
    smallest-first would fill the free pages of the tail the vacuum is emptying, and one whose asks double, as a lease's
    do, would pass over every smaller hole below with its late asks and grow the file on a database that is not. Its
    extents lie apart in any case, so they need not double: a tree of 300 MB lies in 300 extents at most, 4 KB of its
    plant at 14 bytes each, and a plant within a record holds about 74,000, a tree of 73 GB on a file in holes of 1 MiB.
    Free extents of fewer than 256 pages are left to ordinary writes. It is not held below a ceiling, which a write has
    only while a step is made, since a restore larger than what is free below must grow the file. A mend in a session
    that goes on does not yet: it holds out the dead writer's leases and nothing its record names, since a link's lease
    is there yet (`linking.rs`). So a mend holds out what the record names, as replay does; `linking.rs` holds a link
    with that rule alone, and now a restore: a write held open that loads two values with no lease, each filled and read
    back, and plants both in its one commit, over about 1.9 million states in six sizes with dead writers, deletes,
    commits and leases beside it. Without the rule a dead writer's plant is mended over in nine steps; with a load from
    what the write took, its value is filled over the write's page in two. The rule is now the design's for every
    record, a link's included. A restore holds the writer lock while it loads, so other writes and checkpoints that wait
    wait for it, as the writes would be undone by it; reads go on, and a checkpoint a close takes, which does not wait,
    goes no further. A recovery with processes attached takes the writer lock, so it waits for the restore, which then
    finds the flag and is refused: a restore's extents are spared by the lock, not by an entry. A process that dies
    part-way leaves nothing: what its write took is free by the newest commit, and no entry is left to clear. `Db::load`
    outside a write keeps its leases, at most 20 for 32 GB. Not chosen: more entries, which every take passes over and
    which no bound fits as packs are added; one entry for a load's extents, which lie apart, so the entry would name a
    list in pages every writer reads at each turn; and leases ended into a commit of their own that the plant names,
    which is a commit of space no tree holds, with a rule of its own to clear it after a crash. Built: `Tx::load` and
    `TxLoading` at the door, over the tree's `Db::load_inside`, whose `load_row` and `loaded` take each extent as the
    write's own when what the load has is full (`tree::LOAD_EXTENT`, the space's `take_lowest`, and the end of the
    file); every load's seal now syncs and reads back in the tree, and a sync that fails there is kept for the kernel
    (`Db::sync_failed`), which poisons the session after the write's closure, whatever it answered, and as a write
    unwinds. The extents are given back by an abort, and by the commit for what no plant it makes names; a plant is let
    through by what the write took, each page of it once, and a load sealed in one write and planted by another is
    refused `NotLeased`. A write that loaded looks at the flag again before its first record; one that did not does not,
    since a recovery with processes attached makes its commit with the flag set. A mend holds out what the dead writer's
    record names with the leases before it applies it. `crates/kernel/tests/restores.rs` and the tree's own cases hold
    it: a write that plants three trees, one over several extents, with no lease, read by another process and after a
    replay; what it took and planted none of free after a commit, a rollback past a plant and an abort; a plant once and
    by that write; a failed sync answered, ignored and unwound past; the second look; where the extents are taken; and a
    writer that dies at each call of a write that loads, plants and puts beside it, mended where its record is whole.
    The door's case restores 70 trees, more than there are leases, in one write. What a load holds in memory while it
    loads, at elmdb's figures (2026-12-09; `crates/kernel/tests/restore_sizes.rs`): a hundred trees in one write, the
    longest 104,858 rows in 1,039 leaves, held 286,537 bytes at most, 275 bytes a leaf, against at most 300 written
    before it was read. A load writes each leaf as it fills and keeps what it is to its parent, 128 bytes and the
    shortest key that parts it from the one before, in a list with room for up to twice what it holds; so a tree of 300
    MB, about 75,000 leaves, holds about 10 to 20 MB as it loads, and the write's own trees hold none of it. The load
    copied that list whole to write its branches; it reads it where it lies, so the end of a load holds it once
    (`Load::held` counts it). That nothing is leased is held at the door, every lease taken through the write
    (`crates/hardwood/tests/loads.rs`).
  - **What v3's build on the door found** (elmdb's `master` at 82f2845, 2026-12-07). Five, beside what hardwood#202 and
    #204 hold already.
    - **Whether a commit is durable is answered after an expiry, and stays a read.** `Db::durable` answered a failed
      or recovered session's refusal bare, where every other call of the door mends first, and elmdb read nothing up to
      three times to mend it. elmdb syncs on a worker thread and asks from the JavaScript thread, so asking must not
      sync. Built (2026-12-07): a process a recovery expired attaches again, which writes nothing, and is answered; a
      session that failed is not recovered by asking, a recovery being a sync, and a commit not answered durable is not
      yet either until a wait, which mends, recovers it.
      `whether_a_commit_is_durable_is_answered_after_the_session_failed` holds both.
    - **No commit at all is durable.** `Seq::NONE` is before every commit, and `Hold::durable` took it as a number of
      epoch 0. On a database just made no end is believed, so it answered not yet, and `wait_durable` synced for
      nothing; in a later epoch an end believed by a later epoch said it was lost. Built (2026-12-07): it is answered
      durable before anything is read, in any session. `no_commit_at_all_is_durable` holds it.
    - **A snapshot's number inside the read.** `Snap::seq` is the commit a snapshot is of, which `Db::read` answers
      with only once the closure returns: elmdb's `KvRead::txnid()` and its caches want it inside. Of a unit that has
      written it reads the write, and is the number the write commits as, as `Tx::seq`. Built (2026-12-07).
      `a_snapshot_says_the_commit_it_is_of_inside_the_read` holds it.
    - **An open tells apart what it found.** A file that is not hardwood's, one of a version this kernel does not
      read, and one damaged (a checksum, cut short, another page size), each a variant of the door's `Error` with the
      others of "Errors a caller can tell apart" above, and built with them (2026-12-07). No open makes a database over a file
      that is there: the kernel's make, under the recovery lock, refuses anything but a file of zeros or none, so
      what reaches it is refused as what it is, and nothing is written. The door's open read the whole data file to
      tell whether a header is there; it reads the header's bytes alone (2026-12-07).
    - **The page size of a database an open makes.** `Options::page_size(bytes)`, a power of two from 4 to 64 KiB
      as the format takes (`file::Header::new`), and `Error::PageSize` for another, before the directory is made. A
      database that is there is opened at its own size whatever the option says, as SQLite's `page_size` is, and
      `Db::page_size()` says which: a refusal on a difference would have the caller remember what each database was
      made with, which its file says already. The default stays 4 KiB until track.md's E2 (hardwood#275) reads what
      a larger page buys and decides. Built (2026-12-09): `crates/hardwood/tests/page_size.rs`.
    - **Opens for tests: a feed cap and no sync.** An open takes options, and these are two: the journal kept for
      the feed's cursors no more than so many segments behind its tail (`Hold::set_feed_cap`), and design.md's one
      unsafe mode, `test_no_sync`: a system whose sync returns without writing, durable against a process's death and
      not the power's loss, which stamps the file so that an open without it refuses it. The kernel is not changed but
      for the stamp; the sync is the system's. Stage 5, after the error variants, as both change how the door is
      opened and the stamp is refused by a variant of its own. Built (2026-12-08): `Db::open_with(path, Options)`,
      `Options::feed_cap_segments` and `Options::test_no_sync`. The mode is chosen when a database is made, and an
      open of the other mode is refused both ways, `Error::TestNoSync { file_syncs }`, from the kernel's
      `store::Error::TestNoSync`: the system says whether it syncs (`File::syncs`, hardwood-sys's
      `Directory::without_sync`, the simulator's `Process::without_sync`), `Store::create` writes the header by it,
      and `Hold::open` and `Hold::join` compare it first, under the recovery lock where there is one, before anything
      else of the database is read or written. A file not yet made is answered as before by either.
      `crates/kernel/tests/no_sync.rs` and `crates/hardwood/tests/opens.rs` hold it: the header, a refused open
      changing no file of the database, a no-sync file opened again after its process died, and the cap keeping the
      journal for a cursor or not.
    - **A number a recovery kept is answered by a sync.** Found by elmdb's agent, as apack-state waits on a read-only
      unit's number right after a reopen: after a recovery that found nobody there, `wait_durable` of the newest commit
      kept answered not yet, for good, until something wrote. The number is of the epoch before the session's, answered
      by that epoch's end, and the end is the epoch commit's, which waited for the first write; a sync found the number
      durable already and did nothing. Not yet is the true answer until the epoch commit is synced, since what the
      recovery kept may be in the cache only. Built (2026-12-07): `Hold::sync` begins an epoch that is not begun, one a
      recovery left pending or one whose writer died between its record and its commit, under the writer lock as the
      first write would, and syncs its commit. A close and a checkpoint do not, so a session that only reads appends
      nothing. `epochs.rs` holds that a number held is answered by syncs alone (`durable.answered-by-a-sync`), and finds
      it never answered with the rule removed; `crates/kernel/tests/epochs.rs` holds it after a recovery, from a process
      that joined before any write, and the read-only close. The same check found a number of a history lost whole
      never answered lost: a loss of power right after a database is made takes its first commit, which is not synced,
      and the next epoch commit says where no epoch ended, so no end of the first epoch is ever believed and no later
      one either. Built with it: a number with no end of its epoch believed is lost once the epoch commit of the newest
      commit's epoch is durable, if that epoch is later. Removed, the model finds the number never answered; with the
      durable condition removed, a kept number is answered lost. `a_number_of_a_history_lost_whole_is_lost_once_the_next_epoch_s_commit_is_durable`
      holds it in the kernel.
- **A page a store wrote is read from the file and summed before that store believes it (W26's second part).**
  W26 spared the laying store the pass over a page's structure and nothing else. Left, measured on a desk in the
  reply appended to: the copy out of the file and the sum of each leaf the commit before wrote, 705 samples of
  8,838 that are not a sync, 8%. Sparing them means the store believes a page as written, its bytes kept for the
  read, and no longer that *it is the file that is believed, not what was meant* (`Store::write`): a write that
  the system took and did not store as given would then be read as given until the file is opened again. The
  owner's to decide; nothing is built toward it.
- **A build with checks asserts on content a file can be forged to.** Found by W26's forged page (2026-12-12): a
  write into a leaf whose bytes were changed in the file and brought back to its checksum, well formed or not,
  stops at `a leaf's hash is moved by its changes to what its rows hash to` (`tree/build.rs`), in a store that
  laid the page and in one that did not, so it is older than W26. A build without checks answers. Open: whether
  that assertion becomes a refusal. `crates/checks/tests/laid.rs` writes into the forged page only in a build
  without checks, and says why.
- **A feed reads the whole journal after its cursor each time.** `changes` takes no limit and gives each commit's
  ranges, not its rows, and reads the journal from its head every time it is asked: a consumer taking 500 at a
  time reads all that follows its cursor for each batch. Stage 5, where what a watch and a feed cost is read.
- **An interval stamp moves for every entry of a branch written.** A page written by a commit says so of every
  entry in it, which is more than changed and never less: `changed_since` then says yes for some ranges that did
  not change, which costs a read again. Stage 5, where what a watch costs is read.
- **The tree is held to LMDB on macOS and Linux, and not on Windows.** LMDB is linked where elmdb v2 links it,
  and `tree.matches-lmdb` is held by a check that is compiled only there (`crates/checks/tests/lmdb.rs`). On
  Windows the same operations are held to the reference alone. Stage 5, whose gate is of three systems: LMDB
  built there, or the claim said to be of two.

## Decisions made in this repository

| Decision | Why | What would walk it back |
| --- | --- | --- |
| Durable has one meaning, a power loss survived: no weaker sync level is offered, `F_BARRIERFSYNC` on macOS among them (2026-12-10, by the measurer, to whom the owner gave the decision that day; design.md had it as one that could be offered once measured) | What a consumer lets out once a commit is durable is promised on that word, and a second level is a choice a caller can make wrongly. Measured, it would save 2.6 ms of the wait after a write on an idle system and nothing under load | A reading of a real consumer in which the wait for a sync is felt, or the count of syncs a second is what costs; fewer syncs first, a weaker level after |
| The kernel never runs under elmdb v2. elmdb meets it once, as v3, after v2 has landed (2026-11-30; the first plan put it behind v2's `KvStore` at a stage of its own) | That stage needed an adapter that copied values and transcoded keys, a replacement for v2's durability gate, and reader leases switched off: glue that ships, is deleted one stage later, and bends the door toward an interface made for LMDB. It also tied v2's landing to the kernel's schedule. Alone, the kernel is shaped by what a consumer needs and not by what v2 happens to call | v2 on LMDB proving unshippable for a reason only the kernel removes. Then the question is reopened with that reason named |
| Exemplars stand in for the consumer until v3's design exists | Without v2 running on it, nothing else would use the door before it is finished | None foreseen; v3's design adds to them and does not replace them |
| The journal is the only root. A checkpoint is a record in it, and the data file has no meta (2026-11-30; the first design had two metas) | Five of the first round's eight findings were the order of syncs between two roots going wrong. With one root there is no such order, and nothing recovery depends on is written in place | The previous checkpoint's journal and pages proving too much to hold; then the choice is between that and refusing a database whose newest checkpoint does not verify |
| No large commits. Content is journaled at any size, or staged and linked | A record without operations cannot be replayed, and everything else about it was a rule for living with that | A transaction that edits so much in place that its journal bytes cannot be paid; then it is built aside and swapped in |
| A savepoint is the write's trees as they were, their nodes shared with the write and copied where it changes them. There is no undo log (2026-12-01; the first design had a mark in an undo log over one dirty-page table) | A changed page has no place in the file until its commit, so there is no table of pages to log changes over: there are nodes in memory. Sharing them makes a mark cost what the log would, the nodes changed inside it, with nothing to replay backwards and no way for a change stopped part-way to leave a log half written. The same sharing is what lets a tree be read out of the write without being taken from it | The bounded pool of stage 2 spilling changed nodes to the file, if a spilled node cannot be shared between a mark and the write |
| Where no free extent holds a commit, its values are kept runs of their own first and its other pages then fill the largest extents left in order (2026-12-01; for a few hours each page went into the smallest of the commit's runs with room) | Two findings, one from each side. Filling the commit's runs in order with values among the pages, single pages used up the long runs and every value went to the end of the file: a tree written over and over grew the file by 5 pages with 196 free, at its 221st commit. Putting each page into the smallest run with room cured that and scattered the tree's own pages: the check of `space.commit-in-runs` found six pages of a tree in five places with three extents of two free, two of them untouched (`Drawing::many_trees`, seed 1, step 1743). Counted and placed apart, a value takes the smallest extent that holds it and the tree's pages the fewest runs | A value that is so often longer than any free extent that values going to the end of the file is what grows it |
| What a commit stops using is found when it is made, from the pages its nodes in memory were read from, and nothing is noted as the write goes | A note made as the write goes has to be undone by a mark gone back to and by a change stopped part-way, and each is a place to lose a page or free one twice. Found at the commit, a write that is given up has freed nothing because nothing was written down | A commit whose changed part is so large that walking it twice, once to find what it leaves, is what the commit costs |
| A page that overflows is cut in halves, a page under half full is joined to the one before it, and the end of a tree is filled and left alone (2026-12-01) | A tree written over and over grew without end when each page was filled before the next was begun and nothing was joined: 280 pages at 150 commits, 870 at 600, with the keys all there by 150. Four rules were read on 12,000 keys written over at random for 6,000 commits of 40: halves and joining under a half held 9,600 rows in 260 pages and wrote 45 pages a commit; halves and joining under a quarter, 309 and 46; filling each page, with either, 340 to 430 and 48 to 51. At the end of a tree halves would leave rows put in order in pages half full, 1,563 pages for rows that need 783 | A workload whose rows are put in order somewhere other than the end of a tree, which halves leave half full |
| A slot a writer gave a snapshot has a lease of its own, counted from when it was given (2026-12-01) | The reclaim model, run with commits for ever and asked whether a reader that starts is started: with a given slot expired as soon as a commit put it behind there is a round of 21 steps, fair to both readers and the writer, in which the writer gives the first reader a snapshot, commits, expires that slot, and the reader's swap finds it expired and begins again, for ever, without the reader ever being stopped. The first cure, never expiring a given slot until its reader had seen it, held the model and broke the line before it in the design: a reader stopped between its mark and its swap would hold a snapshot back for ever (found in review). With a lease from when it was given, a reader not stopped for a lease is started, one that is begins again, and nothing is held past a lease. The same run shows what load, store and check again does: a commit inside each try, for ever | A lease so short beside a reader's three steps that readers on a loaded machine begin again often; then the default lease is what moves, not the rule |
| Deleting segments is the checkpointer's last step of a checkpoint, not a step anyone may take when there is something to delete (2026-12-01) | The model of progress first had trimming possible between checkpoints, to whoever got to it. Asked whether the journal's oldest segment is deleted at some time, it answered never: a checkpointer that always notes the next commit first is run fairly and never trims, because trimming is then possible only now and then. As the step after publishing it cannot be passed over, and a death there leaves it to the next checkpoint | A checkpoint so slow to delete segments that it holds up the next one's noting; then deleting is a process of its own with nothing else to do |
| The kernel reaches the lock file's memory by calls, a load, a store, a swap and an add, and never through a reference to atomics (2026-12-01) | A check interleaves two processes only where one of them calls the system, and the races the models found are between a load and a swap of one word. Through a reference the simulated system could not stop a process there, and a dead process could go on writing through what it held. On a real system each call is one atomic operation on a mapped word and costs what the reference would | A reading at stage 5 that shows the call is not free where it matters, a reader starting; then that one path is given the word and a check of its own |
| A process that dies is one whose call into the system does not return; the kernel is never told (2026-12-01) | A death handed back as an error runs the kernel's own handling of errors, which may write shared memory or let a lock go, and a killed process does neither. So in a check each process runs on a thread of the harness, one at a time, and one that is to die is never run again from the call it is stopped in. Where a check drives a process on a thread of its own, which the harness cannot park, each call it makes once stopped changes nothing and is answered as a memory of zeros would answer it, a swap from 0 made: answers that agree with each other, so that a loop of loads and swaps ends (2026-12-05; a swap answered as refused with 0 held kept `poison` and `raise_durable` going round for ever) | None foreseen: it is what a kill is |
| A sequence number of an earlier epoch is answered durable or lost by where its epoch ended, which the epoch's first commit carries into a tree of the kernel's own, and only once that commit is durable; it is never compared with a number of another epoch (2026-12-02) | The model of epochs (`epochs.rs`): a caller holds the number of a commit, a sync fails and loses it, recovery begins a new epoch, a commit is made and synced, and the caller asks: compared with the new durable number, the lost number is before it and is answered durable, in six steps. Review then found the end believed too early: a recovery keeps commits it can read that the system never wrote, so an end believed as soon as recovery appended it answers durable what a later failure or the power takes (seven steps). With the end believed once its epoch commit is durable, it holds. The ends go in a tree in the data file and not the lock file, since the holder is expired by the recovery and may attach again after everyone else has gone, and not the journal alone, which is trimmed. `durable` gains the answer lost | A tree that grows by one entry a session being too much for a database opened and closed very often; then an end is kept only for an epoch a recovery ended, which is every one that can have lost a commit |
| A feed's cursor is registered by the commit that moves it, a row of the kernel's `\0cursors`; a trim keeps the journal from the commit after the oldest, up to a cap; and a read of the feed says when the journal no longer holds every commit after the cursor (2026-12-02) | The model of the feed (`feed.rs`): a read that gives what is left passes commits unseen in six steps, and a trim that keeps only from the newest commit sends a consumer one commit behind to rebuild in four. A cursor written with what was derived makes each commit processed once; registered in the same commit, a trim reads it as the database holds it, never ahead | A consumer that must not be sent back however far behind, which the cap is there to refuse |
| A feed consumer told it is behind rebuilds inside the write that stores its cursor, and the cursor is the commit that write reads from (2026-12-02) | The model of the feed (`feed.rs`) had the rebuild read the newest commit as of the consumer's commit without saying so (found on #133). Rebuilt from the snapshot of the read that told it, with the cursor put at the newest commit as of its write, a commit made between the two is passed unseen, in seven steps | A consumer whose rebuild is too large for one write, which would put its cursor at the commit its snapshot read instead: that holds too, but carries the number from the read to the write, where one rule carries nothing |
| A feed's cursor is moved from where its consumer read it, and to a commit the write's history holds, or the write is given up (2026-12-03; found planting the door's rules, #137) | Nothing in the model lost a commit. With a recovery that loses what is not durable (`feed.rs`), a consumer that read a commit, then lost, stored what it derived from it with its cursor there, in four steps; the kernel did the same, and the door mended the session under it and said nothing. And one that goes on from the cursor it remembers, the one it stored having been lost with what it derived beside it, passes what it derived up to there, in seven. With both rules it holds over about 277,000 states with one loss or two | A feed of durable commits alone, which waits for a sync at every step; then nothing it reads is lost, and a cursor can still be |
| Recovery publishes as durable the later of the checkpoint's commit and the durable number the last record read carries (2026-12-02) | Every record carries the durable number known when it was appended, and that number was published only once a sync had returned, so its commit is on the disk. Published at open, a session that only reads lets out what was durable before the crash without a sync of its own: the journal model reaches a reader letting out past its checkpoint with no sync since recovery, and without the rule cannot. Records carrying it make the journal model's largest runs three times as large (9.7 million states, 4.8 GB), so the runs about other rules carry nothing on every push and the design whole only in the nightly's long job | A sync that returns success and has not written, which is a stated limit already (design.md, a sync that lies) |
| The epoch commit is the first commit after the epoch record is synced, and not the epoch record itself (2026-12-02) | Numbered with its record, it is numbered in an epoch that is not durable: the journal model finds a loss of power taking both, and the next session beginning the same epoch and giving the number to another commit, in eight steps | None foreseen: it is what the epoch record is for |
| An epoch is begun under the writer lock: its record, the record's sync, and its epoch commit; a writer that dies between them leaves the next writer to begin it again before its own write (2026-12-02; design.md had the sync outside the lock) | The record must be on the medium before anything of its epoch is numbered. Synced outside the lock, a second writer finding the epoch begun appends the epoch commit before the first writer's sync has returned. And the mutants of recovery found that a writer dying after the lock file said the epoch was begun left the next writer committing the epoch's first place with its own rows and no end of the epoch before: `epochs.rs`, a writer dying at each of its calls, finds it at call 71 without the fix | Writers contending at a session's start, each waiting one sync it does not need |
| A reader slot is two words of its process's own: the state, with a held number's epoch cut to 30 bits and told again from the newest commit's, and when its lease began, stored before the swap that starts it (2026-12-02) | The model's start needs the state and the number in one word, swapped whole, and a 64-bit number leaves no room for the state: the epoch's top bits are what is given up, since a live reader's epoch is the session's or the one before. A whole epoch in 30 bits would be a limit: a database opened for writing a hundred times a second reaches it in four months. When a lease began is a second word, and stored before the swap so that a writer never times a state by an older lease than its own; the model leaves how a lease is timed out, and allows any reader behind the newest to be expired at any time, which a stale time at worst does | A reader alive across more than 2^30 epochs, which a lease forbids |
| A reader reads through a tree of its own, over a descriptor of the data file of its own, following the root word's commit held to its root page's own checksum (2026-12-02) | Followed in the writer's tree, a commit had without its space is one the next write takes as followed, and builds on a space it never loaded. Its own tree shares nothing with a write of the same process | A reader's pages are not shared with its process's writer or other readers: stage 5, where reads are measured |
| Recovery with processes attached is asked for: a process told the session is poisoned calls `Hold::recover`, and an opener that joins a poisoned session recovers it before it is handed out (2026-12-02) | design.md has the process that finds the flag recover. Recovering inside whatever call found it would have a read take the recovery lock and the writer lock and replay the journal, and a read is to be a mark, a load and a swap. Asked for, the door (K10) decides when; an opener recovers since it holds the recovery lock already, and is otherwise handed a session it cannot use | A caller that never asks, leaving a poisoned session for ever; then the door recovers on the first call that is told |
| A write whose nodes in memory pass a bound spills them all, written as a commit writes them and held as pages; the pages it spilled that its trees no longer reach are free at once when it commits, gives up or goes back to a mark (2026-12-02; design.md said only that a large transaction spills as a whole) | Freed by the ordinary rule, a spilled page the write changed again would wait in the queue for a commit no reader holds, and one under a tree the write dropped would never be found: the commit finds what it stops using by walking the commit before, which never had them. A page of the commit before under a spilled page is still used, and the commit's walk goes through spilled pages to see it, or it would free a page in use | A bound measured to cost more in spills than it saves in memory: stage 5 |
| A tree made by the first thing put into it is recorded as made, before the put (2026-12-02; found by the first run of tracked reads against commits) | A record that said only the put said nothing of the catalog, and a listing of the trees, which the commit changed, recorded a range no dirty range met: the model has a tree made only by a make. Recorded as made, the record says what happened, and replay makes it as before | None foreseen |
| Every read records its tree's name in the catalog, and a swap dirties both names (2026-12-02; found by the simulation of tracked reads, #134) | A read of no keys, a sum of an empty range or a scan of none, recorded nothing, and its answer is of the tree being there and of its layout, which a make or a swap changes. The model had no read of no keys; with one it breaks without the rule, and with the rule a rename and a drop meet a read by the name as well as by the tree | None foreseen |
| A range delete that cuts whole pages out moves the interval of the entry their keys fall to, though its page is not written (2026-12-02; found by the simulation of the stamps, #134) | design.md had the interval move whenever an entry's keys change, and the code moved it only with a page it wrote: a cut of whole leaves left their keys to a neighbour whose interval was old, and `changed_since` said no for a range among them. An exhaustive cut at every start and length finds it, and drawn ranges did not. A cut that empties a leaf it could not take whole, its range starting past a shortened separator, leaves the leaf to be dropped as the branch is written: there too the entry its keys fall to has its interval moved. And an entry whose interval moved is one unit, its children not asked | None foreseen |
| The door recovers a poisoned session and attaches an expired process again by itself, and only before the caller's closure has run (2026-12-02) | A step must not choose what to do about a failed sync, and the kernel refuses both before anything of the write is done, so making the call again does nothing twice. After the closure has run, an error is the caller's | A caller that has to know that its session was recovered, for a reason a durable answer of Lost does not give |
| A door database is one thread's, and the registry shares it within that thread (2026-12-02; design.md said a second open from a worker thread just works) | The kernel's tree shares nodes by `Rc`, which is not `Send`; a database shared across threads needs that changed or a thread that owns the hold, and nothing at stage 2 uses two threads | The code index's worker thread, which design.md names: stage 5 |
| A process's own file is given its name only once its lock is held, and the lock is still taken last (2026-12-02; found by review of the real system) | Made under its name and locked later, it was there unlocked while its process started, and an opener that asked in that moment took it for a gone process's and deleted it: the starter then failed, or on the simulator joined unseen, its reader slots nowhere. Holding the lock from the start instead would break opening, since two openers would each find the other and neither recover. So the file waits under a name nobody lists, locked from when it is made, and is linked to its own as its lock is taken. A file under that name whose lock another opener can take is a dead starter's: that opener removes it while holding the lock, and a starter that locks after finds the name no longer its file's and draws again | None foreseen |
| What a write has in memory is counted by what its leaves hold, not by how many nodes there are (2026-12-03; found writing a test of a panic in a write) | A leaf is not cut into pages until it is written, so a write into one tree had one node however much was put: 40 MB put in one write never spilled, against a bound of 16 MiB. The tests of spilling set the bound to 0, which any node passes. Counting is a walk of every row, so it waits for an eighth of the bound to be brought in: a million small rows in order take no longer than before. It had also been every 64th operation, between two of which values near the most a record holds bring four times the bound. Counted leaf by leaf in whole pages, scattered rows passed the bound by more than was brought in (4,842 pages of 4,096): it is of bytes | A leaf cut in memory as it grows, as a page is; then a node is a page again |
| A making writes the data file's header last, after the journal's first segment, under the recovery lock, and makes nothing where a header is (2026-12-02; found by the kill probe) | Header first, a maker killed before its journal left a database whose data file said made and that no open could read, which a person had to clear. Header last, a file with one always has its journal, and one without is made again over what a dead maker left. A second maker waits on the lock and, finding a header, leaves the first's journal alone | None foreseen |
| A journal record is at most 1 MiB, and an operation is never cut between two records (2026-12-02) | A record's length is read before the checksum that covers it, so the length a torn record states is believed up to the most a record can be, and a bound of 4 GiB would have a reader take any four bytes as a reason to read that far. A writer fills a buffer of that size, and a segment is left at most that much short of full. An operation whole in one record is replayed from that record alone; a put cut between records would need a second kind of operation, a part of a value, which staging already is | A value just over a record that is so common that staging it costs more than journaling it would; then the bound moves, since nothing outside `format::journal` names it |
| A commit's free space (free extents, what waits, subtrees not yet read, how far pages are given out) is written whole after its trees, in a run of pages named with its roots, and a writer in any process loads it from the commit it builds on (2026-12-02; stage 1 kept it in one process's memory and owed it to the checkpoint) | With a writer lock any process can take, a writer must know what the commits of other processes took and freed: kept in memory, a second process's writer gives out pages the first's commits use. Written whole after the trees, its own pages are taken last from free space sized for the space as it is then, and taking them never makes it need more, so there is no fixed point to reach, which a free-space tree written in the same commit would have. At the end of the file instead, it grew the file by its size every commit, 4,023 pages after 4,000 commits of a tree that needs 1,024 (`a_tree_written_over_and_over_stays_the_size_it_was`) | A file whose space is so broken up that writing it whole is what a commit costs; then it is written in parts, as a tree is (Owed) |
| What a commit says of the space is a chain of pages each a change, begun again with the whole once its changes are as many pages as the whole was; its pages are taken one at a time from the smallest free extents (2026-12-08; reopens the row above, which stage 1 owed to stage 5's reading of what a commit costs; the model is `space_log.rs`) | Written whole in one run, the space of a file broken into 19,000 free extents was 150 pages at every commit, a one-flush reply's among them, and no run that long was free for 825 of 3,800 commits in the fifth-scale run of steps and replies: each went to the end of the file, 540 MB, while a gigabyte lay free, and the data file came to 1.55 GB where LMDB's was 345 MB. A chain writes what a commit changed, one page or a few, and needs no run. Every commit writes a page, so a follower one commit behind reads one; a follower stops only at a page of exactly the commit it has, since a recovery may have gone back past it (the model breaks in 5 steps without that); and the chain before waits under the commit that begins it again, since a checkpoint may name it (6 steps without that) | A chain read from nothing is up to twice the whole, at an open or a recovery, against once; the whole is written by one commit in as many as it has pages. The format's version is 7, and a file of 6 is refused as another version |
| A commit's change of the space is what the space kept as it changed, a refused commit goes back by what undoes each change, and what waits is counted as it comes and goes (2026-12-08) | Found by comparing the space whole with what the commit before said, twice a commit as its own pages are taken, the change was 1.3 ms of the door's 3.9 ms step at fifth scale (10,700 free and 14,400 waiting extents), and the copy a commit took to go back by and the sums of what waits 0.3 ms more | Two copies of the free extents in memory, one as they are given out and one as a commit says them; and a refused commit's undoing is as long as what it did. A build that checks itself compares, copies and counts at every commit as before, to hold the kept ones to them |
| A commit's pages are counted from where its leaves and branches are cut and what of them lies in pages of its own, not by building them (2026-12-08) | Counted by building every changed page as writing does, laying it out, hashing its rows, sealing and summing it, and dropping it, building the cells, lifting the rows, laying out, sealing and summing again were about 0.35 ms of the door's 3.9 ms step at fifth scale; the search for the cuts, about 0.25 ms more, is in both passes until it is made linear. Keeping what counting built to write it is not sound for every leaf: one that names a page of its own holds a number placed only when it is written | The cuts are found twice, once to count and once to write. A build that checks itself builds every page to count it as before, at every commit, and holds the two counts equal. That count only looks: the store is kept quiet while it is made, so it asks the system for nothing and moves nothing kept, and a commit it would need the file for is not compared, which with the pages a database keeps is none in a test's drive of 120 |
| A commit's pages are written a run at a time, each run in one `File::write` of a buffer they are laid out in, once the build is done; a page is summed once, as it is sealed; and where a leaf or a branch is cut is found in one pass (2026-12-09) | A call a page was 98 µs of the door's step at fifth scale, where a call a run is about half; summing a sealed page again was 61 µs; and the search for a cut summed every run anew as it grew, about a thousand sizes for a leaf of 44 rows, 140 µs. A write of several buffers at one place (`pwritev`) asks nothing new of `File`, but Windows' gathered write wants unbuffered, page-aligned I/O, so there it would stay a call a page: one buffer a run is the same on every system. A build places a leaf, then its parent once its children are, so a run fills in the order of the build and not of the file, and the pages are kept until the build ends; a commit keeps no more than a write's bound lets it hold. A build that checks itself holds the cuts to the old search at every leaf and branch, and each page's sum to what summing it again finds; a check writes the same commits a page at a time and a run at a time and holds, at every commit, the files equal and the writes apart by exactly the pages less the runs | The pages of a commit in memory until it is written, beside the pages it built them from. A commit so large that its pages are more than a write may keep is written by its spills first, as now |
| A leaf a write changes is held as its page's bytes and changed where it lies, a put, a put over and a delete each leaving the bytes the writer lays for the cells it then has; past a page it is a run of buffers the commit cuts as one leaf; a value with no place yet and a long key's rest are held beside it, the rest left where it lies while the prefix stands; its hash carried and moved by each change; and its keys searched where they lie by the one search a read of a page makes (2026-12-10, W5, its design note first) | `Db::load` turned every page a write changed into rows, a vector a key and a vector a value, and dropped them at the commit: about 45 µs from load to written for a leaf of 51 rows that one was put into, where a put into a copy of the page is about 1.4. A run of buffers keeps a put to at most a page moved, where one buffer of the run's length would move all of it at each put. The path of rows stays, as the oracle (`Db::write_by_rows`): in a build with checks every leaf a commit writes is laid again from its rows and compared, and a whole run made both ways comes to the same file at every commit where no long key is in play and to the same trees where one is. A leaf the format reads but the writer would not have laid, and a row no leaf holds, go as rows | A leaf held past a page in memory until the commit, as a leaf of rows was. Its scan, count and rank turn it into rows still, which R8 takes away |
| The catalog's root page and height are one word of the lock file, stored before the committed number; a reader loads it once its slot holds a number and reads the commit that root is stamped with (2026-12-02; the design said only that a commit publishes its roots) | A commit's roots are several words and a reader reads them without the writer lock, so read as they were published they could be half of two commits. One word cannot be torn. The model of reclamation, with a reader's load of the root and a commit's two stores as steps of their own (`reclaim.rs`): the root loaded after holding reads a commit never older than what has been let go, and holds over every run, liveness included. The root stored after the number breaks it in 17 steps, a reader holding the new number and reading the old root; the root loaded with the number breaks it in 17, a reader given a later snapshot than the one it reads. A seqlock over several words would hold too, and brings back the loop the start was designed out of | A reader that needs more of the root than its page and height before it reads the page, which nothing does: the page carries its own checksum and stamp |
| A commit's dirty ranges hold the whole of any tree it drops, names again or swaps, and the names it makes, drops or renames in the catalog; a read of a tree that is not there records what it asked of that name, and a listing of the trees records the names it lists (2026-12-02; the design listed the full range of a range delete, a drop or a root swap; a tree made was held whole until the row below) | The model of tracked reads (`tracked.rs`): a read of a tree that is not there, then a commit that makes it, and the read answers an empty tree where it answered none, with no range dirty, in two steps: a tree made holds nothing and writes no key. A tree named into a name read is missed the same way. With both dirty whole, every way the model was run holds, and each rule of what a call records (a missing key, a seek's gap, a seek's end, a summary's range) is shown needed by a run without it. The full range of a range delete and of a swap is not needed for the claim, since the trees they touch are there before and after; it is listed because the keys it stands for are as many as the trees hold. A listing of the trees, which review found the model without, is missed in two steps by a tree made where it found none, both when the listing records only the names it found and when a make says nothing of its name; with both rules it holds, and a put leaves it alone | None foreseen: a make or a rename is rare, and a watch on a name that is not there is what it invalidates |
| A tree made is told by its name in the catalog and the keys put into it, not as the whole tree (2026-12-02; reopened by #137's feed exemplar) | Told whole, the first commit into a tree told a consumer 'the whole tree', and not which keys were new: an append-only consumer copes by keeping the highest key it counted, and one whose keys do not come in order cannot. The model of tracked reads holds without the whole tree (`a_tree_made_is_told_by_its_name_and_the_keys_put_into_it`, two trees and two commits, and one tree and three), since every read records its tree's name, and a tree not there is read as its name alone. Without reads recording their tree the whole tree is not enough either (`without_reads_recording_their_tree_the_whole_of_a_tree_made_misses_too`), so it was never what held the claim | A read of a tree that is not there that records something other than its name |
| The writer's words in the lock file are kept twice and a commit is published by switching which is in use, in the in-progress word; the root word and the committed number are stored after the switch, and a writer that finds the word set stores them again first (2026-12-02; the design published the roots and cleared the word, and said a dead writer published no roots) | With the root in a word of its own (the decision that the catalog's root page and height are one word), "a dead writer published no roots" is so only if that word is never stored for a commit whose writer may die unpublished. The model of publishing (`publish.rs`): a root stored before the switch, the writer dead, the next writer replaying the commit into the dead writer's place while a reader reads it, in 14 steps; one copy written in place left torn by a death in 6; a writer that does not store the words again leaving them stale, in 9. With all three it holds over 918,074 states, with a dead writer's commit replayed, its place written over, a writer dying switched and a reader loading the root while a writer mends all reached | None foreseen: it is two copies of fourteen words. Review found one more reader of them, the checkpointer, which notes its commit's words under the writer lock as a writer does |
| A reading of the journal from its head holds its first commit as whole only if it read the end of a transaction before it (2026-12-02; found in review of #132's `changes`) | A trim deletes whole segments, and a transaction of several records may leave a segment between any two: the journal then begins inside it. `changes` took the first commit it read as whole and answered it with the ranges of the records left, so a watch on what its first records changed stayed fresh (`a_journal_that_begins_inside_a_commit_does_not_hold_that_commit`: a commit whose first part put into `early`, two checkpoints, and `changes` answered it as not changing `early`). Answered as not there, the watch asks the stamps | A segment header that names where its first transaction began, which would let the first commit be read whole from an earlier segment's place; nothing reads that far back |
| Pages a reader holds are not counted against the bound that forces a checkpoint (2026-12-02; found in the door's checkpoints, #137) | The bound is there for what a checkpoint would give back, and one gives back nothing a reader holds. Counted, a reader held over a large delete had every write after it take a checkpoint, and so sync the data file, for as long as it read: 30 of 30. Not counted, the delete is due none while the reader reads and two once it is gone, since what is freed waits for the checkpoint before the newest (`what_passed_the_bound_is_due_two_checkpoints_and_what_a_reader_holds_none`) | A checkpoint that gives back what a reader holds |
| A write that unwinds lets go of the writer lock and of what it did; the in-progress word is left for the next writer to mend, and the process that unwound loads the space again (2026-12-03; found in review of #137) | Nothing let go: a panic in a caller's code, caught, left the lock held until the process ended, its next write panicking in the system's lock and every other process's writer waiting. Aborting the write is not enough, since the panic may be the kernel's own with the space half changed. The data file's and the journal's descriptors are kept, since a new one is not told of a failed sync and cannot vouch for this process's records | None foreseen |
| A close does not wait for the writer lock, and a forced checkpoint's failure is kept to be asked for (2026-12-03; decided in review of #137) | A destructor that waits hangs with whichever process hangs in a write. A checkpoint given up at any of its locks is one whose checkpointer died there (`a_checkpoint_given_up_at_any_step_leaves_every_write_made`). The commit that forced a checkpoint is made whatever it answers, and a failure that does not poison was told to nobody, the journal growing until a write failed | A close that must leave nothing to replay: then a call of its own, which waits |
| What a commit stops using is freed by a later commit, as it begins, and never by the commit itself (2026-12-02; stage 1 freed it as the commit was made, when nothing was held) | One process making commits all at once could free what a commit stopped using as it made it. With a commit point and other processes it cannot: until the commit is published the commit before it is the newest, read by every reader and built on by every other writer, and the writer may die first. A writer that died at each of its 76 calls (`kernel/tests/commit.rs`) found it: a commit wrote its space over a page of the commit before, freed by itself, and died before publishing, and the next writer read that page as the newest commit's and found it damaged. A page waits one commit more, which a tree written over and over does not show in its size | None foreseen |
| A sync publishes only what its process vouches for, and a process that cannot vouch for where the durable number stops appends the stretch again (2026-12-02; the design said a commit is acknowledged by its own process's sync or one opened before its record, and nothing of a stretch nobody living opened before) | A failed write-back is told to the descriptors open when it was written and to none opened after, which is the system's contract. A process that opened the journal after a record was written is told nothing of it, so its successful sync says nothing of that record. The model of it (`vouch.rs`): with processes that open, append, sync and die, a sync that publishes what it noted acknowledges a lost record in six steps; vouching alone leaves a stretch whose writer died and never synced it never durable, round and round after nine steps; with the stretch appended again it holds (1,747,030 states) and every record becomes durable on every fair run (386,254 states) | A system that tells a later opener of a failure nobody has been told, which Linux does for an unseen error; then a late opener vouches more, and the rule still holds |
| A journal found without a lock begins after the last segment of its run that is gone when opened (2026-12-02; found in review of `changes`, #132) | A process joining lists the segments and then opens each, and another's checkpoint may trim between the two. The open answered `Missing` and the join was refused: `a_process_joins_while_another_trims_the_journal`, a process joining again and again while another commits and checkpoints, refused on seed 0. A trim deletes every segment below a point, so one gone means every one before it is trimmed too. Kept open instead, those before would be read as the journal's head and the reading would stop at the gap: the same test's reading falls short of what was published, on seed 6 | A trim that a finder of the journal holds off, through a lock both take |
| A process that finds nothing left of the segments it listed lists them again, eight times at most (2026-12-03; found bringing #132 over #141) | #141 had it that the newest is never trimmed, which is so of the newest there is and not of a listing's: a join stalled while another process made and checkpointed as many segments more was refused, `Missing` (`a_join_stalled_while_every_segment_it_listed_is_deleted_is_not_refused`). A process stalled so at every listing is refused in the end, and does not list for ever | A trim that a finder of the journal holds off, through a lock both take |
| A writer looks at the readers once for each commit, and not once for each turn at the lock (2026-12-03; found by the simulations of gate 2, and by sweeping them) | A process whose first act was to mend a dead writer's commit made it before it had looked, holding nothing back: it took pages of what was being read and of the newest checkpoint, and after a loss of power the open answered `NoCheckpoint` (`a_mend_takes_no_page_of_the_checkpoints`). A session's first write makes its epoch's commit and its own under one look: with no checkpoint taken, a reader that started between them read a page given out again, nothing having died (`readers_read_whole_what_they_read_while_an_epoch_is_begun`, a reader started at each call). A look moved before the mend and not made again after it does the same; and one made before the dead writer's root is stored gives a pending reader a number newer than the root it then loads | None foreseen |
| A reading of the journal opens a segment made since the journal was found, and ends at one that is not there (2026-12-03; found by the simulations of gate 2) | A process attached before the segments were made stopped at the first of them: its sync was refused as unreadable and poisoned the session for nothing, and it took a dead writer's whole commit, lying in them, for nothing, and wrote over it (`a_process_mends_a_commit_in_segments_made_after_it_attached`) | None foreseen |
| A process that mends a dead writer's commit vouches for nothing in a segment it opens as it does (2026-12-03; found by the simulations of gate 2, in the row before this) | A segment opened in mending was taken as opened after the newest commit of this process's last turn, so it vouched for what was written there since: a failed write-back of it was told to nobody living, and its sync answered a commit durable that a loss of power took (`what_a_process_mends_in_segments_it_opens_it_does_not_vouch_for`) | None foreseen |
| A sync begins a session's epoch that no write has begun, and a close or a checkpoint does not (2026-12-07; elmdb's agent found `wait_durable` after a reopen answering not yet for good) | A number of the epoch before is answered only by the epoch commit's end, once it is durable. Left to the first write, a caller holding the newest commit a recovery kept, which reads and asks of a number it did not make, waits for as long as nothing is written: the epochs model, fair to syncs and to no writer, ends with the number held and unanswered. Beginning the epoch at recovery was the other way, and would have every open after a crash append and sync, read-only ones included. The answer stays the epoch commit's, so a caller is told by `durable` and needs no rule of its own | An open that only asks for syncs being slowed at a session's start by the epoch's sync; that is the sync it asked for |
| A number with no end of its epoch believed is lost once the epoch commit of a later epoch, the newest commit's, is durable, whether or not that commit says where an epoch ended (2026-12-07; found by the epochs model's check that a number held is answered) | An epoch commit after a history lost whole says where no epoch ended, so the epochs tree holds no row of it, and a number of the lost history was answered by no end and by no later row: not yet, for good. The newest commit's epoch commit, durable, has every commit before it in the history durable too, so an epoch in that history has its end believed, and one with none is not in it. Without the durable condition the model answers a kept number lost | None foreseen |
| Until the session's epoch is begun, the one to begin is its epoch, for every process of it (2026-12-03; found by the simulations of gate 2) | A process that joined then took the 1 it was opened with, and answered a lost commit of an epoch since by the durable number, which is of another epoch: `Durable` | None foreseen |
| A process that opens a session being recovered joins it as it is once that is done, and a writer answers what it could not read as what became of its session (2026-12-03; found by the simulations of gate 2) | An opener that waited while another recovered was told it had expired, having just come; and a writer that read a page the system gave up on answered `Damaged`, the flag set | None foreseen |
| A checkpointer writes again what it does not vouch for of the data file, under the writer lock, before it syncs (2026-12-03; found by the simulations of gate 2; the design had vouching for the journal alone) | A process wrote pages and died before it synced them; the system failed to write them back and told nobody living; one that had opened the file since took checkpoints, each sync of it told nothing, until the journal that had the pages was trimmed and the checkpoint kept before the newest rested on them too: commits answered durable were gone. The model (`pages.rs`): a checkpointer that writes nothing again covers a page that is not on the medium in eight steps; one that does not verify what it writes again in nine; one that vouches for a commit in progress as it opened in eight; and one that writes again outside the lock writes over a newer page. With all four rules it holds over about three million states | A system that tells a failed write-back to a descriptor opened after it, as Linux does of one nobody has been told of: then the cost is for a case that does not come |
| A lease is an entry that blocks and no more; it is cleared, if its owner is gone, by a writer that has mended; it ends once its link is published; and what a commit passes over as it takes space past the end it says is free (2026-12-03; stage 4's first model) | `staging` has what a recovery makes of staged extents and not a writer that dies in a session that goes on. `linking.rs`, over about two million states: cleared before the dead writer's link is mended, the link is mended over the extent it names, in eight steps; ended before its link is published, the same, in seven, unless mending keeps what the record names; passed over and not said to be free, an extent past the end is lost for good, in four. With the lease still there, mending needs no rule of its own | Entries that fill up: then who is gone is asked at each lease, or the table grows |
| Space is given back through a lease for a hole, and under the writer lock, no lower than what is leased, for the end of the file; and the file grows under the writer lock alone (2026-12-03; stage 4's second model) | None of it is part of a commit, so what is given back may not be free by then (`giving.rs`): a hole punched with no lease is a commit's page in six steps, what waits is read yet in four, the file cut outside the lock loses what was put past it, and cut under a lease loses what is filled in three. `Handle::grow` reads the length and sets it, which is sound only while nothing grows the file outside the lock, as nothing does yet: a fill that did cuts off a commit's page in four | A system call that grows a file and never shortens it, on all three systems |
| A checkpoint gives back what is free once it is published, where 256 pages lie together, and one that does not wait punches nothing (2026-12-04; the code of stage 4's second model) | A checkpoint is where pages come to be free in bulk, and giving back after it is published changes nothing the checkpoint says. Fewer than 256 pages, about 1 MiB, are left: a cut a file grows back over is a grow and a cut for nothing, and a hole that small is soon written into. The file now grows on a take, a write and a lease, under the lock, and never on following a commit: a follower outside the lock that grew it could set it shorter than another had just grown it. Each turn under the lock takes the file's length first, since another may have cut it. The checkpoint a close takes never waits (row of 2026-12-03), and a hole's lease is ended under the lock, so it cuts and does not punch. A session found ended as it gives back is answered as ended, though the checkpoint is published: the next call would be told the same | A checkpoint whose giving back costs more than it gives, read in stage 5: then what was punched is remembered until it is given out again |
| A write held open leases from what is free and not from what it has taken, and ends its lease when it is given up (2026-12-06; stage 5's first model; superseded the same day: no write leases, and a value too long for a record put inside one is written into pages of the write's own, below) | The door stages a value longer than a record inside a unit held across calls, so it leases under the writer lock its own write holds (hardwood#204). `linking.rs` now has a write held open, which takes its page, leases, fills, links in its own commit, or is given up while it is open or refused as its commit places its pages, before anything is appended; over about 3.6 million states in seven sizes beside the dead writers, deletes and ordinary commits of the rows above, and 17.0 million for two such writes and a commit with three values in the nightly's long job: a lease from what the write took is filled over the write's page in three steps, which the commit then reaches as a value, in seven; a write given up with its lease left leaves an entry a live process owns for nothing, in three, which no other writer clears. The end of the lease is published with the link, as any lease's is, and needs no rule of its own | Nothing built leases inside a write. A value streamed inside a write, too large to hold in memory, is the trigger the row below names: if it leases, `linking.rs`'s runs of a write held open that leases are what it is held to, and a write that leases more than one value passes over what each lease took, as the commit does |
| An open says what it restored by what it found past the journal's tail, and the stretch past the tail is zeros wherever no write is cut short (2026-12-06; elmdb's ask on hardwood#204) | elmdb answers an open after a crash with the commit it came back to, and must not say so after a clean close, nor after a recovery and a shorter write. The journal tells a write cut short only by bytes past where reading stops, and leaves dead bytes there until they are written over, so a shorter write left the end of a longer one to be found again. Zeroing what lies past the tail at each place the tail goes back, and at a session's first write, makes nonzero bytes there mean a write cut short: an open looks only a record's most past where reading stopped, and a power loss can keep what lies further on, which the session's records would reach (`journal.rs` found it, in fifteen steps). A trace is all it can go by: a loss of whole records that left zeros is not seen, and the epoch answers a number a caller holds. A lock-file note of what was reported was weighed and not taken: it changes the lock file's layout and is lost with the power, where the zeros are synced with what follows them | A system whose punch and write of zeros are both refused on the journal; then the stretch is named in a record instead |
| A close that takes no checkpoint syncs the journal if the newest commit is not durable (2026-12-06; the code of `Db::restored`) | The journal model's clean close syncs it whenever the newest commit is not the checkpoint's, and its property that an open after a clean close says nothing rests on that. The door took a checkpoint only at the close of a thread that wrote, so a process that recovered a dead writer's unsynced commits and only read left them unsynced: a loss of power after its close took them, and the next open said it restored (`restored.rs`, with the close's sync left out). A sync and not a checkpoint, since a checkpoint writes the data file, which a process that only read has no reason to; and only if the newest commit is not durable, so a close in a session whose writers sync costs nothing | A close whose sync is measured to cost what a reader cannot pay; then only the last process to close syncs, which the lock file would have to count |
| A value too long for a record, put inside a write, is written into pages of the write's own and linked, leasing nothing (2026-12-06; found building long values inside a write) | The plan was a lease taken while the write is open. A write that puts as many such values as there are lease entries would be refused `NoLease`, for the reason a restore's loads lease nothing; and the door's write is a closure given the tree alone, which does not reach the lock file. The write's own pages are what a load inside a write takes, held out by replay and a mend by the record that names them, given back by an abort and by the commit, and spared from other writers by the lock; `staging.rs` has the lease stand for the write's own space | A value streamed inside a write, too large to hold in memory: then a staged value of the write's own, filled a piece at a time |
| A restore's loads run inside the write that plants them and lease nothing, and the poison flag is looked at again before its record; a mend holds out what a record names, as replay does (2026-12-06; elmdb's restore sizes on hardwood#204) | The case the row of 2026-12-04 named: 80 to 100 trees, the largest 300 MB at 14 leases, against 64 entries for every process. Inside the write the extents are the write's, as a spill's pages are; replay holds them out by the plant's record; and a mend, which relied on the lease, holds out what the record names, which `linking.rs` shows is enough alone. Other writes wait for the restore, which would undo them. Its loads are synced and read back and the poison flag looked at again before its record is appended, since another process's failed sync may have left their pages clean unwritten while the restore held its turn (found in review) | A restore that must let writes through while it loads; then leases with a table that grows, or loads planted in commits of their own |
| A fold takes out of the delta only what is as it folded it; what is read of one index is installed in no other, an index being known by the commit that made it; a merge compares the segments it merged and keeps that an entity is gone unless the oldest is in it; a build catches up in the commit that installs it (2026-12-03; stage 4's third model) | The design had the watermark alone. By the model (`folding.rs`, about 870,000 states, each rule removed): a fold that takes out what was written since loses it in four steps; one installed in an index built since brings an older word back in six, its watermark the one it read; two merges with a segment in common bring one back in thirteen; a merge that forgets a deletion in eleven. This is index trees as they are kept; across a recovery each install is a commit, whole or not | None foreseen |
| A running backup is a read whose slot is kept, and not a retained root (2026-12-04; the last of what stage 4 asked of the models) | The design had it take a durable pin. One whose process dies holds the file's space until somebody finds it, which is the reason a staged value's extents are leased and not reserved. A kept slot is a reader that is never expired, which `reclaim.rs` has among its runs (a reader behind may be expired at any time, or never), and goes with its process's lock, as `readers` has every slot do. It is marked by the word every slot has for when its lease began, set to the end of time (`readers::KEPT`), so the slot's layout is as it was; a writer that gives a pending slot stores when it gave by a swap from the time it read, and never over the mark, since a slot read pending may be held, or ended and kept, by the time it stores (found in review: a load then a store let a kept reader's swap go between, and the backup was expired); a kept slot given its snapshot never runs out, its reader being in its start. Through the door it is `Db::read_kept`. A named snapshot, if one is ever built, is still a retained root and still in that model | A backup that must go on across a crash of its process |
| A staged value's sync that fails ends the session, as any sync of the data file does (2026-12-03) | It is told to the filler's descriptor once, which is the one its process takes checkpoints through: the next checkpoint would be told nothing of a page it rests on | A descriptor of its own for each fill, which does not help the pages of others it was told of |
| An epoch record says which checkpoint its session stands on, and a checkpoint record before it that is newer is none; every checkpoint that counts is tried, all but the newest walked whole, and then the empty database if the journal is whole; a recovery that falls back stands on what it took, with none before it; and what is held before a checkpoint is said, by its record and by the epoch record (2026-12-03; the reviewer's question of #150; the design had the newest two records, whatever became of them; eight bytes more in a checkpoint's record, sixteen in an epoch's) | A checkpoint whose record was refused its sync, its session recovered, was one of the two an open tried: with the published one's sync a lie, a database with a good checkpoint and its whole journal after it answered `NoCheckpoint` (`tests/hidden.rs`; a reader that held pages back in the first run makes the replay lay them out elsewhere). The model (`stands.rs`): believed with its pages another's in seven steps; with no failed sync at all, a checkpointer that died before publishing hides the empty database in nine. After a fall back the one that failed was kept as the newest, which a recovery with processes attached could then take, against the design's own rule. What is before the newest was first looked for among the records: #150's session, run on it, stood on one that nothing held. With every rule it holds over about 23 million states, the nightly's long job among them, and each of the ten removed breaks it | None foreseen |
| With no checkpoint published, the commit the first is being taken of is held from when it is noted (2026-12-03; found by a plant that survived) | Nothing is held before there is a checkpoint, so commits made between the note and the publishing were given its pages: it was published as a tree that does not verify, and the journal trimmed to it by the next (`the_first_checkpoint_s_pages_are_held_as_it_is_taken`, at the first call after the note) | None foreseen |
| The format's version is 2 with the records above, and the lock file's layout 2; every change of a layout changes its version from here on (2026-12-03; the reviewer, of #160) | A journal of before reads as ending at its first epoch record, which is too short, so an open would go on from there and write over the rest. The format crate says a change comes with a change of `VERSION`; this one had come without | None foreseen |
| An open that finds the highest segment with no whole header looks for a record past it before it reads the header again (2026-12-09; found by a schedule of `checkpoint.rs` at W3's head, one seed in 200) | It read the header, found none, and then looked for a record: a process that made the segment between the two calls wrote its header and its first record, and the open called the segment damaged, refusing a journal that was whole. A making writes its header before any record, so a record seen before the header is read again means the header is there; the rule of the row below is kept (`a_segment_made_between_an_opens_two_reads_of_it_is_read_as_made`). The model reads a segment in one step, so the race is below what it holds | One read more of a header, only where the highest has none |
| What is there and is not a database not yet made is not made over, and a highest segment with a record and no whole header is damage (2026-12-03; found in changing the version) | An open of a data file whose header did not read, of another version or with one byte wrong, went on to make a database: the data file was refused, and only after segment 0's header was written over with a new database's, so the journal was another database's from then on. A data file that was gone or read as zeros did the same. And a highest segment whose header was damaged was passed over as one whose making was cut short, with every commit in it (`what_is_there_is_not_made_over`, `a_journal_whose_segments_are_not_its_own_or_not_whole_is_refused`) | None foreseen |
| A recovery from the empty database gives the whole file out again (2026-12-04; found in reading the allocator for leases) | The file opened with every page in it given out, so the replay was laid out past its end, and what had been there was free to nobody: each crash with no checkpoint before it grew the file by the database (`a_recovery_from_the_empty_database_lays_out_the_file_again`) | None foreseen |
| A leased extent is taken out of the free space in memory for a turn, and is among the free in what a commit writes; the space given out is brought past it, and what lies between is free; 64 leases at once, a bit each in one word of the lock file, whose layout is 3 (2026-12-04; stage 4) | Every place that takes pages takes them from the free space or the end, so none of them knows of a lease. The bit is one load where nothing is leased. A table that is full is asked whose processes are gone, and then refuses: it is of those that are there, each filling something | A workload that fills more than 64 extents at once |
| A value too long for a cell stays where it lies until it is put again, and one longer than 1,024 bytes is lifted by its own hash; the format's version is 3 (2026-12-04; stage 4, what a link and an append need first) | A leaf read into memory brought every long value with it, and written again wrote each somewhere else: a small row changed beside a 40 KB value wrote the 40 KB, every time. The content hash is a sum over whole values, so a leaf could not be written again without reading them; the hash in the cell stands for the value instead. A value carried on is older than the leaf that names it, so a checkpointer that writes again what it does not vouch for writes every value again and does not go by the leaf's stamp (found by #150's simulations, on this: a leaf it wrote itself carried a value whose write-back had failed, told to nobody living, and two checkpoints rested on it). 1,024 is the most a cell of the smallest page has, so what is lifted does not turn on the page size (`tests/stays.rs`, sixteen plants) | None foreseen |
| A value appended to lies in runs listed by a head page, the runs after the first merged as a binary counter is carried, and its hash resumed from the head; the format's version is 4 (2026-12-04; stage 4, the reviewer's go-ahead for big values through the door and append) | The first design rewrote only the last chunk. In place, that writes over pages a checkpoint, a held commit or a reader may still use, and the tree writes nothing in place; copied, the value no longer lies in one run, and what it lies in has to be listed, which is the head. Merging runs while the one before is no more than twice the new run's whole pages keeps them to about the logarithm of the value's pages, so the head fits one page of the smallest size at any length and each page added is copied a logarithmic number of times (`tests/appends.rs`: 600 appends to 1 MB wrote 1,464 pages for 66 added). Reserving room past the end, as a file system does, was turned down: a streamed reply ends at about 19 KiB, and doubling capacity would hold 32 KiB for each, with what was reserved freed only when the value is next written. The hash is resumed and not taken again, so an append reads one page and the head, and what it read is held to the cell's hash before it appends (`a_value_that_is_not_what_its_hash_says_is_not_appended_to`) | Appends so small and so many that a head written each time is what they cost; then the head goes into the cell |
| A tree built aside is planted by an operation of its own, naming the catalog entry it is to have and the part of each lease it filled, where no tree has the name; its pages are stamped with the newest commit when its load began, and the commit that plants it made it and swapped its root; the format's version is 5, since a reader of 4 would take a record with tag 11 for the end of the journal (2026-12-04; stage 4, `docs/design.md`'s same three moves for a subtree) | A root swap needs a tree to swap with, and a plant needs none: a restore is a drop and a plant in one commit, and a bulk load a plant. Several extents, because a load does not know its size until its last row, and leasing as it grows, each lease as many pages as it has filled, holds back no more than it filled where one lease sized up front holds back what the guess was over. Stamped before its commit, no commit counts a page of it its own, and changed-since has the tree from the commit that swapped it, as for a swap. No model: each extent is a link's, held out by replay until its plant and claimed at commit, as `staging.rs` and `linking.rs` have one value's, and the tree they hold is changed, dropped and reclaimed as any tree is. A load holds 1 + ⌈log2(pages/16)⌉ leases until its plant, leasing 16 pages and then as many as it has filled: 1 for a tree of 64 KB or less, 13 for one of 141 MB, 20 for 32 GB. A restore holds every tree's until its one commit, against 64 entries for every process together and what staged values lease meanwhile: a restore of 40 small trees and two of 141 MB needs 66, and is refused `NoLease` with nothing of it committed. Which restore apack makes is not yet known to this plan (found in review) | A load so large that a lease of what it has filled cannot be had; then the lease is cut to what is free in one run, and more extents are named. A restore apack makes that is refused `NoLease`, or whose leases are within 16 of the 64: then a load inside a write that holds the writer lock takes its extents as a spill does, leasing none, since no other writer can be given them and replay holds them out by the plant's record |
| A maintenance commit says so by an operation of its own, tag 12, which replay does nothing for, and the feed gives it with every range the commit changed; the format's version is 6 (2026-12-04; stage 4, `docs/design.md`'s Maintenance commits) | A flag in the commit record's header would change the bytes of every commit for what few commits say; an operation is a byte where it is said. The ranges stay because the flag is a promise about meaning, and only a watch of what an exact index answers may act on it: one of the segments, or of a vector index, is stale by the fold as by any commit. Nothing holds the write to it, as nothing can short of answering every query twice: the rebuild check is what earns it. No model: it adds no ordering, and the folding model (`folding.rs`) is what says a fold and a merge change no answer | A commit that maintains one index and changes what another means; then the flag names its trees |
| The door stages a value a piece at a time and links it, and a value let go unlinked gives its lease back (2026-12-04; stage 4) | `Db::stage`, `Staged::fill`, `Staged::seal` and `Tx::link` are the kernel's lease, fill, sealed and link, with what a caller would otherwise get wrong taken from it: whole pages written as they are made and the rest held, a length held to, a value short enough for a cell put, and a lease ended by its value being let go. A lease ended inside a write would need the writer lock the write holds, so it is ended as the next value is staged; a database let go gives up its leases with its own lock. `seal` hashes the value read back a piece at a time, so staging a value does not hold it in memory | None foreseen |
| A read is answered from a page's bytes, and the pages lie in a map: stage 5 builds the mapped door design.md's Reading in place describes, in steps, a page searched in its bytes and not turned into rows first, then the map in place of `pread` with each page copied out of it, both before any speed is recorded, and kernels that search the map in place only if the record asks for them (2026-12-04; stage 5) | A point read through the door, shaped as `baseline.point-read` (a million rows, 48-byte keys sharing 36, values of 100 bytes), took 78 µs at the median inside one snapshot and 343 µs with one begun around each; LMDB, read minutes apart on the same machine and load, took 1.5 µs and 3.5 µs. `pread` was half a percent of the time. The rest was the tree turning every page on the path into rows (`tree::Db::load`): each key concatenated from the page's prefix into an allocation of its own, each value copied, all dropped after the one row is found. Searching a page where it lies is a logarithm of its entries in comparisons and one copy of the answer, and no choice of where the bytes come from stands in for it, so it comes first. After it, `pread` is still the floor: a warm 4 KiB `pread` took 1.1 to 1.3 µs on that machine, and a read of three or four levels makes that many, past LMDB's whole read; a map makes none and copies nothing. A page cache of the process's own over `pread` was weighed and not taken: it holds each page twice, the system's copy and ours, and has its own eviction to tune, for what the map already is. With the map a cut is refused on Windows while any process has the file mapped, and space is given back there by punching, which `os.punch-hole-under-map.windows` holds; a cut refused is no error (`Hold::give_back`). The readings were taken with a scratch program, not recorded: stage 5's records are the measure. What the map costs, which `pread` does not: (1) a read that fails is a signal and not an error (SIGBUS on Linux and macOS, an in-page exception on Windows), made an error by a handler of each system's and an exception table, the most unsafe code the kernel will have, and a path the simulator cannot take, so it is held by probes and by faults injected below the file system; (2) the bytes can change under a reader, so nothing holds a reference into the map, and a structural value is read once and used from the copy; (3) on Windows a mapped file is not cut short, a view is not promised coherent with `WriteFile` (a probe says whether writes there go through a view, which design.md's no writable map forbids), and mapping in sections as the file grows is unverified; (4) past memory the system chooses what to evict, a read that faults blocks with no way to overlap it, and each eviction shoots down every core's TLB, so that `pread`, slower in memory, can be faster out of it (Crotty, Leis and Pavlo, Are You Sure You Want to Use MMAP in Your DBMS?, CIDR 2022); (5) each process faults each page in once, its resident size counts what it maps, and a 32-bit process cannot reserve the range, where `pread` stays. (2) is paid only where a read is in place, and none is at first: the store already copies each page it reads into bytes of its own (`Store::page`, through `File::copy_out`), so the map is a `File` whose `copy_out` copies from it, the store, the tree and the format's readers stay as they are, and what is new is the handler around that copy and the reservation. A 4 KiB copy out of the map took 0.4 to 0.5 µs against 1.4 µs at best for a `pread` of it read beside it, and touching it in place 15 ns. A read three or four levels deep that copies each page is 1.6 to 2 µs, about LMDB's whole read, less what the snapshot keeps of the levels above. So kernels that search a branch or a leaf and compare a key in the map are built only if `speed.reads-no-slower` misses with copies, and then with a check that they and the format's readers agree on every page: they are a second reader of the format, kept for as long as the kernel is | Reads in place over `pread` reading no slower than LMDB's baselines on all three systems. Then the map is not built, design.md's Reading in place says reads are copies, and the two `os.punch-hole-under-map` claims are withdrawn. Or a reading past memory where the map is slower than `pread`; then both are kept, and which is used is chosen at open by the file's size against what the machine has |
| The map is one shared, read-only mapping of the data file from its first byte for each process, found by every open of the file by its device and inode and let go with the last, reserved a terabyte long or halved until it is no shorter than a gibibyte, never remapped; a read within the length last seen makes no call to the system, one past it asks the length and is past the end or copied; a fault in the copy is a failed read (`EIO`), and a fault anywhere else is passed to the handler before, or to the system's (2026-12-06; stage 5, the read path's second step) | Reserving far past the file means growth by any process is seen through the system's one cache of the file, so there is no map-full error and no remap protocol between processes, as design.md's One reservation says; a terabyte is 2^40 of the 2^47 a 64-bit process has on most systems, and a system that will not reserve it, as Linux on Arm with 39-bit addresses will not, is asked for half. The length is kept by the handle and asked again only past it, so a read of a page a snapshot reaches costs a copy and no call, and one past where another process cut is answered as `pread` answers it. The copy is written in assembly (x86-64 `rep movsb`; Arm 32 bytes at a time, then bytes) so the handler knows by the program counter alone that a fault is the copy's, and sends it to a way out that returns failure: no thread-local, no `setjmp`, nothing the handler allocates. A fault in the copy is told as the error a failed `pread` gives, `Error::System` with nothing believed, not as poison: what was read was not the file's, and nothing above the door can tell the map from `pread` (design.md, A seam under the door). The handler is put in place at the first copy, on the signal stack where a thread has one, and keeps the actions before it: a fault not at the copy, or the signal sent by `kill` or `raise`, goes to the one before for that signal, or with none, the system's is put back and the signal raised again, so that a crash and the standard library's stack overflow message are as they were, and a signal sent ends the process as it would. Putting the system's back and returning, as first built, does that for a fault, which comes again, and loses a signal sent, which does not; the mutants run on #222 found it, the chain being run by no check of a signal sent. Where the one before ignored the signal, a signal sent is ignored and the handler stays, on Linux, where `si_code` is zero or less for one sent and more for a fault; a fault, and on macOS a signal sent too, has it put back and the handler returns, so a fault comes again and the system ends the process, and a signal sent on macOS leaves this handler gone, so a later fault of the copy ends the process. macOS's `si_code` for SIGBUS and SIGSEGV is the fault's kind whoever sent it, and nothing here ignores either signal. A map for each open was built first and not kept: each reader opens the data file again (`Hold::read`), so each would reserve a terabyte, fault in again what another reader had, and let it all go when done, and enough readers at once would halve the reservation down to `pread`; a file is not given the inode of one still mapped, since the map keeps it, so a file put in another's place is mapped apart. A handler passed a fault is called with this one's mask, and its `SA_RESETHAND` and `SA_NODEFER` are not done: it is written for the handlers that send a fault on or end the process, the standard library's and a host runtime's. Windows, 32-bit processes and other architectures read with `pread` | A reading where a map costs more than `pread` (Owed, past memory), or a system that will not let a shared map run past a file's end |
| A page searched in its bytes is first held whole to what turning it into rows holds it to, and a page whose keys or separators are not in order is refused by both (2026-12-06; stage 5, building the search, and its review) | A search touches a logarithm of a page's entries, and turning the page into rows touched all of them: each cell held within the page, each value that lies elsewhere held within the file, each key that lies in part elsewhere read and held to its hash. A search that held only what it touched would answer from a page that read as rows is refused, so the search holds the page as the rows do, in their order, before it searches, and is held to them on every bit of a branch and two leaves flipped and sealed again, and on pages written by hand. Neither held the keys to their order: the rows' binary search and the page's would answer differently from a page out of order, each from bytes no writer writes, so both now refuse it (`Malformed::Reserved`), the fence of a branch excepted, which no search looks at. The hold is a pass over the page at every read: a key its cell holds whole is compared where it lies, and one that lies in part elsewhere is read once, into an allocation of its own, held to its hash and kept until the key after it is held to come after it; the rows were a pass with an allocation for every key and value | A reading where holding each page at every read is what keeps a point read slower than LMDB's: then a page is held once, when the store first believes it, and searched without the pass after. **That reading was taken and the page is held once (2026-12-10, R3, by the measurer):** inside one snapshot a point read was 7.1 µs against LMDB's 1.4, 5.15 of it, with the pass at every read, and is 2.5 µs against 1.4, 1.75 of it, with the pass made once (a real machine, loaded both times, each ratio within one run). The store keeps a bit beside what it summed of a page, set by the tree once the pass has held the page and gone with what is believed whenever that is forgotten or replaced, so it is said only of the bytes that were summed; a page that is refused is never said to be held, and is refused again at every read. It is as far as a sum spared goes and no further: a page read again from the file whose parent still names its checksum and stamp is not summed again, and is not held again either. **A reader's begin reads its root so too, and a tree is found once in a catalog (2026-12-10, R5 and R6, by the measurer):** a begin had summed the root twice and turned it into rows for a count and a hash no read asks for; a reader's root now says neither, and the open that verifies or writes from its root follows it as before. A point read with a snapshot around it went from 2.20 of LMDB's to 1.65. **A reader begins with the pages the one before it kept (2026-12-10, R7, by the measurer):** kept for the process, design.md's way, and not searched through smaller copies; the root dropped from what is kept before each begin. 1.65 to 1.47. **A reader keeps its branches apart from its leaves (2026-12-11, R11, by the measurer):** counted for the floor, a get over a million rows copied 1.78 pages where its leaf is one, the leaves pushing the branches out of the 256 pages kept. Branches have a bound of their own, 1,024, where 256 was tried first and left 1.38: that tree has 407 branches over its leaves. So a reader keeps 5 MiB of pages at most where it kept 1 MiB, and under a tree of some 70,000 leaves or fewer a get copies its leaf alone. **A snapshot begun at the commit the reader before it read is that reader's tree (2026-12-11, R12, by the measurer):** a reader leaves its tree with its hold, not its pages with the store, and a begin whose slot holds that tree's commit reads no root and asks the allocator nothing, where it copied the root and asked three times. It is taken only where the committed number is unchanged once the slot holds it: holding a number does not keep that commit whole, which the first writing of this had wrong, and which no test here can show, so `reclaim.rs` owes the move |
| A scan, a count, a rank, a select and a summary walk a page where the store has it, as a get does, and turn none into rows (2026-12-11, R8, by the measurer) | Each turned every page it touched into rows first: a key and a value allocated for every cell of a leaf, and a separator for every entry of a branch, to answer from a few of them. Counted for the floor table, a scan asked the allocator 4.03 times a row where it answers a key and a value, and a count of 100,000 rows turned 6 pages into rows and asked 1,173 times to answer a number. In place, a range's ends are searched for in a page as a key is; the entries of a branch between its ends are whole in the range, which follows from the separators' order and is not asked of each; and a page entered from one in memory is told whether its keys begin in the range and whether they end in it, two facts where it was handed two keys, since a separator that lies in a page is not a slice to hand down. A scan now asks 2.00 times a row and a count not at all (`crates/measure/tests/walks.rs`), and 20,456 pages turned into rows by 6,585 reads are none (`crates/kernel/tests/in_place.rs`, which holds every answer to a list of the rows, at every separator as a start and as an end, in pages and inside a write). 45 mutants planted by hand, each caught: the answer of none for a row past a leaf's last, which only a leaf of fewer rows than its parent says reaches, by a tree planted with one added to its root's count. It is a claim, `cost.read-in-its-pages`, whose check is its reviewer's | A scan that is given a closure and copies nothing out (R9, E3), which takes the two a row that are left |
| A value and a row are given to a closure where they lie, and `get` and `scan` are that with a copy (2026-12-11, R9 and E3, by the measurer) | A scan answered a list of rows, a key and a value allocated for each, and a get a copy of its value, whatever the caller wanted of them: a length, four bytes, whether it is there. Once a page is walked where the store has it (R8) the row is there to be lent, and what was owed (Reads without a copy of each row) is the same walk with the copy left to the caller. The closure of a get is `FnOnce(&[u8]) -> T` and the get answers `Option<T>`; a scan's is `FnMut(&[u8], &[u8]) -> ControlFlow<B>` and the scan answers `Option<B>`, so a caller's own refusal is a `B` and the door has no error type of the caller's to carry. The door's two had an arm for a tree that is not there refused by the kernel, which no read of the kernel answers: they are written without it. A value in pages of its own is one allocation where it was two, the list of its one run not made. 15 mutants planted by hand, 14 caught: the one left takes memory for a value's length before the file is asked whether it holds that many pages, and the read then refuses the same; nothing here observes memory asked for and not touched | A caller that needs a row past the call: it copies, as `scan` does |
| A get reads a leaf its reader has held whole and no longer keeps by parts: what it begins with, what its search looks at and the cell found (2026-12-11, R13, by the measurer) | With branches kept apart (R11) a get copies one page, its leaf, and that copy was what kept a get inside a snapshot over LMDB's: on a copy with every leaf kept a get read 1.40 µs where the head read 1.69. Two forms were weighed. The leaf's bytes read into a page already allocated was tried first and bought nothing, since what a get pays is four thousand bytes brought through memory and not the allocation. A search made a kernel on the map is what design.md allows where the copy is what keeps a read slower, and it needs a second audited kernel held to agree with the reader of a copy on every page. Reading by parts needs neither: every byte still comes through the copy's guard into bytes the reader owns, and the reader of a cell is the one a whole page is read by, `Leaf::cell`, over a page of which only those bytes were copied, with `Leaf::key` beside it for a cell the search only compares. `crates/format` holds the two to each other at every one-byte change of the golden leaf: a cell read from its head and its extent alone is the cell, and with the last of those bytes changed is not. What the page begins with is held to the parent's checksum and stamp at every such read (`Store::begins_as`), so a page used again is read whole and refused as it was. Counted (`crates/kernel/tests/by_parts.rs`): 396 bytes a get where a leaf has some thirty rows and 1,235 where it has three hundred, of a page of 4,096; under 40 pages copied whole by 48,000 gets where each copied one. 27 mutants planted by hand, 26 caught: the one left is the fill of the reader's bytes before a read by parts, which only a build with checks makes and which nothing reads unless another of the 26 is there. Beside LMDB a get inside a snapshot read 1.5 µs against 1.3 where it read 1.9, and one with its own snapshot 1.7 against 2.3. It is a claim, `cost.leaf-read-by-parts`, whose check is its reviewer's. This answers what was an open question, whether a believed page is searched where it lies and not copied out whole: it is searched by copies of what the search touches, and no kernel is made on the map. The 0.2 µs then left over LMDB's is gone with R15 to R17: the record reads a point read inside a snapshot at 0.89 of LMDB's (`records/speed.reads-no-slower.md`, #396) | A reader that holds no slot (`commit::Unlocked`) and a writer's own reads still copy a leaf whole: nothing is argued for them yet. A get inside a snapshot is at 0.89 of LMDB's by the record (`records/speed.reads-no-slower.md`), with seven or eight copies of parts where LMDB makes none: a search made a kernel on the map is weighed only if a record asks |
| A walk reads a leaf its reader has held whole and does not keep into bytes the reader has, and keeps none (2026-12-11, R16, by the measurer) | A walk read each leaf as a get's whole read does: a page asked of the allocator, zeroed, copied into, put among what is kept, and the page read longest ago pushed out and freed. A walk of more leaves than a reader keeps so pushed out every page a get had kept, and its own, and paid for a page a leaf: sampled, some 2 ns a row by closure and more where the walk's rows are being allocated between, the new page being memory not yet touched. The bytes a get by parts copies into (R13) are a page long and the reader's: a leaf that is held to its structure and not kept is copied into them whole, what it begins with held to its parent as a get by parts holds it, and walked there. Only a reader that holds a slot does it, as with R13 and for its reason. A leaf walked so is read so again the next time, where a get's is kept the second time: a walk that kept its leaves is what pushed everything out. Counted (`crates/kernel/tests/by_parts.rs`, `crates/measure/tests/walks.rs`): a second walk of a tree of 676 pages reads 8 to be kept where it read 676; a walk of some four hundred leaves asks the allocator once where it asked once a leaf; a leaf kept before a walk of every leaf is kept after it. With it the walk gives a row that lies whole in its leaf to the closure as it is, and reads one that goes on elsewhere in a function apart, so that no cell is written to memory every row to be handed there: a row by closure 10.8 ns from 14.2, against 8.6 for LMDB's cursor. 14 mutants planted by hand, each caught | A leaf walked again and again by a reader that does not keep it is copied each time, a page's bytes, where it was found kept: for a walk of fewer leaves than a reader keeps, repeated, that is a copy a leaf where it was a lookup. A scan copied out is still 1.18 of LMDB's (R17) |
| Keys asked for together, in order, are answered in one descent (2026-12-11, E4, by the measurer) | A reader keeps the pages it read, so gets of keys that lie together already copied their path once; what each still did was go down: find the root among what is kept, search it, find the branch, search it, find the leaf and search all of it. `Db::get_many_with` takes keys in order and gives each child of a branch the keys under it, found by looking one key on, then two, then four, and halving, so a page is gone into once for all the keys under it; one key under a page is got as a get gets it, its leaf by parts where it may be (R13), and several keys of a leaf are looked for in the leaf read whole, each from the cell after the one before was found at. The door has it on a snapshot and on a write, by closure as `get_with`. Counted (`crates/kernel/tests/many.rs`, the paths found by reading every page of the file): the keys of one leaf go into 3 pages where as many gets go into 3 each; every key of a tree into each of its pages once; a leaf's cells one after another one look each where a search looks at eight of 243; no more pages or bytes copied than as many gets. Timed on a tree of a million rows: 450 keys spread over it 0.81 of as many gets and 0.69 of as many LMDB gets, 150 keys one after another 0.05 and 0.08. 45 mutants planted by hand, each caught | Keys out of order are refused and not sorted: the caller sorts, and gets back how many keys come before each. A leaf that several keys of a list are in is read whole and kept, where one key of it would be read by parts: the second get of it would read it whole too. A branch is searched for each run's first key from its first entry, not from where the run before was: no count here could tell the two apart, and it was taken out |
| A root that gives way to its one child moves its swapped whether the commit wrote that child's page or not, and the catalog's root carries the commit that last had it give way as its interval (2026-12-06; stage 5, the reviewer's finding on #228) | The child covers, from then on, the keys the root's other entries covered, and its own entries do not say so. `write_tree` said a give-way only where the child's page was older than the commit, so a root that gave way to a child the same commit changed answered its dropped keys unchanged: 225 of 225 asked in `a_root_that_gives_way_has_changed_what_its_other_entries_covered`, against `stamps.rs`, which moves swapped on any give-way. The catalog's root has no entry to move, and asked with its interval passed over it answered dropped names unchanged once it gave way; asked as stored, its interval the commit's number, it answered every name changed after any commit. It keeps the interval it had while it is written again over the names it covered. The lock file's words and the journal's records already carry a child's interval, so the format does not change. A file written before carries, at the catalog's root, the number of the commit that wrote its page, which is sound and coarse; but a give-way to a page its commit did not change, made before, is recorded neither there nor in a tree's swapped, and answers a check from before it unchanged. No release has written a file, so the format's version does not move for it | Nothing short of a catalog entry above the catalog's root |
| A sync notes the committed number and where its record ends without the writer lock where its process vouches for every record from the durable number's on; under the lock where it does not, appending again; and on the thread whose write is held open, under that write's lock, no later than where it began (2026-12-06; stage 5, the owed item that a unit that writes holds off every sync) | A unit holds the writer across its caller's calls, and apack-state's durability gate waits for D while the next step's unit is open. What is noted, the last commit and its record's end, an open write does not move. `held.rs` models it with a write held open over syncs, its commit or its abort, failures and deaths; a writer whose sync noted what its write has appended publishes records the write then gives up, in five steps, and with every sync taking the lock a commit is never durable while a write stays open. Where a process cannot vouch it still appends again under the lock (`vouch.rs`). `publish.rs` holds the lock-free read to a writer publishing as it reads | A lock-free read of the copy that a writer could tear in a way the number read twice does not show; then the sync takes the lock, and waits |
| Whether a number is durable is answered without the writer lock where it is of the session's epoch or after: the lock file's epoch read first, the durable number last, and believed only if the session has neither failed nor been recovered since (2026-12-06; found making the sync lock-free) | Caught up under the lock and the durable number read after it was let go, a recovery between had that number of an epoch the asker did not know of, and a number the recovery lost was before it: `epochs.rs`, with the asker's view of the session apart from the session, breaks so in six steps without the check after. The window was there before; the lock-free read makes it no wider, and the check closes it | A number of the session's epoch that the lock file's epoch, read without the lock, misplaces; none does within a generation, which the check holds to |
| An entry's interval stamp moves only where the keys it covers do: a page written again over the same keys keeps it, and so does a page a join cuts again where the two met; any other page a join writes takes the newest interval of the two whose keys it covers, the commit's if one has none (2026-12-06, the newest 2026-12-08; stage 5, the owed item that a check by stamps is as fine as the root's entries, and its review) | Every page a commit wrote took the commit's number for its interval as well as its stamp, so `changed_since` never read below an entry of the root whose subtree the commit touched: sound, and a yes for every key under it, hundreds of leaves in a tree of three levels. The model (`stamps.rs`) keeps a ghost of what each commit owes a yes for, said by what it did and not by a stamp, and holds that every yes is owed; with the interval moved whenever its page is written, it breaks in 5 steps, a delete under one branch of the root answering yes for a leaf beside it. A node read into memory carries the interval its parent's entry had for it, and loses it where it is made in memory or comes to take the keys of a neighbour a range delete cut out while it was in memory; that one is a hole if kept (`a_branch_cut_out_beside_one_in_memory_has_changed_its_keys`). Files written before carry the commit's number in every interval, which stays sound, and is coarse until each page is written again, so the format's version does not move. A join kept the interval of the node joined into at first, which hides keys the other took from a neighbour cut out: `stamps.rs` with a join holds the rule as it is now, and breaks without either half of it. A page a join wrote over keys of both then took the commit's number, a yes for every key under it though the join moved none between children; the newer of the two says all either did, and the model, owing such a page as of the newer one's interval, holds that taking the commit's is a yes nothing owes (`a_join_takes_the_newer`) | A walk that must read every page a commit wrote, which nothing asks |
| A link is an operation of its own, naming where a value lies, its length and its hash; its commit claims the extent from what was held out for the lease, and the lease ends in the turn that publishes it; a replay holds out everything a link of its tail names, and claims each as it comes (2026-12-04; stage 4) | What `staging.rs` and `linking.rs` model, built: a replay that kept nothing back gave a commit before a link the extent the value lay in, read as damaged after (`a_replay_gives_no_commit_what_a_link_ahead_names`, past the end and in what was free); a writer that dies at every call of a link leaves the value linked whole, or free once its lease is ended. The record carries no bytes: a link of 300 KB is under 200 bytes of journal | None foreseen |
| A checkpoint is published only by a process of the session, and only if no epoch has begun since its record was appended (2026-12-03; found in writing the row above) | The turn that published looked at nothing: a process a recovery had expired published its checkpoint over the recovered session (`a_process_a_recovery_expired_publishes_no_checkpoint`), and nothing had held its pages since. By the model, published across an epoch it is none, and the journal trimmed on its word | None foreseen |
| Replay is logical and checked by a content hash, not bit for bit | Bit-exact replay would make page layout part of the format, every fix to the tree a format change, and a crash followed by an update unopenable | None foreseen |
| A staged value's extents are leased in the lock file | A reservation that is durable outlives its writer and has to be found and freed. One that is not durable cannot | A writer that must survive its own process, which nothing needs |
| An open syncs nothing | Every cold open paid several flushes, including the ones that found nothing wrong | None foreseen |
| Protocol models are Rust, visited by an explorer in this repository (`crates/models`), not TLA+ or P | A counterexample is a list of actions in the language the simulator is written in, so it can be replayed against the kernel as a test. Models run in `cargo test` with no second toolchain, and the explorer has no dependency | A property the explorer cannot state and cannot be made to. Liveness is not one. What a bounded run ends in is checked (`ends`). What comes at some time on every run is checked too (`eventually`, `leads_to`), over the loops of a model, with the runs a scheduler would never give left out (`fair`, and `strongly_fair` for what is possible only now and then): the run it finds is a way there and a round, each move one the simulator can replay. It agrees with trying every round on 30,000 graphs drawn at random, and nine wrong versions of it do not. No model of the design asks it anything yet: each is still bounded by counters, and a model that goes on for ever needs its numbers kept relative first |
| A failed sync ends the session, and recovery runs with every process still attached, each expired by a generation in the lock file that the recovering process raises as it ends, in the store that clears the flag | After a failed sync nothing in memory can be made durable by asking again, so the session cannot go on. Waiting for every process to let go would leave an idle one, such as an agent waiting on a model, holding everyone out. A read already ends by checking its slot, so the generation is one more word on a path that exists (`poison`) | A way to make an idle process act, which no system gives a library |
| Each process holds a lock of its own exclusively, and is asked whether it is there by a try for that lock shared. There is no liveness lock held shared by all | A lock outlives its holder on every system, and asking by taking a lock exclusively leaves one behind that the next asker cannot tell from a live process's (`session`). A shared try leaves nothing that refuses another asker, and uses the same three calls on every system | A system call that asks who holds a lock without taking one, on all three systems. Linux has it for these locks, and macOS and Windows do not |
| A commit's pages are taken in runs, from the smallest free extent that holds them all, and the page is 4 KiB | What a checkpoint's sync of the data file costs turned on where a commit's pages lay far more than on their size (`page.size`). Scattered, the larger page synced faster; in a run the smaller did, and it writes least for a commit at any placement. The tree was as deep at 4, 8 and 16 KiB. The smallest extent that fits, and not the longest, leaves the long ones for big values | A file whose free space is so broken up that commits rarely find a run, or a tree that is deeper at 4 KiB than at 16 on a file larger than the one read |
| The chain hash, the content hash and a link's checksum are BLAKE3 cut to 128 bits; a record's and a page's own checksum is CRC32C; both written in-tree and held to their official vectors | One function for the three that must not collide is one set of vectors and one place to be wrong, with no key to manage. CRC32C is enough to tell torn from whole and costs a fraction. In-tree because the kernel has no dependency at run time | A reading at stage 5 of a bulk load or a large staged value in which hashing is the cost: then vector code for the same function, not another function |
| A sequence number is 64 bits: an epoch of 32 and a place in it of 32. An epoch whose places run out is followed by a new one in the same session | A stamp is in every page and twice in every branch entry, so its width is fan-out. Eight bytes holds both halves only if neither is asked to last for ever, and an epoch record is cheap enough to append when a session passes four thousand million commits | A count of epochs that could run out: four thousand million sessions of one database |
| A page number is 48 bits, and the data file's header says which database it is of | Thirty-two bits is 16 TiB at 4 KiB, a limit a caller can reach in a design that says there is nothing to size; the two bytes are beside 48 of facts in a branch entry. The identity is because the journal is the only root and nothing else ties a data file to it: crossed or restored files are refused at open and not read until a checksum objects. Both asked for in review, before the bytes were fixed | Neither foreseen |
| The ledger is Rust (`xtask/src/claims.rs`), not a data file | The compiler checks its shape, and the tooling stays free of a parser and so of every dependency | Another tool needing to read it. `docs/claims.md` is the rendering for readers |
| What holds a claim is found in the tree, never declared | A declared status drifts; a found one cannot say more than is there | None foreseen |
| A crate appears at the stage that needs it | An empty crate states a shape nothing has tested | None foreseen |
| A unit that writes holds off staging and loading aside, in every thread and process, as it holds off writers; a lease is taken under the writer lock as before (2026-12-07; stage 5, the owed item that a unit that writes holds off staging) | A lease grows the file past its end and is read by whoever gives out space, both under the writer lock alone (design.md, Staged values; the file grows under the writer lock, as set after another process grew it further it is cut short). Taken without the writer, a lease needs a lock of its own over the file's end and the table, which the writer takes too each time it grows the file or gives out space, and reads the table again under: a split of the writer lock, with a model of its own (`linking.rs` and the space's models as they stand assume one lock). Nothing asks for it: inside a unit's write a long value is put from the write's own pages (#220), elmdb's write path stages before its unit writes, and a load aside waiting for a held unit is what LMDB, whose loads are writes, does. The sync was taken off the lock because apack-state's durability gate waits while the next step's unit is open; no consumer waits on a lease so | A consumer that stages or loads aside on one thread while another holds a unit across calls, read to wait; then the lease lock, modelled first |
| Whether a database syncs, `test_no_sync`, is chosen when it is made, said by its data file's first eight bytes, and an open of the other mode is refused either way before anything else is read or written (2026-12-08; stage 5, opens for tests) | A file made to sync and opened by a system that does not would hold commits no sync wrote, and no open would refuse it; stamping it at such an open instead would have another process, attached to sync, told durable of commits that never were. The stamp is the magic, `hardtest` for `hardwood`, so a file that syncs is byte for byte as before, the format's version does not move, and a build that knows no stamp refuses a stamped file as not a data file. The header is written once, when the file is made, and only there (`Store::create`) | A test that must open a file made to sync without syncing; it copies the file's rows into one made for it |
| A consumer's cursor is ended by removing its row, from where the consumer read it, as a move is made (2026-12-08; stage 5, v3's asks) | Put back at none instead, it is the oldest cursor there is, and every trim keeps the journal for a consumer that is gone, up to the cap (`feed.rs` finds it). Removed whatever it is, an end would take the cursor of another of the same consumer that moved it since, which then has nothing to move from and rebuilds; from where it was read, that one's move or this end is refused, and the refused one reads again. An end lost by a recovery puts the cursor back, so one that must have the journal let go waits for its end to be durable | A consumer that must end a cursor it cannot read first |
| What each operation may grow with is said in design.md and is claims of stage 5, counted on the simulated system and never timed: `cost.commit-by-what-it-changed`, `cost.page-written-once`, `cost.write-begins-without-a-listing`, `cost.snapshot-opens-nothing` (2026-12-09) | A step with nothing synced was 11 to 13 times LMDB's time and a commit of one row 47 to 63 times, and none of it was the design's: a commit read all of the free space four times, built its pages twice, hashed every row of a leaf it wrote, and a write listed the directory to begin (an Apple M-series, processor time, one machine under load; the readings that are kept are the runner's). A reading falls when such work is taken out and says nothing of what the cost grows with, so the next such thing would be found by a slow reading again. A count on the simulated system is the same on every machine and fails the day a cost comes to grow with the file. What a store its readers share may remember of a page is not said here: that is decided with the model of such a store, in the change that builds it | A bound that cannot be counted without the count deciding how the kernel is written; then that bound is withdrawn with why, and its reading stands alone |
| A unit's first write is checked against the commits since its snapshot by the kernel (`Hold::begin_from`, answering `commit::Error::Changed`), and the door maps the answer (2026-12-07) | `unit.reads-hold` needs a simulation in `crates/checks`, which runs the kernel on the simulated system; the door is over the real one, so a check in the door could be simulated only as a copy. It is kernel logic: it reads the journal's ranges and the stamps. What stays the door's, a second unit of a thread refused and a unit dropped given up, is its `RefCell` and `Drop`, held by the door's tests | Making the door generic over its system, which would let a simulation drive it whole and change the API elmdb sees |
| A put or a delete of a key the write put or deleted before, with nothing between but puts and deletes of other keys and no mark set between, takes that one's place in what the record says; and what a write spilled since its newest mark and read back into memory since, with the values in pages of their own such a leaf held and none in memory holds now, is free at its next spill (2026-12-08; stage 5, the step-and-reply reading's growth) | The reading of a step with its streamed reply never got past the load of the app's file: the door's directory passed 1.3 GB at the fifth of 69 commits, and in a whole run the journal ended at 3,827 segments and the data file six times LMDB's. Traced, a load commit of a thousand entities makes some 1.1 million puts, the text index's postings put again with each word, and leaves some 84,000 keys, 8 to 10 MB: its record said every put, 80 MB at the first commit and growing with the index, 250 MB at the fourth, and so would some 4 GB at the last. The same commit spilled every 4,096 pages, and the pages it read back of an earlier spill were freed only when it committed, so each spill took new pages from the end of the file: 7,000 a spill with nothing free, the file at 800 MB for the fifth commit. With the record said once a key, the postings put over were what grew it, each copy of one past a page in pages of its own: 1.3 GB at the twelfth commit. With both freed at the next spill the data file is 308 MB at the thirteenth, LMDB's 312. Puts and deletes of keys apart come to the same in any order, so a run of them says each key once and replay is the commit; anything else ends the run, and so does a mark, which a rollback must find as it was. A page spilled after the newest mark is in no mark's trees, which are in memory, so read back it is reached by nothing, and a value its leaf held is reached by nothing once no leaf in memory holds it, a value being in one cell | A consumer of the feed that needs every value a write put, not what it left; none is foreseen, since what a write did between is never seen by a reader |
| CRC32C is taken eight bytes at a step, by eight tables in the format and by the processor's own instruction in the real system (`hardwood_sys::crc32c`: `crc32` of SSE4.2 on x86-64, `crc32cx` of the CRC extension on AArch64, asked of the processor as the program runs), and the format's is the definition the other is held to (2026-12-08; the first was one table, a byte at a step) | A read that first meets a page sums 4 KiB of it, and a point read meets four: a byte at a step that was 10.7 µs a page of the 21.7 µs a point read took. Eight tables are 2.3 µs a page and the instruction 0.49 µs (an Apple M-series, one run, under load; the readings that are kept are the runner's). The format stays scalar, safe and for any processor, and gains a factor of 4.7 with no caller changed. The instruction is `unsafe` to use on a processor that may lack it, so it is in the one crate that calls the system, behind a value that is made only where the processor said it has it. The store is given the system's sum as its file's (`File::crc32c`, the format's unless a system puts its own; 2026-12-09), and holds every page it reads to it; a page sealed as it is written, and a record either way, takes the format's, since that is once a page a commit writes and not once a page every reader meets | A runner's reading that shows the instruction no faster than the tables for a page, which would leave the tables alone; or a processor whose instruction gives another sum, which the equality tests would show on its first run |
| A process's own file is given its name by a rename that never replaces (`renameat2` with `RENAME_NOREPLACE` on Linux, by its system call and not the C library's wrapper, which musl does not export (issue 337, 2026-12-10), `renamex_np` with `RENAME_EXCL` on macOS), after a look where the filesystem refuses the flag, and by a link on Windows (2026-12-10, #318) | A link was the file's on every local filesystem, and not on LazyFS, reached through libfuse's high-level interface by names: there the link is a node of its own, whose lock nobody holds, and a second opener forgot a live process and recovered under it. A rename moves the node. A rename that never replaces keeps what the link gave, that no process's name is ever taken | A filesystem that keeps neither a link nor a rename the same file: then the own lock is asked of the file under its name, after it is named, and the name is made by a process holding a lock of the directory's |
| What a round of waiting for durability costs is a claim, `cost.one-sync-a-round`: a sync of each segment its commits lie in, once, and none of the data file, however many commits (2026-12-10, D3; asked from apack-state's side) | It was true and held by nothing: group sync is the design's, and a change that synced a commit at a time would have passed every check but a reading. Counted on the simulated machine, a plant of either kind, a sync at each commit or one for each commit a round covers, fails it | A durability that needs the data file synced in the round, which would be a design change and the claim's withdrawal with why |
| A forgotten process's file refused removal for permission is renamed out of the listing, kept and held by a crafted refusal (2026-12-10) | W4 added the rename for a view Windows was thought to refuse a remove for; #328 showed windows-latest removes it, name and all, so nothing reached the rename. A file system without that deletion would refuse it, and a refused forget would leave the forgotten process listed. A read-only attribute makes sys's own remove refuse the same way (std's ignores it, so the forget and the tidy remove through sys's), and a test reaches it | A run on every file system the kernel supports removing a mapped file whose name goes at once: then the rename is taken out, with its tidy |
| One sync of the journal at a time across processes, by a sync lock taken where the durable number is short, looked under again, a sync noting everything committed (2026-12-10, D3b, its model first; found by hardwood-performance's reading of four processes). The lock is tried, and so is the writer lock a round needs to append again, each with a look at the durable number between tries and a sleep on the wake word of at most 100 ms, which whoever lets the sync lock or the writer lock go bumps after it has; a waiter waits for its own commit, not the newest; a checkpoint's sync of its record notes everything committed where it vouches; every sync of the journal and of the data file, a checkpoint's, a recovery's, an epoch's and a close's among them, is made under it (built 2026-12-10) A holder that makes no progress is passed (hardwood-performance, on #350; its model first): one that has found the sync lock held for a second of the clock, the durable number unmoved since its first refused try, does without the lock what it would have done under it, as before D3b, and counts it (`Hold::passed`) | design.md said a sync lock guarded group sync, and none was built: each process waiting synced for itself, and four were answered a sync each, in turn. A lock the system lets go of on death needs nothing a dead process leaves behind (Principle 8), where a wait on the durable number needs a process to be the one that syncs. As first built, a living process stopped while it held the sync lock kept every other from durability and a checkpoint (`checkpoint.stalled-blocks-none`); the give-up costs a second living sync in flight beside the holder's, so `durable.one-sync-at-a-time` is withdrawn for what a give-up costs | A reading in which the lock's handoff costs more than a sync, or in which a waiter's sleeps between tries cost it more than the sync it waits for: a wake lost costs a waiter up to 100 ms; for the give-up, a reading from four processes on a system whose clock is time with give-ups counted: any at all where every holder goes on, and the bound is to be read again |
| `crates/kernel/src/tree.rs` is split into a module for each path: `tree/read.rs` (a page found, believed and read, by key, range, count and rank), `write.rs` (a write's changes in memory), `build.rs` (a commit's pages built and written), `cuts.rs`, `changed.rs` and `verify.rs`, beside `chain.rs` and `load.rs`. From here `tree/read.rs`, R3 to R9, is hardwood-performance's to write, and the rest the kernel's writer's (2026-12-10) | One file of 6,198 lines with every path in one `impl` meant two writers in one file, and a change to the read path read against the whole commit. Each module is a block of the same `impl` over `use super::*`; a method another module calls is `pub(super)` and nothing outside `tree` changed | A change that has to cross modules oftener than it stays in one: then the cut is in the wrong place, and is moved, not undone |
| A database opened to read writes nothing wherever it is: the door's `ReadOnly` reads the journal past its checkpoint into memory and holds no slot, on a directory it could write as on one it cannot (2026-12-10; plan.md had had an attach where the directory can be written) | The door cannot know a mount is read-only but by a write refused, and an open that tried one first would write where it can. One way is one protocol, and the model holds it: its reads are safe on the newest checkpoint or the one before. A reader that is to be held back and never expire has `Db` | A reader on a writable directory that needs a read-only handle and cannot bear expiry beside a busy writer: then a `ReadOnly` that attaches where it can, and says which it did |
| A commit finds what it stops using from what its write noted of each page it loaded to change, and reads no page again for it (2026-12-10, W6) | `left()` read again every page the write had read, to find its children and the rests it names: 100 µs of a step's commit, read before W5. Counted on the simulated system (`crates/kernel/tests/left.rs`): no page read again but those noted, at every commit, through spills, marks rolled back and commits refused. `cost.commit-by-what-it-changed` withdrawn, since a commit that begins the space's chain again writes it whole and grows with the free extents, for `cost.run-by-what-it-changed`: over a thousand commits with tables dropped and ranges deleted, a commit's looks are eight a page written, sixteen, five for each extent it makes free and the chain whole a round where it begins again, in at most `3 + ⌈log₁₁₇ p⌉` rounds; and the chain's beginnings, their pages and what is made free are paid for by the pages of change written and what was dropped |
| A commit's values too long for a cell are written with its runs, and an appended value's tail and head (2026-12-10, W3c; found by the reviewer's `written.rs` on master: seed 0, commit 0 wrote pages 1 to 2, then 3, then 4 to 5, in three calls) | A value was a call of its own, two where its last page was not whole: a call for each of elmdb's rows past a quarter of a page. The count is exact, a call for each run counted at every commit, a spill's and an append's among them; the 80 commits of `runs.rs` fell from 3,433 calls to 2,152 |
| What a commit walks of a subtree dropped whole waits under that commit, freed as the next begins (2026-12-10; found by the checks' long runs under refusals on #354's merged head: deep drawing, one call in 25, seed 1, step 9284) | It waited under the commit that dropped it, and that commit freed it at once where nothing held the one that dropped it. The commit then took a page of it for its space chain and wrote it, and, refused after that, left it dropped: the commit again read the page as the dropped one, and its store was poisoned. Freeing it as the next commit begins costs nothing it did not: a page walked is free to the next commit either way |
| A commit's chain pages are written with its runs, and taken from the page past its last where that is free (2026-12-10, W3b; the end of the file only when nothing is free, since taking it there grew the file) | A chain page was a call of its own at every commit. The trade, read before it was kept: the chain takes the head of an extent a later commit's pages could have had, and on broken-up space no step of a thousand lays its own pages in more than four runs, as before; the step's calls fall 4%, 5,102 to 4,919, and their most stays twelve | A reading in which a commit's own runs cost more than the chain's calls saved: then the page past taken only where the extent it heads is no longer than the chain needs |
| A writer looks at a pending slot in two steps, as `readers::look_at` does, and a refused give still counts nothing; R12's reader loads the committed number again once its slot holds (2026-12-11; hardwood-performance, on R12) | `reclaim.rs` read and gave a slot in one step, so a reader's swap could never land between: today's kernel counts nothing for a refused give, and a slot holding a number the newest has passed did not keep it whole (17 steps), which a reader of the root word never needed and R12's reader of a tree it kept does (reused pages read, 17 steps). Five runs: the kernel as it is, 3.8 million states; with R12's second load of the committed number, 4.1 million; a refused give counted at the slot, 2.5 and 3.9 million, with or without it. R12 took the reader's route, the second load, and a refused give still counts nothing: `Protocol::DESIGN` is that, and counting the slot is the alternative's run |
| A write within the length an open knows asks the system nothing (2026-12-11; hardwood-performance's count) | `Handle::write` asked the length before every write, 27 asks for 24 writes in a commit. It writes without asking within what the open knows by its own growing and cutting and the length it last asked, as the writer asks it under the lock; past that, it asks once. `crates/sys/tests/directory.rs` counts the asks: none for sixteen writes within, one for a write past, and a write past a cut refused once the length is asked |
| A copy out of a file no map covers asks the system nothing where it reads whole (2026-12-11, W12) | `Handle::copy_out` asked the length before every copy a map did not cover, one ask a copy: three a read through an open that writes nothing, all of them a journal's segment (`counted.rs`, #389). The read answers it: a file long enough reads whole, whatever the open knew of it, and one shorter, cut by another process or never so long, reads short and is answered past the end, its length asked then. A read of nothing reads nothing anywhere, and one that ends past `i64::MAX` is refused by the system as no length is, so those two ask first, as before. Asking first stays the definition: a build with checks asks at every copy and holds what that says to what the read answered, and where the two differ asks again, holding nothing where the length moved between, another process's cut or grow. Written before the run, and read as written in both builds: `directory.rs`, no ask for copies within what the open knew or into what another open grew the file to, one for a copy past a cut, and one for each of the two that ask first; `counted.rs`, a read through an open that writes nothing asks nothing, from three, in a release build | A copy that a short read cannot answer the way asking first would: then it asks first there, as a read of nothing does |
| A follower applies what it read (2026-12-11, W7) | A writer that follows another's commit rebuilt the whole space from what its commit said and the pages after. It now does what each page says to the space it has, where each extent lies, having set aside what it changed itself since its commit said it; rebuilding stays the definition, compared at every follow in a build with checks. `followed.rs`: a follower a commit behind looks at exactly what the commit changed, 8 extents with 99 free and 5 with 9,959; each refusal of the follow path reached by crafted pages; what the follower changed itself, and a lease over what a commit freed |
| A wait for a number of an earlier epoch syncs to the newest epoch's first commit (2026-12-11; elmdb, issue 370) | `Hold::sync_to` synced to the number, which the durable number was past, and so synced nothing; the number is answered by the epoch commit after it. `epochs.rs` gives the caller a sync of its own and a liveness check fair to no other: answered with the rule (928,811 states), never without. `one_sync.rs` counts the wait: one journal sync, none of the data file, and nothing for a commit made after |
| A sync lock is let go of if anything unwinds while it is held, from the moment it is held (2026-12-11; found by the reviewer, panics.rs made to fail on any panic it did not plant) | The guard that lets it go was made only as the sync began: the durable number loaded once the lock was taken, and what a sync notes without the writer lock, ran before it, so a panic there left the lock held. `panics.rs` swallowed the sim's panic at the next step's lock until it failed on any it did not plant. As with the writer lock's mark (D2c), the guard comes first | None foreseen |
| A grow is handed the length the store asked before it (2026-12-11, W9) | `Store::room_for` asked the data file's length to know its room, and the file that grew asked it again to be sure it grew and did not cut: four asks a commit that grows, where two were the floor (`counted.rs`, #388). The file grows only under the writer lock, so the length asked holds until the grow: `File::grow_from` is handed it, and the real file takes it and asks nothing more. Asking stays the definition: a build with checks asks again and holds the two equal, and the simulation holds them at every grow of every check. `counted.rs`: two asks a commit and three where it grows, in a release build, as written before the run. W10 and W11, the two asks left, follow |
| A journal's segment length is kept, as a floor (2026-12-11, W10) | `Journal::append` asked its segment's length at every record for room. Nothing cuts a segment, and only a making grows one, so the length a process made it or last asked holds as a floor in every process: it asks again only where a record does not fit by it. That ask is not saved: a writer whose seal failed leaves the next segment made and not moved into, and a writer with longer segments makes it again longer, which is reached by `a_segment_another_made_longer_is_written_to_its_end_and_not_sealed_where_it_was_known_to_end` (`journal.rs`). Asking stays the definition: a build with checks asks at every append and holds the floor to it. `counted.rs`: one ask a commit and two where it grows, in a release build, as written before the run. W11, the data file's measure as a write opens, is the last |
| A write opens without measuring the data file where nobody has taken the writer lock since (2026-12-11, W11; `models/room.rs`, #405) | `Hold::ready` measured the data file at every write, since another process may have grown or cut it under the lock. The lock file now counts the takes of the writer lock (word 249), each taker adding one as it marks: one that finds the count as its own last take left it trusts the length its store knows, and one that finds it moved, or whose last take unwound or was abandoned, or that had a grow or cut refused, measures. The store forgets the length while it grows or cuts, so a panic inside one leaves it unknown. Asking stays the definition: a build with checks asks at every take and holds the two equal, and the simulation holds every grow's length to the file's. `counted.rs`: no ask a commit, none more where it grows, and one where another's commit came between, in a release build, as written before the run; a seal asks two more, as W10 left it, the making's ask apart from the grows now that they ask none. `measured.rs` holds it on the simulated system |
| A journal segment is 16 MiB, made where a record does not fit (2026-12-11, W22) | The door made every segment at `journal::LEAST`, a record's most and a little more, so a reply appended to made one in 4.9 flushes, each a file synced and its directory synced, 2.1% of the reply's syncs (track.md, hardwood-performance's count of 97 makings in 480 flushes). It makes them at `journal::SEGMENT`, 16 MiB, so once in 15 MiB of journal at the least. design.md said segments were made ahead of need, off a commit's path; the code never did, making the next at the seal of the record that does not fit, under the writer lock, which is what `journal::make` handing the length it asked to the grow depends on. design.md now says that, and a making ahead stays a piece of its own if a reading asks for it. The feed's cap is 64 MiB as before, now in bytes, and a checkpoint's due and the cap both count each segment at the length it has, as far as the counting process knows, where they counted every one at that process's own size: a process makes each segment it seals into at its own size, so where processes given different sizes wrote, a database's segments differ (the reviewer's finding on #413). `segments.rs` (checks): 60 commits of 300 KiB make one segment at 16 MiB and 19 at the least, as written before the run; `journal.rs`: a making a longer maker cut short is made again no shorter | A reading in which the making at the seal is still worth taking off the commit's path: then made ahead, under the lock at a checkpoint, whose directory sync it can share |

## Decisions reversed from the earlier design

This plan supersedes parts of [elmdb-lmdb Rewrite Design](https://claude.ai/artifact/Wnk9qygzETexTdKTGyE54i) and answers three rejections recorded in elmdb's own docs. Each row says what changed and what would change it back.

| Earlier position | Now | Why | What would walk it back |
| --- | --- | --- | --- |
| No write-ahead log (rewrite design) | A commit journal is the durability point | The objection was to a log readers must consult, which breaks reading in place. This journal is never on the read path. It buys small durable commits, sync outside the lock, group commit across processes, and one record that serves recovery, watches, cursors and replication | Measured journal volume on apack's real workload exceeding what the data file would have written |
| "A log of batches beside LMDB" rejected: a replay must make the same ids, times and codes again, and still needs the pin and the restore (v1, `synced-commit.md`) | Journal records are key-level results, not batches | A replay re-makes nothing: ids and times are already in the keys and values. The pin and the restore are native to the kernel | None foreseen |
| "A log of writes" rejected: 8.2 GB of log for 142 MB of values (v1, `change-log.md`) | The journal is trimmed at each checkpoint, and an append is journaled as its new bytes | That figure was a log kept as history, of a streamed text rewritten whole on every chunk. Neither holds here | Consumers needing long retention; then cap it and fall back to stamps |
| Page checksums rejected: they miss a page left at its earlier valid content (v1) | Checksums and stamps are held by the parent | A page's own checksum can't see a stale page; its parent's record of it can | None foreseen |
| One sync per commit, a synced flag on metas, grouped as a mode (rewrite design) | One journal sync per group; the data file synced per checkpoint; `durable(seq)` replaces modes | The data file no longer needs a sync on the commit path | Journal reversal above |
| Recovery picks the newest meta whose root verifies and steps back on a later failure (rewrite design) | Checkpoint, verified delta, replay, all before the first read | The earlier rule could serve reads from a tree with a torn page below the root | None; the earlier rule was unsound |
| A change ring stored as a tree (rewrite design) | The journal | An append-only file is the right shape for append-only data | Journal reversal above |
| Sealed files typed by kernel guarantee (mapped-storage design) | Segments are big values inside the data file | One file, atomic with the commit, no orphan files, one backup. The typed sealed-file design stays valid for standalone use | A consumer that needs plain slices over immutable data |
| Boot ids to tell a reboot from a restart (v1, v2, rewrite design) | None | A live process implies no reboot; no live process means recover | Recovery proving too slow to run at every cold open |
| A pure-Rust copy-on-write tree is a multi-year project whose bugs dwarf LMDB's quirks (`v2-design.md`) | Build it, staged and alone, with elmdb on LMDB until v3 | The audit found the quirks are not small: three of six blockers were LMDB-interface defects | Stage 5's gate not met within the budget stage 0 sets; then elmdb stays on v2 over LMDB |
| libmdbx: licence unconfirmed | Apache-2.0 since v0.13 (May 2024) | Checked. It still isn't adopted: counts, stamps in branch entries, the journal and big values need ownership of the tree format | Stage 5's gate failing, as above. It is the best fallback |
| redb: closest prior art | Still not a fit | It gained multi-writer modes in 4.5.0 (Nov 2026) and has no mmap by decision | Reading in place no longer mattering |

## Sources

Read locally:

- elmdb v2 at `367829c4` (`feat/elmdb-v2`, PR 273) and v1 at `9aafb09b` (`main`), including `docs/roadmap/synced-commit.md`, `docs/roadmap/change-log.md` and `docs/architecture/v2-design.md`.
- apack-state (`docs/plan.md`, `docs/guarantees.md`, `docs/deferred/`), apack-link, apack-orderings and the app monorepo's plan docs.
- LMDB `mdb.c` as vendored by `lmdb-master-sys 0.2.6`.

Opened for the platform and prior-art checks:

- [xnu fcntl(2)](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/fcntl.2) and [fsync(2)](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/fsync.2): `F_BARRIERFSYNC`, `F_FULLFSYNC`, `F_PUNCHHOLE`, open-file-description locks.
- [futex(2)](https://man.archlinux.org/man/futex.2.en), [os\_sync\_wait\_on\_address](https://developer.apple.com/documentation/os/os_sync_wait_on_address), and [WaitOnAddress across processes](https://devblogs.microsoft.com/oldnewthing/20160823-00/?p=94145).
- [fallocate(2)](https://man.archlinux.org/man/fallocate.2.en) and the kernel's [filesystem locking rules](https://github.com/torvalds/linux/blob/master/Documentation/filesystems/locking.rst) for hole punching.
- [CreateFileMapping](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-createfilemappingw), which states that a mapped file and `WriteFile` aren't necessarily coherent; [LockFileEx](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex).
- [PostgreSQL's fsync errors page](https://wiki.postgresql.org/wiki/Fsync_Errors) and [LWN on errseq](https://lwn.net/Articles/752063/).
- [libmdbx `mdbx.h`](https://github.com/erthink/libmdbx/blob/master/mdbx.h) for `SAFE_NOSYNC` and steady commits; [WiredTiger logging](https://source.wiredtiger.com/develop/arch-logging.html) and [block manager](https://source.wiredtiger.com/develop/arch-block.html).
- [CouchDB views](https://docs.couchdb.org/en/stable/ddocs/views/intro.html) for reduce values in inner nodes; [btrfs `ctree.c`](https://github.com/torvalds/linux/blob/master/fs/btrfs/ctree.c) and the [OpenZFS hole-birth FAQ](https://openzfs.readthedocs.io/en/latest/Project%20and%20Community/FAQ%20hole%20birth.html) for generation stamps.
- [Durable Objects output gates](https://blog.cloudflare.com/durable-objects-easy-fast-correct-choose-three/); [Aether](https://infoscience.epfl.ch/record/149436/files/vldb10aether.pdf) for early lock release.
- [redb design](https://github.com/cberner/redb/blob/master/docs/design.md) and [changelog](https://github.com/cberner/redb/blob/master/CHANGELOG.md); [Tantivy architecture](https://github.com/quickwit-oss/tantivy/blob/main/ARCHITECTURE.md); [FreshDiskANN](https://arxiv.org/abs/2105.09613).
- [FileSystemSyncAccessHandle](https://developer.mozilla.org/en-US/docs/Web/API/FileSystemSyncAccessHandle) for OPFS.
