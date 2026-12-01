//! Installing a checkpoint meta, with two checkpointers at once and either of them stalled or dead at any step.
//!
//! `commit.rs` has one checkpointer at a time. The design lets any process checkpoint and makes the lease advisory,
//! "so a stalled checkpointer blocks nobody", which means two can be anywhere in a checkpoint together. This model
//! is that, and nothing else: commits are a number that goes up, and every commit's record is taken to be durable,
//! which is `commit.rs`'s rule to hold.
//!
//! There are two metas. A checkpoint writes the one that does not hold the newest durable checkpoint, syncs it, and
//! then the journal up to its commit may be deleted. The power can go at any moment, and a meta whose write has not
//! been synced is then the old one, the new one, or torn. What must hold at every moment, for every such outcome:
//! the newest meta that verifies is at or after the point the journal has been deleted to, so recovery can replay
//! from it, and at or after the checkpoint published as durable.
//!
//! [`Install`] is how a meta gets installed. Three of the four are ways to read what the design first said, "the
//! meta is installed by compare-and-put of the checkpoint sequence number", and each loses the database. The fourth
//! is what the design says now.

use crate::explore::Model;

/// How a meta is installed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Install {
    /// Under the writer lock: if the published checkpoint is the one this checkpoint started from, write the meta
    /// and publish. Then sync it.
    PublishedAtWrite,
    /// Under the writer lock: if the published checkpoint is the one this checkpoint started from, write the meta.
    /// Sync it, then publish.
    PublishedAfterSync,
    /// Write the meta and sync it. Then, under the writer lock: if the published checkpoint is the one this
    /// checkpoint started from, publish.
    ComparedAtPublish,
    /// Under the writer lock: if no install is pending and the published checkpoint is the one this checkpoint
    /// started from, write the meta and mark the install pending. Syncing it, publishing it and clearing the mark
    /// can be finished by anyone, and a checkpointer that finds an install pending finishes it before its own.
    Pending,
}

/// Where the first checkpointer stops for good, as a stalled process does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stall {
    /// Having noted its commit.
    Noted,
    /// Having synced the data file.
    DataSynced,
    /// Having written its meta.
    Written,
    /// Having synced its meta.
    MetaSynced,
}

/// Two checkpointers over a database that keeps committing.
#[derive(Clone, Copy, Debug)]
pub struct Checkpointing {
    /// How a meta is installed.
    pub install: Install,
    /// Commits made in the run.
    pub commits: u8,
    /// Checkpoints begun in the run.
    pub checkpoints: u8,
    /// Deaths of a checkpointer in the run.
    pub deaths: u8,
    /// Where the first checkpointer stops for good, if it does.
    pub stall: Option<Stall>,
}

/// What a checkpointer is installing: the commit, and the meta it goes in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Installing {
    commit: u8,
    slot: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Checkpointer {
    Idle,
    /// Noted `commit` while the published checkpoint was `base`.
    Noted {
        commit: u8,
        base: u8,
    },
    DataSynced {
        commit: u8,
        base: u8,
    },
    Written {
        mine: Installing,
        base: u8,
    },
    MetaSynced {
        mine: Installing,
        base: u8,
    },
    /// Finishing an install another checkpointer left pending.
    Helping {
        theirs: Installing,
        synced: bool,
    },
}

/// One thing that can happen. The number is which checkpointer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A commit is made.
    Commit,
    /// Note the committed sequence number and the published checkpoint.
    Note(usize),
    /// Sync the data file.
    SyncData(usize),
    /// Write the meta, or give up because another checkpoint got there first.
    Install(usize),
    /// Sync the meta.
    SyncMeta(usize),
    /// Publish, if that is still to do, and delete the journal up to the commit.
    Finish(usize),
    /// Turn to an install another checkpointer left pending.
    Help(usize),
    /// Sync the meta of the pending install.
    HelpSync(usize),
    /// The checkpointer dies.
    Dies(usize),
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    committed: u8,
    /// The journal is deleted through this commit.
    trimmed: u8,
    /// The commit each meta holds, in the page cache and on disk.
    metas: [u8; 2],
    metas_disk: [u8; 2],
    /// The lock file: the checkpoint published as durable, the meta that holds it, and an install not yet finished.
    checkpoint: u8,
    slot: u8,
    pending: Option<Installing>,
    checkpointers: [Checkpointer; 2],
    begun: u8,
    died: u8,
    /// Whether a checkpointer ever gave up, and ever finished another's install.
    gave_up: bool,
    helped: bool,
}

