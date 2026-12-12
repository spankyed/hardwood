//! The ledger itself: every claim the design makes, and what each needs by which stage's gate.
//!
//! A claim is added here when `docs/design.md` comes to say something that could be false, in the same change. What
//! holds a claim is not written here: `ledger.rs` finds it in the tree. `docs/claims.md` is this file and the tree
//! rendered, and `cargo xtask claims --write` writes it.
//!
//! Every gate is held here. Nothing of elmdb runs on the kernel before the last one (`docs/plan.md`), so what elmdb
//! needs is here as exemplars: each need done on the door the way its consumer would do it.

use crate::ledger::Evidence::{Exemplar, Fuzz, Model, Os, Record, Sim};
use crate::ledger::{Claim, Evidence, Ledger, Need, Standing};

pub const LEDGER: Ledger = Ledger { working_on: 2, stages: STAGES, claims: CLAIMS };

/// As `docs/plan.md` names them.
const STAGES: &[&str] = &[
    "Measure and model",
    "Tree and page store",
    "Commit protocol",
    "Reads that know what they read",
    "Staged values and space",
    "The kernel, whole",
];

const fn by(stage: u8, evidence: Evidence) -> Need {
    Need { by: stage, evidence }
}

const fn claim(id: &'static str, says: &'static str, needs: &'static [Need]) -> Claim {
    Claim { id, says, needs, standing: Standing::Open, only: None }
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
        "LMDB as elmdb v2 uses it is read for a streamed reply of 240 flushes ending at 19 KiB, as the app writes \
         one today and as a caller would write one with no workaround.",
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
        "No commit is acknowledged durable, or published as durable by a recovery, before its journal record is \
         synced, and a snapshot gives its sequence number, so output can be held until what it read is durable.",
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
        &[by(0, Model), by(3, Sim)],
    ),
    claim(
        "stamp.yes-is-owed",
        "Where `changed_since(range, S)` says yes, the range meets a leaf written since S, or an entry whose keys \
         changed since S: by a split, a neighbour removed or cut out, a join written as one \
         page, or a root swapped or giving way.",
        &[by(5, Model), by(5, Sim)],
    ),
    claim(
        "checkpoint.stalled-blocks-none",
        "A checkpointer stalled or dead at any step keeps no other process from checkpointing.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "checkpoint.vouches-for-its-pages",
        "A checkpoint rests on no page whose write-back failed and was told to nobody living: what was answered \
         durable is there after the pages are let go of, whichever process took however many checkpoints since.",
        &[by(2, Model), by(2, Sim)],
    ),
    claim(
        "recovery.finds-what-was-published",
        "While at most one published checkpoint does not verify since the last fall back, a recovery finds one that \
         does, and starts from none whose pages are another commit's: a checkpoint never published hides none that \
         was, and is believed by nobody.",
        &[by(2, Model), by(2, Sim)],
    ),
    claim(
        "open.syncs-nothing",
        "An open syncs nothing, and where it has nothing to replay it writes nothing but zeros past where reading stopped, over what a write it found cut short left there.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "open.writes-nothing",
        "An open of a directory whose system refuses every write, growth, lock file and sync answers reads of the \
         newest commit made durable, a writer killed before its close among them, and asks the system for none of \
         those; every write through it is refused. A read during which a writer through another mount moved its \
         checkpoints past the read's is answered that it expired, and a read that met a page written wrong under a \
         checkpoint still the newest or the one before is answered that the page is damaged: never the one for the \
         other.",
        &[by(5, Model), by(5, Sim)],
    ),
    claim(
        "commit.unfinished-never-replayed",
        "A transaction whose commit record is missing is never replayed, in whole or in part, and what it wrote to \
         the journal is written over.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "sequence.never-reissued",
        "A sequence number is never issued twice, across any recovery.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "commit.a-waiting-writer-commits",
        "A writer that waits for the writer lock commits at some time unless it dies, and a checkpointer that waits \
         for it appends its record, once deaths stop, if the lock is given to each that waits.",
        &[by(1, Model)],
    ),
    claim(
        "journal.old-end-is-deleted",
        "The journal's oldest segment, once it is not the only one and with no cursor holding it short of the retention cap, is \
         deleted at some time, however fast commits come and the journal rolls, once deaths stop and if the writer lock is given to \
         each that waits.",
        &[by(1, Model)],
    ),
    claim(
        "open.every-opener-opens",
        "A process that begins to open is open at some time unless it dies, once deaths and restarts stop, if a \
         lock that is waited for is given to each that waits.",
        &[by(1, Model)],
    ),
    claim(
        "open.recovers-or-joins",
        "A process has the database open only after a recovery that finished on a machine that has not restarted \
         since, and no recovery runs while another process has it open, whatever the order of opens, deaths and \
         restarts.",
        &[by(1, Model), by(2, Sim)],
    ),
    claim(
        "poison.recovers-with-processes-attached",
        "After a sync fails, recovery runs with every process still attached: no read is given that it had its \
         hands on, no commit is made by a process attached before it or to a state it is part-way through, and it \
         waits for no process that is idle.",
        &[by(1, Model), by(2, Sim)],
    ),
    claim(
        "sync.failed-is-not-believed",
        "Nothing is acknowledged durable on the strength of a sync of bytes an earlier sync failed on: after a \
         failed sync, every page since the last checkpoint and the journal's unsynced stretch are written again \
         before a sync of them counts.",
        &[by(1, Model), by(2, Sim)],
    ),
    claim(
        "replay.spares-staged-extents",
        "Replay never gives a commit an extent a staged value was written into, or one a writer still there is \
         filling, a commit it replays reads what was linked there, a fall back included, and no extent is left held \
         by a writer that is gone.",
        &[by(0, Model), by(4, Sim)],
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
        &[by(4, Os)],
    ),
    claim(
        "os.punch-hole-under-map.windows",
        "On Windows, zeroing a range of a sparse file leaves a live mapped view of it valid and every other page as \
         it was.",
        &[by(4, Os)],
    ),
    claim(
        "os.view-write.windows",
        "On Windows, a page written through a mapped view is what another process's view of the file holds.",
        &[by(0, Os)],
    )
    .only_where("windows", None),
    claim(
        "os.reserve-grow.windows",
        "On Windows, a reserved address range comes to cover a file that has grown without remapping what was mapped.",
        &[by(0, Os)],
    )
    .only_where("windows", None),
    claim(
        "os.lock-release.windows",
        "On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here.",
        &[by(0, Os), by(0, Record)],
    ),
    claim(
        "os.lock-per-open.linux",
        "On Linux, an open-file-description lock is refused to a second open of the file in the same process, is \
         kept when another open of the file is closed, and is released soon after its process is killed, unless a \
         child inherited the descriptor.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-per-open.macos",
        "On macOS, a `flock` lock is refused to a second open of the file in the same process, is kept when another \
         open of the file is closed, and is released soon after its process is killed, unless a child inherited the \
         descriptor.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-per-open.windows",
        "On Windows, a `LockFileEx` lock is refused to a second open of the file in the same process, is kept when \
         another open of the file is closed, and is not kept by a child of the process that took it.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-shared.linux",
        "On Linux, an open-file-description lock is held shared by any number of opens, is refused exclusively while \
         one of them holds it, is given exclusively once the last has unlocked it or soon after the last is killed, and held exclusively \
         is refused to one that asks for it shared.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-shared.macos",
        "On macOS, a `flock` lock is held shared by any number of opens, is refused exclusively while one of them \
         holds it, is given exclusively once the last has unlocked it or soon after the last is killed, and held exclusively \
         is refused to one that asks for it shared.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-shared.windows",
        "On Windows, a `LockFileEx` lock is held shared by any number of opens, is refused exclusively while one of \
         them holds it, is given exclusively once the last has unlocked it or soon after the last is killed, and held exclusively \
         is refused to one that asks for it shared.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-unlock.linux",
        "On Linux, an open-file-description lock is free as soon as it is unlocked, whatever children its process is \
         starting. One that is closed and not unlocked can stay held until a child that was being started has \
         replaced itself.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-unlock.macos",
        "On macOS, a `flock` lock is free as soon as it is unlocked, whatever children its process is starting. One \
         that is closed and not unlocked can stay held until a child that was being started has replaced itself.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-unlock.windows",
        "On Windows, a `LockFileEx` lock is free as soon as it is unlocked, whatever children its process is starting.",
        &[by(0, Os)],
    ),
    claim(
        "os.lock-file-removed.linux",
        "On Linux, a file is removed while other processes have it open, mapped and locked; they go on using it, and \
         its name is gone at once.",
        &[by(1, Os)],
    ),
    claim(
        "os.lock-file-removed.macos",
        "On macOS, a file is removed while other processes have it open, mapped and locked; they go on using it, and \
         its name is gone at once.",
        &[by(1, Os)],
    ),
    claim(
        "os.lock-file-removed.windows",
        "On Windows, a file every open of which shares deletion is removed while another process has it open and \
         locked, and that process goes on using it. Whether it is removed while mapped is read here, and the design \
         does not lean on it.",
        &[by(1, Os)],
    ),
    claim(
        "os.lock-range.windows",
        "On Windows, a `LockFileEx` lock refuses `ReadFile` and `WriteFile` of the bytes it covers to every other \
         handle and leaves a mapped view alone; taken on a byte past the data, it refuses nothing but another lock.",
        &[by(1, Os)],
    )
    .only_where("windows", None),
    // The tree and the page store.
    claim(
        "tree.matches-reference",
        "The tree answers as an ordered map does on any sequence of operations, savepoints and rollbacks included.",
        &[by(1, Sim)],
    ),
    // LMDB is linked on macOS and Linux and not on Windows: the claim is of the kernel, which is one program on
    // all three, so it is held where LMDB is until the last gate, which is of every system.
    claim("tree.matches-lmdb", "The tree answers as LMDB does on any sequence of operations both have.", &[by(1, Sim)])
        .only_where("unix", Some(5)),
    claim(
        "summary.exact",
        "Counts and registered summaries equal a plain scan after any sequence of operations.",
        &[by(1, Sim)],
    ),
    claim(
        "space.every-page-accounted",
        "Every page is exactly one of the file's own, reached from the newest commit, waiting, or free, and no page \
         a held commit reaches is free.",
        &[by(1, Sim)],
    ),
    claim(
        "space.said-as-a-chain",
        "What a commit says of the space is a chain of pages each a change: a writer that follows has what the \
         newest commit said, a recovery to either checkpoint held reads no page of its chain written over, and every \
         commit writes a page of it.",
        &[by(1, Model), by(1, Sim)],
    ),
    claim(
        "space.chain-bounded",
        "A chain's pages after its whole and before the newest commit's are fewer than its whole's, and no page of it \
         goes past the end of the file while a page is free.",
        &[by(1, Sim)],
    ),
    claim(
        "space.commit-in-runs",
        "A commit's pages are taken from free space in runs: all in one where a free extent holds them, and in no \
         more than the free space forces where none does.",
        &[by(1, Sim)],
    ),
    claim(
        "hash.official-vectors",
        "BLAKE3 and CRC32C as the kernel has them give what their official test vectors give, at every length \
         the vectors have.",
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
        "durable.answered-by-its-epoch",
        "A sequence number held through any number of recoveries is answered durable if and only if its commit \
         is in the history: a number a recovery lost is never answered durable, nor a kept one lost.",
        &[by(1, Model), by(2, Sim)],
    ),
    claim(
        "durable.answered-by-a-sync",
        "A number held through a recovery is answered, durable or lost, by syncs alone, with nothing committed after \
         it: a session a recovery began appends its epoch commit at its first sync if no write has.",
        &[by(1, Model), by(2, Sim)],
    ),
    claim(
        "reader.starts",
        "A reader that starts and is not stopped for a lease's time has its snapshot at some time, however long \
         commits and expiries go on, if it and the writer are each run while they have a step to take.",
        &[by(1, Model)],
    ),
    claim(
        "reader.lease-bounds-what-is-held",
        "No reader holds a snapshot back past its lease: a slot behind the newest commit whose lease has run out \
         may be marked expired, one given to a reader that was starting and has not seen it among them.",
        &[by(1, Model)],
    ),
    claim(
        "reader.expired-reads-nothing-reused",
        "A reader whose lease has expired never returns bytes of a page that was reused.",
        &[by(0, Model), by(2, Sim)],
    ),
    claim(
        "reader.believes-what-it-summed",
        "A live reader, through the store its hold's readers share, is answered only whole pages of its snapshot, \
         and is never refused a page for want of room or read past the end of the file. A page is spared its sum only \
         where its parent names the checksum and the stamp summed whole there, so one written wrong at a number used \
         again is summed when it is read. A page that rots after it was summed is not held: it is not summed again \
         while it is believed.",
        &[by(5, Model), by(5, Sim)],
    ),
    claim(
        "reader.damage-refuses-what-reaches-it",
        "A page that fails its sum refuses the reads that reach it and no others: a live reader is answered the \
         damage, any other that it expired, and nothing is poisoned of the store its hold's readers share.",
        &[by(5, Model), by(5, Sim)],
    ),
    // D2c (#393): a vouch is appended, and a waiter behind one woken, only because neither of two processes that each
    // store one word and then load the other's can miss both stores.
    claim(
        "sys.shared-words-ordered",
        "The lock file's words are sequentially consistent between processes on Linux, macOS and Windows: no load \
         passes a store made before it. On x86 a store weakened to release is told from it, and on ARM a store and \
         a load weakened together.",
        &[by(5, Os)],
    ),
    claim(
        "death.leaves-nothing",
        "A process killed at any step of commit, checkpoint or recovery, with others waiting, leaves nothing a person \
         must clear, on Linux, macOS and Windows.",
        &[by(2, Os)],
    ),
    // Reads that know what they read.
    claim(
        "tracked.misses-nothing",
        "If running a tracked read again after a commit gives a different result, its ranges meet that commit's \
         dirty ranges.",
        &[by(2, Model), by(3, Sim)],
    ),
    claim(
        "feed.passes-nothing",
        "A consumer reading the journal after its cursor is given every commit after it, or is told the journal no \
         longer holds them; none processes a commit twice; and one whose cursor is within the cap is never told so.",
        &[by(3, Model), by(3, Sim)],
    ),
    claim(
        "unit.reads-hold",
        "A unit held across calls becomes a write only if no commit since its snapshot changed what it read, by the \
         journal while it holds those commits and by stamps after; a unit whose snapshot expired reads nothing more; a \
         second unit of a thread that writes while the first holds the writer is refused; and one dropped is given up.",
        &[by(5, Model), by(5, Sim)],
    ),
    // Big values and derived trees.
    Claim {
        id: "derived.equals-rebuild",
        says: "A tree that is not journaled, brought forward by stamp after any crash, equals its rebuild from the trees \
               it is derived from.",
        needs: &[],
        standing: Standing::Withdrawn(
            "Every tree is journaled now, so none is brought forward after a crash. That an index equals its rebuild \
             is elmdb's to check.",
        ),
        only: None,
    },
    claim(
        "value.append-writes-its-tail",
        "An append to a value longer than a cell writes what it adds, the value's last page and a head, and now and \
         then merges runs it wrote before: never the pages the value had before it was first appended to, and over \
         many appends no more than twice the pages added times the logarithm of their number.",
        &[by(4, Sim)],
    ),
    // What elmdb needs, each done on the door the way its consumer would: what stands in for a consumer until
    // v3's design is one (`docs/elmdb.md`, What elmdb needs).
    claim(
        "use.step",
        "An apack-state step, three units nested and undone by an error, is one write with savepoints.",
        &[by(2, Exemplar)],
    ),
    claim(
        "use.output-gate",
        "What a step says is held until `durable(seq)` and released by it, with no mode chosen at open.",
        &[by(2, Exemplar)],
    ),
    claim(
        "use.several-processes",
        "A writer, readers and a backup in separate processes share one database, and each hears the others' \
         commits without polling.",
        &[by(2, Exemplar)],
    ),
    claim("use.count-and-page", "A count, an offset and the page after a cursor are each a seek.", &[by(2, Exemplar)]),
    claim(
        "use.live-query",
        "A watch runs again when what it read changed and at no other time, whichever process made the change.",
        &[by(3, Exemplar)],
    ),
    claim(
        "use.feed-cursor",
        "A consumer reads the feed 500 changes at a time and keeps its cursor in the commit that holds what it \
         derived: each change is processed once.",
        &[by(3, Exemplar)],
    ),
    claim(
        "use.streamed-reply",
        "A streamed reply is 240 appends to one value that ends at 19 KiB, each a commit that writes its new bytes.",
        &[by(4, Exemplar)],
    ),
    claim(
        "use.text-index",
        "A text-indexed write adds small keys to a delta tree, a fold moves them into a segment, and every answer is \
         the same bits before the fold and after.",
        &[by(4, Exemplar)],
    ),
    claim(
        "use.restore-while-open",
        "Backup, restore, reset and bulk load each run while other processes have the database open.",
        &[by(4, Exemplar)],
    ),
    // The kernel, whole: against the baselines of stage 0.
    claim(
        "speed.reads-no-slower",
        "A point read and a range scan through the door are no slower than LMDB's baselines.",
        &[by(5, Record)],
    ),
    claim(
        "speed.durable-commit-faster",
        "A small durable commit, alone and from four processes, is faster than LMDB's baseline.",
        &[by(5, Record)],
    ),
    Claim {
        id: "speed.step-and-reply",
        says: "The step and the streamed reply, as their exemplars, are faster than LMDB's baselines for them.",
        needs: &[],
        standing: Standing::Withdrawn(
            "It held six figures to LMDB's, three made durable and three with nothing synced, and the three with \
             nothing synced cannot hold in this design. A commit here writes the pages it changed to the data file \
             and its record to the journal before it is acknowledged, and sums each page it writes; LMDB with \
             nothing synced writes its pages once and nothing else. So a flush with nothing synced has a floor of \
             about 2.4 times LMDB's at pages of 4 KiB, however little else it does (docs/track.md, the write path). \
             To get under LMDB's the pages would be written after the acknowledgement, and then the data file is no \
             longer what a reader in another process reads in place: the owner withdrew the claim on 2026-12-11 \
             and kept the design. Made durable the three hold, 0.65 to 0.86 of LMDB's on a hosted runner, and that \
             is claimed by `speed.step-and-reply-durable`; with nothing synced a bound is claimed in place of \
             faster, by `speed.step-and-reply-unsynced`.",
        ),
        only: None,
    },
    claim(
        "speed.step-and-reply-durable",
        "The step and the streamed reply, as their exemplars and made durable, are faster than LMDB's baselines for \
         them.",
        &[by(5, Record)],
    ),
    claim(
        "speed.step-and-reply-unsynced",
        "The step and the streamed reply, as their exemplars and with nothing synced, take no more than three times \
         LMDB's baselines for them.",
        &[by(5, Record)],
    ),
    // What each operation may cost: counted, at the system and by the kernel's own counts, and never timed. A reading
    // says how fast a machine was; these say what a cost may grow with.
    Claim {
        id: "cost.commit-by-what-it-changed",
        says: "What a commit does is bounded by what it changed and never by the file: the pages it writes, the sums \
               it takes, the rows it hashes and the free extents it looks at are each bounded by the pages and the rows \
               it changed, with the tree's height where a path is walked, whatever the file's size, the free extents it \
               holds, the pages that wait and the rows it left alone.",
        needs: &[by(5, Sim)],
        standing: Standing::Withdrawn(
            "A commit that begins the space's chain again writes the chain whole, every extent the space holds, and \
             finds it whole in each round of taking its pages: so what that one commit writes and looks at grows with \
             the free extents (W6's `left.rs`, nine of eighteen commits on files of a thousand to a hundred thousand \
             rows; the reviewer, on W6). The chain begins again only once the pages of change it was said in since are \
             as many as its whole, so the cost is paid for over the commits before, and that is what is claimed \
             instead: `cost.run-by-what-it-changed`.",
        ),
        only: None,
    },
    claim(
        "cost.run-by-what-it-changed",
        "What a run of commits does is bounded by what they changed and never by the file: over any run, the pages \
         written, the sums taken, the rows hashed and the free extents looked at are each bounded by the pages and \
         the rows its commits changed, a tree dropped or a range deleted changing every row in it, with the tree's \
         height where a path is walked, and the space's chain whole once, whatever the file's size, the free extents it holds, the pages that wait and the rows left alone. A \
         commit's own are so bounded, the chain whole aside, but for what it frees of what commits before it stopped \
         using, and for one that begins the space's chain again, which writes it whole and finds it whole in each of a \
         few rounds.",
        &[by(5, Sim)],
    ),
    claim(
        "cost.page-written-once",
        "A write writes a page it changed no more than once at each spill and once at its commit, sums it once each \
         time it writes it, and gives the system pages that lie one after another in one call.",
        &[by(5, Sim)],
    ),
    claim(
        "cost.write-begins-without-a-listing",
        "A write begins without asking the system which processes there are, unless one has attached or gone since \
         a writer last asked: what beginning costs does not grow with the files in the directory or the journal's \
         segments.",
        &[by(5, Model), by(5, Sim)],
    ),
    claim(
        "cost.write-begins-without-a-measure",
        "A write begins without asking the system how long the data file is, unless another process has taken the \
         writer lock since this one let it go, or this one's last take unwound, was abandoned, or had a grow or a cut \
         of the file refused: and the length a grow is handed is the file's, through any process's death.",
        &[by(5, Model), by(5, Sim)],
    ),
    Claim {
        id: "durable.one-sync-at-a-time",
        says: "Across processes, opens of one process among them, at most one sync in flight, of the journal or a \
               checkpoint's of the data file, is a living process's, and a commit waited for is answered in under two \
               syncs of the journal that note commits however many processes wait, but for one more for each sync of a \
               dead process's in flight as the wait began and each that dies syncing during it, a checkpoint's own \
               syncs of the data file and of its record beside them; no waiter whose commit is durable is held in a \
               call for a lock, nor are the writer and sync locks waited for in both orders; the durable number is \
               never past what the medium holds, and no sync is begun that notes nothing past it.",
        needs: &[by(5, Model), by(5, Sim)],
        standing: Standing::Withdrawn(
            "A living process stopped while it holds the sync lock, suspended, under a debugger, or in a sync that \
             hangs, then kept every other from durability and from a checkpoint, against \
             `checkpoint.stalled-blocks-none` (hardwood-performance, #350, attached.rs at 95dd27b). A process that \
             finds the lock held for a bound of the clock, the durable number unmoved, now syncs without it, so a \
             second living sync may be in flight. What is claimed instead is \
             `durable.one-sync-at-a-time-past-a-stopped-holder`.",
        ),
        only: None,
    },
    claim(
        "durable.one-sync-at-a-time-past-a-stopped-holder",
        "Across processes, opens of one process among them, at most one sync in flight, of the journal or a \
         checkpoint's of the data file, is a living process's that holds the sync lock; a sync is begun without it \
         only by a process that found it held by another for a bound of the clock with the durable number unmoved, \
         so that a holder stopped keeps nobody from durability or a checkpoint. A commit waited for is answered in \
         under two syncs of the journal that note commits however many processes wait, but for one more for each \
         sync in flight as the wait began of a dead process's or of one that gave up on the lock, and each that dies \
         syncing during it, a checkpoint's own syncs of the data file and of its record beside them; no waiter whose \
         commit is durable is held in a call for a lock, nor are the writer and sync locks waited for in both orders; \
         the durable number is never past what the medium holds, where a process vouches from is never past the \
         durable number, and no sync is begun that notes nothing past it.",
        &[by(5, Model), by(5, Sim)],
    ),
    claim(
        "cost.one-sync-a-round",
        "A round of waiting for durability asks the system to sync each journal segment that the commits it makes \
         durable, or the seal a roll writes before them, were written to, once, and the data file not at all, however \
         many commits that is; a commit asks for no sync of its own, and a checkpoint's syncs are the checkpoint's.",
        &[by(5, Sim)],
    ),
    claim(
        "cost.read-in-its-pages",
        "A read of rows that lie in their pages turns no page into rows in memory: a get, a scan, a count, a rank, a \
         select and a summary each search a page where the store has it. A count or a summary of a range reads the \
         pages its two ends are in and the pages above them, and no page between; a scan asks the allocator for the \
         keys and the values it answers and for nothing more a row, and a count for nothing.",
        &[by(5, Sim)],
    ),
    claim(
        "cost.leaf-read-by-parts",
        "A get by a reader that holds its commit, of a row whose leaf the reader has held whole and no longer keeps, \
         copies out of the file what the leaf begins with, what its search looks at and the cell it finds, and not \
         the page. It answers what a read of the whole page answers, and where what the page begins with is no \
         longer what its parent names it refuses as that read refuses.",
        &[by(5, Sim)],
    ),
    claim(
        "cost.keys-in-one-descent",
        "Keys asked for together, in order, are each answered as a get of it answers, and each page on their paths \
         is gone into once, however many of the keys are under it. They copy no more out of the file than as many \
         gets, and keys out of order are refused with none answered.",
        &[by(5, Sim)],
    ),
    claim(
        "cost.snapshot-opens-nothing",
        "A snapshot begun in a process that has begun one before opens no file and maps none.",
        &[by(5, Sim)],
    ),
    Claim {
        id: "format.second-reader",
        says: "A second reader, written from the format specification alone, passes the golden files.",
        needs: &[],
        standing: Standing::Withdrawn(
            "It was the gate of a stage that is not being built until someone asks for what it held. The format \
             specification and the golden files are still built, in stage 5.",
        ),
        only: None,
    },
];
