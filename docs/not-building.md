# Not building

What the kernel does not have, on purpose. Each entry says why, and what would bring it back. Check here before
proposing a mechanism: several of these were built on paper, or in a model, before they were cut.

[design.md](design.md) is what is built. [plan.md](plan.md) has what was decided and when.

## Left out of scope

| Not built | Why | What would bring it back |
| --- | --- | --- |
| Trees that are not journaled | Content is in the journal or in a staged extent, for indexes as for everything else: the small delta keys of an index are journaled, and its segments are staged and linked. A tree outside the journal needed its own way across a recovery (brought forward by stamp from a watermark), an exception in the content hash, and leaf ranges in every record | Journal bytes per commit on an index-heavy trace being too high to pay |
| Optimistic transactions | No consumer needs them yet. One that does can build them from what is there: a tracked read, then a commit that checks the ranges by stamp and applies with compare-and-put | A consumer whose transactions must span an `await`, which apack-state's do not |
| Summaries a caller registers | Only the built-in summaries ship. A registered summary is code the file depends on, and a tree whose summary is missing can only be opened read-only | A consumer with an aggregate the built-in ones cannot give. The catalog's layout field is reserved so that this needs no change to trees that exist |
| Scratch trees as a kind | A sort, a check or a staged load builds aside in leased extents, which are free again after a crash without any cleanup. That is what a scratch tree was for | Scratch work that must be read through the tree's own interface |
| Advisory leases for checkpoints and maintenance | Two checkpoints at once, or two folds, are safe: the second finds nothing to add. A lease only saved duplicate work | Duplicate work measured to cost something |
| The C interface, the raw Node binding, a buffer-pool page store, an LMDB importer | Nobody has asked. Each is a surface to keep working | Someone asking. `export`, `verify`, `stat` and `dump` are built, in stage 5 |
| Watch fan-out | The kernel reports what a read touched and what a commit changed. Matching the two is an interval index that belongs with whoever holds the watches, which is elmdb | A second consumer that would otherwise write the same index |
| A weaker sync level (`F_BARRIERFSYNC` on macOS) | Durable has one meaning, a power loss survived, and what is let out on it (apack's gate, `use.output-gate`) is promised on that meaning. A second level is a choice every caller can make wrongly and every claim has to be said twice for. What it would save is 2.6 ms of the wait after a write on an idle system (0.45 ms against 3.03, `os.barrier-fsync-cost.macos`), under a frame; under load one sync answers every commit that waited, so it saves nothing there. Decided 2026-12-10 by the measurer, to whom the owner gave the decision | A reading of a real consumer in which the wait for a sync is what a user feels, or syncs so many a second that the drive or the battery is what suffers; then the first answer is fewer syncs, by what asks for them, and a weaker level only after |
| One commit across two databases | The journal would make a prepare phase possible, and nothing needs it: apack can keep run history in the same file | Two databases that cannot be one |
| apack-terminal's `apack-wal` crate as the journal's segment layer | The journal's rules (the seal, the tail, reading from the newest run) are the protocol itself, and are modelled as such. A layer under them would have to be held to the same models | The two logs turning out to need the same rules |
| Fallible allocation throughout | The kernel aborts on out-of-memory. The exception is any size read from a file, which is bounded by the file before anything is allocated for it | A host that must survive out-of-memory |

## Tried and cut

Each of these was in the design, and some were modelled, before it was removed. [plan.md](plan.md), What the models
found, has the detail.

| Not built | Why | What would bring it back |
| --- | --- | --- |
| Running under elmdb v2, behind its storage interface | It needed an adapter that copied values and transcoded keys, a replacement for v2's durability gate, and reader leases switched off: glue that would ship and then be deleted, and that bent the door toward an interface made for LMDB | v2 on LMDB proving unshippable for a reason only the kernel removes |
| Large commits as a kind: a record with no operations, made good by a checkpoint | The record could not be replayed, so everything about it was a rule for living with that: which commits may be acknowledged behind it, where replay stops, what a dead writer's large record means. If every process died before the checkpoint, it and every commit after it were lost | None foreseen. A large transaction is a series of ordinary records, or it is staged |
| Roots in the data file: two checkpoint metas | A second root beside the journal, kept in step with it by an order of syncs. Five of the first models' eight findings were that order going wrong | None foreseen |
| Replay that is bit for bit | It made page layout part of the journal's format, every fix to the tree a change of format, and a crash followed by an update unopenable. A content hash checks the same thing and leaves layout free | None foreseen |
| A root written into the data file at a clean close | It goes stale at the next write, and a data file that then lost its journal would open, silently, at old data. `export` is how a database becomes one file | None foreseen |
| Reserving a staged value's extents with a journal record | A reservation that is durable outlives its writer, and has to be found and freed by a commit. Replay then went wrong around the freeing in two different ways | A writer that must outlive its own process |
| A sync of both files before recovery reads them, and a checkpoint before it opens | Needed only while recovery could overwrite a root. With the journal as the only root, nothing recovery writes can undo what the disk holds | None foreseen |
