//! Every state a model can reach, breadth first.
//!
//! A [`Model`] is the states a system may start in and, from each state, the actions that may happen next. A
//! [`Check`] visits every state reachable from the start and holds each to the properties it was given:
//!
//! - [`Check::always`]: true of every state.
//! - [`Check::step`]: true of every move from one state to the next.
//! - [`Check::sometimes`]: true of at least one state. A model whose interesting states are never reached passes
//!   every `always` for nothing, and this is what says so.
//! - [`Check::may_end`]: the states with nothing left to do. Any other state with no action is stuck.
//! - [`Check::ends`]: true of every state a run ends in. A model bounded by counters has no loop to find, so what
//!   can be asked of its runs is where they stop: with nothing left half done.
//!
//! States are visited in order of distance from the start, so the trace to a broken state is a shortest one.
//!
//! A model is better written in three parts, as a [`Parted`]: what the system holds, what the checks keep to judge
//! it by, and how much of the run's bounds is spent. The compiler then holds what a comment could only ask for:
//! no step of the protocol reads what only a check should know, and none depends on how much of a bound is left.
//!
//! A model with interchangeable parts (which of two writers, which of three extents) has many states that differ
//! only in which part is which, and [`Model::canonical`] lets one of them be visited for all. A trace is still a
//! way the model itself can go: each of its moves is made from the state the move before it left.
//!
//! A run answers only when it has seen everything. One stopped by its limit is [`Finding::Unfinished`], which
//! [`Report::assert_holds`] refuses as it refuses a broken property.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::rc::Rc;

/// A system small enough to visit every state of.
pub trait Model {
    /// Everything that tells one moment of the system from another.
    type State: Clone + Eq + Hash + fmt::Debug;
    /// One thing that can happen, whole.
    type Action: Clone + fmt::Debug;

    /// The states the system may start in: at least one.
    fn initial(&self) -> Vec<Self::State>;
    /// Every action that may happen in `state`, in the same order each time it is asked.
    fn actions(&self, state: &Self::State) -> Vec<Self::Action>;
    /// The state `action` leaves, for an action [`Model::actions`] gave for `state`.
    fn apply(&self, state: &Self::State, action: &Self::Action) -> Self::State;

    /// The state that is visited for `state` and for every state that differs from it only in which of several
    /// interchangeable parts is which.
    ///
    /// It must be one of those states, and the same one whichever of them is asked about. Whatever can happen from
    /// one of them can then happen from another with the parts renamed, so visiting one visits them all, and a
    /// property has to be one that renaming the parts cannot change. A model with nothing interchangeable leaves
    /// this as it is, and every state is visited for itself.
    fn canonical(&self, state: Self::State) -> Self::State {
        state
    }
}

/// A model in three parts that the compiler keeps apart.
///
/// A model's state holds three kinds of thing, and only one of them is the system. Some of it is what the checks
/// keep to judge the system by: what a caller was told, whether something went wrong, what has been seen happen.
/// Some of it is how much of the run's bounds is used up. Held in one struct, nothing stops a step of the protocol
/// from reading the first, and then the model passes because it knows what the kernel cannot.
///
/// Here each is a type of its own, and each function is given only what it may use. Every `Parted` is a [`Model`],
/// whose state is the three together.
pub trait Parted {
    /// What the system itself holds, the systems under it included: everything a step can read.
    type System: Clone + Eq + Hash + fmt::Debug;
    /// What the checks keep to judge the system by. No step reads it.
    type Ghost: Clone + Eq + Hash + fmt::Debug;
    /// How much of what a run may do has been done.
    type Spent: Clone + Eq + Hash + fmt::Debug;
    /// One thing that can happen, whole.
    type Action: Clone + fmt::Debug;

    /// The states the system may start in: at least one.
    fn initial(&self) -> Vec<Whole<Self::System, Self::Ghost, Self::Spent>>;
    /// Every action that may happen: what the system allows, within what is left of the bounds. In the same order
    /// each time it is asked.
    fn actions(&self, system: &Self::System, spent: &Self::Spent) -> Vec<Self::Action>;
    /// The system after an action that [`Parted::actions`] gave for it.
    fn step(&self, system: &Self::System, action: &Self::Action) -> Self::System;
    /// What the checks keep, after an action took the system from `before` to `after`.
    fn note(
        &self,
        ghost: &Self::Ghost,
        before: &Self::System,
        action: &Self::Action,
        after: &Self::System,
    ) -> Self::Ghost;
    /// How much is spent once an action has happened.
    fn spend(&self, spent: &Self::Spent, action: &Self::Action) -> Self::Spent;

