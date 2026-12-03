//! The journal as a feed: consumers that read the commits after a cursor and keep the cursor in the commit that holds
//! what they derived, and a trim that keeps the journal for them, up to a cap.
//!
//! `docs/design.md` (Change detection) has a consumer store the sequence number it has processed in the same commit
//! as what it derived, which is exactly-once processing; and a journal segment kept until every registered cursor
//! has passed it, up to a size cap, a consumer past the cap told so and rebuilding from the tree. What the model
//! keeps of that:
//!
//! - **The journal**: commits numbered from 1, the records kept from some commit on. A trim moves where they are
//!   kept from, never back.
//! - **Two consumers**, each with a cursor in the database: the last commit it processed. A consumer reads, and is
//!   given either every commit after its cursor, or is told the journal no longer holds them all. It then processes
//!   what it was given and puts its cursor at the last, or rebuilds from the tree and puts its cursor at the newest
//!   commit, in one commit. The rebuild reads the tree inside that commit's write, so the newest commit it names is
//!   the one it read: a rebuild read from a snapshot taken before the write, and a cursor put at the newest commit
//!   as of the write, pass every commit made between the two. A consumer's own commits are left out: they are
//!   commits like any, which it is given in turn and passes over.
//! - **The trim** of a checkpoint, which keeps from the newest commit; from the commit after the oldest cursor, if
//!   that is older; but never more than [`CAP`] commits.
//!
//! The claims: no consumer processes a commit twice; none passes a commit without processing it or rebuilding past
//! it; and none is told to rebuild while its cursor is within the cap. The first holds by the cursor being written
//! with what was derived, which the model takes as one step. The second needs the read to say when the journal does
//! not hold everything after the cursor, and the rebuild to read the tree in the write that stores the cursor. The
//! third needs the trim to keep the journal for the cursors.
//!
//! What it leaves out: how a consumer reads (the kernel's `Hold::changes`), what it derives, and a death, which
//! loses only what a consumer had read and not yet committed: it reads again from its cursor.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all three.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A read says the journal does not hold every commit after the cursor, and gives nothing, when that is so.
    pub a_read_says_when_it_is_behind: bool,
    /// A trim keeps the journal from the commit after the oldest cursor, up to the cap.
    pub a_trim_keeps_the_journal_for_the_cursors: bool,
    /// A consumer told it is behind rebuilds from the tree as the write that stores its cursor reads it, not as of
    /// the read that told it: the cursor is put at the newest commit as of that write, which is what it rebuilt from.
    pub a_rebuild_reads_in_the_write_that_stores_it: bool,
}

impl Protocol {
    /// All three.
    pub const DESIGN: Protocol = Protocol {
        a_read_says_when_it_is_behind: true,
        a_trim_keeps_the_journal_for_the_cursors: true,
        a_rebuild_reads_in_the_write_that_stores_it: true,
    };
}

/// How many commits a trim keeps at most for the cursors.
pub const CAP: u8 = 2;

/// How many consumers there are.
pub const CONSUMERS: usize = 2;

/// A feed and its consumers, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Feed {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made in the run.
    pub commits: u8,
    /// Reads each consumer makes in the run.
    pub reads: u8,
}

/// What a consumer has read and not yet committed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Read {
    /// Nothing.
    None,
    /// The commits from `first` to `last`, the cursor being `cursor` when it read.
    Given { cursor: u8, first: u8, last: u8 },
    /// That the journal does not hold every commit after its cursor, the newest commit being `at` when it read.
    Behind { at: u8 },
}

/// What the journal, the database and the consumers hold: everything a step can read.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The newest commit.
    committed: u8,
    /// The first commit whose record is kept.
    kept_from: u8,
    /// Each consumer's cursor, as the database holds it: the last commit it processed, 0 for none.
    cursors: [u8; CONSUMERS],
    read: [Read; CONSUMERS],
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// The commits each consumer has processed or rebuilt past, a bit each.
    covered: [u16; CONSUMERS],
    /// A consumer processed a commit it had processed before.
    twice: bool,
    /// A consumer put its cursor past a commit it neither processed nor rebuilt past.
    passed: bool,
    /// A consumer was told to rebuild with its cursor within the cap of the newest commit.
    sent_back: bool,
    /// A consumer rebuilt.
    rebuilt: bool,
    /// A consumer processed commits it was given.
    processed: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    reads: [u8; CONSUMERS],
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is the consumer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A commit is made.
    Commit,
    /// A checkpoint trims the journal.
    Trim,
    /// A consumer reads after its cursor.
    Reads(usize),
    /// It commits what it derived, with its cursor.
    Commits(usize),
}

/// The commits from `first` to `last`, a bit each.
fn bits(first: u8, last: u8) -> u16 {
    (first..=last).fold(0, |all, commit| all | (1 << commit))
}

