//! Folding an index's delta into segments, and merging segments, with rows written and the index built again meanwhile.
//!
//! An index that is dear to keep takes a small delta in each commit, and a maintainer folds the delta into a segment built
//! aside (`docs/design.md`, Derived indexes). A query reads the delta and the segments together, the newest word on an
//! entity winning. What is asked here is that its answer is always what the rows say: a fold and a merge change how the
//! index is stored and not what it means, whoever runs them and however many at once.
//!
//! A maintainer reads at a snapshot, builds outside the writer lock, and installs in one commit. What the commit checks is
//! what may have changed since:
//!
//! - **A fold is installed only if the watermark is as it was read**, so of two that folded the same slice the second
//!   installs nothing.
//! - **It takes out of the delta only what is as it folded it.** An entity written since has a newer word in the delta, which
//!   wins over the segment and stays.
//! - **A merge is installed only if the segments it merged are there yet**, next to each other as they were.
//! - **A word that an entity is gone is kept in a merge** unless the oldest segment is in it: an older one may have the
//!   entity.
//! - **Both are installed only into the index they read**, which is known by the commit that made it. One built again
//!   begins with a watermark of its own, and by its value alone it can be the one a fold read.
//! - **A build catches up before it is installed**: what was written since it read, it writes to the index it installs.
//!
//! What it leaves out: what a word is beyond one value for an entity, a fold of a part of the delta, how a segment's bytes
//! are staged and linked (`staging.rs`, `linking.rs`), and a recovery. A fold's install is one commit, whose record links
//! the segment and takes out the keys it names, so a replay makes it or does not, as it does any commit.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A fold is installed only if the watermark is as it was read.
    pub a_fold_compares_the_watermark: bool,
    /// It takes out of the delta only what is as it folded it.
    pub a_fold_takes_out_what_is_as_it_was: bool,
    /// A merge is installed only if the segments it merged are there yet.
    pub a_merge_compares_the_segments: bool,
    /// A merge without the oldest segment keeps the word that an entity is gone.
    pub a_merge_keeps_that_an_entity_is_gone: bool,
    /// What is read of one index is installed in no other.
    pub an_index_is_known_by_its_making: bool,
    /// A build writes what was written since it read.
    pub a_build_catches_up: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        a_fold_compares_the_watermark: true,
        a_fold_takes_out_what_is_as_it_was: true,
        a_merge_compares_the_segments: true,
        a_merge_keeps_that_an_entity_is_gone: true,
        an_index_is_known_by_its_making: true,
        a_build_catches_up: true,
    };
}

/// How many entities there are.
const ENTITIES: usize = 2;
/// How many maintainers.
const MAINTAINERS: usize = 2;

/// What the index says of each entity: nothing, that it is gone, or its value and the write that gave it.
type Words = [Option<Word>; ENTITIES];

/// A word on an entity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Word {
    /// Its value, or none: it is gone.
    value: Option<u8>,
    /// The commit that said so.
    of: u8,
}

/// Rows, an index of them, two maintainers, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Folding {
    /// The rules in force.
    pub protocol: Protocol,
    /// Rows written or deleted.
    pub writes: u8,
    /// Folds begun.
    pub folds: u8,
    /// Merges begun.
    pub merges: u8,
    /// Builds begun.
    pub builds: u8,
}

/// A segment, by the commit that installed it, which no other has.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Segment {
    id: u8,
    words: Words,
}

/// What a maintainer has read and is building from.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Maintainer {
    Idle,
    Folds { index: u8, watermark: u8, delta: Words },
    Merges { index: u8, newer: Segment, older: Segment, oldest: bool },
    Builds { rows: [Option<u8>; ENTITIES], at: u8 },
}

/// The rows, the index and the maintainers.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The newest commit.
    committed: u8,
    rows: [Option<u8>; ENTITIES],
    /// The commit that last wrote each.
    written: [u8; ENTITIES],
    /// The commit that made the index.
    index: u8,
    /// How many folds it has had installed.
    watermark: u8,
    delta: Words,
    /// Newest first.
    segments: Vec<Segment>,
    maintainers: [Maintainer; MAINTAINERS],
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    installed: bool,
    refused: bool,
    merged: bool,
    built: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    writes: u8,
    folds: u8,
    merges: u8,
    builds: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A row is written, and its index entry with it.
    Write(usize),
    /// A row is deleted.
    Delete(usize),
    /// A maintainer reads the delta, to fold it.
    ReadsDelta(usize),
    /// It reads two segments next to each other, from this one, to merge them.
    ReadsSegments(usize, usize),
    /// It reads the rows, to build the index again.
    ReadsRows(usize),
    /// It installs what it built, if what it read is as it was.
    Install(usize),
}