    /// As [`Model::canonical`]: the state visited for `state` and every state like it.
    ///
    /// Where it is the least of a state's renamings, the order is the one [`Whole`] derives, which goes by the
    /// system first. The system visited is then the least of its own renamings whatever the checks have kept, and
    /// what they keep chooses only among renamings the system cannot tell apart.
    fn canonical(
        &self,
        state: Whole<Self::System, Self::Ghost, Self::Spent>,
    ) -> Whole<Self::System, Self::Ghost, Self::Spent> {
        state
    }
}

/// The three parts of a [`Parted`] model's state together: what a check is given.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Whole<System, Ghost, Spent> {
    /// What the system holds.
    pub system: System,
    /// What the checks keep.
    pub ghost: Ghost,
    /// How much of the bounds is spent.
    pub spent: Spent,
}

impl<P: Parted> Model for P {
    type State = Whole<P::System, P::Ghost, P::Spent>;
    type Action = P::Action;

    fn initial(&self) -> Vec<Self::State> {
        Parted::initial(self)
    }

    fn actions(&self, state: &Self::State) -> Vec<Self::Action> {
        Parted::actions(self, &state.system, &state.spent)
    }

    fn apply(&self, state: &Self::State, action: &Self::Action) -> Self::State {
        let system = self.step(&state.system, action);
        let ghost = self.note(&state.ghost, &state.system, action, &system);
        Whole { system, ghost, spent: self.spend(&state.spent, action) }
    }

    fn canonical(&self, state: Self::State) -> Self::State {
        Parted::canonical(self, state)
    }
}

type OfState<'m, M> = Box<dyn Fn(&<M as Model>::State) -> bool + 'm>;
type OfStep<'m, M> = Box<dyn Fn(&<M as Model>::State, &<M as Model>::Action, &<M as Model>::State) -> bool + 'm>;

/// A model and what must hold of it.
pub struct Check<'m, M: Model> {
    model: &'m M,
    always: Vec<(&'static str, OfState<'m, M>)>,
    steps: Vec<(&'static str, OfStep<'m, M>)>,
    sometimes: Vec<(&'static str, OfState<'m, M>)>,
    ends: Vec<(&'static str, OfState<'m, M>)>,
    may_end: Option<OfState<'m, M>>,
    limit: usize,
}

impl<'m, M: Model> Check<'m, M> {
    /// The most states a run visits unless [`Check::limit`] says otherwise.
    pub const LIMIT: usize = 1 << 20;

    /// A check of `model` with nothing yet to hold: every state must still have an action.
    pub fn new(model: &'m M) -> Self {
        Self {
            model,
            always: Vec::new(),
            steps: Vec::new(),
            sometimes: Vec::new(),
            ends: Vec::new(),
            may_end: None,
            limit: Self::LIMIT,
        }
    }

    /// `holds` is true of every reachable state.
    pub fn always(mut self, property: &'static str, holds: impl Fn(&M::State) -> bool + 'm) -> Self {
        self.always.push((property, Box::new(holds)));
        self
    }

    /// `holds` is true of every move: the state before, the action, the state after.
    pub fn step(
        mut self,
        property: &'static str,
        holds: impl Fn(&M::State, &M::Action, &M::State) -> bool + 'm,
    ) -> Self {
        self.steps.push((property, Box::new(holds)));
        self
    }

    /// `holds` is true of at least one reachable state.
    pub fn sometimes(mut self, property: &'static str, holds: impl Fn(&M::State) -> bool + 'm) -> Self {
        self.sometimes.push((property, Box::new(holds)));
        self
    }

    /// `holds` is true of every state a run ends in: every state with no action, of those that may have none.
    pub fn ends(mut self, property: &'static str, holds: impl Fn(&M::State) -> bool + 'm) -> Self {
        self.ends.push((property, Box::new(holds)));
        self
    }

