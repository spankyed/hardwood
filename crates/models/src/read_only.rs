//! A read through an open that writes nothing (`docs/track.md`, D2): a database opened without its lock file, on a
//! file system mounted read-only, while a writer through another mount may go on with it.
//!
//! Such an open takes no slot and holds no lease, so nothing tells a writer it is there. It reads the journal as a
//! recovery does, starts from the newest checkpoint whose tree it finds, and replays the records past it into memory,
//! writing nothing: so it sees every commit the journal holds whole, the durable ones among them, whatever killed the
//! writer. What it reads of the data file is only its checkpoint's tree; every commit past it is in memory. The rules
//! that keep that safe:
//!
//! - **Pages are reused only below the checkpoint before the newest.** What a commit freed waits until a checkpoint
//!   newer than the one before the newest holds without it, so a reader on the newest checkpoint or the one before
//!   reads pages no writer has given out again.
//! - **A checkpoint's record is in the journal before the reuse it allows.** A writer moves the checkpoint before the
//!   newest on, and with it what it may reuse, only once the newer checkpoint's record is there to be read. Without
//!   it, a reader's check finds its checkpoint still one of the two while its pages are written over.
//! - **The journal is trimmed only to the checkpoint before the newest**, so a reader that passes over the newest
//!   for the one before replays every record past it. That is a recovery's rule, not one this open adds: the reader
//!   finds what a recovery would, and `journal.rs` holds the rule, broken there by a sync that lies
//!   (`trimmed_to_previous_checkpoint`). Here it is kept, not taken away.
//! - **The check is after the read.** A reader reads the journal's checkpoints again once it has read, and only then
//!   answers.
//! - **Expired, or damage, by the check.** If its checkpoint is no longer the newest or the one before, the read
//!   expired, whatever it read; if it still is one of the two and a page it read is not what its parent names, the
//!   page is damaged. A writer's progress is never answered as damage, and damage under a live checkpoint is never
//!   answered as expiry.
//!
//! **A read lives two checkpoints.** The reader holds nothing, so a read that outlasts two checkpoints of the writer
//! is answered that it expired with nothing wrong, and one begun again may expire again: beside a busy writer a long
//! read may never finish. On media nobody writes it never expires. Its design test reaches an expiry with no page
//! written wrong.
//!
//! **The model.** A tree of one page: each commit writes it anew at a place no checkpoint a reader may be on holds,
//! as a write that may be seen part-way. A writer through another mount commits, notes its newest commit for a
//! checkpoint, appends the checkpoint's record, moves its checkpoints on, trims the journal and reuses places. A page
//! may be written wrong (its place's bytes not what its parent names) once in a run. One reader without a lease
//! reads, again and again: it finds the newest checkpoint in the journal, or the one before it as a recovery does
//! where the newest's tree does not verify, replays the records past it, copies the
//! checkpoint's page, reads the journal's checkpoints again, and answers. A page's checksum is its commit.
//!
//! What it leaves out: how the journal is read (`journal.rs`: an open with no lease reads it as a recovery's first
//! step does, which writes nothing, and what that finds is what a recovery restores), the tree's levels (each page of
//! which is read as this one is), the data file's syncs (why a checkpoint's tree may not verify: `journal.rs`; here the
//! reader may pass over the newest for the one before at any read), readers with slots (`reclaim.rs`), and a segment
//! listed and gone (`journal.rs`, and the kernel's `Journal::open`).

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// What a commit freed is reused only below the checkpoint before the newest, and not below the newest.
    pub reused_below_the_checkpoint_before_the_newest: bool,
    /// A writer moves its checkpoints on only once the newer one's record is in the journal.
    pub record_before_the_reuse: bool,
    /// A reader checks the journal's checkpoints after it has read, and not before.
    pub checked_after_the_read: bool,
    /// A reader answers expiry exactly when its checkpoint is neither the newest nor the one before: not for any
    /// page that does not verify, and not never.
    pub expired_by_the_checkpoints: Check,
}

/// How a reader decides what to answer of a read whose page does not verify.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Check {
    /// Expired if its checkpoint is neither the newest nor the one before, and damage if it is one of them.
    ByTheCheckpoints,
    /// Damage, always: a writer's progress refuses a sound database.
    AlwaysDamage,
    /// Expired, always: damage under a live checkpoint is passed off as the writer's progress.
    AlwaysExpired,
}

impl Protocol {
    /// The protocol as `docs/design.md` has it (Read-only media).
    pub const DESIGN: Protocol = Protocol {
        reused_below_the_checkpoint_before_the_newest: true,
        record_before_the_reuse: true,
        checked_after_the_read: true,
        expired_by_the_checkpoints: Check::ByTheCheckpoints,
    };
}

