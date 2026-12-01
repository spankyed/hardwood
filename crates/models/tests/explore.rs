//! What the explorer finds in models whose answers are known without it.

use hardwood_models::explore::{Check, Finding, Model};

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

/// A graph given outright: from each state, where each of its actions leads and which kinds the action is of, a
/// bit each of two. An action may be of both or of neither.
struct Given {
    out: Vec<Vec<(usize, u8)>>,
}

impl Model for Given {
    type State = usize;
    type Action = (usize, u8);

    fn initial(&self) -> Vec<usize> {
        vec![0]
    }

    fn actions(&self, state: &usize) -> Vec<(usize, u8)> {
        self.out[*state].clone()
    }

    fn apply(&self, _: &usize, action: &(usize, u8)) -> usize {
        action.0
    }
}

/// How a kind of action is held to being taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    Not,
    WhileItStaysPossible,
    WhileItIsPossibleAgainAndAgain,
}

impl Given {
    fn can(&self, state: usize, kind: u8) -> bool {
        self.out[state].iter().any(|(_, of)| of & kind != 0)
    }

    /// Whether a run that goes round all of `among` for ever, and takes every move among them, is fair.
    fn fair(&self, among: &[usize], held: [Held; 2]) -> bool {
        (1..=2u8).all(|kind| {
            let taken =
                among.iter().any(|at| self.out[*at].iter().any(|(to, of)| of & kind != 0 && among.contains(to)));
            match held[usize::from(kind) - 1] {
                Held::Not => true,
                Held::WhileItStaysPossible => taken || among.iter().any(|at| !self.can(*at, kind)),
                Held::WhileItIsPossibleAgainAndAgain => taken || among.iter().all(|at| !self.can(*at, kind)),
            }
        })
    }

    /// Whether a run can go round all of `among` for ever without leaving: each of them reaches each, itself
    /// included, by moves among them.
    fn goes_round(&self, among: &[usize]) -> bool {
        among.iter().all(|from| {
            let mut reached: Vec<usize> = Vec::new();
            let mut ahead = vec![*from];
            while let Some(at) = ahead.pop() {
                for (to, _) in &self.out[at] {
                    if among.contains(to) && !reached.contains(to) {
                        reached.push(*to);
                        ahead.push(*to);
                    }
                }
            }
            among.iter().all(|to| reached.contains(to))
        })
    }

    /// The states that can be reached from the start.
    fn reached(&self) -> Vec<usize> {
        let mut reached = vec![0];
        let mut next = 0;
        while next < reached.len() {
            for (to, _) in &self.out[reached[next]] {
                if !reached.contains(to) {
                    reached.push(*to);
                }
            }
            next += 1;
        }
        reached
    }

    /// Whether some fair run that goes on from a reachable state of `asked` is never in a state of `come`, that
    /// state included, by trying every set of states a run could go round: the question as it is asked, with
    /// nothing of how the explorer answers it.
    fn some_run_never_comes(&self, asked: u8, come: u8, held: [Held; 2]) -> bool {
        let comes = |state: usize| come & (1 << state) != 0;
        let mut before: Vec<usize> = Vec::new();
        let mut ahead: Vec<usize> = self.reached().into_iter().filter(|at| asked & (1 << at) != 0).collect();
        while let Some(at) = ahead.pop() {
            if comes(at) || before.contains(&at) {
                continue;
            }
            before.push(at);
            ahead.extend(self.out[at].iter().map(|(to, _)| *to));
        }
        if before.iter().any(|at| self.out[*at].is_empty()) {
            return true;
        }
        (1..(1u32 << before.len())).any(|chosen| {
            let among: Vec<usize> =
                before.iter().enumerate().filter(|(bit, _)| chosen & (1 << bit) != 0).map(|(_, at)| *at).collect();
            self.goes_round(&among) && self.fair(&among, held)
        })
    }
}

/// A small generator, so that a failure names the seed it came from.
struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }
}

