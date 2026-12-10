//! A write that begins without listing the directory (`docs/track.md`, W4): a word in the lock file's memory that a
//! process adds to as it attaches, and a writer that asks the system which processes there are only once the word
//! has moved since it last asked.
//!
//! Today every write's look lists the database's directory (`System::others`) to learn which processes have a lock
//! file, and looks at the slots of each. The listing is most of what a write's begin costs, and it grows with the
//! journal's segments, which lie in the same directory. The protocol this model holds:
//!
//! 1. A process that attaches makes its own lock file, then adds one to the word, and only then may any of its
//!    readers mark a slot. It does so each time it attaches: its file has a new name each time (design.md, A
//!    process's own lock says it is there), which a listing made before has not found.
//! 2. A writer keeps the processes its last listing found and the word's value, loaded before that listing. Under
//!    the writer lock it loads the word: if it has not moved, it looks at the slots of the processes it kept and
//!    asks the system nothing; if it has, it loads the word, lists again, and keeps the two.
//! 3. Nothing else of the look changes: a slot found pending is given the newest commit, and the oldest number
//!    held is the floor below which what commits freed is reused.
//!
//! **The word only grows, and is compared for equality.** A writer's "moved since I listed" is the word loaded now
//! being other than the value it kept. The word is added to once at each attach and set nowhere else. The lock file's
//! memory is laid out, with the word at zero, only by an opener that found by their locks that nobody is there, so no
//! process keeps a value from before it. A recovery raises the generation and leaves the word as it is, and a writer
//! that attaches again after one keeps nothing from its attachment before: its first write lists. In the kernel the
//! word is 64 bits: to come round to a value a writer kept, 2^64 attaches would have to come between two of its
//! writes, which at a million a second is more than half a million years. So that is ruled out by its width, and the
//! model's word, a number that never comes round, is the kernel's.
//!
//! **Why it holds.** A process the kept listing did not find made its lock file after that listing began, since a
//! listing finds a file made before it began and not gone. It added to the word after it made its file, so after
//! the value kept was loaded. Either the writer's load of the word comes after the add, and it sees the word moved
//! and lists again, finding the file; or it comes before, and then so does every slot that process's readers mark,
//! which they mark only after the add. A reader that marks its slot after the writer took the writer lock loads a
//! committed number no older than the newest the writer has, and the writer reuses nothing at or past that. It is
//! the argument `readers.rs` makes for a block made during a look, moved from the block to the process.
//!
//! **What the model keeps.** Two processes besides the writer's, each attaching (its file made under a new name, the
//! word added to), going (its file deleted once its reader has ended) and attaching again; each with one reader that
//! marks its slot pending, loads the committed number, and swaps the mark for it, or takes what a writer gave it. One
//! writer process, writing again and again: it begins under the writer lock, loads the word, lists a process at a time
//! if the word moved (a listing is not one step: a file made while it goes may be found or not), looks at the slots of
//! each file it kept that is still there under the name it found, reuses below the oldest number held, and commits. The
//! word is a number that only grows.
//!
//! **Each rule alone.** Taken away one at a time, every rule above lets a page be reused under a reader, and
//! listing at every write, as the kernel does today, lists more than the word moved: a reader that marks before its
//! process adds (17 steps), a process that adds before it makes its file (18), a writer that keeps the word as
//! loaded after its listing (18), a process that adds only the first time it attaches (20), and the listing at
//! every write (10). With all of them, two processes, three attaches, three reads and three commits are 3.1 million
//! states.
//!
//! What it leaves out, each the business of a model of its own: leases and expiry (`reclaim.rs`), a process that
//! dies (its file stays, and its slots are looked at until their leases run out; the word does not move for a
//! death and need not), a recovery (it raises the generation, and a process that attaches again is a process
//! attaching), a second writer process (each keeps its own listing and value, and the argument above is about one
//! writer's own loads), and the writer's own readers (it always looks at its own blocks).
//!
//! **Blocks are files of the model.** A process's reader slots are in blocks of its own lock file, made as its
//! readers need them, and a writer that kept its listing has to know of every block, not only every process. The
//! kernel takes each block to be one of the model's processes, named by its process's attach. Making a block is the
//! model's MakeFile and then Add. A process's own lock file with no block in it has no slot for a writer to look at,
//! so the kernel adds nothing as a process attaches: its first block, made by its first reader, is its attach. A
//! real listing (`System::others`, then each process's blocks asked for from the first until there is none) is the
//! model's ListOne over each block in turn, so a block made after the scan passed it is not found, as a file made
//! after ListOne passed it is not. A process going is its blocks going, one after another. So every run of the
//! kernel's is a run of the model, and a block made and not added for is `added_at_every_attach: false`'s break.
//! That holds on three things the model does not check, each held by the kernel and its tests:
//!
//! 1. A process's blocks are made only by that process, in order from the first, and none goes but all of them with
//!    its own lock file: so "from the first until there is none" finds every block made before the scan passed
//!    it, with no hole to stop it early. `System::slots` makes a block only for the process that asks for its own,
//!    and `Hold::begin_read` asks for its own from the first; `System::forget` deletes the file, which holds them all.
//! 2. Make, then add, then mark, where every block is made: `Hold::begin_read`, as it asks for one past the last it
//!    has, the first included. A process that dies between the make and the add leaves a block no slot of which is
//!    marked. What the kernel needs of the order is less than the model's rule: the add before the reader loads the
//!    root word. A kernel reader reads the root the root word names once its slot holds, never older than what it
//!    holds, so a reader that marked before the add but loads the root after it is safe: a writer that missed its
//!    slot reuses only pages older than any root the reader can then load. The kernel keeps the model's order all the
//!    same. Held by `kernel/tests/membership.rs`: a block made as the writer's listing passed it, and a reader that
//!    starts in a new block while writes run between its load of the root word and its read of that root, which
//!    fails where the add is moved past that load.
//! 3. A name is never used again: a kept mapping of a gone process's block never reaches another process's slots.
//!    It is `System::me`'s contract, a number no other process of the database has or ever had, which names the
//!    process's own lock file; so it holds whatever order a forget and a new file come in.

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A writer that finds the word as it was when it last listed looks at the processes it listed then, and asks
    /// the system nothing. Without it, it lists at every write, as the kernel does before W4.
    pub listing_skipped_while_the_word_stands: bool,
    /// A process adds to the word before any of its readers marks a slot, and not at any time after its file is
    /// made.
    pub added_before_the_first_mark: bool,
    /// A process makes its own lock file before it adds to the word, and not after.
    pub file_before_the_add: bool,
    /// The value a writer keeps with what its listing found is the word as it loaded it before the listing, and
    /// not as it loads it after.
    pub word_loaded_before_the_listing: bool,
    /// A process adds to the word each time it attaches, and not only the first time: one that went and came back,
    /// as a process id used again does, has a file of a new name that a kept listing did not find.
    pub added_at_every_attach: bool,
}