impl Checkpointing {
    fn stalled(&self, who: usize, at: &Checkpointer) -> bool {
        who == 0
            && matches!(
                (self.stall, at),
                (Some(Stall::Noted), Checkpointer::Noted { .. })
                    | (Some(Stall::DataSynced), Checkpointer::DataSynced { .. })
                    | (Some(Stall::Written), Checkpointer::Written { .. })
                    | (Some(Stall::MetaSynced), Checkpointer::MetaSynced { .. })
            )
    }

    /// Publish `install` if that is this protocol's to do at the end, and delete the journal it makes unneeded.
    fn finish(&self, state: &mut State, install: Installing, base: Option<u8>) {
        let publish = match self.install {
            Install::PublishedAtWrite => false,
            Install::PublishedAfterSync => true,
            Install::ComparedAtPublish => base == Some(state.checkpoint),
            Install::Pending => state.pending == Some(install),
        };
        if publish {
            state.checkpoint = install.commit;
            state.slot = install.slot;
            state.pending = None;
        }
        if publish || self.install != Install::ComparedAtPublish {
            state.trimmed = state.trimmed.max(install.commit);
        }
    }
}

impl Model for Checkpointing {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            committed: 0,
            trimmed: 0,
            metas: [0; 2],
            metas_disk: [0; 2],
            checkpoint: 0,
            slot: 0,
            pending: None,
            checkpointers: [Checkpointer::Idle; 2],
            begun: 0,
            died: 0,
            gave_up: false,
            helped: false,
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        if state.committed < self.commits {
            actions.push(Action::Commit);
        }
        for (who, at) in state.checkpointers.iter().enumerate() {
            if self.stalled(who, at) {
                continue;
            }
            let pending = self.install == Install::Pending && state.pending.is_some();
            match at {
                Checkpointer::Idle if state.checkpoint < state.committed && state.begun < self.checkpoints => {
                    actions.push(Action::Note(who));
                }
                Checkpointer::Idle => {}
                Checkpointer::Noted { .. } if pending => actions.push(Action::Help(who)),
                Checkpointer::Noted { .. } => actions.push(Action::SyncData(who)),
                Checkpointer::DataSynced { .. } if pending => actions.push(Action::Help(who)),
                Checkpointer::DataSynced { .. } => actions.push(Action::Install(who)),
                Checkpointer::Written { .. } => actions.push(Action::SyncMeta(who)),
                Checkpointer::MetaSynced { .. } => actions.push(Action::Finish(who)),
                Checkpointer::Helping { synced: false, .. } => actions.push(Action::HelpSync(who)),
                Checkpointer::Helping { synced: true, .. } => actions.push(Action::Finish(who)),
            }
            if *at != Checkpointer::Idle && state.died < self.deaths {
                actions.push(Action::Dies(who));
            }
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        let wrong = |state: &State| -> ! { unreachable!("{action:?} in {state:?}") };
        match *action {
            Action::Commit => state.committed += 1,
            Action::Note(who) => {
                state.begun += 1;
                state.checkpointers[who] = Checkpointer::Noted { commit: state.committed, base: state.checkpoint };
            }
            Action::SyncData(who) => {
                let Checkpointer::Noted { commit, base } = state.checkpointers[who] else { wrong(&state) };
                state.checkpointers[who] = Checkpointer::DataSynced { commit, base };
            }
            Action::Install(who) => {
                let Checkpointer::DataSynced { commit, base } = state.checkpointers[who] else { wrong(&state) };
                let mine = Installing { commit, slot: 1 - state.slot };
                let compared = self.install != Install::ComparedAtPublish;
                if compared && state.checkpoint != base {
                    state.gave_up = true;
                    state.checkpointers[who] = Checkpointer::Idle;
                    return state;
                }
                state.metas[usize::from(mine.slot)] = commit;
                match self.install {
                    Install::PublishedAtWrite => (state.checkpoint, state.slot) = (commit, mine.slot),
                    Install::Pending => state.pending = Some(mine),
                    Install::PublishedAfterSync | Install::ComparedAtPublish => {}
                }
                state.checkpointers[who] = Checkpointer::Written { mine, base };
            }
            Action::SyncMeta(who) => {
                let Checkpointer::Written { mine, base } = state.checkpointers[who] else { wrong(&state) };
                // A sync puts on disk whatever the meta holds by now, which another checkpointer may have written.
                state.metas_disk[usize::from(mine.slot)] = state.metas[usize::from(mine.slot)];
                state.checkpointers[who] = Checkpointer::MetaSynced { mine, base };
            }
            Action::Finish(who) => {
                match state.checkpointers[who] {
                    Checkpointer::MetaSynced { mine, base } => self.finish(&mut state, mine, Some(base)),
                    Checkpointer::Helping { theirs, synced: true } => {
                        state.helped = true;
                        self.finish(&mut state, theirs, None);
                    }
                    _ => wrong(&state),
                }
                state.checkpointers[who] = Checkpointer::Idle;
            }
            Action::Help(who) => {
                let theirs = state.pending.expect("an install is pending");
                state.checkpointers[who] = Checkpointer::Helping { theirs, synced: false };
            }
            Action::HelpSync(who) => {
                let Checkpointer::Helping { theirs, .. } = state.checkpointers[who] else { wrong(&state) };
                state.metas_disk[usize::from(theirs.slot)] = state.metas[usize::from(theirs.slot)];
                state.checkpointers[who] = Checkpointer::Helping { theirs, synced: true };
            }
            Action::Dies(who) => {
                state.died += 1;
                state.checkpointers[who] = Checkpointer::Idle;
            }
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Checkpointer, State};

    /// What each meta may be on disk if the power went now: what is there, and for a meta whose write is not
    /// synced, also what was being written, or nothing that verifies.
    fn outcomes(state: &State, slot: usize) -> Vec<Option<u8>> {
        let (cache, disk) = (state.metas[slot], state.metas_disk[slot]);
        if cache == disk { vec![Some(disk)] } else { vec![Some(disk), Some(cache), None] }
    }

    /// The newest meta that verifies, for every way the power could go now.
    fn newest(state: &State) -> impl Iterator<Item = Option<u8>> {
        let second = outcomes(state, 1);
        outcomes(state, 0)
            .into_iter()
            .flat_map(move |first| second.clone().into_iter().map(move |second| first.max(second)))
    }

    /// However the power goes, a meta verifies and the journal continues from the newest that does.
    pub fn the_journal_continues_from_the_newest_meta(state: &State) -> bool {
        newest(state).all(|newest| newest.is_some_and(|commit| commit >= state.trimmed))
    }

    /// However the power goes, the checkpoint published as durable is on disk.
    pub fn a_published_checkpoint_is_on_disk(state: &State) -> bool {
        newest(state).all(|newest| newest.is_some_and(|commit| commit >= state.checkpoint))
    }

    /// Every state may be the last: a checkpoint is never owed.
    pub fn anywhere(_: &State) -> bool {
        true
    }

    /// Both checkpointers are part-way through a checkpoint at once.
    pub fn two_checkpoints_overlap(state: &State) -> bool {
        state.checkpointers.iter().all(|at| *at != Checkpointer::Idle)
    }

    /// A checkpointer gave up because another checkpoint got there first.
    pub fn a_checkpointer_gives_up(state: &State) -> bool {
        state.gave_up
    }

    /// A checkpointer finished an install another one left pending.
    pub fn a_pending_install_is_finished_by_another(state: &State) -> bool {
        state.helped
    }

    /// A meta is on disk that its checkpointer did not live to sync.
    pub fn a_checkpointer_dies_mid_install(state: &State) -> bool {
        state.died > 0 && state.pending.is_some()
    }

    /// The journal has been deleted through `commit`.
    pub fn trimmed_through(commit: u8) -> impl Fn(&State) -> bool {
        move |state| state.trimmed >= commit
    }

    /// The first checkpointer is where it stalls, and the checkpoint published is of `commit` or later.
    pub fn checkpointed_past_a_stalled_checkpointer(commit: u8) -> impl Fn(&State) -> bool {
        move |state| {
            state.checkpointers[0] != Checkpointer::Idle && state.checkpoint >= commit && state.trimmed >= commit
        }
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Checkpointing, Install, Stall};
    use crate::explore::{Check, Finding, Report};

    fn check(model: &Checkpointing) -> Check<'_, Checkpointing> {
        Check::new(model)
            .may_end(holds::anywhere)
            .always("the journal continues from the newest meta", holds::the_journal_continues_from_the_newest_meta)
            .always("a published checkpoint is on disk", holds::a_published_checkpoint_is_on_disk)
    }