impl Folding {
    /// The newest word on an entity.
    fn word(system: &System, entity: usize) -> Option<Word> {
        let of = |segment: &Segment| segment.words[entity];
        system.delta[entity].or_else(|| system.segments.iter().find_map(of))
    }

    fn commit(system: &mut System, entity: usize, value: Option<u8>) {
        system.committed += 1;
        system.rows[entity] = value;
        system.written[entity] = system.committed;
        system.delta[entity] = Some(Word { value, of: system.committed });
    }

    fn install(&self, system: &mut System, who: usize) {
        let doing = core::mem::replace(&mut system.maintainers[who], Maintainer::Idle);
        let same = |index: u8, system: &System| index == system.index || !self.protocol.an_index_is_known_by_its_making;
        match doing {
            Maintainer::Idle => unreachable!("it reads before it installs"),
            Maintainer::Folds { index, watermark, delta } => {
                let current = watermark == system.watermark || !self.protocol.a_fold_compares_the_watermark;
                if !same(index, system) || !current {
                    return;
                }
                system.committed += 1;
                for (held, folded) in system.delta.iter_mut().zip(&delta) {
                    let as_it_was = held == folded || !self.protocol.a_fold_takes_out_what_is_as_it_was;
                    if folded.is_some() && as_it_was {
                        *held = None;
                    }
                }
                system.segments.insert(0, Segment { id: system.committed, words: delta });
                system.watermark += 1;
            }
            Maintainer::Merges { index, newer, older, oldest } => {
                let at = system.segments.iter().position(|segment| segment.id == newer.id);
                let there = at.filter(|at| system.segments.get(at + 1).is_some_and(|next| next.id == older.id));
                if !same(index, system) || (there.is_none() && self.protocol.a_merge_compares_the_segments) {
                    return;
                }
                system.committed += 1;
                let mut words = newer.words;
                for (word, before) in words.iter_mut().zip(&older.words) {
                    *word = word.or(*before);
                    let gone = word.is_some_and(|word| word.value.is_none());
                    if gone && (oldest || !self.protocol.a_merge_keeps_that_an_entity_is_gone) {
                        *word = None;
                    }
                }
                let merged = Segment { id: system.committed, words };
                match there {
                    Some(at) => drop(system.segments.splice(at..at + 2, [merged])),
                    None => {
                        system.segments.retain(|segment| segment.id != newer.id && segment.id != older.id);
                        system.segments.insert(0, merged);
                    }
                }
            }
            Maintainer::Builds { rows, at } => {
                system.committed += 1;
                let mut words = rows.map(|row| row.map(|value| Word { value: Some(value), of: at }));
                for (entity, word) in words.iter_mut().enumerate() {
                    if system.written[entity] > at && self.protocol.a_build_catches_up {
                        *word = system.rows[entity].map(|value| Word { value: Some(value), of: system.committed });
                    }
                }
                (system.index, system.watermark, system.delta) = (system.committed, 0, [None; ENTITIES]);
                system.segments = vec![Segment { id: system.committed, words }];
            }
        }
    }
}

