//! A sync that fails, and what the system forgets when it does.
//!
//! A sync that returns an error has not only failed to write. A system may mark the pages it gave up on as clean,
//! so that the next sync of the same file finds nothing to do and succeeds, and Linux reports the failure once
//! and then forgets it. What it marked clean and did not write is still in its cache, where a reader finds it,
//! until it is evicted; after that the file gives what was there before. So after a failed sync, what is in
//! memory is not what the disk holds, no later sync of the same bytes says anything about them, and some of them
//! may no longer be readable at all.
//!
//! `docs/design.md` answers with four rules, and they are what this models:
//!
//! - **A failed sync ends the session.** The flag is set, and nothing is committed or acknowledged until a
//!   recovery has run.
//! - **The journal's unsynced stretch is appended again.** The tail goes back to the last record known durable and
//!   the records after it, as read, are appended again, so that the system has them to write once more.
//! - **Replay writes every page since the checkpoint again**, which it does by going through the normal write
//!   path: a copy-on-write tree never writes a page twice, so a page the system gave up on is otherwise never
//!   given to it again.
//! - **What cannot be read is gone.** The stretch is read by its chain like any other. A record that was evicted
//!   and never written ends it, and every commit from there on is lost. None of those was acknowledged.
//!
//! A commit here is a record in the journal and a page in the data file, each of which is in the cache or not, on
//! disk or not, and still to be written or not.
//!
//! What it leaves out: a sync that returns success and has not written, which is a device that lies and is the
//! checkpoint before the newest's business (`journal.rs`); a write that fails; the processes that are attached
//! while this happens, which is `poison.rs`; and everything else a commit, a checkpoint and a recovery are.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A failed sync sets the flag, and nothing is committed, synced or checkpointed until a recovery has run.
    pub a_failed_sync_ends_the_session: bool,
    /// Recovery appends again every record after the last one known durable.
    pub the_unsynced_stretch_is_appended_again: bool,
    /// Recovery replays every commit after the checkpoint through the write path, which writes its page again.
    pub replay_writes_every_page_again: bool,
    /// Recovery keeps the commits whose records it could read in order, and none after the first it could not.
    pub what_cannot_be_read_is_gone: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        a_failed_sync_ends_the_session: true,
        the_unsynced_stretch_is_appended_again: true,
        replay_writes_every_page_again: true,
        what_cannot_be_read_is_gone: true,
    };
}

/// One database, and how much may happen to it.
#[derive(Clone, Copy, Debug)]
pub struct Forgetting {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made, at most [`COMMITS`] at a time between power losses.
    pub commits: u8,
    /// Syncs that fail.
    pub failed_syncs: u8,
    /// Things the system forgot that it then evicts.
    pub evictions: u8,
    /// Power losses.
    pub power_losses: u8,
}

/// How many commits the journal has room for.
pub const COMMITS: usize = 4;

/// Where a record or a page is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Kept {
    /// In the system's cache, where a reader finds it.
    cache: bool,
    /// On disk.
    disk: bool,
    /// Still to be written: what a sync writes.
    dirty: bool,
}

impl Kept {
    const WRITTEN: Kept = Kept { cache: true, disk: false, dirty: true };

    /// The system gave up on it: in the cache, not on disk, and no sync will write it.
    fn forgotten(self) -> bool {
        self.cache && !self.disk && !self.dirty
    }

    fn readable(self) -> bool {
        self.cache || self.disk
    }
}

/// Which of the two files.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum File {
    /// The journal, a record a commit.
    Journal,
    /// The data file, a page a commit.
    Data,
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A commit: its page is written, then its record is appended.
    Commits,
    /// The journal is synced, and every commit appended is acknowledged durable.
    SyncsTheJournal,
    /// The data file is synced, the journal after it, and a checkpoint is recorded that holds every commit so far.
    Checkpoints,
    /// A sync of a file fails. Nothing is written, and the system forgets these of what was to be written, a bit
    /// each.
    ASyncFails(File, u8),
    /// The system evicts something it had forgotten: the cache no longer has it, and the disk never did.
    Evicts(File, usize),
    /// The flag is found and recovery runs, in the same boot.
    Recovers,
    /// The power goes, and recovery runs from what the disk holds.
    PowerLoss,
}