impl Protocol {
    /// The protocol as `docs/track.md` W4 has it.
    pub const DESIGN: Protocol = Protocol {
        listing_skipped_while_the_word_stands: true,
        added_before_the_first_mark: true,
        file_before_the_add: true,
        word_loaded_before_the_listing: true,
        added_at_every_attach: true,
    };
}

/// The processes besides the writer's.
const PROCESSES: usize = 2;

/// A run: the protocol, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Membership {
    /// The rules it keeps.
    pub protocol: Protocol,
    /// How many commits the writer makes.
    pub commits: u8,
    /// How many times a process attaches, all of them together.
    pub attaches: u8,
    /// How many times a reader marks its slot, all of them together.
    pub reads: u8,
}

/// A reader's slot, as the writer and the reader see it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Slot {
    /// No reader's.
    Empty,
    /// Marked by its reader, which is loading the committed number.
    Pending,
    /// Given this snapshot by a writer that found it pending.
    Given(u8),
    /// Holding this snapshot.
    Holding(u8),
}

/// Where a reader is in its own steps.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Reader {
    /// Not reading, its slot empty.
    Idle,
    /// Its slot marked pending.
    Marked,
    /// The committed number loaded, the swap to come.
    Loaded(u8),
    /// Reading the snapshot its slot holds.
    Reading,
}

