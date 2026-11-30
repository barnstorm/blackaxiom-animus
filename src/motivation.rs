//! Motivation model, need updates, utility goal selection, and GOAP plan maintenance (spec 9, 10, V-006, V-007).

use crate::beliefs::BeliefStore;
use crate::types::AgentRecord;
use nexus::{Result, Tick};
use oracle::algorithms::{plan_goap, GoapAction, GoapOutcome, GoapState};
use std::collections::BTreeSet;

/// Linear need update rule with threshold-crossing calculation (spec 9.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedRule {
    pub need: String,
    /// Delta per tick (positive increases need urgency, clamped to 0..=1000).
    pub rate_per_tick: i64,
    pub threshold: i64,
}

impl NeedRule {
    pub fn apply(&self, agent: &mut AgentRecord, elapsed_ticks: Tick) {
        if elapsed_ticks <= 0 {
            return;
        }
        let cur = agent.needs.get(&self.need).copied().unwrap_or(0);
        let next = cur.saturating_add(self.rate_per_tick.saturating_mul(elapsed_ticks)).clamp(0, 1000);
        agent.needs.insert(self.need.clone(), next);
    }

    /// Calculates the next tick at which `need` will cross `threshold` (spec 9.1).
    pub fn next_threshold_tick(&self, current_value: i64, now: Tick) -> Option<Tick> {
        if self.rate_per_tick <= 0 || current_value >= self.threshold {
            return None;
        }
        let gap = self.threshold - current_value;
        let ticks = (gap + self.rate_per_tick - 1) / self.rate_per_tick;
        Some(now + ticks)
    }
}

/// Goal definition with utility terms, hysteresis, and desired symbolic state (spec 9.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalDef {
    pub id: String,
    pub priority_class: i64,
    pub urgency: i64,
    pub preference: i64,
    pub obligation: i64,
    pub expected_benefit: i64,
    pub estimated_cost: i64,
    pub risk: i64,
    pub desired_state: GoapState,
    pub min_commitment_ticks: Tick,
    pub interruptible: bool,
    /// Optional need threshold `(need_name, min_value)` required for eligibility.
    pub need_trigger: Option<(String, i64)>,
}

impl GoalDef {
    /// Reference utility formula (spec 9.2):
    /// `utility = urgency + preference + obligation + expected_benefit - estimated_cost - risk`, clamped to `-10000..=10000`.
    pub fn utility(&self, agent: &AgentRecord) -> i64 {
        let need_bonus = self
            .need_trigger
            .as_ref()
            .map_or(0, |(n, _)| agent.needs.get(n).copied().unwrap_or(0));
        let raw = self.urgency + need_bonus + self.preference + self.obligation + self.expected_benefit - self.estimated_cost - self.risk;
        raw.clamp(-10_000, 10_000)
    }

    pub fn eligible(&self, agent: &AgentRecord) -> bool {
        match &self.need_trigger {
            None => true,
            Some((need, min_val)) => agent.needs.get(need).copied().unwrap_or(0) >= *min_val,
        }
    }
}

/// Selects the highest-priority eligible goal, applying hysteresis and minimum commitment duration (spec 9.2).
pub fn select_goal<'a>(agent: &AgentRecord, goals: &'a [GoalDef], tick: Tick, hysteresis: i64) -> Option<&'a GoalDef> {
    let eligible: Vec<&GoalDef> = goals.iter().filter(|g| g.eligible(agent)).collect();
    if eligible.is_empty() {
        return None;
    }
    let current = agent.current_goal.as_deref().and_then(|cid| eligible.iter().copied().find(|g| g.id == cid));
    let mut best = eligible[0];
    for g in &eligible[1..] {
        let better = (g.priority_class, g.utility(agent), &best.id) > (best.priority_class, best.utility(agent), &g.id);
        if better {
            best = g;
        }
    }
    if let Some(cur) = current {
        if cur.id != best.id && best.priority_class <= cur.priority_class {
            let committed = tick - agent.goal_since_tick < cur.min_commitment_ticks;
            let within_hysteresis = best.utility(agent) < cur.utility(agent) + hysteresis;
            if committed || within_hysteresis {
                return Some(cur);
            }
        }
    }
    Some(best)
}

/// Agent action definition separating epistemic preconditions from authoritative execution (spec 10.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentActionDef {
    pub id: String,
    pub preconditions: GoapState,
    pub predicted_effects: GoapState,
    pub cost: i64,
    pub duration_ticks: Tick,
    pub required_capabilities: BTreeSet<String>,
    pub required_reservations: Vec<String>,
    pub interruptible: bool,
}

impl AgentActionDef {
    pub fn to_goap(&self) -> GoapAction {
        GoapAction {
            id: self.id.clone(),
            cost: self.cost,
            preconditions: self.preconditions.clone(),
            effects: self.predicted_effects.clone(),
        }
    }
}

