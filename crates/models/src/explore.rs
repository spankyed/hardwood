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
//! - [`Check::eventually`] and [`Check::leads_to`]: true at some time of every run, or of every run that goes on
//!   from a state of some kind. A run is a way the model can go that is not cut short: it goes on for ever, or it
//!   ends in a state with no action. This is what is asked of a model with loops, where something may be put off
//!   for ever.
//! - [`Check::fair`] and [`Check::strongly_fair`]: which runs are not asked about. A run in which one process
//!   could always move and never does is a run of the model and of no scheduler, and without these every loop
//!   that leaves a process out is a run that never gets anywhere.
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
//!
//! A run keeps every state it visits until it answers. Past [`LARGE`] of them it waits for any other run of the
//! process that is past as many to answer before it goes on, so that a process holds one large run at a time: what
//! its runs keep at once is one large run and the small ones beside it, however many run together. What a run finds
//! is the same; only when it finds it moves.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// How many states a run keeps before it waits for its turn as a large one.
///
/// What it spends against: GitHub's macOS runner has 7 GB and three threads. What is read is the process's peak
/// memory footprint, which is what the system holds a process to, and not its greatest resident size: resident
/// size counts pages a finished run freed until the system takes them back, and leaves out what it compressed or
/// swapped. This crate's tests in the profile `cargo xtask check` uses, at three threads (2026-12-09, macOS, each
/// figure one run, under other load):
///
/// - with no turns, 7.35 GB of footprint (6.8 GB resident): past the runner;
/// - with turns past this many states, 4.05 GB (5.05 GB resident).
///
/// One test at a time in one process is 3.5 GB of footprint and 6.3 GB resident, and the largest runs alone are
/// 3.4 GB (the shared store's, 17.2 million states) and 3.3 GB (`staging`'s with writers attached, 13.6 million):
/// no run is unmeasured and nothing builds up from test to test, and what resident size shows past that is
/// pages already freed. A model that makes a larger run raises the peak by as much. Turns cost time: the crate at
/// three threads took 338 s with none and 754 s with these, on a machine doing little else.
pub const LARGE: usize = 100_000;

/// The turn of the one large run a process goes on with at a time.
static LARGE_RUN: Mutex<()> = Mutex::new(());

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
type OfAction<'m, M> = Box<dyn Fn(&<M as Model>::Action) -> bool + 'm>;

/// Something that is to come, and the states it is to come after: `None` is the states the model starts in.
struct Lead<'m, M: Model> {
    property: &'static str,
    from: Option<OfState<'m, M>>,
    to: OfState<'m, M>,
}

/// A kind of action that a run is not asked about if it puts it off for ever.
struct Fair<'m, M: Model> {
    is: OfAction<'m, M>,
    /// Whether it must be taken even where it is only possible again and again, and not all the time.
    strongly: bool,
}

/// The kinds of action a [`Check`] was told of, a bit each.
type Kinds = u32;

/// A state by where it is among those visited.
type At = u32;

const NOWHERE: At = At::MAX;
type OfStep<'m, M> = Box<dyn Fn(&<M as Model>::State, &<M as Model>::Action, &<M as Model>::State) -> bool + 'm>;