impl Parted for Folding {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            committed: 0,
            rows: [None; ENTITIES],
            written: [0; ENTITIES],
            index: 0,
            watermark: 0,
            delta: [None; ENTITIES],
            segments: Vec::new(),
            maintainers: [Maintainer::Idle, Maintainer::Idle],
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if spent.writes < self.writes {
            for entity in 0..ENTITIES {
                actions.push(Action::Write(entity));
                if system.rows[entity].is_some() {
                    actions.push(Action::Delete(entity));
                }
            }
        }
        for (who, maintainer) in system.maintainers.iter().enumerate() {
            if *maintainer != Maintainer::Idle {
                actions.push(Action::Install(who));
                continue;
            }
            if spent.folds < self.folds && system.delta.iter().any(Option::is_some) {
                actions.push(Action::ReadsDelta(who));
            }
            if spent.merges < self.merges {
                let pairs = 0..system.segments.len().saturating_sub(1);
                actions.extend(pairs.map(|at| Action::ReadsSegments(who, at)));
            }
            if spent.builds < self.builds {
                actions.push(Action::ReadsRows(who));
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Write(entity) => {
                let value = system.committed + 1;
                Folding::commit(&mut system, entity, Some(value));
            }
            Action::Delete(entity) => Folding::commit(&mut system, entity, None),
            Action::ReadsDelta(who) => {
                system.maintainers[who] =
                    Maintainer::Folds { index: system.index, watermark: system.watermark, delta: system.delta };
            }
            Action::ReadsSegments(who, at) => {
                system.maintainers[who] = Maintainer::Merges {
                    index: system.index,
                    newer: system.segments[at].clone(),
                    older: system.segments[at + 1].clone(),
                    oldest: at + 2 == system.segments.len(),
                };
            }
            Action::ReadsRows(who) => {
                system.maintainers[who] = Maintainer::Builds { rows: system.rows, at: system.committed };
            }
            Action::Install(who) => self.install(&mut system, who),
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        if let Action::Install(who) = *action {
            let installed = after.committed > before.committed;
            ghost.refused |= !installed;
            match before.maintainers[who] {
                Maintainer::Folds { .. } => ghost.installed |= installed,
                Maintainer::Merges { .. } => ghost.merged |= installed,
                Maintainer::Builds { .. } => ghost.built |= installed,
                Maintainer::Idle => {}
            }
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = spent.clone();
        match *action {
            Action::Write(_) | Action::Delete(_) => spent.writes += 1,
            Action::ReadsDelta(_) => spent.folds += 1,
            Action::ReadsSegments(..) => spent.merges += 1,
            Action::ReadsRows(_) => spent.builds += 1,
            Action::Install(_) => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{ENTITIES, Folding, State};

    /// What a query answers is what the rows say.
    pub fn the_index_answers_as_the_rows_do(state: &State) -> bool {
        let system = &state.system;
        (0..ENTITIES).all(|entity| Folding::word(system, entity).and_then(|word| word.value) == system.rows[entity])
    }

    /// Anything may be the last.
    pub fn at_rest(_state: &State) -> bool {
        true
    }

    /// A fold, a merge and a build are each installed, and something is not.
    pub fn each_is_installed_and_something_is_not(state: &State) -> bool {
        let ghost = &state.ghost;
        ghost.installed && ghost.merged && ghost.built && ghost.refused
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Folding, Protocol};
    use crate::explore::{Check, Finding};

    const RUN: Folding = Folding { protocol: Protocol::DESIGN, writes: 4, folds: 3, merges: 1, builds: 1 };

    fn check(model: &Folding) -> Check<'_, Folding> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(12_000_000)
            .always("the index answers as the rows do", holds::the_index_answers_as_the_rows_do)
    }

    const MERGES: Folding = Folding { writes: 3, folds: 3, merges: 2, builds: 0, ..RUN };

    fn broken(rule: impl FnOnce(&mut Protocol), bounds: Folding) -> bool {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        let report = check(&Folding { protocol, ..bounds }).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("folding: broken: {property}, in {} steps", trace.steps.len());
                true
            }
            _ => {
                eprintln!("folding: {report}");
                false
            }
        }
    }

    #[test]
    fn an_index_answers_as_its_rows_do_whoever_folds_and_merges() {
        let sizes = [
            Folding { writes: 3, ..RUN },
            Folding { folds: 2, merges: 2, builds: 0, ..RUN },
            Folding { folds: 2, merges: 0, builds: 2, ..RUN },
            Folding { builds: 0, ..RUN },
            MERGES,
            Folding { writes: 4, ..MERGES },
        ];
        for model in sizes {
            let report = check(&model).run();
            report.assert_holds();
            eprintln!("folding: {} states, depth {}", report.states, report.depth);
        }
        check(&Folding { writes: 3, ..RUN })
            .sometimes("each is installed and something is not", holds::each_is_installed_and_something_is_not)
            .run()
            .assert_holds();
    }

    #[test]
    fn a_fold_that_compares_no_watermark_puts_an_older_word_over_a_newer() {
        assert!(broken(|rules| rules.a_fold_compares_the_watermark = false, RUN));
    }

    #[test]
    fn a_fold_that_takes_out_what_was_written_since_loses_it() {
        assert!(broken(|rules| rules.a_fold_takes_out_what_is_as_it_was = false, RUN));
    }

    #[test]
    fn a_merge_of_segments_that_are_not_there_brings_back_an_older_word() {
        assert!(broken(|rules| rules.a_merge_compares_the_segments = false, MERGES));
    }

    #[test]
    fn a_merge_that_drops_that_an_entity_is_gone_brings_it_back() {
        assert!(broken(|rules| rules.a_merge_keeps_that_an_entity_is_gone = false, RUN));
    }

    #[test]
    fn a_fold_installed_in_an_index_built_since_brings_back_an_older_word() {
        assert!(broken(|rules| rules.an_index_is_known_by_its_making = false, RUN));
    }

    #[test]
    fn a_build_that_does_not_catch_up_misses_what_was_written_as_it_read() {
        assert!(broken(|rules| rules.a_build_catches_up = false, RUN));
    }
}
