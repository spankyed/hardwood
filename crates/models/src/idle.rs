//! A writer that goes idle vouches for what it synced (`docs/track.md`, D2c): a record that carries the durable
//! number, appended once every commit is durable and no record yet says so.
//!
//! A read through an open that writes nothing takes as synced what lies to the end of the newest commit a record
//! names durable, and reads again, at every read, everything after it (D2b). Every record carries the durable number
//! as it was when it was appended, so a writer that goes on committing vouches for its commits by its next record.
//! One that syncs and then has nothing more to write leaves its durable number in the lock file, which such an open
//! cannot see, and the open reads the whole tail again at every read for as long as the writer lives. So once a sync
//! leaves every commit durable, and the last record does not carry that number, a record that carries it is appended,
//! under the writer lock. The rules that keep that right, and few:
//!
//! - **Once every commit is durable.** A vouching record carries every commit before it, or it is not appended: one
//!   appended while a commit is not yet durable carries less than the commits before it, and a reader still reads
//!   them again.
//! - **Only where no record vouches.** Under the writer lock it looks at what the last record carries, and appends
//!   nothing if that is the durable number: many processes whose syncs end together append one record, not one each.
//! - **Taken for the commits before it, not for itself.** The record is appended after the sync it vouches for, and
//!   is not synced by it: a reader takes as synced what lies to the end of the newest commit it names, and reads
//!   the record itself again, as it does any record after that.
//! - **Marked by every taker of the lock, before its look.** Whoever takes the writer lock writes in a word of the
//!   lock file why it holds it: to vouch, or for anything else (a write, a recovery). It writes it before it looks at
//!   anything, and nobody clears it.
//! - **Waited for where a vouch holds.** The lock is tried, not waited for, since a write may hold it long. A sync
//!   whose try finds it held reads the word. Where it says a vouch, the sync waits for the lock and looks under it:
//!   a vouch holds the lock for a look and an append, with no sync and no caller's code, and it does not look again
//!   once it lets go, so a sync that ends between its look and its letting go is the sync's own to vouch for. Where
//!   the word says anything else, the record is left to the holder.
//! - **Read again when woken.** Every mark of the word wakes whoever waits for the lock, and a waiter woken while
//!   the lock is held reads the word again: it goes on waiting behind a vouch, and leaves the record to any other
//!   holder. So a sync waits out a vouch's look and append, never a write (the reviewer, on #366).
//! - **An answered sync looks.** A sync that returns to find what it noted made durable by another's looks, as the
//!   one that made it durable does. That one looks too, so this look is for its death between the two: then the
//!   look of the answered sync is the only one there is (the reviewer's hand mutant, on #366).
//! - **Looked at once after any other hold.** Whoever lets go of the lock having held it for anything but a vouch
//!   looks once, as a sync that ended does. A commit's record carries the durable number only as of its append, and
//!   a sync can end between the append and the letting go; a write let go of with nothing committed, and a recovery,
//!   append nothing.
//!
//! Nothing loops. A process looks once for each sync that returns and each hold it lets go of but a vouch's, tries
//! the lock once for each look that finds a record wanted, reads the word once for each try that finds it held and
//! once for each mark while it waits, and takes the lock to vouch at most once for each try: so the reviewer's run, in which one process is left the record by sync after sync of commits made between
//! its holds, has nowhere to go round. An earlier rule had the holder of a vouch look again once it let go, which
//! ends only when others stop committing, and one that looked again a counted number of times left a commit durable
//! and unvouched (`docs/notebook.md`).
//!
//! What a sync that finds the word stale does is right either way. The word is written after the lock is taken, so
//! a try can find the lock held and read what the holder before wrote. If that holder was the last to look, the new
//! one has not looked yet: it marks, then looks, after the sync's durable number rose, and sees it. A sync that
//! waits because of a stale word, or waits for a vouch while a write takes the lock first, is woken when the write
//! marks the word, and leaves the record to it: it waits behind a write only between the write's take and its
//! mark. The wait gives up by the clock, as the sync lock's does (D3b), and giving up costs only
//! freshness: what a reader takes as synced is never more than is.
//!
//! **The model.** Processes each write, committing or letting go of the write with nothing committed, sync what they
//! committed or not, and recover, which takes the lock and lets go. A process may die at any step, and the system
//! lets go of a lock it held, leaving the word as it was marked. A process that dies while it was to look leaves the
//! record to the next hold, which looks once it lets go: a commit durable may then be left unvouched, which costs
//! freshness only, and the end property allows it only then, and only where no living process is still to look. Taking the lock and marking its word are two
//! steps; so are a commit's append and its letting go. A sync notes the commits and records there are, writes back
//! those records, and raises the durable number to what it noted, or to nothing more if another sync got there
//! first. Looking, trying, reading the word, waiting, appending and letting go are each a step, as they are in the
//! kernel, where another process may move between any two. A reader is a function of the records alone: what it
//! takes as synced.
//!
//! **What it leaves out.** How the word and the durable number are ordered in memory: the holder stores the word and
//! then loads the durable number, a sync stores the durable number and then loads the word, which is Dekker's
//! pattern and is right only if neither load passes its own store. This model is sequentially consistent, and so is
//! the simulator's lock file, so neither holds it: the kernel orders both sides `SeqCst`, and a mutant that weakens
//! either is the reviewer's. A crash, and what recovery makes of the records (`journal.rs`: it publishes the durable
//! number the last record read carries, which a vouching record carries truly, since it is appended after the sync
//! of every commit it names), though a death, which leaves what is in the file, is in; the sync lock and who syncs whose commits (`group_sync.rs`); a sync that fails
//! (`failed_sync.rs`, `poison.rs`); epochs and segments.

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A sync that leaves every commit durable looks to vouch for it.
    pub vouched_once_idle: bool,
    /// A vouching record is appended only once every commit is durable.
    pub once_every_commit_is_durable: bool,
    /// It is appended only where the last record does not carry the durable number already.
    pub only_where_none_vouches: bool,
    /// A reader takes it as vouching for the commits before it, and not for itself.
    pub taken_for_the_commits_before_it: bool,
    /// A taker of the lock to vouch marks the word before it looks, not after.
    pub marked_before_the_look: bool,
    /// A recovery marks the word as every taker does.
    pub marked_by_every_taker: bool,
    /// A sync whose try finds a vouch holding waits for the lock.
    pub waited_for_where_a_vouch_holds: bool,
    /// Whoever lets go of a hold but a vouch's looks once.
    pub looked_at_once_after_any_other_hold: bool,
    /// A sync that returns to find what it noted made durable by another's looks, as one that made it does.
    pub an_answered_sync_looks: bool,
    /// A waiter is woken each time the word is marked, and reads it again: it leaves the record to a holder marked
    /// for anything but a vouch.
    pub read_again_when_woken: bool,
}

