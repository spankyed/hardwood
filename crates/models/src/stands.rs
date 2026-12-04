//! Which of the checkpoint records in the journal a recovery may start from, where a recovery has passed one over.
//!
//! A checkpoint's record is appended, synced, and then published in the lock file: only from there are its pages held.
//! A journal says what was appended. One whose record's sync was refused, or whose process was expired by a recovery
//! before it published, is in the journal all the same, and no different to read. A recovery with processes attached
//! does not start from it: it starts from what the session stands on, which the lock file says, and lays out again
//! every page written since. So the pages of the one it passed over are held by nothing and are written over. An open
//! that counts it among the two it tries has one fewer to fall back to, and one that believes it, having read only what
//! was stamped since the one before it, reads pages that are another commit's.
//!
//! So the epoch record every such recovery writes says which checkpoint its session stands on, and **a checkpoint record
//! before an epoch record that stands on an older one is none**. And what is held before the newest is said too, by the
//! checkpoint's record, or by the epoch record if its session stands on that one: the next older that counts may be one
//! nothing holds, and an open that took it for the one before would hold back less than the run before it gave out. What the rest of the rules do is keep every published
//! checkpoint from being made none, and every one that counts held:
//!
//! - A checkpoint is published only if no epoch has begun since its record was appended. Every recovery with processes
//!   attached begins one, so a process it expired publishes none.
//! - A recovery with processes attached that takes what the session stands on leaves what the lock file has before it. A
//!   session that fell back, and has not written, stands on what it took alone, and the journal does not say so yet.
//! - A recovery that falls back stands on what it took, alone: the one that did not verify is not the one before the
//!   next, and is not what the epoch record says. So what a checkpoint whose sync lied costs is made good by falling
//!   back from it: the next to lie is covered as it was.
//! - One is published only over the one its record says is before it: another published since is what is held.
//! - Of the records of one commit, the last counts: an open that fell back from one may take a checkpoint of the commit
//!   again, laid out again.
//! - With none published, the commit the first is being taken of is held from when it is noted. Every other is newer than
//!   the floor as it is taken; before there is any there is no floor, and commits made meanwhile would be given its pages.
//! - Every one that counts is tried, newest first, and then the empty database if the journal is whole. One whose
//!   checkpointer died before it published it counts, and held by nothing is one more that does not verify. All but the
//!   newest are verified whole: of one nothing holds, what was stamped since the one before it can be there and the rest
//!   not.
//!
//! The model: checkpoints of commits, each of which may have its pages written over if nothing holds it: in part, so
//! that what is read of it to verify it as the newest is there, or where that shows. The sync of one data file may lie,
//! which shows once the power is lost. It is asked that an open finds a checkpoint to start from, and never one whose
//! pages are not its own.
//!
//! What it leaves out: how records are appended, read and synced (`journal.rs`), who recovers (`poison.rs`,
//! `session.rs`), and what a page is.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A checkpoint record before an epoch record that stands on an older one is none.
    pub an_epoch_record_says_what_its_session_stands_on: bool,
    /// A checkpoint is published only if no epoch has begun since its record was appended.
    pub none_is_published_across_an_epoch: bool,
    /// A checkpoint record says which is before it as it is appended, and an epoch record which is before the one its
    /// session stands on: that is what is held, and not the next older that counts.
    pub a_record_says_what_is_before: bool,
    /// A checkpoint is published only over the one its record says is before it.
    pub one_is_published_over_what_it_says_is_before_it: bool,
    /// A recovery with processes attached that takes what the session stands on leaves what the lock file has before it.
    pub a_recovery_with_the_attached_leaves_what_is_before: bool,
    /// A recovery that falls back stands on what it took, with none before it.
    pub a_fall_back_stands_on_what_it_took: bool,
    /// The empty database is tried last if the journal is whole, however many count: and not only if fewer than two do.
    pub the_empty_database_is_tried_if_the_journal_is_whole: bool,
    /// Of the records of one commit, the last counts and no other.
    pub the_last_of_a_commit_counts: bool,
    /// With none published, the commit a checkpoint is being taken of is held.
    pub the_first_is_held_as_it_is_taken: bool,
    /// All but the newest are verified whole.
    pub the_others_are_verified_whole: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        an_epoch_record_says_what_its_session_stands_on: true,
        none_is_published_across_an_epoch: true,
        a_record_says_what_is_before: true,
        one_is_published_over_what_it_says_is_before_it: true,
        a_recovery_with_the_attached_leaves_what_is_before: true,
        a_fall_back_stands_on_what_it_took: true,
        the_empty_database_is_tried_if_the_journal_is_whole: true,
        the_last_of_a_commit_counts: true,
        the_first_is_held_as_it_is_taken: true,
        the_others_are_verified_whole: true,
    };
}

