//! A plan as the kernel keeps it.
//!
//! A decision provider answers with a plan in text ([`ActivePlan`]): that is the message, and it is what a host, a
//! snapshot and a test read. The kernel keeps what it acts on. Each step is bound once, when the plan is taken, to
//! its action's place among the actor's actions and to the labels its parameters name, so that carrying a step out
//! looks nothing up by text. The facts the plan rests on are fact keys in order, so that a belief that changes is
//! looked up among them and no key is spelt for it.

use crate::beliefs::FactKey;
use crate::compiled::{fact_key, fact_text};
use crate::motivation::{grounded_action, ActivePlan, AgentActionDef};
use crate::subjects::Subjects;
use nexus::{Label, LabelSpace, Labels};
use std::ops::Index;
use std::sync::OnceLock;

/// What a step's text says, worked out: which action, and what each of its parameters is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bound {
    /// The action's place among the actor's actions.
    pub def: usize,
    /// One for each of the action's parameters, in their order: none where the step names no target for the
    /// parameter, or names one nothing has named.
    pub targets: Vec<Label>,
    /// Whether the step's text is exactly the grounding's id (`action?name=target&...`, the parameters in the
    /// action's order). A step is carried out by what its parameters name; a plan is checked, and a suffix kept,
    /// only for steps that are groundings as the kernel writes them.
    pub exact: bool,
}

impl Bound {
    /// Reads a grounded step (`action?name=target&...`) against the actions it may be one of. None when it is none
    /// of them. A name given twice has its last value, as it did when the step was read into a map.
    pub fn of(step: &str, actions: &[AgentActionDef], space: &LabelSpace) -> Option<Bound> {
        let action = grounded_action(step);
        let def = actions.iter().position(|a| a.id == action)?;
        let named = step.split_once('?').map_or("", |(_, named)| named);
        let targets = actions[def]
            .parameters
            .iter()
            .map(|p| {
                let value = named.split('&').filter_map(|kv| kv.split_once('=')).filter(|(name, _)| *name == p.name).map(|(_, value)| value).last();
                value.and_then(|v| space.find(v)).unwrap_or(Label::NONE)
            })
            .collect::<Vec<Label>>();
        let mut id = actions[def].id.clone();
        for (i, (p, target)) in actions[def].parameters.iter().zip(&targets).enumerate() {
            id.push(if i == 0 { '?' } else { '&' });
            id.push_str(&p.name);
            id.push('=');
            id.push_str(space.name(*target));
        }
        let exact = id == step && targets.iter().all(|t| !t.is_none());
        Some(Bound { def, targets, exact })
    }
}

/// What the kernel's own search knows of a plan it made, beside the plan's text: each step's binding, and the facts
/// the plan rests on, in the order of their keys, each once.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    pub bounds: Vec<Bound>,
    pub rests: Vec<FactKey>,
}

#[derive(Clone, Debug)]
pub(crate) struct Step {
    /// The step's name: in an event, an intent, a cooldown and a snapshot.
    pub text: String,
    /// None when the plan was taken with no actions to read it against, or the step is none of them.
    pub bound: Option<Bound>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlanRow {
    goal_id: String,
    steps: Vec<Step>,
    next_step: usize,
    cost: i64,
    /// The facts the plan rests on, in the order of their keys, each once.
    rests: Vec<FactKey>,
    valid: bool,
    /// The plan as a reader is given it. Made when one asks, and again after the plan changes.
    read: OnceLock<ActivePlan>,
}

impl PlanRow {
    /// Takes a plan as it was answered. `actions` are the actor's, to bind the steps against, when the taker has them.
    pub fn of(plan: ActivePlan, actions: Option<&[AgentActionDef]>, labels: &Labels) -> PlanRow {
        let mut rests: Vec<FactKey> = if plan.dependencies.is_empty() { Vec::new() } else { labels.write(|space| plan.dependencies.iter().map(|d| fact_key(d, space)).collect()) };
        rests.sort_unstable();
        rests.dedup();
        let steps = match actions {
            None => plan.steps.iter().map(|text| Step { text: text.clone(), bound: None }).collect(),
            Some(actions) => {
                let space = labels.read();
                plan.steps.iter().map(|text| Step { text: text.clone(), bound: Bound::of(text, actions, &space) }).collect()
            }
        };
        PlanRow { goal_id: plan.goal_id.clone(), steps, next_step: plan.next_step, cost: plan.cost, rests, valid: plan.valid, read: plan.into() }
    }

