//! Goals and actions as the kernel runs them (spec 9.2, 10.1, 10.2).
//!
//! Content declares a goal's conditions and an action's preconditions and effects as text: `subject.predicate` keys,
//! with `{parameter}` standing for what an action is bound to. That text is the load edge. Here it is compiled, once,
//! into fact keys and cells over the label space, so that:
//!
//! - whether an actor believes a condition is a read at a fixed profile column;
//! - grounding an action binds labels, and builds no text;
//! - the search runs on the numbers of the facts the goal and the actions speak of, and nothing else.
//!
//! The planning is per actor and bounded: by what the actor's own actions speak of, by
//! [`MAX_GROUNDINGS_PER_ACTION`] candidates for each action, and by the expansions the caller allows.
//!
//! Text is made again only for what leaves: a plan's steps (`id?name=value&...`), the facts it depends on, an
//! explanation.

use crate::beliefs::{BeliefStore, FactKey, FactTypes};
use crate::motivation::{ActivePlan, AgentActionDef, GoalDef, TemporalConstraint, UtilityInput, MAX_GROUNDINGS_PER_ACTION, RANK_SCALE};
use crate::reference::{Found, GoapAction, GoapOutcome, GoapSearch, GoapState, Step};
use crate::types::AgentRecord;
use nexus::{Cell, KeyMap, KeySet, Label, LabelSpace, Result, Tick, Value};
use std::cmp::Ordering;
use std::collections::BTreeSet;

/// The key of a fact as a condition writes it: `subject.predicate`, split at the last dot. A key with no dot is a
/// fact of no subject: an action may need it and make it, and no actor can believe it.
pub(crate) fn fact_key(key: &str, space: &mut LabelSpace) -> FactKey {
    match key.rsplit_once('.') {
        Some((subject, predicate)) => FactKey::new(space.intern(subject), space.intern(predicate)),
        None => FactKey::new(Label::NONE, space.intern(key)),
    }
}

/// As [`fact_key`], adding no name: none when the key names something the space does not hold.
pub(crate) fn find_fact_key(key: &str, space: &LabelSpace) -> Option<FactKey> {
    match key.rsplit_once('.') {
        Some((subject, predicate)) => Some(FactKey::new(space.find(subject)?, space.find(predicate)?)),
        None => Some(FactKey::new(Label::NONE, space.find(key)?)),
    }
}

/// The fact's key in text, as a condition writes it.
pub(crate) fn fact_text(key: FactKey, space: &LabelSpace) -> String {
    if key.subject().is_none() {
        space.name(key.predicate()).to_string()
    } else {
        format!("{}.{}", space.name(key.subject()), space.name(key.predicate()))
    }
}

/// Facts with the values they must have: a goal's desired state, its eligibility, a completion predicate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub facts: Vec<(FactKey, Cell)>,
    /// One of them can never be believed: it has no subject, or the value it must have is the unknown.
    never: bool,
    layout: Option<std::sync::Arc<crate::beliefs::Columns>>,
    columns: Vec<usize>,
}

impl Facts {
    pub fn compile(state: &GoapState, types: &FactTypes, space: &mut LabelSpace) -> Facts {
        let facts: Vec<(FactKey, Cell)> = state
            .iter()
            .map(|(key, want)| {
                let key = fact_key(key, space);
                (key, types.cell(key.predicate(), want, space))
            })
            .collect();
        let never = facts.iter().any(|(key, want)| key.subject().is_none() || *want == Cell::Unknown);
        Facts { facts, never, ..Default::default() }
    }

    /// Whether the actor believes every one, with the value it names. An unknown belief satisfies nothing.
    pub fn believed(&self, beliefs: &BeliefStore) -> bool {
        if self.never { return false; }
        if self.layout.as_ref().is_some_and(|layout| beliefs.uses(layout)) {
            return self.facts.iter().zip(&self.columns).all(|((_, want), &slot)| {
                beliefs.column(slot).is_some_and(|row| row.value == *want)
            });
        }
        self.facts.iter().all(|(key, want)| beliefs.row(*key).is_some_and(|row| row.value == *want))
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }
}

/// Where a compiled utility term reads its input.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TermInput {
    Need(String),
    Preference(String),
    /// None for a belief no actor can hold (its key has no subject).
    Belief(Option<FactKey>),
    /// The predicate of whoever this belief names.
    Through(FactKey, Label),
}

/// The number an actor believes of whoever `named_by` names.
fn named_row(beliefs: &BeliefStore, named_by: FactKey, predicate: Label) -> Option<i64> {
    let who = match &beliefs.row(named_by)?.value {
        nexus::Cell::Label(who) => *who,
        // Named in a fact declared as free text.
        nexus::Cell::Data(text) => beliefs.labels().find(text.as_str()?)?,
        _ => return None,
    };
    beliefs.row(FactKey::new(who, predicate))?.value.as_int()
}

/// A goal as the kernel evaluates it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledGoal {
    pub id: String,
    pub priority_class: i64,
    pub min_commitment_ticks: Tick,
    pub interruptible: bool,
    pub eligibility: Facts,
    pub desired: Facts,
    /// The goal's own completion predicate, when the content gives one that is not empty; else it is `desired`.
    pub completion: Option<Facts>,
    need_trigger: Option<(String, i64)>,
    /// The fixed terms, in the order the reference formula adds them.
    fixed: [i64; 6],
    terms: Vec<(TermInput, i64)>,
    /// The beliefs the evaluation rests on, in the order a breakdown cites them ([`crate::choice::cite_keys`]);
    /// None for a key no actor can hold a belief under.
    cites: Vec<Option<FactKey>>,
}