/// A journal, a session, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Stands {
    /// The rules in force.
    pub protocol: Protocol,
    /// Checkpoints begun.
    pub checkpoints: u8,
    /// Syncs that fail, each recovered with the processes attached.
    pub failures: u8,
    /// Times every process dies, the power lost or not.
    pub crashes: u8,
    /// Checkpoints whose data file's sync lies.
    pub lies: u8,
    /// More of them, once a recovery has fallen back from one.
    pub more_lies: u8,
    /// Epochs begun in the middle of a session.
    pub epochs: u8,
    /// Checkpointers that die.
    pub deaths: u8,
    /// Checkpoints taken at once, at most two.
    pub at_once: usize,
}

/// What has become of a checkpoint's pages.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Pages {
    /// They are its own.
    Whole,
    /// Some are written over, and none that is read to verify it as the newest.
    Partly,
    /// Some are written over, or are not on the medium, and it shows.
    Gone,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Record {
    Checkpoint {
        /// The commit it is of: the first is 1.
        of: u8,
        /// The newest as it was appended.
        before: u8,
        pages: Pages,
        /// Its sync lied, which shows once the power is lost.
        lied: bool,
        /// A recovery has laid out again what it was made of: nothing holds it.
        passed_over: bool,
    },
    Epoch {
        stands_on: u8,
        before: u8,
    },
}

/// A checkpointer, past its record.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Taking {
    of: u8,
    before: u8,
    synced: bool,
    /// The generation it attached under, and the epoch its record was appended in.
    generation: u8,
    epoch: u8,
}

/// The journal, the lock file's words, and a checkpointer.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    journal: Vec<Record>,
    /// How many of its records are on the medium.
    synced: u8,
    /// The newest commit.
    committed: u8,
    newest: u8,
    previous: u8,
    /// With none published, the first commit one was taken of.
    first: u8,
    /// The newest that was ever published.
    newest_published: u8,
    /// Whether records of the journal have been trimmed: the empty database is no place to start then.
    trimmed: bool,
    poisoned: bool,
    generation: u8,
    epoch: u8,
    /// The session's epoch is begun.
    begun: bool,
    taking: [Option<Taking>; 2],
    /// Every process is dead.
    down: bool,
    refused: bool,
    /// A recovery has fallen back from a checkpoint that had been published.
    fell_back: bool,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A recovery took a checkpoint whose pages are not its own.
    wrong: bool,
    /// An open fell back.
    fell_back: bool,
    /// An open had a record to leave out that an epoch record makes none.
    left_out: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    checkpoints: u8,
    failures: u8,
    crashes: u8,
    lies: u8,
    epochs: u8,
    deaths: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A process begins the session's epoch, or the next.
    Epoch,
    /// A checkpoint is taken as far as its record, its data file's sync lying or not.
    Append {
        /// Which checkpointer.
        who: usize,
        /// Whether a commit is made for it to be of, or it is of one there is.
        commits: bool,
        /// It lied.
        lies: bool,
    },
    /// A checkpointer's sync of its record.
    Sync(usize),
    /// It publishes.
    Publish(usize),
    /// It goes no further: it died, or found it may not publish.
    Stops(usize),
    /// A sync fails: the checkpointer's of its record, or another's of anything.
    Fails,
    /// A recovery with the processes attached, so many of the journal's records there to be read.
    Recover(u8),
    /// A checkpoint nothing holds has its pages written over: in part, or where it shows.
    WrittenOver(u8, bool),
    /// Every process dies, so many of the journal's records being left.
    Crash(u8, bool),
    /// A process opens the database.
    Open,
}