/// How many places the data file has.
const PLACES: usize = 4;

/// A run: the protocol, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct ReadOnly {
    /// The rules it keeps.
    pub protocol: Protocol,
    /// How many commits the writer makes.
    pub commits: u8,
    /// How many checkpoints it takes.
    pub checkpoints: u8,
    /// How many reads the reader makes.
    pub reads: u8,
    /// How many pages are written wrong.
    pub faults: u8,
}

/// What a place holds.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Place {
    /// Nothing written yet.
    Empty,
    /// A commit's page, being written: its bytes are not all there.
    Writing(u8),
    /// A commit's page, its bytes as written: whole, or written wrong.
    Page {
        /// The commit that wrote it, which is its checksum.
        commit: u8,
        /// Its bytes are not what its checksum says.
        wrong: bool,
    },
}

/// A checkpoint's record: the commit whose tree the data file holds, and the place of that tree's page.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Record {
    /// The commit, which is the root's checksum.
    pub commit: u8,
    /// Where its page is.
    pub at: u8,
}

/// Where the writer is with a checkpoint.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Checkpointing {
    /// Not taking one.
    Idle,
    /// Its commit noted.
    Noted(Record),
    /// Its record appended, its checkpoints not yet moved on.
    Appended(Record),
    /// Its checkpoints moved on, its record not yet appended: only where the rule is taken away.
    Moved(Record),
}

/// Where the reader is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Reader {
    /// Not reading.
    Idle,
    /// It found its checkpoint.
    Opened(Record),
    /// It replayed the journal past it: whether every record past it was there.
    Replayed {
        /// Its checkpoint.
        from: Record,
        /// Every record past it was there.
        whole: bool,
    },
    /// It copied its checkpoint's page.
    Copied {
        /// Its checkpoint.
        from: Record,
        /// Every record past it was there.
        whole: bool,
        /// The bytes it copied.
        copied: Place,
    },
    /// Its check done before the read, where the rule is taken away: whether its checkpoint was live then.
    CheckedFirst {
        /// Its checkpoint.
        from: Record,
        /// Every record past it was there.
        whole: bool,
        /// Its checkpoint was the newest or the one before.
        live: bool,
    },
}

/// What a read was answered.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Answer {
    /// What its checkpoint holds, and every commit the journal had past it.
    Read,
    /// That it expired.
    Expired,
    /// That a page it read is damaged.
    Damaged,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The data file.
    pub places: [Place; PLACES],
    /// The newest commit.
    pub committed: u8,
    /// Where the newest commit's page is.
    pub root: u8,
    /// The checkpoints' records in the journal, oldest first, from where it was trimmed.
    pub journal: Vec<Record>,
    /// The oldest commit whose record the journal still has.
    pub kept_from: u8,
    /// The writer's own word of its checkpoints: the newest, and the one before, below which it reuses.
    pub newest: Record,
    /// The checkpoint before the newest, as the writer has it.
    pub before: Record,
    /// Where the writer is with a checkpoint.
    pub checkpointing: Checkpointing,
    /// Where the reader is.
    pub reader: Reader,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// The reader's last read, once answered.
    pub last: Option<Answered>,
    /// A read was answered what it read while a checkpoint newer than its own was taken.
    pub read_past_a_newer: bool,
}

/// A read's answer, and what was so of the read.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Answered {
    /// What it was answered.
    pub answer: Answer,
    /// Its checkpoint.
    pub from: Record,
    /// The bytes it copied.
    pub copied: Place,
    /// Every record past its checkpoint was replayed.
    pub whole: bool,
    /// Its checkpoint was the newest or the one before as it was answered.
    pub live: bool,
}

/// How much of the run is spent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    /// Commits made.
    pub commits: u8,
    /// Checkpoints noted.
    pub checkpoints: u8,
    /// Reads begun.
    pub reads: u8,
    /// Pages written wrong.
    pub faults: u8,
}

/// A state of the model, whole.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that happens, whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// The writer begins the next commit's page at a place it may use.
    WriteStart(u8),
    /// The page's bytes are all there, and the commit is in the journal.
    WriteFinish,
    /// The writer notes its newest commit for a checkpoint.
    Note,
    /// The checkpoint's record reaches the journal.
    Append,
    /// The writer moves its checkpoints on: the one noted is the newest, and the newest the one before.
    Move,
    /// The writer trims the journal.
    Trim,
    /// A page is written wrong.
    Fault(u8),
    /// The reader finds the newest checkpoint in the journal, or the one before it if `true`: as a recovery does
    /// where the newest checkpoint's tree does not verify, its data file not yet synced.
    Open(bool),
    /// The reader replays the records past it.
    Replay,
    /// The reader copies its checkpoint's page.
    Copy,
    /// The reader reads the journal's checkpoints again.
    CheckAgain,
}

