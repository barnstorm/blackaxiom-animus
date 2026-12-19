//! Motivation model, need updates, utility goal selection, and GOAP plan maintenance (spec 9, 10, V-006, V-007).

use crate::beliefs::BeliefStore;
use crate::types::AgentRecord;
use nexus::{Result, Tick, Value};
use crate::reference::{GoapAction, GoapOutcome, GoapState};
use std::collections::{BTreeMap, BTreeSet};

/// Linear need update rule with threshold-crossing calculation (spec 9.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedRule {
    pub need: String,
    /// Delta per tick (positive increases need urgency, clamped to 0..=1000).
    pub rate_per_tick: i64,
    pub threshold: i64,
}

impl NeedRule {
    /// Applies this need rule using checked arithmetic, rejecting overflow instead of wrapping or
    /// silently saturating before clamping to the bounded `0..=1000` range (spec §3, §9.1; tw 405).
    pub fn try_apply(&self, agent: &mut AgentRecord, elapsed_ticks: Tick) -> Result<()> {
        if elapsed_ticks <= 0 {
            return Ok(());
        }
        let cur = agent.needs.get(&self.need).copied().unwrap_or(0);
        let delta = self
            .rate_per_tick
            .checked_mul(elapsed_ticks)
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "need update delta arithmetic overflow"))?;
        let next = cur
            .checked_add(delta)
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "need update sum arithmetic overflow"))?
            .clamp(0, 1000);
        agent.needs.insert(self.need.clone(), next);
        Ok(())
    }

    pub fn apply(&self, agent: &mut AgentRecord, elapsed_ticks: Tick) {
        let _ = self.try_apply(agent, elapsed_ticks);
    }

    /// Calculates the next tick at which `need` will cross `threshold` with checked arithmetic, rejecting
    /// overflow (spec §3, §9.1; tw 405).
    pub fn try_next_threshold_tick(&self, current_value: i64, now: Tick) -> Result<Option<Tick>> {
        if self.rate_per_tick <= 0 || current_value >= self.threshold {
            return Ok(None);
        }
        let gap = self
            .threshold
            .checked_sub(current_value)
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "need threshold gap arithmetic overflow"))?;
        let numerator = gap
            .checked_add(self.rate_per_tick - 1)
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "need threshold ticks arithmetic overflow"))?;
        let ticks = numerator / self.rate_per_tick;
        let target = now
            .checked_add(ticks)
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "need threshold tick arithmetic overflow"))?;
        Ok(Some(target))
    }

    /// Calculates the next tick at which `need` will cross `threshold` (spec 9.1).
    pub fn next_threshold_tick(&self, current_value: i64, now: Tick) -> Option<Tick> {
        self.try_next_threshold_tick(current_value, now).ok().flatten()
    }
}

/// Bounded retry policy for goals and actions (ANIMUS §9.2, §10.1; tw 407, tw 408).
/// Specifies a structural retry limit and cooldown backoff in logical ticks (no expression language).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Maximum consecutive failures before retries are exhausted (0 allows no retries after the first failure).
    pub max_retries: u32,
    /// Minimum ticks to wait before retrying after a failure.
    pub backoff_ticks: Tick,
}

impl RetryPolicy {
    pub fn to_value(&self) -> Value {
        Value::map([("max_retries", (self.max_retries as i64).into()), ("backoff_ticks", self.backoff_ticks.into())])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let max_retries = v
            .get("max_retries")
            .and_then(Value::as_int)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "retry_policy.max_retries must be a non-negative integer"))?;
        let backoff_ticks = v
            .get("backoff_ticks")
            .and_then(Value::as_int)
            .filter(|&n| n >= 0)
            .ok_or_else(|| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, "retry_policy.backoff_ticks must be a non-negative integer"))?;
        Ok(RetryPolicy { max_retries, backoff_ticks })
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
    /// Eligibility predicate over the agent's beliefs (spec 9.2): every `subject.predicate` key must be believed with
    /// exactly this value. An unknown belief does not satisfy it.
    pub eligibility: GoapState,
    /// Weighted utility inputs computed from the agent's state (spec 9.2: utility from normalized inputs, using the
    /// agent's beliefs and preferences). Added to the fixed terms above.
    pub terms: Vec<UtilityTerm>,
}

