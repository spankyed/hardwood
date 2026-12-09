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
//! - **What is durable**: a sync makes every commit so far durable, and every cursor as it is. A failed sync's
//!   recovery may lose every commit after those: the cursors are what they were, since what moved them is lost too,
//!   and what a consumer read before and has not yet stored is of commits that are gone. A number is not given again.
//! - **The trim** of a checkpoint, which keeps from the newest commit; from the commit after the oldest cursor, if
//!   that is older; but never more than [`CAP`] commits.
//! - **An end**: a consumer that is done for good removes its cursor, in a commit, from where it read it, and reads no
//!   more. The end is refused, and the consumer reads its cursor again, if the cursor is elsewhere now. An end is a
//!   commit like any: a recovery that loses it puts the cursor back as it was durable, and the journal is kept for it
//!   again, up to the cap, though its consumer is gone. A consumer that needs the journal let go waits for its end to
//!   be durable.
//!
//! The claims: no consumer processes a commit twice; none passes a commit without processing it or rebuilding past
//! it; none has stored what it derived from a commit that was lost; none is told to rebuild while its cursor is
//! within the cap; no trim keeps the journal for a consumer whose end the database holds; and an end a recovery
//! loses puts the cursor back. The first holds by the cursor being written with what was derived, which the model
//! takes as one step. The second needs the read to say when the journal does not hold everything after the cursor,
//! and the rebuild to read the tree in the write that stores the cursor. The third needs a cursor never to be put at
//! a commit that was lost: the write that would is given up, and the consumer reads again. The fourth needs the trim
//! to keep the journal for the cursors. The fifth needs an end to remove the cursor, and not to put it back at none:
//! a cursor at none is the oldest there is, and the journal would be kept for it, up to the cap, for good. The sixth
//! needs a recovery to put every cursor back as it was durable, an end it lost among them.
//!
//! What it leaves out: how a consumer reads (the kernel's `Hold::changes`), what it derives, and a death, which
//! loses only what a consumer had read and not yet committed: it reads again from its cursor.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A read says the journal does not hold every commit after the cursor, and gives nothing, when that is so.
    pub a_read_says_when_it_is_behind: bool,
    /// A trim keeps the journal from the commit after the oldest cursor, up to the cap.
    pub a_trim_keeps_the_journal_for_the_cursors: bool,
    /// A consumer told it is behind rebuilds from the tree as the write that stores its cursor reads it, not as of
    /// the read that told it: the cursor is put at the newest commit as of that write, which is what it rebuilt from.
    pub a_rebuild_reads_in_the_write_that_stores_it: bool,
    /// A cursor is not put at a commit that was lost: the write is given up, with what was derived.
    pub a_cursor_is_not_put_at_a_lost_commit: bool,
    /// A cursor is moved from where its consumer read it, and the write given up if it is elsewhere now: lost with
    /// what was derived beside it, or moved by another of the same consumer.
    pub a_cursor_is_moved_from_where_it_was_read: bool,
    /// An end removes the cursor, and does not put it back at none.
    pub an_end_removes_the_cursor: bool,
    /// A recovery puts every cursor back as it was durable, an end it loses among them: a cursor is a row of the
    /// database, lost with the commit that moved or removed it.
    pub a_recovery_puts_the_cursors_back: bool,
}

impl Protocol {
    /// All of them.
    pub const DESIGN: Protocol = Protocol {
        a_read_says_when_it_is_behind: true,
        a_trim_keeps_the_journal_for_the_cursors: true,
        a_rebuild_reads_in_the_write_that_stores_it: true,
        a_cursor_is_not_put_at_a_lost_commit: true,
        a_cursor_is_moved_from_where_it_was_read: true,
        an_end_removes_the_cursor: true,
        a_recovery_puts_the_cursors_back: true,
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
    /// Recoveries that lose what is not durable.
    pub losses: u8,
    /// Ends each consumer may try in the run.
    pub ends: u8,
}

/// What a consumer has read and not yet committed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Read {
    /// Nothing.
    None,
    /// The commits from `first` to `last`, the cursor being `cursor` when it read.
    /// `lost` is what was lost before it read.
    Given { cursor: u8, first: u8, last: u8, lost: u16 },
    /// That the journal does not hold every commit after its cursor, the newest commit being `at` when it read.
    Behind { at: u8, cursor: u8 },
    /// Its cursor, which it is to end.
    Ending { cursor: u8 },
}