impl CompiledGoal {
    pub fn compile(def: &GoalDef, completion: Option<&GoapState>, types: &FactTypes, space: &mut LabelSpace) -> CompiledGoal {
        CompiledGoal {
            id: def.id.clone(),
            priority_class: def.priority_class,
            min_commitment_ticks: def.min_commitment_ticks,
            interruptible: def.interruptible,
            eligibility: Facts::compile(&def.eligibility, types, space),
            desired: Facts::compile(&def.desired_state, types, space),
            completion: completion.filter(|c| !c.is_empty()).map(|c| Facts::compile(c, types, space)),
            need_trigger: def.need_trigger.clone(),
            fixed: [def.urgency, def.preference, def.obligation, def.expected_benefit, def.estimated_cost.wrapping_neg(), def.risk.wrapping_neg()],
            terms: def
                .terms
                .iter()
                .map(|t| {
                    let input = match &t.input {
                        UtilityInput::Need(n) => TermInput::Need(n.clone()),
                        UtilityInput::Preference(n) => TermInput::Preference(n.clone()),
                        UtilityInput::Belief(k) if crate::motivation::through(k).is_some() => {
                            let (named_by, predicate) = crate::motivation::through(k).expect("checked");
                            TermInput::Through(fact_key(named_by, space), space.intern(predicate))
                        }
                        UtilityInput::Belief(k) => TermInput::Belief(k.contains('.').then(|| fact_key(k, space))),
                    };
                    (input, t.weight)
                })
                .collect(),
            cites: crate::choice::cite_keys(def).into_iter().map(|k| k.contains('.').then(|| fact_key(k, space))).collect(),
        }
    }

    /// The goal's score as [`GoalDef::breakdown`] comes to it, in numbers: whether it is eligible, its utility and
    /// the level of its triggering need. The contribution of each of its own terms is added to `terms`, and what a
    /// citation of each belief it rests on is made from to `cited`.
    pub(crate) fn score(&self, agent: &AgentRecord, beliefs: &BeliefStore, terms: &mut Vec<Option<i64>>, cited: &mut Vec<crate::choice::CitedParts>) -> crate::choice::Item {
        let (terms_at, cited_at) = (terms.len() as u32, cited.len() as u32);
        let mut raw = self.fixed.iter().fold(0i64, |a, c| a.saturating_add(*c));
        let mut need = 0;
        if let Some((name, _)) = &self.need_trigger {
            need = agent.needs.get(name).copied().unwrap_or(0);
            raw = raw.saturating_add(need);
        }
        for (input, weight) in &self.terms {
            let read = match input {
                TermInput::Need(n) => Some(agent.needs.get(n).copied().unwrap_or(0)),
                TermInput::Preference(n) => Some(agent.preferences.get(n).copied().unwrap_or(0)),
                TermInput::Belief(key) => key.and_then(|key| beliefs.row(key)).and_then(|row| row.value.as_int()),
                TermInput::Through(named_by, predicate) => named_row(beliefs, *named_by, *predicate),
            };
            let contribution = read.map(|v| weight.saturating_mul(v) / 1000);
            if let Some(c) = contribution {
                raw = raw.saturating_add(c);
            }
            terms.push(contribution);
        }
        cited.extend(self.cites.iter().map(|key| key.and_then(|key| beliefs.cite_parts(key))));
        crate::choice::Item { eligible: self.eligible(agent, beliefs), utility: raw.clamp(-10_000, 10_000), need, terms: terms_at, cited: cited_at }
    }