/// Where a utility input comes from. Inputs are fixed-point on the 0..=1000 scale used for needs and confidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UtilityInput {
    /// The agent's level of a need.
    Need(String),
    /// The agent's declared preference.
    Preference(String),
    /// A believed integer value, as `subject.predicate`. An unknown or non-integer belief contributes nothing and
    /// is reported as unknown.
    Belief(String),
}

/// One weighted utility term: `contribution = weight * input / 1000`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtilityTerm {
    pub input: UtilityInput,
    pub weight: i64,
}

impl UtilityInput {
    pub fn label(&self) -> String {
        match self {
            UtilityInput::Need(n) => format!("need:{n}"),
            UtilityInput::Preference(n) => format!("preference:{n}"),
            UtilityInput::Belief(k) => format!("belief:{k}"),
        }
    }

    fn read(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> Option<i64> {
        match self {
            UtilityInput::Need(n) => Some(agent.needs.get(n).copied().unwrap_or(0)),
            UtilityInput::Preference(n) => Some(agent.preferences.get(n).copied().unwrap_or(0)),
            UtilityInput::Belief(k) => {
                let (subject, predicate) = k.rsplit_once('.')?;
                beliefs.key_of(subject, predicate).and_then(|key| beliefs.row(key)).and_then(|row| row.value.as_int())
            }
        }
    }
}

/// One goal's evaluated utility with each contributing term, for decision traces (spec 19, A12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtilityBreakdown {
    pub goal_id: String,
    pub eligible: bool,
    pub utility: i64,
    /// `(term label, contribution)`; a term whose input is unknown is listed with `None`.
    pub terms: Vec<(String, Option<i64>)>,
    /// Every belief the evaluation relied on (eligibility and belief terms), cited with its evidence, so a host
    /// can say which belief moved the actor and where it came from.
    pub beliefs: Vec<Value>,
}

impl UtilityBreakdown {
    /// The breakdown as a snapshot writes it: each term as `[label, contribution]`, the contribution `null` when its
    /// input was unknown.
    pub fn to_value(&self) -> Value {
        Value::map([
            ("goal_id", self.goal_id.as_str().into()),
            ("eligible", self.eligible.into()),
            ("utility", self.utility.into()),
            ("terms", Value::List(self.terms.iter().map(|(label, c)| Value::List(vec![label.as_str().into(), c.map_or(Value::Null, Value::from)])).collect())),
            ("beliefs", Value::List(self.beliefs.clone())),
        ])
    }