/// A process besides the writer's.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Process {
    /// Its own lock file is there.
    pub file: bool,
    /// The name its file was last made under: a new one at each attach, never used twice, so a listing that
    /// found it before it went and came back did not find the file it has now.
    pub name: u8,
    /// It has added to the word since it last attached.
    pub added: bool,
    /// Its reader's slot.
    pub slot: Slot,
    /// Where its reader is.
    pub reader: Reader,
}

impl Process {
    const GONE: Process = Process { file: false, name: 0, added: false, slot: Slot::Empty, reader: Reader::Idle };

    /// Attached, as far as it can be: its file made and the word added to.
    fn attached(&self) -> bool {
        self.file && self.added
    }
}

/// Where the writer is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Writer {
    /// Not writing.
    Idle,
    /// The writer lock held, the word not yet loaded.
    Begun,
    /// Listing the processes one at a time: the word's value loaded before it, if it was, and which it has found.
    Listing {
        /// The word as loaded before the listing, where it is kept so.
        value: Option<u8>,
        /// The process it lists next.
        at: usize,
        /// The name of the file each it has listed has, if it has one.
        found: [Option<u8>; PROCESSES],
    },
    /// The listing done, to be kept with the word's value: as loaded before it, or loaded now.
    Listed {
        /// The word as loaded before the listing, where it is kept so.
        value: Option<u8>,
        /// The name of the file each process has, if it has one.
        found: [Option<u8>; PROCESSES],
    },
    /// Looking at the slots of the processes it kept, one at a time, and the oldest number held so far.
    Looking {
        /// The files its kept listing found, by name.
        kept: [Option<u8>; PROCESSES],
        /// The process it looks at next.
        at: usize,
        /// The oldest number a slot it looked at holds.
        oldest: Option<u8>,
    },
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The word in the lock file's memory.
    pub word: u8,
    /// The newest commit's number.
    pub committed: u8,
    /// What the commits up to here freed is reused: every snapshot before it is gone.
    pub reused: u8,
    /// The processes besides the writer's.
    pub processes: [Process; PROCESSES],
    /// Where the writer is.
    pub writer: Writer,
    /// What the writer's last listing found, and the word's value it keeps with it.
    pub kept: Option<([Option<u8>; PROCESSES], u8)>,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// How many times the writer listed the processes.
    pub listings: u8,
    /// How many times a process added to the word.
    pub adds: u8,
    /// A write looked without listing while a reader held a snapshot.
    pub skipped_with_a_holder: bool,
    /// A process added to the word while the writer was listing.
    pub added_during_a_listing: bool,
    /// A reader took a snapshot a writer gave it.
    pub given_taken: bool,
    /// A reader held a snapshot in a process the writer's kept listing did not find, while the writer looked at
    /// slots.
    pub held_unlisted: bool,
    /// A process came back under a new name while the writer's kept listing had its old one.
    pub came_back_while_kept: bool,
}

/// How much of the run is spent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    /// Commits made.
    pub commits: u8,
    /// Processes attached.
    pub attaches: u8,
    /// Slots marked.
    pub reads: u8,
}

/// A state of the model, whole.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that happens, whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// A process makes its own lock file.
    MakeFile(usize),
    /// A process adds one to the word.
    Add(usize),
    /// A process whose reader has ended deletes its file and goes.
    Go(usize),
    /// A reader marks its slot pending.
    Mark(usize),
    /// A reader loads the committed number.
    Load(usize),
    /// A reader swaps its mark for what it loaded, or takes what it was given.
    Swap(usize),
    /// A reader ends, its slot emptied.
    End(usize),
    /// The writer takes the writer lock.
    Begin,
    /// The writer loads the word.
    LoadWord,
    /// The writer lists one process: whether its file is there.
    ListOne,
    /// The writer, its listing done, keeps it.
    KeepListing,
    /// The writer looks at one process's slot.
    LookOne,
    /// The writer reuses below the oldest number held, commits, and lets the writer lock go.
    Commit,
}