    /// Spec 9.2: the need trigger is reached and every eligibility fact is believed.
    pub fn eligible(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> bool {
        let need_ok = match &self.need_trigger {
            None => true,
            Some((need, min)) => agent.needs.get(need).copied().unwrap_or(0) >= *min,
        };
        need_ok && self.eligibility.believed(beliefs)
    }

    /// The goal's completion predicate (spec 9.2): the actor believes every fact of its desired state.
    pub fn met(&self, beliefs: &BeliefStore) -> bool {
        self.desired.believed(beliefs)
    }

    /// As [`met`](Self::met), by the goal's own completion predicate when it has one.
    pub fn complete(&self, beliefs: &BeliefStore) -> bool {
        self.completion.as_ref().unwrap_or(&self.desired).believed(beliefs)
    }

    /// The reference utility (spec 9.2), as [`GoalDef::breakdown`] sums it, with nothing written down.
    pub fn utility(&self, agent: &AgentRecord, beliefs: &BeliefStore) -> i64 {
        let mut raw = self.fixed.iter().fold(0i64, |a, c| a.saturating_add(*c));
        if let Some((need, _)) = &self.need_trigger {
            raw = raw.saturating_add(agent.needs.get(need).copied().unwrap_or(0));
        }
        for (input, weight) in &self.terms {
            let read = match input {
                TermInput::Need(n) => Some(agent.needs.get(n).copied().unwrap_or(0)),
                TermInput::Preference(n) => Some(agent.preferences.get(n).copied().unwrap_or(0)),
                TermInput::Belief(key) => key.and_then(|key| beliefs.row(key)).and_then(|row| row.value.as_int()),
                TermInput::Through(named_by, predicate) => named_row(beliefs, *named_by, *predicate),
            };
            if let Some(v) = read {
                raw = raw.saturating_add(weight.saturating_mul(v) / 1000);
            }
        }
        raw.clamp(-10_000, 10_000)
    }
}

/// The goal that holds the actor against every other (see `motivation::held_goal`): its place in `goals`.
pub fn held_goal(agent: &AgentRecord, beliefs: &BeliefStore, goals: &[CompiledGoal], by_completion: bool) -> Option<usize> {
    let current = agent.current_goal.as_deref()?;
    let at = goals.iter().position(|g| g.id == current)?;
    let goal = &goals[at];
    let completed = if by_completion { goal.complete(beliefs) } else { goal.met(beliefs) };
    let reached = goal.interruptible || agent.failed_goal.as_deref() == Some(current) || !goal.eligible(agent, beliefs) || completed;
    (!reached).then_some(at)
}

/// The highest-priority eligible goal, with hysteresis and minimum commitment (see `motivation::select_goal_by_score`):
/// its place in `goals`.
pub fn select_goal_by_score(agent: &AgentRecord, beliefs: &BeliefStore, goals: &[CompiledGoal], tick: Tick, hysteresis: i64) -> Option<usize> {
    // Each eligible goal with its utility, worked out once.
    let eligible: Vec<(usize, i64)> = goals.iter().enumerate().filter(|(_, g)| g.eligible(agent, beliefs)).map(|(i, g)| (i, g.utility(agent, beliefs))).collect();
    let (mut best, mut best_utility) = *eligible.first()?;
    for (i, utility) in &eligible[1..] {
        let (g, b) = (&goals[*i], &goals[best]);
        if (g.priority_class, *utility, &b.id) > (b.priority_class, best_utility, &g.id) {
            (best, best_utility) = (*i, *utility);
        }
    }
    let current = agent.current_goal.as_deref().and_then(|cid| eligible.iter().copied().find(|(i, _)| goals[*i].id == cid));
    if let Some((cur, cur_utility)) = current {
        if goals[cur].id != goals[best].id && goals[best].priority_class <= goals[cur].priority_class {
            let committed = tick - agent.goal_since_tick < goals[cur].min_commitment_ticks;
            let within_hysteresis = best_utility < cur_utility + hysteresis;
            if committed || within_hysteresis {
                return Some(cur);
            }
        }
    }
    Some(best)
}

/// See `motivation::select_goal`.
pub fn select_goal(agent: &AgentRecord, beliefs: &BeliefStore, goals: &[CompiledGoal], tick: Tick, hysteresis: i64) -> Option<usize> {
    held_goal(agent, beliefs, goals, false).or_else(|| select_goal_by_score(agent, beliefs, goals, tick, hysteresis))
}

// ------------------------------------------------------------------------------------------------------- actions

/// Which fact a condition of an action is about, before the action is bound.
#[derive(Clone, Debug, PartialEq, Eq)]
enum KeyRef {
    Fixed(FactKey),
    /// `{parameter}.predicate`: the predicate of whatever the parameter is bound to.
    Param { param: usize, predicate: Label },
    /// Any other text with a `{`: filled as text when the action is bound.
    Text(nexus::Text),
}

/// The value a condition of an action names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WantRef {
    Cell(Cell),
    /// `{parameter}`: what the parameter is bound to.
    Param(usize),
    /// A value to fill and read as text when the action is bound.
    Text(Value),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cond {
    key: KeyRef,
    want: WantRef,
}

/// What an actor must believe of a candidate besides the parameter's own predicate.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Also {
    /// `$location`: the candidate's value is where the actor is.
    Location,
    Cell(Cell),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Rank {
    /// The candidate's belief in this predicate.
    Predicate(Label),
    /// `rank_by` with a dot in it: `{candidate}.<this>`, read as a fact key in text.
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Param {
    believed: Label,
    equals: Option<Cell>,
    also: Vec<(Label, Also)>,
    rank: Option<Rank>,
}

/// An action as the kernel grounds and plans it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledAction {
    cost: i64,
    duration: Tick,
    params: Vec<Param>,
    needs: Vec<Cond>,
    makes: Vec<Cond>,
    ranked: bool,
}

/// `{name}` exactly, for one of the parameters: its place among them.
fn whole_param(text: &str, def: &AgentActionDef) -> Option<usize> {
    let name = text.strip_prefix('{')?.strip_suffix('}')?;
    def.parameters.iter().position(|p| p.name == name)
}

impl CompiledAction {
    pub fn compile(def: &AgentActionDef, types: &FactTypes, space: &mut LabelSpace) -> CompiledAction {
        let mut conds = |facts: &GoapState| -> Vec<Cond> {
            facts
                .iter()
                .map(|(key, want)| {
                    let key_ref = if !key.contains('{') {
                        KeyRef::Fixed(fact_key(key, space))
                    } else {
                        match key.rsplit_once('.') {
                            Some((subject, predicate)) if !predicate.contains('{') && whole_param(subject, def).is_some() => {
                                KeyRef::Param { param: whole_param(subject, def).expect("found"), predicate: space.intern(predicate) }
                            }
                            _ => KeyRef::Text(key.clone()),
                        }
                    };
                    let predicate = match &key_ref {
                        KeyRef::Fixed(key) => Some(key.predicate()),
                        KeyRef::Param { predicate, .. } => Some(*predicate),
                        KeyRef::Text(_) => None,
                    };
                    let want_ref = match (predicate, want) {
                        // The fact is not known until the action is bound, and so neither is how its value reads.
                        (None, want) => WantRef::Text(want.clone()),
                        (Some(predicate), Value::Str(text)) if text.contains('{') => match whole_param(text, def) {
                            Some(param) if !types.text.contains(&predicate) => WantRef::Param(param),
                            _ => WantRef::Text(want.clone()),
                        },
                        (Some(predicate), want) => WantRef::Cell(types.cell(predicate, want, space)),
                    };
                    Cond { key: key_ref, want: want_ref }
                })
                .collect()
        };
        let (needs, makes) = (conds(&def.preconditions), conds(&def.predicted_effects));
        let params = def
            .parameters
            .iter()
            .map(|p| {
                let believed = space.intern(&p.believed);
                Param {
                    believed,
                    equals: p.equals.as_ref().map(|e| types.cell(believed, e, space)),
                    also: p
                        .also
                        .iter()
                        .map(|(predicate, wanted)| {
                            let predicate = space.intern(predicate);
                            let also = match wanted {
                                Value::Str(w) if w == "$location" => Also::Location,
                                w => Also::Cell(types.cell(predicate, w, space)),
                            };
                            (predicate, also)
                        })
                        .collect(),
                    rank: p.rank_by.as_ref().map(|r| if r.contains('.') { Rank::Text(r.clone()) } else { Rank::Predicate(space.intern(r)) }),
                }
            })
            .collect();
        CompiledAction { cost: def.cost, duration: def.duration_ticks.max(0), params, needs, makes, ranked: def.parameters.iter().any(|p| p.rank_by.is_some()) }
    }
}

impl CompiledAction {
    /// Whether each target a step is bound to is still believed to be what its parameter asks for, where the actor
    /// is now (spec 3: "Re-read the necessary facts. Revalidate the action"; spec 10.2). The binding is checked
    /// directly, not by grounding again, so a candidate limit reached since cannot reject one that holds. `targets` are the step's, one for each parameter in order; a
    /// parameter the step names nothing for, or names something nothing has named for, does not hold.
    pub(crate) fn binding_holds(&self, beliefs: &BeliefStore, location: Option<&str>, targets: &[Label], space: &LabelSpace) -> bool {
        let at = Whereabouts::of(location, space);
        self.params.len() == targets.len() && self.params.iter().zip(targets).all(|(p, target)| !target.is_none() && p.admits(beliefs, *target, at))
    }

