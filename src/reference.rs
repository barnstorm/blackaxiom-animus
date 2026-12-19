//! ANIMUS's reference decision mechanisms (spec 9.2 utility goal selection inputs, 10.2 GOAP planning, addendum
//! A6; decision D1 (a), 2026-02-02): the reference utility evaluator and the GOAP planner the kernel plans with
//! when no host or decision provider answers the decision point. They are ANIMUS's own copy of the reference
//! algorithms ORACLE also publishes (ORACLE 16), so the kernel builds and plans without ORACLE. Replaceable at the
//! decision point; not to be extended (AGENTS.md rule 3).

use nexus::message::{req_int};
use crate::motivation::TemporalConstraint;
use nexus::{ErrorCode, NexusError, Result, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

fn bad(message: impl Into<String>) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, message)
}

// ==============================================================================
// Reference utility evaluation
// ==============================================================================

pub struct UtilityCandidate {
    pub id: String,
    pub eligible: bool,
    /// Factor name -> normalized score (default scale 1000).
    pub factors: BTreeMap<String, i64>,
    pub payload: Value,
}

#[derive(Clone, Debug, Default)]
pub struct UtilityEvaluator {
    pub weights: BTreeMap<String, i64>,
    pub min_score: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtilityRanking {
    pub ranked: Vec<(String, i64, Value)>,
    pub evaluated: u64,
    pub budget_exhausted: bool,
}

impl UtilityEvaluator {
    /// Evaluates candidates with checked `i64` arithmetic, rejecting overflow instead of panicking or
    /// wrapping (spec §3, tw 405).
    pub fn try_evaluate(&self, candidates: &[UtilityCandidate], budget: u64) -> Result<UtilityRanking> {
        let mut ranked = Vec::new();
        let mut evaluated = 0u64;
        let mut exhausted = false;
        for c in candidates {
            if evaluated >= budget {
                exhausted = true;
                break;
            }
            evaluated += 1;
            if !c.eligible {
                continue;
            }
            let mut total = 0i64;
            for (k, v) in &c.factors {
                let w = self.weights.get(k).copied().unwrap_or(1);
                let prod = v.checked_mul(w).ok_or_else(|| bad(format!("utility factor {k} arithmetic overflow")))?;
                total = total.checked_add(prod).ok_or_else(|| bad(format!("utility total arithmetic overflow on {k}")))?;
            }
            if total >= self.min_score {
                ranked.push((c.id.clone(), total, c.payload.clone()));
            }
        }
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(UtilityRanking { ranked, evaluated, budget_exhausted: exhausted })
    }

    pub fn evaluate(&self, candidates: &[UtilityCandidate], budget: u64) -> UtilityRanking {
        let mut ranked = Vec::new();
        let mut evaluated = 0u64;
        let mut exhausted = false;
        for c in candidates {
            if evaluated >= budget {
                exhausted = true;
                break;
            }
            evaluated += 1;
            if !c.eligible {
                continue;
            }
            let total: i64 = c
                .factors
                .iter()
                .map(|(k, v)| v * self.weights.get(k).copied().unwrap_or(1))
                .sum();
            if total >= self.min_score {
                ranked.push((c.id.clone(), total, c.payload.clone()));
            }
        }
        // Highest score first; stable tie-break by lowest canonical id.
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        UtilityRanking { ranked, evaluated, budget_exhausted: exhausted }
    }
}

// ==============================================================================
// Reference GOAP planning
// ==============================================================================

pub type GoapState = BTreeMap<nexus::Text, Value>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoapAction {
    pub id: String,
    pub cost: i64,
    pub preconditions: GoapState,
    pub effects: GoapState,
}

impl GoapAction {
    pub fn applicable(&self, state: &GoapState) -> bool {
        self.preconditions.iter().all(|(k, v)| state.get(k) == Some(v))
    }

