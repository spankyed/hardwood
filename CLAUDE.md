# hardwood

A storage kernel in Rust that elmdb will run on and that is meant to stand alone. `README.md` says what it is; this
is what to know before changing it. Nothing of the kernel is built: stage 0 of `docs/plan.md` has passed its gate and stage 1 is in progress.

## Layout

- `docs/design.md` is the design with no history; `docs/plan.md` the stages, their gates, what is open and what was
  decided against; `docs/elmdb.md` what elmdb needs and how it moves onto the kernel; `docs/repository.md` why the
  repository is shaped as it is and which crate arrives at which stage.
- `docs/track.md` is what is left, in the order it is to be done: for each piece what is wrong, what to change, what
  must be there before any code and what closes it, and how every piece is worked. Take the next piece from it, and
  cut a piece down to a line there in the change that lands it.
- `docs/notebook.md` is what happened along the way that nothing else keeps: what was found and how, what a check
  caught, what was believed and was wrong, how the work was done. Add to it in the change that lands a piece; never
  rewrite an entry.
- `docs/not-building.md` is what the kernel does not have, on purpose: each entry with why, and what would bring it
  back.
- `xtask/src/claims.rs` is the ledger: every claim the design makes and the evidence each needs by which stage.
  `docs/claims.md` is the ledger and the tree rendered (`cargo xtask claims --write`), and is never edited by hand.
- `xtask/src/layers.rs` is what each crate may see and depend on. A crate under `crates/` that it does not list fails
  the check.
- `crates/models` is the explorer (`explore`), which visits every state of a small model, and the protocol models,
  one file each: `journal`, `staging`, `session`, `poison`, `failed_sync`, `reclaim`, `stamps`. A model's `Protocol` has a field for each
  rule of the design it depends on, and a test that turns the rule off and asserts the break. A rule added to the
  design is added there the same way. A new model is an `explore::Parted`: its system, what the checks keep, and
  what is spent of its bounds are three types, and `step` is given the first alone.
- `records/` will hold readings, each file named for the claim it is a reading for. It is not there until the first
  one is.

## Rules

- **A claim before the code.** When the design comes to say something that could be false, it becomes a claim in
  `xtask/src/claims.rs` in the same change, with the evidence that would show it false. A protocol has a model that
  passes before any code implements it.
- **What holds a claim is found, never declared.** A check that holds a claim carries `// holds: <claim>` above it,
  in the directory that is its kind of evidence. Nothing anywhere says a claim is held, verified or done except
  `docs/claims.md`, which is generated.
- **The kernel is built alone.** Nothing of elmdb runs on it before the last gate of `docs/plan.md`, and nothing
  here is shaped to fit elmdb v2: no adapter to its `KvStore`, no second backend, no interim format. elmdb meets
  the kernel once, as v3, after v2 has landed on LMDB.
- **A primitive has a use.** What the door offers is there because a need in `docs/elmdb.md` is served by it, and
  that need is an exemplar: a small program on the door written the way its consumer would write it. If the
  exemplar is awkward, the door is wrong.
- **The kernel cannot see a system.** Kernel logic is `no_std` and reaches files, locks, clocks and threads only
  through the system seam. `unsafe` is only in the crates `layers.rs` names. Never widen what a crate sees to make
  something easier: move the code to the crate that already sees it.
- **Every ordering, not a likely one.** What depends on order, a crash or a death is enumerated where that is
  feasible and drawn from a seed where it is not. A failure names its seed, and a seed that failed is kept.
- **A run that did not finish is not a pass.** A model stopped by its limit is `Unfinished`. Shrink the model or
  raise the limit; never assert less.
- **A check says what holds, not how.** A case that every rewrite keeping the behaviour would fail is a case about
  the code.
- **An assumption about a system is a probe.** What the design relies on a system doing is a program that runs on
  that system, not a sentence citing its documentation.
- **A number is a record.** No reading is written into a doc or a comment from memory. It is a file in `records/`
  with the machine, the system and the commit it was read at.
- **No dependency without a line in `layers.rs`.** The kernel has none at run time beyond the system's own
  bindings, and the tooling has none at all.
- **What is cut stays cut.** Before proposing a mechanism, read `docs/not-building.md`. Bringing one back is a
  decision that names what changed since it was cut, not a patch.
- **Nothing before its stage.** No empty crate, no trait with one implementor waiting for a second, no option that
  nothing reads.
- **No compatibility with LMDB**, of file or of interface, and nothing kept for elmdb v1.
- **The plan is the record.** A decision that changes the design changes `docs/design.md`, `docs/plan.md` and the
  ledger in the same change. A claim found false is withdrawn with why, not deleted.
- **Commits:** conventional messages, one logical change each, no attribution lines. Nothing is tagged, released or
  published to a registry.

## Commands

```bash
cargo xtask check          # everything: layers, claims, format, lints, tests, docs. CI runs this and nothing else
cargo xtask gate <stage>   # what that stage's gate still needs
cargo xtask claims --write # after the ledger or a `// holds:` line changes
```

`cargo xtask layers` and `cargo xtask claims` are the two parts of `check` that are this repository's own; the rest
is `cargo fmt`, `cargo clippy`, `cargo test` and `cargo doc`, each over the workspace with warnings refused.

A gate is passed by raising `working_on` in `xtask/src/claims.rs`, in a change of its own, once
`cargo xtask gate <stage>` passes and the parts of the gate that elmdb holds pass there (`docs/plan.md`).

The toolchain is pinned in `rust-toolchain.toml`, which is also the oldest supported.