/// Graphs of up to six states, drawn at random with their moves, the kinds of their actions, what is to come,
/// where it is asked from (the start, or a set of states drawn too) and how each kind is held. Whether what is to come does on every fair run is known by trying every set of states
/// a run could go round, and the explorer says the same; and the run it gives, where it gives one, is a way the
/// graph can go, never comes, and is fair.
#[test]
fn what_never_comes_on_a_fair_run_is_what_trying_every_round_says() {
    let (mut never, mut always) = (0, 0);
    for seed in 1..=30_000u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let states = 1 + drawn.below(6) as usize;
        let out = (0..states)
            .map(|_| (0..drawn.below(4)).map(|_| (drawn.below(states as u64) as usize, drawn.below(4) as u8)).collect())
            .collect();
        let given = Given { out };
        let come = drawn.below(1 << states) as u8;
        // From the start, or from every state of a set.
        let asked = if drawn.below(2) == 0 { None } else { Some(drawn.below(1 << states) as u8) };
        let held = [0, 0].map(|_| match drawn.below(3) {
            0 => Held::Not,
            1 => Held::WhileItStaysPossible,
            _ => Held::WhileItIsPossibleAgainAndAgain,
        });
        let mut check = Check::new(&given).may_end(|_| true);
        for (kind, held) in (1..=2u8).zip(held) {
            check = match held {
                Held::Not => check,
                Held::WhileItStaysPossible => check.fair(move |action: &(usize, u8)| action.1 & kind != 0),
                Held::WhileItIsPossibleAgainAndAgain => {
                    check.strongly_fair(move |action: &(usize, u8)| action.1 & kind != 0)
                }
            };
        }
        let comes = |state: &usize| come & (1 << state) != 0;
        let report = match asked {
            None => check.eventually("it comes", comes).run(),
            Some(asked) => check.leads_to("it comes", move |state| asked & (1 << state) != 0, comes).run(),
        };
        let expected = given.some_run_never_comes(asked.unwrap_or(1), come, held);
        match &report.finding {
            Finding::Holds => assert!(!expected, "seed {seed}: a run never comes, and the explorer says all do"),
            Finding::Never { trace, round, .. } => {
                assert!(expected, "seed {seed}: every run comes, and the explorer gives one that does not\n{report}");
                // The way there and the round are the graph's own moves, and from some state it is asked about
                // from, nothing on them has come.
                let mut now = trace.start;
                assert!(now == 0, "seed {seed}");
                let mut on_the_way = vec![now];
                for (action, left) in trace.steps.iter().chain(round) {
                    assert!(given.out[now].contains(action) && action.0 == *left, "seed {seed}\n{report}");
                    now = *left;
                    on_the_way.push(now);
                }
                let from = (0..=trace.steps.len()).find(|at| {
                    asked.unwrap_or(1) & (1 << on_the_way[*at]) != 0
                        && on_the_way[*at..].iter().all(|state| come & (1 << state) == 0)
                });
                assert!(from.is_some(), "seed {seed}: it came, or the run was never asked about\n{report}");
                if round.is_empty() {
                    assert!(given.out[now].is_empty(), "seed {seed}\n{report}");
                } else {
                    // It comes back to where it began, and going round it for ever is fair: the states it is in
                    // again and again are the round's, and the moves it takes again and again are the round's.
                    assert!(now == *trace.last(), "seed {seed}\n{report}");
                    for (kind, held) in (1..=2u8).zip(held) {
                        let taken = round.iter().any(|(action, _)| action.1 & kind != 0);
                        let mut can = round.iter().map(|(_, left)| given.can(*left, kind));
                        let fair = match held {
                            Held::Not => true,
                            Held::WhileItStaysPossible => taken || can.any(|can| !can),
                            Held::WhileItIsPossibleAgainAndAgain => taken || can.all(|can| !can),
                        };
                        assert!(fair, "seed {seed}: the round is not fair to kind {kind}\n{report}");
                    }
                }
            }
            _ => panic!("seed {seed}: {report}"),
        }
        if expected {
            never += 1;
        } else {
            always += 1;
        }
    }
    // Both answers are common among what was drawn, so neither is agreed with for want of a case.
    assert!(never > 3_000 && always > 3_000, "{never} never, {always} always");
}