    /// The states that may have no action. Without this, none may.
    pub fn may_end(mut self, ends: impl Fn(&M::State) -> bool + 'm) -> Self {
        self.may_end = Some(Box::new(ends));
        self
    }

    /// Visit at most `states` states. A model with more is [`Finding::Unfinished`].
    pub fn limit(mut self, states: usize) -> Self {
        self.limit = states;
        self
    }

    /// Visit every reachable state, stopping at the first thing that does not hold.
    ///
    /// # Panics
    ///
    /// If the model has no initial state.
    pub fn run(self) -> Report<M> {
        let mut seen = Seen::<M> {
            model: self.model,
            states: Vec::new(),
            came_from: Vec::new(),
            depth: Vec::new(),
            index: HashMap::new(),
            starts: Vec::new(),
        };
        let mut reached = vec![false; self.sometimes.len()];

        let starts = self.model.initial();
        assert!(!starts.is_empty(), "a model with no initial state has nothing to check");
        for start in starts {
            let visited = self.model.canonical(start.clone());
            if seen.index.contains_key(&visited) {
                continue;
            }
            if seen.states.len() == self.limit {
                return seen.report(Finding::Unfinished { limit: self.limit });
            }
            let at = seen.add(visited, None);
            seen.starts.push((at, start));
            if let Some(broken) = self.arrive(&seen, at, &mut reached) {
                return seen.report(broken);
            }
        }

        // `seen.states` is the queue as well: a state is appended when first reached and visited in that order.
        let mut next = 0;
        while next < seen.states.len() {
            let from = next;
            next += 1;
            let state = Rc::clone(&seen.states[from]);
            let state = &*state;
            let actions = self.model.actions(state);
            if actions.is_empty() {
                if !self.may_end.as_ref().is_some_and(|ends| ends(state)) {
                    let trace = seen.trace(from);
                    return seen.report(Finding::Stuck { trace });
                }
                if let Some((property, _)) = self.ends.iter().find(|(_, holds)| !holds(state)) {
                    let trace = seen.trace(from);
                    return seen.report(Finding::Broken { property, trace });
                }
            }
            for action in actions {
                let to = self.model.apply(state, &action);
                if let Some((property, _)) = self.steps.iter().find(|(_, holds)| !holds(state, &action, &to)) {
                    let mut trace = seen.trace(from);
                    let step = seen.step(trace.last(), state, &action, &self.model.canonical(to));
                    trace.steps.push(step);
                    return seen.report(Finding::Broken { property, trace });
                }
                let to = self.model.canonical(to);
                if seen.index.contains_key(&to) {
                    continue;
                }
                if seen.states.len() == self.limit {
                    return seen.report(Finding::Unfinished { limit: self.limit });
                }
                let at = seen.add(to, Some((from, action)));
                if let Some(broken) = self.arrive(&seen, at, &mut reached) {
                    return seen.report(broken);
                }
            }
        }

        let unreached: Vec<&'static str> =
            self.sometimes.iter().zip(&reached).filter(|(_, hit)| !**hit).map(|((property, _), _)| *property).collect();
        if !unreached.is_empty() {
            return seen.report(Finding::Unreached { properties: unreached });
        }
        seen.report(Finding::Holds)
    }

    /// What a state reached for the first time is held to.
    fn arrive(&self, seen: &Seen<'_, M>, at: usize, reached: &mut [bool]) -> Option<Finding<M>> {
        let state = &*seen.states[at];
        for (hit, (_, holds)) in reached.iter_mut().zip(&self.sometimes) {
            *hit = *hit || holds(state);
        }
        let (property, _) = self.always.iter().find(|(_, holds)| !holds(state))?;
        Some(Finding::Broken { property, trace: seen.trace(at) })
    }
}

/// Every state reached so far, and how each was first reached.
struct Seen<'m, M: Model> {
    model: &'m M,
    /// Each state is held once, and shared with the index that finds it again.
    states: Vec<Rc<M::State>>,
    /// The state a state was first reached from, and the action that was taken from that state.
    came_from: Vec<Option<(usize, M::Action)>>,
    depth: Vec<usize>,
    index: HashMap<Rc<M::State>, usize>,
    /// Each initial state as the model gave it, with the state visited for it.
    starts: Vec<(usize, M::State)>,
}

