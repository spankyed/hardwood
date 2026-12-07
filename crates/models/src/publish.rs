//! How a commit is published in the lock file, with a writer dying at any step of it and a reader loading the
//! root word at any moment.
//!
//! A reader finds its tree in one word, the catalog's root page, stored before the committed number and loaded
//! once the reader's slot holds a number (`reclaim.rs`). A writer also leaves in the lock file what the next
//! writer needs and readers do not: where the journal's tail is, the chain hash before it, the catalog's root as
//! a branch entry holds it, the content hash. Those are many words, and a writer can die between any two of its
//! stores.
//!
//! `docs/design.md` (Commit) says that a writer that finds the in-progress word set replays a whole record at the
//! tail, and that the dead writer "published no roots, so nothing says where its pages are: they are free space".
//! With the root in a word of its own, that last is so only if the root word is never stored for a commit whose
//! writer may yet be found dead before it has published. This model is of what makes it so:
//!
//! - **The writer's words are kept twice.** A commit's are written into the copy not in use, and the commit is
//!   published by one store, of the word that says which copy is in use, which is also the in-progress word. A
//!   writer that dies before that store has published nothing; one that dies after it has published everything
//!   the next writer needs.
//! - **The root word and the committed number are stored after that store**, from the copy in use.
//! - **A writer that finds the in-progress word set stores them again from the copy in use** before it does
//!   anything else, then reads the journal from that copy's tail and replays a whole commit it finds there.
//!
//! The model: a database of three places a tree's pages can be, a tree being one page; a journal of whole commit
//! records; the lock file's two copies, the word that chooses between them and says whether a commit is in
//! progress, the root word and the committed number; one writer at a time, which can die at any step; and a
//! reader that holds a number, loads the root word and reads the page it names. A writer puts a tree in any place
//! whose tree no holder can read: not the committed tree, nor one a reader holds, nor one between. A tree a dead
//! writer wrote and never published is in no history, and its place is free.
//!
//! A sync notes the committed number and where its record ends, and would rather not wait for the writer to do it: a
//! unit holds the writer across its caller's calls (`unit.rs`), and a sync that waited would wait for it. So a sync
//! notes them without the lock where it can (`docs/design.md`, Durability):
//!
//! - **It loads the committed number, then reads the copy in use, then loads the number again**, and takes what it
//!   read only if the number is the same both times and is the one the copy says. A copy is written only while it is
//!   not in use, and the copy that was in use for a commit is written again only by the writer two commits on, after
//!   the commit between is numbered: so a number that has not moved, and a copy that names it, is a copy no writer
//!   was writing. Otherwise it takes the lock, as it did before.
//!
//! The model has the writer write a copy a word at a time: its commit, then its tail, as `LockFile::write_words`
//! orders them. The sync is one more process, which may note at any moment, and may note as often as it likes.
//!
//! What it leaves out: a record that is torn (`journal.rs`), more than one page a tree, a reader's start
//! (`reclaim.rs`, here one step), expiry, and what the sync does with what it noted (`vouch.rs`, `held.rs`).

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// The root word is stored only once the copy that names the commit is the one in use.
    pub root_after_the_switch: bool,
    /// A writer that finds the in-progress word set stores the root word and the committed number again from the
    /// copy in use, before anything else.
    pub mender_stores_the_root_again: bool,
    /// The writer's words are kept twice, and a commit is published by switching the copy in use. Without it they
    /// are one copy, written in place, which a death leaves part old and part new.
    pub two_copies: bool,
    /// A sync that notes without the lock loads the committed number again after it has read the copy, and takes
    /// what it read only if the number has not moved.
    pub noter_loads_the_number_again: bool,
    /// It takes what it read only if the copy names the number it loaded.
    pub noter_matches_the_copy: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        root_after_the_switch: true,
        mender_stores_the_root_again: true,
        two_copies: true,
        noter_loads_the_number_again: true,
        noter_matches_the_copy: true,
    };
}

/// How many places a tree can be.
const PLACES: usize = 3;

/// A database, and how much may happen to it.
#[derive(Clone, Copy, Debug)]
pub struct Publishing {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made in the run, the replay of a dead writer's included.
    pub commits: u8,
    /// Writers that may die.
    pub deaths: u8,
    /// Reads made in the run.
    pub reads: u8,
    /// Notes a sync makes without the lock in the run.
    pub notes: u8,
}

