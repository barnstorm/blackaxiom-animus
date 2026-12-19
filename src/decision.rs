//! The decision point (addendum AN-A002, A6, AN-V033, AN-V034; NEXUS §7 AUTH-005; AGENTS.md rule 3).
//!
//! Every choice the kernel would make by itself is put as a message to whoever holds decision authority for the
//! actor: a host callback, an external provider, or nobody. With nobody, the reference mechanisms' order stands
//! (the fixed-order default). The point carries candidates and nothing else: no score formula, no policy language.
//!
//! What the actor knows goes with them (spec 8): the beliefs a candidate rests on, what the actor remembers
//! behind them (episodic memory), and what the world has committed about the actor's dealings with others
//! (relationship summaries). A host reads them and answers; the kernel adds nothing up.

use crate::beliefs::BeliefStore;
use crate::motivation::{ActivePlan, AgentActionDef, GoalDef};
use crate::reference::GoapOutcome;
use crate::types::AgentRecord;
use nexus::json;
use nexus::message::{req, req_int, req_str};
use nexus::{ErrorCode, NexusError, Result, Shared, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The name of the kernel's own decision provider (addendum A6: "Retain utility goal selection and finite GOAP as
/// required reference mechanisms"): the reference goal selection and the reference planner. A decision profile
/// names it for a stage when no host provider does, and it is never registered: it is always there.
pub const REFERENCE_PROVIDER: &str = "reference";

/// The actor's summaries of its dealings, as the world committed them: `<other>.<dimension>` -> value.
pub type RelationshipSummaries = BTreeMap<String, i64>;

/// One goal as offered to a decision point: its identity, the reference utility and its terms, the beliefs
/// the evaluation cited, and what the actor remembers behind each cited belief, so a host can say which belief
/// moved the actor, where it came from, and what the actor saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalCandidate {
    pub goal_id: String,
    pub utility: i64,
    pub eligible: bool,
    /// `(term label, contribution or unknown)`.
    pub terms: Vec<(String, Option<i64>)>,
    pub beliefs: Vec<Value>,
    /// The episodes in the actor's memory about a cited belief's `subject.predicate`, oldest first, each as
    /// data (`recipient, subject, predicate, value, tick, source, confidence, evidence`).
    pub memory: Vec<Value>,
}

/// One step of the plan as offered to a decision point: the grounded step, what the actor believes of the
/// entities it names, and what the actor remembers of them. A hazard, an access rule or a route the actor has
/// learned about a place is among these beliefs, for whoever decides to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionCandidate {
    /// The grounded action id, `id?name=value&...`.
    pub step: String,
    /// Every belief the actor holds about each entity the step names, cited with its evidence.
    pub beliefs: Vec<Value>,
    /// The episodes in the actor's memory about each entity the step names, oldest first.
    pub memory: Vec<Value>,
}

/// A choice put to the decision point, in the order the reference mechanisms produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionRequest {
    /// Which goal the agent pursues now. The first candidate is what reference utility selection chooses.
    SelectGoal { agent_id: String, tick: Tick, current_goal: Option<String>, candidates: Vec<GoalCandidate>, relationships: RelationshipSummaries },
    /// Which step of the agent's plan (grounded action ids) it does next. The first candidate is the plan's next step.
    NextAction { agent_id: String, tick: Tick, goal_id: String, candidates: Vec<ActionCandidate>, relationships: RelationshipSummaries },
    /// A narrative request addressed to the actor (NEXUS §14, AUTH-003, AUTH-004): a motivation request, which
    /// the narrative asks and never decides. `request` is the narrative's request as it came
    /// (`nexus::NarrativeRequest::to_value`). There are no candidates: `Choose` accepts it and `Decline` refuses
    /// it; with nobody answering it is refused (rule 3: the fixed default).
    Narrative { agent_id: String, tick: Tick, request: Value },
    /// Whether the actor takes an assignment proposed to it (addendum A5.2: "The recipient must accept or decline
    /// according to the applicable policy"). `assignment` is the assignment as data (id, issuer, recipient,
    /// activity, scope, priority class, deadline, compulsory, status, cause). The candidates are
    /// [`ASSIGNMENT_ACCEPT`] and [`ASSIGNMENT_DECLINE`], the reference answer first: the actor declines when a goal
    /// of its own is of a higher priority class than the assignment. `Decline` declines it. A compulsory
    /// assignment is never put: there is nothing to choose.
    Assignment { agent_id: String, tick: Tick, assignment: Value, candidates: Vec<String> },
    /// How the actor answers a proposal whose terms it has perceived and not yet authorised (BA-CAR-001 AN-07:
    /// "Keep each party's decision independent"). `proposal` is the proposal as data
    /// (`ProposalRecord::to_value`). Each candidate is an answer the actor may give, as a map: `answer` is
    /// `proposal.accept`, `proposal.counter` (with the `terms` it would put) or `proposal.reject` (with a
    /// `reason`). The first is the reference rule's, on the actor's own preferences. `Decline` gives no answer
    /// this tick: the proposal stays open and is put again.
    Proposal { agent_id: String, tick: Tick, proposal: Value, candidates: Vec<Value> },
}

