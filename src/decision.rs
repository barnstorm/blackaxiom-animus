//! The decision point (addendum AN-A002, A6, AN-V033, AN-V034; NEXUS §7 AUTH-005; AGENTS.md rule 3).
//!
//! Every choice the kernel would make by itself is put as a message to whoever holds decision authority for the
//! actor: a host callback, an external provider, or nobody. With nobody, the reference mechanisms' order stands
//! (the fixed-order default). The point carries candidates and nothing else: no score formula, no policy language.

use nexus::{Tick, Value};

/// One goal as offered to a decision point: its identity, the reference utility and its terms, and the beliefs
/// the evaluation cited, so a host can say which belief moved the actor and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalCandidate {
    pub goal_id: String,
    pub utility: i64,
    pub eligible: bool,
    /// `(term label, contribution or unknown)`.
    pub terms: Vec<(String, Option<i64>)>,
    pub beliefs: Vec<Value>,
}

/// A choice put to the decision point, in the order the reference mechanisms produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionRequest {
    /// Which goal the agent pursues now. The first candidate is what reference utility selection chooses.
    SelectGoal { agent_id: String, tick: Tick, current_goal: Option<String>, candidates: Vec<GoalCandidate> },
    /// Which step of the agent's plan (grounded action ids) it does next. The first candidate is the plan's next step.
    NextAction { agent_id: String, tick: Tick, goal_id: String, candidates: Vec<String> },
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
        match self {
            DecisionRequest::SelectGoal { agent_id, tick, current_goal, candidates } => Value::map([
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
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
            DecisionRequest::NextAction { agent_id, tick, goal_id, candidates } => Value::map([
                ("kind", "next_action".into()),
                ("agent_id", agent_id.as_str().into()),
                ("tick", (*tick).into()),
                ("goal_id", goal_id.as_str().into()),
                ("candidates", Value::List(candidates.iter().map(|s| s.as_str().into()).collect())),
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