    /// Reads a breakdown written by [`UtilityBreakdown::to_value`].
    pub fn from_value(v: &Value) -> Result<Self> {
        let bad = |what: &str| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, format!("a goal choice's {what} does not read"));
        let terms = v
            .get("terms")
            .and_then(Value::as_list)
            .ok_or_else(|| bad("terms"))?
            .iter()
            .map(|t| match t.as_list() {
                Some([label, c]) => Ok((label.as_str().ok_or_else(|| bad("term label"))?.to_string(), match c {
                    Value::Null => None,
                    c => Some(c.as_int().ok_or_else(|| bad("term contribution"))?),
                })),
                _ => Err(bad("term")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(UtilityBreakdown {
            goal_id: v.get("goal_id").and_then(Value::as_str).ok_or_else(|| bad("goal"))?.to_string(),
            eligible: v.get("eligible").and_then(Value::as_bool).ok_or_else(|| bad("eligibility"))?,
            utility: v.get("utility").and_then(Value::as_int).ok_or_else(|| bad("utility"))?,
            terms,
            beliefs: v.get("beliefs").and_then(Value::as_list).ok_or_else(|| bad("beliefs"))?.to_vec(),
        })
    }
}

impl GoalDef {
    /// Reference utility formula (spec 9.2):
    /// `utility = urgency + preference + obligation + expected_benefit - estimated_cost - risk + need trigger level
    /// + sum(weight * input / 1000)`, clamped to `-10000..=10000`.
    pub fn utility(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> i64 {
        self.breakdown(agent, beliefs).utility
    }

    pub fn eligible(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> bool {
        let need_ok = match &self.need_trigger {
            None => true,
            Some((need, min_val)) => agent.needs.get(need).copied().unwrap_or(0) >= *min_val,
        };
        need_ok && predicate_met(&self.eligibility, beliefs)
    }

    /// The utility and every term that produced it, using checked `i64` arithmetic and rejecting
    /// overflow (spec §3, §9.2; tw 405).
    pub fn try_breakdown(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> Result<UtilityBreakdown> {
        let ov = |what: &str| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, format!("goal utility {what} arithmetic overflow"));
        let neg_cost = self.estimated_cost.checked_neg().ok_or_else(|| ov("estimated_cost"))?;
        let neg_risk = self.risk.checked_neg().ok_or_else(|| ov("risk"))?;
        let mut terms: Vec<(String, Option<i64>)> = vec![
            ("urgency".into(), Some(self.urgency)),
            ("preference".into(), Some(self.preference)),
            ("obligation".into(), Some(self.obligation)),
            ("expected_benefit".into(), Some(self.expected_benefit)),
            ("estimated_cost".into(), Some(neg_cost)),
            ("risk".into(), Some(neg_risk)),
        ];
        if let Some((n, _)) = &self.need_trigger {
            terms.push((format!("need_trigger:{n}"), Some(agent.needs.get(n).copied().unwrap_or(0))));
        }
        for t in &self.terms {
            let c = match t.input.read(agent, beliefs) {
                Some(v) => Some(t.weight.checked_mul(v).ok_or_else(|| ov(&t.input.label()))? / 1000),
                None => None,
            };
            terms.push((t.input.label(), c));
        }
        let mut raw = 0i64;
        for (label, c) in &terms {
            if let Some(val) = c {
                raw = raw.checked_add(*val).ok_or_else(|| ov(label))?;
            }
        }
        let mut keys: Vec<&str> = self.eligibility.keys().map(|k| k.as_str()).collect();
        keys.extend(self.terms.iter().filter_map(|t| match &t.input {
            UtilityInput::Belief(k) => Some(k.as_str()),
            _ => None,
        }));
        keys.sort_unstable();
        keys.dedup();
        let cited = keys.into_iter().map(|k| beliefs.cite(k)).collect();
        Ok(UtilityBreakdown { goal_id: self.id.clone(), eligible: self.eligible(agent, beliefs), utility: raw.clamp(-10_000, 10_000), terms, beliefs: cited })
    }

    /// The utility and every term that produced it.
    pub fn breakdown(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> UtilityBreakdown {
        let mut terms: Vec<(String, Option<i64>)> = vec![
            ("urgency".into(), Some(self.urgency)),
            ("preference".into(), Some(self.preference)),
            ("obligation".into(), Some(self.obligation)),
            ("expected_benefit".into(), Some(self.expected_benefit)),
            ("estimated_cost".into(), Some(-self.estimated_cost)),
            ("risk".into(), Some(-self.risk)),
        ];
        if let Some((n, _)) = &self.need_trigger {
            terms.push((format!("need_trigger:{n}"), Some(agent.needs.get(n).copied().unwrap_or(0))));
        }
        for t in &self.terms {
            let c = t.input.read(agent, beliefs).map(|v| t.weight.saturating_mul(v) / 1000);
            terms.push((t.input.label(), c));
        }
        let raw = terms.iter().filter_map(|(_, c)| *c).fold(0i64, |a, c| a.saturating_add(c));
        let mut keys: Vec<&str> = self.eligibility.keys().map(|k| k.as_str()).collect();
        keys.extend(self.terms.iter().filter_map(|t| match &t.input {
            UtilityInput::Belief(k) => Some(k.as_str()),
            _ => None,
        }));
        keys.sort_unstable();
        keys.dedup();
        let cited = keys.into_iter().map(|k| beliefs.cite(k)).collect();
        UtilityBreakdown { goal_id: self.id.clone(), eligible: self.eligible(agent, beliefs), utility: raw.clamp(-10_000, 10_000), terms, beliefs: cited }
    }
}

impl GoalDef {
    /// The goal's completion predicate (spec 9.2): the subject believes every fact of its desired state, with the value
    /// it names. A goal with no desired state is met at once (the planner finds it already met).
    pub fn met(&self, beliefs: &BeliefStore) -> bool {
        predicate_met(&self.desired_state, beliefs)
    }
}

/// The goal that holds `agent` against every other (spec 9.2: a goal's interruption policy; "An uninterruptible
/// operation must finish or reach a declared safe boundary before the next conflicting action begins"; ORACLE 13: "An
/// emergency priority shall not override an uninterruptible transaction"): its current goal, when that goal is not
/// interruptible and has not reached its boundary. The boundary is the first of: the goal is met (its completion
/// predicate), it is no longer eligible, it is no longer among `goals` (the subject's profile, less what the world
/// ended), or it failed (`agent.failed_goal`: its plan stage proved that no plan reaches it). An interruptible goal
/// holds nobody; a goal of a higher priority class or a higher utility does not replace a held one.
/// Evaluates a predicate map against `beliefs`: every key must be believed with the exact value (spec §9.2).
pub fn predicate_met(predicate: &GoapState, beliefs: &BeliefStore) -> bool {
    predicate.iter().all(|(k, want)| k.rsplit_once('.').map_or(false, |(s, p)| beliefs.holds(s, p, want)))
}

/// Variant of `held_goal` that checks an optional separate `completion_predicate` instead of `desired_state`
/// (spec §9.2, tw 408).
pub fn held_goal_with_completion<'a>(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goals: &'a [GoalDef],
    completion_predicates: &BTreeMap<String, GoapState>,
) -> Option<&'a GoalDef> {
    let current = agent.current_goal.as_deref()?;
    let goal = goals.iter().find(|g| g.id == current)?;
    let completed = match completion_predicates.get(&goal.id) {
        Some(pred) if !pred.is_empty() => predicate_met(pred, beliefs),
        _ => goal.met(beliefs),
    };
    let reached = goal.interruptible || agent.failed_goal.as_deref() == Some(current) || !goal.eligible(agent, beliefs) || completed;
    (!reached).then_some(goal)
}

pub fn held_goal<'a>(agent: &AgentRecord, beliefs: &BeliefStore, goals: &'a [GoalDef]) -> Option<&'a GoalDef> {
    let current = agent.current_goal.as_deref()?;
    let goal = goals.iter().find(|g| g.id == current)?;
    let reached = goal.interruptible || agent.failed_goal.as_deref() == Some(current) || !goal.eligible(agent, beliefs) || goal.met(beliefs);
    (!reached).then_some(goal)
}

/// Selects the goal (spec 9.2): the goal that holds the agent ([`held_goal`]), and otherwise
/// [`select_goal_by_score`].
pub fn select_goal<'a>(agent: &AgentRecord, beliefs: &BeliefStore, goals: &'a [GoalDef], tick: Tick, hysteresis: i64) -> Option<&'a GoalDef> {
    held_goal(agent, beliefs, goals).or_else(|| select_goal_by_score(agent, beliefs, goals, tick, hysteresis))
}