/// A model and what must hold of it.
pub struct Check<'m, M: Model> {
    model: &'m M,
    always: Vec<(&'static str, OfState<'m, M>)>,
    steps: Vec<(&'static str, OfStep<'m, M>)>,
    sometimes: Vec<(&'static str, OfState<'m, M>)>,
    ends: Vec<(&'static str, OfState<'m, M>)>,
    leads: Vec<Lead<'m, M>>,
    fair: Vec<Fair<'m, M>>,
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
            leads: Vec::new(),
            fair: Vec::new(),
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

    /// `holds` is true at some time of every run from where the model starts.
    ///
    /// A run goes on for ever or ends in a state with no action, and one that ends before `holds` is true breaks
    /// this as one that goes round for ever does. Only runs that are fair to every kind of action given to
    /// [`Check::fair`] and [`Check::strongly_fair`] are asked about.
    pub fn eventually(mut self, property: &'static str, holds: impl Fn(&M::State) -> bool + 'm) -> Self {
        self.leads.push(Lead { property, from: None, to: Box::new(holds) });
        self
    }

    /// `to` is true at some time of every run that goes on from a state `from` is true of, that state included.
    pub fn leads_to(
        mut self,
        property: &'static str,
        from: impl Fn(&M::State) -> bool + 'm,
        to: impl Fn(&M::State) -> bool + 'm,
    ) -> Self {
        self.leads.push(Lead { property, from: Some(Box::new(from)), to: Box::new(to) });
        self
    }

    /// A kind of action that is not put off for ever while it stays possible: a run in which, from some time on,
    /// an action `is` is true of can be taken in every state and none ever is, is not asked about.
    ///
    /// This is what a scheduler gives a process that is ready to run. What a model with interchangeable parts
    /// calls a kind must be one that renaming the parts cannot change: any writer's move, not the first writer's.
    /// So what is asked of one process among several like it, that a writer which waits gets the lock at some
    /// time, is asked of a model that visits every state for itself, with a kind for each process: any writer's
    /// move being taken does not keep one writer from waiting for ever.
    ///
    /// A move that leaves the state as it was is a move: it counts as taken, and the kind as possible. A process
    /// that is run and gets nowhere is then a run on which nothing comes, and a round may be of one state.
    ///
    /// # Panics
    ///
    /// If more than 32 kinds are given in all.
    pub fn fair(self, is: impl Fn(&M::Action) -> bool + 'm) -> Self {
        self.fair_to(Box::new(is), false)
    }

    /// A kind of action that is not put off for ever while it is possible again and again: a run in which an
    /// action `is` is true of can be taken in state after state without end, and from some time on none is, is
    /// not asked about.
    ///
    /// It asks more of a scheduler than [`Check::fair`] does: that a process which tries for a lock that is free
    /// now and then gets it at some time, and not only one that finds it free every time.
    ///
    /// # Panics
    ///
    /// If more than 32 kinds are given in all.
    pub fn strongly_fair(self, is: impl Fn(&M::Action) -> bool + 'm) -> Self {
        self.fair_to(Box::new(is), true)
    }

    fn fair_to(mut self, is: OfAction<'m, M>, strongly: bool) -> Self {
        assert!(self.fair.len() < Kinds::BITS as usize, "a check has room for {} kinds of action", Kinds::BITS);
        self.fair.push(Fair { is, strongly });
        self
    }

    /// The kinds `action` is of.
    fn kinds(&self, action: &M::Action) -> Kinds {
        self.fair.iter().enumerate().fold(0, |kinds, (bit, fair)| kinds | (Kinds::from((fair.is)(action)) << bit))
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
        // Every move between the states visited, kept only where something is asked of the runs that go on.
        let mut moves: Option<Vec<Vec<(At, Kinds)>>> = (!self.leads.is_empty()).then(Vec::new);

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
        let mut turn: Option<MutexGuard<'static, ()>> = None;
        while next < seen.states.len() {
            if turn.is_none() && seen.states.len() >= LARGE {
                // A run that panicked in its turn ended it: the turn is had all the same.
                turn = Some(LARGE_RUN.lock().unwrap_or_else(PoisonError::into_inner));
            }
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
                let kinds = self.kinds(&action);
                let at = match seen.index.get(&to) {
                    Some(at) => *at,
                    None => {
                        if seen.states.len() == self.limit {
                            return seen.report(Finding::Unfinished { limit: self.limit });
                        }
                        let at = seen.add(to, Some((from, action)));
                        if let Some(broken) = self.arrive(&seen, at, &mut reached) {
                            return seen.report(broken);
                        }
                        at
                    }
                };
                if let Some(moves) = &mut moves {
                    moves.resize_with(moves.len().max(from + 1), Vec::new);
                    moves[from].push((at as At, kinds));
                }
            }
        }

        let unreached: Vec<&'static str> =
            self.sometimes.iter().zip(&reached).filter(|(_, hit)| !**hit).map(|((property, _), _)| *property).collect();
        if !unreached.is_empty() {
            return seen.report(Finding::Unreached { properties: unreached });
        }
        if let Some(mut moves) = moves {
            moves.resize_with(seen.states.len(), Vec::new);
            if let Some(never) = self.leads.iter().find_map(|lead| self.never(&seen, &moves, lead)) {
                return seen.report(never);
            }
        }
        seen.report(Finding::Holds)
    }

    /// A fair run on which what `lead` says is to come never does, if there is one.
    fn never(&self, seen: &Seen<'_, M>, moves: &[Vec<(At, Kinds)>], lead: &Lead<'m, M>) -> Option<Finding<M>> {
        let states = seen.states.len();
        let come = |at: At| (lead.to)(&seen.states[at as usize]);
        // Every state a run can be in after one it is asked about from, and before what is to come has: each with
        // the state it was first reached from, and the ones asked about from with themselves.
        let mut from = vec![NOWHERE; states];
        let mut region: Vec<At> = Vec::new();
        let asked: Vec<At> = match &lead.from {
            None => seen.starts.iter().map(|(at, _)| *at as At).collect(),
            Some(asked) => (0..states as At).filter(|at| asked(&seen.states[*at as usize])).collect(),
        };
        for at in asked {
            if from[at as usize] == NOWHERE && !come(at) {
                from[at as usize] = at;
                region.push(at);
            }
        }
        let mut next = 0;
        while next < region.len() {
            let at = region[next];
            next += 1;
            if moves[at as usize].is_empty() {
                // The run ends here, and it has not come.
                let trace = seen.walk(&from, at);
                return Some(Finding::Never { property: lead.property, trace, round: Vec::new() });
            }
            for &(to, _) in &moves[at as usize] {
                if from[to as usize] == NOWHERE && !come(to) {
                    from[to as usize] = at;
                    region.push(to);
                }
            }
        }
        // A run that goes on for ever within those states goes round some of them for ever. It is one to ask
        // about only if it is fair.
        let mut rounds =
            Rounds { moves, within: vec![false; states], order: vec![NOWHERE; states], low: vec![0; states] };
        let (weakly, strongly) = self.fair.iter().enumerate().fold((0, 0), |(weakly, strongly), (bit, fair)| {
            if fair.strongly { (weakly, strongly | 1 << bit) } else { (weakly | 1 << bit, strongly) }
        });
        for part in rounds.parts(&region) {
            let Some(part) = rounds.fair(part, weakly, strongly) else { continue };
            // The first of them a run comes to, and a way round from it that takes or loses each kind of action.
            let entry = *region.iter().find(|at| rounds.within[**at as usize]).expect("a part of the region");
            let way = rounds.way_round(entry, &part, weakly | strongly);
            let trace = seen.walk(&from, entry);
            let mut round = Vec::new();
            let mut now = trace.last().clone();
            for (to, kinds) in way {
                let of_kinds = |action: &M::Action| self.kinds(action) & kinds == kinds;
                let step = seen.go(&now, &seen.states[to as usize], of_kinds);
                now = step.1.clone();
                round.push(step);
            }
            return Some(Finding::Never { property: lead.property, trace, round });
        }
        None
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

    /// The move from `now` to a state `to` is visited for, by an action `of_kind` is true of.
    fn go(&self, now: &M::State, to: &M::State, of_kind: impl Fn(&M::Action) -> bool) -> (M::Action, M::State) {
        let found = self.model.actions(now).into_iter().filter(of_kind).find_map(|action| {
            let left = self.model.apply(now, &action);
            (self.model.canonical(left.clone()) == *to).then_some((action, left))
        });
        found.expect("what can happen from a state can happen from every state it is visited for")
    }

    /// A way to the state at `at`: to the state that `from` leads it back to, which is the one that leads back to
    /// itself, and then on by each state that led to the next.
    fn walk(&self, from: &[At], at: At) -> Trace<M> {
        let mut back = vec![at];
        let mut first = at;
        while from[first as usize] != first {
            first = from[first as usize];
            back.push(first);
        }
        back.pop();
        let mut trace = self.trace(first as usize);
        for to in back.into_iter().rev() {
            let step = self.go(trace.last(), &self.states[to as usize], |_| true);
            trace.steps.push(step);
        }
        trace
    }

    fn report(self, finding: Finding<M>) -> Report<M> {
        Report { states: self.states.len(), depth: self.depth.iter().copied().max().unwrap_or(0), finding }
    }
}