/// What a recovery makes of the checkpoints it reads.
struct Took {
    /// The checkpoint taken, and what has become of its pages; none, for the empty database.
    taken: Option<(u8, Pages)>,
    newest: u8,
    before: u8,
    refused: bool,
    left_out: bool,
}

impl Stands {
    /// The checkpoint a recovery takes, of those no newer than `to`.
    fn take(&self, system: &System, to: u8) -> Took {
        let none = |at: usize, of: u8| {
            system.journal[at..].iter().any(|record| {
                let Record::Epoch { stands_on, .. } = *record else { return false };
                self.protocol.an_epoch_record_says_what_its_session_stands_on && stands_on < of
            })
        };
        let mut counted: Vec<(u8, Pages, u8)> = Vec::new();
        let mut left_out = false;
        for (at, record) in system.journal.iter().enumerate() {
            if let Record::Checkpoint { of, before, pages, .. } = *record
                && of <= to
            {
                if none(at, of) {
                    left_out = true;
                } else {
                    match counted.iter().position(|(other, ..)| *other == of) {
                        Some(other) if self.protocol.the_last_of_a_commit_counts => {
                            counted[other] = (of, pages, before);
                        }
                        Some(_) => {}
                        None => counted.push((of, pages, before)),
                    }
                }
            }
        }
        counted.sort_by_key(|(of, ..)| core::cmp::Reverse(*of));
        let at = |at: usize| counted.get(at).map_or(0, |(of, ..)| *of);
        let said = counted.first().map_or(0, |(newest, _, before)| {
            // Its own record, or an epoch record after it: whichever is the later.
            let said = system.journal.iter().rev().find_map(|record| match *record {
                Record::Epoch { stands_on, before } => (stands_on == *newest).then_some(before),
                Record::Checkpoint { of, .. } => (of == *newest).then_some(*before),
            });
            said.unwrap_or(*before)
        });
        let verifies = |at: usize, pages: Pages| match pages {
            Pages::Whole => true,
            Pages::Partly => at == 0 || !self.protocol.the_others_are_verified_whole,
            Pages::Gone => false,
        };
        let taken = counted.iter().enumerate().find(|(at, (_, pages, _))| verifies(*at, *pages));
        Took {
            taken: taken.map(|(_, (of, pages, _))| (*of, *pages)),
            newest: at(0),
            before: if self.protocol.a_record_says_what_is_before { said } else { at(1) },
            refused: taken.is_none()
                && (system.trimmed
                    || (!self.protocol.the_empty_database_is_tried_if_the_journal_is_whole && counted.len() > 1)),
            left_out,
        }
    }

    fn recovered(&self, system: &mut System, attached: bool) {
        let to = if attached { system.newest } else { u8::MAX };
        let stood = (system.newest, system.previous);
        let took = self.take(system, to);
        if took.refused {
            system.refused = true;
            return;
        }
        let from = took.taken.map_or(0, |(of, _)| of);
        // What was published is there to fall back from, and was the newest.
        system.fell_back |= from != took.newest && took.newest == system.newest_published;
        (system.newest, system.previous) =
            match from == took.newest || !self.protocol.a_fall_back_stands_on_what_it_took {
                true => (took.newest, took.before),
                false => (from, 0),
            };
        if attached && from == stood.0 && self.protocol.a_recovery_with_the_attached_leaves_what_is_before {
            system.previous = stood.1;
        }
        for record in &mut system.journal {
            if let Record::Checkpoint { of, passed_over, .. } = record {
                *passed_over |= *of > from;
            }
        }
    }

    /// What nothing from may be reused: the checkpoint before the newest, the newest with none before it, or with none
    /// at all the first commit one was taken of.
    fn floor(system: &System) -> u8 {
        [system.previous, system.newest, system.first].into_iter().find(|of| *of != 0).unwrap_or(0)
    }

