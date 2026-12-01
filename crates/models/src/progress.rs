//! Whether things come to pass: that a writer which waits commits, and that the journal's old end is deleted.
//!
//! `journal.rs` is asked what may never be, over runs that are counted: every commit and record in it has a number
//! of its own, which is what lets it tell one history from another and what keeps it from running for ever. This
//! model is asked the other kind of question, of runs that do not stop, and keeps of the same protocol only what
//! the answers turn on:
//!
//! - **The writer lock and the in-progress word.** A writer takes the lock, sets the word, appends, and then
//!   publishes, clears the word and lets go in one step: the commit is the publish, not the append. One that dies
//!   leaves the word set and its lock held until the system lets it go. The next to take the lock mends first:
//!   a record that is whole is a commit and is published, and one that is not is written over.
//! - **The checkpointer** notes the newest commit published, syncs the data file, waits for the commit it noted
//!   to be durable, appends its record under the writer lock and the word, as any append is, syncs the journal
//!   through that record, publishes the checkpoint, and then deletes what may be deleted. Until it publishes,
//!   the checkpoint before is still the newest.
//! - **The syncer** makes what is published durable.
//! - **Segments**, as an order and nothing else: whether there is a segment wholly before the previous
//!   checkpoint's commit, and whether each of the previous checkpoint's commit, the newest's, the one a
//!   checkpointer has noted, the newest commit published, and the tail lies in a later segment than the one
//!   before it in that list. A roll puts the tail in a segment of its own. The checkpointer's trim deletes
//!   every segment wholly before the previous checkpoint's commit. No segment is counted, so a run may roll as
//!   often as it likes.
//!
//! What it leaves out is everything `journal.rs` is for: what a record holds, what a crash keeps, recovery, a sync
//! that lies, the directory. It also leaves out a feed's cursors, which hold segments back as long as a consumer
//! has not read them: what is asked of the old end is asked with no cursor on it. A death here is one process dying with the others alive, and is counted, since what
//! is asked is what comes once deaths stop.
//!
//! **What is asked.** That a writer which waits for the lock has committed at some time, or is dead. And that
//! the oldest segment, once it is not the only one, is deleted at some time: the journal does not keep its old
//! end for ever. Both are asked of runs that are fair to each process while it has a step to take and to the
//! system letting go of a dead process's lock, and each is asked twice: with a lock that is given to each that
//! waits, and with one that promises a waiter nothing.

use crate::explore::{Parted, Whole};

/// The rules that progress turns on. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// The journal is trimmed to the previous checkpoint's commit. Without this nothing is trimmed, which is
    /// what a design with no trimming, or one that waited on something that never comes, would do.
    pub trimmed_to_the_previous_checkpoint: bool,
    /// A checkpoint's record is of a durable commit, and the checkpointer gets there by noting the newest commit
    /// and waiting for the durable number to reach it: a number that only rises. Without this it notes only when
    /// nothing committed is undurable, which is true now and then and need never be true when it looks.
    pub waits_for_what_it_noted: bool,
    /// The syncer runs whenever something committed is not durable. Without this it runs only when no writer
    /// holds or waits for the lock, as a design that synced when the database was quiet would.
    pub syncs_whatever_the_writers_do: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        trimmed_to_the_previous_checkpoint: true,
        waits_for_what_it_noted: true,
        syncs_whatever_the_writers_do: true,
    };
}

/// Two writers, a checkpointer and a syncer over one journal, for ever.
#[derive(Clone, Copy, Debug)]
pub struct Going {
    /// The rules in force.
    pub protocol: Protocol,
    /// Processes that die, at any step.
    pub deaths: u8,
}

/// How many writers there are.
pub const WRITERS: usize = 2;

/// Who can hold the writer lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Who {
    /// A writer, by number.
    Writer(usize),
    /// The checkpointer.
    Checkpointer,
}

/// The in-progress word, and with it what the journal's tail holds that is not yet published.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Word {
    Clear,
    /// Set, with no whole record after the published tail.
    Set,
    /// Set, with a writer's record whole and unpublished: a commit, to whoever mends.
    WithACommit,
    /// Set, with a checkpoint's record whole. Nothing is published by it: the checkpointer does that, after a
    /// sync, if it lives.
    WithACheckpoint,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Lock {
    Free,
    By(Who),
    /// By a process that is dead, until the system lets it go.
    ByTheDead,
}

