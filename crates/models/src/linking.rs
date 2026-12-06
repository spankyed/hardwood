//! Leases and links in a session that goes on: a writer that dies while it leases, fills, links or lets go, and what
//! the writers after it give out.
//!
//! `staging.rs` has what a recovery makes of staged extents. This is the other half, with nothing lost: the lock file
//! is there, the writer after a dead one mends what it was doing (`docs/design.md`, Commit), and space is given out
//! meanwhile. A writer's turn is under the writer lock, and begins by mending. What it leans on:
//!
//! - **A lease is an entry in the lock file that blocks**, and no more: which extent, and whose. What a commit says of
//!   the space does not know of it, and an extent leased is free there until a link takes it. So giving out space
//!   passes over what is leased, and ending a lease changes nothing but the entry.
//! - **Entries are read and written under the writer lock alone.** One that is part-written is a dead process's, and
//!   the worst it does is block an extent until it is cleared, so its words are stored in no particular order and the
//!   model stores them at once.
//! - **An entry is cleared by its owner, or by any writer that finds its owner gone.** Never a live process's: nothing
//!   fences what it writes. Who is gone is asked only to clear, and not at each commit.
//! - **A dead writer's link whose record is whole is mended as any commit is**: replayed, in pages taken from what is
//!   free. Its owner is gone, so its entry may be cleared, and the record is then all that says the extent is not free.
//!   So no lease is taken, and no entry cleared, by a writer that has not mended. A lease ends once its link is
//!   published, so the entry is still there as the link is mended, and keeps the extent from the pages mending takes.
//!   Mending keeps what the record names itself too, as a recovery after a crash has to: for a link either alone is
//!   enough, and without both it is mended over; for a load inside a write, which leases nothing, mending's is all.
//! - **Space past the end is leased too**, and the end is in what a commit says of the space. A commit that takes a page
//!   past what is leased, or past what a record it replays names, says what it passed over is free: if the lease ends
//!   with no link, nothing else would ever say so.
//! - **A write held open leases too** (`docs/plan.md`, long values inside a write). The door stages a value longer than a
//!   record inside a unit held across calls: it leases under the writer lock its write holds, fills, and links in the
//!   write's own commit. The write has taken pages by then, which what the newest commit says still calls free, so its
//!   lease is from what is free and not from what the write has taken. Its end is published with the link, as any
//!   lease's is; and a write given up, by an abort, a refusal or a unit dropped, ends it, since its process lives on
//!   and its entry is left by every other.
//! - **A restore loads inside the write that plants** (`docs/plan.md`, a restore of many trees), and leases nothing, so
//!   that the entries it holds do not grow with its trees. Each tree's extents are taken from the write's own space as
//!   its pages are: from what is free and not from what the write has taken, its page and the extents of the trees
//!   before. Each is filled, synced and read back, and the write's one commit plants them all. Nothing but the writer
//!   lock keeps them from another until the record is appended, and the record alone after: a dead writer's plant is
//!   mended keeping what its record names, and one that died before its record leaves nothing to clear.
//! - **A failed sync can leave what is filled clean and unwritten.** Another process syncs what it filled outside the
//!   lock, while a write held open holds its turn; a sync that fails sets the poison flag, and may mark every page
//!   not yet synced clean though it is not on the disk. A load synced and read back after that is synced by a sync
//!   that writes nothing and read back from the cache, so it names what was there before. A write that looks at the
//!   flag only as it begins would link it: one that links or plants what it filled inside its turn looks again
//!   before its record. What a recovery then makes of the session is `staging.rs`'s and `poison.rs`'s.
//!
//! What it leaves out: what a recovery does, checkpoints and readers and how long a freed extent waits for them, the
//! sync of what is filled but as a load's reading back, how a commit is published (`publish.rs`), and extents of more
//! than one unit.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// Space that is leased is given to nothing else.
    pub what_is_leased_is_passed_over: bool,
    /// A turn begins by mending what a dead writer left.
    pub a_turn_mends_first: bool,
    /// Mending a link or a plant keeps the extents it names from the pages taken in mending it. A link's lease is there
    /// yet, and is enough alone; a load inside a write has none.
    pub mending_keeps_what_the_record_names: bool,
    /// Only an entry whose owner is gone is cleared by another.
    pub a_live_process_s_entry_is_left: bool,
    /// What a commit passes over as it takes space past the end, it says is free.
    pub what_is_passed_over_is_free: bool,
    /// A link ends its lease once it is published, and not before.
    pub a_lease_ends_once_its_link_is_published: bool,
    /// A lease or a load taken while a write is open is from what is free and not from what the write has taken: its
    /// page, and what it has loaded.
    pub a_lease_in_a_write_passes_over_what_it_took: bool,
    /// A write given up ends the lease it took.
    pub a_write_given_up_ends_its_lease: bool,
    /// A write held open that links or plants what it filled looks at the poison flag again before its record.
    pub a_write_looks_at_the_flag_again_before_its_record: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        what_is_leased_is_passed_over: true,
        a_turn_mends_first: true,
        mending_keeps_what_the_record_names: true,
        a_live_process_s_entry_is_left: true,
        what_is_passed_over_is_free: true,
        a_lease_ends_once_its_link_is_published: true,
        a_lease_in_a_write_passes_over_what_it_took: true,
        a_write_given_up_ends_its_lease: true,
        a_write_looks_at_the_flag_again_before_its_record: true,
    };
}

/// How many extents there can be.
const EXTENTS: usize = 5;
/// How many processes there are. One that dies is started again, as another.
const PROCESSES: usize = 3;