impl Parted for Feed {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System { committed: 0, kept_from: 1, cursors: [0; CONSUMERS], read: [Read::None; CONSUMERS] };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if spent.commits < self.commits {
            actions.push(Action::Commit);
        }
        actions.push(Action::Trim);
        for consumer in 0..CONSUMERS {
            match system.read[consumer] {
                Read::None if spent.reads[consumer] < self.reads => actions.push(Action::Reads(consumer)),
                Read::None => {}
                _ => actions.push(Action::Commits(consumer)),
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Commit => system.committed += 1,
            Action::Trim => {
                // A checkpoint keeps from the newest commit; for the cursors, from the commit after the oldest, but
                // not more than the cap.
                let mut from = system.committed.max(1);
                if self.protocol.a_trim_keeps_the_journal_for_the_cursors {
                    let oldest = system.cursors.iter().min().copied().unwrap_or(0) + 1;
                    let capped = (system.committed + 1).saturating_sub(CAP).max(1);
                    from = from.min(oldest.max(capped));
                }
                system.kept_from = system.kept_from.max(from);
            }
            Action::Reads(consumer) => {
                let cursor = system.cursors[consumer];
                let behind = system.kept_from > cursor + 1;
                system.read[consumer] = if behind && self.protocol.a_read_says_when_it_is_behind {
                    Read::Behind { at: system.committed }
                } else {
                    // What the journal holds after the cursor.
                    Read::Given { cursor, first: (cursor + 1).max(system.kept_from), last: system.committed }
                };
            }
            Action::Commits(consumer) => {
                system.cursors[consumer] = match system.read[consumer] {
                    Read::Given { last, cursor, .. } => last.max(cursor),
                    // The newest commit as of the write that stores the cursor: what the rebuild read, if it read
                    // in that write.
                    Read::Behind { .. } => system.committed,
                    Read::None => system.cursors[consumer],
                };
                system.read[consumer] = Read::None;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::Reads(consumer) => {
                let cursor = before.cursors[consumer];
                let within = before.committed.saturating_sub(cursor) <= CAP;
                ghost.sent_back |= matches!(after.read[consumer], Read::Behind { .. }) && within;
            }
            Action::Commits(consumer) => {
                match before.read[consumer] {
                    Read::Given { first, last, .. } if first <= last => {
                        let given = bits(first, last);
                        ghost.twice |= ghost.covered[consumer] & given != 0;
                        ghost.covered[consumer] |= given;
                        ghost.processed = true;
                    }
                    Read::Behind { at } => {
                        // The tree it rebuilt from: as the write reads it, or as of the read that told it.
                        let read = if self.protocol.a_rebuild_reads_in_the_write_that_stores_it {
                            before.committed
                        } else {
                            at
                        };
                        ghost.covered[consumer] |= bits(1, read);
                        ghost.rebuilt = true;
                    }
                    _ => {}
                }
                let cursor = after.cursors[consumer];
                ghost.passed |= cursor > 0 && ghost.covered[consumer] & bits(1, cursor) != bits(1, cursor);
            }
            Action::Commit | Action::Trim => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Commit => spent.commits += 1,
            Action::Reads(consumer) => spent.reads[consumer] += 1,
            Action::Trim | Action::Commits(_) => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Read, State};

    /// No consumer processes a commit twice.
    pub fn each_commit_is_processed_once(state: &State) -> bool {
        !state.ghost.twice
    }

    /// No consumer's cursor passes a commit it neither processed nor rebuilt past.
    pub fn no_commit_is_passed_unseen(state: &State) -> bool {
        !state.ghost.passed
    }

    /// No consumer is told to rebuild while its cursor is within the cap of the newest commit.
    pub fn a_consumer_within_the_cap_is_never_sent_back(state: &State) -> bool {
        !state.ghost.sent_back
    }

    /// Nothing is read and not committed.
    pub fn at_rest(state: &State) -> bool {
        state.system.read.iter().all(|read| *read == Read::None)
    }

    /// A consumer rebuilt, its cursor past the cap.
    pub fn a_consumer_rebuilt(state: &State) -> bool {
        state.ghost.rebuilt
    }

    /// A consumer processed commits it was given.
    pub fn a_consumer_processed(state: &State) -> bool {
        state.ghost.processed
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Feed, Protocol};
    use crate::explore::{Check, Finding};

    fn check(model: &Feed) -> Check<'_, Feed> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(4_000_000)
            .always("each commit is processed once", holds::each_commit_is_processed_once)
            .always("no commit is passed unseen", holds::no_commit_is_passed_unseen)
            .always("a consumer within the cap is never sent back", holds::a_consumer_within_the_cap_is_never_sent_back)
    }

    fn broken(model: &Feed) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("feed: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("feed:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Feed = Feed { protocol: Protocol::DESIGN, commits: 6, reads: 4 };

    fn without(rule: impl FnOnce(&mut Protocol)) -> Feed {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Feed { protocol, ..RUN }
    }

    // holds: feed.passes-nothing
    #[test]
    fn a_feed_with_cursors_processes_each_commit_once_and_sends_back_only_past_the_cap() {
        let report = check(&RUN)
            .sometimes("a consumer rebuilt", holds::a_consumer_rebuilt)
            .sometimes("a consumer processed", holds::a_consumer_processed)
            .run();
        report.assert_holds();
        eprintln!("feed: {} states, depth {}", report.states, report.depth);
    }

    /// A trim passes a consumer's cursor, and its read, not saying so, gives what the journal still holds: the
    /// consumer puts its cursor past commits it never saw.
    #[test]
    fn a_read_that_does_not_say_it_is_behind_passes_commits_unseen() {
        let model = without(|rules| rules.a_read_says_when_it_is_behind = false);
        assert_eq!(broken(&model), "no commit is passed unseen");
    }

    /// A trim that keeps only from the newest commit passes a cursor one commit behind it, and that consumer is
    /// sent to rebuild though it was well within the cap.
    #[test]
    fn a_trim_that_does_not_keep_the_journal_for_the_cursors_sends_consumers_back() {
        let model = without(|rules| rules.a_trim_keeps_the_journal_for_the_cursors = false);
        assert_eq!(broken(&model), "a consumer within the cap is never sent back");
    }

    /// A consumer told it is behind rebuilds from a snapshot of that moment, a commit is made, and its write puts
    /// the cursor at the newest commit as of the write: the commit made between is passed unseen.
    #[test]
    fn a_rebuild_read_before_the_write_that_stores_it_passes_commits_unseen() {
        let model = without(|rules| rules.a_rebuild_reads_in_the_write_that_stores_it = false);
        assert_eq!(broken(&model), "no commit is passed unseen");
    }
}