/// What one copy of the writer's words says: the commit, where its tree is, and how many records it covers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Copy {
    commit: u8,
    place: u8,
    tail: u8,
    /// A copy written in place and left part-way by a death: it says nothing the next writer can trust.
    torn: bool,
}

/// Where the writer is in a commit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    /// No writer holds the lock.
    Idle,
    /// Holds the lock, has set the in-progress word, and is to write `commit`'s tree.
    Begun { commit: u8, replay: bool },
    /// Is writing the tree into a place: what was there is gone, and the tree is not all there yet.
    Writing { commit: u8, place: u8, replay: bool },
    /// Has written the tree.
    Written { commit: u8, place: u8, replay: bool },
    /// Has appended the commit's record.
    Appended { commit: u8, place: u8 },
    /// Has written the commit word of the copy not in use, and not yet its tail.
    Copying { commit: u8, place: u8 },
    /// Has written the copy not in use.
    Copied { commit: u8, place: u8 },
    /// Has switched the copy in use: the commit is published to the next writer.
    Switched,
    /// Has stored the root word.
    Rooted,
    /// Has stored the committed number.
    Numbered,
    /// Found the in-progress word set, and is to store the root word and the number again.
    Mending,
    /// Has stored the root word again.
    Restored,
    /// Has stored the number again, and is to read the journal from the tail of the copy in use.
    Renumbered,
}

/// Where the reader is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Reader {
    Idle,
    /// Its slot holds this number.
    Holds(u8),
    /// It has loaded the root word: the place, and the commit it expects there.
    Rooted {
        place: u8,
        commit: u8,
    },
}

/// Where a sync noting without the lock is: what it has loaded so far.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Noter {
    Idle,
    /// It loaded the committed number.
    Loaded {
        number: u8,
    },
    /// And the word that says which copy is in use.
    Chose {
        number: u8,
        copy: usize,
    },
    /// And that copy's commit.
    ReadCommit {
        number: u8,
        copy: usize,
        commit: u8,
    },
    /// And its tail.
    ReadTail {
        number: u8,
        commit: u8,
        tail: u8,
    },
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The tree in each place, or none: never written, or being written.
    places: [Option<u8>; PLACES],
    /// The commits whose records are in the journal, in order.
    records: Vec<u8>,
    /// The writer's words, twice, and which is in use.
    copies: [Copy; 2],
    in_use: usize,
    in_progress: bool,
    /// The root word: a place, and the commit whose tree is there, as the page's own stamp says.
    root: (u8, u8),
    committed: u8,
    writer: Writer,
    reader: Reader,
    /// The number the reader's slot holds.
    slot: Option<u8>,
    noter: Noter,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A read found a page that was not the tree the root word said: written over, or being written.
    read_wrong: bool,
    /// A read was of a tree a writer that then died had published.
    read_a_dead_writers_tree: bool,
    /// A writer that found the word set replayed a dead writer's commit.
    replayed: bool,
    /// A writer put a tree where a dead writer's unpublished tree was.
    wrote_over_the_dead: bool,
    /// A writer died after switching and before storing the root word.
    died_switched: bool,
    /// A sync took a commit and a tail that is not where that commit's record ends.
    noted_wrong: bool,
    /// A sync took what it noted while a writer held the lock.
    noted_beside_a_writer: bool,
    /// A sync took what it noted while a commit was being published.
    noted_while_publishing: bool,
}

/// How much of what [`Publishing`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    deaths: u8,
    reads: u8,
    notes: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A writer takes the lock and looks at the in-progress word.
    Begin,
    /// It begins to write its tree into a place.
    Write(u8),
    /// It has written it.
    Wrote,
    /// It appends the commit's record.
    Append,
    /// It writes the copy not in use, or, with one copy, the copy.
    Copy,
    /// It switches the copy in use and clears nothing: the in-progress word is still set.
    Switch,
    /// It stores the root word.
    Root,
    /// It stores the committed number.
    Number,
    /// It clears the in-progress word and lets the lock go.
    Clear,
    /// It stores the root word again from the copy in use.
    Restore,
    /// It stores the committed number again.
    Renumber,
    /// It reads the journal from the tail of the copy in use, and replays a whole commit there or clears the word.
    Mend,
    /// The writer dies, at the step it has reached.
    Die,
    /// The reader's slot comes to hold the committed number.
    Hold,
    /// It loads the root word.
    LoadRoot,
    /// It reads the page the root word named, and ends.
    Read,
    /// It writes the tail word of the copy it is writing.
    CopyTail,
    /// A sync loads the committed number.
    NoteNumber,
    /// It loads the word that says which copy is in use.
    NoteChoice,
    /// It reads that copy's commit word.
    NoteCommit,
    /// It reads that copy's tail word.
    NoteTail,
    /// It loads the committed number again, and takes what it read or does not.
    NoteAgain,
}