/// The two answers to [`DecisionRequest::Assignment`].
pub const ASSIGNMENT_ACCEPT: &str = "accept";
pub const ASSIGNMENT_DECLINE: &str = "decline";

/// The answer: take candidate `i`, or do nothing this time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionAnswer {
    Choose(usize),
    Decline,
}

impl GoalCandidate {
    /// The candidate as data any host can read.
    pub fn to_value(&self) -> Value {
        Value::map([
            ("goal_id", self.goal_id.as_str().into()),
            ("utility", self.utility.into()),
            ("eligible", self.eligible.into()),
            ("terms", Value::Map(self.terms.iter().map(|(k, v)| (k.into(), v.map_or(Value::Null, Value::from))).collect())),
            ("beliefs", Value::List(self.beliefs.clone())),
            ("memory", Value::List(self.memory.clone())),
        ])
    }
}

impl DecisionRequest {
    pub fn candidate_count(&self) -> usize {
        match self {
            DecisionRequest::SelectGoal { candidates, .. } => candidates.len(),
            DecisionRequest::NextAction { candidates, .. } => candidates.len(),
            DecisionRequest::Narrative { .. } => 0,
            DecisionRequest::Assignment { candidates, .. } => candidates.len(),
            DecisionRequest::Proposal { candidates, .. } => candidates.len(),
        }
    }

    /// The actor the choice is for.
    pub fn agent_id(&self) -> &str {
        match self {
            DecisionRequest::SelectGoal { agent_id, .. }
            | DecisionRequest::NextAction { agent_id, .. }
            | DecisionRequest::Narrative { agent_id, .. }
            | DecisionRequest::Assignment { agent_id, .. }
            | DecisionRequest::Proposal { agent_id, .. } => agent_id,
        }
    }

    /// The fixed-order default (AGENTS.md rule 3): the first candidate, else nothing.
    pub fn default_answer(&self) -> DecisionAnswer {
        if self.candidate_count() > 0 {
            DecisionAnswer::Choose(0)
        } else {
            DecisionAnswer::Decline
        }
    }

