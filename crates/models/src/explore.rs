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
//!
//! States are visited in order of distance from the start, so the trace to a broken state is a shortest one.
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
}

type OfState<'m, M> = Box<dyn Fn(&<M as Model>::State) -> bool + 'm>;
type OfStep<'m, M> = Box<dyn Fn(&<M as Model>::State, &<M as Model>::Action, &<M as Model>::State) -> bool + 'm>;

/// A model and what must hold of it.
pub struct Check<'m, M: Model> {
    model: &'m M,
    always: Vec<(&'static str, OfState<'m, M>)>,
    steps: Vec<(&'static str, OfStep<'m, M>)>,
    sometimes: Vec<(&'static str, OfState<'m, M>)>,
    may_end: Option<OfState<'m, M>>,
    limit: usize,
}

impl<'m, M: Model> Check<'m, M> {
    /// The most states a run visits unless [`Check::limit`] says otherwise.
    pub const LIMIT: usize = 1 << 20;

    /// A check of `model` with nothing yet to hold: every state must still have an action.
    pub fn new(model: &'m M) -> Self {
        Self { model, always: Vec::new(), steps: Vec::new(), sometimes: Vec::new(), may_end: None, limit: Self::LIMIT }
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
        let mut seen =
            Seen::<M> { states: Vec::new(), came_from: Vec::new(), depth: Vec::new(), index: HashMap::new() };
        let mut reached = vec![false; self.sometimes.len()];

        let starts = self.model.initial();
        assert!(!starts.is_empty(), "a model with no initial state has nothing to check");
        for start in starts {
            if seen.index.contains_key(&start) {
                continue;
            }
            if seen.states.len() == self.limit {
                return seen.report(Finding::Unfinished { limit: self.limit });
            }
            let at = seen.add(start, None);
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
            if actions.is_empty() && !self.may_end.as_ref().is_some_and(|ends| ends(state)) {
                let trace = seen.trace(from);
                return seen.report(Finding::Stuck { trace });
            }
            for action in actions {
                let to = self.model.apply(state, &action);
                if let Some((property, _)) = self.steps.iter().find(|(_, holds)| !holds(state, &action, &to)) {
                    let mut trace = seen.trace(from);
                    trace.steps.push((action, to));
                    return seen.report(Finding::Broken { property, trace });
                }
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
    fn arrive(&self, seen: &Seen<M>, at: usize, reached: &mut [bool]) -> Option<Finding<M>> {
        let state = &*seen.states[at];
        for (hit, (_, holds)) in reached.iter_mut().zip(&self.sometimes) {
            *hit = *hit || holds(state);
        }
        let (property, _) = self.always.iter().find(|(_, holds)| !holds(state))?;
        Some(Finding::Broken { property, trace: seen.trace(at) })
    }
}

/// Every state reached so far, and how each was first reached.
struct Seen<M: Model> {
    /// Each state is held once, and shared with the index that finds it again.
    states: Vec<Rc<M::State>>,
    came_from: Vec<Option<(usize, M::Action)>>,
    depth: Vec<usize>,
    index: HashMap<Rc<M::State>, usize>,
}

impl<M: Model> Seen<M> {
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

    fn trace(&self, mut at: usize) -> Trace<M> {
        let mut steps = Vec::new();
        while let Some((from, action)) = &self.came_from[at] {
            steps.push((action.clone(), (*self.states[at]).clone()));
            at = *from;
        }
        steps.reverse();
        Trace { start: (*self.states[at]).clone(), steps }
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
    /// An `always` is false of the last state of `trace`, or a `step` of its last move.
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