/// Selects the highest-priority eligible goal, applying hysteresis and minimum commitment duration (spec 9.2), with no
/// regard to the current goal's interruption policy: what a held goal holds off.
pub fn select_goal_by_score<'a>(agent: &AgentRecord, beliefs: &BeliefStore, goals: &'a [GoalDef], tick: Tick, hysteresis: i64) -> Option<&'a GoalDef> {
    let eligible: Vec<&GoalDef> = goals.iter().filter(|g| g.eligible(agent, beliefs)).collect();
    if eligible.is_empty() {
        return None;
    }
    let current = agent.current_goal.as_deref().and_then(|cid| eligible.iter().copied().find(|g| g.id == cid));
    let mut best = eligible[0];
    for g in &eligible[1..] {
        let better = (g.priority_class, g.utility(agent, beliefs), &best.id) > (best.priority_class, best.utility(agent, beliefs), &g.id);
        if better {
            best = g;
        }
    }
    if let Some(cur) = current {
        if cur.id != best.id && best.priority_class <= cur.priority_class {
            let committed = tick - agent.goal_since_tick < cur.min_commitment_ticks;
            let within_hysteresis = best.utility(agent, beliefs) < cur.utility(agent, beliefs) + hysteresis;
            if committed || within_hysteresis {
                return Some(cur);
            }
        }
    }
    Some(best)
}