/// A data file, its processes, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Linking {
    /// The rules in force.
    pub protocol: Protocol,
    /// Extents the file can have, at most five.
    pub extents: u8,
    /// Ordinary commits.
    pub commits: u8,
    /// Values begun.
    pub values: u8,
    /// Linked values deleted.
    pub deletes: u8,
    /// Processes that die.
    pub deaths: u8,
    /// Writes held open across calls, as a unit is: each may take its page, lease, fill and link before it commits, or
    /// be given up.
    pub opens: u8,
    /// Values a write held open loads and plants in its commit, leasing none, at most two; with none, it leases.
    pub loads: u8,
    /// Syncs of what a process filled outside a write that fail.
    pub failed_syncs: u8,
    /// Processes, at most three.
    pub processes: usize,
}

/// What the newest commit says of an extent before the end.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Held {
    Free,
    Page(u8),
    Linked(u8),
    /// The commit that stopped using it.
    Waits(u8),
    /// Nothing is said of it, and it is before the end.
    Lost,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Bytes {
    Nothing,
    Page(u8),
    Value(u8),
}

/// What a turn is, and what its record says.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum What {
    /// An ordinary commit.
    Commit,
    /// The link of a value.
    Link {
        /// The extent it names.
        extent: u8,
        /// The value.
        value: u8,
    },
    /// The plant of what a write held open loaded: one value, or two.
    Plant {
        /// The first value's extent, and the value.
        first: (u8, u8),
        /// The second's, if there is one.
        second: Option<(u8, u8)>,
    },
    /// The delete of what is linked in an extent.
    Delete {
        /// The extent.
        extent: u8,
    },
}

/// How far a turn is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Stage {
    /// A write held open, and the page it has taken, if it has: nothing is appended, and the writer lock is held.
    Open(Option<u8>),
    /// Its page is written.
    Written(u8),
    /// Its record is whole.
    Appended(u8),
    /// It is published, and the lease is still to end.
    Published,
}

/// A commit being made, by whom, and whether it is a dead writer's that is mended.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Turn {
    who: usize,
    what: What,
    stage: Stage,
    mends: bool,
    /// It was a write held open.
    opened: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Owner {
    Process(usize),
    Gone,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Process {
    Idle,
    Leased {
        extent: u8,
        value: u8,
        filled: bool,
    },
    Linked {
        extent: u8,
    },
    /// Its write held open loads one value, or two, with no lease.
    Loads {
        first: Load,
        second: Option<Load>,
    },
}

/// A value a write held open loads, in an extent taken from the write's own space.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Load {
    extent: u8,
    value: u8,
    filled: bool,
    /// It was synced and read back, and is what was filled.
    read_back: bool,
}

impl Process {
    /// The values it loads, in the order it loaded them.
    fn loads(self) -> Vec<Load> {
        match self {
            Process::Loads { first, second } => core::iter::once(first).chain(second).collect(),
            Process::Idle | Process::Leased { .. } | Process::Linked { .. } => Vec::new(),
        }
    }
}

/// What the lock file, the journal's tail, the data file and the processes hold.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    committed: u8,
    held: [Held; EXTENTS],
    /// How many extents have been given out.
    end: u8,
    in_progress: bool,
    /// The whole record after the newest commit, if there is one.
    tail: Option<What>,
    /// Which extents are leased, and whose.
    leases: [Option<Owner>; EXTENTS],
    bytes: [Bytes; EXTENTS],
    turn: Option<Turn>,
    processes: [Process; PROCESSES],
    values: u8,
    /// A sync failed: no turn begins, and no lease is taken, until a recovery, which is not here.
    poisoned: bool,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A dead writer's link was mended.
    mended: bool,
    /// A commit took space past an extent that was leased.
    passed: bool,
    /// What a lease nobody linked had was given out again.
    again: bool,
    /// The extents a lease ended on with no link, a bit each.
    given_up: u8,
    /// A value was linked by a write held open, which leased it.
    linked_in_a_write: bool,
    /// A write held open leased after it took its page.
    leased_after_its_page: bool,
    /// A write held open that leased was given up while it was open.
    given_up_with_a_lease: bool,
    /// A write held open that leased was refused once its commit's page was written, before it was appended.
    refused_with_a_lease: bool,
    /// A write held open planted two values it loaded in its one commit.
    planted_two: bool,
    /// A dead writer's plant was mended.
    mended_a_plant: bool,
    /// A write held open that loaded died, or was given up, before its record.
    load_left: bool,
    /// A write held open that filled was refused for a sync that failed while it held its turn.
    refused_for_a_failed_sync: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    values: u8,
    deletes: u8,
    deaths: u8,
    opens: u8,
    failed_syncs: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The first number is the process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It leases an extent for a new value.
    Lease(usize, u8),
    /// It fills it, outside the writer lock.
    Fill(usize),
    /// It gives the value up, and ends its lease.
    GivesUp(usize),
    /// It begins a commit, its page written in this extent.
    Write(usize, What, u8),
    /// It begins to mend a dead writer's, its page written in this extent.
    Mend(usize, u8),
    /// It finds a dead writer left nothing whole.
    Clean(usize),
    /// It appends its record.
    Append(usize),
    /// It publishes.
    Publish(usize),
    /// Its link published, it ends the lease.
    End(usize),
    /// It clears the entry of an extent.
    Clear(usize, u8),
    /// It opens a write, and holds the writer lock until the write is committed or given up.
    Open(usize),
    /// Its open write takes a page, in this extent.
    Take(usize, u8),
    /// Its open write loads a value into this extent, taken from its own space.
    Load(usize, u8),
    /// It reads back what it loaded and filled, once it is synced.
    ReadBack(usize),
    /// Its open write is given up: by an abort or a unit dropped while it is open, or refused as its commit places its
    /// pages, before anything is appended.
    Abort(usize),
    /// The sync of what it filled outside a write fails.
    SyncFails(usize),
    /// It dies.
    Dies(usize),
}

