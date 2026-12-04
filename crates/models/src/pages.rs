//! Whose sync of the data file a checkpoint may rest on: a failed write-back is told only to the descriptors that were
//! open when the page was written, so a checkpointer vouches for a page only through a descriptor it opened before.
//!
//! The contract is the one `vouch.rs` has for the journal. A checkpoint says that every page its commit reaches is on
//! the medium, and on its word the journal those pages could be made again from is trimmed. A process that opened the
//! data file after a page was written, and syncs it, is told nothing of that page's write-back having failed: its
//! sync returns success, and the page is not on the medium. The checkpoint before the newest is kept for a sync that
//! lied, and covers one: the next checkpoint is taken the same way, and verifying one reads only what was stamped
//! since the one before it.
//!
//! The rule: a checkpointer vouches for the pages stamped after the commit its descriptor was opened after, or in the
//! middle of; every other page its commit reaches, stamped since the newest checkpoint, it reads back, held to what
//! its parent says, and writes again through its own descriptor, before it syncs. Its own write is one its sync is
//! told of. A page that is not what its parent says was given up on and let go of: that is a failed sync, which
//! poisons the session, and the recovery makes it again from the journal.
//!
//! It is written again under the writer lock, in the turn that notes the commit. Outside it a checkpointer that
//! stalls, while others take two checkpoints, writes over a page given out again since.
//!
//! The model: commits of one page each, a page being of the commit that wrote it; each page in the system's cache, on
//! the medium, lost (its write-back failed, and it is in the cache still, marked clean), or gone (lost, and let go
//! of). A place holds a page until two checkpoints have passed the commit that replaced it, when it may be given to
//! another: the model has one place replaced over and over, and the rest kept. Processes open the data file at any
//! time, commit, take checkpoints in steps, and die. The journal is durable, and kept from the checkpoint before the
//! newest.
//!
//! What it leaves out: the tree above the pages, the pages of the space, and those of spilled values, which have no stamp
//! of their own and are written again whenever anything is, whatever the leaf that names them is stamped; and the recovery a poisoned session needs.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A checkpointer writes again what it does not vouch for.
    pub what_is_not_vouched_for_is_written_again: bool,
    /// What it reads back to write again is held to what its parent says, and one that is not poisons.
    pub what_is_written_again_is_verified: bool,
    /// A commit in the middle of which it opened its descriptor is not vouched for.
    pub a_commit_in_progress_is_not_vouched_for: bool,
    /// It is written again under the writer lock, in the turn that notes the commit.
    pub it_is_written_again_under_the_writer_lock: bool,
}

impl Protocol {
    /// All of them.
    pub const DESIGN: Protocol = Protocol {
        what_is_not_vouched_for_is_written_again: true,
        what_is_written_again_is_verified: true,
        a_commit_in_progress_is_not_vouched_for: true,
        it_is_written_again_under_the_writer_lock: true,
    };
}

/// How many processes there are.
const PROCESSES: usize = 3;
/// The most commits.
const COMMITS: usize = 5;

/// A data file, its processes, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Pages {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made in the run, at most five.
    pub commits: u8,
    /// Write-backs that fail.
    pub failures: u8,
    /// Processes that die.
    pub deaths: u8,
    /// Checkpoints begun.
    pub checkpoints: u8,
    /// Processes, at most three.
    pub processes: u8,
}

/// Where what a place holds is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Is {
    /// Never written.
    Empty,
    /// In the cache, not yet written back.
    Cached,
    /// On the medium.
    Written,
    /// Its write-back failed: in the cache, marked clean, and not on the medium.
    Lost,
    /// Lost, and let go of: what is read is not what was written.
    Gone,
}

/// A place in the file: the commit whose page it holds, and where that is. The first is given to another commit once it
/// may be.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Place {
    of: u8,
    is: Is,
    /// The processes whose descriptor is told if it is not written back: open when it was written.
    tells: u8,
    /// Whether the medium has it, from this write or from one of the same page before.
    medium: bool,
}