/// Which goals and actions an agent uses (spec A6.1: each archetype resolves to a profile; per-agent overrides).
/// An empty list means every registered goal or action.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ArchetypeProfile {
    pub id: String,
    pub goals: Vec<String>,
    pub actions: Vec<String>,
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
    /// Typed parameters grounded from the agent's beliefs (spec 10.1, 10.2). Empty for an action with no target.
    pub parameters: Vec<ActionParam>,
}

/// An action parameter. Its candidates are the subjects for which the agent believes `believed` holds (any known
/// value, or exactly `equals`), in canonical order. Preconditions and predicted effects name the bound value as
/// `{name}` in fact keys and in text values. Grounding reads beliefs only; the world validates at execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionParam {
    pub name: String,
    pub believed: String,
    pub equals: Option<Value>,
    /// Ranks the candidates by the agent's belief in `{candidate}.<rank_by>`, highest first; candidates without a
    /// numeric belief come last, in canonical order. Planning prefers the first of equally good bindings.
    pub rank_by: Option<String>,
    /// More that the agent must believe of a candidate, as `(predicate, value)`: an opportunity that `offers` a
    /// certain action, `at` a certain place. The text value `$location` stands for where the agent is.
    pub also: Vec<(String, Value)>,
}

/// Upper bound on the groundings of one action for one decision (spec 10.2: bounded candidate sets).
pub const MAX_GROUNDINGS_PER_ACTION: usize = 64;

/// Cost scale used while planning so ranked candidates can break ties (greater than the number of groundings).
pub const RANK_SCALE: i64 = MAX_GROUNDINGS_PER_ACTION as i64 + 1;

impl AgentActionDef {
    pub fn to_goap(&self) -> GoapAction {
        GoapAction {
            id: self.id.clone(),
            cost: self.cost,
            preconditions: self.preconditions.clone(),
            effects: self.predicted_effects.clone(),
        }
    }

    /// The planning actions this definition yields for an agent's beliefs: one per binding of its parameters, in
    /// deterministic order, at most `MAX_GROUNDINGS_PER_ACTION`. A grounded action's id is
    /// `id?name=value&...` (see `split_grounded`). An action whose parameter has no candidate yields nothing.
    pub fn ground(&self, beliefs: &BeliefStore) -> Vec<GoapAction> {
        self.ground_at(beliefs, None).0
    }

    /// As `ground`, for an agent at `location` (what `$location` in a parameter's `also` stands for). The second
    /// value says whether the candidate set was cut at [`MAX_GROUNDINGS_PER_ACTION`] (spec 10.2: a limit the search
    /// reaches is reported as `BUDGET_EXHAUSTED`, never dropped in silence): the plan is made from the first
    /// candidates in the order shown.
    pub fn ground_at(&self, beliefs: &BeliefStore, location: Option<&str>) -> (Vec<GoapAction>, bool) {
        if self.parameters.is_empty() {
            return (vec![self.to_goap()], false);
        }
        crate::compiled::ground_text(self, beliefs, location, None)
    }

    /// The one planning action of [`ground_at`](Self::ground_at) whose id is `step`, when it is among them.
    pub fn ground_step(&self, beliefs: &BeliefStore, location: Option<&str>, step: &str) -> Option<GoapAction> {
        if self.parameters.is_empty() {
            return (self.id == step).then(|| self.to_goap());
        }
        crate::compiled::ground_text(self, beliefs, location, Some(step)).0.pop()
    }
}

/// The action definition id of a grounded planning action id.
pub(crate) fn grounded_action(step: &str) -> &str {
    step.split_once('?').map_or(step, |(id, _)| id)
}

/// Splits a grounded planning action id into the action definition id and its parameter map.
pub fn split_grounded(step: &str) -> (String, Value) {
    match step.split_once('?') {
        None => (step.to_string(), Value::Map(BTreeMap::new().into())),
        Some((id, q)) => {
            let params = q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.into(), Value::from(v))).collect();
            (id.to_string(), Value::Map(params))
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
    plan_for_agent_excluding(agent, beliefs, goal, actions, &BTreeSet::new(), max_expansions).map(|(result, _)| result)
}

