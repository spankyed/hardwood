//! The ledger itself: every claim the design makes that this repository can hold, and what each needs by which
//! stage's gate.
//!
//! A claim is added here when `docs/design.md` comes to say something that could be false, in the same change. What
//! holds a claim is not written here: `ledger.rs` finds it in the tree. `docs/claims.md` is this file and the tree
//! rendered, and `cargo xtask claims --write` writes it.
//!
//! Gates of stages 3 to 6 are mostly elmdb's to hold (its suite on both backends, its answers bit for bit), and are
//! in `docs/plan.md` only. What is here for those stages is the kernel's part.

use crate::ledger::Evidence::{Fuzz, Model, Os, Record, Sim};
use crate::ledger::{Claim, Evidence, Ledger, Need, Standing};

pub const LEDGER: Ledger = Ledger { working_on: 0, stages: STAGES, claims: CLAIMS };

/// As `docs/plan.md` names them.
const STAGES: &[&str] = &[
    "Measure and model",
    "Tree and page store",
    "Commit protocol",
    "Under v2, storage crate only",
    "Inside v2",
    "v3: trees reach the layers",
    "v3: materialized indexes",
    "Ecosystem",
];

const fn by(stage: u8, evidence: Evidence) -> Need {
    Need { by: stage, evidence }
}

const fn claim(id: &'static str, says: &'static str, needs: &'static [Need]) -> Claim {
    Claim { id, says, needs, standing: Standing::Open }
}

const CLAIMS: &[Claim] = &[
    // What LMDB does today, as elmdb v2 uses it: the readings every later speed claim is against.
    claim(
        "baseline.durable-commit",
        "LMDB as elmdb v2 uses it is read for a small durable commit, alone and from four processes at once.",
        &[by(0, Record)],
    ),
    claim(
        "baseline.streamed-reply",
        "LMDB as elmdb v2 uses it is read for a streamed reply: 41 appends to a 19 KiB field.",
        &[by(0, Record)],
    ),
    claim(
        "baseline.step",
        "LMDB as elmdb v2 uses it is read for an apack-state step with three nested units and ten handlers.",
        &[by(0, Record)],
    ),
    claim("baseline.drop-index", "LMDB as elmdb v2 uses it is read for dropping a large index.", &[by(0, Record)]),
    claim("baseline.range-count", "LMDB as elmdb v2 uses it is read for a count over a range.", &[by(0, Record)]),
    claim(
        "baseline.point-read",
        "LMDB as elmdb v2 uses it is read for a point read among keys that share long prefixes.",
        &[by(0, Record)],
    ),
    claim(
        "journal.volume",
        "On a trace shaped like apack's production file, the journal's bytes per commit are below what the data \
         file would have written for the same commits.",
        &[by(0, Record)],
    ),
    claim("page.size", "The page size is chosen from readings at 4, 8 and 16 KiB on Apple Silicon.", &[by(0, Record)]),
    // The protocols: a model before the code, the code on the simulated system after.
    claim(
        "commit.durable-prefix",
        "Any crash opens to a committed prefix no older than the last durable acknowledgement, with a writer dying \
         at any step of commit, checkpoint or recovery.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "commit.durable-after-sync",
        "No commit is acknowledged durable before its journal record is synced, and a snapshot gives its sequence \
         number, so output can be held until what it read is durable.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "reclaim.no-reuse-under-holder",
        "No page is reused while a holder can read it: a reader, a lease, a checkpoint or a retained root.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "stamp.covers-change",
        "Where `changed_since(range, S)` says no, the range holds what it held at snapshot S, across leaf removal, \
         range delete and root swap.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "sequence.never-reissued",
        "A sequence number is never issued twice, across any recovery.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "replay.spares-staged-extents",
        "Replay never allocates over an extent a staged big value has reserved.",
        &[by(0, Model), by(2, Sim)],
    ),
    // What the design assumes of each system: a probe that runs on it, not a sentence about it.
    claim(
        "os.barrier-fsync-cost.macos",
        "`F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS.",
        &[by(0, Record)],
    ),
    claim(
        "os.punch-hole-under-map.macos",
        "On macOS, punching a hole in a file leaves a live shared mapping of it valid and every other page as it was.",
        &[by(0, Os)],
    ),
    claim(
        "os.punch-hole-under-map.windows",
        "On Windows, zeroing a range of a sparse file leaves a live mapped view of it valid and every other page as \
         it was.",
        &[by(0, Os)],
    ),
    claim(
        "os.view-write.windows",
        "On Windows, a page written through a mapped view is what another process's view and a later `ReadFile` give.",
        &[by(0, Os)],
    ),
    claim(
        "os.reserve-grow.windows",
        "On Windows, a reserved address range comes to cover a file that has grown without remapping what was mapped.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-release.windows",
        "On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here.",
        &[by(0, Os), by(0, Record)],
    ),
    claim(
        "os.lock-per-open.linux",
        "On Linux, an open-file-description lock is refused to a second open of the file in the same process, and is \
         released when its process is killed.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-per-open.macos",
        "On macOS, a `flock` lock is refused to a second open of the file in the same process, and is released when \
         its process is killed.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-per-open.windows",
        "On Windows, a `LockFileEx` lock is refused to a second open of the file in the same process.",
        &[by(0, Os)],
    ),
    // The tree and the page store.
    claim(
        "tree.matches-reference",
        "The tree answers as an ordered map does on any sequence of operations, savepoints and rollbacks included.",
        &[by(1, Sim)],
    ),
    claim("tree.matches-lmdb", "The tree answers as LMDB does on any sequence of operations both have.", &[by(1, Sim)]),
    claim(
        "summary.exact",
        "Counts and registered summaries equal a plain scan after any sequence of operations.",
        &[by(1, Sim)],
    ),
    claim(
        "space.every-page-accounted",
        "Every page is exactly one of meta, reachable from a held root, queued, or free.",
        &[by(1, Sim)],
    ),
    claim(
        "file.any-bytes-safe",
        "No file contents cause a panic, undefined behaviour or an allocation the file's size does not bound.",
        &[by(1, Fuzz)],
    ),
    claim(
        "format.golden",
        "Every on-disk encoding has golden bytes, and a changed byte without a version change fails.",
        &[by(1, Sim)],
    ),
    // The commit protocol.
    claim(
        "replay.equals-live",
        "Recovering from any checkpoint and the journal after it gives the keys and values of the live state.",
        &[by(2, Sim)],
    ),
    claim(
        "reader.expired-reads-nothing-reused",
        "A reader whose lease has expired never returns bytes of a page that was reused.",
        &[by(2, Sim)],
    ),
    claim(
        "death.leaves-nothing",
        "A process killed at any step of commit, checkpoint or recovery, with others waiting, leaves nothing a person \
         must clear, on Linux, macOS and Windows.",
        &[by(2, Os)],
    ),
    // Under elmdb.
    claim(
        "speed.reads-no-slower",
        "Behind elmdb v2's storage seam, reads are no slower than LMDB's.",
        &[by(3, Record)],
    ),
    claim(
        "speed.durable-commit-faster",
        "Behind elmdb v2's storage seam, a durable commit is faster than LMDB's.",
        &[by(3, Record)],
    ),
    claim(
        "tracked.misses-nothing",
        "If running a tracked read again after a commit gives a different result, its ranges meet that commit's \
         dirty ranges.",
        &[by(5, Sim)],
    ),
    claim(
        "format.second-reader",
        "A second reader, written from the format specification alone, passes the golden files.",
        &[by(7, Sim)],
    ),
];