impl Linking {
    fn is_free(&self, system: &System, extent: u8) -> bool {
        match system.held[usize::from(extent)] {
            Held::Free => true,
            Held::Waits(commit) => commit <= system.committed,
            Held::Page(_) | Held::Linked(_) | Held::Lost => false,
        }
    }

    /// The extents that may be given out: the free ones, and the first past the end that is not passed over.
    fn given(&self, system: &System, keeps: &[u8]) -> Vec<u8> {
        let kept = |extent: u8| {
            keeps.contains(&extent)
                || (self.protocol.what_is_leased_is_passed_over && system.leases[usize::from(extent)].is_some())
        };
        let before = (0..system.end).filter(|extent| self.is_free(system, *extent) && !kept(*extent));
        let past = (system.end..self.extents).find(|extent| !kept(*extent));
        before.chain(past).collect()
    }

    /// Hold an extent, the end moved past it if it was not.
    fn hold(&self, system: &mut System, extent: u8, held: Held) {
        for passed in system.end..extent {
            system.held[usize::from(passed)] =
                if self.protocol.what_is_passed_over_is_free { Held::Free } else { Held::Lost };
        }
        system.end = system.end.max(extent + 1);
        system.held[usize::from(extent)] = held;
    }

    /// What a write held open may do: take its page, lease and fill, commit, or be given up.
    fn in_a_write(&self, system: &System, spent: &Spent, who: usize, page: Option<u8>, actions: &mut Vec<Action>) {
        let process = system.processes[who];
        let loads = process.loads();
        let keeps: Vec<u8> = if self.protocol.a_lease_in_a_write_passes_over_what_it_took {
            page.into_iter().chain(loads.iter().map(|load| load.extent)).collect()
        } else {
            Vec::new()
        };
        if page.is_none() {
            actions.extend(self.given(system, &keeps).into_iter().map(|extent| Action::Take(who, extent)));
        }
        let more = spent.values < self.values;
        if self.loads == 0 && process == Process::Idle && more {
            actions.extend(self.given(system, &keeps).into_iter().map(|extent| Action::Lease(who, extent)));
        }
        let loading = matches!(process, Process::Idle | Process::Loads { .. });
        if loading && loads.len() < usize::from(self.loads) && more {
            actions.extend(self.given(system, &keeps).into_iter().map(|extent| Action::Load(who, extent)));
        }
        if loads.iter().any(|load| !load.filled) {
            actions.push(Action::Fill(who));
        }
        // Read back from the cache, which has what was filled whether or not the disk does.
        if loads.iter().any(|load| load.filled && !load.read_back) {
            actions.push(Action::ReadBack(who));
        }
        let what = match process {
            Process::Idle => Some(What::Commit),
            Process::Leased { extent, value, filled: true } => Some(What::Link { extent, value }),
            Process::Loads { first, second } if loads.iter().all(|load| load.read_back) => Some(What::Plant {
                first: (first.extent, first.value),
                second: second.map(|load| (load.extent, load.value)),
            }),
            Process::Leased { filled: false, .. } | Process::Linked { .. } | Process::Loads { .. } => None,
        };
        let filled_in_it = matches!(what, Some(What::Link { .. } | What::Plant { .. }));
        let refused =
            system.poisoned && filled_in_it && self.protocol.a_write_looks_at_the_flag_again_before_its_record;
        if let Some(what) = what.filter(|_| !refused) {
            let pages = page.map_or_else(|| self.given(system, &keeps), |page| vec![page]);
            actions.extend(pages.into_iter().map(|extent| Action::Write(who, what, extent)));
        }
        actions.push(Action::Abort(who));
    }

    /// Whether a process may begin a turn that is not a mending.
    fn may_begin(&self, system: &System) -> bool {
        system.turn.is_none() && !system.in_progress && !system.poisoned
    }
}