/// What the journal, the database and the consumers hold: everything a step can read.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The newest commit.
    committed: u8,
    /// The first commit whose record is kept.
    kept_from: u8,
    /// Each consumer's cursor, as the database holds it: the last commit it processed, 0 for none, and nothing once
    /// it is ended.
    cursors: [Option<u8>; CONSUMERS],
    read: [Read; CONSUMERS],
    /// The consumers that ended and are gone, which read no more.
    gone: [bool; CONSUMERS],
    /// The newest commit that is durable, and each cursor as of it.
    durable: u8,
    durable_cursors: [Option<u8>; CONSUMERS],
    /// The commits that were lost, a bit each.
    lost: u16,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// The commits each consumer has processed or rebuilt past, a bit each.
    covered: [u16; CONSUMERS],
    /// Those of them that are durable: what a loss leaves.
    covered_durably: [u16; CONSUMERS],
    /// A consumer stored what it derived from a commit that was lost.
    derived_from_lost: bool,
    /// A write was given up for a cursor at a lost commit.
    given_up: bool,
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
    /// The consumers whose end the database holds, and those whose end is durable: what a loss leaves.
    ended: [bool; CONSUMERS],
    ended_durably: [bool; CONSUMERS],
    /// A trim kept the journal for a consumer whose end the database holds.
    kept_for_the_ended: bool,
    /// An end was refused, its cursor elsewhere.
    end_refused: bool,
    /// A recovery lost an end and left the cursor gone.
    lost_end_kept: bool,
    /// A recovery lost an end.
    end_lost: bool,
    /// A trim was made with a consumer ended.
    trimmed_past_an_end: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    reads: [u8; CONSUMERS],
    losses: u8,
    ends: [u8; CONSUMERS],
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
    /// It commits what it derived, with its cursor, or its end.
    Commits(usize),
    /// It reads its cursor, to end it.
    Ends(usize),
    /// A sync makes everything so far durable.
    Sync,
    /// A recovery loses everything that is not.
    Lose,
}

/// The commits from `first` to `last`, a bit each.
fn bits(first: u8, last: u8) -> u16 {
    (first..=last).fold(0, |all, commit| all | (1 << commit))
}

impl Feed {
    /// Whether what a consumer read is stored: not if its cursor is no longer where it read it, or would be at a
    /// commit that was lost.
    fn stored(&self, system: &System, consumer: usize) -> bool {
        let (read_at, last) = match system.read[consumer] {
            Read::None => return true,
            Read::Given { cursor, first, last, .. } => (cursor, (first <= last).then_some(last)),
            Read::Behind { cursor, .. } | Read::Ending { cursor } => (cursor, None),
        };
        let moved = Some(read_at) != system.cursors[consumer] && self.protocol.a_cursor_is_moved_from_where_it_was_read;
        let lost = last.is_some_and(|last| system.lost & 1 << last != 0);
        !moved && !(lost && self.protocol.a_cursor_is_not_put_at_a_lost_commit)
    }

    /// The first commit a trim keeps, given the cursors there are.
    fn trimmed_from(&self, committed: u8, cursors: impl Iterator<Item = u8>) -> u8 {
        let from = committed.max(1);
        match cursors.min() {
            Some(oldest) if self.protocol.a_trim_keeps_the_journal_for_the_cursors => {
                let capped = (committed + 1).saturating_sub(CAP).max(1);
                from.min((oldest + 1).max(capped))
            }
            _ => from,
        }
    }
}