    pub fn apply(&self, state: &GoapState) -> GoapState {
        let mut next = state.clone();
        for (k, v) in &self.effects {
            next.insert(k.clone(), v.clone());
        }
        next
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoapOutcome {
    Solved { plan: Vec<String>, cost: i64, expansions: u64 },
    /// Proven infeasible: open set exhausted without reaching goal (D-23).
    ProvenInfeasible { expansions: u64 },
    /// Work budget reached without proof of infeasibility (D-23).
    BudgetExhausted { expansions: u64 },
}

impl GoapOutcome {
    /// The outcome as data any host can read.
    pub fn to_value(&self) -> Value {
        match self {
            GoapOutcome::Solved { plan, cost, expansions } => Value::map([
                ("kind", "solved".into()),
                ("plan", Value::List(plan.iter().map(|s| s.as_str().into()).collect())),
                ("cost", (*cost).into()),
                ("expansions", (*expansions as i64).into()),
            ]),
            GoapOutcome::ProvenInfeasible { expansions } => Value::map([("kind", "proven_infeasible".into()), ("expansions", (*expansions as i64).into())]),
            GoapOutcome::BudgetExhausted { expansions } => Value::map([("kind", "budget_exhausted".into()), ("expansions", (*expansions as i64).into())]),
        }
    }

    /// The outcome [`GoapOutcome::to_value`] wrote (a recorded provider's answer, A12).
    pub fn from_value(v: &Value) -> Result<Self> {
        let expansions = || u64::try_from(req_int(v, "expansions")?).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "expansions must not be negative"));
        match v.get("kind").and_then(Value::as_str) {
            Some("solved") => Ok(GoapOutcome::Solved { plan: v.get("plan").and_then(Value::as_list).map(|l| l.iter().filter_map(|s| s.as_str().map(str::to_string)).collect()).unwrap_or_default(), cost: req_int(v, "cost")?, expansions: expansions()? }),
            Some("proven_infeasible") => Ok(GoapOutcome::ProvenInfeasible { expansions: expansions()? }),
            Some("budget_exhausted") => Ok(GoapOutcome::BudgetExhausted { expansions: expansions()? }),
            _ => Err(NexusError::new(ErrorCode::InvalidSchema, "a search outcome is solved, proven_infeasible or budget_exhausted")),
        }
    }
}

/// Resumable uniform-cost GOAP search job (D-14: sliced search equals unsliced search for identical total work).
///
/// The search works on numbers: each fact the goal or an action speaks of has a place, each value a number, and a state
/// is the number at each place. A fact nothing speaks of is the same in every state and decides nothing, so it has none.
/// It is given text ([`GoapSearch::new`], for a caller with actions written out) or the numbers themselves (the
/// kernel's compiled actions).
#[derive(Clone, Debug)]
pub struct GoapSearch {
    /// The actions in id order, when the search was given them in text; a path names them by their places here.
    actions: Vec<GoapAction>,
    steps: Vec<Step>,
    goal: Vec<(usize, u32)>,
    /// How many of a state's numbers are facts: with a window, the ticks spent follow them.
    places: usize,
    /// The window every path must fit, and the tick it starts at (spec 10.1; AN-06).
    window: Option<(TemporalConstraint, Tick)>,
    /// Priority queue: (cost, ticks spent, path, state)
    open: BTreeSet<(i64, Tick, Vec<u32>, Arc<[u32]>)>,
    best_g: BTreeMap<Arc<[u32]>, i64>,
    pub expansions: u64,
    finished: Option<Found>,
}

/// An action in the search's numbers: the place and value of each fact it needs and makes, what it costs and how
/// long it takes.
#[derive(Clone, Debug)]
pub(crate) struct Step {
    pub needs: Vec<(usize, u32)>,
    pub makes: Vec<(usize, u32)>,
    pub cost: i64,
    pub duration: Tick,
}

/// What a search found, its plan as the places of the actions it was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Solved { path: Vec<u32>, cost: i64, expansions: u64 },
    ProvenInfeasible { expansions: u64 },
    BudgetExhausted { expansions: u64 },
}

impl Found {
    pub(crate) fn expansions(&self) -> u64 {
        match self {
            Found::Solved { expansions, .. } | Found::ProvenInfeasible { expansions } | Found::BudgetExhausted { expansions } => *expansions,
        }
    }
}

/// The number of a fact the state does not hold.
const ABSENT: u32 = 0;

impl GoapSearch {
    pub fn new(initial: GoapState, goal: GoapState, mut actions: Vec<GoapAction>) -> Result<Self> {
        for a in &actions {
            if a.cost < 0 {
                return Err(bad(&format!("GOAP action {} has negative cost {}", a.id, a.cost)));
            }
        }
        actions.sort_by(|a, b| a.id.cmp(&b.id));
        let (mut places, mut values) = (BTreeMap::<&str, usize>::new(), BTreeMap::<&Value, u32>::new());
        let in_numbers = number(&goal, &mut places, &mut values);
        let mut steps = Vec::with_capacity(actions.len());
        for a in &actions {
            steps.push(Step { needs: number(&a.preconditions, &mut places, &mut values), makes: number(&a.effects, &mut places, &mut values), cost: a.cost, duration: 0 });
        }
        let mut start = vec![ABSENT; places.len()];
        for (fact, value) in &initial {
            if let Some(place) = places.get(fact.as_str()) {
                let next = values.len() as u32 + 1;
                start[*place] = *values.entry(value).or_insert(next);
            }
        }
        let mut search = GoapSearch::numbered(start, in_numbers, steps, None);
        search.actions = actions;
        Ok(search)
    }

    /// A search over numbers: `start` is the value number at each place (0 where the fact is not held), and `steps`
    /// are in the order equal plans are told apart by. With a `window`, a path whose steps' durations do not fit it is
    /// not taken.
    pub(crate) fn numbered(mut start: Vec<u32>, goal: Vec<(usize, u32)>, steps: Vec<Step>, window: Option<(TemporalConstraint, Tick)>) -> Self {
        let places = start.len();
        if window.is_some() {
            // The ticks spent are part of what a state is: two paths to the same facts at different times are two.
            start.extend_from_slice(&[0, 0]);
        }
        let start: Arc<[u32]> = start.into();
        let open = BTreeSet::from([(0, 0, Vec::new(), start.clone())]);
        let best_g = BTreeMap::from([(start, 0)]);
        GoapSearch { actions: Vec::new(), goal, steps, places, window, open, best_g, expansions: 0, finished: None }
    }