impl<M: Model> Seen<'_, M> {
    fn add(&mut self, state: M::State, came_from: Option<(usize, M::Action)>) -> usize {
        let at = self.states.len();
        let depth = came_from.as_ref().map_or(0, |(from, _)| self.depth[*from] + 1);
        let state = Rc::new(state);
        self.index.insert(Rc::clone(&state), at);
        self.states.push(state);
        self.came_from.push(came_from);
        self.depth.push(depth);
        at
    }

    /// A shortest way to the state at `at`, or, where that state is visited for others, to one of those.
    fn trace(&self, mut at: usize) -> Trace<M> {
        let mut moves = Vec::new();
        while let Some((from, action)) = &self.came_from[at] {
            moves.push((*from, action, at));
            at = *from;
        }
        let start = self.starts.iter().find(|(visited, _)| *visited == at).map(|(_, start)| start.clone());
        let mut trace =
            Trace { start: start.expect("a state that was reached from nothing is a start"), steps: Vec::new() };
        for (from, action, to) in moves.into_iter().rev() {
            let step = self.step(trace.last(), &self.states[from], action, &self.states[to]);
            trace.steps.push(step);
        }
        trace
    }

    /// The move from `now` that is `action` from `visited`, the state visited for `now`: the same action where
    /// the two are one state, and otherwise an action that leaves a state `to` is visited for.
    fn step(&self, now: &M::State, visited: &M::State, action: &M::Action, to: &M::State) -> (M::Action, M::State) {
        if now == visited {
            return (action.clone(), self.model.apply(now, action));
        }
        let same = self.model.actions(now).into_iter().find_map(|action| {
            let left = self.model.apply(now, &action);
            (self.model.canonical(left.clone()) == *to).then_some((action, left))
        });
        same.expect("what can happen from a state can happen from every state it is visited for")
    }

    fn report(self, finding: Finding<M>) -> Report<M> {
        Report { states: self.states.len(), depth: self.depth.iter().copied().max().unwrap_or(0), finding }
    }
}

/// What a run found, and how much it saw before it did.
pub struct Report<M: Model> {
    /// How many states were reached.
    pub states: usize,
    /// The most actions between the start and any state reached.
    pub depth: usize,
    /// What the run found.
    pub finding: Finding<M>,
}

impl<M: Model> Report<M> {
    /// Whether every state was visited and everything held.
    pub fn holds(&self) -> bool {
        matches!(self.finding, Finding::Holds)
    }

    /// Fail the test this is called in unless every state was visited and everything held.
    ///
    /// # Panics
    ///
    /// With the finding, and its trace where it has one.
    #[track_caller]
    pub fn assert_holds(&self) {
        assert!(self.holds(), "{self}");
    }
}

impl<M: Model> fmt::Display for Report<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({} states, depth {})", self.finding, self.states, self.depth)
    }
}

impl<M: Model> fmt::Debug for Report<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// What a run found.
pub enum Finding<M: Model> {
    /// Every reachable state was visited, every `always` and `step` held, every `sometimes` was reached, and no
    /// state was stuck.
    Holds,
    /// An `always` is false of the last state of `trace`, or a `step` of its last move, or an `ends` of the state
    /// a run ended in.
    Broken {
        /// The property as it was named to the check.
        property: &'static str,
        /// A shortest way there.
        trace: Trace<M>,
    },
    /// The last state of `trace` has no action and is not one that may end.
    Stuck {
        /// A shortest way there.
        trace: Trace<M>,
    },
    /// Every state was visited and these `sometimes` were true of none.
    Unreached {
        /// The properties as they were named to the check.
        properties: Vec<&'static str>,
    },
    /// The model has more states than the limit. Nothing is known of the ones not visited.
    Unfinished {
        /// The limit the run stopped at.
        limit: usize,
    },
}

impl<M: Model> fmt::Display for Finding<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Finding::Holds => write!(f, "holds"),
            Finding::Broken { property, trace } => write!(f, "broken: {property}\n{trace}"),
            Finding::Stuck { trace } => write!(f, "stuck: no action from a state that may not end\n{trace}"),
            Finding::Unreached { properties } => write!(f, "never reached: {}", properties.join(", ")),
            Finding::Unfinished { limit } => write!(f, "unfinished: more than {limit} states"),
        }
    }
}