impl Parted for Linking {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            committed: 0,
            held: [Held::Free; EXTENTS],
            end: 0,
            in_progress: false,
            tail: None,
            leases: [None; EXTENTS],
            bytes: [Bytes::Nothing; EXTENTS],
            turn: None,
            processes: [Process::Idle; PROCESSES],
            values: 0,
            poisoned: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        // A lease, and the clearing of one, are turns that make no commit.
        let leases = system.turn.is_none() && (!system.in_progress || !self.protocol.a_turn_mends_first);
        for who in 0..self.processes {
            if spent.deaths < self.deaths {
                actions.push(Action::Dies(who));
            }
            // A value filled outside a write is synced outside the lock, before its link's turn.
            let syncs = matches!(system.processes[who], Process::Leased { filled: true, .. })
                && system.turn.is_none_or(|turn| turn.who != who);
            if syncs && !system.poisoned && spent.failed_syncs < self.failed_syncs {
                actions.push(Action::SyncFails(who));
            }
            if let Process::Leased { filled: false, .. } = system.processes[who] {
                actions.push(Action::Fill(who));
            }
            if leases {
                match system.processes[who] {
                    Process::Idle if spent.values < self.values && !system.poisoned => {
                        actions.extend(self.given(system, &[]).into_iter().map(|extent| Action::Lease(who, extent)));
                    }
                    Process::Leased { .. } => actions.push(Action::GivesUp(who)),
                    Process::Idle | Process::Linked { .. } | Process::Loads { .. } => {}
                }
                for extent in 0..self.extents {
                    let clears = match system.leases[usize::from(extent)] {
                        Some(Owner::Gone) => true,
                        Some(Owner::Process(owner)) => owner != who && !self.protocol.a_live_process_s_entry_is_left,
                        None => false,
                    };
                    if clears {
                        actions.push(Action::Clear(who, extent));
                    }
                }
            }
            if self.may_begin(system) {
                let write = |what: What| {
                    self.given(system, &[]).into_iter().map(move |extent| Action::Write(who, what, extent))
                };
                if spent.commits < self.commits {
                    actions.extend(write(What::Commit));
                }
                if spent.opens < self.opens && system.processes[who] == Process::Idle {
                    actions.push(Action::Open(who));
                }
                if let Process::Leased { extent, value, filled: true } = system.processes[who] {
                    actions.extend(write(What::Link { extent, value }));
                }
                if spent.deletes < self.deletes {
                    for extent in 0..system.end {
                        if matches!(system.held[usize::from(extent)], Held::Linked(_)) {
                            actions.extend(write(What::Delete { extent }));
                        }
                    }
                }
            }
            match system.turn {
                None if system.in_progress => match system.tail {
                    None => actions.push(Action::Clean(who)),
                    Some(what) => {
                        let named: Vec<u8> = match what {
                            _ if !self.protocol.mending_keeps_what_the_record_names => Vec::new(),
                            What::Link { extent, .. } => vec![extent],
                            What::Plant { first, second } => {
                                core::iter::once(first).chain(second).map(|(extent, _)| extent).collect()
                            }
                            What::Commit | What::Delete { .. } => Vec::new(),
                        };
                        actions.extend(self.given(system, &named).into_iter().map(|extent| Action::Mend(who, extent)));
                    }
                },
                Some(turn) if turn.who == who => match turn.stage {
                    Stage::Open(page) => self.in_a_write(system, spent, who, page, &mut actions),
                    Stage::Written(_) if !turn.mends => {
                        actions.push(Action::Append(who));
                        // A write held open is refused as its commit places its pages, before anything is appended.
                        if turn.opened {
                            actions.push(Action::Abort(who));
                        }
                    }
                    Stage::Written(_) | Stage::Appended(_) => actions.push(Action::Publish(who)),
                    Stage::Published => actions.push(Action::End(who)),
                },
                _ => {}
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        let commit = system.committed + 1;
        match *action {
            Action::Lease(who, extent) => {
                system.values += 1;
                system.leases[usize::from(extent)] = Some(Owner::Process(who));
                system.processes[who] = Process::Leased { extent, value: system.values, filled: false };
            }
            Action::Fill(who) => match system.processes[who] {
                Process::Leased { extent, value, .. } => {
                    system.bytes[usize::from(extent)] = Bytes::Value(value);
                    system.processes[who] = Process::Leased { extent, value, filled: true };
                }
                Process::Loads { mut first, mut second } => {
                    let load = if first.filled { second.as_mut().expect("one is not filled") } else { &mut first };
                    system.bytes[usize::from(load.extent)] = Bytes::Value(load.value);
                    load.filled = true;
                    system.processes[who] = Process::Loads { first, second };
                }
                Process::Idle | Process::Linked { .. } => unreachable!("it leased or loads"),
            },
            Action::Load(who, extent) => {
                system.values += 1;
                let load = Load { extent, value: system.values, filled: false, read_back: false };
                system.processes[who] = match system.processes[who] {
                    Process::Loads { first, .. } => Process::Loads { first, second: Some(load) },
                    _ => Process::Loads { first: load, second: None },
                };
            }
            Action::ReadBack(who) => {
                let Process::Loads { mut first, mut second } = system.processes[who] else { unreachable!("it loads") };
                let load = if first.filled && !first.read_back {
                    &mut first
                } else {
                    second.as_mut().expect("one is filled and not read back")
                };
                load.read_back = true;
                system.processes[who] = Process::Loads { first, second };
            }
            Action::GivesUp(who) => {
                let Process::Leased { extent, .. } = system.processes[who] else { unreachable!("it leased") };
                // Another's by now, if it was taken from it.
                if system.leases[usize::from(extent)] == Some(Owner::Process(who)) {
                    system.leases[usize::from(extent)] = None;
                }
                system.processes[who] = Process::Idle;
            }
            Action::Write(who, what, extent) => {
                system.in_progress = true;
                system.bytes[usize::from(extent)] = Bytes::Page(commit);
                if let What::Link { extent, .. } = what
                    && !self.protocol.a_lease_ends_once_its_link_is_published
                {
                    system.leases[usize::from(extent)] = None;
                }
                let opened = system.turn.is_some_and(|turn| turn.opened);
                system.turn = Some(Turn { who, what, stage: Stage::Written(extent), mends: false, opened });
            }
            Action::Open(who) => {
                let turn = Turn { who, what: What::Commit, stage: Stage::Open(None), mends: false, opened: true };
                system.turn = Some(turn);
            }
            Action::Take(_, extent) => {
                system.bytes[usize::from(extent)] = Bytes::Page(commit);
                let turn = system.turn.as_mut().expect("a write is open");
                turn.stage = Stage::Open(Some(extent));
            }
            Action::Abort(who) => {
                if let Process::Leased { extent, .. } = system.processes[who]
                    && self.protocol.a_write_given_up_ends_its_lease
                    && system.leases[usize::from(extent)] == Some(Owner::Process(who))
                {
                    system.leases[usize::from(extent)] = None;
                }
                system.processes[who] = Process::Idle;
                // Nothing was appended: what was under way is given up, and nobody is to mend it.
                (system.turn, system.in_progress) = (None, false);
            }
            Action::Mend(who, extent) => {
                let what = system.tail.expect("a whole record is there");
                system.bytes[usize::from(extent)] = Bytes::Page(commit);
                system.turn = Some(Turn { who, what, stage: Stage::Written(extent), mends: true, opened: false });
            }
            Action::Clean(_) => system.in_progress = false,
            Action::Append(_) => {
                let turn = system.turn.as_mut().expect("a turn is under way");
                let Stage::Written(extent) = turn.stage else { unreachable!("its page is written") };
                turn.stage = Stage::Appended(extent);
                system.tail = Some(turn.what);
            }
            Action::Publish(who) => {
                let turn = system.turn.expect("a turn is under way");
                let (Stage::Written(page) | Stage::Appended(page)) = turn.stage else {
                    unreachable!("it is not published")
                };
                // What the commits up to the newest stopped using is free; what this one does waits.
                for held in &mut system.held {
                    *held = match *held {
                        Held::Waits(of) if of <= system.committed => Held::Free,
                        Held::Page(_) => Held::Waits(commit),
                        held => held,
                    };
                }
                self.hold(&mut system, page, Held::Page(commit));
                match turn.what {
                    What::Commit => {}
                    What::Link { extent, value } => self.hold(&mut system, extent, Held::Linked(value)),
                    What::Plant { first, second } => {
                        for (extent, value) in core::iter::once(first).chain(second) {
                            self.hold(&mut system, extent, Held::Linked(value));
                        }
                        if !turn.mends {
                            system.processes[who] = Process::Idle;
                        }
                    }
                    What::Delete { extent } => system.held[usize::from(extent)] = Held::Waits(commit),
                }
                system.committed = commit;
                (system.tail, system.in_progress) = (None, false);
                system.turn = None;
                if let (What::Link { extent, .. }, false) = (turn.what, turn.mends) {
                    system.processes[who] = Process::Linked { extent };
                    system.turn = Some(Turn { stage: Stage::Published, ..turn });
                }
            }
            Action::End(who) => {
                let Process::Linked { extent } = system.processes[who] else { unreachable!("it linked") };
                if system.leases[usize::from(extent)] == Some(Owner::Process(who)) {
                    system.leases[usize::from(extent)] = None;
                }
                system.processes[who] = Process::Idle;
                system.turn = None;
            }
            Action::Clear(_, extent) => system.leases[usize::from(extent)] = None,
            Action::SyncFails(who) => {
                system.poisoned = true;
                // What is filled and not yet synced is marked clean, and is not on the disk: a load not read back, and a
                // value leased inside a write held open, whose sync comes before its link.
                for (owner, process) in system.processes.iter().enumerate() {
                    let open =
                        system.turn.is_some_and(|turn| turn.who == owner && matches!(turn.stage, Stage::Open(_)));
                    let unsynced: Vec<u8> = match *process {
                        Process::Loads { .. } => process
                            .loads()
                            .into_iter()
                            .filter(|load| load.filled && !load.read_back)
                            .map(|load| load.extent)
                            .collect(),
                        Process::Leased { extent, filled: true, .. } if open || owner == who => vec![extent],
                        Process::Idle | Process::Leased { .. } | Process::Linked { .. } => Vec::new(),
                    };
                    for extent in unsynced {
                        system.bytes[usize::from(extent)] = Bytes::Nothing;
                    }
                }
                // Its own value is given up: its sync failed, and it links nothing.
                let Process::Leased { extent, .. } = system.processes[who] else { unreachable!("it filled") };
                if system.leases[usize::from(extent)] == Some(Owner::Process(who)) {
                    system.leases[usize::from(extent)] = None;
                }
                system.processes[who] = Process::Idle;
            }
            Action::Dies(who) => {
                for lease in &mut system.leases {
                    if *lease == Some(Owner::Process(who)) {
                        *lease = Some(Owner::Gone);
                    }
                }
                system.processes[who] = Process::Idle;
                if system.turn.is_some_and(|turn| turn.who == who) {
                    system.turn = None;
                }
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        let ended = |extent: u8| {
            let at = usize::from(extent);
            before.leases[at].is_some() && after.leases[at].is_none() && !matches!(after.held[at], Held::Linked(_))
        };
        match *action {
            Action::GivesUp(_) | Action::Clear(..) | Action::Abort(_) => {
                if let Action::Abort(who) = *action {
                    ghost.load_left |= matches!(before.processes[who], Process::Loads { .. });
                    ghost.refused_for_a_failed_sync |=
                        before.poisoned && !matches!(before.processes[who], Process::Idle | Process::Linked { .. });
                }
                if let Action::Abort(who) = *action
                    && let Process::Leased { .. } = before.processes[who]
                {
                    let written = before.turn.is_some_and(|turn| matches!(turn.stage, Stage::Written(_)));
                    ghost.given_up_with_a_lease |= !written;
                    ghost.refused_with_a_lease |= written;
                }
                ghost.given_up |=
                    (0..self.extents).filter(|extent| ended(*extent)).fold(0, |all, extent| all | 1 << extent);
            }
            Action::Dies(who) => ghost.load_left |= matches!(before.processes[who], Process::Loads { .. }),
            Action::Write(_, _, extent)
            | Action::Lease(_, extent)
            | Action::Load(_, extent)
            | Action::Mend(_, extent)
            | Action::Take(_, extent) => {
                ghost.leased_after_its_page |= matches!(action, Action::Lease(..))
                    && before.turn.is_some_and(|turn| matches!(turn.stage, Stage::Open(Some(_))));
                ghost.again |= ghost.given_up & 1 << extent != 0;
                ghost.passed |= (before.end..extent).any(|passed| before.leases[usize::from(passed)].is_some());
            }
            Action::Publish(_) => {
                let turn = before.turn.expect("a turn is under way");
                ghost.mended |= turn.mends && matches!(turn.what, What::Link { .. });
                ghost.mended_a_plant |= turn.mends && matches!(turn.what, What::Plant { .. });
                ghost.planted_two |= matches!(turn.what, What::Plant { second: Some(_), .. });
                ghost.linked_in_a_write |= turn.opened && matches!(turn.what, What::Link { .. });
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Lease(..) | Action::Load(..) => spent.values += 1,
            Action::Write(_, What::Commit, _) => spent.commits += 1,
            Action::Write(_, What::Delete { .. }, _) => spent.deletes += 1,
            Action::Dies(_) => spent.deaths += 1,
            Action::Open(_) => spent.opens += 1,
            Action::SyncFails(_) => spent.failed_syncs += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Bytes, Held, Owner, Process, Stage, State, What};

    /// What the newest commit reaches is what was put there.
    pub fn what_is_reached_is_what_was_written(state: &State) -> bool {
        let system = &state.system;
        system.held.iter().zip(&system.bytes).all(|(held, bytes)| match held {
            Held::Page(commit) => *bytes == Bytes::Page(*commit),
            Held::Linked(value) => *bytes == Bytes::Value(*value),
            Held::Free | Held::Waits(_) | Held::Lost => true,
        })
    }

    /// What a live writer is filling, or has filled and not linked, is leased to it, and nothing the newest commit
    /// reaches, nor the page of a commit being made.
    pub fn what_is_being_filled_is_its_writer_s(state: &State) -> bool {
        let system = &state.system;
        let page = system.turn.and_then(|turn| match turn.stage {
            Stage::Open(page) => page,
            Stage::Written(page) | Stage::Appended(page) => Some(page),
            Stage::Published => None,
        });
        system.processes.iter().enumerate().all(|(who, process)| match process {
            Process::Leased { extent, .. } => {
                let at = usize::from(*extent);
                let links = system.turn.is_some_and(|turn| turn.who == who && matches!(turn.what, What::Link { .. }));
                let reached =
                    at < usize::from(system.end) && matches!(system.held[at], Held::Page(_) | Held::Linked(_));
                !reached && page != Some(*extent) && (links || system.leases[at] == Some(Owner::Process(who)))
            }
            Process::Loads { first, second } => {
                let apart = second.is_none_or(|second| second.extent != first.extent);
                let its = system.turn.is_some_and(|turn| turn.who == who);
                apart
                    && its
                    && core::iter::once(*first).chain(*second).all(|load| {
                        let at = usize::from(load.extent);
                        let reached =
                            at < usize::from(system.end) && matches!(system.held[at], Held::Page(_) | Held::Linked(_));
                        !reached && page != Some(load.extent) && system.leases[at].is_none()
                    })
            }
            Process::Idle | Process::Linked { .. } => true,
        })
    }

    /// Every extent before the end is held, or free, or waits to be.
    pub fn no_extent_is_lost(state: &State) -> bool {
        state.system.held.iter().all(|held| *held != Held::Lost)
    }

    /// Nothing is under way and nothing is left to mend.
    pub fn at_rest(state: &State) -> bool {
        state.system.turn.is_none() && !state.system.in_progress
    }

    /// An entry a live process owns is for the value it is leasing or has linked: none is left by a write given up.
    pub fn no_lease_outlives_its_write(state: &State) -> bool {
        let system = &state.system;
        (0u8..).zip(&system.leases).all(|(extent, lease)| match *lease {
            Some(Owner::Process(who)) => match system.processes[who] {
                Process::Leased { extent: leased, .. } | Process::Linked { extent: leased } => leased == extent,
                Process::Idle | Process::Loads { .. } => false,
            },
            Some(Owner::Gone) | None => true,
        })
    }

    /// No extent is held by a process that is gone.
    pub fn no_lease_outlives_its_process(state: &State) -> bool {
        state.system.leases.iter().all(|lease| *lease != Some(Owner::Gone))
    }

    /// A dead writer's link is mended.
    pub fn a_link_is_mended(state: &State) -> bool {
        state.ghost.mended
    }

    /// A commit takes space past what is leased.
    pub fn a_lease_is_passed_over(state: &State) -> bool {
        state.ghost.passed
    }

    /// What was leased and never linked is given out again.
    pub fn what_was_given_up_is_given_out(state: &State) -> bool {
        state.ghost.again
    }

    /// A write held open leased a value, filled it, and linked it in its own commit.
    pub fn a_value_is_linked_in_a_write(state: &State) -> bool {
        state.ghost.linked_in_a_write
    }

    /// A write held open leased after it had taken its page.
    pub fn a_write_leases_after_its_page(state: &State) -> bool {
        state.ghost.leased_after_its_page
    }

    /// A write held open that leased was given up while it was open.
    pub fn a_write_that_leased_is_given_up(state: &State) -> bool {
        state.ghost.given_up_with_a_lease
    }

    /// A write held open that leased was refused as its commit placed its pages, before anything was appended.
    pub fn a_write_that_leased_is_refused_at_its_commit(state: &State) -> bool {
        state.ghost.refused_with_a_lease
    }

    /// A write held open planted two values it loaded, in its one commit.
    pub fn two_values_are_planted_in_one_commit(state: &State) -> bool {
        state.ghost.planted_two
    }

    /// A dead writer's plant, whose values have no lease, was mended.
    pub fn a_plant_is_mended(state: &State) -> bool {
        state.ghost.mended_a_plant
    }

    /// A write held open that loaded died, or was given up, before its record was whole.
    pub fn a_load_is_left(state: &State) -> bool {
        state.ghost.load_left
    }

    /// A write held open that filled was given up once a sync failed while it held its turn.
    pub fn a_write_is_refused_for_a_failed_sync(state: &State) -> bool {
        state.ghost.refused_for_a_failed_sync
    }

    /// A writer has published its link and not ended its lease, and is the one that does.
    pub fn a_link_is_published_under_its_lease(state: &State) -> bool {
        state.system.turn.is_some_and(|turn| turn.stage == Stage::Published)
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Linking, Protocol};
    use crate::explore::{Check, Finding};

    const RUN: Linking = Linking {
        protocol: Protocol::DESIGN,
        extents: 5,
        commits: 1,
        values: 2,
        deletes: 0,
        deaths: 2,
        opens: 0,
        loads: 0,
        failed_syncs: 0,
        processes: 2,
    };
    /// Writes held open in place of ordinary commits.
    const OPEN: Linking = Linking { commits: 0, opens: 1, ..RUN };
    /// A restore: a write held open that loads two values with no lease and plants them in its one commit.
    const RESTORE: Linking = Linking { loads: 2, ..OPEN };

    fn check(model: &Linking) -> Check<'_, Linking> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("what is reached is what was written", holds::what_is_reached_is_what_was_written)
            .always("what is being filled is its writer's", holds::what_is_being_filled_is_its_writer_s)
            .always("no extent is lost", holds::no_extent_is_lost)
            .always("no lease outlives its write", holds::no_lease_outlives_its_write)
            .ends("no lease outlives its process", holds::no_lease_outlives_its_process)
    }

    fn broken(rule: impl FnOnce(&mut Protocol)) -> String {
        broken_in(RUN, rule)
    }

    fn broken_in(model: Linking, rule: impl FnOnce(&mut Protocol)) -> String {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        let report = check(&Linking { protocol, ..model }).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("linking: broken: {property}, in {} steps", trace.steps.len());
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn no_extent_is_given_twice_or_lost_whoever_dies() {
        // A commit to pass over what is leased; a second, and space given out again; values deleted; and a third
        // process, which clears and leases as another mends.
        let sizes = [
            RUN,
            Linking { commits: 2, deaths: 3, ..RUN },
            Linking { commits: 2, deletes: 1, ..RUN },
            Linking { commits: 1, deletes: 1, processes: 3, ..RUN },
            Linking { commits: 2, deaths: 1, processes: 3, values: 3, ..RUN },
        ];
        for model in sizes {
            let report = check(&model).run();
            report.assert_holds();
            eprintln!("linking: {} states, depth {}", report.states, report.depth);
        }
        check(&RUN)
            .sometimes("a link is mended", holds::a_link_is_mended)
            .sometimes("a lease is passed over", holds::a_lease_is_passed_over)
            .sometimes("what was given up is given out", holds::what_was_given_up_is_given_out)
            .sometimes("a link is published under its lease", holds::a_link_is_published_under_its_lease)
            .run()
            .assert_holds();
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn a_write_held_open_leases_and_links_with_no_extent_given_twice_or_lost() {
        // An ordinary commit beside it, to pass over what it leases; two, one after another, and a value given up by
        // the first given out to the second; a delete; and a third process.
        let sizes = [
            OPEN,
            Linking { commits: 1, ..OPEN },
            Linking { opens: 2, deaths: 1, values: 3, ..OPEN },
            Linking { commits: 1, deletes: 1, ..OPEN },
            Linking { deaths: 1, processes: 3, ..OPEN },
            Linking { opens: 2, commits: 1, ..OPEN },
            Linking { opens: 2, deaths: 2, processes: 3, ..OPEN },
        ];
        for model in sizes {
            let report = check(&model).run();
            report.assert_holds();
            eprintln!("linking, writes held open: {} states, depth {}", report.states, report.depth);
        }
        check(&Linking { commits: 1, ..OPEN })
            .sometimes("a value is linked in a write", holds::a_value_is_linked_in_a_write)
            .sometimes("a write leases after its page", holds::a_write_leases_after_its_page)
            .sometimes("a write that leased is given up", holds::a_write_that_leased_is_given_up)
            .sometimes(
                "a write that leased is refused at its commit",
                holds::a_write_that_leased_is_refused_at_its_commit,
            )
            .sometimes("a link is mended", holds::a_link_is_mended)
            .sometimes("a lease is passed over", holds::a_lease_is_passed_over)
            .sometimes("what was given up is given out", holds::what_was_given_up_is_given_out)
            .run()
            .assert_holds();
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    #[ignore = "17.0 million states, 4.7 GB: the nightly's long job runs it"]
    fn two_writes_held_open_and_a_commit_give_three_values_with_no_extent_given_twice_or_lost() {
        let report = check(&Linking { opens: 2, commits: 1, values: 3, ..OPEN }).limit(64_000_000).run();
        report.assert_holds();
        eprintln!("linking, writes held open: {} states, depth {}", report.states, report.depth);
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn a_restore_that_loads_with_no_lease_gives_no_extent_twice_or_loses_one() {
        // A commit beside it; another that leases outside it, to be passed over; a delete; a third process; and two
        // restores, one after another, with a value each.
        let sizes = [
            RESTORE,
            Linking { commits: 1, ..RESTORE },
            Linking { values: 3, ..RESTORE },
            Linking { commits: 1, deletes: 1, ..RESTORE },
            Linking { deaths: 1, processes: 3, ..RESTORE },
            Linking { opens: 2, loads: 1, ..RESTORE },
        ];
        for model in sizes {
            let report = check(&model).run();
            report.assert_holds();
            eprintln!("linking, a restore: {} states, depth {}", report.states, report.depth);
        }
        check(&Linking { values: 3, ..RESTORE })
            .sometimes("two values are planted in one commit", holds::two_values_are_planted_in_one_commit)
            .sometimes("a plant is mended", holds::a_plant_is_mended)
            .sometimes("a load is left", holds::a_load_is_left)
            .sometimes("a lease is passed over", holds::a_lease_is_passed_over)
            .run()
            .assert_holds();
    }

    /// A writer dies with its plant's record whole, and the next mends it in pages taken from what is free: an extent
    /// the record names is free by every commit, and no lease keeps it.
    #[test]
    fn a_plant_mended_without_keeping_what_its_record_names_is_mended_over() {
        let found = broken_in(RESTORE, |rules| rules.mending_keeps_what_the_record_names = false);
        assert_eq!(found, "what is reached is what was written");
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn a_write_that_filled_inside_its_turn_links_nothing_a_failed_sync_left_unwritten() {
        // Another process leases and fills a value outside, and its sync fails while a restore, or a write that
        // stages a value inside it, holds its turn.
        let sizes = [
            Linking { failed_syncs: 1, values: 2, loads: 1, ..RESTORE },
            Linking { failed_syncs: 1, values: 3, ..RESTORE },
            Linking { failed_syncs: 1, values: 2, ..OPEN },
        ];
        for model in sizes {
            let report = check(&model)
                .sometimes("a write is refused for a failed sync", holds::a_write_is_refused_for_a_failed_sync)
                .run();
            report.assert_holds();
            eprintln!("linking, a failed sync: {} states, depth {}", report.states, report.depth);
        }
    }

    /// Another process's sync fails while a restore holds its turn, and marks what the restore filled clean though it
    /// is not on the disk; the restore's own sync writes nothing, its read-back reads the cache, and its plant reaches
    /// what was there before.
    #[test]
    fn a_restore_that_looks_at_the_flag_only_as_it_begins_plants_what_is_not_on_the_disk() {
        let model = Linking { failed_syncs: 1, values: 2, loads: 1, ..RESTORE };
        let found = broken_in(model, |rules| rules.a_write_looks_at_the_flag_again_before_its_record = false);
        assert_eq!(found, "what is reached is what was written");
    }

    /// And so does a write that stages a value inside it and links it.
    #[test]
    fn a_write_that_stages_inside_it_and_looks_only_as_it_begins_links_what_is_not_on_the_disk() {
        let model = Linking { failed_syncs: 1, values: 2, ..OPEN };
        let found = broken_in(model, |rules| rules.a_write_looks_at_the_flag_again_before_its_record = false);
        assert_eq!(found, "what is reached is what was written");
    }

    /// A restore loads its second value into the extent of its first, or of its page: nothing but the write's own
    /// space keeps either.
    #[test]
    fn a_load_over_what_its_write_took_is_filled_over_it() {
        let found = broken_in(RESTORE, |rules| rules.a_lease_in_a_write_passes_over_what_it_took = false);
        assert_eq!(found, "what is being filled is its writer's");
    }

    /// A write takes its page, and then leases that page as free, since no commit has said it is not: the value is
    /// filled over the commit's page.
    #[test]
    fn a_lease_in_a_write_over_what_it_took_is_filled_over_its_page() {
        let found = broken_in(OPEN, |rules| rules.a_lease_in_a_write_passes_over_what_it_took = false);
        assert_eq!(found, "what is being filled is its writer's");
    }

    /// A write that leased is given up and its lease is not ended: its process lives on, so nobody else clears it.
    #[test]
    fn a_write_given_up_with_its_lease_left_holds_the_extent_for_good() {
        let found = broken_in(OPEN, |rules| rules.a_write_given_up_ends_its_lease = false);
        assert_eq!(found, "no lease outlives its write");
    }

    #[test]
    fn space_given_out_over_a_lease_is_filled_by_two() {
        let found = broken(|rules| rules.what_is_leased_is_passed_over = false);
        assert_eq!(found, "what is being filled is its writer's");
    }

    /// A writer dies with its link's record whole. The next clears its entry before it has mended and leases the extent
    /// the record names, and the mended link then reaches what it is filling.
    #[test]
    fn a_turn_that_does_not_mend_first_mends_a_link_over() {
        let found = broken(|rules| rules.a_turn_mends_first = false);
        assert_eq!(found, "what is being filled is its writer's");
    }

    #[test]
    fn an_entry_cleared_under_a_live_process_is_filled_by_two() {
        let found = broken(|rules| rules.a_live_process_s_entry_is_left = false);
        assert_eq!(found, "what is being filled is its writer's");
    }

    /// A commit takes the page past one that is leased, and the end with it; the lease ends with no link.
    #[test]
    fn what_a_commit_passes_over_and_says_nothing_of_is_lost() {
        let found = broken(|rules| rules.what_is_passed_over_is_free = false);
        assert_eq!(found, "no extent is lost");
    }

    /// A writer ends its lease as it begins to link, and dies with the record whole: mending it takes its page from the
    /// extent it names.
    #[test]
    fn a_lease_ended_before_its_link_is_published_is_mended_over() {
        let found = broken(|rules| {
            rules.a_lease_ends_once_its_link_is_published = false;
            rules.mending_keeps_what_the_record_names = false;
        });
        assert_eq!(found, "what is reached is what was written");
    }

    #[test]
    fn a_lease_may_end_sooner_where_mending_keeps_what_the_record_names() {
        let protocol = Protocol {
            a_lease_ends_once_its_link_is_published: false,
            mending_keeps_what_the_record_names: true,
            ..Protocol::DESIGN
        };
        check(&Linking { protocol, ..RUN }).run().assert_holds();
    }

    /// For a link, its lease alone keeps what its record names while it is mended.
    #[test]
    fn a_link_s_lease_alone_keeps_its_extent_while_it_is_mended() {
        let protocol = Protocol { mending_keeps_what_the_record_names: false, ..Protocol::DESIGN };
        check(&Linking { protocol, ..RUN }).run().assert_holds();
        check(&Linking { protocol, ..OPEN }).run().assert_holds();
    }
}