    /// The facts a step bound to `targets` rests on (spec 10.2, 10.3), each once: for each parameter what the actor
    /// believes of its target, the parameter's own predicate and its other conditions, and the action's
    /// preconditions with the targets put in. `def` is the definition this was compiled from.
    pub(crate) fn step_facts(&self, def: &AgentActionDef, targets: &[Label], labels: &nexus::Labels) -> Vec<FactKey> {
        let mut facts = Vec::new();
        for (p, target) in self.params.iter().zip(targets) {
            facts.push(FactKey::new(*target, p.believed));
            facts.extend(p.also.iter().map(|(predicate, _)| FactKey::new(*target, *predicate)));
        }
        for need in &self.needs {
            match &need.key {
                KeyRef::Fixed(key) => facts.push(*key),
                KeyRef::Param { param, predicate } => facts.push(FactKey::new(targets[*param], *predicate)),
                KeyRef::Text(_) => {}
            }
        }
        // A key that is text until the action is bound names its fact only now.
        if self.needs.iter().any(|need| matches!(need.key, KeyRef::Text(_))) {
            labels.write(|space| {
                for need in &self.needs {
                    if let KeyRef::Text(text) = &need.key {
                        let filled = fill(text, def, targets, space);
                        facts.push(fact_key(&filled, space));
                    }
                }
            });
        }
        facts.sort_unstable();
        facts.dedup();
        facts
    }
}

pub fn compile_actions(defs: &[AgentActionDef], types: &FactTypes, space: &mut LabelSpace) -> Vec<CompiledAction> {
    defs.iter().map(|d| CompiledAction::compile(d, types, space)).collect()
}

/// Where the actor is, as a condition may ask for it.
#[derive(Clone, Copy)]
struct Whereabouts<'a> {
    text: Option<&'a str>,
    label: Option<Label>,
}

impl<'a> Whereabouts<'a> {
    fn of(location: Option<&'a str>, space: &LabelSpace) -> Self {
        Whereabouts { text: location, label: location.and_then(|l| space.find(l)) }
    }

    fn is(&self, held: &Cell) -> bool {
        match held {
            Cell::Label(l) => self.label == Some(*l),
            Cell::Data(v) => self.text.is_some() && v.as_str() == self.text,
            _ => false,
        }
    }
}

impl Param {
    /// Whether the actor believes `candidate` is what the parameter asks for (spec 10.2: grounding draws only on
    /// what the actor believes).
    fn admits(&self, beliefs: &BeliefStore, candidate: Label, at: Whereabouts) -> bool {
        let held = beliefs.cell(FactKey::new(candidate, self.believed));
        held.is_known() && self.equals.as_ref().map_or(true, |e| held == e) && self.admits_also(beliefs, candidate, at)
    }

    fn admits_also(&self, beliefs: &BeliefStore, candidate: Label, at: Whereabouts) -> bool {
        self.also.iter().all(|(predicate, wanted)| {
            let held = beliefs.cell(FactKey::new(candidate, *predicate));
            match wanted {
                Also::Location => at.is(held),
                // What is not held reads as the unknown.
                Also::Cell(w) => *held == *w || (held.is_absent() && *w == Cell::Unknown),
            }
        })
    }
}

/// The bindings of an action's parameters that the beliefs hold: `count` of them side by side, `width` targets each,
/// in the order planning ranks them.
struct Bindings {
    targets: Vec<Label>,
    width: usize,
    count: usize,
    truncated: bool,
}

impl Bindings {
    fn get(&self, i: usize) -> &[Label] {
        &self.targets[i * self.width..(i + 1) * self.width]
    }
}

fn bindings(action: &CompiledAction, beliefs: &BeliefStore, at: Whereabouts, space: &LabelSpace) -> Bindings {
    let mut out = Bindings { targets: Vec::new(), width: 0, count: 1, truncated: false };
    for p in &action.params {
        let mut candidates: Vec<Label> = beliefs.subjects_holding(p.believed, p.equals.as_ref()).filter(|c| p.admits_also(beliefs, *c, at)).collect();
        // Canonical order: by the candidates' text.
        candidates.sort_by_key(|c| space.rank(*c));
        if let Some(rank) = &p.rank {
            let score = |c: &Label| -> Option<i64> {
                let key = match rank {
                    Rank::Predicate(predicate) => Some(FactKey::new(*c, *predicate)),
                    Rank::Text(r) => find_fact_key(&format!("{}.{r}", space.name(*c)), space).filter(|k| k.subject().is_some()),
                };
                key.and_then(|key| beliefs.row(key)).and_then(|row| row.value.as_int())
            };
            // Stable: equal ranks keep canonical order.
            candidates.sort_by_cached_key(|c| std::cmp::Reverse(score(c)));
        }
        let width = out.width + 1;
        let mut next = Bindings { targets: Vec::with_capacity(width * (out.count * candidates.len()).min(MAX_GROUNDINGS_PER_ACTION)), width, count: 0, truncated: out.truncated };
        'outer: for b in 0..out.count {
            for c in &candidates {
                if next.count >= MAX_GROUNDINGS_PER_ACTION {
                    next.truncated = true;
                    break 'outer;
                }
                next.targets.extend_from_slice(out.get(b));
                next.targets.push(*c);
                next.count += 1;
            }
        }
        out = next;
    }
    out
}