    /// Whether nothing holds a checkpoint's pages.
    fn unheld(&self, system: &System, of: u8, passed_over: bool) -> bool {
        let nothing_is_held = system.newest == 0 && !self.protocol.the_first_is_held_as_it_is_taken;
        passed_over || of < Stands::floor(system) || nothing_is_held
    }

    fn may_publish(&self, system: &System, taking: Taking) -> bool {
        taking.synced
            && taking.of > system.newest
            && (taking.before == system.newest || !self.protocol.one_is_published_over_what_it_says_is_before_it)
            && (taking.epoch == system.epoch || !self.protocol.none_is_published_across_an_epoch)
    }
}

impl Parted for Stands {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            journal: Vec::new(),
            synced: 0,
            committed: 0,
            newest: 0,
            previous: 0,
            first: 0,
            newest_published: 0,
            trimmed: false,
            poisoned: false,
            generation: 0,
            epoch: 0,
            begun: false,
            taking: [None; 2],
            down: false,
            refused: false,
            fell_back: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if system.refused {
            return actions;
        }
        if system.down {
            return vec![Action::Open];
        }
        let left = system.synced..=system.journal.len() as u8;
        if spent.crashes < self.crashes {
            actions.push(Action::Crash(system.journal.len() as u8, false));
            actions.extend(left.clone().map(|left| Action::Crash(left, true)));
        }
        for (who, taking) in system.taking.iter().enumerate() {
            let Some(taking) = *taking else { continue };
            // One a recovery expired is told it is when it next asks, and goes no further; and any may die.
            if self.may_publish(system, taking) {
                actions.push(Action::Publish(who));
            }
            let cannot = taking.synced && !self.may_publish(system, taking);
            if cannot || taking.generation != system.generation || spent.deaths < self.deaths {
                actions.push(Action::Stops(who));
            }
            // The sync is outside the lock, and is made whatever has become of the session.
            if !taking.synced {
                actions.push(Action::Sync(who));
            }
        }
        if system.poisoned {
            actions.extend(left.map(Action::Recover));
            return actions;
        }
        if spent.failures < self.failures {
            actions.push(Action::Fails);
        }
        if !system.begun || spent.epochs < self.epochs {
            actions.push(Action::Epoch);
        }
        let idle = system.taking[..self.at_once].iter().position(Option::is_none);
        if let Some(who) = idle
            && spent.checkpoints < self.checkpoints
        {
            let mut append = |lies: bool| {
                actions.push(Action::Append { who, commits: true, lies });
                // One is of a commit newer than the newest's.
                if system.committed > system.newest {
                    actions.push(Action::Append { who, commits: false, lies });
                }
            };
            append(false);
            let may_lie = spent.lies < self.lies || (system.fell_back && spent.lies < self.lies + self.more_lies);
            if may_lie {
                append(true);
            }
        }
        // Pages are reused by commits, and the session's epoch is begun before its first.
        if system.begun {
            for (at, record) in system.journal.iter().enumerate() {
                if let Record::Checkpoint { of, pages, passed_over, .. } = *record
                    && pages != Pages::Gone
                    && self.unheld(system, of, passed_over)
                {
                    actions.push(Action::WrittenOver(at as u8, true));
                    if pages == Pages::Whole {
                        actions.push(Action::WrittenOver(at as u8, false));
                    }
                }
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Epoch => {
                system.journal.push(Record::Epoch { stands_on: system.newest, before: system.previous });
                system.synced = system.journal.len() as u8;
                system.epoch += 1;
                system.begun = true;
            }
            Action::Append { who, commits, lies } => {
                system.committed += u8::from(commits);
                let of = system.committed;
                if system.first == 0 {
                    system.first = of;
                }
                system.journal.push(Record::Checkpoint {
                    of,
                    before: system.newest,
                    pages: Pages::Whole,
                    lied: lies,
                    passed_over: false,
                });
                let before = system.newest;
                system.taking[who] =
                    Some(Taking { of, before, synced: false, generation: system.generation, epoch: system.epoch });
            }
            Action::Sync(who) => {
                // What it syncs is what is there of the journal.
                system.synced = system.journal.len() as u8;
                if let Some(taking) = &mut system.taking[who] {
                    taking.synced = true;
                }
            }
            Action::Publish(who) => {
                let taking = system.taking[who].take().expect("one is being taken");
                (system.newest, system.previous) = (taking.of, system.newest);
                system.newest_published = taking.of;
                // Whole segments are trimmed: all of what may be, here.
                let below = system.previous;
                if below > 0 {
                    let mut at = 0;
                    let mut gone = 0;
                    system.journal.retain(|record| {
                        at += 1;
                        let keeps = !matches!(record, Record::Checkpoint { of, .. } if *of < below);
                        gone += u8::from(!keeps && at <= system.synced);
                        keeps
                    });
                    system.synced -= gone;
                    system.trimmed = true;
                }
            }
            Action::Stops(who) => system.taking[who] = None,
            Action::Fails => system.poisoned = true,
            Action::Recover(left) => {
                system.journal.truncate(usize::from(left));
                self.recovered(&mut system, true);
                if system.refused {
                    return system;
                }
                system.journal.push(Record::Epoch { stands_on: system.newest, before: system.previous });
                system.synced = system.journal.len() as u8;
                system.epoch += 1;
                system.generation += 1;
                (system.begun, system.poisoned) = (true, false);
            }
            Action::WrittenOver(at, shows) => {
                if let Record::Checkpoint { pages, .. } = &mut system.journal[usize::from(at)] {
                    *pages = if shows { Pages::Gone } else { Pages::Partly };
                }
            }
            Action::Crash(left, power) => {
                system.journal.truncate(usize::from(left));
                if power {
                    system.synced = system.journal.len() as u8;
                    for record in &mut system.journal {
                        if let Record::Checkpoint { pages, lied, .. } = record
                            && *lied
                        {
                            *pages = Pages::Gone;
                        }
                    }
                }
                system.down = true;
                system.taking = [None; 2];
            }
            Action::Open => {
                (system.down, system.poisoned, system.begun) = (false, false, false);
                (system.generation, system.first) = (0, 0);
                self.recovered(&mut system, false);
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, _after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        let took = match *action {
            Action::Open => self.take(before, u8::MAX),
            Action::Recover(left) => {
                let mut read = before.clone();
                read.journal.truncate(usize::from(left));
                self.take(&read, before.newest)
            }
            _ => return ghost,
        };
        ghost.wrong |= took.taken.is_some_and(|(_, pages)| pages != Pages::Whole);
        ghost.fell_back |= took.taken.is_some_and(|(of, _)| of != took.newest);
        ghost.left_out |= took.left_out;
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Append { lies, .. } => {
                spent.checkpoints += 1;
                spent.lies += u8::from(lies);
            }
            Action::Fails => spent.failures += 1,
            Action::Crash(..) => spent.crashes += 1,
            Action::Epoch => spent.epochs += 1,
            Action::Stops(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Pages, Record, State};

    /// A recovery finds a checkpoint to start from.
    pub fn a_recovery_finds_a_checkpoint(state: &State) -> bool {
        !state.system.refused
    }

    /// No recovery starts from a checkpoint whose pages are not its own.
    pub fn no_recovery_starts_from_what_is_written_over(state: &State) -> bool {
        !state.ghost.wrong
    }

    /// What a session stands on, and what is held before it, is in the journal and is whole, but for what its own sync
    /// lied about.
    pub fn what_a_session_stands_on_is_whole(state: &State) -> bool {
        let system = &state.system;
        let whole = |stands_on: u8| {
            stands_on == 0
                || system.journal.iter().any(|record| match record {
                    Record::Checkpoint { of, pages, lied, .. } => *of == stands_on && (*pages == Pages::Whole || *lied),
                    Record::Epoch { .. } => false,
                })
        };
        system.down || system.refused || (whole(system.newest) && whole(system.previous))
    }

    /// Anything may be the last.
    pub fn at_rest(_state: &State) -> bool {
        true
    }

    /// A recovery falls back.
    pub fn a_recovery_falls_back(state: &State) -> bool {
        state.ghost.fell_back
    }

    /// A recovery leaves out a record that an epoch record makes none.
    pub fn a_record_is_left_out(state: &State) -> bool {
        state.ghost.left_out
    }

    /// Two checkpoints are published.
    pub fn two_are_published(state: &State) -> bool {
        state.system.previous > 0
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Protocol, Stands};
    use crate::explore::{Check, Finding};

    const RUN: Stands = Stands {
        protocol: Protocol::DESIGN,
        checkpoints: 4,
        failures: 1,
        crashes: 2,
        lies: 1,
        more_lies: 0,
        epochs: 1,
        deaths: 1,
        at_once: 1,
    };

    const AT_ONCE: Stands = Stands { checkpoints: 4, failures: 0, crashes: 1, lies: 0, epochs: 1, at_once: 2, ..RUN };

    const AGAIN: Stands = Stands { more_lies: 1, failures: 0, epochs: 3, deaths: 0, ..RUN };

    fn check(model: &Stands) -> Check<'_, Stands> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(12_000_000)
            .always("a recovery finds a checkpoint", holds::a_recovery_finds_a_checkpoint)
            .always("what a session stands on is whole", holds::what_a_session_stands_on_is_whole)
            .always("no recovery starts from what is written over", holds::no_recovery_starts_from_what_is_written_over)
    }

    const AGAIN_AND_FAILS: Stands = Stands { failures: 1, deaths: 1, checkpoints: 3, ..AGAIN };

    /// Which of the first two it breaks, the third being there to be broken first.
    fn refused_or_wrong(rule: impl FnOnce(&mut Protocol), bounds: Stands) -> String {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        let model = Stands { protocol, ..bounds };
        let report = Check::new(&model)
            .may_end(holds::at_rest)
            .limit(12_000_000)
            .always("a recovery finds a checkpoint", holds::a_recovery_finds_a_checkpoint)
            .always("no recovery starts from what is written over", holds::no_recovery_starts_from_what_is_written_over)
            .run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("stands: broken: {property}, in {} steps", trace.steps.len());
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    fn broken(rule: impl FnOnce(&mut Protocol), bounds: Stands) -> String {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        let report = check(&Stands { protocol, ..bounds }).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("stands: broken: {property}, in {} steps", trace.steps.len());
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    fn holds_over(sizes: &[Stands]) {
        for model in sizes {
            let report = check(model).run();
            report.assert_holds();
            eprintln!("stands: {} states, depth {}", report.states, report.depth);
        }
    }

    // holds: recovery.finds-what-was-published
    #[test]
    fn every_open_finds_a_checkpoint_that_is_whole() {
        // All that may happen once; two recoveries with the processes attached; a second lie, once the first has been
        // fallen back from; and two taken at once.
        let sizes = [
            Stands { checkpoints: 3, ..RUN },
            Stands { failures: 2, crashes: 1, checkpoints: 3, ..RUN },
            Stands { checkpoints: 3, ..AGAIN },
            AT_ONCE,
            Stands { failures: 1, lies: 1, checkpoints: 3, ..AT_ONCE },
        ];
        holds_over(&sizes);
        check(&Stands { checkpoints: 3, ..RUN })
            .sometimes("a recovery falls back", holds::a_recovery_falls_back)
            .sometimes("a record is left out", holds::a_record_is_left_out)
            .sometimes("two are published", holds::two_are_published)
            .run()
            .assert_holds();
    }

    #[test]
    #[ignore = "a minute: about 21 million states"]
    fn every_open_finds_a_checkpoint_that_is_whole_of_more() {
        holds_over(&[RUN, AGAIN, AGAIN_AND_FAILS]);
    }

    /// A checkpoint's record is refused its sync and the session recovered; its pages are written over, all but what is
    /// stamped since the one before it; every process dies, and the next to open believes it.
    #[test]
    fn a_checkpoint_a_recovery_passed_over_is_believed_where_nothing_says_so() {
        let found = refused_or_wrong(|rules| rules.an_epoch_record_says_what_its_session_stands_on = false, RUN);
        assert_eq!(found, "no recovery starts from what is written over");
    }

    /// A checkpoint's sync lies, an open falls back from it, and one is taken of the same commit: the next to lie falls back
    /// to what the first left.
    #[test]
    fn the_first_record_of_a_commit_hides_the_one_taken_of_it_again() {
        let found = refused_or_wrong(|rules| rules.the_last_of_a_commit_counts = false, AGAIN);
        assert_eq!(found, "a recovery finds a checkpoint");
    }

    /// Another is published between a checkpoint's record and its publishing.
    #[test]
    fn one_published_over_another_than_it_says_is_before_it_has_that_taken_for_held() {
        let found = broken(|rules| rules.one_is_published_over_what_it_says_is_before_it = false, AT_ONCE);
        assert_eq!(found, "what a session stands on is whole");
    }

    /// A checkpointer dies before it publishes, and the next is the first published: an open has the other as held.
    #[test]
    fn the_next_older_that_counts_is_taken_for_held() {
        let found = broken(|rules| rules.a_record_says_what_is_before = false, RUN);
        assert_eq!(found, "what a session stands on is whole");
    }

    /// An epoch begins between a checkpoint's record and its publishing, standing on none. The next checkpoint's sync
    /// lies, and the one before it is none by the epoch record, though it was published and the journal trimmed to it.
    #[test]
    fn a_checkpoint_published_across_an_epoch_is_none_and_its_journal_is_trimmed() {
        let found = refused_or_wrong(|rules| rules.none_is_published_across_an_epoch = false, RUN);
        assert_eq!(found, "a recovery finds a checkpoint");
    }

    /// An open falls back, and a sync fails before the session has written: the recovery has what was before the one fallen
    /// back to as held, which nothing has been holding.
    #[test]
    fn a_recovery_with_the_attached_that_reads_what_is_before_takes_what_nothing_holds() {
        let found = broken(|rules| rules.a_recovery_with_the_attached_leaves_what_is_before = false, RUN);
        assert_eq!(found, "what a session stands on is whole");
    }

    /// A checkpoint's sync lies and an open falls back from it. Kept as the one before the next, the next to lie has
    /// none before it.
    #[test]
    fn a_checkpoint_fallen_back_from_and_kept_is_all_the_next_has_before_it() {
        let found = refused_or_wrong(|rules| rules.a_fall_back_stands_on_what_it_took = false, AGAIN);
        assert_eq!(found, "a recovery finds a checkpoint");
    }

    /// A checkpointer dies between its record and publishing it. The next is the first published, and nothing holds the
    /// other: where its sync lied, both fail, and the empty database, whose journal is all there, is not tried.
    #[test]
    fn one_never_published_hides_the_empty_database_where_two_are_enough() {
        let found = refused_or_wrong(|rules| rules.the_empty_database_is_tried_if_the_journal_is_whole = false, RUN);
        assert_eq!(found, "a recovery finds a checkpoint");
    }

    /// Before there is a checkpoint nothing is held: commits made as the first is taken write over its pages, and it is
    /// published, and the next has it before it.
    #[test]
    fn the_first_checkpoint_not_held_as_it_is_taken_is_published_written_over() {
        let found = refused_or_wrong(|rules| rules.the_first_is_held_as_it_is_taken = false, RUN);
        assert_ne!(found, "holds");
        assert!(
            ["a recovery finds a checkpoint", "no recovery starts from what is written over"].contains(&found.as_str())
        );
    }

    /// A checkpointer dies before publishing, and what of it is read to verify it as the newest would be is there yet.
    #[test]
    fn one_never_published_and_not_verified_whole_is_believed() {
        let found = refused_or_wrong(|rules| rules.the_others_are_verified_whole = false, RUN);
        assert_eq!(found, "no recovery starts from what is written over");
    }
}
