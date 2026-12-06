//! The decision point (addendum AN-A002, A6, AN-V033, AN-V034; NEXUS §7 AUTH-005; AGENTS.md rule 3).
//!
//! Every choice the kernel would make by itself is put as a message to whoever holds decision authority for the
//! actor: a host callback, an external provider, or nobody. With nobody, the reference mechanisms' order stands
//! (the fixed-order default). The point carries candidates and nothing else: no score formula, no policy language.
//!
//! What the actor knows goes with them (spec 8): the beliefs a candidate rests on, what the actor remembers
//! behind them (episodic memory), and what the world has committed about the actor's dealings with others
//! (relationship summaries). A host reads them and answers; the kernel adds nothing up.

use nexus::{Tick, Value};
use std::collections::BTreeMap;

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
}

/// The answer: take candidate `i`, or do nothing this time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionAnswer {
    Choose(usize),
    Decline,
}

impl DecisionRequest {
    pub fn candidate_count(&self) -> usize {
        match self {
            DecisionRequest::SelectGoal { candidates, .. } => candidates.len(),
            DecisionRequest::NextAction { candidates, .. } => candidates.len(),
            DecisionRequest::Narrative { .. } => 0,
        }
    }

    /// The actor the choice is for.
    pub fn agent_id(&self) -> &str {
        match self {
            DecisionRequest::SelectGoal { agent_id, .. } | DecisionRequest::NextAction { agent_id, .. } | DecisionRequest::Narrative { agent_id, .. } => agent_id,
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
        let relationships = |r: &RelationshipSummaries| Value::Map(r.iter().map(|(k, v)| (k.clone(), Value::Int(*v))).collect());
        match self {
            DecisionRequest::SelectGoal { agent_id, tick, current_goal, candidates, relationships: summaries } => Value::map([
                ("kind", "select_goal".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("current_goal", current_goal.as_deref().map_or(Value::Null, Value::from)),
                (
                    "candidates",
                    Value::List(
                        candidates
                            .iter()
                            .map(|c| {
                                Value::map([
                                    ("goal_id", c.goal_id.as_str().into()),
                                    ("utility", c.utility.into()),
                                    ("eligible", c.eligible.into()),
                                    ("terms", Value::Map(c.terms.iter().map(|(k, v)| (k.clone(), v.map_or(Value::Null, Value::from))).collect())),
                                    ("beliefs", Value::List(c.beliefs.clone())),
                                    ("memory", Value::List(c.memory.clone())),
                                ])
                            })
                            .collect(),
                    ),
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