/// Text with each `{parameter}` in it replaced by its target, each in turn and nothing inside what took its place.
fn fill(text: &str, def: &AgentActionDef, targets: &[Label], space: &LabelSpace) -> String {
    let mut out = text.to_string();
    for (p, target) in def.parameters.iter().zip(targets) {
        let target = space.name(*target);
        let mut from = 0;
        while let Some(at) = out[from..].find('{').map(|i| from + i) {
            from = at + 1;
            if out[from..].strip_prefix(p.name.as_str()).map_or(false, |rest| rest.starts_with('}')) {
                out.replace_range(at..=from + p.name.len(), target);
                from = at + target.len();
            }
        }
    }
    out
}

/// The conditions with the action bound to `targets`: each fact once, the last to name a fact having the last word
/// (as text keys in a map did).
fn resolve(conds: &[Cond], def: &AgentActionDef, targets: &[Label], types: &FactTypes, space: &mut LabelSpace, out: &mut Vec<(FactKey, Cell)>) {
    out.clear();
    for cond in conds {
        let key = match &cond.key {
            KeyRef::Fixed(key) => *key,
            KeyRef::Param { param, predicate } => FactKey::new(targets[*param], *predicate),
            KeyRef::Text(text) => {
                let filled = fill(text, def, targets, space);
                fact_key(&filled, space)
            }
        };
        let want = match &cond.want {
            WantRef::Cell(cell) => cell.clone(),
            WantRef::Param(param) => Cell::Label(targets[*param]),
            WantRef::Text(Value::Str(text)) => {
                let filled = fill(text, def, targets, space);
                types.cell(key.predicate(), &Value::Str(filled.as_str().into()), space)
            }
            WantRef::Text(other) => types.cell(key.predicate(), other, space),
        };
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = want,
            None => out.push((key, want)),
        }
    }
}

/// The bytes of a grounded action's id, `id?name=value&...`, without building it.
fn id_bytes<'a>(def: &'a AgentActionDef, targets: &'a [Label], space: &'a LabelSpace) -> impl Iterator<Item = u8> + 'a {
    def.id.bytes().chain(def.parameters.iter().zip(targets).enumerate().flat_map(move |(i, (p, target))| {
        std::iter::once(if i == 0 { b'?' } else { b'&' }).chain(p.name.bytes()).chain(std::iter::once(b'=')).chain(space.name(*target).bytes())
    }))
}

/// The id of the grounding that binds the parameters, in order, to `targets`.
fn id_text(def: &AgentActionDef, targets: &[Label], space: &LabelSpace) -> String {
    String::from_utf8(id_bytes(def, targets, space).collect()).expect("made of text")
}

/// One action bound to its targets, as the search is given it.
struct Grounded {
    /// Its definition's place among the actions.
    def: usize,
    /// Where its targets start in the flat list.
    targets: usize,
    step: Step,
    needs: Vec<(FactKey, Cell)>,
}

/// The places and value numbers of a search: each fact the goal or an action speaks of has a place, each value a
/// number.
#[derive(Default)]
struct Numbers {
    places: KeyMap<FactKey, usize>,
    values: KeyMap<Cell, u32>,
}

impl Numbers {
    fn place(&mut self, key: FactKey) -> usize {
        let next = self.places.len();
        *self.places.entry(key).or_insert(next)
    }

    fn value(&mut self, cell: &Cell) -> u32 {
        if let Some(n) = self.values.get(cell) {
            return *n;
        }
        let next = self.values.len() as u32 + 1;
        self.values.insert(cell.clone(), next);
        next
    }

    fn of(&mut self, facts: &[(FactKey, Cell)]) -> Vec<(usize, u32)> {
        facts.iter().map(|(key, cell)| (self.place(*key), self.value(cell))).collect()
    }
}

/// What the actor's actions say they produce, for ruling out an action that needs what nothing can make so.
#[derive(Default)]
struct Produced {
    facts: KeySet<FactKey>,
    /// `{parameter}.predicate`: the predicate of anything.
    predicates: KeySet<Label>,
    /// Any other pattern: what a fact's text must begin and end with, or (with no end) be.
    patterns: Vec<(String, Option<String>)>,
}

impl Produced {
    fn of<'a>(actions: impl Iterator<Item = &'a CompiledAction>) -> Produced {
        let mut produced = Produced::default();
        for action in actions {
            for cond in &action.makes {
                match &cond.key {
                    KeyRef::Fixed(key) => drop(produced.facts.insert(*key)),
                    KeyRef::Param { predicate, .. } => drop(produced.predicates.insert(*predicate)),
                    KeyRef::Text(made) => match (made.find('{'), made.rfind('}')) {
                        (Some(from), Some(to)) if from < to => produced.patterns.push((made[..from].to_string(), Some(made[to + 1..].to_string()))),
                        _ => produced.patterns.push((made.to_string(), None)),
                    },
                }
            }
        }
        produced
    }

    fn could_make(&self, key: FactKey, space: &LabelSpace) -> bool {
        if self.facts.contains(&key) || (key.subject().is_some() && self.predicates.contains(&key.predicate())) {
            return true;
        }
        if self.patterns.is_empty() {
            return false;
        }
        let text = fact_text(key, space);
        self.patterns.iter().any(|(begin, end)| match end {
            Some(end) => text.starts_with(begin.as_str()) && text.ends_with(end.as_str()),
            None => *begin == text,
        })
    }
}