    /// The request as data any host can read, with no kernel types.
    pub fn to_value(&self) -> Value {
        let relationships = |r: &RelationshipSummaries| Value::Map(r.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect());
        match self {
            DecisionRequest::SelectGoal { agent_id, tick, current_goal, candidates, relationships: summaries } => Value::map([
                ("kind", "select_goal".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("current_goal", current_goal.as_deref().map_or(Value::Null, Value::from)),
                (
                    "candidates",
                    Value::List(candidates.iter().map(GoalCandidate::to_value).collect()),
                ),
                ("relationships", relationships(summaries)),
            ]),
            DecisionRequest::NextAction { agent_id, tick, goal_id, candidates, relationships: summaries } => Value::map([
                ("kind", "next_action".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("goal_id", goal_id.as_str().into()),
                (
                    "candidates",
                    Value::List(
                        candidates
                            .iter()
                            .map(|c| Value::map([
                                ("step", c.step.as_str().into()),
                                ("beliefs", Value::List(c.beliefs.clone())),
                                ("memory", Value::List(c.memory.clone())),
                            ]))
                            .collect(),
                    ),
                ),
                ("relationships", relationships(summaries)),
            ]),
            DecisionRequest::Narrative { agent_id, tick, request } => Value::map([
                ("kind", "narrative".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("request", request.clone()),
            ]),
            DecisionRequest::Assignment { agent_id, tick, assignment, candidates } => Value::map([
                ("kind", "assignment".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("assignment", assignment.clone()),
                ("candidates", Value::List(candidates.iter().map(|c| c.as_str().into()).collect())),
            ]),
            DecisionRequest::Proposal { agent_id, tick, proposal, candidates } => Value::map([
                ("kind", "proposal".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("proposal", proposal.clone()),
                ("candidates", Value::List(candidates.clone())),
            ]),
        }
    }
}

/// Whoever answers the kernel's choices. The kernel never calls into a provider's own types.
pub trait DecisionPoint {
    fn decide(&mut self, request: &DecisionRequest) -> DecisionAnswer;
}

impl<F: FnMut(&DecisionRequest) -> DecisionAnswer> DecisionPoint for F {
    fn decide(&mut self, request: &DecisionRequest) -> DecisionAnswer {
        self(request)
    }
}

// ------------------------------------------------------------------------------------ decision providers (A6)

/// The goal stage put to a decision provider (addendum A6.2 "Goal selection"; A6.3: an immutable decision context):
/// the permitted decision context the decision point receives today (the goal candidates in reference utility order,
/// each with the beliefs it rests on and what the actor remembers behind them, and the actor's summaries of its
/// dealings), the actor's belief snapshot, and the work budget the profile gives the stage: the most candidates it
/// may consider (A9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalRequest {
    pub agent_id: String,
    pub tick: Tick,
    /// The most candidates the stage may consider (addendum A9: a per-profile budget).
    pub budget: u64,
    pub current_goal: Option<String>,
    pub candidates: Vec<GoalCandidate>,
    pub relationships: RelationshipSummaries,
    /// The actor's beliefs, as the planner and a provider read them.
    pub beliefs: BeliefStore,
}

impl GoalRequest {
    /// The request as data any host can read, with no kernel types.
    pub fn to_value(&self) -> Value {
        Value::map([
            ("agent_id", self.agent_id.as_str().into()),
            ("tick", self.tick.into()),
            ("budget", (self.budget as i64).into()),
            ("current_goal", self.current_goal.as_deref().map_or(Value::Null, Value::from)),
            ("candidates", Value::List(self.candidates.iter().map(GoalCandidate::to_value).collect())),
            ("relationships", Value::Map(self.relationships.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())),
            ("beliefs", self.beliefs.to_value()),
        ])
    }

    /// The input revision (spec 10.2: "Include the input revision and dependency facts in the result"): the hash of
    /// everything the request holds, so a result names exactly the inputs it answers and a recorded one is reused for
    /// no other (A12: "Do not reuse results for different inputs").
    pub fn revision(&self) -> String {
        json::hash(&self.to_value())
    }
}

/// The plan stage put to a decision provider (spec 10.2: "The planner receives an immutable belief snapshot, goal
/// specification, action definitions, resource constraints, and a search budget").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRequest {
    pub agent_id: String,
    pub tick: Tick,
    /// The search's node expansions the stage may spend (spec 10.2: "limits for node expansions").
    pub budget: u64,
    /// The subject's record: its capabilities say which actions it may plan, and where it is is a fact (spec 10.2).
    pub agent: crate::subjects::Held<AgentRecord>,
    pub beliefs: BeliefStore,
    pub goal: GoalDef,
    pub actions: Shared<Vec<AgentActionDef>>,
    /// The grounded actions the kernel leaves out of the plan: those cooling down after a failure (spec 9, 10.3).
    pub excluded: BTreeSet<String>,
    /// Optional temporal constraint (execution window / deadline) that the planned sequence must satisfy (AN-06).
    pub temporal: Option<crate::motivation::TemporalConstraint>,
}

impl PlanRequest {
    /// The request as data any host can read, with no kernel types.
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("agent_id".into(), self.agent_id.as_str().into());
        m.insert("tick".into(), self.tick.into());
        m.insert("budget".into(), (self.budget as i64).into());
        m.insert("agent".into(), self.agent.to_value());
        m.insert("beliefs".into(), self.beliefs.to_value());
        m.insert("goal".into(), self.goal.to_value());
        m.insert("actions".into(), Value::List(self.actions.iter().map(AgentActionDef::to_value).collect()));
        m.insert("excluded".into(), Value::List(self.excluded.iter().map(|s| s.as_str().into()).collect()));
        if let Some(t) = self.temporal {
            m.insert("temporal".into(), t.to_value());
        }
        Value::Map(m.into())
    }

    /// The input revision, as [`GoalRequest::revision`] gives it.
    pub fn revision(&self) -> String {
        json::hash(&self.to_value())
    }
}

/// The goal stage's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalResult {
    /// The goal the subject pursues now: one of the request's candidates, by id.
    Selected(String),
    /// No goal this time: the subject keeps the one it has.
    None,
    /// The work budget ran out before a goal could be chosen.
    BudgetExhausted,
}

impl GoalResult {
    pub fn to_value(&self) -> Value {
        match self {
            GoalResult::Selected(id) => Value::map([("kind", "selected".into()), ("goal_id", id.as_str().into())]),
            GoalResult::None => Value::map([("kind", "none".into())]),
            GoalResult::BudgetExhausted => Value::map([("kind", "budget_exhausted".into())]),
        }
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        match v.get("kind").and_then(Value::as_str) {
            Some("selected") => Ok(GoalResult::Selected(req_str(v, "goal_id")?)),
            Some("none") => Ok(GoalResult::None),
            Some("budget_exhausted") => Ok(GoalResult::BudgetExhausted),
            _ => Err(NexusError::new(ErrorCode::InvalidSchema, "a goal result is selected, none or budget_exhausted")),
        }
    }
}

/// The plan stage's answer, in the shapes the loop uses today (spec 10.2: "It returns a plan, a partial plan, or
/// a failure code. Include the input revision and dependency facts in the result"): the plan with the facts its
/// remaining steps depend on, or the search's outcome; the action definitions whose candidate sets were cut at
/// the limit (spec 10.2), each reported as `plan.grounded`; and the work the provider spent, when it says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanOutcome {
    pub result: std::result::Result<ActivePlan, GoapOutcome>,
    pub cut: Vec<String>,
    /// What the provider spent: the reference reports its expansions.
    pub work: Option<u64>,
}

