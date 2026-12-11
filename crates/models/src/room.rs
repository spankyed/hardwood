//! What a writer knows of the data file's length as it takes the writer lock (W11, `docs/track.md`).
//!
//! The data file's length changes only under the writer lock: a write grows it where it has no room, and a
//! checkpoint cuts off what is free at its end. A grow is handed the length its taker knows, and takes it for the
//! file's (W9): handed one shorter than the file, it sets the file shorter, and cuts off a commit's page. So a taker
//! of the lock must know the length exactly, and until W11 it asked the system as it took the lock, at every write.
//!
//! The rule this model holds: a word of the lock file counts takes of the writer lock. Every taker adds one to it
//! before it does anything else under the lock, as it marks why it took it (D2c), and remembers what it left there. A
//! taker that finds the word as it left it knows nobody has held the lock since its own take, so nobody has changed
//! the length but itself, and it asks nothing. One that finds it moved asks the system, as before. A holder that
//! dies has moved the word already, whatever it did after, so a death is never taken for nobody having been there.
//!
//! The model: one data file whose length is a small number, processes that take the lock, mark, grow or cut the file
//! from the length they know, let it go and die, and a fresh process in a dead one's place, knowing nothing. The lock
//! is the system's: a holder that dies lets it go. A grow sets the file to the length asked, as `set_len` does
//! (`hardwood_sys::Handle::grow_from`): longer than what it was handed, it grows the file from there whatever the
//! file is. A cut sets it shorter than what its taker knows. Where nobody lives the lock file may be laid out again,
//! its words zero.
//!
//! What it leaves out: what is written within the length, which no length change reaches but these; where a cut
//! cuts, which is the space's to say and not the length's, so a cut here is only something that changes the length;
//! the store's own room, which is the length in pages; the journal (W10, which asks only where a record does not
//! fit); and a grow or cut the system refuses, which changes nothing.
//!
//! The mark is two steps where its rule is off: a look at the count, which trusts the length or asks, and a store
//! of the take in it, made before the lock is let go. Its rule is that the two are one, before any change.

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all three.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A taker that finds the count of takes moved since its own asks the system the length.
    pub asks_where_another_took_the_lock: bool,
    /// A taker stores its take in the count as it looks at it, before it changes the length. Without it, it looks
    /// and asks as the rule says, and stores the count only before it lets the lock go.
    pub marks_before_it_changes_the_length: bool,
    /// The lock file is laid out again, its words zero, only where nobody lives (design.md, Group sync; #400). Without
    /// it, it may be laid out where any process is dead.
    pub laid_out_only_where_nobody_lives: bool,
}

impl Protocol {
    /// All three.
    pub const DESIGN: Protocol = Protocol {
        asks_where_another_took_the_lock: true,
        marks_before_it_changes_the_length: true,
        laid_out_only_where_nobody_lives: true,
    };
}

/// How many processes there are.
const PROCESSES: usize = 2;

/// The longest the file is, in whatever a grow adds.
const LONGEST: u8 = 4;

/// A data file, its processes, and how much may happen to them.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// The rules in force.
    pub protocol: Protocol,
    /// Takes of the writer lock in the run.
    pub takes: u8,
    /// Processes that die.
    pub deaths: u8,
}

/// Where a process is with the writer lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum With {
    /// It does not hold it.
    Not,
    /// It holds it and has not looked at the count.
    Taken,
    /// It holds it, has looked at the count and knows the length, and has not stored its take.
    Looked,
    /// It holds it and has stored its take in the count, and knows the length.
    Marked,
}

/// One process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Process {
    alive: bool,
    with: With,
    /// The length it knows, if it knows one.
    known: Option<u8>,
    /// The count of takes as its own last take left it.
    left: Option<u8>,
}

/// A process that has just started: it knows nothing.
const FRESH: Process = Process { alive: true, with: With::Not, known: None, left: None };

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    processes: [Process; PROCESSES],
    /// The file's length.
    length: u8,
    /// Who holds the writer lock.
    holder: Option<usize>,
    /// The lock file's count of takes.
    count: u8,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A grow was handed a length the file did not have.
    handed_wrong: bool,
    /// A take asked nothing.
    asked_nothing: bool,
    /// A take asked, another having taken the lock since.
    asked_after_another: bool,
    /// A grow made the file shorter.
    shortened: bool,
}