/// Where a process that takes the writer lock is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum At {
    /// It wants nothing of the lock.
    Idle,
    /// It waits for the lock.
    Waiting,
    /// It holds the lock and found the word set: a writer died, and what it left is to be mended first.
    Mending,
    /// It holds the lock and the word is its own.
    Writing,
    /// Its record is in the journal.
    Appended,
}

/// What the checkpointer has done toward a checkpoint, besides where it is with the lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Checkpoint {
    /// Nothing.
    None,
    /// It has noted the newest commit.
    Noted,
    /// It has synced the data file.
    Synced,
    /// Its record is in the journal, and the lock let go.
    Recorded,
    /// It has synced the journal through its record.
    JournalSynced,
    /// It has published its checkpoint, and deletes what may be deleted next.
    Published,
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A process comes to want the writer lock.
    Wants(Who),
    /// It is given the lock.
    Takes(Who),
    /// It mends what a dead writer left.
    Mends(Who),
    /// It appends its record: a writer's commit, or the checkpoint's.
    Appends(Who),
    /// The journal moves into a new segment, by a writer that holds the lock.
    Rolls(usize),
    /// It clears the word and lets the lock go. A writer's commit is published by this, and not before.
    LetsGo(Who),
    /// The checkpointer notes the newest commit.
    Notes,
    /// The checkpointer's sync of the data file returns.
    SyncsTheDataFile,
    /// The checkpointer's sync of the journal through its record returns.
    SyncsTheJournal,
    /// The checkpointer publishes its checkpoint: the one before is now the previous.
    Publishes,
    /// The syncer makes what is committed durable.
    Syncs,
    /// The checkpointer deletes the segments wholly before the previous checkpoint's commit.
    Trims,
    /// It dies. Its lock, if it holds it, is the dead's.
    Dies(Who),
    /// The system lets go of the lock a dead process held.
    TheLockOfTheDeadGoes,
}

/// Everything a step can read.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    lock: Lock,
    word: Word,
    writers: [At; WRITERS],
    checkpointer: At,
    checkpoint: Checkpoint,
    /// Something is published that is not durable.
    undurable: bool,
    /// A commit has been published since the one the newest checkpoint is of, or since the one noted.
    newer: bool,
    /// The commit the checkpointer noted is not durable yet.
    noted_undurable: bool,
    /// There is a segment wholly before the previous checkpoint's commit.
    before_previous: bool,
    /// The newest checkpoint's commit is in a later segment than the previous one's.
    previous_then_newest: bool,
    /// The commit noted is in a later segment than the newest checkpoint's.
    newest_then_noted: bool,
    /// The newest commit published is in a later segment than the last of those there is: the commit noted, or
    /// the newest checkpoint's.
    then_the_commit: bool,
    /// The tail is in a later segment than the newest commit published: the journal has rolled since.
    then_the_tail: bool,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// The oldest segment is being watched: it was not the only one when the watch began, and it is still there.
    watched: bool,
    /// The first writer has committed since it last came to want the lock.
    seen: Seen,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Seen {
    /// A process took the lock after waiting while another held it, and while the dead did.
    waited_for_a_holder: bool,
    waited_for_the_dead: bool,
    /// A process mended what a dead writer left: a record that was not whole or none, and a whole one, which it
    /// published.
    mended: bool,
    mended_a_commit: bool,
    /// The checkpointer published a checkpoint.
    checkpointer_waited: bool,
    /// Segments were deleted.
    trimmed: bool,
    /// The journal rolled between a checkpoint's noting and its record.
    rolled_within_a_checkpoint: bool,
}

/// How much of what [`Going`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    deaths: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

impl System {
    fn at(&self, who: Who) -> At {
        match who {
            Who::Writer(writer) => self.writers[writer],
            Who::Checkpointer => self.checkpointer,
        }
    }

