//! ANIMUS's reference decision mechanisms (spec 9.2 utility goal selection inputs, 10.2 GOAP planning, addendum
//! A6; decision D1 (a), 2026-02-02): the reference utility evaluator and the GOAP planner the kernel plans with
//! when no host or decision provider answers the decision point. They are ANIMUS's own copy of the reference
//! algorithms ORACLE also publishes (ORACLE 16), so the kernel builds and plans without ORACLE. Replaceable at the
//! decision point; not to be extended (AGENTS.md rule 3).

use nexus::message::{req_int};
use nexus::{ErrorCode, NexusError, Result, Value};
use std::collections::{BTreeMap, BTreeSet};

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

pub type GoapState = BTreeMap<String, Value>;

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

/// Resumable A* GOAP search job (D-14: sliced search equals unsliced search for identical total work).
#[derive(Clone, Debug)]
pub struct GoapSearch {
    actions: Vec<GoapAction>,
    goal: GoapState,
    /// Priority queue: (f_cost, g_cost, path, state)
    open: BTreeSet<(i64, i64, Vec<String>, GoapState)>,
    best_g: BTreeMap<GoapState, i64>,
    pub expansions: u64,
    finished: Option<GoapOutcome>,
}

impl GoapSearch {
    pub fn new(initial: GoapState, goal: GoapState, mut actions: Vec<GoapAction>) -> Result<Self> {
        for a in &actions {
            if a.cost < 0 {
                return Err(bad(&format!("GOAP action {} has negative cost {}", a.id, a.cost)));
            }
        }
        actions.sort_by(|a, b| a.id.cmp(&b.id));
        let h = heuristic(&initial, &goal);
        let mut open = BTreeSet::new();
        open.insert((h, 0, Vec::new(), initial.clone()));
        let mut best_g = BTreeMap::new();
        best_g.insert(initial, 0);
        Ok(GoapSearch { actions, goal, open, best_g, expansions: 0, finished: None })
    }

    /// Advances the search by at most `slice_expansions` node expansions, rejecting `i64` cost overflow
    /// instead of wrapping or panicking (spec §3, tw 405).
    pub fn try_step(&mut self, slice_expansions: u64) -> Result<GoapOutcome> {
        if let Some(done) = &self.finished {
            return Ok(done.clone());
        }
        let mut used = 0u64;
        while used < slice_expansions {
            let Some((_, g, path, state)) = self.open.pop_first() else {
                let res = GoapOutcome::ProvenInfeasible { expansions: self.expansions };
                self.finished = Some(res.clone());
                return Ok(res);
            };
            if self.best_g.get(&state).map_or(false, |&bg| g > bg) {
                continue;
            }
            self.expansions += 1;
            used += 1;
            if self.goal.iter().all(|(k, v)| state.get(k) == Some(v)) {
                let res = GoapOutcome::Solved { plan: path, cost: g, expansions: self.expansions };
                self.finished = Some(res.clone());
                return Ok(res);
            }
            for act in &self.actions {
                if !act.applicable(&state) {
                    continue;
                }
                let next = act.apply(&state);
                let ng = g.checked_add(act.cost).ok_or_else(|| bad(format!("GOAP cost arithmetic overflow on action {}", act.id)))?;
                if self.best_g.get(&next).map_or(true, |&bg| ng < bg) {
                    self.best_g.insert(next.clone(), ng);
                    let mut np = path.clone();
                    np.push(act.id.clone());
                    let h = heuristic(&next, &self.goal);
                    let f = ng.checked_add(h).ok_or_else(|| bad(format!("GOAP f-cost arithmetic overflow on action {}", act.id)))?;
                    self.open.insert((f, ng, np, next));
                }
            }
        }
        Ok(GoapOutcome::BudgetExhausted { expansions: self.expansions })
    }

    /// Advances the search by at most `slice_expansions` node expansions.
    pub fn step(&mut self, slice_expansions: u64) -> GoapOutcome {
        if let Some(done) = &self.finished {
            return done.clone();
        }
        let mut used = 0u64;
        while used < slice_expansions {
            let Some((_, g, path, state)) = self.open.pop_first() else {
                let res = GoapOutcome::ProvenInfeasible { expansions: self.expansions };
                self.finished = Some(res.clone());
                return res;
            };
            if self.best_g.get(&state).map_or(false, |&bg| g > bg) {
                continue;
            }
            self.expansions += 1;
            used += 1;
            if self.goal.iter().all(|(k, v)| state.get(k) == Some(v)) {
                let res = GoapOutcome::Solved { plan: path, cost: g, expansions: self.expansions };
                self.finished = Some(res.clone());
                return res;
            }
            for act in &self.actions {
                if !act.applicable(&state) {
                    continue;
                }
                let next = act.apply(&state);
                let ng = g + act.cost;
                if self.best_g.get(&next).map_or(true, |&bg| ng < bg) {
                    self.best_g.insert(next.clone(), ng);
                    let mut np = path.clone();
                    np.push(act.id.clone());
                    let f = ng + heuristic(&next, &self.goal);
                    self.open.insert((f, ng, np, next));
                }
            }
        }
        GoapOutcome::BudgetExhausted { expansions: self.expansions }
    }
}

/// The zero heuristic: the reference admissible heuristic (spec 10.2: "Use a zero heuristic as the reference
/// admissible heuristic"). The search is then uniform-cost by action cost and the plan it returns is minimum-cost;
/// a count of the unsatisfied goal facts overestimated the remaining cost whenever one action took several of
/// them, and the search stopped at a costlier plan.
fn heuristic(_state: &GoapState, _goal: &GoapState) -> i64 {
    0
}

/// Direct one-shot GOAP planning helper (D-03).
pub fn plan_goap(initial: GoapState, goal: GoapState, actions: Vec<GoapAction>, max_expansions: u64) -> Result<GoapOutcome> {
    let mut s = GoapSearch::new(initial, goal, actions)?;
    Ok(s.step(max_expansions))
}