/// What the planner concluded, in ANIMUS's own words, so a caller (an authoring tool, a host) needs no
/// decision library to read a verdict. Where the search itself lives is decision D1; this only reports it.
/// The kernel logs a verdict as the reason code of its `plan.rejected` event (spec 19).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanVerdict {
    /// A plan with at least one step.
    Planned,
    /// The actor already believes the goal is met.
    AlreadyMet,
    /// No sequence of the actor's actions reaches the goal from what it believes.
    ProvenInfeasible,
    /// The search budget ran out before finding a plan or proving there is none.
    BudgetExhausted,
    /// The planner could not run.
    CouldNotRun,
}

/// [`plan_for_agent`]'s result as a [`PlanVerdict`].
pub fn plan_verdict(agent: &AgentRecord, beliefs: &BeliefStore, goal: &GoalDef, actions: &[AgentActionDef], max_expansions: u64) -> PlanVerdict {
    PlanVerdict::of(&plan_for_agent(agent, beliefs, goal, actions, max_expansions))
}

impl PlanVerdict {
    /// The verdict on one planning call's result, read from the call that was made (no second search).
    pub fn of(result: &Result<std::result::Result<ActivePlan, GoapOutcome>>) -> PlanVerdict {
        match result {
            Ok(Ok(p)) if p.steps.is_empty() => PlanVerdict::AlreadyMet,
            Ok(Ok(_)) | Ok(Err(GoapOutcome::Solved { .. })) => PlanVerdict::Planned,
            Ok(Err(GoapOutcome::ProvenInfeasible { .. })) => PlanVerdict::ProvenInfeasible,
            Ok(Err(GoapOutcome::BudgetExhausted { .. })) => PlanVerdict::BudgetExhausted,
            Err(_) => PlanVerdict::CouldNotRun,
        }
    }

    /// The verdict as the kernel logs it: the reason code of its `plan.rejected` event.
    pub fn reason_code(self) -> &'static str {
        match self {
            PlanVerdict::Planned => "PLANNED",
            PlanVerdict::AlreadyMet => "ALREADY_MET",
            PlanVerdict::ProvenInfeasible => "PROVEN_INFEASIBLE",
            PlanVerdict::BudgetExhausted => "BUDGET_EXHAUSTED",
            PlanVerdict::CouldNotRun => "COULD_NOT_RUN",
        }
    }
}

/// Plans as [`plan_for_agent`], leaving out the grounded actions in `excluded` (those cooling down after a failure).
/// The second value names, in order, the action definitions whose candidate sets were cut at
/// [`MAX_GROUNDINGS_PER_ACTION`] (spec 10.2: a limit the search reaches is reported, `BUDGET_EXHAUSTED`).
pub fn plan_for_agent_excluding(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal: &GoalDef,
    actions: &[AgentActionDef],
    excluded: &BTreeSet<String>,
    max_expansions: u64,
) -> Result<(std::result::Result<ActivePlan, GoapOutcome>, Vec<String>)> {
    let (result, cut, _work) = plan_for_agent_counted(agent, beliefs, goal, actions, excluded, max_expansions)?;
    Ok((result, cut))
}

/// Whether a plan a provider other than the kernel's own gave is one the subject could carry out toward its goal
/// (addendum A6.3: "Before a result enters arbitration, validate its schema ... Reject incompatible or stale results";
/// BA-CAR-001 AN-05.T2: no invalid decision is committed). Each step must be an action the subject's profile offers it,
/// with every capability it requires, grounded on targets the subject believes in, and not cooling down after a
/// failure (`excluded`); each step's preconditions must hold where the steps before leave the subject, from what it
/// believes; and the last must leave the goal's desired state. The reason code says which failed.
pub fn check_plan(agent: &AgentRecord, beliefs: &BeliefStore, goal: &GoalDef, actions: &[AgentActionDef], excluded: &BTreeSet<String>, steps: &[String]) -> std::result::Result<(), &'static str> {
    check_steps(agent, beliefs, &believed_state(agent, beliefs), goal, actions, excluded, steps).map(|_| ())
}

/// What the subject takes to be so before it acts: its beliefs, and where it is.
pub(crate) fn believed_state(agent: &AgentRecord, beliefs: &BeliefStore) -> GoapState {
    let mut state = beliefs.to_symbolic_state();
    if let Some(loc) = &agent.location {
        state.insert(crate::vocabulary::LOCATION_FACT.into(), loc.as_str().into());
    }
    state
}