impl PlanOutcome {
    /// A plan, with nothing cut and no work reported.
    pub fn planned(plan: ActivePlan) -> Self {
        PlanOutcome { result: Ok(plan), cut: Vec::new(), work: None }
    }

    pub fn to_value(&self) -> Value {
        let result = match &self.result {
            Ok(plan) => Value::map([("kind", "planned".into()), ("plan", plan.to_value())]),
            Err(outcome) => Value::map([("kind", "rejected".into()), ("outcome", outcome.to_value())]),
        };
        Value::map([
            ("result", result),
            ("cut", Value::List(self.cut.iter().map(|s| s.as_str().into()).collect())),
            ("work", self.work.map_or(Value::Null, |w| (w as i64).into())),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let result = req(v, "result")?;
        let result = match result.get("kind").and_then(Value::as_str) {
            Some("planned") => Ok(ActivePlan::from_value(req(result, "plan")?).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "a planned result holds a plan"))?),
            Some("rejected") => Err(GoapOutcome::from_value(req(result, "outcome")?)?),
            _ => return Err(NexusError::new(ErrorCode::InvalidSchema, "a plan result is planned or rejected")),
        };
        Ok(PlanOutcome { result, cut: strings(v, "cut"), work: v.get("work").and_then(Value::as_int).map(|w| w as u64) })
    }
}

/// A provider's error as data, so a recorded one replays as the same refusal (A12).
pub fn error_to_value(e: &NexusError) -> Value {
    Value::map([("kind", "error".into()), ("code", e.code.as_str().into()), ("message", e.message.as_str().into()), ("details", e.details.clone())])
}

/// The error [`error_to_value`] wrote, or `None` when the value is a result.
pub fn error_from_value(v: &Value) -> Option<NexusError> {
    if v.get("kind").and_then(Value::as_str) != Some("error") {
        return None;
    }
    Some(NexusError { code: ErrorCode::parse(v.get("code").and_then(Value::as_str)?).or(Some(ErrorCode::Internal))?, message: v.get("message").and_then(Value::as_str).unwrap_or_default().to_string(), details: v.get("details").cloned().unwrap_or(Value::Null) })
}

/// The strings of a list field; none when the field is absent.
fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// A decision provider (addendum A6.1, A6.2; decision D1 (a)): a name, and the two stages at which the kernel
/// decides for a subject, each over the request the kernel builds for it. A decision profile names a provider for
/// a stage; the kernel's own answers under [`REFERENCE_PROVIDER`] and a host registers any other by name
/// ([`crate::kernel::AnimusKernel::register_decision_provider`]). The kernel never calls into a provider's own
/// types: a request and a result are data, and a host's provider may be a callback, a library of its own or a
/// message-based service (rule 1: ANIMUS links no decision library).
///
/// A provider that fails returns an error: the subject keeps its goal and plan, and one kernel event says why
/// (A6.4: "A failed external provider must not prevent independent agents from acting"). One that spends its
/// budget answers `BudgetExhausted` (goal) or `GoapOutcome::BudgetExhausted` (plan), recorded as the kernel
/// records its own search's exhaustion.
pub trait DecisionProvider {
    /// The name a decision profile's stage names, and the name the provider is registered under.
    fn name(&self) -> &str;
    /// The provider's implementation version (addendum A6.1: "Register a provider descriptor with implementation ID,
    /// version ..."). A profile stage that names a version is decided only by a provider of that version (an approved
    /// provider, BA-CAR-001 AN-04.T2); each recorded call carries it (A12: "Recorded results must match job identity,
    /// input context, and provider version").
    fn version(&self) -> &str {
        "0"
    }
    /// The goal stage: which goal the subject pursues now, from the request's candidates.
    fn select_goal(&mut self, request: &GoalRequest) -> Result<GoalResult>;
    /// The plan stage: a plan for the request's goal from the subject's beliefs, or the search's outcome.
    fn plan(&mut self, request: &PlanRequest) -> Result<PlanOutcome>;
    /// The plan stage returning both the outcome and the `input_revision` it was computed from (spec §10.2,
    /// tw 406). Defaults to `(self.plan(request)?, request.revision())`; providers returning a stale revision are
    /// rejected by the kernel.
    fn plan_with_revision(&mut self, request: &PlanRequest) -> Result<(PlanOutcome, String)> {
        Ok((self.plan(request)?, request.revision()))
    }
    /// Recorded external answers that have not yet been consumed during replay (BA-CAR-002 SYS-R03.T3). Live
    /// providers return an empty list; [`RecordedProvider`] returns every unconsumed [`DecisionRecord`] belonging to
    /// this provider.
    fn unconsumed_records(&self) -> Vec<DecisionRecord> {
        Vec::new()
    }
    /// Begins tracking provisional lookups for `tx_id` so an aborted tick releases them for retry (NEXUS §11, I-08).
    fn prepare_provisional(&mut self, _tx_id: &str) {}
    /// Finalizes provisional lookups once `tx_id` commits.
    fn commit_provisional(&mut self, _tx_id: &str) {}
    /// Releases provisional lookups from an aborted `tx_id` so the retried tick can consume each answer once.
    fn abort_provisional(&mut self, _tx_id: &str) {}
}