/// What the actor takes to be so of `key` before it acts: where it is, or what it believes.
/// Whether every fact of `desired` is so in what the actor believes, as the search reads its start: the goal is
/// met, and the search would answer with a plan of no steps. Nothing is named: where the actor is, if that is a
/// name the label space does not hold, is not known here and the answer is no.
pub(crate) fn holds(agent: &AgentRecord, beliefs: &BeliefStore, desired: &[(FactKey, Cell)]) -> bool {
    let space = beliefs.labels().read();
    let location = match agent.location.as_ref() {
        None => None,
        Some(place) => {
            let Some(key) = find_fact_key(crate::vocabulary::LOCATION_FACT, &space) else { return false };
            let Some(cell) = beliefs.types().find_cell(key.predicate(), &Value::Str(place.as_str().into()), &space) else { return false };
            Some((key, cell))
        }
    };
    desired.iter().all(|(key, want)| {
        let held = believed_cell(*key, beliefs, &location);
        !held.is_absent() && held == want
    })
}

fn believed_cell<'a>(key: FactKey, beliefs: &'a BeliefStore, location: &'a Option<(FactKey, Cell)>) -> &'a Cell {
    match location {
        Some((at, cell)) if *at == key => cell,
        _ => beliefs.cell(key),
    }
}

/// Plans a minimum-cost action sequence from what the actor believes (spec 10.2; V-005, V-006, V-007), within
/// `window` when one is given (spec 10.1; AN-06). `actions` are the compiled forms of `defs`, place for place, in
/// the label space of `beliefs`. The second value names the definitions whose candidates were cut at
/// [`MAX_GROUNDINGS_PER_ACTION`]; the third is the search's node expansions.
///
/// Holds the label space for the whole of the planning: nothing here may ask `beliefs` for anything by text.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal_id: &str,
    desired: &[(FactKey, Cell)],
    defs: &[AgentActionDef],
    actions: &[CompiledAction],
    excluded: &BTreeSet<String>,
    max_expansions: u64,
    window: Option<(TemporalConstraint, Tick)>,
) -> Result<(std::result::Result<ActivePlan, GoapOutcome>, Vec<String>, u64)> {
    let (result, cut, work) = plan_made(agent, beliefs, goal_id, desired, defs, actions, excluded, max_expansions, window)?;
    let result = result.map(|(mut plan, made)| {
        let space = beliefs.labels().read();
        plan.dependencies = made.rests.iter().map(|key| fact_text(*key, &space)).collect();
        plan
    });
    Ok((result, cut, work))
}

/// As [`plan`], for the kernel: the plan's steps in text, since a step's text is its name, and beside them what the
/// search already knows of each step (its action and targets) and the facts the plan rests on, as keys. The plan's
/// `dependencies` are left empty: whoever wants them in text has the keys.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_made(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    goal_id: &str,
    desired: &[(FactKey, Cell)],
    defs: &[AgentActionDef],
    actions: &[CompiledAction],
    excluded: &BTreeSet<String>,
    max_expansions: u64,
    window: Option<(TemporalConstraint, Tick)>,
) -> Result<(std::result::Result<(ActivePlan, crate::plan::Made), GoapOutcome>, Vec<String>, u64)> {
    let types = beliefs.types().clone();
    beliefs.labels().write(|space| {
        let at = Whereabouts::of(agent.location.as_deref(), space);
        let location: Option<(FactKey, Cell)> = agent.location.as_ref().map(|loc| {
            let key = fact_key(crate::vocabulary::LOCATION_FACT, space);
            (key, types.cell(key.predicate(), &Value::Str(loc.as_str().into()), space))
        });
        let able: Vec<usize> = (0..defs.len()).filter(|i| defs[*i].required_capabilities.iter().all(|c| agent.capabilities.contains(c))).collect();
        let produced = Produced::of(able.iter().map(|i| &actions[*i]));
        // An action that needs what is not so, and that no action can make so, is one no search would take.
        let ruled_out = |key: FactKey, want: &Cell, space: &LabelSpace| believed_cell(key, beliefs, &location) != want && !produced.could_make(key, space);

        let mut cut: Vec<String> = Vec::new();
        let mut targets: Vec<Label> = Vec::new();
        let mut grounded: Vec<Grounded> = Vec::new();
        let mut numbers = Numbers::default();
        let goal = numbers.of(desired);
        let (mut needs, mut makes) = (Vec::new(), Vec::new());
        for i in able {
            let (def, action) = (&defs[i], &actions[i]);
            let found = bindings(action, beliefs, at, space);
            if found.truncated {
                cut.push(def.id.clone());
            }
            // An action of negative cost is left for the search to refuse.
            let prune = action.cost >= 0;
            // What it needs whatever it is bound to comes first, and settles most actions before any is bound.
            if prune && action.needs.iter().any(|c| matches!((&c.key, &c.want), (KeyRef::Fixed(key), WantRef::Cell(want)) if ruled_out(*key, want, space))) {
                continue;
            }
            let cooling = !excluded.is_empty() && excluded.iter().any(|e| crate::motivation::grounded_action(e) == def.id);
            for b in 0..found.count {
                let bound = found.get(b);
                resolve(&action.needs, def, bound, &types, space, &mut needs);
                if prune && needs.iter().any(|(key, want)| ruled_out(*key, want, space)) {
                    continue;
                }
                if cooling && excluded.contains(&id_text(def, bound, space)) {
                    continue;
                }
                resolve(&action.makes, def, bound, &types, space, &mut makes);
                // Ranked parameters break ties between equally good plans: costs are scaled by RANK_SCALE and a
                // ranked grounding adds its position (below RANK_SCALE), so a base cost difference always outweighs
                // rank.
                let cost = action.cost.wrapping_mul(RANK_SCALE).wrapping_add(if action.ranked { b as i64 } else { 0 });
                let step = Step { needs: numbers.of(&needs), makes: numbers.of(&makes), cost, duration: action.duration };
                grounded.push(Grounded { def: i, targets: targets.len(), step, needs: needs.clone() });
                targets.extend_from_slice(bound);
            }
        }
        let bound_of = |g: &Grounded| &targets[g.targets..g.targets + defs[g.def].parameters.len()];
        let negative = |g: &Grounded| nexus::NexusError::new(nexus::ErrorCode::InvalidSchema, format!("GOAP action {} has negative cost {}", id_text(&defs[g.def], bound_of(g), space), g.step.cost));
        if let Some((tc, start)) = window {
            if !tc.feasible(start, 0) {
                return Ok((Err(GoapOutcome::ProvenInfeasible { expansions: 0 }), cut, 0));
            }
        } else if let Some(g) = grounded.iter().find(|g| g.step.cost < 0) {
            return Err(negative(g));
        }
        // The search takes its actions in the order of their ids' text, which is the order equal plans are told
        // apart by.
        let mut order: Vec<usize> = (0..grounded.len()).collect();
        order.sort_by(|a, b| {
            let (a, b) = (&grounded[*a], &grounded[*b]);
            if a.def == b.def && defs[a.def].parameters.is_empty() {
                return Ordering::Equal;
            }
            id_bytes(&defs[a.def], bound_of(a), space).cmp(id_bytes(&defs[b.def], bound_of(b), space))
        });
        if window.is_some() {
            if let Some(g) = order.iter().map(|i| &grounded[*i]).find(|g| g.step.cost < 0) {
                return Err(negative(g));
            }
        }
        let mut start = vec![0u32; numbers.places.len()];
        let places: Vec<(FactKey, usize)> = numbers.places.iter().map(|(key, place)| (*key, *place)).collect();
        for (key, place) in places {
            let held = believed_cell(key, beliefs, &location);
            if !held.is_absent() {
                start[place] = numbers.value(held);
            }
        }
        let steps: Vec<Step> = order.iter().map(|i| grounded[*i].step.clone()).collect();
        let mut search = GoapSearch::numbered(start, goal, steps, window);
        let found = search.advance(max_expansions);
        let work = found.expansions();
        let result = match found {
            Found::Solved { path, cost, .. } => {
                let taken: Vec<&Grounded> = path.iter().map(|i| &grounded[order[*i as usize]]).collect();
                let steps = taken.iter().map(|g| id_text(&defs[g.def], bound_of(g), space)).collect();
                let bounds = taken.iter().map(|g| crate::plan::Bound { def: g.def, targets: bound_of(g).to_vec(), exact: true }).collect();
                let mut rests: Vec<FactKey> = taken.iter().flat_map(|g| g.needs.iter().map(|(key, _)| *key)).collect();
                rests.sort_unstable();
                rests.dedup();
                Ok((ActivePlan { goal_id: goal_id.to_string(), steps, next_step: 0, cost: cost / RANK_SCALE, dependencies: BTreeSet::new(), valid: true }, crate::plan::Made { bounds, rests }))
            }
            Found::ProvenInfeasible { expansions } => Err(GoapOutcome::ProvenInfeasible { expansions }),
            Found::BudgetExhausted { expansions } => Err(GoapOutcome::BudgetExhausted { expansions }),
        };
        Ok((result, cut, work))
    })
}

