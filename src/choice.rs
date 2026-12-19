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
use std::sync::Arc;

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
        UtilityInput::Belief(k) => Some(k.as_str()),
        _ => None,
    }));
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// An actor's goal evaluations: scored at a decision, or read back from a snapshot.
#[derive(Clone, Debug)]
pub(crate) enum GoalChoices {
    Scored(Scored),
    Read(Vec<UtilityBreakdown>),
}

impl GoalChoices {
    /// Every goal's breakdown, in the order the goals were offered.
    pub fn breakdowns(&self) -> Vec<UtilityBreakdown> {
        match self {
            GoalChoices::Scored(scored) => (0..scored.items.len()).map(|at| scored.breakdown(at)).collect(),
            GoalChoices::Read(read) => read.clone(),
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
}