/// The kernel's own provider under [`REFERENCE_PROVIDER`] (decision D1 (a); spec 9.2, 10.2): the reference goal
/// selection and the reference planner, which a profile names for a stage when no host provider does. Never
/// registered: it is always there.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReferenceProvider;

impl DecisionProvider for ReferenceProvider {
    fn name(&self) -> &str {
        REFERENCE_PROVIDER
    }

    /// The candidates come in the reference order (spec 9.2: priority class, utility, hysteresis), so the first
    /// eligible one within the budget is the reference choice; a budget that hides every candidate is exhausted.
    fn select_goal(&mut self, request: &GoalRequest) -> Result<GoalResult> {
        let within = usize::try_from(request.budget).unwrap_or(usize::MAX);
        Ok(match request.candidates.iter().take(within).find(|c| c.eligible) {
            Some(c) => GoalResult::Selected(c.goal_id.clone()),
            None if request.candidates.iter().any(|c| c.eligible) => GoalResult::BudgetExhausted,
            None => GoalResult::None,
        })
    }

    /// The reference search ([`crate::motivation::plan_for_agent_counted`]) over what the request holds, reporting
    /// its expansions.
    fn plan(&mut self, request: &PlanRequest) -> Result<PlanOutcome> {
        let (result, cut, work) = crate::motivation::plan_for_agent_temporal(
            &request.agent,
            &request.beliefs,
            &request.goal,
            &request.actions,
            &request.excluded,
            request.budget,
            request.tick,
            request.temporal,
        )?;
        Ok(PlanOutcome { result, cut, work: Some(work) })
    }
}

// ------------------------------------------------------------------------------------ recorded replay (A12, AN-V043)

/// Which decision stage a [`DecisionRecord`] or [`ReplayMismatch`] belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionStage {
    Goal,
    Plan,
}

impl DecisionStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            DecisionStage::Goal => "goal",
            DecisionStage::Plan => "plan",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "goal" => Ok(DecisionStage::Goal),
            "plan" => Ok(DecisionStage::Plan),
            other => Err(NexusError::new(ErrorCode::InvalidSchema, format!("unknown decision stage {other}"))),
        }
    }
}

/// One recorded call to a non-reference decision provider (addendum A12, AN-V043): the tick, subject, provider,
/// stage, request hash, result hash, and serialized result (or error).
///
/// The records are the kernel's accepted result ledger and are saved with its snapshot (A12). A host reads them via
/// [`crate::kernel::AnimusKernel::decision_records`], writes them with [`DecisionRecord::to_value`], and feeds them
/// back through [`RecordedProvider`] when replaying without a live provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionRecord {
    pub tick: Tick,
    pub agent_id: String,
    pub provider: String,
    /// The version of the provider that answered (A12).
    pub provider_version: String,
    /// The decision job the call was (addendum A6.3: a context's job ID): the subject, the tick and the stage, which
    /// name one call, since a subject's stage is put once a tick.
    pub job_id: String,
    pub stage: DecisionStage,
    pub request_hash: String,
    pub result_hash: String,
    pub result: Value,
}

impl DecisionRecord {
    pub fn new(tick: Tick, agent_id: String, provider: String, provider_version: String, stage: DecisionStage, request_hash: String, result: Value) -> Self {
        let result_hash = json::hash(&result);
        let job_id = job_id(&agent_id, tick, stage);
        DecisionRecord { tick, agent_id, provider, provider_version, job_id, stage, request_hash, result_hash, result }
    }