/// Active plan with tracked dependency facts for incremental validation and replanning (spec 10.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePlan {
    pub goal_id: String,
    pub steps: Vec<String>,
    pub next_step: usize,
    pub cost: i64,
    pub dependencies: BTreeSet<String>,
    pub valid: bool,
}

impl ActivePlan {
    /// Marks the plan invalid if any tracked dependency fact changed (spec 10.3).
    pub fn notify_fact_changed(&mut self, fact_key: &str) {
        if self.dependencies.contains(fact_key) {
            self.valid = false;
        }
    }

    pub fn current_action(&self) -> Option<&str> {
        self.steps.get(self.next_step).map(String::as_str)
    }

    pub fn advance(&mut self) {
        if self.next_step < self.steps.len() {
            self.next_step += 1;
        }
    }

    pub fn is_complete(&self) -> bool {
        self.next_step >= self.steps.len()
    }

    pub fn to_value(&self) -> nexus::Value {
        nexus::Value::map([
            ("goal_id", self.goal_id.as_str().into()),
            ("steps", nexus::Value::List(self.steps.iter().map(|s| s.as_str().into()).collect())),
            ("next_step", (self.next_step as i64).into()),
            ("cost", self.cost.into()),
            ("dependencies", nexus::Value::List(self.dependencies.iter().map(|s| s.as_str().into()).collect())),
            ("valid", self.valid.into()),
        ])
    }

    pub fn from_value(v: &nexus::Value) -> Option<Self> {
        let goal_id = v.get("goal_id")?.as_str()?.to_string();
        let steps = v
            .get("steps")?
            .as_list()?
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect();
        let next_step = v.get("next_step").and_then(nexus::Value::as_int).unwrap_or(0).max(0) as usize;
        let cost = v.get("cost").and_then(nexus::Value::as_int).unwrap_or(0);
        let dependencies = v
            .get("dependencies")
            .and_then(nexus::Value::as_list)
            .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let valid = v.get("valid").and_then(nexus::Value::as_bool).unwrap_or(true);
        Some(ActivePlan { goal_id, steps, next_step, cost, dependencies, valid })
    }
}

/// Validates a concurrent action dependency graph for cycles before dispatch (spec 10.3).
/// Each edge `(before, after)` means `before` must complete before `after`. Returns topological order.
pub fn validate_action_dag(nodes: &[String], edges: &[(String, String)]) -> Result<Vec<String>> {
    let mut deps: std::collections::BTreeMap<String, BTreeSet<String>> = nodes
        .iter()
        .map(|n| (n.clone(), BTreeSet::new()))
        .collect();
    for (before, after) in edges {
        deps.entry(before.clone()).or_default();
        deps.entry(after.clone()).or_default().insert(before.clone());
    }
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut order = Vec::with_capacity(deps.len());
    while done.len() < deps.len() {
        let ready: Vec<String> = deps
            .iter()
            .filter(|(n, ds)| !done.contains(*n) && ds.iter().all(|d| done.contains(d)))
            .map(|(n, _)| n.clone())
            .collect();
        if ready.is_empty() {
            return Err(nexus::NexusError::new(
                nexus::ErrorCode::InvalidSchema,
                "concurrent action dependency graph contains a cycle",
            ));
        }
        let next = ready[0].clone();
        done.insert(next.clone());
        order.push(next);
    }
    Ok(order)
}

/// Plans a minimum-cost action sequence from the agent's **belief snapshot** (never live hidden world state; V-005, V-006, V-007).
pub fn plan_for_agent(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal: &GoalDef,
    actions: &[AgentActionDef],
    max_expansions: u64,
) -> Result<std::result::Result<ActivePlan, GoapOutcome>> {
    let mut initial = beliefs.to_symbolic_state();
    if let Some(loc) = &agent.location {
        initial.insert("agent.location".into(), loc.as_str().into());
    }
    let eligible_actions: Vec<GoapAction> = actions
        .iter()
        .filter(|a| a.required_capabilities.iter().all(|c| agent.capabilities.contains(c)))
        .map(AgentActionDef::to_goap)
        .collect();
    let outcome = plan_goap(initial, goal.desired_state.clone(), eligible_actions, max_expansions)?;
    match outcome {
        GoapOutcome::Solved { plan, cost, .. } => {
            let mut deps = BTreeSet::new();
            for step in &plan {
                if let Some(def) = actions.iter().find(|a| &a.id == step) {
                    deps.extend(def.preconditions.keys().cloned());
                }
            }
            Ok(Ok(ActivePlan { goal_id: goal.id.clone(), steps: plan, next_step: 0, cost, dependencies: deps, valid: true }))
        }
        other => Ok(Err(other)),
    }
}