/// How much of what [`Room`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    takes: u8,
    deaths: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is which process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It takes the writer lock.
    Take(usize),
    /// It looks at the count and asks the length or does not; marking first, it stores its take with it.
    Mark(usize),
    /// It stores its take in the count, where it did not as it looked.
    Store(usize),
    /// It grows the file one longer than it knows, handing on what it knows.
    Grow(usize),
    /// It cuts the file one shorter than it knows.
    Cut(usize),
    /// It lets the lock go.
    Let(usize),
    /// It dies, letting the lock go if it held it.
    Die(usize),
    /// A process starts in a dead one's place.
    Start(usize),
    /// The lock file is laid out again: where nobody lives, by the rule.
    LayOut,
}

impl Room {
    /// Whether a taker that finds `count` keeps the length it knows, and asks the system nothing: where nobody has
    /// taken the lock since its own take, or where the rule to ask is not in force. One that knows nothing asks.
    fn trusts(&self, process: &Process, count: u8) -> bool {
        process.known.is_some() && (process.left == Some(count) || !self.protocol.asks_where_another_took_the_lock)
    }

    /// Whether a holder may change the length now.
    fn changes(&self, process: &Process) -> bool {
        process.known.is_some() && matches!(process.with, With::Looked | With::Marked)
    }
}