    /// Takes a plan the kernel's own search made: nothing is read back from its text.
    pub fn made(plan: ActivePlan, made: Made) -> PlanRow {
        let steps = plan.steps.into_iter().zip(made.bounds).map(|(text, bound)| Step { text, bound: Some(bound) }).collect();
        PlanRow { goal_id: plan.goal_id, steps, next_step: plan.next_step, cost: plan.cost, rests: made.rests, valid: plan.valid, read: OnceLock::new() }
    }

    pub fn goal_id(&self) -> &str {
        &self.goal_id
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn next_step(&self) -> usize {
        self.next_step
    }

    pub fn current(&self) -> Option<&Step> {
        self.steps.get(self.next_step)
    }

    pub fn is_complete(&self) -> bool {
        self.next_step >= self.steps.len()
    }

    pub fn rests(&self) -> &[FactKey] {
        &self.rests
    }

    pub fn rests_on(&self, fact: FactKey) -> bool {
        self.rests.binary_search(&fact).is_ok()
    }

    /// Marks the plan for validation (spec 10.3).
    pub fn invalidate(&mut self) {
        if self.valid {
            self.valid = false;
            self.read.take();
        }
    }

    pub fn advance(&mut self) {
        if self.next_step < self.steps.len() {
            self.next_step += 1;
            self.read.take();
        }
    }

    /// Makes the step at `at` the next one.
    pub fn choose(&mut self, at: usize) {
        if self.next_step != at {
            self.next_step = at;
            self.read.take();
        }
    }

    /// The plan in text, as a provider would have answered it now.
    pub fn read(&self, labels: &Labels) -> &ActivePlan {
        self.read.get_or_init(|| {
            let space = labels.read();
            ActivePlan {
                goal_id: self.goal_id.clone(),
                steps: self.steps.iter().map(|s| s.text.clone()).collect(),
                next_step: self.next_step,
                cost: self.cost,
                dependencies: self.rests.iter().map(|key| fact_text(*key, &space)).collect(),
                valid: self.valid,
            }
        })
    }
}

/// The plan of each actor and collective that has one.
#[derive(Clone, Debug)]
pub struct Plans {
    rows: Subjects<PlanRow>,
}

impl Plans {
    pub(crate) fn new(labels: Labels) -> Plans {
        Plans { rows: Subjects::new(labels) }
    }

    /// The same plans under another label space: each is taken again from its text.
    pub(crate) fn under(&self, labels: Labels) -> Plans {
        let mut plans = Plans::new(labels);
        for (id, plan) in self.iter() {
            plans.insert(id.clone(), plan.clone());
        }
        plans
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.rows.contains_key(id)
    }

    /// The plan `id` has, in text.
    pub fn get(&self, id: &str) -> Option<&ActivePlan> {
        self.rows.get(id).map(|row| row.read(self.rows.labels()))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &String> + '_ {
        self.rows.keys()
    }

    /// Every plan in text, in the order of its holder's id.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &ActivePlan)> + '_ {
        self.rows.iter().map(|(id, row)| (id, row.read(self.rows.labels())))
    }

    /// Gives `id` the plan, as a provider answered it.
    pub fn insert(&mut self, id: String, plan: ActivePlan) {
        let row = PlanRow::of(plan, None, self.rows.labels());
        self.rows.insert(id, row);
    }

    /// As [`insert`](Self::insert), binding each step against the holder's actions.
    pub(crate) fn take(&mut self, id: String, plan: ActivePlan, actions: &[AgentActionDef]) {
        let row = PlanRow::of(plan, Some(actions), self.rows.labels());
        self.rows.insert(id, row);
    }

    /// Gives `id` a plan the kernel's own search made.
    pub(crate) fn take_made(&mut self, id: String, plan: ActivePlan, made: Made) {
        self.rows.insert(id, PlanRow::made(plan, made));
    }

    pub fn remove(&mut self, id: &str) -> Option<ActivePlan> {
        let labels = self.rows.labels().clone();
        self.rows.remove(id).map(|row| row.read(&labels).clone())
    }

    pub(crate) fn row(&self, id: &str) -> Option<&PlanRow> {
        self.rows.get(id)
    }

    pub(crate) fn row_mut(&mut self, id: &str) -> Option<&mut PlanRow> {
        self.rows.get_mut(id)
    }

    /// Every plan as the kernel keeps it, in the order of its holder's id.
    pub(crate) fn rows(&self) -> impl DoubleEndedIterator<Item = (&String, &PlanRow)> + '_ {
        self.rows.iter()
    }