    fn put(&mut self, who: Who, at: At) {
        match who {
            Who::Writer(writer) => self.writers[writer] = at,
            Who::Checkpointer => self.checkpointer = at,
        }
    }

    /// There is a segment older than the tail's.
    fn has_an_old_segment(&self) -> bool {
        self.before_previous
            || self.previous_then_newest
            || self.newest_then_noted
            || self.then_the_commit
            || self.then_the_tail
    }

    /// A commit is published: it is where the tail is, and neither durable nor checkpointed.
    fn publish_a_commit(&mut self) {
        self.then_the_commit |= self.then_the_tail;
        self.then_the_tail = false;
        (self.undurable, self.newer) = (true, true);
    }
}

impl Action {
    /// The process whose step it is, if it is one a process takes: dying is not.
    #[must_use]
    pub fn of(&self) -> Option<Who> {
        match *self {
            Action::Wants(who)
            | Action::Takes(who)
            | Action::Mends(who)
            | Action::Appends(who)
            | Action::LetsGo(who) => Some(who),
            Action::Rolls(writer) => Some(Who::Writer(writer)),
            Action::Notes | Action::SyncsTheDataFile | Action::SyncsTheJournal | Action::Publishes | Action::Trims => {
                Some(Who::Checkpointer)
            }
            Action::Syncs | Action::Dies(_) | Action::TheLockOfTheDeadGoes => None,
        }
    }

    /// Whether it is this process being given the lock.
    #[must_use]
    pub fn gives_the_lock_to(&self, who: Who) -> bool {
        *self == Action::Takes(who)
    }
}

/// Every process that takes the lock.
pub const ALL: [Who; WRITERS + 1] = [Who::Writer(0), Who::Writer(1), Who::Checkpointer];