    fn broken(report: Report<Checkpointing>) -> String {
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("checkpoint: broken: {property}, in {} steps", trace.steps.len());
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Checkpointing =
        Checkpointing { install: Install::Pending, commits: 4, checkpoints: 5, deaths: 2, stall: None };

    // holds: commit.durable-prefix
    #[test]
    fn two_checkpointers_never_leave_the_journal_without_a_meta_to_replay_from() {
        let report = check(&RUN)
            .sometimes("two checkpoints overlap", holds::two_checkpoints_overlap)
            .sometimes("a checkpointer gives up", holds::a_checkpointer_gives_up)
            .sometimes("a pending install is finished by another", holds::a_pending_install_is_finished_by_another)
            .sometimes("a checkpointer dies mid-install", holds::a_checkpointer_dies_mid_install)
            .sometimes("the journal is trimmed through the last commit", holds::trimmed_through(RUN.commits))
            .run();
        report.assert_holds();
        eprintln!("checkpoint: two checkpointers: {} states, depth {}", report.states, report.depth);
    }

    // holds: commit.durable-prefix
    // holds: checkpoint.stalled-blocks-none
    #[test]
    fn a_checkpointer_stalled_at_any_step_blocks_no_other() {
        for stall in [Stall::Noted, Stall::DataSynced, Stall::Written, Stall::MetaSynced] {
            let model = Checkpointing { stall: Some(stall), deaths: 0, ..RUN };
            let report = check(&model)
                .sometimes(
                    "the other checkpoints twice past the stalled one",
                    holds::checkpointed_past_a_stalled_checkpointer(3),
                )
                .run();
            report.assert_holds();
            eprintln!("checkpoint: stalled at {stall:?}: {} states, depth {}", report.states, report.depth);
        }
    }

    #[test]
    fn a_meta_published_when_written_is_not_on_disk() {
        let model = Checkpointing { install: Install::PublishedAtWrite, commits: 1, checkpoints: 1, deaths: 0, ..RUN };
        assert_eq!(broken(check(&model).run()), "a published checkpoint is on disk");
    }

    #[test]
    fn a_meta_published_when_written_lets_the_next_checkpoint_overwrite_the_only_durable_one() {
        let model = Checkpointing { install: Install::PublishedAtWrite, deaths: 0, ..RUN };
        let journal = "the journal continues from the newest meta";
        let run = Check::new(&model)
            .may_end(holds::anywhere)
            .always(journal, holds::the_journal_continues_from_the_newest_meta)
            .run();
        assert_eq!(broken(run), journal);
    }

    #[test]
    fn two_metas_written_before_either_is_published_lose_the_journal() {
        let model = Checkpointing { install: Install::PublishedAfterSync, deaths: 0, ..RUN };
        assert_eq!(broken(check(&model).run()), "the journal continues from the newest meta");
    }

    #[test]
    fn a_meta_written_without_a_compare_tears_the_newest_durable_one() {
        let model = Checkpointing { install: Install::ComparedAtPublish, deaths: 0, ..RUN };
        assert_eq!(broken(check(&model).run()), "the journal continues from the newest meta");
    }
}