impl Parted for Room {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        // A process that made the file knows its length; one that opened it does not.
        let maker = Process { known: Some(1), ..FRESH };
        let system = System { processes: [maker, FRESH], length: 1, holder: None, count: 0 };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, process) in system.processes.iter().enumerate() {
            if !process.alive {
                actions.push(Action::Start(at));
                continue;
            }
            match process.with {
                With::Not if system.holder.is_none() && spent.takes < self.takes => actions.push(Action::Take(at)),
                With::Not => {}
                With::Taken => actions.push(Action::Mark(at)),
                With::Looked => actions.push(Action::Store(at)),
                With::Marked => actions.push(Action::Let(at)),
            }
            if self.changes(process) {
                if process.known.is_some_and(|known| known < LONGEST) {
                    actions.push(Action::Grow(at));
                }
                if process.known.is_some_and(|known| known > 1) {
                    actions.push(Action::Cut(at));
                }
            }
            if spent.deaths < self.deaths {
                actions.push(Action::Die(at));
            }
        }
        let nobody = system.processes.iter().all(|process| !process.alive);
        let somebody_dead = system.processes.iter().any(|process| !process.alive);
        let may = if self.protocol.laid_out_only_where_nobody_lives { nobody } else { somebody_dead };
        if may && system.count != 0 {
            actions.push(Action::LayOut);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Take(at) => {
                system.holder = Some(at);
                system.processes[at].with = With::Taken;
            }
            Action::Mark(at) => {
                let trusts = self.trusts(&system.processes[at], system.count);
                let process = &mut system.processes[at];
                if !trusts {
                    process.known = Some(system.length);
                }
                process.with = With::Looked;
                if self.protocol.marks_before_it_changes_the_length {
                    system.count += 1;
                    system.processes[at].left = Some(system.count);
                    system.processes[at].with = With::Marked;
                }
            }
            Action::Store(at) => {
                system.count += 1;
                system.processes[at].left = Some(system.count);
                system.processes[at].with = With::Marked;
            }
            Action::Grow(at) => {
                let was = system.processes[at].known.expect("it knows a length");
                system.length = was + 1;
                system.processes[at].known = Some(was + 1);
            }
            Action::Cut(at) => {
                let was = system.processes[at].known.expect("it knows a length");
                system.length = system.length.min(was - 1);
                system.processes[at].known = Some(was - 1);
            }
            Action::Let(at) => {
                system.holder = None;
                system.processes[at].with = With::Not;
            }
            Action::Die(at) => {
                if system.holder == Some(at) {
                    system.holder = None;
                }
                system.processes[at] = Process { alive: false, ..FRESH };
            }
            Action::Start(at) => system.processes[at] = FRESH,
            Action::LayOut => system.count = 0,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Grow(at) => {
                ghost.handed_wrong |= before.processes[at].known != Some(before.length);
                ghost.shortened |= after.length < before.length;
            }
            Action::Mark(at) => {
                let process = &before.processes[at];
                let another = process.left != Some(before.count);
                match (self.trusts(process, before.count), another) {
                    (true, false) => ghost.asked_nothing = true,
                    (false, true) => ghost.asked_after_another = true,
                    _ => {}
                }
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Take(_) => spent.takes += 1,
            Action::Die(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::State;

    /// Every grow is handed the length the file has.
    pub fn a_grow_is_handed_the_length(state: &State) -> bool {
        !state.ghost.handed_wrong
    }

    /// No grow makes the file shorter: no commit's page is cut off by one.
    pub fn no_grow_shortens_the_file(state: &State) -> bool {
        !state.ghost.shortened
    }

    /// A take asked the system nothing, nobody having held the lock since its taker's last.
    pub fn a_take_asks_nothing(state: &State) -> bool {
        state.ghost.asked_nothing
    }

    /// A take asked the system, another having held the lock since its taker's last.
    pub fn a_take_after_another_asks(state: &State) -> bool {
        state.ghost.asked_after_another
    }
}

#[cfg(test)]
mod tests {
    use super::{Protocol, Room, holds};
    use crate::explore::{Check, Finding};

    const RUN: Room = Room { protocol: Protocol::DESIGN, takes: 6, deaths: 2 };

    fn safety(model: &Room) -> Check<'_, Room> {
        Check::new(model)
            .may_end(|_| true)
            .limit(8_000_000)
            .always("a grow is handed the length", holds::a_grow_is_handed_the_length)
            .always("no grow shortens the file", holds::no_grow_shortens_the_file)
    }

    #[test]
    fn a_take_that_finds_the_count_as_it_left_it_knows_the_length() {
        let report = safety(&RUN)
            .sometimes("a take asks nothing", holds::a_take_asks_nothing)
            .sometimes("a take after another's asks", holds::a_take_after_another_asks)
            .run();
        report.assert_holds();
        eprintln!("room: safety: {} states, depth {}", report.states, report.depth);
    }

    /// A taker that trusts what it knew though another took the lock since grows from a length the other changed.
    #[test]
    fn a_take_that_never_asks_again_grows_from_a_length_another_changed() {
        let protocol = Protocol { asks_where_another_took_the_lock: false, ..Protocol::DESIGN };
        let report = safety(&Room { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        eprintln!(
            "room: broken without asking, {property}, in {} steps\n{}",
            trace.steps.len(),
            trace.steps.iter().map(|(action, _)| format!("{action:?}")).collect::<Vec<_>>().join(", ")
        );
    }

    /// A lay-out while a process lives sets the count back to a number its own take left there, and the count says
    /// nobody has taken the lock since though another has.
    #[test]
    fn a_lay_out_while_a_process_lives_is_taken_for_nobody_having_held_the_lock() {
        let protocol = Protocol { laid_out_only_where_nobody_lives: false, ..Protocol::DESIGN };
        let report = safety(&Room { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        eprintln!(
            "room: broken laying out while one lives, {property}, in {} steps\n{}",
            trace.steps.len(),
            trace.steps.iter().map(|(action, _)| format!("{action:?}")).collect::<Vec<_>>().join(", ")
        );
    }

    /// A holder that changes the length before it marks, and dies, leaves the count as the taker before it left it:
    /// that taker takes nobody to have been there.
    #[test]
    fn a_holder_that_changes_the_length_before_it_marks_and_dies_is_taken_for_nobody() {
        let protocol = Protocol { marks_before_it_changes_the_length: false, ..Protocol::DESIGN };
        let report = safety(&Room { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        eprintln!(
            "room: broken changing before the mark, {property}, in {} steps\n{}",
            trace.steps.len(),
            trace.steps.iter().map(|(action, _)| format!("{action:?}")).collect::<Vec<_>>().join(", ")
        );
    }
}
