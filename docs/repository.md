# The repository

Why it is shaped as it is, what is in it today, and what arrives at which stage.

A storage kernel's product is that what it says holds does hold: after any crash, under any schedule, on each
system. Code is the smaller part of that. So this repository is organised around claims and what holds them, and
five decisions follow.

## 1. A claim is data, and what holds it is found

Everything the design says that could be false is a claim in `xtask/src/claims.rs`: a guarantee, an assumption about
an operating system, a speed. Each says what kinds of evidence it needs and by which stage's gate.

What a claim *has* is never written down. It is found in the tree:

| Evidence | Is | Lives in | Found by |
| --- | --- | --- | --- |
| A model | Every state of a small model of the protocol, visited | `crates/models/` | a `// holds: <claim>` line |
| A simulation | The kernel itself on the simulated system, against the reference | `crates/checks/` | a `// holds: <claim>` line |
| A run on the system | What the design assumes of a real system, or the kernel killed on one | `crates/probes/` | a `// holds: <claim>` line |
| A fuzz target | A target with the claim as its property | `fuzz/` | a `// holds: <claim>` line |
| An exemplar | Something a consumer needs, done on the door the way that consumer would | `crates/exemplars/` | a `// holds: <claim>` line |
| A record | A reading, with the conditions it was read under | `records/` | a file named for the claim |

A test that holds a claim carries the line above it:

```rust
// holds: commit.durable-prefix
#[test]
fn any_crash_opens_to_a_durable_prefix() { /* ... */ }
```

**A mark in a file that is compiled only somewhere holds only what the ledger says it may.** A mark is text, and a
file under `#![cfg(unix)]` is text the compiler never reads on Windows. So the ledger reads a file's own
`#![cfg(..)]` with its marks, and refuses one unless the claim says in `xtask/src/claims.rs` that it is held only
there (`.only_where("unix", Some(5))`): either because the claim is of that system and no other, or until the gate
of a stage it names, from which on only a check every system compiles holds it. `docs/claims.md` says so beside
the claim, and `cargo xtask check` and `cargo xtask gate` say on each run which claims they count as held that the
system they ran on did not compile. A `#[cfg(..)]` on one test is not read: a claim held by such a test is named
for its system, as the `os.*` claims are.

So a claim cannot be called held when nothing holds it, and deleting the test takes the claim back to open. A mark
that names no claim, names a withdrawn one, or sits where its kind of evidence is not needed fails the check.
[claims.md](claims.md) is the ledger and the tree rendered, and the check fails when it is stale. It says what holds
each claim and not how many of a stage's are held, which `cargo xtask gate` tells by listing what is not, so two
changes to different claims do not meet in it.

A gate is computed from this: `cargo xtask gate 2` is every need of stages 0 to 2 that nothing holds. Once a stage is
passed its claims must stay held ([plan.md](plan.md), How a gate is passed).

A claim that turns out false is not deleted. It is marked withdrawn with why, so what was once believed stays on the
record.

What this does not do: it cannot tell whether a test under a mark really tests the claim. Mutation testing is what
answers that, from stage 1.

## 2. The crate graph is the architecture

What a crate can reach is decided by what it is compiled against, so the compiler enforces the layering and review
does not have to.

- **The kernel cannot see a system.** Its logic is `no_std`: it has memory and nothing else. It cannot open a file,
  read a clock, start a thread or draw a random number, because those are not there to call. Everything it needs of
  a system comes through one seam, which the real system and the simulated one both implement. This is what makes
  every run of the kernel replayable from a seed, and it removes hash-map iteration order, the commonest way for a
  deterministic test to stop being one, since `std`'s `HashMap` is not there either.
- **`unsafe` is in one shipped crate.** The workspace's lints forbid it, and only the crate that talks to the system
  is exempt.
- **Bytes become meaning in one crate.** Every on-disk layout is defined once, in a crate that sees only `core`, and
  everything else is handed typed views.

`xtask/src/layers.rs` is the table: for each crate, what it sees, whether it may hold `unsafe`, and every dependency
it is allowed. A crate under `crates/` that the table does not list fails the check, so a new crate states its place
before it has code. Every dependency, of this workspace or not, is a line in that table.

What exists today:

| Crate | Holds | Sees | `unsafe` |
| --- | --- | --- | --- |
| `crates/checks` | The checks of the kernel by someone other than its author. The kernel held to the reference (operations drawn from a seed, asked of both, everything read from both, and the first difference shrunk to a handful of operations), and to LMDB on the operations both have; its file walked without it, every page accounted for; where a commit puts its pages; every layout held to bytes written by hand; the hashes held to their official vectors; and the body of the fuzz target | `std` | no |
| `crates/format` | Every on-disk layout, each with its bytes written out beside it, and the two hash functions. So far the sequence number, the data file's header, a page's, the leaf, the branch and the catalog entry. The journal's records come at stage 2 | `core` | no |
| `crates/exemplars` | Each thing elmdb needs, done on the door the way its consumer would: an apack-state step, the output gate, several processes and their helper process, a count and a page, a watch, and a feed consumer | `std` | no |
| `crates/hardwood` | The door: a database in a directory through the real system, written in commits of nested units, read by snapshots that say their commit's number, durable when asked, and waited on for another's commit | `std` | no |
| `crates/kernel` | The kernel, as a machine over what it asks of a system. So far that seam (`system`), as stage 1 needs it, the page store over it (`store`), free space (`space`), and the tree over them (`tree`): named trees made, dropped, renamed and swapped; put, delete, delete of a range, get, scan, count, rank, select, a tree's sums and its least and greatest, and its content hash; savepoints; and commits held for reading | `core`, `alloc` | no |
| `crates/measure` | The readings: the program that takes one and writes its record into `records/`. LMDB is linked here and nowhere else, for the baselines, and the door is read beside it for the speed claims | `std`, `libc`, the door | yes |
| `crates/models` | The explorer, and the protocol models: of what must never happen, and of what must come to pass in runs that do not stop | `std` | no |
| `crates/reference` | The contract as the simplest program that meets it: an ordered map for each tree and a list of commits. Every operation there is and every answer, which the kernel is checked against | `core`, `alloc` | no |
| `crates/sim` | The simulated system: a file in memory that records what was asked of it and refuses calls from a seed. To come at stage 2: writes that are lost or torn, processes that die, a schedule and a clock | `std` | no |
| `crates/probes` | What the design assumes of each system, as tests that run on it, and the helper processes they start; and the kernel on the real system killed with `SIGKILL` at each of its calls of the system, through a wrapper that counts them. Unix so far, as `sys` is | `std`, `libc`, `windows-sys`, and the kernel and `sys` on Unix | yes |
| `crates/sys` | The real system on Linux, macOS and Windows: a database as a directory of files, the locks of whole files (of a byte past the data on Windows), the lock file's memory and reader slots mapped shared, wake, and the clock | `std`, `libc`, `windows-sys` | yes |
| `fuzz/` | Any bytes as a file: the fuzz target, a workspace of its own built by `cargo fuzz` on nightly. What it runs is in `crates/checks`, where it is also run from seeds on every push | `std` | no |
| `xtask` | The ledger, the layer table, and the one command | `std` | no |

What arrives, and when. This is the intent, and the table in `layers.rs` gains each row in the change that adds the
crate:

| Crate | Holds | Sees | `unsafe` | Stage |
| --- | --- | --- | --- | --- |
| `format` | It is there. To come: the journal's records | `core` | no | 2 |
| `kernel` | Its seam, the page store, the tree and free space are there. To come: commit and recovery at stage 2, tracked reads at stage 3 | `core`, `alloc` | no | 2 |
| `sys` | It is there. To come: wake on macOS before 14.4 (stage 5) | `std`, the system's bindings | yes | 2 |
| `hardwood` | It is there, as stage 2 needs it. To come: shared across a process's threads (stage 5) | `std` | no | 2 |
| `exemplars` | Stage 2's and 3's are there. To come: a streamed reply, a text index and a restore while open (stage 4) | `std`, the door | no | 2 |

Nothing at run time depends on a crate outside this workspace except `sys` on the system's own bindings.

## 3. One ladder of evidence

A protocol climbs three rungs, and what fails on one is a test on the next.

1. **A model**, before the code. Small enough that every state is visited, so "it holds" means for every ordering
   and every death, not the ones a test happened to try. The explorer gives the shortest way to a broken state.
2. **A simulation** of the kernel itself. The models are Rust, so a model's trace is a list of actions in the
   language the simulator is written in, and a counterexample can be replayed against the code. Where the simulator
   cannot enumerate, it draws from a seed; a failure prints its seed, and a seed that ever failed is kept and run
   forever.
3. **The real system.** What the first two rungs assume of a system (that a lock dies with its process, that a hole
   can be punched under a live mapping) is not a sentence in a document here. It is a probe that runs on that system
   in CI. And the kernel is killed for real at each step on each system.

An exemplar is beside the ladder, not on it. The rungs say the kernel does what it claims; an exemplar says what
it claims is what a consumer needs. Nothing of elmdb runs on the kernel until the kernel's last gate
([plan.md](plan.md)), so until v3's design reads the door, the exemplars are its only consumer: each need in
[elmdb.md](elmdb.md) written as a small program on the door, the way apack-state or elmdb would write it. An
exemplar that is awkward to write is a finding about the door.

Speed is on no rung. A speed claim needs a record: a reading with the machine, the system and the commit it was
read at. A record does not fail a check when the reading moves; a claim that depends on one is re-read at its gate.

## 4. One command

```bash
cargo xtask check
```

It runs everything, and CI runs it and nothing else, on Linux, macOS and Windows. A change that passes here passes
there, and there is no second list of checks to drift from the first.

Part of it is of the documents themselves: no table has a row twice, no decision is there twice whatever its copies
say, no list has an entry twice, and no conflict's marks are left (`xtask/src/rows.rs`). A merge that keeps both sides
of a conflict leaves these.

The tooling has no dependency. It builds from a clean checkout with no network, and nothing outside this repository
can change what it does.

One other workflow exists, and it checks nothing: `readings` is started by hand, takes the readings of
`hardwood-measure` on a hosted runner, and prints the records for whoever started it to commit. A record taken there
says in its machine row that it is a runner's.

As the exhaustive runs grow, a second tier will hold what is too long for every change: larger bounds, longer seeds,
mutation testing, sanitizers. `check` stays what a change must pass. That tier does not exist yet.

## 5. Nothing is here before its stage

A crate appears in the change that gives it code and a check. An empty crate states a shape that nothing has
tested, and by the time it is filled the shape is usually wrong.

The same holds for claims. One is added when the design comes to say something that could be false, with what would
show it false.

## What is deliberately absent

- **Compatibility with LMDB**, of file or of interface. The lineage is in the name and the model; the format and the
  commit protocol are the kernel's own.
- **A way to run under elmdb v2.** No adapter to v2's storage interface, no second backend for v2, no format that
  exists to carry v2 across. elmdb meets the kernel once, as v3.
- **A second language for models.** [plan.md](plan.md) says why, and what would change that.
- **Options that trade away integrity.** There is no flag to add later either: the design's fifth principle.