/// What the kernel, the lock file and the system under them hold: everything a step can read.
///
/// Where a record or a page is, in the cache or on disk and still to be written or not, is the operating system's
/// to know. The kernel learns of it only what a read gives back.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    records: [Kept; COMMITS],
    pages: [Kept; COMMITS],
    /// How many commits have been made and are held to be part of the database.
    committed: u8,
    /// How many of them the lock file has as durable: where recovery takes the unsynced stretch to begin.
    durable: u8,
    /// How many the newest recorded checkpoint holds.
    checkpoint: u8,
    flag: bool,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// How many commits a caller has been told are durable. It is never taken back.
    acknowledged: u8,
    /// Records the system has forgotten and not yet written, a bit each; and pages.
    forgotten_records: u8,
    forgotten_pages: u8,
    /// The system forgot a record, and a later sync put it on disk all the same.
    a_forgotten_record_reached_the_disk: bool,
    /// The same of a page, by way of a checkpoint.
    a_forgotten_page_was_written_again: bool,
    /// A recovery could not read a record that had been appended, and the commits from there were lost.
    commits_were_lost: bool,
    /// The power went after a sync had failed and before recovery ran.
    power_went_under_the_flag: bool,
}

/// How much of what a run may do has been done.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    failed_syncs: u8,
    evictions: u8,
    power_losses: u8,
}

/// The three together, which a check is given.
pub type State = Whole<System, Ghost, Spent>;

impl System {
    fn of(&self, file: File) -> &[Kept; COMMITS] {
        match file {
            File::Journal => &self.records,
            File::Data => &self.pages,
        }
    }

    fn of_mut(&mut self, file: File) -> &mut [Kept; COMMITS] {
        match file {
            File::Journal => &mut self.records,
            File::Data => &mut self.pages,
        }
    }

    /// How many records can be read in order from the first: the chain stops at one that is nowhere.
    fn readable(&self) -> u8 {
        self.records.iter().take(usize::from(self.committed)).take_while(|record| record.readable()).count() as u8
    }

    /// How many records are on disk in order from the first.
    fn on_disk(&self) -> u8 {
        self.records.iter().take_while(|record| record.disk).count() as u8
    }

    /// What is still to be written in a file, a bit each.
    fn dirty(&self, file: File) -> u8 {
        (0..COMMITS).fold(0, |all, at| all | (u8::from(self.of(file)[at].dirty) << at))
    }

    /// Everything still to be written in a file is written, and the system has nothing left to write there.
    fn sync(&mut self, file: File) {
        for kept in self.of_mut(file).iter_mut().filter(|kept| kept.dirty) {
            *kept = Kept { cache: kept.cache, disk: true, dirty: false };
        }
    }

    /// The commits from `kept` on are no part of the database: their records and pages are nothing.
    fn cut_to(&mut self, kept: u8) {
        for at in usize::from(kept)..COMMITS {
            self.records[at] = Kept::default();
            self.pages[at] = Kept::default();
        }
        self.committed = kept;
    }
}