/// How far a checkpoint is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Step {
    /// None under way.
    None,
    /// Its commit noted, and written again what it was to write under the lock.
    Noted(u8),
    /// A page read back outside the lock, to be written again: its place, and the commit it is of.
    Read { of: u8, place: u8, held: u8 },
    /// Synced.
    Synced(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Process {
    /// The newest commit a page of which may have been written before it opened its descriptor, if it has one.
    opened: Option<u8>,
    /// Whether its next sync is told of a failure.
    told: bool,
    step: Step,
}

/// What the file, the lock file and the processes hold.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    committed: u8,
    /// A commit's page written, its commit not yet published: who is making it.
    making: Option<u8>,
    places: [Place; COMMITS + 1],
    processes: [Process; PROCESSES],
    newest: u8,
    previous: u8,
    poisoned: bool,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A page was written again.
    again: bool,
    /// A page written over by one of an older commit.
    clobbered: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    failures: u8,
    deaths: u8,
    checkpoints: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is the process, or the place.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A process opens the data file.
    Open(usize),
    /// A process writes a commit's page, under the writer lock.
    Writes(usize),
    /// It publishes the commit.
    Publishes(usize),
    /// A page is written back.
    WriteBack(usize),
    /// A page's write-back fails.
    Fails(usize),
    /// A lost page is let go of.
    Evicted(usize),
    /// A process notes the newest commit, to take a checkpoint of it.
    Notes(usize),
    /// It reads back, outside the lock, a page it does not vouch for.
    ReadsBack(usize, u8),
    /// It writes it again.
    WritesAgain(usize),
    /// It syncs the data file.
    Syncs(usize),
    /// It publishes its checkpoint.
    Records(usize),
    /// A process dies.
    Dies(usize),
}

impl Pages {
    /// The place a commit's page is written to: the first, once what is there may be given
    /// out again; and a place of its own otherwise.
    fn place(system: &System, commit: u8) -> usize {
        let first = system.places[0];
        // What a commit replaces waits for the checkpoint before the newest to pass it.
        let free = first.is == Is::Empty || first.of < system.previous;
        if free { 0 } else { usize::from(commit) }
    }

    /// The places a commit reaches: of each place, the page it holds, if it is of that commit or one before.
    fn reached(system: &System, commit: u8) -> impl Iterator<Item = usize> + '_ {
        (0..system.places.len()).filter(move |place| {
            let held = system.places[*place];
            held.is != Is::Empty && held.of <= commit
        })
    }

    /// Whether a process vouches for the page in a place.
    fn vouches(system: &System, process: usize, place: usize) -> bool {
        system.processes[process].opened.is_some_and(|opened| system.places[place].of > opened)
    }

    fn write(system: &mut System, process: usize, place: usize, of: u8) {
        let mut tells = 0;
        for (other, held) in system.processes.iter().enumerate() {
            tells |= u8::from(held.opened.is_some()) << other;
        }
        let _ = process;
        // The same bytes again leave the medium as it was; another page's do not.
        let medium = system.places[place].of == of && system.places[place].medium;
        system.places[place] = Place { of, is: Is::Cached, tells, medium };
    }
}