/// A way from a starting state to another, one action at a time.
pub struct Trace<M: Model> {
    /// The starting state.
    pub start: M::State,
    /// Each action taken and the state it left.
    pub steps: Vec<(M::Action, M::State)>,
}

impl<M: Model> Trace<M> {
    /// The state the trace ends in.
    pub fn last(&self) -> &M::State {
        self.steps.last().map_or(&self.start, |(_, state)| state)
    }
}

impl<M: Model> fmt::Display for Trace<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "  start  {:?}", self.start)?;
        for (number, (action, state)) in self.steps.iter().enumerate() {
            writeln!(f, "  {:>5}  {action:?}  ->  {state:?}", number + 1)?;
        }
        Ok(())
    }
}

/// Every state of `model` that can be reached: each one as it is, or, with `one_for_many`, the one that
/// [`Model::canonical`] gives for it, going on from that one alone as a [`Check`] does.
///
/// It is for a model that gives states that stand for others to show that they do: every state there is, each
/// made the one that stands for it, must be exactly the states visited that way. A part of the state that the
/// model's renaming leaves out makes the two differ.
#[cfg(test)]
pub(crate) fn reached<M: Model>(model: &M, one_for_many: bool) -> std::collections::HashSet<M::State> {
    let stands = |state: M::State| if one_for_many { model.canonical(state) } else { state };
    let mut reached = std::collections::HashSet::new();
    let mut ahead: Vec<M::State> = model.initial().into_iter().map(stands).collect();
    while let Some(state) = ahead.pop() {
        if reached.contains(&state) {
            continue;
        }
        ahead.extend(model.actions(&state).iter().map(|action| stands(model.apply(&state, action))));
        reached.insert(state);
    }
    reached
}

#[cfg(test)]
mod tests {
    use super::{Check, Finding, Model, Parted, Whole, reached};

    /// Two counters, either of which may be stepped up to a bound. Which is which makes no difference, and with
    /// `one_for_both` the pair is visited smaller one first, for both ways round.
    struct Pair {
        bound: u8,
        one_for_both: bool,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Step {
        First,
        Second,
    }

    impl Model for Pair {
        type State = [u8; 2];
        type Action = Step;

        fn initial(&self) -> Vec<[u8; 2]> {
            vec![[1, 0]]
        }

        fn actions(&self, state: &[u8; 2]) -> Vec<Step> {
            let mut actions = Vec::new();
            if state[0] < self.bound {
                actions.push(Step::First);
            }
            if state[1] < self.bound {
                actions.push(Step::Second);
            }
            actions
        }

        fn apply(&self, state: &[u8; 2], action: &Step) -> [u8; 2] {
            match action {
                Step::First => [state[0] + 1, state[1]],
                Step::Second => [state[0], state[1] + 1],
            }
        }

        fn canonical(&self, state: [u8; 2]) -> [u8; 2] {
            if self.one_for_both { [state[0].min(state[1]), state[0].max(state[1])] } else { state }
        }
    }

    fn check(pair: &Pair) -> Check<'_, Pair> {
        Check::new(pair).may_end(|state| *state == [pair.bound; 2])
    }

    /// Each move of the trace is one the model makes from the state the move before it left. Where it ends.
    fn walked(pair: &Pair, report: &super::Report<Pair>) -> [u8; 2] {
        let Finding::Broken { trace, .. } = &report.finding else { panic!("{report}") };
        assert_eq!(trace.start, [1, 0]);
        let mut now = trace.start;
        for (action, left) in &trace.steps {
            assert!(pair.actions(&now).contains(action), "{action:?} is no action from {now:?}");
            assert_eq!(pair.apply(&now, action), *left);
            now = *left;
        }
        now
    }