    /// Advances the search by at most `slice_expansions` node expansions, rejecting `i64` cost overflow
    /// instead of wrapping or panicking (spec §3, tw 405).
    pub fn try_step(&mut self, slice_expansions: u64) -> Result<GoapOutcome> {
        let found = self.run(slice_expansions, true)?;
        Ok(self.outcome(found))
    }

    /// Advances the search by at most `slice_expansions` node expansions.
    pub fn step(&mut self, slice_expansions: u64) -> GoapOutcome {
        let found = self.advance(slice_expansions);
        self.outcome(found)
    }

    /// As [`step`](Self::step), the plan as the places of the steps.
    pub(crate) fn advance(&mut self, slice_expansions: u64) -> Found {
        self.run(slice_expansions, false).expect("adding a cost refuses nothing here")
    }

    /// What was found, its plan in the ids of the actions the search was given in text.
    fn outcome(&self, found: Found) -> GoapOutcome {
        match found {
            Found::Solved { path, cost, expansions } => GoapOutcome::Solved { plan: path.iter().map(|i| self.actions[*i as usize].id.clone()).collect(), cost, expansions },
            Found::ProvenInfeasible { expansions } => GoapOutcome::ProvenInfeasible { expansions },
            Found::BudgetExhausted { expansions } => GoapOutcome::BudgetExhausted { expansions },
        }
    }

    /// The search proper. The heuristic is zero (spec 10.2: "Use a zero heuristic as the reference admissible
    /// heuristic"), so the search is uniform-cost and its plan is of minimum cost: a count of the unsatisfied goal
    /// facts overestimated the remaining cost whenever one action took several of them, and the search stopped at a
    /// costlier plan.
    fn run(&mut self, slice_expansions: u64, checked: bool) -> Result<Found> {
        if let Some(done) = &self.finished {
            return Ok(done.clone());
        }
        let holds = |facts: &[(usize, u32)], state: &[u32]| facts.iter().all(|(place, value)| state[*place] == *value);
        let mut used = 0u64;
        let mut next: Vec<u32> = Vec::new();
        while used < slice_expansions {
            let Some((g, elapsed, path, state)) = self.open.pop_first() else {
                let res = Found::ProvenInfeasible { expansions: self.expansions };
                self.finished = Some(res.clone());
                return Ok(res);
            };
            if self.best_g.get(&state).map_or(false, |&bg| g > bg) {
                continue;
            }
            self.expansions += 1;
            used += 1;
            if holds(&self.goal, &state) {
                let res = Found::Solved { path, cost: g, expansions: self.expansions };
                self.finished = Some(res.clone());
                return Ok(res);
            }
            for (i, step) in self.steps.iter().enumerate() {
                if !holds(&step.needs, &state) {
                    continue;
                }
                let mut next_elapsed = elapsed;
                if let Some((window, start)) = &self.window {
                    next_elapsed = elapsed.saturating_add(step.duration);
                    if !window.feasible(*start, next_elapsed) {
                        continue;
                    }
                }
                next.clear();
                next.extend_from_slice(&state);
                for (place, value) in &step.makes {
                    next[*place] = *value;
                }
                if self.window.is_some() {
                    next[self.places] = next_elapsed as u32;
                    next[self.places + 1] = ((next_elapsed as u64) >> 32) as u32;
                }
                let ng = if checked {
                    g.checked_add(step.cost).ok_or_else(|| bad(format!("GOAP cost arithmetic overflow on action {}", self.actions.get(i).map_or("", |a| a.id.as_str()))))?
                } else {
                    g + step.cost
                };
                if self.best_g.get(&next[..]).map_or(true, |&bg| ng < bg) {
                    let next: Arc<[u32]> = Arc::from(&next[..]);
                    self.best_g.insert(next.clone(), ng);
                    let mut np = Vec::with_capacity(path.len() + 1);
                    np.extend_from_slice(&path);
                    np.push(i as u32);
                    self.open.insert((ng, next_elapsed, np, next));
                }
            }
        }
        Ok(Found::BudgetExhausted { expansions: self.expansions })
    }
}

/// The place and value number of each of `facts`, given out as they are first met.
fn number<'a>(facts: &'a GoapState, places: &mut BTreeMap<&'a str, usize>, values: &mut BTreeMap<&'a Value, u32>) -> Vec<(usize, u32)> {
    facts
        .iter()
        .map(|(fact, value)| {
            let (place, next) = (places.len(), values.len() as u32 + 1);
            (*places.entry(fact).or_insert(place), *values.entry(value).or_insert(next))
        })
        .collect()
}

/// Direct one-shot GOAP planning helper (D-03).
pub fn plan_goap(initial: GoapState, goal: GoapState, actions: Vec<GoapAction>, max_expansions: u64) -> Result<GoapOutcome> {
    let mut s = GoapSearch::new(initial, goal, actions)?;
    Ok(s.step(max_expansions))
}