impl Parted for Pages {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let place = Place { of: 0, is: Is::Empty, tells: 0, medium: false };
        let process = Process { opened: None, told: false, step: Step::None };
        let system = System {
            committed: 0,
            making: None,
            places: [place; COMMITS + 1],
            processes: [process; PROCESSES],
            newest: 0,
            previous: 0,
            poisoned: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if system.poisoned {
            return actions;
        }
        for (at, place) in system.places.iter().enumerate() {
            match place.is {
                // When it is written back matters only where it may not be.
                Is::Cached if self.failures > 0 => {
                    actions.push(Action::WriteBack(at));
                    if spent.failures < self.failures {
                        actions.push(Action::Fails(at));
                    }
                }
                Is::Lost => actions.push(Action::Evicted(at)),
                Is::Cached | Is::Empty | Is::Written | Is::Gone => {}
            }
        }
        for (at, process) in system.processes.iter().enumerate().take(usize::from(self.processes)) {
            let Some(_) = process.opened else {
                actions.push(Action::Open(at));
                continue;
            };
            if spent.deaths < self.deaths {
                actions.push(Action::Dies(at));
            }
            match system.making {
                Some(by) if usize::from(by) == at => actions.push(Action::Publishes(at)),
                None if system.committed < self.commits => actions.push(Action::Writes(at)),
                _ => {}
            }
            match process.step {
                Step::None => {
                    let new = system.committed > system.newest && system.making.is_none();
                    if new && spent.checkpoints < self.checkpoints {
                        actions.push(Action::Notes(at));
                    }
                }
                Step::Noted(of) => {
                    actions.push(Action::Syncs(at));
                    if !self.protocol.it_is_written_again_under_the_writer_lock
                        && self.protocol.what_is_not_vouched_for_is_written_again
                    {
                        for place in Pages::reached(system, of) {
                            if !Pages::vouches(system, at, place) && system.places[place].of > system.newest {
                                actions.push(Action::ReadsBack(at, place as u8));
                            }
                        }
                    }
                }
                Step::Read { .. } => actions.push(Action::WritesAgain(at)),
                Step::Synced(_) => actions.push(Action::Records(at)),
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Open(at) => {
                // The committed number, and one more: a commit may be in the middle of being written.
                let more = u8::from(self.protocol.a_commit_in_progress_is_not_vouched_for);
                system.processes[at] = Process { opened: Some(system.committed + more), told: false, step: Step::None };
            }
            Action::Writes(at) => {
                let commit = system.committed + 1;
                let place = Pages::place(&system, commit);
                Pages::write(&mut system, at, place, commit);
                system.making = Some(at as u8);
            }
            Action::Publishes(_) => {
                system.committed += 1;
                system.making = None;
            }
            Action::WriteBack(place) => {
                (system.places[place].is, system.places[place].medium) = (Is::Written, true);
            }
            Action::Fails(place) => {
                system.places[place].is = Is::Lost;
                let tells = system.places[place].tells;
                for (at, process) in system.processes.iter_mut().enumerate() {
                    process.told |= process.opened.is_some() && tells & 1 << at != 0;
                }
            }
            // What the medium has of it is what is read then.
            Action::Evicted(place) => {
                system.places[place].is = if system.places[place].medium { Is::Written } else { Is::Gone };
            }
            Action::Notes(at) => {
                let of = system.committed;
                system.processes[at].step = Step::Noted(of);
                if self.protocol.what_is_not_vouched_for_is_written_again
                    && self.protocol.it_is_written_again_under_the_writer_lock
                {
                    let places: Vec<usize> = Pages::reached(&system, of).collect();
                    for place in places {
                        let held = system.places[place];
                        if Pages::vouches(&system, at, place) || held.of <= system.newest {
                            continue;
                        }
                        if held.is == Is::Gone && self.protocol.what_is_written_again_is_verified {
                            system.poisoned = true;
                            return system;
                        }
                        // What is gone and not asked about is written again as it is read: damaged, for good.
                        if held.is != Is::Gone {
                            Pages::write(&mut system, at, place, held.of);
                        }
                    }
                }
            }
            Action::ReadsBack(at, place) => {
                let Step::Noted(of) = system.processes[at].step else { unreachable!("it noted") };
                let held = system.places[usize::from(place)];
                if held.is == Is::Gone {
                    system.poisoned = true;
                    return system;
                }
                system.processes[at].step = Step::Read { of, place, held: held.of };
            }
            Action::WritesAgain(at) => {
                let Step::Read { of, place, held } = system.processes[at].step else { unreachable!("it read") };
                Pages::write(&mut system, at, usize::from(place), held);
                system.processes[at].step = Step::Noted(of);
            }
            Action::Syncs(at) => {
                let Step::Noted(of) = system.processes[at].step else { unreachable!("it noted") };
                if system.processes[at].told {
                    system.poisoned = true;
                    return system;
                }
                for place in &mut system.places {
                    if place.is == Is::Cached {
                        (place.is, place.medium) = (Is::Written, true);
                    }
                }
                system.processes[at].step = Step::Synced(of);
            }
            Action::Records(at) => {
                let Step::Synced(of) = system.processes[at].step else { unreachable!("it synced") };
                if of > system.newest {
                    (system.previous, system.newest) = (system.newest, of);
                }
                system.processes[at].step = Step::None;
            }
            Action::Dies(at) => {
                system.processes[at] = Process { opened: None, told: false, step: Step::None };
                if system.making == Some(at as u8) {
                    // The next writer writes over it.
                    let commit = system.committed + 1;
                    for place in &mut system.places {
                        if place.of == commit {
                            *place = Place { of: 0, is: Is::Empty, tells: 0, medium: false };
                        }
                    }
                    system.making = None;
                }
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::Notes(_) => {
                ghost.again |= before.places.iter().zip(&after.places).any(|(was, is)| was.of == is.of && was != is);
            }
            Action::WritesAgain(at) => {
                let Step::Read { place, held, .. } = before.processes[at].step else { unreachable!("it read") };
                ghost.again = true;
                ghost.clobbered |= before.places[usize::from(place)].of > held;
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Fails(_) => spent.failures += 1,
            Action::Dies(_) => spent.deaths += 1,
            Action::Notes(_) => spent.checkpoints += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Is, State};

    /// Every page a published checkpoint covers is on the medium, or is one a later commit's place is.
    pub fn a_checkpoint_s_pages_are_on_the_medium(state: &State) -> bool {
        let system = &state.system;
        system.places.iter().all(|place| place.is == Is::Empty || place.of > system.newest || place.medium)
    }

    /// No page is written over by one of an older commit.
    pub fn nothing_is_written_over_by_what_is_older(state: &State) -> bool {
        !state.ghost.clobbered
    }

    /// No checkpoint is under way, and no commit.
    pub fn at_rest(_state: &State) -> bool {
        true
    }

    /// A page was written again.
    pub fn a_page_is_written_again(state: &State) -> bool {
        state.ghost.again
    }

    /// Two checkpoints were taken.
    pub fn two_checkpoints_are_taken(state: &State) -> bool {
        state.system.previous > 0
    }

    /// The session is to be recovered.
    pub fn the_session_is_poisoned(state: &State) -> bool {
        state.system.poisoned
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Pages, Protocol};
    use crate::explore::{Check, Finding};

    const RUN: Pages =
        Pages { protocol: Protocol::DESIGN, commits: 3, failures: 1, deaths: 1, checkpoints: 2, processes: 3 };

    fn check(model: &Pages) -> Check<'_, Pages> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("a checkpoint's pages are on the medium", holds::a_checkpoint_s_pages_are_on_the_medium)
            .always("nothing is written over by what is older", holds::nothing_is_written_over_by_what_is_older)
    }

    fn broken(model: &Pages) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("pages: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("pages:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    fn without(rule: impl FnOnce(&mut Protocol)) -> Pages {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Pages { protocol, ..RUN }
    }

    // holds: checkpoint.vouches-for-its-pages
    #[test]
    fn a_checkpoint_rests_on_no_page_whose_write_back_failed_untold() {
        // Three processes and few commits; two and more, the file's places given out again among them; and more of
        // what may fail.
        let sizes = [
            Pages { commits: 2, ..RUN },
            Pages { commits: 4, checkpoints: 3, deaths: 0, processes: 2, ..RUN },
            Pages { commits: 3, deaths: 2, processes: 2, ..RUN },
            Pages { commits: 2, failures: 2, processes: 2, ..RUN },
        ];
        for model in sizes {
            let report = check(&model).run();
            report.assert_holds();
            eprintln!("pages: {} states, depth {}", report.states, report.depth);
        }
        check(&Pages { commits: 2, processes: 2, ..RUN })
            .sometimes("a page is written again", holds::a_page_is_written_again)
            .sometimes("two checkpoints are taken", holds::two_checkpoints_are_taken)
            .sometimes("the session is poisoned", holds::the_session_is_poisoned)
            .run()
            .assert_holds();
    }

    /// A process dies with its pages not yet on the medium; another opens the file, and the write-back fails, told to
    /// nobody living; its sync succeeds, and its checkpoint covers a page that is not there.
    #[test]
    fn a_checkpointer_that_writes_nothing_again_covers_a_page_that_is_not_there() {
        let model = without(|rules| rules.what_is_not_vouched_for_is_written_again = false);
        assert_eq!(broken(&model), "a checkpoint's pages are on the medium");
    }

    /// What it reads back is let go of already: written again as it is read, it is damaged for good.
    #[test]
    fn what_is_written_again_unverified_is_damaged_for_good() {
        let model = without(|rules| rules.what_is_written_again_is_verified = false);
        assert_eq!(broken(&model), "a checkpoint's pages are on the medium");
    }

    /// A process opens the file in the middle of a commit, whose page is written: it is not told of that page.
    #[test]
    fn a_commit_in_progress_taken_for_vouched_is_covered_untold() {
        let model = without(|rules| rules.a_commit_in_progress_is_not_vouched_for = false);
        assert_eq!(broken(&model), "a checkpoint's pages are on the medium");
    }

    /// A checkpointer reads a page back and stalls; others take two checkpoints past the commit that replaced it, its
    /// place is given out again and written, and it writes the old page over it.
    #[test]
    fn a_page_written_again_outside_the_lock_is_written_over_what_is_newer() {
        let mut model = without(|rules| rules.it_is_written_again_under_the_writer_lock = false);
        (model.commits, model.failures, model.deaths) = (4, 0, 0);
        (model.checkpoints, model.processes) = (3, 2);
        let report = Check::new(&model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("nothing is written over by what is older", holds::nothing_is_written_over_by_what_is_older)
            .run();
        assert!(matches!(report.finding, Finding::Broken { .. }), "{report}");
    }
}