    /// Writes the record as data a host can persist beside a snapshot.
    pub fn to_value(&self) -> Value {
        Value::map([
            ("tick", self.tick.into()),
            ("agent_id", self.agent_id.as_str().into()),
            ("provider", self.provider.as_str().into()),
            ("provider_version", self.provider_version.as_str().into()),
            ("job_id", self.job_id.as_str().into()),
            ("stage", self.stage.as_str().into()),
            ("request_hash", self.request_hash.as_str().into()),
            ("result_hash", self.result_hash.as_str().into()),
            ("result", self.result.clone()),
        ])
    }

    /// Reads a record written by [`DecisionRecord::to_value`].
    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(DecisionRecord {
            tick: req_int(v, "tick")?,
            agent_id: req_str(v, "agent_id")?,
            provider: req_str(v, "provider")?,
            provider_version: req_str(v, "provider_version")?,
            job_id: req_str(v, "job_id")?,
            stage: DecisionStage::parse(&req_str(v, "stage")?)?,
            request_hash: req_str(v, "request_hash")?,
            result_hash: req_str(v, "result_hash")?,
            result: req(v, "result")?.clone(),
        })
    }
}

/// The id of the decision job a subject's stage is at a tick (addendum A6.3).
pub fn job_id(agent_id: &str, tick: Tick, stage: DecisionStage) -> String {
    format!("{agent_id}@{tick}/{}", stage.as_str())
}

/// Refusal when a recorded decision cannot answer a replayed request (addendum A12: "Recorded results must match
/// job identity, input context, and provider version. Do not reuse results for different inputs"): no record
/// matches the request hash, the record's metadata or result hash was tampered with, or it was made under another
/// provider version than the one replayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayMismatch {
    pub provider: String,
    pub stage: DecisionStage,
    pub agent_id: String,
    pub tick: Tick,
    pub request_hash: String,
    pub reason: String,
}

impl std::fmt::Display for ReplayMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ReplayMismatch ({} {} for {} at tick {}): {}", self.provider, self.stage.as_str(), self.agent_id, self.tick, self.reason)
    }
}

impl std::error::Error for ReplayMismatch {}

/// Marker in [`NexusError::details`] identifying a [`ReplayMismatch`].
pub const REPLAY_MISMATCH_KIND: &str = "replay_mismatch";

impl ReplayMismatch {
    pub fn to_nexus_error(&self) -> NexusError {
        NexusError::new(ErrorCode::RevisionConflict, self.to_string()).with_details(Value::map([
            ("kind", REPLAY_MISMATCH_KIND.into()),
            ("provider", self.provider.as_str().into()),
            ("stage", self.stage.as_str().into()),
            ("agent_id", self.agent_id.as_str().into()),
            ("tick", self.tick.into()),
            ("request_hash", self.request_hash.as_str().into()),
            ("reason", self.reason.as_str().into()),
        ]))
    }
}

/// True when `err` came from a [`ReplayMismatch`].
pub fn is_replay_mismatch(err: &NexusError) -> bool {
    err.details.get("kind").and_then(Value::as_str) == Some(REPLAY_MISMATCH_KIND)
}

/// A decision provider that answers from recorded [`DecisionRecord`] entries by request hash, with no live
/// dispatch (addendum A12, AN-V043; BA-CAR-002 SYS-R03.T3). It stands for one provider at one version: a record made
/// under another version is not its answer. Each recorded answer is consumed at most once: a second lookup of an
/// already-consumed entry is refused with [`ReplayMismatch`], failed lookups consume nothing, and unconsumed entries
/// are reported via [`Self::unconsumed_records`] / [`Self::verify_all_consumed`].
#[derive(Debug)]
pub struct RecordedProvider {
    name: String,
    records: Vec<DecisionRecord>,
    /// Per-record single-use consumption flags aligned with `records` (SYS-R03.T3).
    consumed: Vec<std::sync::atomic::AtomicBool>,
    /// Indices consumed inside the currently open provisional transaction `(tx_id, indices)`, released if the
    /// transaction aborts before commit (NEXUS §11, I-08; SYS-R03.T3).
    provisional: std::sync::Mutex<Option<(String, Vec<usize>)>>,
    /// The provider version the replay stands for: named by the host (`with_version`), or the one version the ledger's
    /// records of this provider were made under (`new`). `Err` holds the versions of a ledger that mixes them and was
    /// given no version: such a ledger is the record of no one provider, and replays nothing.
    version: std::result::Result<String, Vec<String>>,
}