    /// Marks `id`'s plan for validation when it stands on `fact`. A plan that does not is not written.
    pub(crate) fn fact_changed(&mut self, holder: Label, fact: FactKey) {
        if self.rows.at(holder).is_some_and(|plan| plan.valid() && plan.rests_on(fact)) {
            self.rows.at_mut(holder).expect("held").invalidate();
        }
    }
}

impl Index<&str> for Plans {
    type Output = ActivePlan;
    fn index(&self, id: &str) -> &ActivePlan {
        self.get(id).expect("the holder has a plan")
    }
}

impl Index<&String> for Plans {
    type Output = ActivePlan;
    fn index(&self, id: &String) -> &ActivePlan {
        self.get(id).expect("the holder has a plan")
    }
}

/// The same plans for the same holders, as they read.
impl PartialEq for Plans {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for Plans {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motivation::ActionParam;
    use std::collections::BTreeSet;

    fn action(id: &str, parameters: &[&str]) -> AgentActionDef {
        AgentActionDef {
            id: id.into(),
            preconditions: Default::default(),
            predicted_effects: Default::default(),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: parameters.iter().map(|name| ActionParam { name: name.to_string(), believed: "kind".into(), equals: None, rank_by: None, also: vec![] }).collect(),
        }
    }

    fn plan(steps: &[&str], rests: &[&str]) -> ActivePlan {
        ActivePlan { goal_id: "goal:go".into(), steps: steps.iter().map(|s| s.to_string()).collect(), next_step: 0, cost: 2, dependencies: rests.iter().map(|s| s.to_string()).collect(), valid: true }
    }

    #[test]
    fn a_step_is_read_once_into_its_action_and_the_labels_its_parameters_name() {
        let labels = Labels::default();
        let (market, cart) = (labels.intern("market:1"), labels.intern("cart:2"));
        let actions = [action("wait", &[]), action("carry", &["what", "to"])];
        let space = labels.read();
        assert_eq!(Bound::of("carry?to=market:1&what=cart:2", &actions, &space), None.or(Some(Bound { def: 1, targets: vec![cart, market], exact: false })), "in the action's parameter order, and not as the kernel writes it");
        assert_eq!(Bound::of("wait", &actions, &space), Some(Bound { def: 0, targets: vec![], exact: true }));
        assert_eq!(Bound::of("carry?what=cart:2&to=market:1", &actions, &space), Some(Bound { def: 1, targets: vec![cart, market], exact: true }));
        assert_eq!(Bound::of("carry?what=cart:2", &actions, &space).unwrap().targets, vec![cart, Label::NONE], "a parameter the step names nothing for");
        assert_eq!(Bound::of("carry?what=nobody&to=market:1", &actions, &space).unwrap().targets, vec![Label::NONE, market], "a target nothing has named");
        assert_eq!(Bound::of("carry?to=cart:2&to=market:1&what=cart:2", &actions, &space).unwrap().targets, vec![cart, market], "a name given twice has its last value");
        assert_eq!(Bound::of("fly?to=market:1", &actions, &space), None);
    }

    #[test]
    fn a_plan_reads_as_it_was_answered_and_is_marked_only_by_a_fact_it_rests_on() {
        let labels = Labels::default();
        let mut plans = Plans::new(labels.clone());
        let answered = plan(&["go?to=market:1", "trade"], &["market:1.open", "bridge.open", "ready"]);
        plans.take("agent:a".into(), answered.clone(), &[action("go", &["to"]), action("trade", &[])]);
        assert_eq!(plans["agent:a"], answered);
        let a = labels.find("agent:a").unwrap();
        let fact = |subject: &str, predicate: &str| FactKey::new(labels.intern(subject), labels.intern(predicate));
        let row = plans.row("agent:a").unwrap();
        assert_eq!(row.steps()[0].bound, Some(Bound { def: 0, targets: vec![labels.find("market:1").unwrap()], exact: true }));
        assert_eq!(row.rests().len(), 3);

        plans.fact_changed(a, fact("market:2", "open"));
        plans.fact_changed(a, fact("market:1", "price"));
        assert!(plans["agent:a"].valid, "a fact the plan does not rest on leaves it as it is");
        plans.fact_changed(a, fact("bridge", "open"));
        assert!(!plans["agent:a"].valid);
        assert_eq!(plans["agent:a"], ActivePlan { valid: false, ..answered.clone() }, "and it reads as it did but for that");

        plans.row_mut("agent:a").unwrap().advance();
        assert_eq!(plans["agent:a"].next_step, 1);
        assert_eq!(plans.remove("agent:a"), Some(ActivePlan { valid: false, next_step: 1, ..answered }));
        assert!(plans.is_empty());
    }
}
