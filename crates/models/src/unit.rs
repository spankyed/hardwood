//! A unit held across calls (`docs/plan.md`, What v3's write path asks besides): it reads one tracked snapshot
//! without the writer, becomes a write at its first write, and is committed or given up by its caller, one call at
//! a time.
//!
//! A unit begins at S, the newest commit, and reads there with its snapshot's slot, recording what it read. At its
//! first write it takes the writer at W, the newest commit then, and is refused if a commit in (S, W] changed what it
//! read: by the journal's ranges while the journal holds (S, W], and by stamps once it does not, which may refuse a
//! unit whose reads hold, and never pass one whose reads do not. From then it is a write: it reads what the write
//! holds, needs no slot, and holds the writer until it is committed or given up.
//!
//! What the caller holds is a value, not a closure, so three more things can happen to it that a closure rules
//! out. Its snapshot's slot may expire while it is held, and the pages its reads would go to are then another's: its
//! next read is refused, and so is its first write. A second unit of the same thread may write while the first holds
//! the writer: the door borrows the kernel for each call, so the second would wait on a lock its own thread holds,
//! and never return; it is refused instead. And a unit may be dropped with neither a commit nor an abort: it is
//! given up, and lets the writer go.
//!
//! The model: two keys, each absent or holding one of two values; two units of one thread; another process that
//! commits whenever it holds the writer; a journal trimmed past any commit; a slot that expires. Stamps are one leaf
//! over both keys, so a check by stamps says a key changed if any commit since changed either: as coarse as a stamp
//! can be. A read of an expired snapshot is of pages used again, and may give anything.
//!
//! What it leaves out: what a key holds beyond three values, ranges and scans (`tracked.rs` holds a read's ranges
//! to what it touched, and `stamps.rs` what a stamp covers), savepoints, which a unit's rollback undoes inside the
//! write it already is, and the slot protocol itself (`reclaim.rs`).

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// At its first write a unit is refused if a commit after its snapshot changed what it read.
    pub its_reads_are_checked: bool,
    /// Where the journal no longer holds every commit after the snapshot, the check is by stamps; without this it
    /// passes.
    pub past_the_journal_by_stamps: bool,
    /// A unit whose snapshot expired is refused its next read and its first write.
    pub an_expired_snapshot_is_refused: bool,
    /// A unit that writes while another unit of its thread holds the writer is refused, and does not wait.
    pub a_second_writer_of_a_thread_is_refused: bool,
    /// A unit dropped with neither a commit nor an abort is given up, and lets the writer go.
    pub a_dropped_unit_is_given_up: bool,
}

impl Protocol {
    /// All of them.
    pub const DESIGN: Protocol = Protocol {
        its_reads_are_checked: true,
        past_the_journal_by_stamps: true,
        an_expired_snapshot_is_refused: true,
        a_second_writer_of_a_thread_is_refused: true,
        a_dropped_unit_is_given_up: true,
    };
}

/// How many keys there are.
const KEYS: usize = 2;

/// How many units the thread holds.
const UNITS: usize = 2;

/// What a key may hold: none, or one of two values.
const VALUES: u8 = 3;

/// A database, a thread's units over it, and how much may happen to them.
#[derive(Clone, Copy, Debug)]
pub struct Units {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits the other process makes.
    pub commits: u8,
    /// Times the journal is trimmed.
    pub trims: u8,
    /// Snapshots that expire.
    pub expiries: u8,
}

/// Where a unit is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Unit {
    /// Not begun.
    Idle,
    /// Reading at a snapshot: the commit read, whether its slot expired, and the keys read, a bit each.
    Reading { at: u8, expired: bool, read: u8 },
    /// A write, holding the writer: what it wrote of each key.
    Writing { writes: [Option<u8>; KEYS] },
    /// Committed, given up or refused.
    Ended,
}