impl Protocol {
    /// The protocol as D2c has it (`docs/track.md`); `docs/design.md` takes it with the code (Read-only media).
    pub const DESIGN: Protocol = Protocol {
        vouched_once_idle: true,
        once_every_commit_is_durable: true,
        only_where_none_vouches: true,
        taken_for_the_commits_before_it: true,
        marked_before_the_look: true,
        marked_by_every_taker: true,
        waited_for_where_a_vouch_holds: true,
        looked_at_once_after_any_other_hold: true,
        an_answered_sync_looks: true,
        read_again_when_woken: true,
    };
}

/// How many processes there are.
const PROCESSES: usize = 3;

/// Processes writing, syncing and recovering one journal, and how much they may do.
#[derive(Clone, Copy, Debug)]
pub struct Idle {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits in the run.
    pub commits: u8,
    /// Writes let go of with nothing committed.
    pub aborts: u8,
    /// Recoveries, each a hold of the lock that appends nothing.
    pub recoveries: u8,
    /// Whether a wait for the lock may give up, as one by the clock does.
    pub gives_up: bool,
    /// Processes that die, each at any step, the system letting go of a lock it held.
    pub deaths: u8,
}

/// What a record is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Commit,
    Vouch,
}

/// A record: what it is, the durable number it carries, and whether it is written back.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Record {
    kind: Kind,
    carries: u8,
    written: bool,
}

/// Why the writer lock is held, as its word says.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Hold {
    /// A write, which commits or not.
    Write,
    /// A recovery, or anything else that appends nothing.
    Other,
    /// A vouch.
    Vouch,
}