/// [`check_plan`] from `state`, the subject's [`believed_state`]; the steps, grounded, when the plan holds.
pub(crate) fn check_steps(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    state: &GoapState,
    goal: &GoalDef,
    actions: &[AgentActionDef],
    excluded: &BTreeSet<String>,
    steps: &[String],
) -> std::result::Result<Vec<GoapAction>, &'static str> {
    // The steps so far, whose effects stand over what was believed at first: the latest to say a fact has the last word.
    let mut taken: Vec<GoapAction> = Vec::with_capacity(steps.len());
    let holds = |taken: &[GoapAction], (k, v): (&nexus::Text, &Value)| taken.iter().rev().find_map(|g| g.effects.get(k.as_str())).or_else(|| state.get(k.as_str())) == Some(v);
    for step in steps {
        let action_id = grounded_action(step);
        let Some(def) = actions.iter().find(|a| a.id == action_id) else { return Err("UNKNOWN_ACTION") };
        if !def.required_capabilities.iter().all(|c| agent.capabilities.contains(c)) {
            return Err("MISSING_CAPABILITY");
        }
        if excluded.contains(step) {
            return Err("COOLING_DOWN");
        }
        let Some(action) = def.ground_step(beliefs, agent.location.as_deref(), step) else { return Err("UNBELIEVED_BINDING") };
        if !action.preconditions.iter().all(|fact| holds(&taken, fact)) {
            return Err("PRECONDITION");
        }
        taken.push(action);
    }
    if goal.desired_state.iter().all(|fact| holds(&taken, fact)) {
        Ok(taken)
    } else {
        Err("GOAL_NOT_REACHED")
    }
}

/// Whether a step an actor planned may still go out now (spec 3: "Re-read the necessary facts. Revalidate the
/// action"; spec 10.2: grounding draws only on what the actor believes; BA-CAR-001 AN-02.T3, AN-09.T2): the action is
/// one the actor is offered, it holds the capabilities the action requires, and each target the step is bound to is
/// still believed to be what the parameter asks for, with its `also` conditions, at the actor's present location. The
/// binding is checked directly, not by grounding again, so a candidate limit reached since cannot reject a binding
/// that holds. Preconditions are not checked here: a later step's may rest on an earlier step's effects, which the
/// world reports and the planner predicted.
pub fn check_step(agent: &AgentRecord, beliefs: &BeliefStore, actions: &[AgentActionDef], step: &str) -> std::result::Result<(), &'static str> {
    let (action_id, params) = split_grounded(step);
    let Some(def) = actions.iter().find(|a| a.id == action_id) else { return Err("UNKNOWN_ACTION") };
    if !def.required_capabilities.iter().all(|c| agent.capabilities.contains(c)) {
        return Err("MISSING_CAPABILITY");
    }
    let targets: Vec<Option<&str>> = def.parameters.iter().map(|p| params.get(&p.name).and_then(Value::as_str)).collect();
    if crate::compiled::binding_holds(def, beliefs, agent.location.as_deref(), &targets) {
        Ok(())
    } else {
        Err("UNBELIEVED_BINDING")
    }
}

/// As [`plan_for_agent_excluding`], and the third value is the work the search spent: its node expansions, whether
/// it found a plan, ran out or proved there is none (addendum A12: "budget use"; A6.3: "A decision result must
/// identify ... work used").
pub fn plan_for_agent_counted(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal: &GoalDef,
    actions: &[AgentActionDef],
    excluded: &BTreeSet<String>,
    max_expansions: u64,
) -> Result<(std::result::Result<ActivePlan, GoapOutcome>, Vec<String>, u64)> {
    plan_for_agent_temporal(agent, beliefs, goal, actions, excluded, max_expansions, 0, None)
}

/// Optional execution window and deadline constraint on a goal or activity's action sequence (spec 10.1, 11.1; A4.1, A4.4; AN-06).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TemporalConstraint {
    /// Earliest tick execution may begin.
    pub earliest_tick: Option<Tick>,
    /// Latest tick by which the full action sequence must complete.
    pub deadline_tick: Option<Tick>,
}