impl Clone for RecordedProvider {
    fn clone(&self) -> Self {
        RecordedProvider {
            name: self.name.clone(),
            records: self.records.clone(),
            consumed: self
                .consumed
                .iter()
                .map(|c| std::sync::atomic::AtomicBool::new(c.load(std::sync::atomic::Ordering::Acquire)))
                .collect(),
            provisional: std::sync::Mutex::new(self.provisional.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            version: self.version.clone(),
        }
    }
}

impl RecordedProvider {
    /// Replays `records` as the provider they were made under. A ledger whose records of `name` carry more than one
    /// provider version answers nothing (each lookup is a [`ReplayMismatch`] naming the versions) until the version
    /// replayed is named with [`RecordedProvider::with_version`].
    pub fn new(name: impl Into<String>, records: Vec<DecisionRecord>) -> Self {
        let name = name.into();
        let versions: BTreeSet<String> = records.iter().filter(|r| r.provider == name).map(|r| r.provider_version.clone()).collect();
        let version = match versions.len() {
            0 => Ok("0".to_string()),
            1 => Ok(versions.into_iter().next().expect("one version")),
            _ => Err(versions.into_iter().collect()),
        };
        let consumed = (0..records.len()).map(|_| std::sync::atomic::AtomicBool::new(false)).collect();
        RecordedProvider { name, records, consumed, provisional: std::sync::Mutex::new(None), version }
    }

    /// Replays `records` as the provider `name` at `version`: only the records made under that version answer, and
    /// one of another version is a [`ReplayMismatch`] naming both (A12: "Recorded results must match job identity,
    /// input context, and provider version").
    pub fn with_version(name: impl Into<String>, version: impl Into<String>, records: Vec<DecisionRecord>) -> Self {
        let consumed = (0..records.len()).map(|_| std::sync::atomic::AtomicBool::new(false)).collect();
        RecordedProvider { name: name.into(), records, consumed, provisional: std::sync::Mutex::new(None), version: Ok(version.into()) }
    }

    /// Number of records belonging to this provider that have been consumed.
    pub fn consumed_count(&self) -> usize {
        self.records
            .iter()
            .zip(self.consumed.iter())
            .filter(|(r, c)| r.provider == self.name && c.load(std::sync::atomic::Ordering::Acquire))
            .count()
    }

    /// Recorded answers belonging to this provider that have not yet been consumed, in ledger order (SYS-R03.T3).
    pub fn unconsumed_records(&self) -> Vec<&DecisionRecord> {
        self.records
            .iter()
            .zip(self.consumed.iter())
            .filter(|(r, c)| r.provider == self.name && !c.load(std::sync::atomic::Ordering::Acquire))
            .map(|(r, _)| r)
            .collect()
    }

    /// Recorded answers belonging to this provider at `tick` that have not yet been consumed (SYS-R03.T3).
    pub fn unconsumed_records_for_tick(&self, tick: Tick) -> Vec<&DecisionRecord> {
        self.unconsumed_records().into_iter().filter(|r| r.tick == tick).collect()
    }

    /// True when every recorded answer belonging to this provider has been consumed exactly once.
    pub fn all_consumed(&self) -> bool {
        self.unconsumed_records().is_empty()
    }

    /// Verifies that every recorded answer belonging to this provider was consumed; returns the unconsumed entries
    /// on failure (SYS-R03.T3).
    pub fn verify_all_consumed(&self) -> std::result::Result<(), Vec<DecisionRecord>> {
        let remaining: Vec<DecisionRecord> = self.unconsumed_records().into_iter().cloned().collect();
        if remaining.is_empty() {
            Ok(())
        } else {
            Err(remaining)
        }
    }

