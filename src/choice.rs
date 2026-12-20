//! What an actor's goal evaluation came to (spec 19, A12: decision traces), kept as the numbers the evaluation read.
//!
//! Every actor that decides evaluates every goal it is offered. What a host or an explanation reads of that
//! ([`UtilityBreakdown`]: each term under its name, each belief cited with its evidence) is text, and almost none of
//! it is ever read. So the evaluation keeps what it read (a contribution for each term, the row and the side of each
//! belief it rests on, shared with the belief store) and the text is made where it is read: an explanation, the
//! event of a goal taken up, a request put to a provider or the host, a snapshot.

use crate::beliefs::{cited_value, FactRow, Side};
use crate::motivation::{GoalDef, UtilityBreakdown, UtilityInput};
use nexus::{Labels, Shared, Value};
use std::sync::{Arc, OnceLock};

/// One goal's score.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Item {
    pub eligible: bool,
    pub utility: i64,
    /// The level of the goal's triggering need, when it has one.
    pub need: i64,
    /// Where the goal's own terms begin in [`Scored::terms`], and its cited beliefs in [`Scored::cited`].
    pub terms: u32,
    pub cited: u32,
}

/// What a citation is made from: the belief's row and side as they stood, or nothing for a belief not held.
pub(crate) type CitedParts = Option<(FactRow, Arc<Side>)>;

/// The evaluation of every goal an actor was offered, at one decision.
#[derive(Clone, Debug)]
pub(crate) struct Scored {
    pub goals: Shared<Vec<GoalDef>>,
    /// One for each goal, in the order of `goals`.
    pub items: Vec<Item>,
    /// The contribution of each goal's own terms, one goal after another; `None` where the input was unknown.
    pub terms: Vec<Option<i64>>,
    /// The beliefs each goal rests on, one goal after another, in the order of their keys' text.
    pub cited: Vec<CitedParts>,
    pub labels: Labels,
}

impl Scored {
    /// The breakdown of the goal at `at`, as [`GoalDef::breakdown`] would have said it at the decision.
    fn breakdown(&self, at: usize) -> UtilityBreakdown {
        let (goal, item) = (&self.goals[at], self.items[at]);
        let mut terms: Vec<(String, Option<i64>)> = vec![
            ("urgency".into(), Some(goal.urgency)),
            ("preference".into(), Some(goal.preference)),
            ("obligation".into(), Some(goal.obligation)),
            ("expected_benefit".into(), Some(goal.expected_benefit)),
            ("estimated_cost".into(), Some(-goal.estimated_cost)),
            ("risk".into(), Some(-goal.risk)),
        ];
        if let Some((need, _)) = &goal.need_trigger {
            terms.push((format!("need_trigger:{need}"), Some(item.need)));
        }
        for (k, term) in goal.terms.iter().enumerate() {
            terms.push((term.input.label(), self.terms[item.terms as usize + k]));
        }
        let space = self.labels.read();
        let beliefs = cite_keys(goal).into_iter().enumerate().map(|(k, key)| cited_value(key, self.cited[item.cited as usize + k].as_ref().map(|(row, side)| (row, side)), &space)).collect();
        UtilityBreakdown { goal_id: goal.id.clone(), eligible: item.eligible, utility: item.utility, terms, beliefs }
    }
}

