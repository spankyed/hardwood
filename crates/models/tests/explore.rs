//! What the explorer finds in models whose answers are known without it.

use lmdb_rust_models::explore::{Check, Finding, Model};

/// Two counters, each stepped up to its own top: a grid whose size and depth are known by arithmetic.
struct Grid {
    tops: [u8; 2],
}

impl Model for Grid {
    type State = [u8; 2];
    type Action = usize;

    fn initial(&self) -> Vec<[u8; 2]> {
        vec![[0, 0]]
    }

    fn actions(&self, state: &[u8; 2]) -> Vec<usize> {
        (0..2).filter(|&axis| state[axis] < self.tops[axis]).collect()
    }

    fn apply(&self, state: &[u8; 2], axis: &usize) -> [u8; 2] {
        let mut next = *state;
        next[*axis] += 1;
        next
    }
}

#[test]
fn every_state_is_visited_once_and_depth_is_the_longest_shortest_way() {
    let grid = Grid { tops: [3, 5] };
    let report = Check::new(&grid).may_end(|state| *state == [3, 5]).run();
    report.assert_holds();
    assert_eq!(report.states, 4 * 6);
    assert_eq!(report.depth, 3 + 5);
}

#[test]
fn a_broken_state_is_reached_by_a_shortest_trace() {
    let grid = Grid { tops: [3, 5] };
    let report =
        Check::new(&grid).may_end(|state| *state == [3, 5]).always("the sum stays under 4", |s| s[0] + s[1] < 4).run();
    let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
    assert_eq!(*property, "the sum stays under 4");
    assert_eq!(trace.steps.len(), 4);
    assert_eq!(trace.start, [0, 0]);
    assert_eq!(trace.last()[0] + trace.last()[1], 4);
    // Each state of the trace is the one its action leaves from the state before.
    let mut state = trace.start;
    for (action, next) in &trace.steps {
        assert!(grid.actions(&state).contains(action));
        state = grid.apply(&state, action);
        assert_eq!(state, *next);
    }
}

#[test]
fn a_starting_state_is_held_to_always() {
    let grid = Grid { tops: [1, 1] };
    let report = Check::new(&grid).always("never the origin", |state| *state != [0, 0]).run();
    let Finding::Broken { trace, .. } = &report.finding else { panic!("{report}") };
    assert!(trace.steps.is_empty());
    assert_eq!(*trace.last(), [0, 0]);
}

#[test]
fn a_state_with_no_action_is_stuck_unless_it_may_end() {
    let grid = Grid { tops: [2, 2] };
    let report = Check::new(&grid).run();
    let Finding::Stuck { trace } = &report.finding else { panic!("{report}") };
    assert_eq!(*trace.last(), [2, 2]);
    assert_eq!(trace.steps.len(), 4);
}

#[test]
fn a_sometimes_no_state_meets_is_named() {
    let grid = Grid { tops: [2, 2] };
    let report = Check::new(&grid)
        .may_end(|state| *state == [2, 2])
        .sometimes("reaches the far corner", |state| *state == [2, 2])
        .sometimes("leaves the grid", |state| state[0] > 2)
        .run();
    let Finding::Unreached { properties } = &report.finding else { panic!("{report}") };
    assert_eq!(properties, &["leaves the grid"]);
    assert_eq!(report.states, 9);
}

#[test]
fn a_run_stopped_by_its_limit_is_not_a_pass() {
    let grid = Grid { tops: [200, 200] };
    let report = Check::new(&grid).may_end(|state| *state == [200, 200]).limit(100).run();
    assert!(matches!(report.finding, Finding::Unfinished { limit: 100 }), "{report}");
    assert_eq!(report.states, 100);
    assert!(!report.holds());
}

#[test]
#[should_panic(expected = "unfinished: more than 100 states")]
fn assert_holds_refuses_a_run_stopped_by_its_limit() {
    let grid = Grid { tops: [200, 200] };
    Check::new(&grid).limit(100).run().assert_holds();
}

#[test]
fn a_model_exactly_as_large_as_its_limit_is_finished() {
    let grid = Grid { tops: [3, 4] };
    Check::new(&grid).may_end(|state| *state == [3, 4]).limit(4 * 5).run().assert_holds();
}

