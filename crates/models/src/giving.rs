//! Giving space back to the system, by punching holes and by cutting the file short, with commits and fills going on.
//!
//! What is free may be punched, and what is free at the end of the file cut off (`docs/design.md`, Giving space back).
//! Neither needs a journal: what is free is read by nothing, and a hole that a loss of power undoes is free again. What
//! can go wrong is giving back what is no longer free by the time it is, since the system calls are not part of any
//! commit. And a file that grows as it is cut short can lose what was grown.
//!
//! - **A hole is punched through a lease** (`linking.rs`): the extent is leased as a value's is, punched outside the
//!   writer lock, and the lease ended. No commit is given it meanwhile.
//! - **Only what is free is leased**, and not what waits: what waits is read yet, by a reader or by a fall back.
//! - **The file is cut short under the writer lock**, which nothing is given out without. Outside it, a commit is given
//!   space past what is left and its pages are cut off.
//! - **No lower than what is leased**, whether or not what is leased is past the end a commit says: a writer fills it
//!   outside the lock.
//! - **The file grows under the writer lock alone.** To grow it is to read how long it is and set it longer, and between
//!   the two another process may have grown it past that: setting it then cuts it short. A commit grows it in its turn,
//!   so a lease past the file's end grows the file as it is taken, and a fill never does. How long the file is and how
//!   far space has been given out are not the same once it has been cut: whoever takes space past its end grows it.
//!
//! What it leaves out: how a commit is made and mended, recoveries (which leave the leases of those attached,
//! `staging.rs`), readers and how long a freed extent waits (`reclaim.rs`: here it waits until something says no holder
//! reads it), and extents of more than one unit. A read of a hole or past the end by a reader that has expired is
//! `reclaim.rs`'s: it checks its slot before it answers.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// What is punched is leased first.
    pub a_hole_is_punched_through_a_lease: bool,
    /// Only what is free is punched or cut off, and not what waits.
    pub what_waits_is_kept: bool,
    /// The file is cut short under the writer lock.
    pub the_file_is_cut_under_the_lock: bool,
    /// It is cut no lower than what is leased.
    pub what_is_leased_is_kept: bool,
    /// The file grows under the writer lock: a lease past its end grows it.
    pub the_file_grows_under_the_lock: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        a_hole_is_punched_through_a_lease: true,
        what_waits_is_kept: true,
        the_file_is_cut_under_the_lock: true,
        what_is_leased_is_kept: true,
        the_file_grows_under_the_lock: true,
    };
}

/// How many extents the file can have.
const EXTENTS: usize = 5;
/// How many processes there are.
const PROCESSES: usize = 3;

/// A data file, three processes, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Giving {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits, each of one page.
    pub commits: u8,
    /// Values filled.
    pub values: u8,
    /// Holes punched.
    pub holes: u8,
    /// Times the file is cut short.
    pub cuts: u8,
}

/// What the newest commit says of an extent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Held {
    Free,
    /// Of this commit, or this value: what is there is read.
    Reached(u8),
    /// Read yet, by a holder of an older commit.
    Waits(u8),
}

/// What a process is doing outside the writer lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Process {
    Idle,
    /// It has leased an extent for a value.
    Leased {
        extent: u8,
        value: u8,
    },
    /// It has read how long the file is, to grow it.
    Grows {
        extent: u8,
        value: u8,
        read: u8,
    },
    /// It has written the value.
    Filled {
        extent: u8,
        value: u8,
    },
    /// It is to punch an extent, leased or not.
    Punches {
        extent: u8,
    },
    /// It is to cut the file to this length.
    Cuts {
        to: u8,
    },
}

/// The space, the file and the processes.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    held: [Held; EXTENTS],
    /// How long the file is.
    len: u8,
    /// What is in each extent of the file: a commit's page, or a value, and zero for nothing.
    bytes: [u8; EXTENTS],
    leased: [bool; EXTENTS],
    processes: [Process; PROCESSES],
    /// What was last written, counting.
    written: u8,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    punched: bool,
    cut: bool,
    /// The file was cut with a fill going on.
    cut_under_a_fill: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    values: u8,
    holes: u8,
    cuts: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. A turn at the writer lock is one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A commit takes an extent, growing the file if it is past its end, and stops using the one before it.
    Commit(u8),
    /// What waits in an extent is read by nobody any more.
    Frees(u8),
    /// A process leases an extent for a value.
    Lease(usize, u8),
    /// It reads how long the file is.
    ReadsLength(usize),
    /// It sets it long enough for its extent.
    SetsLength(usize),
    /// It writes the value.
    Fill(usize),
    /// It links it, and the lease ends.
    Link(usize),
    /// It chooses an extent to punch.
    Choose(usize, u8),
    /// It punches it, and its lease ends.
    Punch(usize),
    /// It chooses how short to cut the file, and cuts it if that is under the lock.
    Cut(usize, u8),
    /// It cuts the file.
    CutNow(usize),
}