/// The states a run can go round for ever among some set of the states visited.
struct Rounds<'g> {
    moves: &'g [Vec<(At, Kinds)>],
    /// The states being looked among.
    within: Vec<bool>,
    order: Vec<At>,
    low: Vec<At>,
}

impl Rounds<'_> {
    /// `among`, in parts: the sets of its states that a run can go round for ever without leaving, each as large
    /// as it can be. A state no run comes back to is in none. Afterward nothing is marked as looked among.
    fn parts(&mut self, among: &[At]) -> Vec<Vec<At>> {
        for &at in among {
            self.within[at as usize] = true;
            self.order[at as usize] = NOWHERE;
        }
        let mut parts = Vec::new();
        let mut counted: At = 0;
        // The states of the part being found, and the way down to the state being looked at: each with how many
        // of its moves have been followed.
        let mut held: Vec<At> = Vec::new();
        let mut down: Vec<(At, usize)> = Vec::new();
        for &root in among {
            if self.order[root as usize] != NOWHERE {
                continue;
            }
            down.push((root, 0));
            while let Some(&(at, followed)) = down.last() {
                if followed == 0 {
                    (self.order[at as usize], self.low[at as usize]) = (counted, counted);
                    counted += 1;
                    held.push(at);
                }
                let ahead = self.moves[at as usize][followed..].iter().position(|(to, _)| self.within[*to as usize]);
                if let Some(ahead) = ahead {
                    let to = self.moves[at as usize][followed + ahead].0;
                    down.last_mut().expect("it was there").1 = followed + ahead + 1;
                    if self.order[to as usize] == NOWHERE {
                        down.push((to, 0));
                    } else {
                        // Counted and still marked: it is held, and this state can come back to it.
                        self.low[at as usize] = self.low[at as usize].min(self.order[to as usize]);
                    }
                    continue;
                }
                down.pop();
                if let Some(&(above, _)) = down.last() {
                    self.low[above as usize] = self.low[above as usize].min(self.low[at as usize]);
                }
                if self.low[at as usize] == self.order[at as usize] {
                    let first = held.iter().rposition(|held| *held == at).expect("it is held");
                    let part = held.split_off(first);
                    // A part is done with: no state found later can come back to it.
                    for &done in &part {
                        self.within[done as usize] = false;
                    }
                    let comes_back = part.len() > 1 || self.moves[at as usize].iter().any(|(to, _)| *to == at);
                    if comes_back {
                        parts.push(part);
                    }
                }
            }
        }
        parts
    }

    /// The kinds of action that can be taken from `at`, wherever they lead.
    fn can(&self, at: At) -> Kinds {
        self.moves[at as usize].iter().fold(0, |kinds, (_, of)| kinds | of)
    }

    /// States of `part` that a fair run can go round for ever: `part` itself, or a part of it. They are left
    /// marked as looked among.
    ///
    /// A run that goes round all of a part takes every move in it and is in every state of it, again and again.
    /// It is unfair to a kind it can take in every one of those states and takes in no move among them, and no
    /// run in a part of the part is any fairer. It is unfair to a kind held to more if it can take it in any of
    /// them: then a fair run stays out of the states it can take it from, and what is left is looked at again.
    fn fair(&mut self, part: Vec<At>, weakly: Kinds, strongly: Kinds) -> Option<Vec<At>> {
        for &at in &part {
            self.within[at as usize] = true;
        }
        let (mut everywhere, mut somewhere, mut taken) = (Kinds::MAX, 0, 0);
        for &at in &part {
            let can = self.can(at);
            everywhere &= can;
            somewhere |= can;
            for &(to, kinds) in &self.moves[at as usize] {
                if self.within[to as usize] {
                    taken |= kinds;
                }
            }
        }
        let put_off = somewhere & !taken & strongly;
        if everywhere & !taken & weakly == 0 && put_off == 0 {
            return Some(part);
        }
        for &at in &part {
            self.within[at as usize] = false;
        }
        if everywhere & !taken & weakly != 0 {
            return None;
        }
        let left: Vec<At> = part.into_iter().filter(|at| self.can(*at) & put_off == 0).collect();
        self.parts(&left).into_iter().find_map(|part| self.fair(part, weakly, strongly))
    }

    /// The shortest way from `at` to a state `there` is true of, among the states looked among, as the states
    /// passed through. Empty if `at` is one.
    fn way(&self, at: At, there: impl Fn(At) -> bool) -> Vec<At> {
        let mut from = std::collections::HashMap::from([(at, at)]);
        let mut ahead = std::collections::VecDeque::from([at]);
        while let Some(now) = ahead.pop_front() {
            if there(now) {
                let mut way = Vec::new();
                let mut back = now;
                while back != at {
                    way.push(back);
                    back = from[&back];
                }
                way.reverse();
                return way;
            }
            for &(to, _) in &self.moves[now as usize] {
                if self.within[to as usize] && !from.contains_key(&to) {
                    from.insert(to, now);
                    ahead.push_back(to);
                }
            }
        }
        unreachable!("every state of a part can be reached from every other")
    }

    /// A way from `entry` round `part` and back to it that shows the run fair: for each of `kinds`, it takes a
    /// move of that kind, or it is in a state that kind cannot be taken from. Each move as the state it goes to
    /// and the kind its action must be of: one at most, so asking for all of them and for any of them is one thing.
    fn way_round(&self, entry: At, part: &[At], kinds: Kinds) -> Vec<(At, Kinds)> {
        let mut round: Vec<(At, Kinds)> = Vec::new();
        let mut now = entry;
        let go = |round: &mut Vec<(At, Kinds)>, now: &mut At, there: &dyn Fn(At) -> bool| {
            for to in self.way(*now, there) {
                round.push((to, 0));
                *now = to;
            }
        };
        for kind in (0..Kinds::BITS).map(|bit| 1 << bit).filter(|kind| kinds & kind != 0) {
            let takes =
                |at: At| self.moves[at as usize].iter().any(|(to, of)| self.within[*to as usize] && of & kind != 0);
            if part.iter().any(|at| takes(*at)) {
                go(&mut round, &mut now, &takes);
                let (to, _) = *self.moves[now as usize]
                    .iter()
                    .find(|(to, of)| self.within[*to as usize] && of & kind != 0)
                    .expect("it takes one");
                round.push((to, kind));
                now = to;
            } else if part.iter().any(|at| self.can(*at) & kind != 0) {
                // It can be taken in some state here and is taken in none: the run is fair for being, again and
                // again, where it cannot be.
                go(&mut round, &mut now, &|at| self.can(at) & kind == 0);
            }
        }
        if round.is_empty() {
            let (to, _) = *self.moves[now as usize]
                .iter()
                .find(|(to, _)| self.within[*to as usize])
                .expect("a state of a part has a move within it");
            round.push((to, 0));
            now = to;
        }
        go(&mut round, &mut now, &|at| at == entry);
        round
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
    /// Every reachable state was visited, every `always` and `step` held, every `sometimes` was reached, no state
    /// was stuck, and what was to come on every fair run did.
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
    /// An `eventually` or a `leads_to` is false of a run: one that goes by `trace` and then round `round` for ever,
    /// fair to every kind of action the check was told of, or one that ends where `trace` does if `round` is
    /// empty. What was to come is true of no state after the one it was asked about from.
    Never {
        /// The property as it was named to the check.
        property: &'static str,
        /// A way to where the run goes round from, or to where it ends.
        trace: Trace<M>,
        /// Each action of one time round and the state it left. The last is the state `trace` ends in, or one
        /// that is visited for the same state as it.
        round: Vec<(M::Action, M::State)>,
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
            Finding::Never { property, trace, round } if round.is_empty() => {
                write!(f, "never comes: {property}\n{trace}  and there the run ends")
            }
            Finding::Never { property, trace, round } => {
                writeln!(f, "never comes: {property}\n{trace}  and from there, round and round:")?;
                for (action, state) in round {
                    writeln!(f, "         {action:?}  ->  {state:?}")?;
                }
                Ok(())
            }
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

    /// A dial that one hand turns for ever, among as many places as it has, and a door another hand opens once
    /// and only while the dial is at a place past `latched`. The dial goes from its first place to any other and
    /// from any other back to the first.
    struct Room {
        places: u8,
        latched: u8,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    struct Within {
        dial: u8,
        open: bool,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Hand {
        Turn(u8),
        Open,
    }

    impl Model for Room {
        type State = Within;
        type Action = Hand;

        fn initial(&self) -> Vec<Within> {
            vec![Within { dial: 0, open: false }]
        }

        fn actions(&self, room: &Within) -> Vec<Hand> {
            let mut actions: Vec<Hand> = match room.dial {
                0 => (1..self.places).map(Hand::Turn).collect(),
                _ => vec![Hand::Turn(0)],
            };
            if !room.open && room.dial >= self.latched {
                actions.push(Hand::Open);
            }
            actions
        }

        fn apply(&self, room: &Within, hand: &Hand) -> Within {
            match *hand {
                Hand::Turn(dial) => Within { dial, ..*room },
                Hand::Open => Within { open: true, ..*room },
            }
        }
    }

    /// The run a check found that never gets anywhere: that it is a way the model can go, and comes back to
    /// where its round began. The states of the round, that one first, and the actions taken in it.
    fn round<M: Model>(model: &M, report: &super::Report<M>) -> (Vec<M::State>, Vec<M::Action>)
    where
        M::Action: PartialEq,
    {
        let Finding::Never { trace, round, .. } = &report.finding else { panic!("{report}") };
        assert!(model.initial().contains(&trace.start));
        let mut now = trace.start.clone();
        for (action, left) in trace.steps.iter().chain(round) {
            assert!(model.actions(&now).contains(action), "{action:?} is no action from {now:?}");
            assert!(model.apply(&now, action) == *left);
            now = left.clone();
        }
        assert!(model.canonical(now) == model.canonical(trace.last().clone()));
        let states = std::iter::once(trace.last().clone()).chain(round.iter().map(|(_, left)| left.clone()));
        (states.collect(), round.iter().map(|(action, _)| action.clone()).collect())
    }

    const OPEN: fn(&Within) -> bool = |room| room.open;
    const OPENS: fn(&Hand) -> bool = |hand| *hand == Hand::Open;

    #[test]
    fn what_is_to_come_does_on_every_run_or_a_run_on_which_it_never_does_is_given() {
        // The door can be opened anywhere, and nothing says it is: the dial is turned for ever.
        let room = Room { places: 2, latched: 0 };
        let report = Check::new(&room).eventually("the door is opened", OPEN).run();
        let (states, actions) = round(&room, &report);
        assert!(states.iter().all(|room| !room.open) && actions.iter().all(|hand| *hand != Hand::Open));
        assert!(format!("{report}").starts_with("never comes: the door is opened"));
        // Whatever goes on does not have to be waited for: the dial leaves its first place on every run.
        Check::new(&room).eventually("the dial is turned", |room| room.dial != 0).run().assert_holds();
    }

    #[test]
    fn a_run_that_puts_off_for_ever_what_it_could_always_do_is_not_asked_about() {
        let room = Room { places: 2, latched: 0 };
        let report = Check::new(&room).fair(OPENS).eventually("the door is opened", OPEN).run();
        report.assert_holds();
        assert_eq!(report.states, 4);
    }

    /// The door can be opened only while the dial is off its first place, which it is again and again and not
    /// all the time. A hand that must act when it always could is let off; one that must act when it could
    /// again and again is not.
    #[test]
    fn what_can_be_done_only_now_and_then_is_done_only_by_a_run_held_to_more() {
        let room = Room { places: 2, latched: 1 };
        let report = Check::new(&room).fair(OPENS).eventually("the door is opened", OPEN).run();
        let (states, actions) = round(&room, &report);
        // The round shows why it is let off: it is, each time round, where the door cannot be opened.
        assert!(states.iter().any(|at| !room.actions(at).contains(&Hand::Open)));
        assert!(actions.iter().all(|hand| *hand != Hand::Open));
        Check::new(&room).strongly_fair(OPENS).eventually("the door is opened", OPEN).run().assert_holds();
    }

    /// Held to more, a run still need not open the door if it can stay where the door cannot be opened: with a
    /// third place the dial goes between two of them for ever. The round is among those two alone.
    #[test]
    fn a_run_held_to_more_may_stay_where_what_it_must_do_cannot_be_done() {
        let room = Room { places: 3, latched: 2 };
        let report = Check::new(&room).strongly_fair(OPENS).eventually("the door is opened", OPEN).run();
        let (states, _) = round(&room, &report);
        assert!(states.iter().all(|at| at.dial < 2 && !at.open), "{states:?}");
        // Unless the turn to that place is one it must make too.
        let to_the_door = |hand: &Hand| *hand == Hand::Turn(2);
        let check = Check::new(&room).strongly_fair(OPENS).strongly_fair(to_the_door);
        check.eventually("the door is opened", OPEN).run().assert_holds();
    }

    #[test]
    fn what_is_to_come_after_something_is_asked_of_every_run_from_every_state_it_is_true_of() {
        let room = Room { places: 2, latched: 0 };
        let off = |room: &Within| room.dial != 0;
        let back = |room: &Within| room.dial == 0;
        // The door can be opened on the way, once, and then there is only the dial to turn.
        Check::new(&room).leads_to("a dial turned is turned back", off, back).run().assert_holds();
        // Asked from the start it holds for nothing; asked from every state the door is open in, it does not.
        let check = || Check::new(&room).fair(OPENS);
        check()
            .eventually("the door is opened or the dial is turned", |room| room.open || off(room))
            .run()
            .assert_holds();
        let report = check().leads_to("an open door is shut", OPEN, |room| !room.open).run();
        let (states, _) = round(&room, &report);
        assert!(states.iter().all(|room| room.open));
    }

    #[test]
    fn a_run_that_ends_before_what_was_to_come_is_one_on_which_it_never_does() {
        let light = Light { throws: 3 };
        let check = || Check::new(&light).may_end(|state| state.spent == 3);
        check().eventually("it is on", |state| state.system).run().assert_holds();
        check().eventually("it has been thrown three times", |state| state.spent == 3).run().assert_holds();
        let report = check().eventually("it has been thrown four times", |state| state.spent == 4).run();
        let Finding::Never { trace, round, .. } = &report.finding else { panic!("{report}") };
        assert!(round.is_empty() && trace.steps.len() == 3 && Model::actions(&light, trace.last()).is_empty());
        assert!(format!("{report}").contains("and there the run ends"));
    }

    /// Two counters that go round, each stepped by its own hand. One state is visited for both ways round, so a
    /// round comes back to where it began with the two the other way round or the same, and every move of it is
    /// still the model's own.
    struct Wheels;

    impl Model for Wheels {
        type State = [u8; 2];
        type Action = Step;

        fn initial(&self) -> Vec<[u8; 2]> {
            vec![[1, 0]]
        }

        fn actions(&self, _: &[u8; 2]) -> Vec<Step> {
            vec![Step::First, Step::Second]
        }

        fn apply(&self, state: &[u8; 2], action: &Step) -> [u8; 2] {
            match action {
                Step::First => [(state[0] + 1) % 3, state[1]],
                Step::Second => [state[0], (state[1] + 1) % 3],
            }
        }

        fn canonical(&self, state: [u8; 2]) -> [u8; 2] {
            [state[0].min(state[1]), state[0].max(state[1])]
        }
    }

    #[test]
    fn a_round_among_states_visited_for_others_is_a_way_the_model_itself_can_go() {
        let both = |state: &[u8; 2]| *state == [2, 2];
        let report = Check::new(&Wheels).eventually("both are at two", both).run();
        assert_eq!(report.states, 6);
        let (states, _) = round(&Wheels, &report);
        assert!(states.len() > 1 && states.iter().all(|state| !both(state)));
        // A kind of action must be one that which is which cannot change: here, any step at all, which every run
        // takes. So it changes nothing.
        let fair = Check::new(&Wheels).fair(|_| true).eventually("both are at two", both).run();
        assert!(matches!(fair.finding, Finding::Never { .. }), "{fair}");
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