/// Two processes each add one to a shared number by reading it and then writing what they read plus one, with or
/// without a lock around the two. Without it one addition can be lost.
struct Adders {
    locked: bool,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Adding {
    number: u8,
    lock: Option<usize>,
    at: [Step; 2],
    read: [u8; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Step {
    Lock,
    Read,
    Write,
    Unlock,
    Done,
}

impl Model for Adders {
    type State = Adding;
    type Action = usize;

    fn initial(&self) -> Vec<Adding> {
        let first = if self.locked { Step::Lock } else { Step::Read };
        vec![Adding { number: 0, lock: None, at: [first; 2], read: [0; 2] }]
    }

    fn actions(&self, state: &Adding) -> Vec<usize> {
        (0..2)
            .filter(|&who| match state.at[who] {
                Step::Lock => state.lock.is_none(),
                Step::Done => false,
                Step::Read | Step::Write | Step::Unlock => true,
            })
            .collect()
    }

    fn apply(&self, state: &Adding, who: &usize) -> Adding {
        let who = *who;
        let mut next = state.clone();
        match state.at[who] {
            Step::Lock => {
                next.lock = Some(who);
                next.at[who] = Step::Read;
            }
            Step::Read => {
                next.read[who] = state.number;
                next.at[who] = Step::Write;
            }
            Step::Write => {
                next.number = state.read[who] + 1;
                next.at[who] = if self.locked { Step::Unlock } else { Step::Done };
            }
            Step::Unlock => {
                next.lock = None;
                next.at[who] = Step::Done;
            }
            Step::Done => unreachable!("no action is given for a process that is done"),
        }
        next
    }
}

fn both_done(state: &Adding) -> bool {
    state.at == [Step::Done; 2]
}

#[test]
fn an_addition_is_lost_without_the_lock_in_four_steps() {
    let adders = Adders { locked: false };
    let report = Check::new(&adders)
        .may_end(both_done)
        .always("both additions are kept", |state| !both_done(state) || state.number == 2)
        .run();
    let Finding::Broken { trace, .. } = &report.finding else { panic!("{report}") };
    assert_eq!(trace.steps.len(), 4);
    assert_eq!(trace.last().number, 1);
    // Both read before either wrote: the only way to lose one.
    assert_eq!(trace.last().read, [0, 0]);
}

#[test]
fn both_additions_are_kept_under_the_lock() {
    let adders = Adders { locked: true };
    Check::new(&adders)
        .may_end(both_done)
        .always("both additions are kept", |state| !both_done(state) || state.number == 2)
        .always("one process holds the lock", |state| {
            let inside = state.at.iter().filter(|at| matches!(at, Step::Read | Step::Write | Step::Unlock)).count();
            inside <= 1 && (inside == 1) == state.lock.is_some()
        })
        .step("the number never goes down", |before, _, after| after.number >= before.number)
        .sometimes("both finish", both_done)
        .sometimes("one waits for the lock", |state| state.lock.is_some() && state.at.contains(&Step::Lock))
        .run()
        .assert_holds();
}

#[test]
fn a_move_is_held_to_step_even_into_a_state_already_seen() {
    /// A number that goes up to its top and back to zero, so the move back lands on a state seen first.
    struct Wrap;
    impl Model for Wrap {
        type State = u8;
        type Action = ();
        fn initial(&self) -> Vec<u8> {
            vec![0]
        }
        fn actions(&self, _: &u8) -> Vec<()> {
            vec![()]
        }
        fn apply(&self, state: &u8, (): &()) -> u8 {
            (state + 1) % 3
        }
    }
    let report = Check::new(&Wrap).step("never goes down", |before, (), after| after >= before).run();
    let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
    assert_eq!(*property, "never goes down");
    assert_eq!(trace.steps.len(), 3);
    assert_eq!(*trace.last(), 0);
    assert_eq!(report.states, 3);
}

/// Two processes take two locks in opposite orders, so each can come to hold the one the other wants.
struct Crossed;

impl Model for Crossed {
    /// Who holds each lock, and how many each process has taken.
    type State = ([Option<usize>; 2], [u8; 2]);
    type Action = usize;

    fn initial(&self) -> Vec<Self::State> {
        vec![([None; 2], [0; 2])]
    }

    fn actions(&self, (held, taken): &Self::State) -> Vec<usize> {
        (0..2).filter(|&who| taken[who] < 2 && held[Self::wants(who, taken[who])].is_none()).collect()
    }

    fn apply(&self, (held, taken): &Self::State, who: &usize) -> Self::State {
        let (mut held, mut taken) = (*held, *taken);
        held[Self::wants(*who, taken[*who])] = Some(*who);
        taken[*who] += 1;
        if taken[*who] == 2 {
            held = held.map(|holder| holder.filter(|holder| holder != who));
        }
        (held, taken)
    }
}

impl Crossed {
    /// The lock `who` takes as its first or second.
    fn wants(who: usize, taken: u8) -> usize {
        (who + usize::from(taken)) % 2
    }
}

#[test]
fn locks_taken_in_opposite_orders_get_stuck_in_two_steps() {
    let report = Check::new(&Crossed).may_end(|(_, taken)| *taken == [2, 2]).run();
    let Finding::Stuck { trace } = &report.finding else { panic!("{report}") };
    assert_eq!(trace.steps.len(), 2);
    assert_eq!(trace.last().0, [Some(0), Some(1)]);
}

#[test]
fn a_finding_prints_its_trace_one_step_a_line() {
    let grid = Grid { tops: [1, 1] };
    let report =
        Check::new(&grid).may_end(|state| *state == [1, 1]).always("stays on the first row", |s| s[1] == 0).run();
    assert_eq!(
        report.to_string(),
        "broken: stays on the first row\n  start  [0, 0]\n      1  1  ->  [0, 1]\n (3 states, depth 1)"
    );
}

#[test]
#[should_panic(expected = "no initial state")]
fn a_model_with_no_initial_state_is_refused() {
    struct Nothing;
    impl Model for Nothing {
        type State = ();
        type Action = ();
        fn initial(&self) -> Vec<()> {
            Vec::new()
        }
        fn actions(&self, (): &()) -> Vec<()> {
            Vec::new()
        }
        fn apply(&self, (): &(), (): &()) {}
    }
    let _ = Check::new(&Nothing).run();
}