impl Parted for Going {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            lock: Lock::Free,
            word: Word::Clear,
            writers: [At::Idle; WRITERS],
            checkpointer: At::Idle,
            checkpoint: Checkpoint::None,
            undurable: false,
            newer: false,
            noted_undurable: false,
            before_previous: false,
            previous_then_newest: false,
            newest_then_noted: false,
            then_the_commit: false,
            then_the_tail: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let rules = self.protocol;
        let mut actions = Vec::new();
        for who in ALL {
            let is_checkpointer = who == Who::Checkpointer;
            match system.at(who) {
                // A writer may want the lock at any time; the checkpointer wants it once the data file is synced
                // and the commit it noted is durable.
                At::Idle
                    if !is_checkpointer || (system.checkpoint == Checkpoint::Synced && !system.noted_undurable) =>
                {
                    actions.push(Action::Wants(who));
                }
                At::Idle => {}
                At::Waiting if system.lock == Lock::Free => actions.push(Action::Takes(who)),
                At::Waiting => {}
                At::Mending => actions.push(Action::Mends(who)),
                At::Writing => {
                    actions.push(Action::Appends(who));
                    if let Who::Writer(writer) = who {
                        actions.push(Action::Rolls(writer));
                    }
                }
                At::Appended => actions.push(Action::LetsGo(who)),
            }
            let there = system.at(who) != At::Idle || (is_checkpointer && system.checkpoint != Checkpoint::None);
            if there && spent.deaths < self.deaths {
                actions.push(Action::Dies(who));
            }
        }
        match system.checkpoint {
            Checkpoint::None if system.newer && (rules.waits_for_what_it_noted || !system.undurable) => {
                actions.push(Action::Notes);
            }
            Checkpoint::Noted => actions.push(Action::SyncsTheDataFile),
            Checkpoint::Recorded => actions.push(Action::SyncsTheJournal),
            Checkpoint::JournalSynced => actions.push(Action::Publishes),
            // Deleting is the checkpointer's last step of a checkpoint, whether or not there is anything to delete.
            Checkpoint::Published => actions.push(Action::Trims),
            Checkpoint::None | Checkpoint::Synced => {}
        }
        let quiet = system.writers.iter().all(|writer| *writer == At::Idle);
        if system.undurable && (rules.syncs_whatever_the_writers_do || quiet) {
            actions.push(Action::Syncs);
        }
        if system.lock == Lock::ByTheDead {
            actions.push(Action::TheLockOfTheDeadGoes);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Wants(who) => system.put(who, At::Waiting),
            Action::Takes(who) => {
                assert_eq!(system.lock, Lock::Free, "the writer lock is held by one at a time");
                system.lock = Lock::By(who);
                if system.word == Word::Clear {
                    system.word = Word::Set;
                    system.put(who, At::Writing);
                } else {
                    system.put(who, At::Mending);
                }
            }
            Action::Mends(who) => {
                // A writer's record that is whole is a commit, and is published. A checkpoint's that is whole is
                // left: nothing was published by it, and a later checkpoint is taken in its place. What is not
                // whole is written over.
                if system.word == Word::WithACommit {
                    system.publish_a_commit();
                }
                system.word = Word::Set;
                system.put(who, At::Writing);
            }
            Action::Appends(Who::Checkpointer) => {
                system.word = Word::WithACheckpoint;
                system.checkpointer = At::Appended;
            }
            Action::Appends(who @ Who::Writer(_)) => {
                system.word = Word::WithACommit;
                system.put(who, At::Appended);
            }
            // The tail is in a segment of its own, later than every commit there is.
            Action::Rolls(_) => system.then_the_tail = true,
            Action::LetsGo(who) => {
                match who {
                    Who::Writer(_) => system.publish_a_commit(),
                    Who::Checkpointer => system.checkpoint = Checkpoint::Recorded,
                }
                (system.word, system.lock) = (Word::Clear, Lock::Free);
                system.put(who, At::Idle);
            }
            Action::Notes => {
                // What is noted is the newest commit published, wherever the tail has got to since.
                system.newest_then_noted = system.then_the_commit;
                system.then_the_commit = false;
                system.newer = false;
                system.noted_undurable = system.undurable;
                system.checkpoint = Checkpoint::Noted;
            }
            Action::SyncsTheDataFile => system.checkpoint = Checkpoint::Synced,
            Action::SyncsTheJournal => {
                (system.undurable, system.noted_undurable) = (false, false);
                system.checkpoint = Checkpoint::JournalSynced;
            }
            Action::Publishes => {
                // The checkpoint it had is the previous one, and the one noted is the newest.
                system.before_previous |= system.previous_then_newest;
                system.previous_then_newest = system.newest_then_noted;
                system.newest_then_noted = false;
                system.checkpoint = Checkpoint::Published;
            }
            Action::Syncs => (system.undurable, system.noted_undurable) = (false, false),
            Action::Trims => {
                if self.protocol.trimmed_to_the_previous_checkpoint {
                    system.before_previous = false;
                }
                system.checkpoint = Checkpoint::None;
            }
            Action::Dies(who) => {
                if system.lock == Lock::By(who) {
                    system.lock = Lock::ByTheDead;
                }
                system.put(who, At::Idle);
                if who == Who::Checkpointer {
                    // What it noted and had not published is forgotten: the commit is as any other, and the
                    // newest commit is past the newest checkpoint's if it was past the one noted or that one was.
                    if !matches!(system.checkpoint, Checkpoint::None | Checkpoint::Published) {
                        system.then_the_commit |= system.newest_then_noted;
                        system.newest_then_noted = false;
                        system.newer = true;
                    }
                    system.checkpoint = Checkpoint::None;
                    system.noted_undurable = false;
                }
            }
            Action::TheLockOfTheDeadGoes => system.lock = Lock::Free,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            // A trim that deletes nothing leaves the oldest segment where it was.
            Action::Trims if before.before_previous && !after.before_previous => {
                (ghost.watched, ghost.seen.trimmed) = (false, true);
            }
            Action::Mends(_) if before.word != Word::WithACommit => ghost.seen.mended = true,
            Action::Publishes => ghost.seen.checkpointer_waited = true,
            Action::Mends(_) if before.word == Word::WithACommit => ghost.seen.mended_a_commit = true,
            Action::Rolls(_) => ghost.seen.rolled_within_a_checkpoint |= before.checkpoint != Checkpoint::None,
            _ => {}
        }
        let waits = ALL.iter().any(|who| after.at(*who) == At::Waiting);
        ghost.seen.waited_for_a_holder |= waits && matches!(after.lock, Lock::By(_));
        ghost.seen.waited_for_the_dead |= waits && after.lock == Lock::ByTheDead;
        // The oldest segment is watched from when it is not the only one until it is deleted. The one that is
        // oldest after a deletion is another segment, and is watched from the step after. Only a trim makes an
        // old segment not be there: noting, publishing a checkpoint and a checkpointer's death each move one of
        // the bits to the next and leave whether any is set as it was, and a roll and a commit only set them.
        if !matches!(action, Action::Trims) || before.before_previous == after.before_previous {
            ghost.watched |= after.has_an_old_segment();
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        Spent { deaths: spent.deaths + u8::from(matches!(action, Action::Dies(_))) }
    }
}