/// Whether `from` is the newest checkpoint in the journal or the one before.
fn live(journal: &[Record], from: Record) -> bool {
    journal.iter().rev().take(2).any(|record| *record == from)
}

impl ReadOnly {
    /// The places the writer may write the next commit's page at: empty, or holding a page no checkpoint a reader
    /// may be on holds, and not the newest commit's.
    fn usable(&self, system: &System) -> Vec<u8> {
        let floor =
            if self.protocol.reused_below_the_checkpoint_before_the_newest { system.before } else { system.newest };
        (0..PLACES as u8)
            .filter(|at| match system.places[usize::from(*at)] {
                Place::Empty => true,
                Place::Writing(_) => false,
                // A page of a commit older than the floor was freed by the commit after it, at or below the floor.
                Place::Page { commit, .. } => commit < floor.commit && *at != system.root,
            })
            .collect()
    }

    /// What a read is answered: the bytes it copied of its checkpoint's page, whether its replay had every record,
    /// and whether its check found its checkpoint the newest or the one before.
    fn answer(&self, from: Record, whole: bool, copied: Place, live: bool) -> Answer {
        let verifies = copied == Place::Page { commit: from.commit, wrong: false };
        match self.protocol.expired_by_the_checkpoints {
            Check::ByTheCheckpoints if !live => Answer::Expired,
            _ if verifies && whole => Answer::Read,
            // Records are taken from a replay only by a trim past its checkpoint, which only expiry allows.
            _ if !whole => Answer::Expired,
            Check::ByTheCheckpoints | Check::AlwaysDamage => Answer::Damaged,
            Check::AlwaysExpired => Answer::Expired,
        }
    }
}