impl Publishing {
    /// The copy the next writer goes by.
    fn current(system: &System) -> Copy {
        system.copies[system.in_use]
    }

    /// Whether a place's tree may be written over: it is in no history (a dead writer's), or no holder can read
    /// it, the committed tree and the reader's being holders.
    fn free(system: &System, place: usize) -> bool {
        let Some(tree) = system.places[place] else { return true };
        let committed = Self::current(system).commit;
        let oldest = system.slot.map_or(committed, |held| held.min(committed));
        tree > committed || tree < oldest
    }

    /// Where the record of `commit` ends in the journal: after it, or at the start for the commit before any.
    fn ends(system: &System, commit: u8) -> Option<u8> {
        match commit {
            0 => Some(0),
            _ => system.records.iter().position(|record| *record == commit).map(|at| at as u8 + 1),
        }
    }

    /// The writer's next commit, and whether it replays one already in the journal.
    fn next(system: &System) -> (u8, bool) {
        let current = Self::current(system);
        let replay = usize::from(current.tail) < system.records.len();
        (current.commit + 1, replay)
    }
}

impl Parted for Publishing {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let copy = Copy { commit: 0, place: 0, tail: 0, torn: false };
        let system = System {
            places: [Some(0), None, None],
            records: Vec::new(),
            copies: [copy; 2],
            in_use: 0,
            in_progress: false,
            root: (0, 0),
            committed: 0,
            writer: Writer::Idle,
            reader: Reader::Idle,
            slot: None,
            noter: Noter::Idle,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        let rules = &self.protocol;
        match system.writer {
            Writer::Idle if spent.commits < self.commits || system.in_progress => actions.push(Action::Begin),
            Writer::Idle => {}
            Writer::Begun { .. } => {
                actions.extend(
                    (0..PLACES).filter(|place| Self::free(system, *place)).map(|place| Action::Write(place as u8)),
                );
            }
            Writer::Writing { .. } => actions.push(Action::Wrote),
            Writer::Written { replay: false, .. } => actions.push(Action::Append),
            // A replay's record is in the journal already.
            Writer::Written { replay: true, .. } => actions.push(Action::Copy),
            Writer::Appended { .. } if !rules.root_after_the_switch => actions.push(Action::Root),
            Writer::Appended { .. } => actions.push(Action::Copy),
            Writer::Copying { .. } => actions.push(Action::CopyTail),
            Writer::Copied { .. } => actions.push(Action::Switch),
            Writer::Switched if rules.root_after_the_switch => actions.push(Action::Root),
            Writer::Switched => actions.push(Action::Number),
            Writer::Rooted if rules.root_after_the_switch => actions.push(Action::Number),
            Writer::Rooted => actions.push(Action::Copy),
            Writer::Numbered => actions.push(Action::Clear),
            Writer::Mending if rules.mender_stores_the_root_again => actions.push(Action::Restore),
            Writer::Mending => actions.push(Action::Mend),
            Writer::Restored => actions.push(Action::Renumber),
            Writer::Renumbered => actions.push(Action::Mend),
        }
        if system.writer != Writer::Idle && spent.deaths < self.deaths {
            actions.push(Action::Die);
        }
        match system.reader {
            Reader::Idle if spent.reads < self.reads => actions.push(Action::Hold),
            Reader::Idle => {}
            Reader::Holds(_) => actions.push(Action::LoadRoot),
            Reader::Rooted { .. } => actions.push(Action::Read),
        }
        match system.noter {
            Noter::Idle if spent.notes < self.notes => actions.push(Action::NoteNumber),
            Noter::Idle => {}
            Noter::Loaded { .. } => actions.push(Action::NoteChoice),
            Noter::Chose { .. } => actions.push(Action::NoteCommit),
            Noter::ReadCommit { .. } => actions.push(Action::NoteTail),
            Noter::ReadTail { .. } => actions.push(Action::NoteAgain),
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        let wrong = |system: &System| -> ! { unreachable!("{action:?} in {system:?}") };
        let rules = self.protocol;
        match *action {
            Action::Begin => {
                system.writer = if system.in_progress {
                    Writer::Mending
                } else {
                    let (commit, replay) = Self::next(&system);
                    Writer::Begun { commit, replay }
                };
                system.in_progress = true;
            }
            Action::Write(place) => {
                let Writer::Begun { commit, replay } = system.writer else { wrong(&system) };
                system.places[usize::from(place)] = None;
                system.writer = Writer::Writing { commit, place, replay };
            }
            Action::Wrote => {
                let Writer::Writing { commit, place, replay } = system.writer else { wrong(&system) };
                system.places[usize::from(place)] = Some(commit);
                system.writer = Writer::Written { commit, place, replay };
            }
            Action::Append => {
                let Writer::Written { commit, place, replay: false } = system.writer else { wrong(&system) };
                system.records.push(commit);
                system.writer = Writer::Appended { commit, place };
            }
            Action::Copy => {
                let (commit, place) = match system.writer {
                    Writer::Written { commit, place, replay: true } | Writer::Appended { commit, place } => {
                        (commit, place)
                    }
                    Writer::Rooted => {
                        let (place, commit) = system.root;
                        (commit, place)
                    }
                    _ => wrong(&system),
                };
                // The commit word first, and the place with it: the tail is the next word written.
                let which = if rules.two_copies { 1 - system.in_use } else { system.in_use };
                let copy = &mut system.copies[which];
                (copy.commit, copy.place) = (commit, place);
                // Written in place, word by word: until the last of them it is torn.
                copy.torn |= !rules.two_copies;
                system.writer = Writer::Copying { commit, place };
            }
            Action::CopyTail => {
                let Writer::Copying { commit, place } = system.writer else { wrong(&system) };
                let tail = Self::current(&system).tail + 1;
                let which = if rules.two_copies { 1 - system.in_use } else { system.in_use };
                system.copies[which].tail = tail;
                system.writer = Writer::Copied { commit, place };
            }
            Action::Switch => {
                let Writer::Copied { .. } = system.writer else { wrong(&system) };
                if rules.two_copies {
                    system.in_use = 1 - system.in_use;
                } else {
                    system.copies[system.in_use].torn = false;
                }
                system.writer = Writer::Switched;
            }
            Action::Root => {
                system.root = match system.writer {
                    Writer::Switched => {
                        let current = Self::current(&system);
                        (current.place, current.commit)
                    }
                    Writer::Appended { commit, place } => (place, commit),
                    _ => wrong(&system),
                };
                system.writer = Writer::Rooted;
            }
            Action::Number => {
                system.committed = Self::current(&system).commit;
                system.writer = Writer::Numbered;
            }
            Action::Clear => {
                system.in_progress = false;
                system.writer = Writer::Idle;
            }
            Action::Restore => {
                let current = Self::current(&system);
                system.root = (current.place, current.commit);
                system.writer = Writer::Restored;
            }
            Action::Renumber => {
                system.committed = Self::current(&system).commit;
                system.writer = Writer::Renumbered;
            }
            Action::Mend => {
                let (commit, replay) = Self::next(&system);
                system.writer = if replay {
                    Writer::Begun { commit, replay }
                } else {
                    system.in_progress = false;
                    Writer::Idle
                };
            }
            Action::Die => system.writer = Writer::Idle,
            Action::Hold => {
                system.slot = Some(system.committed);
                system.reader = Reader::Holds(system.committed);
            }
            Action::LoadRoot => {
                let (place, commit) = system.root;
                system.reader = Reader::Rooted { place, commit };
            }
            Action::Read => {
                system.slot = None;
                system.reader = Reader::Idle;
            }
            Action::NoteNumber => system.noter = Noter::Loaded { number: system.committed },
            Action::NoteChoice => {
                let Noter::Loaded { number } = system.noter else { wrong(&system) };
                system.noter = Noter::Chose { number, copy: system.in_use };
            }
            Action::NoteCommit => {
                let Noter::Chose { number, copy } = system.noter else { wrong(&system) };
                system.noter = Noter::ReadCommit { number, copy, commit: system.copies[copy].commit };
            }
            Action::NoteTail => {
                let Noter::ReadCommit { number, copy, commit } = system.noter else { wrong(&system) };
                system.noter = Noter::ReadTail { number, commit, tail: system.copies[copy].tail };
            }
            Action::NoteAgain => system.noter = Noter::Idle,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Read => {
                let Reader::Rooted { place, commit } = before.reader else { unreachable!() };
                ghost.read_wrong |= before.places[usize::from(place)] != Some(commit);
                ghost.read_a_dead_writers_tree |= before.records.len() > 1 && ghost.died_switched;
            }
            Action::Write(place) => {
                let tree = before.places[usize::from(place)];
                ghost.wrote_over_the_dead |= tree.is_some_and(|tree| tree > Self::current(before).commit);
            }
            Action::Mend => ghost.replayed |= matches!(after.writer, Writer::Begun { replay: true, .. }),
            Action::Die => ghost.died_switched |= before.writer == Writer::Switched,
            Action::NoteAgain => {
                let Noter::ReadTail { number, commit, tail } = before.noter else { unreachable!() };
                let rules = self.protocol;
                let taken = (!rules.noter_loads_the_number_again || before.committed == number)
                    && (!rules.noter_matches_the_copy || commit == number);
                if taken {
                    // What it takes is the number it loaded, and the tail it read as where that one's record ends.
                    ghost.noted_wrong |= Self::ends(before, number) != Some(tail);
                    ghost.noted_beside_a_writer |= before.writer != Writer::Idle;
                    ghost.noted_while_publishing |= before.in_progress && before.writer != Writer::Idle;
                }
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Begin => spent.commits += 1,
            Action::Die => spent.deaths += 1,
            Action::Hold => spent.reads += 1,
            Action::NoteNumber => spent.notes += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Publishing, State, Writer};

    /// No read finds anything but the tree the root word said: nothing was written over it, or into its place,
    /// after the reader loaded the word.
    pub fn a_reader_reads_the_tree_the_root_word_names(state: &State) -> bool {
        !state.ghost.read_wrong
    }

    /// The copy the next writer goes by is whole whenever there is a next writer to take the lock: a copy a
    /// living writer is part-way through is its own business.
    pub fn the_copy_in_use_is_whole(state: &State) -> bool {
        state.system.writer != Writer::Idle || !Publishing::current(&state.system).torn
    }

    /// With no writer and no commit in progress, the root word and the committed number are the copy in use's.
    pub fn at_rest_the_words_are_the_commit(state: &State) -> bool {
        let system = &state.system;
        let current = Publishing::current(system);
        system.writer != Writer::Idle
            || system.in_progress
            || (system.root == (current.place, current.commit) && system.committed == current.commit)
    }

    /// Every commit whose record is in the journal is published, once no writer is at work.
    pub fn at_rest_every_record_is_published(state: &State) -> bool {
        let system = &state.system;
        system.writer != Writer::Idle
            || system.in_progress
            || usize::from(Publishing::current(system).tail) == system.records.len()
    }

    /// The run is at rest: no writer, no commit in progress, no read under way.
    pub fn at_rest(state: &State) -> bool {
        let system = &state.system;
        system.writer == Writer::Idle
            && !system.in_progress
            && system.reader == super::Reader::Idle
            && system.noter == super::Noter::Idle
    }

    /// A writer that found the word set replayed a dead writer's commit.
    pub fn a_dead_writers_commit_is_replayed(state: &State) -> bool {
        state.ghost.replayed
    }

    /// A writer put a tree in the place of a dead writer's tree that was never published.
    pub fn a_dead_writers_place_is_written_over(state: &State) -> bool {
        state.ghost.wrote_over_the_dead
    }

    /// A writer died with its commit switched in and its root word not stored.
    pub fn a_writer_dies_switched(state: &State) -> bool {
        state.ghost.died_switched
    }

    /// What a sync took without the lock is a commit and where that commit's record ends.
    pub fn a_sync_notes_a_commit_and_its_own_tail(state: &State) -> bool {
        !state.ghost.noted_wrong
    }

    /// A sync took what it noted while a writer held the lock: what it is for.
    pub fn a_sync_notes_beside_a_writer(state: &State) -> bool {
        state.ghost.noted_beside_a_writer
    }

    /// A sync took what it noted while a commit was being published.
    pub fn a_sync_notes_while_a_commit_is_published(state: &State) -> bool {
        state.ghost.noted_while_publishing
    }

    /// The reader loaded the root word while a writer was mending.
    pub fn a_reader_loads_the_root_while_a_writer_mends(state: &State) -> bool {
        let system = &state.system;
        matches!(system.reader, super::Reader::Rooted { .. })
            && matches!(system.writer, Writer::Mending | Writer::Restored | Writer::Renumbered)
    }
}

#[cfg(test)]
mod tests {
    use super::{Protocol, Publishing, holds};
    use crate::explore::{Check, Finding};

    const RUN: Publishing = Publishing { protocol: Protocol::DESIGN, commits: 4, deaths: 2, reads: 2, notes: 0 };

    /// Commits enough for a copy to be written again by the writer two on, and a sync noting while they are made.
    const NOTING: Publishing = Publishing { commits: 4, deaths: 1, reads: 0, notes: 2, ..RUN };

    fn check(model: &Publishing) -> Check<'_, Publishing> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("a reader reads the tree the root word names", holds::a_reader_reads_the_tree_the_root_word_names)
            .always("the copy in use is whole", holds::the_copy_in_use_is_whole)
            .always("at rest the words are the commit", holds::at_rest_the_words_are_the_commit)
            .always("at rest every record is published", holds::at_rest_every_record_is_published)
            .always("a sync notes a commit and its own tail", holds::a_sync_notes_a_commit_and_its_own_tail)
    }

    /// The property a run without a rule broke, and in how many steps.
    fn broken(model: &Publishing) -> &'static str {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("publish: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("publish:   {action:?}");
                }
                property
            }
            _ => panic!("{report}"),
        }
    }

    #[test]
    fn a_commit_is_published_whole_whatever_step_its_writer_dies_at() {
        let report = check(&Publishing { commits: 6, deaths: 3, reads: 3, ..RUN })
            .sometimes("a dead writer's commit is replayed", holds::a_dead_writers_commit_is_replayed)
            .sometimes("a dead writer's place is written over", holds::a_dead_writers_place_is_written_over)
            .sometimes("a writer dies switched", holds::a_writer_dies_switched)
            .sometimes(
                "a reader loads the root while a writer mends",
                holds::a_reader_loads_the_root_while_a_writer_mends,
            )
            .run();
        report.assert_holds();
        eprintln!("publish: the design: {} states, depth {}", report.states, report.depth);
    }

    /// A root word stored before the switch names a tree its writer may die before publishing. The next writer
    /// replays the commit, and the dead writer's place is free to it: it writes there while a reader reads it.
    #[test]
    fn a_root_stored_before_the_switch_names_a_place_the_next_writer_may_write_over() {
        let protocol = Protocol { root_after_the_switch: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Publishing { protocol, ..RUN }), "a reader reads the tree the root word names");
    }

    /// A writer that dies after the switch and before the root word leaves the word and the number at the commit
    /// before. A next writer that does not store them again leaves them so, and its look counts the copy in use as
    /// the committed tree: the tree the words still name is behind it, and free.
    #[test]
    fn a_writer_that_does_not_store_the_root_again_leaves_it_naming_a_tree_it_may_write_over() {
        let protocol = Protocol { mender_stores_the_root_again: false, ..Protocol::DESIGN };
        let property = broken(&Publishing { protocol, ..RUN });
        assert!(
            ["at rest the words are the commit", "a reader reads the tree the root word names"].contains(&property),
            "{property}"
        );
    }

    // holds: commit.durable-after-sync
    #[test]
    fn a_sync_that_notes_without_the_lock_takes_a_commit_and_its_own_tail() {
        let report = check(&NOTING)
            .sometimes("a sync notes beside a writer", holds::a_sync_notes_beside_a_writer)
            .sometimes("a sync notes while a commit is published", holds::a_sync_notes_while_a_commit_is_published)
            .sometimes("a writer dies switched", holds::a_writer_dies_switched)
            .run();
        report.assert_holds();
        eprintln!("publish: noting: {} states, depth {}", report.states, report.depth);
    }

    /// A sync that does not load the number again reads a copy's commit word before the writer two on writes it, and
    /// its tail word after: the tail of a later commit.
    #[test]
    fn a_sync_that_does_not_load_the_number_again_takes_a_later_commit_s_tail() {
        let protocol = Protocol { noter_loads_the_number_again: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Publishing { protocol, ..NOTING }), "a sync notes a commit and its own tail");
    }

    /// A sync that does not match the copy to the number reads the copy switched in before the number is stored:
    /// the next commit's tail, under the number before it.
    #[test]
    fn a_sync_that_does_not_match_the_copy_takes_the_next_commit_s_tail() {
        let protocol = Protocol { noter_matches_the_copy: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Publishing { protocol, ..NOTING }), "a sync notes a commit and its own tail");
    }

    /// One copy, written in place, is torn by a death between its first word and its last.
    #[test]
    fn one_copy_written_in_place_is_left_torn_by_a_death() {
        let protocol = Protocol { two_copies: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Publishing { protocol, ..RUN }), "the copy in use is whole");
    }
}