/// Where a process is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Phase {
    /// Nothing under way.
    Idle,
    /// It took the lock and is to mark its word; for a vouch, whether it has looked already.
    Marking { hold: Hold, looked: bool },
    /// It holds the lock for a write.
    Writing,
    /// It appended its commit's record and is to let go.
    Appended,
    /// It holds the lock for a recovery and is to let go.
    Recovering,
    /// It is syncing what it noted: commits and records.
    Syncing { commits: u8, records: u8 },
    /// It is to look at the lock file's words.
    Looking,
    /// It looked and a record is wanted: it is to try the lock.
    Trying,
    /// Its try found the lock held: it is to read the word.
    Reading,
    /// It waits for the lock; whether it has read the word as the holder last marked it.
    Waiting { seen: bool },
    /// It holds the lock to vouch, and is to look under it.
    Vouching,
    /// It looked under the lock and is to let go.
    Letting,
    /// It died.
    Dead,
}

impl Phase {
    /// Why a process in this phase holds the lock, if it does, and whether it has marked the word.
    fn hold(self) -> Option<(Hold, bool)> {
        match self {
            Phase::Marking { hold, .. } => Some((hold, false)),
            Phase::Writing | Phase::Appended => Some((Hold::Write, true)),
            Phase::Recovering => Some((Hold::Other, true)),
            Phase::Vouching | Phase::Letting => Some((Hold::Vouch, true)),
            _ => None,
        }
    }
}

/// One process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Process {
    phase: Phase,
    /// It committed and has not synced since.
    wants: bool,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    records: Vec<Record>,
    processes: [Process; PROCESSES],
    /// The newest commit, by number: the lock file's word.
    committed: u8,
    /// The durable number: the lock file's word.
    durable: u8,
    /// The process that holds the writer lock.
    holder: Option<usize>,
    /// Why it is held, as the last taker to mark it wrote: the lock file's word.
    word: Option<Hold>,
}

impl System {
    /// What the last record carries: the lock file's word, since each record is published with it.
    fn last_carries(&self) -> u8 {
        self.records.last().map_or(0, |record| record.carries)
    }
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// How many times each process took the lock to vouch since its round began: since its sync returned, or it let
    /// go of a hold that was not a vouch's.
    vouches: [u8; PROCESSES],
    /// A sync returned to find what it noted durable already, by another's.
    answered: bool,
    /// Who is still to look at the durable number as it will be: a process whose sync returned, until it looks and
    /// finds nothing wanted, leaves the record to a holder, or looks under the lock it took to vouch; and a holder of
    /// the lock for anything but a vouch, from its take until it looks.
    hook: [bool; PROCESSES],
    /// Since the durable number last rose, what was to be looked at was left to nobody living: a process died while
    /// it was the last that was to look, or a sync left the record to a hold that had ended by a death.
    died_on_hook: bool,
    /// A process died since the durable number last rose.
    died_since_raised: bool,
}

/// How much of what [`Idle`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    aborts: u8,
    recoveries: u8,
    deaths: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is which process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It takes the writer lock for a write.
    Begin(usize),
    /// It takes the writer lock to recover.
    Recover(usize),
    /// It marks the lock's word.
    Mark(usize),
    /// It appends its commit's record.
    Commit(usize),
    /// It lets go of the write with nothing committed.
    Abort(usize),
    /// It lets go of the lock after a commit or a recovery.
    Release(usize),
    /// It notes what to sync.
    Note(usize),
    /// It leaves what it committed for another to sync, or for none.
    Leave(usize),
    /// Its sync returns.
    Synced(usize),
    /// It looks at the lock file's words.
    Look(usize),
    /// It tries the writer lock.
    Try(usize),
    /// Its try found the lock held, and it reads the word.
    Read(usize),
    /// The lock it waits for is free, and it takes it.
    Take(usize),
    /// Its wait gives up.
    GiveUp(usize),
    /// Under the lock, it looks again, and appends a vouching record if one is still wanted.
    Vouch(usize),
    /// It lets go of the lock it took to vouch.
    LetGo(usize),
    /// It dies, and the system lets go of the lock if it held it.
    Die(usize),
}

impl Idle {
    /// Whether a vouching record is wanted, as the lock file's words say: every commit durable, if that rule is
    /// kept, and the last record carrying less than the durable number, if that one is.
    fn wanted(&self, system: &System) -> bool {
        (!self.protocol.once_every_commit_is_durable || system.durable == system.committed)
            && (!self.protocol.only_where_none_vouches || system.last_carries() < system.durable)
            && system.durable > 0
    }

    /// Where a process goes once it lets go of a hold that was not a vouch's.
    fn after_a_hold(&self) -> Phase {
        if self.protocol.looked_at_once_after_any_other_hold { Phase::Looking } else { Phase::Idle }
    }