/// Who holds the writer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    /// One of the thread's units.
    Unit(usize),
    /// The other process, for one commit.
    Other,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// What each commit left, the first being the empty database.
    held: Vec<[u8; KEYS]>,
    /// The keys each commit wrote, a bit each: what its journal record says it changed.
    wrote: Vec<u8>,
    /// The journal holds every commit after this one.
    trimmed: u8,
    writer: Option<Writer>,
    units: [Unit; UNITS],
    /// The thread waits for a writer one of its own units holds.
    hung: bool,
}

impl System {
    fn newest(&self) -> u8 {
        (self.held.len() - 1) as u8
    }
}

/// What the checks keep: what each unit read at its snapshot, and whether a unit became a write over reads that no
/// longer hold.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    seen: [[Option<u8>; KEYS]; UNITS],
    stale: bool,
    /// A unit the journal refused, one stamps refused while its reads held, and one that became a write after
    /// commits it did not read.
    by_the_journal: bool,
    by_stamps_alone: bool,
    after_commits: bool,
}

/// How much of what [`Units`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    trims: u8,
    expiries: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A unit begins at the newest commit.
    Begin(usize),
    /// A unit reads a key at its snapshot; of an expired one, what it reads is the value given.
    Read(usize, usize, u8),
    /// A unit's first write: of a key, a value.
    FirstWrite(usize, usize, u8),
    /// A unit commits.
    Commit(usize),
    /// A unit is given up by its caller.
    Abort(usize),
    /// A unit is dropped with neither.
    Drop(usize),
    /// A unit's snapshot's slot expires.
    Expire(usize),
    /// The other process takes the writer.
    OtherBegins,
    /// It commits a value of a key, and lets the writer go.
    OtherCommits(usize, u8),
    /// The journal is trimmed past this commit.
    Trim(u8),
}

impl Units {
    /// Whether the check at a unit's first write refuses it: what it read, `read`, against the commits in (`at`,
    /// newest]. And whether it was by stamps.
    fn refuses(&self, system: &System, at: u8, read: u8) -> (bool, bool) {
        if !self.protocol.its_reads_are_checked {
            return (false, false);
        }
        let since = usize::from(at) + 1..system.held.len();
        if system.trimmed <= at {
            let changed = system.wrote[since].iter().fold(0, |all, wrote| all | wrote);
            (changed & read != 0, false)
        } else if self.protocol.past_the_journal_by_stamps {
            // One leaf over every key: any commit since stamps it newer.
            (read != 0 && !system.wrote[since].iter().all(|wrote| *wrote == 0), true)
        } else {
            (false, true)
        }
    }

    /// What a unit reads of a key at its snapshot, if it is not expired.
    fn at_snapshot(system: &System, at: u8, key: usize) -> u8 {
        system.held[usize::from(at)][key]
    }
}