/// What is asked, and what must be reached for the answers to mean anything.
pub mod holds {
    use super::{At, State, Who};

    /// The process waits for the writer lock.
    pub fn waits(who: Who) -> impl Fn(&State) -> bool {
        move |state| state.system.at(who) == At::Waiting
    }

    /// The process wants nothing of the lock: it has done what it took it for, or it is dead.
    pub fn is_done(who: Who) -> impl Fn(&State) -> bool {
        move |state| state.system.at(who) == At::Idle
    }

    /// The oldest segment is not the only one, and has not been deleted since that was first so.
    pub fn the_oldest_segment_is_watched(state: &State) -> bool {
        state.ghost.watched
    }

    /// It has been deleted, or it is the only one.
    pub fn the_oldest_segment_is_gone(state: &State) -> bool {
        !state.ghost.watched
    }

    /// A process waited for the lock while another held it, and while the dead did; one mended what a dead writer
    /// left, with a whole record and without; the checkpointer published a checkpoint; the journal rolled inside
    /// a checkpoint; and segments were deleted.
    pub fn everything_was_seen(state: &State) -> bool {
        let seen = state.ghost.seen;
        seen.waited_for_a_holder
            && seen.waited_for_the_dead
            && seen.mended
            && seen.mended_a_commit
            && seen.checkpointer_waited
            && seen.rolled_within_a_checkpoint
            && seen.trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{ALL, Action, Going, Protocol, Who};
    use crate::explore::{Check, Finding};

    const RUN: Going = Going { protocol: Protocol::DESIGN, deaths: 2 };

    /// What a lock promises one that waits for it.
    #[derive(Clone, Copy)]
    enum Locks {
        /// Nothing: one that keeps finding it taken again may wait for ever.
        GivenToWhoeverAsksFirst,
        /// One that waits is given it at some time, however often others take it in between.
        GivenToEachThatWaits,
    }

    /// A check of runs that are fair to each process's steps that are not the taking of the lock, the
    /// checkpointer's trimming among them, to the syncer, and to the system letting go of what the dead held.
    fn fair(model: &Going, locks: Locks) -> Check<'_, Going> {
        let mut check = Check::new(model)
            .fair(|action| matches!(action, Action::Syncs))
            .fair(|action| matches!(action, Action::TheLockOfTheDeadGoes));
        for who in ALL {
            // A process that holds the lock goes on to let it go, and one that does not need it does its own
            // work. Coming to want the lock is a writer's to choose, except that commits do go on: the first
            // writer always comes to want it again.
            let obliged = move |action: &Action| {
                let wanting = matches!(action, Action::Wants(Who::Writer(1)));
                action.of() == Some(who)
                    && !action.gives_the_lock_to(who)
                    && !wanting
                    && !matches!(action, Action::Rolls(_))
            };
            check = check.fair(obliged);
            check = match locks {
                Locks::GivenToWhoeverAsksFirst => check.fair(move |action| action.gives_the_lock_to(who)),
                Locks::GivenToEachThatWaits => check.strongly_fair(move |action| action.gives_the_lock_to(who)),
            };
        }
        check.limit(6_000_000)
    }