    /// Where a process that took the lock to vouch goes: to mark the word, or, without that rule, to look first.
    fn taken_to_vouch(&self) -> Phase {
        if self.protocol.marked_before_the_look {
            Phase::Marking { hold: Hold::Vouch, looked: false }
        } else {
            Phase::Vouching
        }
    }

    /// Where a reader takes the synced bytes to end: past the record of the newest commit a record names durable;
    /// or, without that rule, past the last record that names it.
    fn read_to(&self, system: &System) -> usize {
        let named = system.records.iter().map(|record| record.carries).max().unwrap_or(0);
        if named == 0 {
            return 0;
        }
        if self.protocol.taken_for_the_commits_before_it {
            let mut commits = 0;
            for (at, record) in system.records.iter().enumerate() {
                commits += u8::from(record.kind == Kind::Commit);
                if commits == named {
                    return at + 1;
                }
            }
            unreachable!("a record names a commit there is");
        }
        system.records.iter().rposition(|record| record.carries == named).map_or(0, |at| at + 1)
    }
}

impl Parted for Idle {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let process = Process { phase: Phase::Idle, wants: false };
        let system = System {
            records: Vec::new(),
            processes: [process; PROCESSES],
            committed: 0,
            durable: 0,
            holder: None,
            word: None,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, process) in system.processes.iter().enumerate() {
            if process.phase != Phase::Dead && spent.deaths < self.deaths {
                actions.push(Action::Die(at));
            }
            match process.phase {
                Phase::Idle => {
                    if system.holder.is_none() && (system.committed < self.commits || spent.aborts < self.aborts) {
                        actions.push(Action::Begin(at));
                    }
                    if system.holder.is_none() && spent.recoveries < self.recoveries {
                        actions.push(Action::Recover(at));
                    }
                    if process.wants {
                        actions.push(Action::Note(at));
                        actions.push(Action::Leave(at));
                    }
                }
                Phase::Marking { .. } => actions.push(Action::Mark(at)),
                Phase::Writing => {
                    if system.committed < self.commits {
                        actions.push(Action::Commit(at));
                    }
                    if spent.aborts < self.aborts {
                        actions.push(Action::Abort(at));
                    }
                }
                Phase::Appended | Phase::Recovering => actions.push(Action::Release(at)),
                Phase::Syncing { .. } => actions.push(Action::Synced(at)),
                Phase::Looking => actions.push(Action::Look(at)),
                Phase::Trying => actions.push(Action::Try(at)),
                Phase::Reading => actions.push(Action::Read(at)),
                Phase::Waiting { seen } => {
                    if system.holder.is_none() {
                        actions.push(Action::Take(at));
                    } else if !seen {
                        actions.push(Action::Read(at));
                    }
                    if self.gives_up {
                        actions.push(Action::GiveUp(at));
                    }
                }
                Phase::Vouching => actions.push(Action::Vouch(at)),
                Phase::Letting => actions.push(Action::LetGo(at)),
                Phase::Dead => {}
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Begin(at) => {
                system.holder = Some(at);
                system.processes[at].phase = Phase::Marking { hold: Hold::Write, looked: false };
            }
            Action::Recover(at) => {
                system.holder = Some(at);
                system.processes[at].phase = if self.protocol.marked_by_every_taker {
                    Phase::Marking { hold: Hold::Other, looked: false }
                } else {
                    Phase::Recovering
                };
            }
            Action::Mark(at) => {
                let Phase::Marking { hold, looked } = system.processes[at].phase else { unreachable!() };
                system.word = Some(hold);
                if self.protocol.read_again_when_woken {
                    for process in &mut system.processes {
                        if let Phase::Waiting { .. } = process.phase {
                            process.phase = Phase::Waiting { seen: false };
                        }
                    }
                }
                system.processes[at].phase = match hold {
                    Hold::Write => Phase::Writing,
                    Hold::Other => Phase::Recovering,
                    Hold::Vouch if looked => Phase::Letting,
                    Hold::Vouch => Phase::Vouching,
                };
            }
            Action::Commit(at) => {
                system.records.push(Record { kind: Kind::Commit, carries: system.durable, written: false });
                system.committed += 1;
                system.processes[at] = Process { phase: Phase::Appended, wants: true };
            }
            Action::Abort(at) => {
                system.holder = None;
                system.processes[at].phase = self.after_a_hold();
            }
            Action::Release(at) => {
                system.holder = None;
                system.processes[at].phase = self.after_a_hold();
            }
            Action::Note(at) => {
                let (commits, records) = (system.committed, system.records.len() as u8);
                system.processes[at] = Process { phase: Phase::Syncing { commits, records }, wants: false };
            }
            Action::Leave(at) => system.processes[at].wants = false,
            Action::Synced(at) => {
                let Phase::Syncing { commits, records } = system.processes[at].phase else { unreachable!() };
                for record in system.records.iter_mut().take(usize::from(records)) {
                    record.written = true;
                }
                let raised = commits > system.durable;
                system.durable = system.durable.max(commits);
                let looks = self.protocol.vouched_once_idle && (raised || self.protocol.an_answered_sync_looks);
                system.processes[at].phase = if looks { Phase::Looking } else { Phase::Idle };
            }
            Action::Look(at) => {
                system.processes[at].phase = if self.wanted(&system) { Phase::Trying } else { Phase::Idle };
            }
            Action::Try(at) => {
                system.processes[at].phase = if system.holder.is_none() {
                    system.holder = Some(at);
                    self.taken_to_vouch()
                } else {
                    Phase::Reading
                };
            }
            Action::Read(at) => {
                let waits = self.protocol.waited_for_where_a_vouch_holds && system.word == Some(Hold::Vouch);
                system.processes[at].phase = if waits { Phase::Waiting { seen: true } } else { Phase::Idle };
            }
            Action::Take(at) => {
                system.holder = Some(at);
                system.processes[at].phase = self.taken_to_vouch();
            }
            Action::GiveUp(at) => system.processes[at].phase = Phase::Idle,
            Action::Vouch(at) => {
                if self.wanted(&system) {
                    system.records.push(Record { kind: Kind::Vouch, carries: system.durable, written: false });
                }
                system.processes[at].phase = if self.protocol.marked_before_the_look {
                    Phase::Letting
                } else {
                    Phase::Marking { hold: Hold::Vouch, looked: true }
                };
            }
            Action::LetGo(at) => {
                system.holder = None;
                system.processes[at].phase = Phase::Idle;
            }
            Action::Die(at) => {
                if system.holder == Some(at) {
                    system.holder = None;
                }
                system.processes[at] = Process { phase: Phase::Dead, wants: false };
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Synced(at) => {
                ghost.vouches[at] = 0;
                ghost.answered |= after.durable == before.durable;
                if after.durable > before.durable {
                    ghost.died_on_hook = false;
                    ghost.died_since_raised = false;
                }
                ghost.hook[at] = true;
            }
            Action::Abort(at) | Action::Release(at) => ghost.vouches[at] = 0,
            Action::Try(at) | Action::Take(at) if after.holder == Some(at) => ghost.vouches[at] += 1,
            _ => {}
        }
        match *action {
            Action::Begin(at) | Action::Recover(at) => ghost.hook[at] = true,
            Action::Look(at) if after.processes[at].phase == Phase::Idle => ghost.hook[at] = false,
            Action::Read(at) if after.processes[at].phase == Phase::Idle => {
                ghost.hook[at] = false;
                match after.holder {
                    Some(holder) => ghost.hook[holder] = true,
                    // The hold its try found has ended. A holder that let go living is to look, and on the hook since
                    // its take; one that died left it to nobody.
                    None => ghost.died_on_hook |= ghost.died_since_raised && !ghost.hook.contains(&true),
                }
            }
            // A vouch's look under the lock is its last: it lets go and looks no more.
            Action::Vouch(at) | Action::GiveUp(at) => ghost.hook[at] = false,
            Action::Die(at) => {
                ghost.died_on_hook |= ghost.hook[at] && ghost.hook.iter().filter(|hook| **hook).count() == 1;
                ghost.died_since_raised = true;
                ghost.hook[at] = false;
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Abort(_) => spent.aborts += 1,
            Action::Recover(_) => spent.recoveries += 1,
            Action::Die(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Action, Hold, Idle, Kind, Phase, State};

    /// What a reader takes as synced is written back.
    pub fn what_a_reader_takes_as_synced_is(model: &Idle, state: &State) -> bool {
        state.system.records.iter().take(model.read_to(&state.system)).all(|record| record.written)
    }

    /// Every vouching record carries every commit before it.
    pub fn a_vouching_record_carries_every_commit_before_it(state: &State) -> bool {
        let mut commits = 0;
        state.system.records.iter().all(|record| {
            commits += u8::from(record.kind == Kind::Commit);
            record.kind == Kind::Commit || record.carries == commits
        })
    }

    /// No vouching record carries what the record before it does: one is appended for each durable number at most.
    pub fn no_record_vouches_for_what_the_one_before_did(state: &State) -> bool {
        state.system.records.windows(2).all(|two| two[1].kind == Kind::Commit || two[1].carries > two[0].carries)
    }

    /// No process takes the lock to vouch twice in one round: nothing goes round.
    pub fn a_process_takes_the_lock_to_vouch_once_a_round_at_most(state: &State) -> bool {
        state.ghost.vouches.iter().all(|vouches| *vouches <= 1)
    }

    /// A sync waits only behind a hold that is a vouch's, or one that has not marked the word yet, or for a lock let go
    /// of since its try, which it takes at once.
    pub fn a_sync_waits_only_behind_a_vouch_or_a_hold_not_marked(
        before: &State,
        action: &Action,
        after: &State,
    ) -> bool {
        let Action::Read(at) = *action else { return true };
        if !matches!(after.system.processes[at].phase, Phase::Waiting { .. }) {
            return true;
        }
        let holder = before.system.holder.map(|holder| before.system.processes[holder].phase.hold());
        matches!(holder, None | Some(Some((Hold::Vouch, _) | (_, false))))
    }

    /// Where every process has nothing more to do and every commit is durable, the last record says so: a reader
    /// takes as synced every record but the last, if it vouches, and reads that one again. Or, since the durable
    /// number last rose, a process died that was to look, and none living is: what it owed is the next hold's, a
    /// recovery's, and costs freshness only.
    pub fn every_commit_durable_is_vouched_for(state: &State) -> bool {
        let system = &state.system;
        system.durable < system.committed
            || system.last_carries() == system.durable
            || (state.ghost.died_on_hook && !state.ghost.hook.contains(&true))
    }

    /// A waiter that read the word as it is waits behind no hold marked for anything but a vouch: it is woken at the
    /// mark, reads it, and leaves the record to that holder.
    pub fn no_sync_waits_on_behind_a_marked_write(state: &State) -> bool {
        let system = &state.system;
        let behind = system.holder.and_then(|holder| system.processes[holder].phase.hold());
        !matches!(behind, Some((Hold::Write | Hold::Other, true)))
            || !system.processes.iter().any(|process| process.phase == Phase::Waiting { seen: true })
    }

    /// A process died while it was the last that was to look.
    pub fn a_process_dies_on_the_hook(state: &State) -> bool {
        state.ghost.died_on_hook
    }

    /// A sync made every commit durable and died before it looked, and the sync it answered vouched for them all the
    /// same: what an answered sync's look is for.
    pub fn an_answered_sync_vouches_for_a_raiser_that_died(state: &State) -> bool {
        let system = &state.system;
        state.ghost.answered
            && system.durable == system.committed
            && system.durable > 0
            && system.last_carries() == system.durable
            && system.records.last().is_some_and(|record| record.kind == Kind::Vouch)
            && system.processes.iter().any(|process| process.phase == Phase::Dead)
    }

    /// A process waiting for the lock was woken, and read the word again.
    pub fn a_waiter_reads_the_word_again(state: &State) -> bool {
        state.system.processes.iter().any(|process| process.phase == Phase::Waiting { seen: false })
            && state.system.holder.is_some()
    }

    /// A process found the writer lock held when it tried it to vouch.
    pub fn a_try_found_the_lock_held(state: &State) -> bool {
        state.system.processes.iter().any(|process| process.phase == Phase::Reading)
    }

    /// A process waits for a vouch.
    pub fn a_sync_waits_for_a_vouch(state: &State) -> bool {
        let system = &state.system;
        system.processes.iter().any(|process| matches!(process.phase, Phase::Waiting { .. }))
            && system.holder.is_some_and(|holder| system.processes[holder].phase.hold() == Some((Hold::Vouch, true)))
    }

    /// A process waits while a write holds the lock: slower, not wrong.
    pub fn a_sync_waits_behind_a_write(state: &State) -> bool {
        let system = &state.system;
        system.processes.iter().any(|process| matches!(process.phase, Phase::Waiting { .. }))
            && system
                .holder
                .is_some_and(|holder| matches!(system.processes[holder].phase.hold(), Some((Hold::Write, _))))
    }

    /// A sync read the word as another holder left it: the one holding had not marked it yet.
    pub fn a_sync_reads_a_word_the_holder_has_not_marked(state: &State) -> bool {
        let system = &state.system;
        system.processes.iter().any(|process| process.phase == Phase::Reading)
            && system.holder.is_some_and(|holder| matches!(system.processes[holder].phase.hold(), Some((_, false))))
    }

    /// Every commit became durable while the writer of the newest held the lock, between its append and its letting
    /// go.
    pub fn a_sync_ends_between_a_commit_and_its_letting_go(state: &State) -> bool {
        let system = &state.system;
        system.durable == system.committed && system.processes.iter().any(|process| process.phase == Phase::Appended)
    }

    /// A sync returned to find what it noted made durable by another's.
    pub fn a_sync_is_answered_by_another(state: &State) -> bool {
        state.ghost.answered
    }

    /// Two vouching records were appended.
    pub fn two_vouching_records(state: &State) -> bool {
        state.system.records.iter().filter(|record| record.kind == Kind::Vouch).count() >= 2
    }
}

#[cfg(test)]
mod tests {
    use super::{Idle, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: Idle =
        Idle { protocol: Protocol::DESIGN, commits: 3, aborts: 1, recoveries: 1, gives_up: false, deaths: 1 };

    fn check(model: &Idle) -> Check<'_, Idle> {
        Check::new(model)
            .may_end(|_| true)
            .limit(60_000_000)
            .always("what a reader takes as synced is", move |state| {
                holds::what_a_reader_takes_as_synced_is(model, state)
            })
            .always(
                "a vouching record carries every commit before it",
                holds::a_vouching_record_carries_every_commit_before_it,
            )
            .always(
                "no record vouches for what the one before it did",
                holds::no_record_vouches_for_what_the_one_before_did,
            )
            .always(
                "a process takes the lock to vouch once a round at most",
                holds::a_process_takes_the_lock_to_vouch_once_a_round_at_most,
            )
            .always("no sync waits on behind a marked write", holds::no_sync_waits_on_behind_a_marked_write)
            .step(
                "a sync waits only behind a vouch or a hold not marked",
                holds::a_sync_waits_only_behind_a_vouch_or_a_hold_not_marked,
            )
            .ends("every commit durable is vouched for", holds::every_commit_durable_is_vouched_for)
    }

    fn broken(protocol: Protocol) -> (&'static str, usize) {
        let model = Idle { protocol, ..RUN };
        let report = check(&model).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        (property, trace.steps.len())
    }

    #[test]
    fn an_idle_writer_vouches_for_every_commit_once_and_a_reader_takes_nothing_unsynced() {
        let report = check(&RUN)
            .sometimes("a try found the lock held", holds::a_try_found_the_lock_held)
            .sometimes("a sync waits for a vouch", holds::a_sync_waits_for_a_vouch)
            .sometimes("a sync waits behind a write", holds::a_sync_waits_behind_a_write)
            .sometimes(
                "a sync reads a word the holder has not marked",
                holds::a_sync_reads_a_word_the_holder_has_not_marked,
            )
            .sometimes(
                "a sync ends between a commit and its letting go",
                holds::a_sync_ends_between_a_commit_and_its_letting_go,
            )
            .sometimes("a sync is answered by another", holds::a_sync_is_answered_by_another)
            .sometimes("two vouching records", holds::two_vouching_records)
            .sometimes("a process dies on the hook", holds::a_process_dies_on_the_hook)
            .sometimes(
                "an answered sync vouches for a raiser that died",
                holds::an_answered_sync_vouches_for_a_raiser_that_died,
            )
            .sometimes("a waiter reads the word again", holds::a_waiter_reads_the_word_again)
            .run();
        report.assert_holds();
        eprintln!("idle: design: {} states, depth {}", report.states, report.depth);
    }

    /// One size up, with no death.
    #[test]
    fn an_idle_writer_vouches_for_every_commit_once_at_four_commits_two_aborts_and_two_recoveries() {
        let model = Idle { commits: 4, aborts: 2, recoveries: 2, deaths: 0, ..RUN };
        let report = check(&model).run();
        report.assert_holds();
        eprintln!("idle: design at four commits: {} states, depth {}", report.states, report.depth);
    }

    /// A wait that gives up by the clock costs freshness, and nothing a reader takes: the record may be left
    /// unappended, and every other property holds.
    #[test]
    fn a_wait_that_gives_up_leaves_a_commit_unvouched_and_nothing_unsynced_taken() {
        let model = Idle { gives_up: true, ..RUN };
        let report = check(&model).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        assert_eq!(*property, "every commit durable is vouched for");
        eprintln!("idle: a wait that gives up leaves a commit unvouched, in {} steps", trace.steps.len());
        let report = Check::new(&model)
            .may_end(|_| true)
            .limit(60_000_000)
            .always("what a reader takes as synced is", |state| holds::what_a_reader_takes_as_synced_is(&model, state))
            .always(
                "a vouching record carries every commit before it",
                holds::a_vouching_record_carries_every_commit_before_it,
            )
            .always(
                "no record vouches for what the one before it did",
                holds::no_record_vouches_for_what_the_one_before_did,
            )
            .run();
        report.assert_holds();
    }

    #[test]
    fn without_vouching_an_idle_writer_leaves_its_commits_unvouched() {
        let (property, steps) = broken(Protocol { vouched_once_idle: false, ..Protocol::DESIGN });
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken without vouching, in {steps} steps");
    }

    #[test]
    fn a_record_appended_before_every_commit_is_durable_carries_less_than_the_commits_before_it() {
        let (property, steps) = broken(Protocol { once_every_commit_is_durable: false, ..Protocol::DESIGN });
        assert_eq!(property, "a vouching record carries every commit before it");
        eprintln!("idle: broken appending before every commit is durable, in {steps} steps");
    }

    #[test]
    fn appended_where_a_record_vouches_already_syncs_ending_together_append_one_each() {
        let (property, steps) = broken(Protocol { only_where_none_vouches: false, ..Protocol::DESIGN });
        assert_eq!(property, "no record vouches for what the one before it did");
        eprintln!("idle: broken appending where one vouches, in {steps} steps");
    }

    #[test]
    fn a_reader_that_takes_the_record_for_itself_takes_bytes_not_synced() {
        let (property, steps) = broken(Protocol { taken_for_the_commits_before_it: false, ..Protocol::DESIGN });
        assert_eq!(property, "what a reader takes as synced is");
        eprintln!("idle: broken taking the record for itself, in {steps} steps");
    }

    #[test]
    fn a_vouch_that_marks_after_its_look_leaves_a_sync_that_read_the_word_before_unvouched() {
        let (property, steps) = broken(Protocol { marked_before_the_look: false, ..Protocol::DESIGN });
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken marking after the look, in {steps} steps");
    }

    /// A recovery that does not mark leaves the word a vouch's, and wakes nobody: a sync that read it waits out the
    /// recovery. That breaks the state property first, which the step property, that a sync waits only behind a vouch
    /// or a hold not marked, said alone before the waiter read the word again when woken.
    #[test]
    fn a_recovery_that_does_not_mark_has_a_sync_wait_behind_it() {
        let (property, steps) = broken(Protocol { marked_by_every_taker: false, ..Protocol::DESIGN });
        assert_eq!(property, "no sync waits on behind a marked write");
        eprintln!("idle: broken with a recovery that does not mark, in {steps} steps");
    }

    #[test]
    fn a_sync_that_leaves_the_record_to_a_vouch_leaves_it_unvouched() {
        let (property, steps) = broken(Protocol { waited_for_where_a_vouch_holds: false, ..Protocol::DESIGN });
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken not waiting for a vouch, in {steps} steps");
    }

    #[test]
    fn a_hold_let_go_of_with_no_look_leaves_a_sync_that_found_it_held_unvouched() {
        let (property, steps) = broken(Protocol { looked_at_once_after_any_other_hold: false, ..Protocol::DESIGN });
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken not looking after a hold, in {steps} steps");
    }

    /// The reviewer's hand mutant on #366: a sync that finds what it noted made durable by another's goes idle. The
    /// one that made it durable looks, unless it dies first.
    #[test]
    fn an_answered_sync_that_does_not_look_leaves_a_commit_unvouched_when_the_one_that_answered_it_dies() {
        let (property, steps) = broken(Protocol { an_answered_sync_looks: false, ..Protocol::DESIGN });
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken with an answered sync that does not look, in {steps} steps");
    }

    /// The reviewer's rule on #366: without it, a waiter waits out a whole write.
    #[test]
    fn a_waiter_that_does_not_read_the_word_again_waits_behind_a_write() {
        let (property, steps) = broken(Protocol { read_again_when_woken: false, ..Protocol::DESIGN });
        assert_eq!(property, "no sync waits on behind a marked write");
        eprintln!("idle: broken without reading the word again, in {steps} steps");
    }
}