impl Parted for Units {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            held: vec![[0; KEYS]],
            wrote: vec![0],
            trimmed: 0,
            writer: None,
            units: [Unit::Idle; UNITS],
            hung: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        // A thread that waits on itself does nothing more.
        if !system.hung {
            for (at, unit) in system.units.iter().enumerate() {
                match *unit {
                    Unit::Idle => actions.push(Action::Begin(at)),
                    Unit::Reading { at: snapshot, expired, read } => {
                        for key in (0..KEYS).filter(|key| read & 1 << key == 0) {
                            if expired && !self.protocol.an_expired_snapshot_is_refused {
                                (0..VALUES).for_each(|value| actions.push(Action::Read(at, key, value)));
                            } else {
                                actions.push(Action::Read(at, key, Self::at_snapshot(system, snapshot, key)));
                            }
                        }
                        // A unit of this thread holds the writer, or none does: another process's write is waited
                        // for, and is not one of these.
                        if !matches!(system.writer, Some(Writer::Other)) {
                            for key in 0..KEYS {
                                (1..VALUES).for_each(|value| actions.push(Action::FirstWrite(at, key, value)));
                            }
                        }
                        actions.extend([Action::Abort(at), Action::Drop(at)]);
                        if !expired && spent.expiries < self.expiries {
                            actions.push(Action::Expire(at));
                        }
                    }
                    Unit::Writing { .. } => actions.extend([Action::Commit(at), Action::Abort(at), Action::Drop(at)]),
                    Unit::Ended => {}
                }
            }
        }
        match system.writer {
            None if spent.commits < self.commits => actions.push(Action::OtherBegins),
            Some(Writer::Other) => {
                for (key, held) in system.held[system.held.len() - 1].iter().enumerate() {
                    (0..VALUES)
                        .filter(|value| value != held)
                        .for_each(|value| actions.push(Action::OtherCommits(key, value)));
                }
            }
            _ => {}
        }
        if spent.trims < self.trims {
            (system.trimmed + 1..=system.newest()).for_each(|past| actions.push(Action::Trim(past)));
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Begin(at) => system.units[at] = Unit::Reading { at: system.newest(), expired: false, read: 0 },
            Action::Read(at, key, _) => {
                let Unit::Reading { expired, read, .. } = &mut system.units[at] else { unreachable!() };
                if *expired && self.protocol.an_expired_snapshot_is_refused {
                    system.units[at] = Unit::Ended;
                } else {
                    *read |= 1 << key;
                }
            }
            Action::FirstWrite(at, key, value) => {
                let Unit::Reading { at: snapshot, expired, read } = system.units[at] else { unreachable!() };
                if expired && self.protocol.an_expired_snapshot_is_refused {
                    system.units[at] = Unit::Ended;
                } else if let Some(Writer::Unit(_)) = system.writer {
                    if self.protocol.a_second_writer_of_a_thread_is_refused {
                        system.units[at] = Unit::Ended;
                    } else {
                        system.hung = true;
                    }
                } else if self.refuses(&system, snapshot, read).0 {
                    system.units[at] = Unit::Ended;
                } else {
                    let mut writes = [None; KEYS];
                    writes[key] = Some(value);
                    system.units[at] = Unit::Writing { writes };
                    system.writer = Some(Writer::Unit(at));
                }
            }
            Action::Commit(at) => {
                let Unit::Writing { writes } = system.units[at] else { unreachable!() };
                let mut held = system.held[system.held.len() - 1];
                let mut wrote = 0;
                for (key, write) in writes.iter().enumerate() {
                    if let Some(value) = write {
                        held[key] = *value;
                        wrote |= 1 << key;
                    }
                }
                system.held.push(held);
                system.wrote.push(wrote);
                system.units[at] = Unit::Ended;
                system.writer = None;
            }
            Action::Abort(at) => {
                if matches!(system.units[at], Unit::Writing { .. }) {
                    system.writer = None;
                }
                system.units[at] = Unit::Ended;
            }
            Action::Drop(at) => {
                if matches!(system.units[at], Unit::Writing { .. }) && self.protocol.a_dropped_unit_is_given_up {
                    system.writer = None;
                }
                system.units[at] = Unit::Ended;
            }
            Action::Expire(at) => {
                let Unit::Reading { expired, .. } = &mut system.units[at] else { unreachable!() };
                *expired = true;
            }
            Action::OtherBegins => system.writer = Some(Writer::Other),
            Action::OtherCommits(key, value) => {
                let mut held = system.held[system.held.len() - 1];
                held[key] = value;
                system.held.push(held);
                system.wrote.push(1 << key);
                system.writer = None;
            }
            Action::Trim(past) => system.trimmed = past,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::Read(at, key, value) if matches!(after.units[at], Unit::Reading { .. }) => {
                ghost.seen[at][key] = Some(value);
            }
            Action::FirstWrite(at, ..) => {
                let Unit::Reading { at: snapshot, read, .. } = before.units[at] else { unreachable!() };
                let newest = before.held[before.held.len() - 1];
                let hold = (0..KEYS).all(|key| ghost.seen[at][key].is_none_or(|seen| seen == newest[key]));
                if matches!(after.units[at], Unit::Writing { .. }) {
                    ghost.stale |= !hold;
                    ghost.after_commits |= hold && before.newest() > snapshot && read != 0;
                } else if before.writer.is_none() {
                    match self.refuses(before, snapshot, read) {
                        (true, false) => ghost.by_the_journal = true,
                        (true, true) if hold => ghost.by_stamps_alone = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::OtherCommits(..) => spent.commits += 1,
            Action::Trim(_) => spent.trims += 1,
            Action::Expire(_) => spent.expiries += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{State, Unit, Writer};

    /// A unit that became a write read what the newest commit holds: as if it had read there, under the writer.
    pub fn a_write_read_what_is_newest(state: &State) -> bool {
        !state.ghost.stale
    }

    /// The thread never waits for a writer one of its own units holds.
    pub fn no_thread_waits_on_itself(state: &State) -> bool {
        !state.system.hung
    }

    /// The writer is held by a unit only while it is a write.
    pub fn only_a_write_holds_the_writer(state: &State) -> bool {
        match state.system.writer {
            Some(Writer::Unit(at)) => matches!(state.system.units[at], Unit::Writing { .. }),
            _ => true,
        }
    }

    /// The journal refused a unit whose reads a commit since changed.
    pub fn refused_by_the_journal(state: &State) -> bool {
        state.ghost.by_the_journal
    }

    /// Stamps refused a unit whose reads held, the journal no longer holding what came after its snapshot.
    pub fn refused_by_stamps_alone(state: &State) -> bool {
        state.ghost.by_stamps_alone
    }

    /// A unit that read became a write after commits it had not read.
    pub fn a_write_after_commits_it_did_not_read(state: &State) -> bool {
        state.ghost.after_commits
    }
}

#[cfg(test)]
mod tests {
    use super::{Protocol, Units, holds};
    use crate::explore::{Check, Finding};

    const RUN: Units = Units { protocol: Protocol::DESIGN, commits: 2, trims: 1, expiries: 1 };

    fn safety(model: &Units) -> Check<'_, Units> {
        Check::new(model)
            .may_end(|_| true)
            .limit(8_000_000)
            .always("a write read what is newest", holds::a_write_read_what_is_newest)
            .always("no thread waits on itself", holds::no_thread_waits_on_itself)
            .always("only a write holds the writer", holds::only_a_write_holds_the_writer)
    }

    // holds: unit.reads-hold
    #[test]
    fn a_unit_that_becomes_a_write_read_what_is_newest() {
        let report = safety(&RUN)
            .sometimes("refused by the journal", holds::refused_by_the_journal)
            .sometimes("refused by stamps alone", holds::refused_by_stamps_alone)
            .sometimes("a write after commits it did not read", holds::a_write_after_commits_it_did_not_read)
            .run();
        report.assert_holds();
        eprintln!("unit: {} states, depth {}", report.states, report.depth);
    }

    fn broken(protocol: Protocol, property: &str) {
        let report = safety(&Units { protocol, ..RUN }).run();
        let Finding::Broken { property: found, trace } = &report.finding else { panic!("{report}") };
        assert_eq!(*found, property, "{report}");
        eprintln!("unit: {property} broken in {} steps", trace.steps.len());
    }

    #[test]
    fn a_unit_whose_reads_are_not_checked_writes_over_what_changed() {
        broken(Protocol { its_reads_are_checked: false, ..Protocol::DESIGN }, "a write read what is newest");
    }

    #[test]
    fn a_check_that_passes_past_the_journal_writes_over_what_changed() {
        broken(Protocol { past_the_journal_by_stamps: false, ..Protocol::DESIGN }, "a write read what is newest");
    }

    #[test]
    fn a_unit_that_reads_an_expired_snapshot_writes_over_what_it_did_not_read() {
        broken(Protocol { an_expired_snapshot_is_refused: false, ..Protocol::DESIGN }, "a write read what is newest");
    }

    #[test]
    fn a_second_writer_of_a_thread_that_waits_waits_for_ever() {
        broken(
            Protocol { a_second_writer_of_a_thread_is_refused: false, ..Protocol::DESIGN },
            "no thread waits on itself",
        );
    }

    #[test]
    fn a_unit_dropped_and_not_given_up_holds_the_writer() {
        broken(Protocol { a_dropped_unit_is_given_up: false, ..Protocol::DESIGN }, "only a write holds the writer");
    }
}