impl Parted for Feed {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            committed: 0,
            kept_from: 1,
            cursors: [Some(0); CONSUMERS],
            read: [Read::None; CONSUMERS],
            gone: [false; CONSUMERS],
            durable: 0,
            durable_cursors: [Some(0); CONSUMERS],
            lost: 0,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if spent.commits < self.commits {
            actions.push(Action::Commit);
        }
        actions.push(Action::Trim);
        let cursors_as_durable = system.cursors == system.durable_cursors;
        // What is durable matters only while something may be lost.
        if spent.losses < self.losses && (system.durable < system.committed || !cursors_as_durable) {
            actions.extend([Action::Sync, Action::Lose]);
        }
        for consumer in 0..CONSUMERS {
            match system.read[consumer] {
                _ if system.gone[consumer] => {}
                Read::None => {
                    if spent.reads[consumer] < self.reads {
                        actions.push(Action::Reads(consumer));
                    }
                    if spent.ends[consumer] < self.ends && system.cursors[consumer].is_some() {
                        actions.push(Action::Ends(consumer));
                    }
                }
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
                if self.losses > 0 {
                    system.durable = system.committed;
                    system.durable_cursors = system.cursors;
                }
                let from = self.trimmed_from(system.committed, system.cursors.iter().flatten().copied());
                system.kept_from = system.kept_from.max(from);
            }
            Action::Reads(consumer) => {
                let cursor = system.cursors[consumer].unwrap_or(0);
                let behind = system.kept_from > cursor + 1;
                system.read[consumer] = if behind && self.protocol.a_read_says_when_it_is_behind {
                    Read::Behind { at: system.committed, cursor }
                } else {
                    // What the journal holds after the cursor.
                    Read::Given {
                        cursor,
                        first: (cursor + 1).max(system.kept_from),
                        last: system.committed,
                        lost: system.lost,
                    }
                };
            }
            Action::Sync => {
                system.durable = system.committed;
                system.durable_cursors = system.cursors;
            }
            Action::Lose => {
                system.lost |= bits(system.durable + 1, system.committed);
                if self.protocol.a_recovery_puts_the_cursors_back {
                    system.cursors = system.durable_cursors;
                }
            }
            Action::Commits(consumer) => {
                system.cursors[consumer] = match system.read[consumer] {
                    _ if !self.stored(&system, consumer) => system.cursors[consumer],
                    Read::Given { last, cursor, .. } => Some(last.max(cursor)),
                    // The newest commit as of the write that stores the cursor: what the rebuild read, if it read
                    // in that write.
                    Read::Behind { .. } => Some(system.committed),
                    Read::Ending { .. } => {
                        system.gone[consumer] = true;
                        if self.protocol.an_end_removes_the_cursor { None } else { Some(0) }
                    }
                    Read::None => system.cursors[consumer],
                };
                system.read[consumer] = Read::None;
            }
            Action::Ends(consumer) => {
                let cursor = system.cursors[consumer].expect("only a consumer with a cursor ends it");
                system.read[consumer] = Read::Ending { cursor };
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::Reads(consumer) => {
                let cursor = before.cursors[consumer].unwrap_or(0);
                let within = before.committed.saturating_sub(cursor) <= CAP;
                ghost.sent_back |= matches!(after.read[consumer], Read::Behind { .. }) && within;
            }
            Action::Commits(consumer) => {
                match before.read[consumer] {
                    _ if !self.stored(before, consumer) => ghost.given_up = true,
                    Read::Given { first, last, lost, .. } if first <= last => {
                        // What was lost before it read is not in what it was given.
                        let given = bits(first, last) & !lost;
                        ghost.derived_from_lost |= before.lost & given != 0;
                        ghost.twice |= ghost.covered[consumer] & given != 0;
                        ghost.covered[consumer] |= given;
                        ghost.processed = true;
                    }
                    Read::Ending { .. } => ghost.ended[consumer] = true,
                    Read::Behind { at, .. } => {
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
                ghost.end_refused |=
                    matches!(before.read[consumer], Read::Ending { .. }) && !self.stored(before, consumer);
                let cursor = after.cursors[consumer].unwrap_or(0);
                let wanted = bits(1, cursor) & !after.lost;
                ghost.passed |= cursor > 0 && ghost.covered[consumer] & wanted != wanted;
            }
            Action::Trim => {
                // What a trim keeps for the consumers whose end the database does not hold.
                let left = (0..CONSUMERS).filter(|&consumer| !ghost.ended[consumer]);
                let cursors = left.map(|consumer| before.cursors[consumer].unwrap_or(0));
                let from = before.kept_from.max(self.trimmed_from(before.committed, cursors));
                ghost.kept_for_the_ended |= after.kept_from < from;
                ghost.trimmed_past_an_end |= ghost.ended.contains(&true) && before.committed > CAP;
                (ghost.covered_durably, ghost.ended_durably) = (ghost.covered, ghost.ended);
            }
            Action::Sync => (ghost.covered_durably, ghost.ended_durably) = (ghost.covered, ghost.ended),
            Action::Lose => {
                for consumer in 0..CONSUMERS {
                    let lost = ghost.ended[consumer] && !ghost.ended_durably[consumer];
                    ghost.end_lost |= lost;
                    ghost.lost_end_kept |= lost && after.cursors[consumer].is_none();
                }
                (ghost.covered, ghost.ended) = (ghost.covered_durably, ghost.ended_durably);
            }
            Action::Commit | Action::Ends(_) => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Commit => spent.commits += 1,
            Action::Reads(consumer) => spent.reads[consumer] += 1,
            Action::Lose => spent.losses += 1,
            Action::Ends(consumer) => spent.ends[consumer] += 1,
            Action::Trim | Action::Commits(_) | Action::Sync => {}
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

    /// No consumer has stored what it derived from a commit that was lost.
    pub fn nothing_derived_is_of_a_lost_commit(state: &State) -> bool {
        !state.ghost.derived_from_lost
    }

    /// A write was given up for a cursor at a lost commit.
    pub fn a_write_was_given_up(state: &State) -> bool {
        state.ghost.given_up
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

    /// No trim keeps the journal for a consumer whose end the database holds.
    pub fn no_trim_keeps_the_journal_for_the_ended(state: &State) -> bool {
        !state.ghost.kept_for_the_ended
    }

    /// A trim was made past the cap with a consumer ended.
    pub fn a_trim_passed_an_end(state: &State) -> bool {
        state.ghost.trimmed_past_an_end
    }

    /// An end was refused, its cursor elsewhere.
    pub fn an_end_was_refused(state: &State) -> bool {
        state.ghost.end_refused
    }

    /// A recovery that loses an end puts the cursor back as it was durable.
    pub fn an_end_lost_puts_the_cursor_back(state: &State) -> bool {
        !state.ghost.lost_end_kept
    }

    /// A recovery lost an end.
    pub fn an_end_was_lost(state: &State) -> bool {
        state.ghost.end_lost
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
            .always("nothing derived is of a lost commit", holds::nothing_derived_is_of_a_lost_commit)
            .always("a consumer within the cap is never sent back", holds::a_consumer_within_the_cap_is_never_sent_back)
            .always("no trim keeps the journal for the ended", holds::no_trim_keeps_the_journal_for_the_ended)
            .always("an end lost puts the cursor back", holds::an_end_lost_puts_the_cursor_back)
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

    const RUN: Feed = Feed { protocol: Protocol::DESIGN, commits: 6, reads: 4, losses: 0, ends: 0 };
    /// With a recovery that loses what is not durable.
    const LOSING: Feed = Feed { commits: 4, reads: 2, losses: 1, ..RUN };

    fn without(rule: impl FnOnce(&mut Protocol)) -> Feed {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Feed { protocol, ..LOSING }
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

    // holds: feed.passes-nothing
    #[test]
    fn a_feed_whose_commits_may_be_lost_processes_each_that_was_not_once_and_keeps_nothing_of_those_that_were() {
        for model in [LOSING, Feed { commits: 3, reads: 2, losses: 2, ..RUN }] {
            let report = check(&model)
                .sometimes("a consumer processed", holds::a_consumer_processed)
                .sometimes("a write was given up", holds::a_write_was_given_up)
                .run();
            report.assert_holds();
            eprintln!("feed: {} losses: {} states, depth {}", model.losses, report.states, report.depth);
        }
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

    /// A consumer's cursor is lost with what it derived beside it, and it goes on from the cursor it remembers: what
    /// it derived up to there is never derived again.
    #[test]
    fn a_cursor_moved_from_where_it_no_longer_is_passes_commits_unseen() {
        let model = without(|rules| rules.a_cursor_is_moved_from_where_it_was_read = false);
        assert_eq!(broken(&model), "no commit is passed unseen");
    }

    /// A consumer reads a commit that is published and not durable, a recovery loses it, and the consumer stores what
    /// it derived from it with its cursor there.
    #[test]
    fn a_cursor_put_at_a_lost_commit_keeps_what_was_derived_from_it() {
        let model = without(|rules| rules.a_cursor_is_not_put_at_a_lost_commit = false);
        assert_eq!(broken(&model), "nothing derived is of a lost commit");
    }

    /// Consumers that end, which may be lost with what else was not durable.
    const ENDING: Feed = Feed { commits: 4, reads: 2, losses: 0, ends: 1, ..RUN };

    // holds: feed.passes-nothing
    #[test]
    fn a_consumer_that_ends_holds_back_no_trim_and_the_others_pass_nothing() {
        let report = check(&ENDING)
            .sometimes("a trim passed an end", holds::a_trim_passed_an_end)
            .sometimes("a consumer processed", holds::a_consumer_processed)
            .run();
        report.assert_holds();
        eprintln!("feed: ends: {} states, depth {}", report.states, report.depth);
    }

    // holds: feed.passes-nothing
    #[test]
    fn an_end_lost_with_what_was_not_durable_is_refused_where_its_cursor_went_back() {
        let model = Feed { commits: 3, losses: 1, ends: 2, ..ENDING };
        let report = check(&model)
            .sometimes("an end was refused", holds::an_end_was_refused)
            .sometimes("an end was lost", holds::an_end_was_lost)
            .sometimes("a trim passed an end", holds::a_trim_passed_an_end)
            .run();
        report.assert_holds();
        eprintln!("feed: ends and a loss: {} states, depth {}", report.states, report.depth);
    }

    /// A recovery that loses an end and leaves the cursors as they were before it leaves the end's cursor removed, though
    /// the commit that removed it is gone: a recovery of a database restores its rows as they were durable, and a
    /// cursor is a row.
    #[test]
    fn a_recovery_that_leaves_an_end_it_lost_keeps_the_cursor_removed() {
        let protocol = Protocol { a_recovery_puts_the_cursors_back: false, ..Protocol::DESIGN };
        let model = Feed { protocol, commits: 3, losses: 1, ends: 2, ..ENDING };
        assert_eq!(broken(&model), "an end lost puts the cursor back");
    }

    /// An end that puts the cursor back at none leaves the oldest cursor there is: every trim after keeps the
    /// journal for a consumer that is gone, up to the cap.
    #[test]
    fn an_end_that_puts_the_cursor_at_none_keeps_the_journal_for_the_gone() {
        let protocol = Protocol { an_end_removes_the_cursor: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Feed { protocol, ..ENDING }), "no trim keeps the journal for the ended");
    }
}