impl Parted for ReadOnly {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let mut places = [Place::Empty; PLACES];
        places[0] = Place::Page { commit: 0, wrong: false };
        let first = Record { commit: 0, at: 0 };
        let system = System {
            places,
            committed: 0,
            root: 0,
            journal: vec![first],
            kept_from: 0,
            newest: first,
            before: first,
            checkpointing: Checkpointing::Idle,
            reader: Reader::Idle,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        let writing = system.places.iter().any(|place| matches!(place, Place::Writing(_)));
        if writing {
            actions.push(Action::WriteFinish);
        } else if spent.commits < self.commits {
            actions.extend(self.usable(system).into_iter().map(Action::WriteStart));
        }
        match system.checkpointing {
            Checkpointing::Idle if spent.checkpoints < self.checkpoints && system.committed > system.newest.commit => {
                actions.push(Action::Note);
            }
            Checkpointing::Idle => {}
            Checkpointing::Noted(_) => {
                actions.push(if self.protocol.record_before_the_reuse { Action::Append } else { Action::Move });
            }
            Checkpointing::Appended(_) => actions.push(Action::Move),
            Checkpointing::Moved(_) => actions.push(Action::Append),
        }
        if system.kept_from < system.before.commit {
            actions.push(Action::Trim);
        }
        if spent.faults < self.faults {
            for at in 0..PLACES as u8 {
                if matches!(system.places[usize::from(at)], Place::Page { wrong: false, .. }) {
                    actions.push(Action::Fault(at));
                }
            }
        }
        match system.reader {
            Reader::Idle if spent.reads < self.reads => {
                actions.push(Action::Open(false));
                if system.journal.len() > 1 {
                    actions.push(Action::Open(true));
                }
            }
            Reader::Idle => {}
            Reader::Opened(_) => actions.push(Action::Replay),
            Reader::Replayed { .. } if self.protocol.checked_after_the_read => actions.push(Action::Copy),
            Reader::Replayed { .. } => actions.push(Action::CheckAgain),
            Reader::Copied { .. } => actions.push(Action::CheckAgain),
            Reader::CheckedFirst { .. } => actions.push(Action::Copy),
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::WriteStart(at) => system.places[usize::from(at)] = Place::Writing(system.committed + 1),
            Action::WriteFinish => {
                let at = system.places.iter().position(|place| matches!(place, Place::Writing(_))).expect("writing");
                system.committed += 1;
                system.places[at] = Place::Page { commit: system.committed, wrong: false };
                system.root = at as u8;
            }
            Action::Note => {
                system.checkpointing = Checkpointing::Noted(Record { commit: system.committed, at: system.root });
            }
            Action::Append => {
                let (Checkpointing::Noted(record) | Checkpointing::Moved(record)) = system.checkpointing else {
                    unreachable!("a checkpoint noted")
                };
                system.journal.push(record);
                system.checkpointing = match system.checkpointing {
                    Checkpointing::Noted(_) => Checkpointing::Appended(record),
                    _ => Checkpointing::Idle,
                };
            }
            Action::Move => {
                let (Checkpointing::Noted(record) | Checkpointing::Appended(record)) = system.checkpointing else {
                    unreachable!("a checkpoint noted")
                };
                system.before = system.newest;
                system.newest = record;
                system.checkpointing = match system.checkpointing {
                    Checkpointing::Appended(_) => Checkpointing::Idle,
                    _ => Checkpointing::Moved(record),
                };
            }
            Action::Trim => {
                let to = system.before;
                system.kept_from = to.commit;
                system.journal.retain(|record| record.commit >= to.commit);
            }
            Action::Fault(at) => {
                if let Place::Page { commit, .. } = system.places[usize::from(at)] {
                    system.places[usize::from(at)] = Place::Page { commit, wrong: true };
                }
            }
            Action::Open(before) => {
                let from = system.journal[system.journal.len() - 1 - usize::from(before)];
                system.reader = Reader::Opened(from);
            }
            Action::Replay => {
                let Reader::Opened(from) = system.reader else { unreachable!("opened") };
                // Every record past its checkpoint is there if the journal was not trimmed past it.
                system.reader = Reader::Replayed { from, whole: system.kept_from <= from.commit };
            }
            Action::Copy => {
                let copied = system.places[usize::from(from_of(system.reader).at)];
                system.reader = match system.reader {
                    Reader::Replayed { from, whole } => Reader::Copied { from, whole, copied },
                    // The check came first: the read is answered once it has copied.
                    Reader::CheckedFirst { .. } => Reader::Idle,
                    reader => unreachable!("a reader copies after its replay: {reader:?}"),
                };
            }
            Action::CheckAgain => {
                system.reader = match system.reader {
                    Reader::Copied { .. } => Reader::Idle,
                    Reader::Replayed { from, whole } => {
                        Reader::CheckedFirst { from, whole, live: live(&system.journal, from) }
                    }
                    reader => unreachable!("a reader checks once it has replayed: {reader:?}"),
                };
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        // A read is answered as its reader goes back to idle.
        let (from, whole, copied, checked) = match (action, before.reader) {
            (Action::CheckAgain, Reader::Copied { from, whole, copied }) => {
                (from, whole, copied, live(&before.journal, from))
            }
            (Action::Copy, Reader::CheckedFirst { from, whole, live }) => {
                (from, whole, before.places[usize::from(from.at)], live)
            }
            _ => return ghost,
        };
        let answer = self.answer(from, whole, copied, checked);
        ghost.last = Some(Answered { answer, from, copied, whole, live: live(&after.journal, from) });
        ghost.read_past_a_newer |= answer == Answer::Read && after.journal.last() != Some(&from);
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::WriteFinish => spent.commits += 1,
            Action::Note => spent.checkpoints += 1,
            Action::Open(_) => spent.reads += 1,
            Action::Fault(_) => spent.faults += 1,
            _ => {}
        }
        spent
    }
}

/// The checkpoint a reader is on.
fn from_of(reader: Reader) -> Record {
    match reader {
        Reader::Opened(from)
        | Reader::Replayed { from, .. }
        | Reader::Copied { from, .. }
        | Reader::CheckedFirst { from, .. } => from,
        Reader::Idle => unreachable!("a reader that is reading"),
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Answer, Answered, Place, State};

    fn last(state: &State, is: impl Fn(&Answered) -> bool) -> bool {
        state.ghost.last.is_none_or(|answered| is(&answered))
    }

    /// A read answered what it read copied its checkpoint's page as written, and replayed every record past it.
    pub fn a_read_is_answered_what_its_checkpoint_holds(state: &State) -> bool {
        last(state, |answered| {
            answered.answer != Answer::Read
                || (answered.copied == Place::Page { commit: answered.from.commit, wrong: false } && answered.whole)
        })
    }

    /// A read answered damage copied its checkpoint's page written wrong: a writer's progress is never damage.
    pub fn damage_is_answered_only_of_a_page_written_wrong(state: &State) -> bool {
        last(state, |answered| {
            answered.answer != Answer::Damaged
                || answered.copied == Place::Page { commit: answered.from.commit, wrong: true }
        })
    }

    /// A read answered that it expired was on a checkpoint no longer the newest or the one before: damage under a
    /// live checkpoint is never passed off as expiry.
    pub fn expiry_is_answered_only_where_the_writer_moved_on(state: &State) -> bool {
        last(state, |answered| answered.answer != Answer::Expired || !answered.live)
    }

    /// The last read was answered this.
    pub fn answered(state: &State, answer: Answer) -> bool {
        state.ghost.last.is_some_and(|answered| answered.answer == answer)
    }

    /// A read was answered what it read while a checkpoint newer than its own was taken.
    pub fn a_read_is_answered_past_a_newer_checkpoint(state: &State) -> bool {
        state.ghost.read_past_a_newer
    }
}

#[cfg(test)]
mod tests {
    use super::{Answer, Check, Protocol, ReadOnly, holds};
    use crate::explore::{Check as Checking, Finding};