    /// Finds, validates, and consumes (at most once) the recorded decision for `(stage, agent_id, tick,
    /// request_hash)`, refusing any missing, already-consumed, mismatched or tampered entry with [`ReplayMismatch`].
    /// Failed lookups never consume a record.
    pub fn lookup(&self, stage: DecisionStage, agent_id: &str, tick: Tick, request_hash: &str) -> std::result::Result<&DecisionRecord, ReplayMismatch> {
        let mismatch = |reason: String| ReplayMismatch {
            provider: self.name.clone(),
            stage,
            agent_id: agent_id.to_string(),
            tick,
            request_hash: request_hash.to_string(),
            reason,
        };
        if let Err(versions) = &self.version {
            return Err(mismatch(format!("the ledger mixes provider versions {versions:?}: name the version replayed")));
        }
        let expected_job = job_id(agent_id, tick, stage);
        let matches_key = |r: &DecisionRecord| r.provider == self.name && r.stage == stage && r.request_hash == request_hash;
        let exact_idx = self
            .records
            .iter()
            .enumerate()
            .find(|(i, r)| {
                matches_key(r)
                    && r.agent_id == agent_id
                    && r.tick == tick
                    && r.job_id == expected_job
                    && !self.consumed[*i].load(std::sync::atomic::Ordering::Acquire)
            })
            .map(|(i, _)| i);
        let candidate_idx = exact_idx.or_else(|| {
            self.records
                .iter()
                .enumerate()
                .find(|(i, r)| matches_key(r) && !self.consumed[*i].load(std::sync::atomic::Ordering::Acquire))
                .map(|(i, _)| i)
        });
        let Some(idx) = candidate_idx else {
            let already_used = self
                .records
                .iter()
                .enumerate()
                .any(|(i, r)| matches_key(r) && self.consumed[i].load(std::sync::atomic::Ordering::Acquire));
            return Err(mismatch(if already_used {
                "recorded decision has already been consumed".into()
            } else {
                "no recorded decision matches request hash".into()
            }));
        };
        let rec = &self.records[idx];
        if rec.agent_id != agent_id || rec.tick != tick || rec.job_id != expected_job {
            return Err(mismatch("recorded decision metadata does not match request".into()));
        }
        if let Ok(v) = &self.version {
            if &rec.provider_version != v {
                return Err(mismatch(format!("recorded under provider version {:?}; the replay stands for version {v:?}", rec.provider_version)));
            }
        }
        if json::hash(&rec.result) != rec.result_hash {
            return Err(mismatch("recorded decision result hash mismatch".into()));
        }
        if self.consumed[idx]
            .compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire)
            .is_err()
        {
            return Err(mismatch("recorded decision has already been consumed".into()));
        }
        if let Some((_, indices)) = self.provisional.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            indices.push(idx);
        }
        Ok(rec)
    }

    pub fn replay_goal(&self, request: &GoalRequest) -> std::result::Result<Result<GoalResult>, ReplayMismatch> {
        let hash = request.revision();
        let rec = self.lookup(DecisionStage::Goal, &request.agent_id, request.tick, &hash)?;
        if let Some(err) = error_from_value(&rec.result) {
            return Ok(Err(err));
        }
        GoalResult::from_value(&rec.result).map(Ok).map_err(|e| ReplayMismatch {
            provider: self.name.clone(),
            stage: DecisionStage::Goal,
            agent_id: request.agent_id.clone(),
            tick: request.tick,
            request_hash: hash,
            reason: format!("invalid recorded goal result: {e}"),
        })
    }

    pub fn replay_plan(&self, request: &PlanRequest) -> std::result::Result<Result<PlanOutcome>, ReplayMismatch> {
        let hash = request.revision();
        let rec = self.lookup(DecisionStage::Plan, &request.agent_id, request.tick, &hash)?;
        if let Some(err) = error_from_value(&rec.result) {
            return Ok(Err(err));
        }
        PlanOutcome::from_value(&rec.result).map(Ok).map_err(|e| ReplayMismatch {
            provider: self.name.clone(),
            stage: DecisionStage::Plan,
            agent_id: request.agent_id.clone(),
            tick: request.tick,
            request_hash: hash,
            reason: format!("invalid recorded plan result: {e}"),
        })
    }
}

impl DecisionProvider for RecordedProvider {
    fn name(&self) -> &str {
        &self.name
    }

    /// The version of the provider whose calls are replayed: a replay answers as that provider did, and a profile
    /// that names another version refuses it (A12: results must match the provider version). A ledger that mixes
    /// versions, given none, gives its first record's; it answers nothing whatever the profile names.
    fn version(&self) -> &str {
        match &self.version {
            Ok(v) => v.as_str(),
            Err(_) => self.records.iter().find(|r| r.provider == self.name).map_or("0", |r| r.provider_version.as_str()),
        }
    }

    fn select_goal(&mut self, request: &GoalRequest) -> Result<GoalResult> {
        self.replay_goal(request).map_err(|m| m.to_nexus_error())?
    }

    fn plan(&mut self, request: &PlanRequest) -> Result<PlanOutcome> {
        self.replay_plan(request).map_err(|m| m.to_nexus_error())?
    }

    fn unconsumed_records(&self) -> Vec<DecisionRecord> {
        RecordedProvider::unconsumed_records(self).into_iter().cloned().collect()
    }

    fn prepare_provisional(&mut self, tx_id: &str) {
        let mut guard = self.provisional.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, indices)) = guard.take() {
            for idx in indices {
                self.consumed[idx].store(false, std::sync::atomic::Ordering::Release);
            }
        }
        *guard = Some((tx_id.to_string(), Vec::new()));
    }

    fn commit_provisional(&mut self, tx_id: &str) {
        let mut guard = self.provisional.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|(id, _)| id == tx_id) {
            *guard = None;
        }
    }

    fn abort_provisional(&mut self, tx_id: &str) {
        let mut guard = self.provisional.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|(id, _)| id == tx_id) {
            if let Some((_, indices)) = guard.take() {
                for idx in indices {
                    self.consumed[idx].store(false, std::sync::atomic::Ordering::Release);
                }
            }
        }
    }
}