impl Membership {
    fn may_mark(&self, process: &Process) -> bool {
        let added = process.added || !self.protocol.added_before_the_first_mark;
        process.file && added && process.reader == Reader::Idle && process.slot == Slot::Empty
    }
}

impl Parted for Membership {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            word: 0,
            committed: 0,
            reused: 0,
            processes: [Process::GONE; PROCESSES],
            writer: Writer::Idle,
            kept: None,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, process) in system.processes.iter().enumerate() {
            let attaching = spent.attaches < self.attaches;
            if self.protocol.file_before_the_add {
                if !process.file && !process.added && attaching {
                    actions.push(Action::MakeFile(at));
                }
                if process.file && !process.added {
                    actions.push(Action::Add(at));
                }
            } else {
                if !process.file && !process.added && attaching {
                    actions.push(Action::Add(at));
                }
                if !process.file && process.added {
                    actions.push(Action::MakeFile(at));
                }
            }
            if process.attached() && process.reader == Reader::Idle && process.slot == Slot::Empty {
                actions.push(Action::Go(at));
            }
            if self.may_mark(process) && spent.reads < self.reads {
                actions.push(Action::Mark(at));
            }
            match process.reader {
                Reader::Idle => {}
                Reader::Marked => actions.push(Action::Load(at)),
                Reader::Loaded(_) => actions.push(Action::Swap(at)),
                Reader::Reading => actions.push(Action::End(at)),
            }
        }
        match system.writer {
            Writer::Idle if spent.commits < self.commits => actions.push(Action::Begin),
            Writer::Idle => {}
            Writer::Begun => actions.push(Action::LoadWord),
            Writer::Listing { .. } => actions.push(Action::ListOne),
            Writer::Listed { .. } => actions.push(Action::KeepListing),
            Writer::Looking { at, .. } if at < PROCESSES => actions.push(Action::LookOne),
            Writer::Looking { .. } => actions.push(Action::Commit),
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::MakeFile(at) => {
                let process = &mut system.processes[at];
                process.file = true;
                process.name += 1;
                // Come back, and taken to be attached as it was before.
                process.added |= process.name > 1 && !self.protocol.added_at_every_attach;
            }
            Action::Add(at) => {
                system.word += 1;
                system.processes[at].added = true;
            }
            Action::Go(at) => system.processes[at] = Process { name: system.processes[at].name, ..Process::GONE },
            Action::Mark(at) => {
                system.processes[at].slot = Slot::Pending;
                system.processes[at].reader = Reader::Marked;
            }
            Action::Load(at) => system.processes[at].reader = Reader::Loaded(system.committed),
            Action::Swap(at) => {
                let Reader::Loaded(loaded) = system.processes[at].reader else { unreachable!("a reader that loaded") };
                let process = &mut system.processes[at];
                process.slot = match process.slot {
                    Slot::Pending => Slot::Holding(loaded),
                    Slot::Given(given) => Slot::Holding(given),
                    slot => unreachable!("a reader's own slot is pending or given while it starts: {slot:?}"),
                };
                process.reader = Reader::Reading;
            }
            Action::End(at) => {
                system.processes[at].slot = Slot::Empty;
                system.processes[at].reader = Reader::Idle;
            }
            Action::Begin => system.writer = Writer::Begun,
            Action::LoadWord => {
                let word = system.word;
                system.writer = match system.kept {
                    Some((kept, value)) if value == word && self.protocol.listing_skipped_while_the_word_stands => {
                        Writer::Looking { kept, at: 0, oldest: None }
                    }
                    _ => {
                        let value = self.protocol.word_loaded_before_the_listing.then_some(word);
                        Writer::Listing { value, at: 0, found: [None; PROCESSES] }
                    }
                };
            }
            Action::ListOne => {
                let Writer::Listing { value, at, mut found } = system.writer else { unreachable!("listing") };
                let process = &system.processes[at];
                found[at] = process.file.then_some(process.name);
                system.writer = match at + 1 {
                    PROCESSES => Writer::Listed { value, found },
                    next => Writer::Listing { value, at: next, found },
                };
            }
            Action::KeepListing => {
                let Writer::Listed { value, found } = system.writer else { unreachable!("listed") };
                system.kept = Some((found, value.unwrap_or(system.word)));
                system.writer = Writer::Looking { kept: found, at: 0, oldest: None };
            }
            Action::LookOne => {
                let Writer::Looking { kept, at, mut oldest } = system.writer else { unreachable!("looking") };
                let newest = system.committed;
                let process = &mut system.processes[at];
                // A file listed and gone since has no slots to look at, and one made since under a new name was not
                // listed.
                if process.file && kept[at] == Some(process.name) {
                    match process.slot {
                        Slot::Empty => {}
                        Slot::Pending => {
                            process.slot = Slot::Given(newest);
                            oldest = Some(oldest.map_or(newest, |oldest| oldest.min(newest)));
                        }
                        Slot::Given(held) | Slot::Holding(held) => {
                            oldest = Some(oldest.map_or(held, |oldest| oldest.min(held)));
                        }
                    }
                }
                system.writer = Writer::Looking { kept, at: at + 1, oldest };
            }
            Action::Commit => {
                let Writer::Looking { oldest, .. } = system.writer else { unreachable!("looked") };
                let floor = oldest.map_or(system.committed, |oldest| oldest.min(system.committed));
                system.reused = system.reused.max(floor);
                system.committed += 1;
                system.writer = Writer::Idle;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match action {
            Action::Add(_) => {
                ghost.adds += 1;
                ghost.added_during_a_listing |= matches!(before.writer, Writer::Listing { .. } | Writer::Listed { .. });
            }
            Action::LoadWord => match after.writer {
                Writer::Listing { .. } => ghost.listings += 1,
                _ => ghost.skipped_with_a_holder |= after.processes.iter().any(|p| matches!(p.slot, Slot::Holding(_))),
            },
            Action::Swap(at) => ghost.given_taken |= matches!(before.processes[*at].slot, Slot::Given(_)),
            _ => {}
        }
        if let Some((names, _)) = after.kept {
            ghost.came_back_while_kept |= (0..PROCESSES).any(|at| {
                let process = &after.processes[at];
                names[at].is_some_and(|name| process.file && name != process.name)
            });
        }
        if let Writer::Looking { kept, .. } = after.writer {
            ghost.held_unlisted |= (0..PROCESSES).any(|at| {
                let process = &after.processes[at];
                kept[at] != Some(process.name) && matches!(process.slot, Slot::Holding(_))
            });
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commit => spent.commits += 1,
            Action::MakeFile(_) if self.protocol.file_before_the_add => spent.attaches += 1,
            Action::Add(_) if !self.protocol.file_before_the_add => spent.attaches += 1,
            Action::Mark(_) => spent.reads += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Ghost, Slot, State};

    /// No snapshot a reader holds is reused: every number a slot holds, or was given, is at or past the floor
    /// below which what commits freed is reused.
    pub fn no_snapshot_held_is_reused(state: &State) -> bool {
        let system = &state.system;
        system.processes.iter().all(|process| match process.slot {
            Slot::Holding(held) | Slot::Given(held) => held >= system.reused,
            Slot::Empty | Slot::Pending => true,
        })
    }

    /// The writer lists the processes once, and again only for a process that added to the word: what beginning
    /// costs does not grow with writes.
    pub fn a_write_lists_only_where_the_word_moved(state: &State) -> bool {
        let Ghost { listings, adds, .. } = state.ghost;
        listings <= 1 + adds
    }

    /// A write looked without listing while a reader held a snapshot.
    pub fn a_write_skips_the_listing_with_a_holder(state: &State) -> bool {
        state.ghost.skipped_with_a_holder
    }

    /// A process added to the word while the writer listed.
    pub fn a_process_adds_while_the_writer_lists(state: &State) -> bool {
        state.ghost.added_during_a_listing
    }

    /// A reader took the snapshot a writer gave it.
    pub fn a_reader_takes_what_it_was_given(state: &State) -> bool {
        state.ghost.given_taken
    }

    /// A reader held a snapshot in a process the writer's kept listing did not find, while it looked.
    pub fn a_reader_holds_in_a_process_the_writer_did_not_list(state: &State) -> bool {
        state.ghost.held_unlisted
    }

    /// A process came back under a new name while the writer's kept listing had its old one.
    pub fn a_process_comes_back_under_a_new_name(state: &State) -> bool {
        state.ghost.came_back_while_kept
    }

    /// Something was reused at all: the floor moved.
    pub fn something_is_reused(state: &State) -> bool {
        state.system.reused > 0
    }
}

#[cfg(test)]
mod tests {
    use super::{Membership, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: Membership = Membership { protocol: Protocol::DESIGN, commits: 3, attaches: 3, reads: 3 };

    fn safety(model: &Membership) -> Check<'_, Membership> {
        Check::new(model)
            .may_end(|_| true)
            .limit(20_000_000)
            .always("no snapshot held is reused", holds::no_snapshot_held_is_reused)
            .always("a write lists only where the word moved", holds::a_write_lists_only_where_the_word_moved)
    }

    fn broken(name: &str, protocol: Protocol, property: &str) {
        let report = safety(&Membership { protocol, ..RUN }).run();
        let Finding::Broken { property: broke, trace } = &report.finding else { panic!("{name}: {report}") };
        assert_eq!(*broke, property, "{name}");
        eprintln!("membership: {name}: broken in {} steps", trace.steps.len());
    }

    // holds: cost.write-begins-without-a-listing
    #[test]
    fn a_write_that_skips_the_listing_reuses_nothing_a_reader_holds() {
        let report = safety(&RUN)
            .sometimes("a write skips the listing with a holder", holds::a_write_skips_the_listing_with_a_holder)
            .sometimes("a process adds while the writer lists", holds::a_process_adds_while_the_writer_lists)
            .sometimes("a reader takes what it was given", holds::a_reader_takes_what_it_was_given)
            .sometimes(
                "a reader holds in a process the writer did not list",
                holds::a_reader_holds_in_a_process_the_writer_did_not_list,
            )
            .sometimes("a process comes back under a new name", holds::a_process_comes_back_under_a_new_name)
            .sometimes("something is reused", holds::something_is_reused)
            .run();
        report.assert_holds();
        eprintln!("membership: design: {} states, depth {}", report.states, report.depth);
    }

    /// The rule to break alone (`docs/track.md`): a reader that marks before its process adds to the word holds a
    /// snapshot a writer that skipped the listing does not see.
    #[test]
    fn a_reader_that_marks_before_its_process_adds_holds_what_is_reused() {
        let protocol = Protocol { added_before_the_first_mark: false, ..Protocol::DESIGN };
        broken("marked before the add", protocol, "no snapshot held is reused");
    }

    #[test]
    fn a_process_that_adds_before_it_makes_its_file_is_missed_by_the_listing_the_add_moved() {
        let protocol = Protocol { file_before_the_add: false, ..Protocol::DESIGN };
        broken("added before the file", protocol, "no snapshot held is reused");
    }

    #[test]
    fn a_writer_that_keeps_the_word_as_loaded_after_its_listing_misses_an_add_during_it() {
        let protocol = Protocol { word_loaded_before_the_listing: false, ..Protocol::DESIGN };
        broken("the word loaded after the listing", protocol, "no snapshot held is reused");
    }

    /// A process that adds only the first time it attaches: one that went and came back has a file of a new name,
    /// which the writer's kept listing did not find, and the word stands.
    #[test]
    fn a_process_that_comes_back_without_adding_holds_what_is_reused() {
        let protocol = Protocol { added_at_every_attach: false, ..Protocol::DESIGN };
        broken("no add when it comes back", protocol, "no snapshot held is reused");
    }

    /// The kernel before W4: it lists at every write. It reuses nothing a reader holds, and lists as often as it
    /// writes.
    #[test]
    fn a_writer_that_lists_at_every_write_lists_more_than_the_word_moved() {
        let protocol = Protocol { listing_skipped_while_the_word_stands: false, ..Protocol::DESIGN };
        broken("a listing at every write", protocol, "a write lists only where the word moved");
    }
}