/// The keys of the beliefs a goal's evaluation rests on (its eligibility and its belief terms), each once, in the
/// order of their text: the order a breakdown cites them in.
pub(crate) fn cite_keys(goal: &GoalDef) -> Vec<&str> {
    let mut keys: Vec<&str> = goal.eligibility.keys().map(|k| k.as_str()).collect();
    keys.extend(goal.terms.iter().filter_map(|t| match &t.input {
        UtilityInput::Belief(k) => Some(crate::motivation::through(k).map_or(k.as_str(), |(named_by, _)| named_by)),
        _ => None,
    }));
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// An actor's goal evaluations: scored at a decision, or read back from a snapshot.
#[derive(Clone, Debug)]
pub(crate) enum GoalChoices {
    Scored(Shared<Scored>),
    Read(Shared<Vec<UtilityBreakdown>>),
}

impl GoalChoices {
    /// Every goal's breakdown, in the order the goals were offered.
    pub fn breakdowns(&self) -> Vec<UtilityBreakdown> {
        match self {
            GoalChoices::Scored(scored) => (0..scored.items.len()).map(|at| scored.breakdown(at)).collect(),
            GoalChoices::Read(read) => (**read).clone(),
        }
    }

    /// The breakdown of one goal.
    pub fn of(&self, goal_id: &str) -> Option<UtilityBreakdown> {
        match self {
            GoalChoices::Scored(scored) => scored.goals.iter().position(|g| g.id == goal_id).map(|at| scored.breakdown(at)),
            GoalChoices::Read(read) => read.iter().find(|b| b.goal_id == goal_id).cloned(),
        }
    }

    pub fn to_value(&self) -> Value {
        Value::List(self.breakdowns().iter().map(UtilityBreakdown::to_value).collect())
    }

    /// Where the goal is among those evaluated.
    fn place(&self, goal_id: &str) -> Option<usize> {
        match self {
            GoalChoices::Scored(scored) => scored.goals.iter().position(|g| g.id == goal_id),
            GoalChoices::Read(read) => read.iter().position(|b| b.goal_id == goal_id),
        }
    }

    fn at(&self, at: usize) -> UtilityBreakdown {
        match self {
            GoalChoices::Scored(scored) => scored.breakdown(at),
            GoalChoices::Read(read) => read[at].clone(),
        }
    }

    /// The events behind the beliefs the goal at `at` rests on, added to `out`.
    fn cited_events(&self, at: usize, out: &mut Vec<String>) {
        match self {
            GoalChoices::Scored(scored) => {
                let from = scored.items[at].cited as usize;
                let to = scored.items.get(at + 1).map_or(scored.cited.len(), |next| next.cited as usize);
                for (_, side) in scored.cited[from..to].iter().flatten() {
                    crate::kernel::collect_evidence_events(&side.evidence, out);
                }
            }
            GoalChoices::Read(read) => crate::kernel::collect_cited_belief_events(&read[at].beliefs, out),
        }
    }
}

/// Why an intent was issued (spec 19): the goal it serves with its score, and the beliefs its action rests on.
/// Kept as what the dispatch read; the explanation a host reads is made from it when one is first asked for.
#[derive(Clone, Debug)]
pub struct Basis {
    parts: Option<Parts>,
    made: OnceLock<Value>,
}

#[derive(Clone, Debug)]
struct Parts {
    agent: String,
    step: String,
    goal: String,
    /// The actor's goal evaluation at the dispatch, and the goal's place in it.
    choice: Option<(GoalChoices, usize)>,
    /// The facts the step rests on, in the order an explanation cites them, and each as the actor believed it.
    keys: Vec<crate::beliefs::FactKey>,
    cited: Vec<CitedParts>,
    labels: Labels,
}

impl Basis {
    pub(crate) fn of(agent: &str, step: &str, goal: String, choices: Option<&GoalChoices>, keys: Vec<crate::beliefs::FactKey>, cited: Vec<CitedParts>, labels: Labels) -> Basis {
        let choice = choices.and_then(|c| c.place(&goal).map(|at| (c.clone(), at)));
        Basis { parts: Some(Parts { agent: agent.to_string(), step: step.to_string(), goal, choice, keys, cited, labels }), made: OnceLock::new() }
    }

    /// An explanation read back from a snapshot.
    pub(crate) fn read(value: Value) -> Basis {
        Basis { parts: None, made: value.into() }
    }

    /// The explanation as a host reads it.
    pub fn value(&self) -> &Value {
        self.made.get_or_init(|| {
            let parts = self.parts.as_ref().expect("an explanation is made from what the dispatch read, or was read whole");
            let (action_id, params) = crate::motivation::split_grounded(&parts.step);
            let choice = parts.choice.as_ref().map(|(choices, at)| choices.at(*at));
            let space = parts.labels.read();
            Value::map([
                ("agent", parts.agent.as_str().into()),
                ("action", action_id.as_str().into()),
                ("parameters", params),
                ("goal", parts.goal.as_str().into()),
                ("utility", choice.as_ref().map_or(Value::Null, |c| c.utility.into())),
                ("terms", choice.as_ref().map_or(Value::List(vec![]), |c| Value::List(c.terms.iter().map(|(n, v)| Value::map([("term", n.as_str().into()), ("value", v.map_or(Value::Unknown, Value::Int))])).collect()))),
                ("goal_beliefs", choice.map_or(Value::List(vec![]), |c| Value::List(c.beliefs))),
                ("action_beliefs", Value::List(parts.keys.iter().zip(&parts.cited).map(|(key, held)| cited_value(&crate::compiled::fact_text(*key, &space), held.as_ref().map(|(row, side)| (row, side)), &space)).collect())),
            ])
        })
    }

    /// The actor and the goal the intent served.
    pub(crate) fn agent_and_goal(&self) -> (&str, &str) {
        match &self.parts {
            Some(parts) => (&parts.agent, &parts.goal),
            None => {
                let text = |key| self.value().get(key).and_then(Value::as_str).unwrap_or_default();
                (text("agent"), text("goal"))
            }
        }
    }

    /// The events behind the beliefs the explanation cites, the goal's and then the action's, added to `out`.
    pub(crate) fn cited_events(&self, out: &mut Vec<String>) {
        match &self.parts {
            Some(parts) => {
                if let Some((choices, at)) = &parts.choice {
                    choices.cited_events(*at, out);
                }
                for (_, side) in parts.cited.iter().flatten() {
                    crate::kernel::collect_evidence_events(&side.evidence, out);
                }
            }
            None => {
                for key in ["goal_beliefs", "action_beliefs"] {
                    if let Some(list) = self.value().get(key).and_then(Value::as_list) {
                        crate::kernel::collect_cited_belief_events(list, out);
                    }
                }
            }
        }
    }
}

/// The explanation of each intent the kernel keeps one for, by the intent's id.
#[derive(Clone, Debug)]
pub struct Explanations {
    rows: crate::rows::Rows<Basis>,
}

impl Explanations {
    pub(crate) fn new() -> Explanations {
        Explanations { rows: crate::rows::Rows::new() }
    }

    /// The same explanations, each as a host reads it: what is kept when the label space they name beliefs in
    /// is replaced.
    pub(crate) fn as_read(&self) -> Explanations {
        let mut rows = crate::rows::Rows::new();
        for (_, id, basis) in self.rows.each() {
            rows.insert(id.clone(), Basis::read(basis.value().clone()));
        }
        Explanations { rows }
    }

    pub fn get(&self, intent_id: &str) -> Option<&Value> {
        self.rows.get(intent_id).map(Basis::value)
    }

    pub fn contains_key(&self, intent_id: &str) -> bool {
        self.rows.contains_key(intent_id)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> + '_ {
        self.rows.iter().map(|(id, basis)| (id, basis.value()))
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> + '_ {
        self.rows.values().map(Basis::value)
    }

    pub(crate) fn basis(&self, intent_id: &str) -> Option<&Basis> {
        self.rows.get(intent_id)
    }

    pub(crate) fn insert(&mut self, intent_id: String, basis: Basis) {
        self.rows.insert(intent_id, basis);
    }

    pub(crate) fn remove(&mut self, intent_id: &str) {
        self.rows.discard(intent_id);
    }
}

impl PartialEq for Explanations {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl std::ops::Index<&String> for Explanations {
    type Output = Value;
    fn index(&self, intent_id: &String) -> &Value {
        self.get(intent_id).expect("an explanation is kept for the intent")
    }
}

impl std::ops::Index<&str> for Explanations {
    type Output = Value;
    fn index(&self, intent_id: &str) -> &Value {
        self.get(intent_id).expect("an explanation is kept for the intent")
    }
}