    fn asked(model: &Going, locks: Locks) -> Check<'_, Going> {
        let mut check = fair(model, locks);
        for (who, name) in [
            (Who::Writer(0), "the first writer, waiting for the lock, commits or dies"),
            (Who::Writer(1), "the second writer, waiting for the lock, commits or dies"),
            (Who::Checkpointer, "the checkpointer, waiting for the lock, has its record in the journal or dies"),
        ] {
            check = check.leads_to(name, holds::waits(who), holds::is_done(who));
        }
        check.leads_to(
            "the oldest segment is deleted",
            holds::the_oldest_segment_is_watched,
            holds::the_oldest_segment_is_gone,
        )
    }

    /// The property a run without something is asked about, and the round that breaks it.
    fn never(name: &str, model: &Going, locks: Locks) -> (&'static str, Vec<Action>) {
        let report = asked(model, locks).run();
        match &report.finding {
            Finding::Never { property, round, trace } => {
                eprintln!(
                    "progress: {name}: never: {property}, after {} steps and then round {}",
                    trace.steps.len(),
                    round.len()
                );
                (property, round.iter().map(|step| step.0).collect())
            }
            _ => panic!("{name}: {report}"),
        }
    }

    // holds: commit.a-waiting-writer-commits
    // holds: journal.old-end-is-deleted
    #[test]
    fn a_writer_that_waits_commits_and_the_journals_old_end_is_deleted() {
        let report = asked(&RUN, Locks::GivenToEachThatWaits)
            .sometimes("everything that can be waited for was", holds::everything_was_seen)
            .run();
        report.assert_holds();
        eprintln!("progress: for ever: {} states, depth {}", report.states, report.depth);
    }

    /// With a lock that promises a waiter nothing, one writer that commits again and again keeps another from
    /// ever committing, and the checkpointer from its record, and so the journal from being trimmed.
    #[test]
    fn a_lock_that_promises_a_waiter_nothing_keeps_one_waiting_for_ever() {
        let (property, round) = never("locks that promise nothing", &RUN, Locks::GivenToWhoeverAsksFirst);
        assert!(property.contains("waiting for the lock"), "{property}");
        assert!(round.iter().any(|action| matches!(action, Action::Takes(_))), "{round:?}");
    }

    #[test]
    fn a_journal_that_is_not_trimmed_keeps_its_old_end_for_ever() {
        let model =
            Going { protocol: Protocol { trimmed_to_the_previous_checkpoint: false, ..Protocol::DESIGN }, ..RUN };
        let (property, _) = never("no trimming", &model, Locks::GivenToEachThatWaits);
        assert_eq!(property, "the oldest segment is deleted");
    }

    /// A checkpoint is of a durable commit. If the syncer ran only when no writer held or waited for the lock, a
    /// writer that always wants it again would keep every commit undurable: no checkpoint would be noted, and
    /// nothing would be trimmed.
    #[test]
    fn a_syncer_that_waits_for_the_writers_keeps_the_checkpointer_from_its_record() {
        let model = Going { protocol: Protocol { syncs_whatever_the_writers_do: false, ..Protocol::DESIGN }, ..RUN };
        let (property, round) = never("syncs between commits only", &model, Locks::GivenToEachThatWaits);
        assert_eq!(property, "the oldest segment is deleted");
        assert!(!round.iter().any(|action| matches!(action, Action::Publishes)), "{round:?}");
        assert!(!round.iter().any(|action| matches!(action, Action::Syncs)), "{round:?}");
    }

    /// A checkpointer that notes only when nothing committed is undurable waits for a moment that comes and
    /// goes: a writer that commits again after every sync keeps it from ever noting, and nothing is trimmed.
    /// Noting first and waiting for the durable number to reach what was noted waits for a number that only
    /// rises.
    #[test]
    fn a_checkpointer_that_waits_for_everything_to_be_durable_may_never_note() {
        let model = Going { protocol: Protocol { waits_for_what_it_noted: false, ..Protocol::DESIGN }, ..RUN };
        let (property, round) = never("notes only when all is durable", &model, Locks::GivenToEachThatWaits);
        assert_eq!(property, "the oldest segment is deleted");
        assert!(!round.iter().any(|action| matches!(action, Action::Notes)), "{round:?}");
        assert!(round.iter().any(|action| matches!(action, Action::Syncs)), "{round:?}");
    }
}