impl Giving {
    /// The extents that may be given out: the free ones in the file, and the first past it.
    fn given(system: &System) -> Vec<u8> {
        let free =
            |extent: &u8| system.held[usize::from(*extent)] == Held::Free && !system.leased[usize::from(*extent)];
        let past = (system.len..EXTENTS as u8).find(free);
        (0..system.len).filter(free).chain(past).collect()
    }

    /// Whether an extent may be given back.
    fn gives(&self, system: &System, extent: u8) -> bool {
        let at = usize::from(extent);
        match system.held[at] {
            Held::Free => true,
            Held::Waits(_) => !self.protocol.what_waits_is_kept,
            Held::Reached(_) => false,
        }
    }

    fn write(system: &mut System, extent: u8, what: u8) {
        if extent < system.len {
            system.bytes[usize::from(extent)] = what;
        }
    }

    fn set_length(system: &mut System, len: u8) {
        for at in len..system.len {
            system.bytes[usize::from(at)] = 0;
        }
        system.len = len;
    }
}

impl Parted for Giving {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            held: [Held::Free; EXTENTS],
            len: 0,
            bytes: [0; EXTENTS],
            leased: [false; EXTENTS],
            processes: [Process::Idle; PROCESSES],
            written: 0,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if spent.commits < self.commits {
            actions.extend(Giving::given(system).into_iter().map(Action::Commit));
        }
        for extent in 0..EXTENTS as u8 {
            if matches!(system.held[usize::from(extent)], Held::Waits(_)) {
                actions.push(Action::Frees(extent));
            }
        }
        for (who, process) in system.processes.iter().enumerate() {
            match *process {
                Process::Idle => {
                    if spent.values < self.values {
                        actions.extend(Giving::given(system).into_iter().map(|extent| Action::Lease(who, extent)));
                    }
                    if spent.holes < self.holes {
                        let choose = (0..system.len)
                            .filter(|extent| self.gives(system, *extent) && !system.leased[usize::from(*extent)]);
                        actions.extend(choose.map(|extent| Action::Choose(who, extent)));
                    }
                    if spent.cuts < self.cuts {
                        // To each length past which nothing is kept.
                        for to in 0..system.len {
                            let keeps = (to..EXTENTS as u8).any(|extent| {
                                let leased = system.leased[usize::from(extent)];
                                (extent < system.len && !self.gives(system, extent))
                                    || (leased && self.protocol.what_is_leased_is_kept)
                            });
                            if !keeps {
                                actions.push(Action::Cut(who, to));
                            }
                        }
                    }
                }
                Process::Leased { extent, .. } if extent >= system.len => actions.push(Action::ReadsLength(who)),
                Process::Leased { .. } => actions.push(Action::Fill(who)),
                Process::Grows { .. } => actions.push(Action::SetsLength(who)),
                Process::Filled { .. } => actions.push(Action::Link(who)),
                Process::Punches { .. } => actions.push(Action::Punch(who)),
                Process::Cuts { .. } => actions.push(Action::CutNow(who)),
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Commit(extent) => {
                system.written += 1;
                for held in &mut system.held {
                    if let Held::Reached(what) = *held {
                        *held = Held::Waits(what);
                    }
                }
                if extent >= system.len {
                    Giving::set_length(&mut system, extent + 1);
                }
                let written = system.written;
                Giving::write(&mut system, extent, written);
                system.held[usize::from(extent)] = Held::Reached(written);
            }
            Action::Frees(extent) => system.held[usize::from(extent)] = Held::Free,
            Action::Lease(who, extent) => {
                system.written += 1;
                system.leased[usize::from(extent)] = true;
                if self.protocol.the_file_grows_under_the_lock && extent >= system.len {
                    Giving::set_length(&mut system, extent + 1);
                }
                system.processes[who] = Process::Leased { extent, value: system.written };
            }
            Action::ReadsLength(who) => {
                let Process::Leased { extent, value } = system.processes[who] else { unreachable!("it leased") };
                system.processes[who] = Process::Grows { extent, value, read: system.len };
            }
            Action::SetsLength(who) => {
                let Process::Grows { extent, value, read } = system.processes[who] else { unreachable!("it read") };
                // It is set as what was read says it must be.
                if extent >= read {
                    Giving::set_length(&mut system, extent + 1);
                }
                system.processes[who] = Process::Leased { extent, value };
            }
            Action::Fill(who) => {
                let Process::Leased { extent, value } = system.processes[who] else { unreachable!("it leased") };
                Giving::write(&mut system, extent, value);
                system.processes[who] = Process::Filled { extent, value };
            }
            Action::Link(who) => {
                let Process::Filled { extent, value } = system.processes[who] else { unreachable!("it filled") };
                system.held[usize::from(extent)] = Held::Reached(value);
                system.leased[usize::from(extent)] = false;
                system.processes[who] = Process::Idle;
            }
            Action::Choose(who, extent) => {
                system.leased[usize::from(extent)] = self.protocol.a_hole_is_punched_through_a_lease;
                system.processes[who] = Process::Punches { extent };
            }
            Action::Punch(who) => {
                let Process::Punches { extent } = system.processes[who] else { unreachable!("it chose") };
                Giving::write(&mut system, extent, 0);
                if self.protocol.a_hole_is_punched_through_a_lease {
                    system.leased[usize::from(extent)] = false;
                }
                system.processes[who] = Process::Idle;
            }
            Action::Cut(who, to) => {
                if self.protocol.the_file_is_cut_under_the_lock {
                    Giving::set_length(&mut system, to);
                } else {
                    system.processes[who] = Process::Cuts { to };
                }
            }
            Action::CutNow(who) => {
                let Process::Cuts { to } = system.processes[who] else { unreachable!("it chose") };
                if to < system.len {
                    Giving::set_length(&mut system, to);
                }
                system.processes[who] = Process::Idle;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        ghost.punched |= matches!(action, Action::Punch(_));
        let cut = after.len < before.len;
        ghost.cut |= cut;
        ghost.cut_under_a_fill |=
            cut && before.processes.iter().any(|process| matches!(process, Process::Leased { .. }));
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Commit(_) => spent.commits += 1,
            Action::Lease(..) => spent.values += 1,
            Action::Choose(..) => spent.holes += 1,
            Action::Cut(..) => spent.cuts += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Held, Process, State};

    /// What is read is there: what the newest commit reaches, and what a holder of an older one does.
    pub fn what_is_read_is_there(state: &State) -> bool {
        let system = &state.system;
        system.held.iter().enumerate().all(|(at, held)| match held {
            Held::Reached(what) | Held::Waits(what) => at < usize::from(system.len) && system.bytes[at] == *what,
            Held::Free => true,
        })
    }

    /// What has been filled and is not linked yet is there.
    pub fn what_is_filled_is_there(state: &State) -> bool {
        let system = &state.system;
        system.processes.iter().all(|process| match process {
            Process::Filled { extent, value } => *extent < system.len && system.bytes[usize::from(*extent)] == *value,
            _ => true,
        })
    }

    /// No process is in the middle of anything.
    pub fn at_rest(state: &State) -> bool {
        state.system.processes.iter().all(|process| *process == Process::Idle)
    }

    /// A hole is punched.
    pub fn a_hole_is_punched(state: &State) -> bool {
        state.ghost.punched
    }

    /// The file is cut short while a value is being filled.
    pub fn the_file_is_cut_under_a_fill(state: &State) -> bool {
        state.ghost.cut && state.ghost.cut_under_a_fill
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Giving, Protocol};
    use crate::explore::{Check, Finding};

    const RUN: Giving = Giving { protocol: Protocol::DESIGN, commits: 3, values: 2, holes: 1, cuts: 1 };

    fn check(model: &Giving) -> Check<'_, Giving> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("what is read is there", holds::what_is_read_is_there)
            .always("what is filled is there", holds::what_is_filled_is_there)
    }

    fn broken(rule: impl FnOnce(&mut Protocol)) -> String {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        let report = check(&Giving { protocol, ..RUN }).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("giving: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("giving:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    #[test]
    fn what_is_given_back_is_what_nothing_reads() {
        let sizes = [
            RUN,
            Giving { commits: 2, holes: 2, cuts: 2, ..RUN },
            Giving { commits: 4, values: 1, ..RUN },
            Giving { values: 3, commits: 2, cuts: 2, ..RUN },
            Giving { commits: 4, holes: 2, cuts: 2, ..RUN },
        ];
        for model in sizes {
            let report = check(&model).run();
            report.assert_holds();
            eprintln!("giving: {} states, depth {}", report.states, report.depth);
        }
        check(&RUN)
            .sometimes("a hole is punched", holds::a_hole_is_punched)
            .sometimes("the file is cut under a fill", holds::the_file_is_cut_under_a_fill)
            .run()
            .assert_holds();
    }

    #[test]
    fn a_hole_punched_with_no_lease_is_a_commit_s_page_by_then() {
        assert_eq!(broken(|rules| rules.a_hole_is_punched_through_a_lease = false), "what is read is there");
    }

    #[test]
    fn what_waits_given_back_is_read_yet() {
        assert_eq!(broken(|rules| rules.what_waits_is_kept = false), "what is read is there");
    }

    #[test]
    fn a_file_cut_outside_the_lock_loses_what_was_put_past_where_it_is_cut() {
        assert_eq!(broken(|rules| rules.the_file_is_cut_under_the_lock = false), "what is filled is there");
    }

    #[test]
    fn a_file_cut_lower_than_what_is_leased_loses_what_is_filled() {
        assert_eq!(broken(|rules| rules.what_is_leased_is_kept = false), "what is filled is there");
    }

    #[test]
    fn a_fill_that_grows_the_file_cuts_it_short_under_a_commit() {
        assert_eq!(broken(|rules| rules.the_file_grows_under_the_lock = false), "what is read is there");
    }
}