    #[test]
    fn one_state_visited_for_those_that_differ_in_which_is_which_is_fewer_states_and_the_same_answer() {
        let (each, one) = (Pair { bound: 4, one_for_both: false }, Pair { bound: 4, one_for_both: true });
        let full = |state: &[u8; 2]| *state == [4, 4];
        let each = check(&each).sometimes("both full", full).run();
        let one = check(&one).sometimes("both full", full).run();
        each.assert_holds();
        one.assert_holds();
        // Every pair but [0, 0..=4], which are behind the start; and of all pairs, those with the smaller first.
        assert_eq!((each.states, one.states), (20, 14));
        assert_eq!(each.depth, one.depth);
    }

    #[test]
    fn the_states_visited_for_others_are_those_others_each_made_the_one_that_stands_for_it() {
        let pair = Pair { bound: 4, one_for_both: true };
        let (each, one) = (reached(&pair, false), reached(&pair, true));
        assert_eq!((each.len(), one.len()), (20, 14));
        assert_eq!(each.into_iter().map(|state| pair.canonical(state)).collect::<std::collections::HashSet<_>>(), one);
    }

    /// The trace starts where the model starts, and goes the way the model goes: its moves are not the ones made
    /// from the states that were visited for others.
    #[test]
    fn a_trace_is_a_way_the_model_itself_can_go() {
        for one_for_both in [false, true] {
            let pair = Pair { bound: 4, one_for_both };
            let apart = |[first, second]: &[u8; 2]| first.abs_diff(*second) < 3;
            let report = check(&pair).always("the counters are less than three apart", apart).run();
            assert_eq!(walked(&pair, &report), [3, 0]);
        }
    }

    /// A light that is switched on and off, some number of times. The switch is the system; whether it was ever
    /// on is what a check keeps; and how many times it may still be thrown is the bound.
    struct Light {
        throws: u8,
    }

    impl Parted for Light {
        type System = bool;
        type Ghost = bool;
        type Spent = u8;
        type Action = ();

        fn initial(&self) -> Vec<Whole<bool, bool, u8>> {
            vec![Whole { system: false, ghost: false, spent: 0 }]
        }

        fn actions(&self, _: &bool, spent: &u8) -> Vec<()> {
            if *spent < self.throws { vec![()] } else { Vec::new() }
        }

        fn step(&self, on: &bool, (): &()) -> bool {
            !on
        }

        fn note(&self, was_on: &bool, _: &bool, (): &(), on: &bool) -> bool {
            *was_on || *on
        }

        fn spend(&self, spent: &u8, (): &()) -> u8 {
            spent + 1
        }
    }

    #[test]
    fn a_model_in_three_parts_is_a_model_whose_state_is_the_three_together() {
        let light = Light { throws: 3 };
        let report = Check::new(&light)
            .may_end(|state| state.spent == 3)
            .always("what was noted follows the switch", |state| state.ghost || !state.system)
            .sometimes("it was on and is off", |state| state.ghost && !state.system)
            .run();
        report.assert_holds();
        // Off; on; off having been on; on again.
        assert_eq!((report.states, report.depth), (4, 3));
    }

    #[test]
    fn where_a_run_ends_is_held_to_what_is_asked_of_it_and_the_way_there_given() {
        let light = Light { throws: 3 };
        let check = || Check::new(&light).may_end(|state| state.spent == 3);
        check().ends("it was switched on at some time", |state| state.ghost).run().assert_holds();
        // It ends on, three throws from off; and a state that does not end is not asked.
        let report = check().ends("it ends off", |state| !state.system).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        assert_eq!((*property, trace.steps.len()), ("it ends off", 3));
        assert!(trace.last().system);
        // A state with no action that may not end is stuck, whatever is asked of an end.
        let stuck = Check::new(&light).ends("anything", |_| true).run();
        assert!(matches!(stuck.finding, Finding::Stuck { .. }), "{stuck}");
    }

    #[test]
    fn a_move_that_breaks_a_step_is_reported_from_where_the_trace_stands() {
        let pair = Pair { bound: 4, one_for_both: true };
        let close = |_: &[u8; 2], _: &Step, to: &[u8; 2]| to[0].abs_diff(to[1]) < 2;
        let report = check(&pair).step("no move leaves the counters two apart", close).run();
        // The start is [1, 0], and [0, 1] is visited for it. The move found from there is the second counter's,
        // to [0, 2]; from the start it is the first counter's.
        assert_eq!(walked(&pair, &report), [2, 0]);
    }
}