/// Whether the remaining steps of a plan, taken in order from what the actor believes, can each be carried out and
/// leave `desired` so (spec 10.3: "Reuse the valid suffix when possible"). It says of bound steps what
/// `motivation::check_steps` says of steps in text, by the same reasons: each step is an action the actor is offered
/// and able for, is not cooling down (`excluded`), is still one of its action's groundings (within the same
/// candidate limit), and has its preconditions met where the steps before leave the actor. `actions` are the compiled
/// forms of `defs`, place for place. When it holds: what the kernel keeps of the steps as a plan of their own (each
/// step's binding, and the facts the steps rest on), their cost and how long they take.
pub(crate) fn check_bound(
    agent: &AgentRecord,
    beliefs: &BeliefStore,
    desired: &[(FactKey, Cell)],
    defs: &[AgentActionDef],
    actions: &[CompiledAction],
    excluded: &BTreeSet<String>,
    steps: &[crate::plan::Step],
) -> std::result::Result<(crate::plan::Made, i64, Tick), &'static str> {
    let types = beliefs.types().clone();
    beliefs.labels().write(|space| {
        let at = Whereabouts::of(agent.location.as_deref(), space);
        let location: Option<(FactKey, Cell)> = agent.location.as_ref().map(|loc| {
            let key = fact_key(crate::vocabulary::LOCATION_FACT, space);
            (key, types.cell(key.predicate(), &Value::Str(loc.as_str().into()), space))
        });
        // What the steps so far make so, the latest last: it has the last word on a fact over what was believed.
        let mut made: Vec<(FactKey, Cell)> = Vec::new();
        let holds = |made: &[(FactKey, Cell)], key: FactKey, want: &Cell| match made.iter().rev().find(|(k, _)| *k == key) {
            Some((_, cell)) => cell == want,
            None => {
                let held = believed_cell(key, beliefs, &location);
                !held.is_absent() && held == want
            }
        };
        let (mut needs, mut makes) = (Vec::new(), Vec::new());
        let (mut bounds, mut rests, mut cost, mut duration) = (Vec::with_capacity(steps.len()), Vec::new(), 0i64, 0i64);
        for step in steps {
            // A binding made against other actions than these (the content changed since) is not one of these.
            let Some(bound) = step.bound.as_ref().filter(|b| defs.get(b.def).is_some_and(|def| def.id == crate::motivation::grounded_action(&step.text))) else {
                return Err("UNKNOWN_ACTION");
            };
            let (def, action) = (&defs[bound.def], &actions[bound.def]);
            if !def.required_capabilities.iter().all(|c| agent.capabilities.contains(c)) {
                return Err("MISSING_CAPABILITY");
            }
            if excluded.contains(&step.text) {
                return Err("COOLING_DOWN");
            }
            let grounded = bound.exact && (action.params.is_empty() || {
                let found = bindings(action, beliefs, at, space);
                (0..found.count).any(|b| found.get(b) == bound.targets.as_slice())
            });
            if !grounded {
                return Err("UNBELIEVED_BINDING");
            }
            resolve(&action.needs, def, &bound.targets, &types, space, &mut needs);
            if !needs.iter().all(|(key, want)| holds(&made, *key, want)) {
                return Err("PRECONDITION");
            }
            resolve(&action.makes, def, &bound.targets, &types, space, &mut makes);
            made.append(&mut makes);
            rests.extend(needs.iter().map(|(key, _)| *key));
            cost = cost.saturating_add(def.cost);
            duration = duration.saturating_add(def.duration_ticks.max(0));
            bounds.push(bound.clone());
        }
        if !desired.iter().all(|(key, want)| holds(&made, *key, want)) {
            return Err("GOAL_NOT_REACHED");
        }
        rests.sort_unstable();
        rests.dedup();
        Ok((crate::plan::Made { bounds, rests }, cost, duration))
    })
}