    const RUN: ReadOnly = ReadOnly { protocol: Protocol::DESIGN, commits: 4, checkpoints: 3, reads: 2, faults: 1 };

    fn safety(model: &ReadOnly) -> Checking<'_, ReadOnly> {
        Checking::new(model)
            .may_end(|_| true)
            .limit(20_000_000)
            .always("a read is answered what its checkpoint holds", holds::a_read_is_answered_what_its_checkpoint_holds)
            .always(
                "damage is answered only of a page written wrong",
                holds::damage_is_answered_only_of_a_page_written_wrong,
            )
            .always(
                "expiry is answered only where the writer moved on",
                holds::expiry_is_answered_only_where_the_writer_moved_on,
            )
    }

    fn broken(name: &str, protocol: Protocol, property: &str) {
        let report = safety(&ReadOnly { protocol, ..RUN }).run();
        let Finding::Broken { property: broke, trace } = &report.finding else { panic!("{name}: {report}") };
        assert_eq!(*broke, property, "{name}");
        eprintln!("read_only: {name}: broken in {} steps", trace.steps.len());
    }

    // holds: open.writes-nothing
    #[test]
    fn a_read_with_no_lease_is_answered_what_it_read_or_that_it_expired_or_damage_where_there_is() {
        let report = safety(&RUN)
            .sometimes("a read is answered what it read", |state| holds::answered(state, Answer::Read))
            .sometimes("a read is answered that it expired", |state| holds::answered(state, Answer::Expired))
            .sometimes("a read is answered that it expired with nothing written wrong", |state| {
                state.spent.faults == 0 && holds::answered(state, Answer::Expired)
            })
            .sometimes("a read is answered damage", |state| holds::answered(state, Answer::Damaged))
            .sometimes("a read is answered past a newer checkpoint", holds::a_read_is_answered_past_a_newer_checkpoint)
            .run();
        report.assert_holds();
        eprintln!("read_only: design: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn a_writer_that_reuses_below_the_newest_checkpoint_writes_over_a_reader_on_the_one_before() {
        let protocol = Protocol { reused_below_the_checkpoint_before_the_newest: false, ..Protocol::DESIGN };
        broken("reused below the newest", protocol, "damage is answered only of a page written wrong");
    }

    #[test]
    fn a_writer_that_moves_its_checkpoints_before_the_record_is_there_writes_over_a_reader_that_finds_itself_live() {
        let protocol = Protocol { record_before_the_reuse: false, ..Protocol::DESIGN };
        broken("moved before the record", protocol, "damage is answered only of a page written wrong");
    }

    #[test]
    fn a_reader_that_checks_before_it_reads_answers_a_writers_progress_as_damage() {
        let protocol = Protocol { checked_after_the_read: false, ..Protocol::DESIGN };
        broken("checked before the read", protocol, "damage is answered only of a page written wrong");
    }

    #[test]
    fn a_reader_that_answers_damage_for_any_page_that_does_not_verify_refuses_a_sound_database() {
        let protocol = Protocol { expired_by_the_checkpoints: Check::AlwaysDamage, ..Protocol::DESIGN };
        broken("always damage", protocol, "damage is answered only of a page written wrong");
    }

    #[test]
    fn a_reader_that_answers_expiry_for_any_page_that_does_not_verify_hides_damage() {
        let protocol = Protocol { expired_by_the_checkpoints: Check::AlwaysExpired, ..Protocol::DESIGN };
        broken("always expired", protocol, "expiry is answered only where the writer moved on");
    }
}