impl TemporalConstraint {
    /// True iff a sequence of cumulative duration `duration_ticks` starting at `start_tick` can finish
    /// within the permitted window and before `deadline_tick`.
    pub fn feasible(self, start_tick: Tick, duration_ticks: Tick) -> bool {
        let dur = duration_ticks.max(0);
        if let (Some(e), Some(d)) = (self.earliest_tick, self.deadline_tick) {
            if e > d {
                return false;
            }
        }
        let eff_start = self.earliest_tick.map_or(start_tick, |e| start_tick.max(e));
        if let Some(deadline) = self.deadline_tick {
            if start_tick > deadline {
                return false;
            }
            eff_start.saturating_add(dur) <= deadline
        } else {
            true
        }
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("earliest_tick", self.earliest_tick.map_or(Value::Null, Value::from)),
            ("deadline_tick", self.deadline_tick.map_or(Value::Null, Value::from)),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        Some(TemporalConstraint {
            earliest_tick: v.get("earliest_tick").and_then(Value::as_int),
            deadline_tick: v.get("deadline_tick").and_then(Value::as_int),
        })
    }
}

/// Computes the weakest entry preconditions required for `suffix` to execute legally and reach
/// `goal.desired_state` (spec §10.3 suffix reuse, tw 406). Returns `None` if any step in `suffix` is unknown,
/// lacks agent capability, is excluded, or contradicts a required later fact.
pub fn suffix_entry_preconditions(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal: &GoalDef,
    actions: &[AgentActionDef],
    excluded: &BTreeSet<String>,
    suffix: &[String],
) -> Option<GoapState> {
    if suffix.is_empty() {
        return None;
    }
    let mut grounded_steps = Vec::with_capacity(suffix.len());
    for step in suffix {
        if excluded.contains(step) {
            return None;
        }
        let action_id = grounded_action(step);
        let def = actions.iter().find(|a| a.id == action_id)?;
        if !def.required_capabilities.iter().all(|c| agent.capabilities.contains(c)) {
            return None;
        }
        let g = def.ground_step(beliefs, agent.location.as_deref(), step)?;
        grounded_steps.push(g);
    }
    let mut needed = goal.desired_state.clone();
    for g in grounded_steps.iter().rev() {
        for (ek, ev) in &g.effects {
            if let Some(want) = needed.get(ek) {
                if want == ev {
                    needed.remove(ek);
                } else {
                    return None;
                }
            }
        }
        for (pk, pv) in &g.preconditions {
            if let Some(existing) = needed.get(pk) {
                if existing != pv {
                    return None;
                }
            } else {
                needed.insert(pk.clone(), pv.clone());
            }
        }
    }
    Some(needed)
}

/// Cumulative `duration_ticks` of a grounded action sequence (spec 10.1).
pub fn plan_duration(steps: &[String], actions: &[AgentActionDef]) -> Tick {
    steps
        .iter()
        .map(|s| {
            let id = grounded_action(s);
            actions.iter().find(|a| a.id == id).map_or(0, |a| a.duration_ticks.max(0))
        })
        .fold(0i64, |acc, d| acc.saturating_add(d))
}

/// Plans with optional temporal feasibility constraints (spec 10.1, 10.2; AN-06.T1): prunes any action sequence
/// whose cumulative `duration_ticks` cannot finish within `[earliest_tick, deadline_tick]`, selecting a feasible
/// alternative when one exists and returning `ProvenInfeasible` when none fits.
pub fn plan_for_agent_temporal(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal: &GoalDef,
    actions: &[AgentActionDef],
    excluded: &BTreeSet<String>,
    max_expansions: u64,
    start_tick: Tick,
    temporal: Option<TemporalConstraint>,
) -> Result<(std::result::Result<ActivePlan, GoapOutcome>, Vec<String>, u64)> {
    let types = beliefs.types().clone();
    let (desired, compiled) = beliefs.labels().write(|space| (crate::compiled::Facts::compile(&goal.desired_state, &types, space), crate::compiled::compile_actions(actions, &types, space)));
    crate::compiled::plan(agent, beliefs, &goal.id, &desired.facts, actions, &compiled, excluded, max_expansions, temporal.map(|tc| (tc, start_tick)))
}