impl Parted for Forgetting {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            records: [Kept::default(); COMMITS],
            pages: [Kept::default(); COMMITS],
            committed: 0,
            durable: 0,
            checkpoint: 0,
            flag: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        let open = !(system.flag && self.protocol.a_failed_sync_ends_the_session);
        if open {
            if spent.commits < self.commits && usize::from(system.committed) < COMMITS {
                actions.push(Action::Commits);
            }
            // A sync has something to do while a commit is not yet durable, by the lock file, or a record is
            // still to be written.
            if system.durable < system.committed || system.dirty(File::Journal) != 0 {
                actions.push(Action::SyncsTheJournal);
            }
            if system.checkpoint < system.committed {
                actions.push(Action::Checkpoints);
            }
        }
        for file in [File::Journal, File::Data] {
            if open && spent.failed_syncs < self.failed_syncs {
                // The system forgets any of what was to be written, or none of it.
                let dirty = system.dirty(file);
                if dirty != 0 {
                    let mut forgets = dirty;
                    loop {
                        actions.push(Action::ASyncFails(file, forgets));
                        if forgets == 0 {
                            break;
                        }
                        forgets = (forgets - 1) & dirty;
                    }
                }
            }
            if spent.evictions < self.evictions {
                let forgotten = (0..COMMITS).filter(|at| system.of(file)[*at].forgotten());
                actions.extend(forgotten.map(|at| Action::Evicts(file, at)));
            }
        }
        if system.flag {
            actions.push(Action::Recovers);
        }
        if spent.power_losses < self.power_losses && system.committed > 0 {
            actions.push(Action::PowerLoss);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        let rules = self.protocol;
        match *action {
            Action::Commits => {
                let at = usize::from(system.committed);
                system.pages[at] = Kept::WRITTEN;
                system.records[at] = Kept::WRITTEN;
                system.committed += 1;
            }
            Action::SyncsTheJournal => {
                system.sync(File::Journal);
                system.durable = system.committed;
            }
            Action::Checkpoints => {
                // The data file is synced, then the checkpoint's record is appended and the journal synced: a
                // checkpoint is a record, and it is recorded once that record is durable.
                system.sync(File::Data);
                system.sync(File::Journal);
                system.durable = system.committed;
                system.checkpoint = system.committed;
            }
            Action::ASyncFails(file, forgets) => {
                for at in (0..COMMITS).filter(|at| forgets & (1 << at) != 0) {
                    system.of_mut(file)[at].dirty = false;
                }
                system.flag = true;
            }
            Action::Evicts(file, at) => system.of_mut(file)[at].cache = false,
            Action::Recovers => {
                if rules.what_cannot_be_read_is_gone {
                    let readable = system.readable();
                    system.cut_to(readable);
                }
                if rules.the_unsynced_stretch_is_appended_again {
                    for at in usize::from(system.durable)..usize::from(system.committed) {
                        // Appended again as it was read. One that could not be read cannot be.
                        if system.records[at].readable() {
                            system.records[at] = Kept { cache: true, disk: system.records[at].disk, dirty: true };
                        }
                    }
                }
                if rules.replay_writes_every_page_again {
                    for at in usize::from(system.checkpoint)..usize::from(system.committed) {
                        // A new page: the tree has it, and the one that was written before is nobody's.
                        system.pages[at] = Kept::WRITTEN;
                    }
                }
                system.flag = false;
            }
            Action::PowerLoss => {
                for kept in system.records.iter_mut().chain(&mut system.pages) {
                    *kept = Kept { cache: kept.disk, disk: kept.disk, dirty: false };
                }
                // Recovery from the disk: what it can read is what the disk holds in order, and every page since
                // the checkpoint is written by replay, since none of them need be there.
                let on_disk = system.on_disk().min(system.committed);
                system.cut_to(on_disk);
                // Only what the checkpoint holds is taken as durable; the session's first sync finds the rest.
                system.checkpoint = system.checkpoint.min(on_disk);
                system.durable = system.checkpoint;
                for at in usize::from(system.checkpoint)..usize::from(system.committed) {
                    system.pages[at] = Kept::WRITTEN;
                }
                system.flag = false;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        // What a sync wrote: it was to be written before and is not after.
        let wrote = |file: File| before.dirty(file) & !after.dirty(file);
        match *action {
            Action::Commits | Action::Evicts(..) => {}
            Action::SyncsTheJournal | Action::Checkpoints => {
                ghost.acknowledged = ghost.acknowledged.max(after.committed);
                let records = wrote(File::Journal);
                ghost.a_forgotten_record_reached_the_disk |= ghost.forgotten_records & records != 0;
                ghost.forgotten_records &= !records;
                if *action == Action::Checkpoints {
                    let pages = wrote(File::Data);
                    ghost.a_forgotten_page_was_written_again |= ghost.forgotten_pages & pages != 0;
                    ghost.forgotten_pages &= !pages;
                }
            }
            Action::ASyncFails(File::Journal, forgets) => ghost.forgotten_records |= forgets,
            Action::ASyncFails(File::Data, forgets) => ghost.forgotten_pages |= forgets,
            Action::Recovers => ghost.commits_were_lost |= before.readable() < before.committed,
            Action::PowerLoss => {
                ghost.power_went_under_the_flag |= before.flag;
                ghost.commits_were_lost |= before.on_disk() < before.committed;
                ghost.forgotten_records = 0;
                ghost.forgotten_pages = 0;
            }
        }
        // What is no longer part of the database is no longer something forgotten.
        let kept = (1_u8 << after.committed) - 1;
        ghost.forgotten_records &= kept;
        ghost.forgotten_pages &= kept;
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commits => spent.commits += 1,
            Action::ASyncFails(..) => spent.failed_syncs += 1,
            Action::Evicts(..) => spent.evictions += 1,
            Action::PowerLoss => spent.power_losses += 1,
            Action::SyncsTheJournal | Action::Checkpoints | Action::Recovers => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::State;

    /// Every commit a caller was told is durable has its record on disk, and so has every commit before it.
    pub fn what_was_acknowledged_is_on_disk(state: &State) -> bool {
        state.ghost.acknowledged <= state.system.on_disk()
    }

    /// Every page of a recorded checkpoint is on disk.
    pub fn a_recorded_checkpoint_is_on_disk(state: &State) -> bool {
        state.system.pages.iter().take(usize::from(state.system.checkpoint)).all(|page| page.disk)
    }

    /// What a caller was told is durable is still part of the database.
    pub fn what_was_acknowledged_is_kept(state: &State) -> bool {
        state.ghost.acknowledged <= state.system.committed
    }

    /// Nothing waits to be recovered.
    pub fn at_rest(state: &State) -> bool {
        !state.system.flag
    }

    /// Every commit that is part of the database when a run ends can be read, and none is waiting on a sync that
    /// would write nothing: what the system gave up on has all been written again or is gone.
    pub fn nothing_forgotten_is_left(state: &State) -> bool {
        state.ghost.forgotten_records == 0 && state.ghost.forgotten_pages == 0
    }

    /// A record the system had forgotten was put on disk by a later sync.
    pub fn a_forgotten_record_reaches_the_disk(state: &State) -> bool {
        state.ghost.a_forgotten_record_reached_the_disk
    }

    /// A page the system had forgotten was written again and put on disk by a checkpoint.
    pub fn a_forgotten_page_is_written_again(state: &State) -> bool {
        state.ghost.a_forgotten_page_was_written_again
    }

    /// A recovery could not read a record, and the commits from there on were lost.
    pub fn commits_are_lost_that_nobody_was_told_were_durable(state: &State) -> bool {
        state.ghost.commits_were_lost
    }

    /// The power went between a failed sync and the recovery after it.
    pub fn the_power_goes_under_the_flag(state: &State) -> bool {
        state.ghost.power_went_under_the_flag
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Forgetting, Protocol};
    use crate::explore::{Check, Finding};

    fn check(model: &Forgetting) -> Check<'_, Forgetting> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("what was acknowledged is on disk", holds::what_was_acknowledged_is_on_disk)
            .always("a recorded checkpoint is on disk", holds::a_recorded_checkpoint_is_on_disk)
            .always("what was acknowledged is kept", holds::what_was_acknowledged_is_kept)
            .ends("nothing forgotten is left", holds::nothing_forgotten_is_left)
    }

    /// The property a run broke and how it got there, or what else the run found.
    fn broken(model: &Forgetting) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("failed sync: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("failed sync:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Forgetting =
        Forgetting { protocol: Protocol::DESIGN, commits: 6, failed_syncs: 2, evictions: 2, power_losses: 2 };

    fn without(rule: impl FnOnce(&mut Protocol)) -> Forgetting {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Forgetting { protocol, ..RUN }
    }

    // holds: sync.failed-is-not-believed
    #[test]
    fn nothing_is_acknowledged_that_a_failed_sync_left_unwritten() {
        let report = check(&RUN)
            .sometimes("a forgotten record reaches the disk", holds::a_forgotten_record_reaches_the_disk)
            .sometimes("a forgotten page is written again", holds::a_forgotten_page_is_written_again)
            .sometimes(
                "commits are lost that nobody was told were durable",
                holds::commits_are_lost_that_nobody_was_told_were_durable,
            )
            .sometimes("the power goes under the flag", holds::the_power_goes_under_the_flag)
            .run();
        report.assert_holds();
        eprintln!("failed sync: {} states, depth {}", report.states, report.depth);
    }

    /// A sync fails and the system forgets the record. The session goes on, the next sync finds nothing to write
    /// and succeeds, and the commit is acknowledged.
    #[test]
    fn a_session_that_goes_on_after_a_failed_sync_acknowledges_what_was_never_written() {
        let model = without(|rules| rules.a_failed_sync_ends_the_session = false);
        assert_eq!(broken(&model), "what was acknowledged is on disk");
    }

    /// The session ends and recovery runs, reading the record from the cache and leaving it there. The first sync
    /// after it succeeds without it.
    #[test]
    fn a_recovery_that_leaves_the_stretch_as_it_is_has_it_acknowledged_from_the_cache() {
        let model = without(|rules| rules.the_unsynced_stretch_is_appended_again = false);
        assert_eq!(broken(&model), "what was acknowledged is on disk");
    }

    /// A checkpoint's sync fails and the system forgets a page. Recovery trusts the page it finds in the cache, and
    /// the next checkpoint is recorded without it.
    #[test]
    fn a_recovery_that_keeps_the_pages_it_finds_has_a_checkpoint_recorded_without_one() {
        let model = without(|rules| rules.replay_writes_every_page_again = false);
        assert_eq!(broken(&model), "a recorded checkpoint is on disk");
    }

    /// A forgotten record is evicted. Recovery cannot read it, keeps the commits after it all the same, and the
    /// next sync acknowledges them across the gap.
    #[test]
    fn a_recovery_that_keeps_commits_past_a_record_it_could_not_read_acknowledges_across_the_gap() {
        let model = without(|rules| rules.what_cannot_be_read_is_gone = false);
        assert_eq!(broken(&model), "what was acknowledged is on disk");
    }
}