/// The planning actions a definition yields for an actor's beliefs, in text: one for each binding of its parameters,
/// in the order planning ranks them, and whether the candidates were cut. For a caller that reads a grounding; the
/// planner builds none of this.
pub fn ground_text(def: &AgentActionDef, beliefs: &BeliefStore, location: Option<&str>, only: Option<&str>) -> (Vec<GoapAction>, bool) {
    let types = beliefs.types().clone();
    beliefs.labels().write(|space| {
        let action = CompiledAction::compile(def, &types, space);
        let found = bindings(&action, beliefs, Whereabouts::of(location, space), space);
        let (mut needs, mut makes) = (Vec::new(), Vec::new());
        let mut out = Vec::new();
        for b in 0..found.count {
            let bound = found.get(b);
            let id = id_text(def, bound, space);
            if only.is_some_and(|step| step != id) {
                continue;
            }
            resolve(&action.needs, def, bound, &types, space, &mut needs);
            resolve(&action.makes, def, bound, &types, space, &mut makes);
            let text = |facts: &[(FactKey, Cell)], space: &LabelSpace| -> GoapState { facts.iter().map(|(key, cell)| (fact_text(*key, space).as_str().into(), cell.value_or_unknown(space))).collect() };
            out.push(GoapAction { id, cost: def.cost, preconditions: text(&needs, space), effects: text(&makes, space) });
            if only.is_some() {
                break;
            }
        }
        (out, found.truncated)
    })
}

/// Immutable decision data shared by actors of a profile.
#[derive(Clone, Default)]
pub(crate) struct Program {
    pub goals: nexus::Shared<Vec<GoalDef>>,
    pub defs: nexus::Shared<Vec<AgentActionDef>>,
    pub conditions: nexus::Shared<Vec<CompiledGoal>>,
    pub actions: nexus::Shared<Vec<CompiledAction>>,
    pub layout: std::sync::Arc<crate::beliefs::Columns>,
}

impl Program {
    pub fn compile(goals: Vec<GoalDef>, defs: Vec<AgentActionDef>, completion: &std::collections::BTreeMap<String, GoapState>, types: &FactTypes, space: &mut LabelSpace) -> Self {
        let mut conditions: Vec<_> = goals.iter().map(|g| CompiledGoal::compile(g, completion.get(&g.id), types, space)).collect();
        let actions = compile_actions(&defs, types, space);
        let mut layout = crate::beliefs::Columns::default();
        let mut slot = |key| {
            let n = layout.slots.len();
            *layout.slots.entry(key).or_insert(n)
        };
        for g in &mut conditions {
            for tests in [&mut g.eligibility, &mut g.desired].into_iter().chain(&mut g.completion) {
                tests.columns = tests.facts.iter().map(|(key,_)| slot(*key)).collect();
            }
            for (term,_) in &g.terms {
                if let TermInput::Belief(Some(key)) | TermInput::Through(key, _) = term { slot(*key); }
            }
        }
        for action in &actions {
            for c in action.needs.iter().chain(&action.makes) {
                if let KeyRef::Fixed(key) = c.key { slot(key); }
            }
        }
        let layout = std::sync::Arc::new(layout);
        for g in &mut conditions {
            for tests in [&mut g.eligibility, &mut g.desired].into_iter().chain(&mut g.completion) {
                tests.layout = Some(layout.clone());
            }
        }
        Self { goals: goals.into(), defs: defs.into(), actions: actions.into(), conditions: conditions.into(), layout }
    }
}

#[cfg(test)]
mod through_tests {
    use super::*;

    /// A fact that names somebody names them whether it is declared as a reference or as free text.
    #[test]
    fn a_weight_reads_whoever_is_named_in_either_form() {
        for text in [false, true] {
            let labels = nexus::Labels::default();
            let across = labels.intern("across");
            let types = std::sync::Arc::new(FactTypes { text: text.then_some(across).into_iter().collect() });
            let mut held = BeliefStore::in_space(labels.clone(), types.clone(), 8);
            for (subject, predicate, value) in [("agent", "across", nexus::Value::from("c:1")), ("c:1", "trust", 700.into()), ("c:2", "trust", 10.into())] {
                held.observe(crate::beliefs::Observation { recipient: "agent:a".into(), subject: subject.into(), predicate: predicate.into(), value, tick: 1, source: "t".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null });
            }
            let def = GoalDef::from_value(&nexus::json::parse(r#"{"id": "g", "desired_state": {"agent.done": true}, "terms": [{"input": {"belief": "{agent.across}.trust"}, "weight": 1000}]}"#).unwrap()).unwrap();
            let goal = labels.write(|space| CompiledGoal::compile(&def, None, &types, space));
            let actor = AgentRecord::new("agent:a", "t:any");
            assert_eq!((goal.utility(&actor, &held), def.breakdown(&actor, &held).utility), (700, 700), "text: {text}");
        }
    }
}
