//! Loadable agent content: need rules, goals, actions, inference rules and an initial cast, as data.
//!
//! An `AgentPackage` is everything a kernel needs to start a population without host code: definitions in the
//! kernel's own terms, the agents that exist at tick 0, and what each of them believes at the start. A package
//! validates itself with the same rules the kernel will run it by, and `instantiate` returns a started kernel.

use crate::beliefs::{BeliefDecayRule, InferenceRule, Observation, PerceptionRecipients, PerceptionRule, PerceptionSource, Repeat};
use crate::kernel::{AnimusKernel, KernelConfig};
use crate::motivation::{ActionParam, AgentActionDef, ArchetypeProfile, GoalDef, NeedRule, RetryPolicy, UtilityInput, UtilityTerm};
use crate::types::{AgentRecord, FidelityProfile};
use nexus::message::{req_int, req_str};
use nexus::{json, ErrorCode, NexusError, Result, Value};
use crate::reference::GoapState;
use std::collections::{BTreeMap, BTreeSet};

pub const PACKAGE_FORMAT: &str = "animus.agent_package";
pub const PACKAGE_FORMAT_VERSION: i64 = 1;
/// Source recorded on beliefs an agent starts with.
pub const INITIAL_BELIEF_SOURCE: &str = "package:initial";

fn int(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key).and_then(Value::as_int).unwrap_or(default)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn state(v: &Value, key: &str) -> Result<GoapState> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(GoapState::new()),
        Some(Value::Map(m)) => Ok(m.clone().into_inner()),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("{key} must be a map of fact to value"))),
    }
}

fn str_list<'a>(items: impl IntoIterator<Item = &'a String>) -> Value {
    Value::List(items.into_iter().map(|s| s.as_str().into()).collect())
}

/// Splits a fact key (`subject.predicate`) at its last dot, the way beliefs are keyed for planning.
pub fn split_fact(key: &str) -> Option<(&str, &str)> {
    key.rsplit_once('.').filter(|(s, p)| !s.is_empty() && !p.is_empty())
}

impl NeedRule {
    pub fn to_value(&self) -> Value {
        Value::map([("need", self.need.as_str().into()), ("rate_per_tick", self.rate_per_tick.into()), ("threshold", self.threshold.into())])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(NeedRule { need: req_str(v, "need")?, rate_per_tick: req_int(v, "rate_per_tick")?, threshold: int(v, "threshold", 0) })
    }
}

impl GoalDef {
    pub fn to_value(&self) -> Value {
        // Fields added after format version 1 are written only when set, so earlier packages keep their hash.
        let mut v = Value::map([
            ("id", self.id.as_str().into()),
            ("priority_class", self.priority_class.into()),
            ("urgency", self.urgency.into()),
            ("preference", self.preference.into()),
            ("obligation", self.obligation.into()),
            ("expected_benefit", self.expected_benefit.into()),
            ("estimated_cost", self.estimated_cost.into()),
            ("risk", self.risk.into()),
            ("desired_state", Value::Map(self.desired_state.clone().into())),
            ("min_commitment_ticks", self.min_commitment_ticks.into()),
            ("interruptible", self.interruptible.into()),
            ("need_trigger", self.need_trigger.as_ref().map_or(Value::Null, |(n, min)| Value::map([("need", n.as_str().into()), ("min", (*min).into())]))),
        ]);
        if let Value::Map(m) = &mut v {
            if !self.eligibility.is_empty() {
                m.insert("eligibility".into(), Value::Map(self.eligibility.clone().into()));
            }
            if !self.terms.is_empty() {
                let terms = self
                    .terms
                    .iter()
                    .map(|t| {
                        let input = match &t.input {
                            UtilityInput::Need(n) => Value::map([("need", n.as_str().into())]),
                            UtilityInput::Preference(n) => Value::map([("preference", n.as_str().into())]),
                            UtilityInput::Belief(n) => Value::map([("belief", n.as_str().into())]),
                        };
                        Value::map([("input", input), ("weight", t.weight.into())])
                    })
                    .collect();
                m.insert("terms".into(), Value::List(terms));
            }
        }
        v
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let need_trigger = match v.get("need_trigger") {
            None | Some(Value::Null) => None,
            Some(t) => Some((req_str(t, "need")?, int(t, "min", 0))),
        };
        Ok(GoalDef {
            id: req_str(v, "id")?,
            priority_class: int(v, "priority_class", 0),
            urgency: int(v, "urgency", 0),
            preference: int(v, "preference", 0),
            obligation: int(v, "obligation", 0),
            expected_benefit: int(v, "expected_benefit", 0),
            estimated_cost: int(v, "estimated_cost", 0),
            risk: int(v, "risk", 0),
            desired_state: state(v, "desired_state")?,
            min_commitment_ticks: int(v, "min_commitment_ticks", 0),
            interruptible: v.get("interruptible").and_then(Value::as_bool).unwrap_or(true),
            need_trigger,
            eligibility: if v.get("eligibility").is_some() { state(v, "eligibility")? } else { GoapState::new() },
            terms: {
                let mut terms = Vec::new();
                for t in v.get("terms").and_then(Value::as_list).unwrap_or(&[]) {
                    let input = t.get("input").ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "a utility term needs an input"))?;
                    let input = if let Some(n) = input.get("need").and_then(Value::as_str) {
                        UtilityInput::Need(n.into())
                    } else if let Some(n) = input.get("preference").and_then(Value::as_str) {
                        UtilityInput::Preference(n.into())
                    } else if let Some(n) = input.get("belief").and_then(Value::as_str) {
                        UtilityInput::Belief(n.into())
                    } else {
                        return Err(NexusError::new(ErrorCode::InvalidSchema, "a utility term input is one of need, preference or belief"));
                    };
                    terms.push(UtilityTerm { input, weight: int(t, "weight", 0) });
                }
                terms
            },
        })
    }
}

impl AgentActionDef {
    pub fn to_value(&self) -> Value {
        let mut v = Value::map([
            ("id", self.id.as_str().into()),
            ("preconditions", Value::Map(self.preconditions.clone().into())),
            ("predicted_effects", Value::Map(self.predicted_effects.clone().into())),
            ("cost", self.cost.into()),
            ("duration_ticks", self.duration_ticks.into()),
            ("required_capabilities", str_list(&self.required_capabilities)),
            ("required_reservations", str_list(&self.required_reservations)),
            ("interruptible", self.interruptible.into()),
        ]);
        if let (Value::Map(m), false) = (&mut v, self.parameters.is_empty()) {
            let params = self
                .parameters
                .iter()
                .map(|p| {
                    let mut f = vec![("name", p.name.as_str().into()), ("believed", p.believed.as_str().into())];
                    if let Some(e) = &p.equals {
                        f.push(("equals", e.clone()));
                    }
                    if let Some(r) = &p.rank_by {
                        f.push(("rank_by", r.as_str().into()));
                    }
                    if !p.also.is_empty() {
                        f.push(("also", Value::Map(p.also.iter().map(|(k, v)| (k.into(), v.clone())).collect())));
                    }
                    Value::map(f)
                })
                .collect();
            m.insert("parameters".into(), Value::List(params));
        }
        v
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let mut parameters = Vec::new();
        for p in v.get("parameters").and_then(Value::as_list).unwrap_or(&[]) {
            parameters.push(ActionParam { name: req_str(p, "name")?, believed: req_str(p, "believed")?, equals: p.get("equals").cloned(), rank_by: p.get("rank_by").and_then(Value::as_str).map(str::to_string), also: p.get("also").and_then(Value::as_map).map(|m| m.iter().map(|(k, v)| (k.into(), v.clone())).collect()).unwrap_or_default() });
        }
        Ok(AgentActionDef {
            parameters,
            id: req_str(v, "id")?,
            preconditions: state(v, "preconditions")?,
            predicted_effects: state(v, "predicted_effects")?,
            cost: int(v, "cost", 1),
            duration_ticks: int(v, "duration_ticks", 1),
            required_capabilities: strings(v, "required_capabilities").into_iter().collect(),
            required_reservations: strings(v, "required_reservations"),
            
            interruptible: v.get("interruptible").and_then(Value::as_bool).unwrap_or(true),
        })
    }
}

fn fact_value(subject: &str, predicate: &str, value: &Value) -> Value {
    Value::map([("subject", subject.into()), ("predicate", predicate.into()), ("value", value.clone())])
}

impl InferenceRule {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("id", self.id.as_str().into()),
            ("premises", Value::List(self.premises.iter().map(|(s, p, v)| fact_value(s, p, v)).collect())),
            ("output", fact_value(&self.output_subject, &self.output_predicate, &self.output_value)),
            ("confidence_factor", self.confidence_factor.into()),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let fact = |f: &Value| -> Result<(String, String, Value)> { Ok((req_str(f, "subject")?, req_str(f, "predicate")?, f.get("value").cloned().unwrap_or(Value::Bool(true)))) };
        let premises = v.get("premises").and_then(Value::as_list).unwrap_or(&[]).iter().map(fact).collect::<Result<Vec<_>>>()?;
        let (output_subject, output_predicate, output_value) = fact(nexus::message::req(v, "output")?)?;
        Ok(InferenceRule { id: req_str(v, "id")?, premises, output_subject, output_predicate, output_value, confidence_factor: int(v, "confidence_factor", 1000) })
    }
}

/// One thing an agent believes when the package starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitialBelief {
    pub subject: String,
    pub predicate: String,
    pub value: Value,
    pub confidence: i64,
}

/// An agent that exists at tick 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSpec {
    pub id: String,
    pub archetype: String,
    pub location: Option<String>,
    pub needs: BTreeMap<String, i64>,
    pub capabilities: BTreeSet<String>,
    pub memberships: BTreeSet<String>,
    pub preferences: BTreeMap<String, i64>,
    pub beliefs: Vec<InitialBelief>,
}

fn int_map(v: &Value, key: &str) -> BTreeMap<String, i64> {
    v.get(key).and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, x)| x.as_int().map(|i| (k.into(), i))).collect()).unwrap_or_default()
}

impl AgentSpec {
    pub fn to_value(&self) -> Value {
        let ints = |m: &BTreeMap<String, i64>| Value::Map(m.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect());
        Value::map([
            ("id", self.id.as_str().into()),
            ("archetype", self.archetype.as_str().into()),
            ("location", self.location.as_deref().map_or(Value::Null, Value::from)),
            ("needs", ints(&self.needs)),
            ("capabilities", str_list(&self.capabilities)),
            ("memberships", str_list(&self.memberships)),
            ("preferences", ints(&self.preferences)),
            (
                "beliefs",
                Value::List(
                    self.beliefs
                        .iter()
                        .map(|b| Value::map([("subject", b.subject.as_str().into()), ("predicate", b.predicate.as_str().into()), ("value", b.value.clone()), ("confidence", b.confidence.into())]))
                        .collect(),
                ),
            ),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let beliefs = v
            .get("beliefs")
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .map(|b| Ok(InitialBelief { subject: req_str(b, "subject")?, predicate: req_str(b, "predicate")?, value: b.get("value").cloned().unwrap_or(Value::Bool(true)), confidence: int(b, "confidence", 1000) }))
            .collect::<Result<Vec<_>>>()?;
        Ok(AgentSpec {
            id: req_str(v, "id")?,
            archetype: v.get("archetype").and_then(Value::as_str).unwrap_or("agent").to_string(),
            location: v.get("location").and_then(Value::as_str).map(str::to_string),
            needs: int_map(v, "needs"),
            capabilities: strings(v, "capabilities").into_iter().collect(),
            memberships: strings(v, "memberships").into_iter().collect(),
            preferences: int_map(v, "preferences"),
            beliefs,
        })
    }

    pub fn record(&self) -> AgentRecord {
        let mut a = AgentRecord::new(&self.id, &self.archetype);
        a.location = self.location.clone();
        a.needs = self.needs.clone();
        a.capabilities = self.capabilities.clone();
        a.memberships = self.memberships.clone();
        a.preferences = self.preferences.clone();
        a
    }
}

/// A problem found in a package, with the definition it belongs to (`goals/<id>`, `actions/<id>`, `agents/<id>`...).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentIssue {
    pub error: bool,
    pub path: String,
    pub message: String,
}

fn source_value(s: &PerceptionSource) -> Value {
    match s {
        PerceptionSource::EventSubject => Value::map([("event_subject", true.into())]),
        PerceptionSource::Payload(p) => Value::map([("payload", p.as_str().into())]),
        PerceptionSource::Literal(v) => Value::map([("value", v.clone())]),
    }
}

fn source_from(v: Option<&Value>, what: &str) -> Result<PerceptionSource> {
    let v = v.ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("a perception rule needs {what}")))?;
    if let Some(p) = v.get("payload").and_then(Value::as_str) {
        Ok(PerceptionSource::Payload(p.into()))
    } else if let Some(x) = v.get("value") {
        Ok(PerceptionSource::Literal(x.clone()))
    } else if v.get("event_subject").is_some() {
        Ok(PerceptionSource::EventSubject)
    } else {
        Err(NexusError::new(ErrorCode::InvalidSchema, format!("{what} is one of payload, value or event_subject")))
    }
}

/// A sensor rule in the package format (spec 8).
pub fn perception_to_value(r: &PerceptionRule) -> Value {
    let mut v = Value::map([
        ("id", r.id.as_str().into()),
        ("event_type", r.event_type.as_str().into()),
        ("subject", source_value(&r.subject)),
        ("predicate", source_value(&r.predicate)),
        ("value", source_value(&r.value)),
        ("confidence", r.confidence.into()),
        ("confidence_from", r.confidence_from.as_deref().map_or(Value::Null, Value::from)),
        (
            "recipients",
            match &r.recipients {
                PerceptionRecipients::Visible => "visible".into(),
                PerceptionRecipients::Payload(p) => Value::map([("payload", p.as_str().into())]),
            },
        ),
        ("expires_after", r.expires_after.map_or(Value::Null, Value::from)),
        ("evidence_fields", Value::List(r.evidence_fields.iter().map(|f| f.as_str().into()).collect())),
    ]);
    // Written only when the rule says other than the default, so a package without it keeps its hash.
    if r.repeat == Repeat::Ignore {
        if let Value::Map(m) = &mut v {
            m.insert("repeat".into(), "ignore".into());
        }
    }
    v
}

pub fn perception_from_value(v: &Value) -> Result<PerceptionRule> {
    let recipients = match v.get("recipients") {
        None => PerceptionRecipients::Visible,
        Some(Value::Str(s)) if s == "visible" => PerceptionRecipients::Visible,
        Some(r) => PerceptionRecipients::Payload(
            r.get("payload").and_then(Value::as_str).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "recipients is visible or {payload: path}"))?.into(),
        ),
    };
    Ok(PerceptionRule {
        id: req_str(v, "id")?,
        event_type: req_str(v, "event_type")?,
        subject: source_from(v.get("subject"), "subject")?,
        predicate: source_from(v.get("predicate"), "predicate")?,
        value: source_from(v.get("value"), "value")?,
        confidence: int(v, "confidence", 1000),
        confidence_from: v.get("confidence_from").and_then(Value::as_str).map(str::to_string),
        recipients,
        expires_after: v.get("expires_after").and_then(Value::as_int),
        evidence_fields: strings(v, "evidence_fields"),
        repeat: match v.get("repeat") {
            None | Some(Value::Null) => Repeat::Remember,
            Some(Value::Str(s)) if s == "remember" => Repeat::Remember,
            Some(Value::Str(s)) if s == "ignore" => Repeat::Ignore,
            Some(_) => return Err(NexusError::new(ErrorCode::InvalidSchema, "repeat is remember or ignore")),
        },
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPackage {
    pub package_id: String,
    pub version: String,
    pub seed: u64,
    pub goal_hysteresis: i64,
    /// Ticks a failed grounded action is left out of the agent's plans (spec 9). Written only when not the default.
    pub failure_cooldown_ticks: i64,
    pub max_planning_expansions: u64,
    pub need_rules: Vec<NeedRule>,
    pub goals: Vec<GoalDef>,
    pub actions: Vec<AgentActionDef>,
    pub inference_rules: Vec<InferenceRule>,
    pub agents: Vec<AgentSpec>,
    /// Archetype profiles (spec A6.1); written only when present.
    pub profiles: Vec<ArchetypeProfile>,
    /// Per-agent profile overrides: agent id -> profile id; written only when present.
    pub profile_overrides: BTreeMap<String, String>,
    /// Sensor rules added to the kernel's defaults (spec 8); written only when present.
    pub perception_rules: Vec<PerceptionRule>,
    /// Events that move an estimate an actor holds (addendum A8); written only when present.
    pub learning_rules: Vec<crate::learning::LearningRule>,
    /// Per-action failure cooldowns, overriding `failure_cooldown_ticks` (action id -> ticks; 0 retries at once).
    pub action_failure_cooldowns: BTreeMap<String, i64>,
    /// Separate goal completion predicates (goal id -> predicate map, spec §9.2, tw 408); written on `goals[]`.
    pub goal_completion_predicates: BTreeMap<String, GoapState>,
    /// Bounded goal retry policies (goal id -> retry policy, spec §9.2, tw 408); written on `goals[]`.
    pub goal_retry_policies: BTreeMap<String, RetryPolicy>,
    /// Permitted action executors allow-list (action id -> executor ids, spec §10.1, ARC-007, tw 407); written on `actions[]`.
    pub action_executors: BTreeMap<String, Vec<String>>,
    /// Bounded action retry policies (action id -> retry policy, spec §10.1, tw 407); written on `actions[]`.
    pub action_retry_policies: BTreeMap<String, RetryPolicy>,
    /// How fast each kind of belief fades (spec 8); written only when present.
    pub belief_decay: Vec<BeliefDecayRule>,
    /// How each agent's fidelity profile is chosen (spec 12.1); written only when present.
    pub fidelity: Option<crate::life::FidelityPolicy>,
    /// Groups that assign their members to targets (A5); written only when present.
    pub collectives: Vec<crate::life::CollectiveDef>,
    /// Persistent activities as content (addendum A4.1); written only when present.
    pub activities: Vec<ActivityDefinition>,
    /// Recurring activities as content (addendum A4.4); written only when present.
    pub routines: Vec<RoutineSpec>,
    /// Decision profiles (addendum A6.1, A9): which decision provider decides each stage for a subject, and its
    /// work budget; written only when present.
    pub decision_profiles: Vec<DecisionProfile>,
}

impl AgentPackage {
    pub fn new(package_id: &str, version: &str, seed: u64) -> Self {
        let defaults = KernelConfig::new(package_id, seed);
        AgentPackage {
            package_id: package_id.into(),
            version: version.into(),
            seed,
            goal_hysteresis: defaults.goal_hysteresis,
            failure_cooldown_ticks: defaults.failure_cooldown_ticks,
            max_planning_expansions: defaults.max_planning_expansions,
            need_rules: Vec::new(),
            goals: Vec::new(),
            actions: Vec::new(),
            inference_rules: Vec::new(),
            agents: Vec::new(),
            profiles: Vec::new(),
            profile_overrides: BTreeMap::new(),
            perception_rules: Vec::new(),
            learning_rules: Vec::new(),
            action_failure_cooldowns: BTreeMap::new(),
            goal_completion_predicates: BTreeMap::new(),
            goal_retry_policies: BTreeMap::new(),
            action_executors: BTreeMap::new(),
            action_retry_policies: BTreeMap::new(),
            belief_decay: Vec::new(),
            fidelity: None,
            activities: Vec::new(),
            routines: Vec::new(),
            collectives: Vec::new(),
            decision_profiles: Vec::new(),
        }
    }

    fn body(&self) -> Value {
        let mut v = Value::map([
            ("package_id", self.package_id.as_str().into()),
            ("version", self.version.as_str().into()),
            ("seed", (self.seed as i64).into()),
            ("goal_hysteresis", self.goal_hysteresis.into()),
            ("max_planning_expansions", (self.max_planning_expansions as i64).into()),
            ("need_rules", Value::List(self.need_rules.iter().map(NeedRule::to_value).collect())),
            (
                "goals",
                Value::List(
                    self.goals
                        .iter()
                        .map(|g| {
                            let mut gv = g.to_value();
                            if let Value::Map(m) = &mut gv {
                                if let Some(pred) = self.goal_completion_predicates.get(&g.id).filter(|p| !p.is_empty()) {
                                    m.insert("completion_predicate".into(), Value::Map(pred.clone().into()));
                                }
                                if let Some(rp) = self.goal_retry_policies.get(&g.id) {
                                    m.insert("retry_policy".into(), rp.to_value());
                                }
                            }
                            gv
                        })
                        .collect(),
                ),
            ),
            (
                "actions",
                Value::List(
                    self.actions
                        .iter()
                        .map(|a| {
                            let mut av = a.to_value();
                            if let Value::Map(m) = &mut av {
                                if let Some(execs) = self.action_executors.get(&a.id).filter(|e| !e.is_empty()) {
                                    m.insert("executors".into(), str_list(execs));
                                }
                                if let Some(rp) = self.action_retry_policies.get(&a.id) {
                                    m.insert("retry_policy".into(), rp.to_value());
                                }
                            }
                            av
                        })
                        .collect(),
                ),
            ),
            ("inference_rules", Value::List(self.inference_rules.iter().map(InferenceRule::to_value).collect())),
            ("agents", Value::List(self.agents.iter().map(AgentSpec::to_value).collect())),
        ]);
        if self.failure_cooldown_ticks != crate::kernel::DEFAULT_FAILURE_COOLDOWN {
            if let Value::Map(m) = &mut v {
                m.insert("failure_cooldown_ticks".into(), self.failure_cooldown_ticks.into());
            }
        }
        if let Value::Map(m) = &mut v {
            if !self.profiles.is_empty() {
                let ps = self
                    .profiles
                    .iter()
                    .map(|p| {
                        let ids = |l: &[String]| Value::List(l.iter().map(|s| s.as_str().into()).collect());
                        Value::map([("id", p.id.as_str().into()), ("goals", ids(&p.goals)), ("actions", ids(&p.actions))])
                    })
                    .collect();
                m.insert("profiles".into(), Value::List(ps));
            }
            if !self.action_failure_cooldowns.is_empty() {
                m.insert("action_failure_cooldowns".into(), Value::Map(self.action_failure_cooldowns.iter().map(|(k, v)| (k.into(), Value::from(*v))).collect()));
            }
            if !self.perception_rules.is_empty() {
                m.insert("perception_rules".into(), Value::List(self.perception_rules.iter().map(perception_to_value).collect()));
            }
            if !self.learning_rules.is_empty() {
                m.insert("learning_rules".into(), Value::List(self.learning_rules.iter().map(crate::learning::LearningRule::to_value).collect()));
            }
            if !self.belief_decay.is_empty() {
                m.insert("belief_decay".into(), Value::List(self.belief_decay.iter().map(BeliefDecayRule::to_value).collect()));
            }
            if let Some(f) = &self.fidelity {
                m.insert("fidelity".into(), f.to_value());
            }
            if !self.collectives.is_empty() {
                m.insert("collectives".into(), Value::List(self.collectives.iter().map(crate::life::CollectiveDef::to_value).collect()));
            }
            if !self.activities.is_empty() {
                m.insert("activities".into(), Value::List(self.activities.iter().map(ActivityDefinition::to_value).collect()));
            }
            if !self.routines.is_empty() {
                m.insert("routines".into(), Value::List(self.routines.iter().map(RoutineSpec::to_value).collect()));
            }
            if !self.profile_overrides.is_empty() {
                m.insert("profile_overrides".into(), Value::Map(self.profile_overrides.iter().map(|(a, p)| (a.into(), p.as_str().into())).collect()));
            }
            if !self.decision_profiles.is_empty() {
                m.insert("decision_profiles".into(), Value::List(self.decision_profiles.iter().map(DecisionProfile::to_value).collect()));
            }
        }
        v
    }

    pub fn package_hash(&self) -> String {
        json::hash(&self.body())
    }

    pub fn to_value(&self) -> Value {
        let mut m = self.body().as_map().cloned().unwrap_or_default();
        m.insert("format".into(), PACKAGE_FORMAT.into());
        m.insert("format_version".into(), PACKAGE_FORMAT_VERSION.into());
        m.insert("package_hash".into(), self.package_hash().into());
        Value::Map(m.into())
    }

    /// Reads a package, rejecting another format, another version, or content that does not match its hash.
    pub fn from_value(v: &Value) -> Result<Self> {
        /// Each entry of a section, parsed in turn. An entry that fails is reported at its place, `<section>/<index>`,
        /// carried in the error's details beside the parser's own (`details.path`), so an authoring tool can take the
        /// author to the entry (ANIMUS spec 8, 19: diagnostics name the definition).
        fn entries<T>(items: &[Value], key: &str, parse: impl Fn(&Value) -> Result<T>) -> Result<Vec<T>> {
            items.iter().enumerate().map(|(i, v)| {
                parse(v).map_err(|e| {
                    let mut details = match e.details {
                        Value::Map(m) => m,
                        _ => std::collections::BTreeMap::new().into(),
                    };
                    details.insert("path".into(), format!("{key}/{i}").into());
                    NexusError { code: e.code, message: e.message, details: Value::Map(details) }
                })
            }).collect()
        }
        if v.get("format").and_then(Value::as_str) != Some(PACKAGE_FORMAT) {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "not an ANIMUS agent package"));
        }
        if v.get("format_version").and_then(Value::as_int) != Some(PACKAGE_FORMAT_VERSION) {
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, "unsupported agent package format version"));
        }
        let section = |key: &str| v.get(key).and_then(Value::as_list).unwrap_or(&[]);
        let defaults = KernelConfig::new("", 0);
        let goal_items = section("goals");
        let action_items = section("actions");
        let goals = entries(goal_items, "goals", GoalDef::from_value)?;
        let actions = entries(action_items, "actions", AgentActionDef::from_value)?;
        let mut goal_completion_predicates = BTreeMap::new();
        let mut goal_retry_policies = BTreeMap::new();
        for (i, (raw, g)) in goal_items.iter().zip(goals.iter()).enumerate() {
            if let Some(cp) = raw.get("completion_predicate").filter(|x| !matches!(x, Value::Null)) {
                let pred = state(raw, "completion_predicate").map_err(|mut e| {
                    e.details = Value::map([("path", format!("goals/{i}").into())]);
                    e
                })?;
                if !pred.is_empty() {
                    goal_completion_predicates.insert(g.id.clone(), pred);
                }
                let _ = cp;
            }
            if let Some(rp) = raw.get("retry_policy").filter(|x| !matches!(x, Value::Null)) {
                let parsed = RetryPolicy::from_value(rp).map_err(|mut e| {
                    e.details = Value::map([("path", format!("goals/{i}").into())]);
                    e
                })?;
                goal_retry_policies.insert(g.id.clone(), parsed);
            }
        }
        let mut action_executors = BTreeMap::new();
        let mut action_retry_policies = BTreeMap::new();
        for (i, (raw, a)) in action_items.iter().zip(actions.iter()).enumerate() {
            if let Some(ex) = raw.get("executors").filter(|x| !matches!(x, Value::Null)) {
                let list = ex.as_list().ok_or_else(|| {
                    NexusError::new(ErrorCode::InvalidSchema, "action executors must be a list of executor ids")
                        .with_details(Value::map([("path", format!("actions/{i}").into())]))
                })?;
                let mut execs = Vec::with_capacity(list.len());
                for item in list {
                    let s = item.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
                        NexusError::new(ErrorCode::InvalidSchema, "action executor entries must be non-empty strings")
                            .with_details(Value::map([("path", format!("actions/{i}").into())]))
                    })?;
                    execs.push(s.to_string());
                }
                if !execs.is_empty() {
                    action_executors.insert(a.id.clone(), execs);
                }
            }
            if let Some(rp) = raw.get("retry_policy").filter(|x| !matches!(x, Value::Null)) {
                let parsed = RetryPolicy::from_value(rp).map_err(|mut e| {
                    e.details = Value::map([("path", format!("actions/{i}").into())]);
                    e
                })?;
                action_retry_policies.insert(a.id.clone(), parsed);
            }
        }
        let pkg = AgentPackage {
            package_id: req_str(v, "package_id")?,
            version: req_str(v, "version")?,
            seed: int(v, "seed", 0).max(0) as u64,
            goal_hysteresis: int(v, "goal_hysteresis", defaults.goal_hysteresis),
            failure_cooldown_ticks: int(v, "failure_cooldown_ticks", defaults.failure_cooldown_ticks).max(0),
            max_planning_expansions: int(v, "max_planning_expansions", defaults.max_planning_expansions as i64).max(1) as u64,
            need_rules: entries(section("need_rules"), "need_rules", NeedRule::from_value)?,
            goals,
            actions,
            goal_completion_predicates,
            goal_retry_policies,
            action_executors,
            action_retry_policies,
            inference_rules: entries(section("inference_rules"), "inference_rules", InferenceRule::from_value)?,
            agents: entries(section("agents"), "agents", AgentSpec::from_value)?,
            profiles: entries(section("profiles"), "profiles", |p| Ok(ArchetypeProfile { id: req_str(p, "id")?, goals: strings(p, "goals"), actions: strings(p, "actions") }))?,
            perception_rules: entries(section("perception_rules"), "perception_rules", perception_from_value)?,
            learning_rules: entries(section("learning_rules"), "learning_rules", crate::learning::LearningRule::from_value)?,
            belief_decay: entries(section("belief_decay"), "belief_decay", BeliefDecayRule::from_value)?,
            fidelity: match v.get("fidelity") {
                None | Some(Value::Null) => None,
                Some(f) => Some(crate::life::FidelityPolicy::from_value(f)?),
            },
            collectives: entries(section("collectives"), "collectives", crate::life::CollectiveDef::from_value)?,
            activities: entries(section("activities"), "activities", ActivityDefinition::from_value)?,
            routines: entries(section("routines"), "routines", RoutineSpec::from_value)?,
            decision_profiles: entries(section("decision_profiles"), "decision_profiles", DecisionProfile::from_value)?,
            action_failure_cooldowns: v
                .get("action_failure_cooldowns")
                .and_then(Value::as_map)
                .map(|m| m.iter().filter_map(|(k, x)| x.as_int().map(|t| (k.into(), t.max(0)))).collect())
                .unwrap_or_default(),
            profile_overrides: v
                .get("profile_overrides")
                .and_then(Value::as_map)
                .map(|m| m.iter().filter_map(|(a, p)| p.as_str().map(|p| (a.into(), p.to_string()))).collect())
                .unwrap_or_default(),
        };
        if let Some(stored) = v.get("package_hash").and_then(Value::as_str) {
            if stored != pkg.package_hash() {
                return Err(NexusError::new(ErrorCode::InvalidSchema, "agent package hash mismatch"));
            }
        }
        Ok(pkg)
    }

    /// Checks the package against the rules the kernel runs it by. Errors would make the kernel reject or
    /// silently never use a definition; warnings mark content that loads but can never take effect.
    pub fn validate(&self) -> Vec<ContentIssue> {
        let mut out = Vec::new();
        let mut issue = |error: bool, path: String, message: String| out.push(ContentIssue { error, path, message });
        let mut seen = BTreeSet::new();
        for (section, ids) in [
            ("needs", self.need_rules.iter().map(|n| n.need.as_str()).collect::<Vec<_>>()),
            ("goals", self.goals.iter().map(|g| g.id.as_str()).collect()),
            ("actions", self.actions.iter().map(|a| a.id.as_str()).collect()),
            ("inference_rules", self.inference_rules.iter().map(|r| r.id.as_str()).collect()),
            ("agents", self.agents.iter().map(|a| a.id.as_str()).collect()),
        ] {
            for id in ids {
                if id.is_empty() {
                    issue(true, section.to_string(), "a definition has no identifier".into());
                } else if !seen.insert((section, id)) {
                    issue(true, format!("{section}/{id}"), format!("{id} is defined more than once"));
                }
            }
        }
        let needs: BTreeSet<&str> = self.need_rules.iter().map(|n| n.need.as_str()).collect();
        for n in &self.need_rules {
            if !(0..=1000).contains(&n.threshold) {
                issue(true, format!("needs/{}", n.need), "threshold must be between 0 and 1000, the range a need is kept in".into());
            }
        }
        // A fact can become true for an agent if some action predicts it, some rule infers it, or the planner supplies it.
        // A key with a parameter subject (`{target}.open`) is matched by predicate alone: any subject will do.
        let matches = |key: &str, subject: &str, predicate: &str| match split_fact(key) {
            Some((s, p)) if s.starts_with('{') => p == predicate,
            Some((s, p)) => s == subject && p == predicate,
            None => false,
        };
        let produced = |key: &str, value: &Value| {
            key == crate::vocabulary::LOCATION_FACT
                || self.actions.iter().any(|a| a.predicted_effects.iter().any(|(k, v)| v == value && (k == key || split_fact(k).map_or(false, |(s, p)| matches(key, s, p)))))
                || self.inference_rules.iter().any(|r| matches(key, &r.output_subject, &r.output_predicate) && &r.output_value == value)
                // A collective tells an assigned member so.
                || self.collectives.iter().any(|c| matches!(value, Value::Bool(_)) && split_fact(key).map_or(false, |(_, p)| p == c.assigns))
                // A sensor can teach it: a perception rule with this predicate and this value (or a value taken from
                // the event, which may be it).
                || self.perception_rules.iter().any(|r| {
                    let pred_ok = match &r.predicate {
                        PerceptionSource::Literal(Value::Str(p)) => match split_fact(key) { Some((_, kp)) => kp == p, None => false },
                        PerceptionSource::Literal(_) => false,
                        _ => true,
                    };
                    let subj_ok = match (&r.subject, split_fact(key)) {
                        (PerceptionSource::Literal(Value::Str(sub)), Some((ks, _))) => ks.starts_with('{') || ks == sub,
                        (PerceptionSource::Literal(_), _) => false,
                        _ => true,
                    };
                    let value_ok = match &r.value {
                        PerceptionSource::Literal(v) => v == value,
                        _ => true,
                    };
                    pred_ok && subj_ok && value_ok
                })
        };
        let believed = |key: &str, value: &Value| self.agents.iter().any(|a| a.beliefs.iter().any(|b| matches(key, &b.subject, &b.predicate) && &b.value == value));
        for g in &self.goals {
            let path = format!("goals/{}", g.id);
            if g.desired_state.is_empty() {
                issue(false, path.clone(), "the goal wants nothing, so it is satisfied at once and no action is ever planned for it".into());
            }
            for (key, value) in &g.desired_state {
                if split_fact(key).is_none() {
                    issue(true, format!("{path}/desired_state"), format!("fact {key:?} must look like subject.predicate"));
                } else if !produced(key, value) {
                    issue(false, format!("{path}/desired_state"), format!("no action or inference makes {key} = {}; the goal can only be met if an agent already believes it", json::encode(value)));
                }
            }
            if let Some((need, min)) = &g.need_trigger {
                if !needs.contains(need.as_str()) && !self.agents.iter().any(|a| a.needs.contains_key(need)) {
                    issue(true, format!("{path}/need_trigger"), format!("need {need:?} is not defined, so the goal can never become eligible"));
                }
                if !(0..=1000).contains(min) {
                    issue(true, format!("{path}/need_trigger"), "the trigger level must be between 0 and 1000".into());
                }
            }
            // Eligibility is read from the agent's beliefs, and an unknown belief does not satisfy it (spec 9.2): a
            // condition nothing supplies leaves the goal unpursued, with nothing said at run time.
            for (key, value) in &g.eligibility {
                if split_fact(key).is_some() && !produced(key, value) && !believed(key, value) {
                    issue(false, format!("{path}/eligibility"), format!("nothing makes {key} = {} and no agent starts out believing it; the goal is pursued only after an agent is told so", json::encode(value)));
                }
            }
            if g.min_commitment_ticks < 0 {
                issue(true, path.clone(), "minimum commitment cannot be negative".into());
            }
            if let Some(comp) = self.goal_completion_predicates.get(&g.id) {
                for key in comp.keys() {
                    if split_fact(key).is_none() {
                        issue(true, format!("{path}/completion_predicate"), format!("fact {key:?} must look like subject.predicate"));
                    }
                }
            }
            if let Some(rp) = self.goal_retry_policies.get(&g.id) {
                if rp.backoff_ticks < 0 {
                    issue(true, format!("{path}/retry_policy"), "retry backoff_ticks cannot be negative".into());
                }
            }
        }
        let capabilities: BTreeSet<&str> = self.agents.iter().flat_map(|a| a.capabilities.iter().map(String::as_str)).collect();
        for a in &self.actions {
            let path = format!("actions/{}", a.id);
            if let Some(execs) = self.action_executors.get(&a.id) {
                if execs.iter().any(|e| e.trim().is_empty()) {
                    issue(true, format!("{path}/executors"), "action executor id cannot be empty".into());
                }
            }
            if let Some(rp) = self.action_retry_policies.get(&a.id) {
                if rp.backoff_ticks < 0 {
                    issue(true, format!("{path}/retry_policy"), "retry backoff_ticks cannot be negative".into());
                }
            }
            if a.cost < 0 {
                issue(true, path.clone(), "cost cannot be negative: the planner needs non-negative costs to find the cheapest plan".into());
            }
            if a.duration_ticks < 0 {
                issue(true, path.clone(), "duration cannot be negative".into());
            }
            if a.predicted_effects.is_empty() {
                issue(false, path.clone(), "the action predicts no effect, so the planner never has a reason to choose it".into());
            }
            for (part, facts) in [("preconditions", &a.preconditions), ("predicted_effects", &a.predicted_effects)] {
                for key in facts.keys() {
                    if split_fact(key).is_none() {
                        issue(true, format!("{path}/{part}"), format!("fact {key:?} must look like subject.predicate"));
                    }
                }
            }
            for (key, value) in &a.preconditions {
                if split_fact(key).is_some() && !produced(key, value) && !believed(key, value) {
                    issue(false, format!("{path}/preconditions"), format!("nothing makes {key} = {} and no agent starts out believing it; the action is usable only after an agent is told so", json::encode(value)));
                }
            }
            for cap in &a.required_capabilities {
                if !self.agents.is_empty() && !capabilities.contains(cap.as_str()) {
                    issue(false, format!("{path}/required_capabilities"), format!("no agent has the capability {cap:?}, so no one can plan this action"));
                }
            }
        }
        for r in &self.inference_rules {
            if r.premises.is_empty() {
                issue(false, format!("inference_rules/{}", r.id), "a rule with no premises holds for every agent from the first tick".into());
            }
            if !(0..=1000).contains(&r.confidence_factor) {
                issue(true, format!("inference_rules/{}", r.id), "confidence must be between 0 and 1000".into());
            }
        }
        if let Some(f) = &self.fidelity {
            let archetypes: BTreeSet<&str> = self.agents.iter().map(|a| a.archetype.as_str()).collect();
            for (error, path, message) in f.issues(&archetypes) {
                issue(error, path, message);
            }
        }
        for c in &self.collectives {
            let path = format!("collectives/{}", c.id);
            if self.collectives.iter().filter(|o| o.id == c.id).count() > 1 {
                issue(true, path.clone(), format!("{} is defined more than once", c.id));
            }
            if c.per_target < 1 || c.interval < 1 || c.lease_ticks < 1 {
                issue(true, path.clone(), "per_target, interval and lease_ticks must each be at least 1".into());
            }
            if c.assigns.is_empty() || c.assigns.contains('.') || c.target_believed.is_empty() {
                issue(true, path.clone(), "assigns and the targets' believed predicate must be plain names".into());
            }
            if let Some(s) = &c.speaks_for {
                if !self.agents.iter().any(|a| &a.id == s) {
                    issue(true, format!("{path}/speaks_for"), format!("agent {s:?} is not defined"));
                }
            }
            if !self.agents.is_empty() && !self.agents.iter().any(|a| a.memberships.contains(&c.group)) {
                issue(false, format!("{path}/group"), format!("no agent is a member of {:?}, so nobody can be assigned", c.group));
            }
            let used = self.actions.iter().any(|a| a.parameters.iter().any(|p| p.believed == c.assigns || p.also.iter().any(|(k, _)| k == &c.assigns)) || a.preconditions.keys().any(|k| split_fact(k).map_or(false, |(_, p)| p == c.assigns)))
                || self.goals.iter().any(|g| g.eligibility.keys().chain(g.desired_state.keys()).any(|k| split_fact(k).map_or(false, |(_, p)| p == c.assigns)));
            if !used {
                issue(false, format!("{path}/assigns"), format!("no goal or action reads the belief {:?}, so an assigned member does nothing about it", c.assigns));
            }
        }
        for r in &self.learning_rules {
            let path = format!("learning_rules/{}", r.sensor.id);
            for (key, message) in r.faults() {
                issue(true, format!("{path}/{key}"), message);
            }
            if self.learning_rules.iter().filter(|o| o.sensor.id == r.sensor.id).count() + self.perception_rules.iter().filter(|o| o.id == r.sensor.id).count() > 1 {
                issue(true, path.clone(), format!("{} is also the id of another learning or perception rule", r.sensor.id));
            }
            if let Some(o) = self.learning_rules.iter().find(|o| o.predicate() == r.predicate() && (o.min, o.max, o.initial) != (r.min, r.max, r.initial)) {
                issue(false, format!("{path}/min"), format!("{} gives {:?} other bounds or another start, so what the estimate means depends on which came last", o.sensor.id, r.predicate()));
            }
        }
        for r in &self.belief_decay {
            let path = format!("belief_decay/{}", r.id);
            if !(0..=1000).contains(&r.per_tick) || !(0..=1000).contains(&r.forget_at) {
                issue(true, path.clone(), "per_tick and forget_at must be between 0 and 1000".into());
            }
            if r.interval_ticks < 1 {
                issue(true, path.clone(), "interval_ticks must be at least 1".into());
            }
            if let Some(a) = &r.archetype {
                if !self.agents.is_empty() && !self.agents.iter().any(|x| &x.archetype == a) {
                    issue(false, path.clone(), format!("no agent has the archetype {a:?}, so this rule never applies"));
                }
            }
            if self.belief_decay.iter().filter(|o| o.predicate == r.predicate && o.archetype == r.archetype).count() > 1 {
                issue(false, path, "another rule covers the same predicate and archetype; only the first applies".into());
            }
        }
        for p in &self.profiles {
            for g in p.goals.iter().filter(|g| !self.goals.iter().any(|d| &d.id == *g)) {
                issue(true, format!("profiles/{}", p.id), format!("names goal {g}, which is not defined"));
            }
            for x in p.actions.iter().filter(|x| !self.actions.iter().any(|d| &d.id == *x)) {
                issue(true, format!("profiles/{}", p.id), format!("names action {x}, which is not defined"));
            }
        }
        for (agent, profile) in &self.profile_overrides {
            if !self.agents.iter().any(|a| &a.id == agent) {
                issue(true, format!("profile_overrides/{agent}"), "names an agent that is not defined".into());
            }
            if !self.profiles.iter().any(|p| &p.id == profile) {
                issue(true, format!("profile_overrides/{agent}"), format!("names profile {profile}, which is not defined"));
            }
        }
        // Decision profiles (A6.1): each names an agent and a fidelity profile the package has (an archetype or a
        // group may come with a later agent: a warning), each stage names a provider and a budget of at least
        // one, and no two bind one subject of the package alike.
        let mut seen_profiles = BTreeSet::new();
        for p in &self.decision_profiles {
            if p.id.is_empty() {
                issue(true, "decision_profiles".into(), "a profile has no identifier".into());
            } else if !seen_profiles.insert(p.id.clone()) {
                issue(true, format!("decision_profiles/{}", p.id), format!("{} is defined more than once", p.id));
            }
        }
        for p in &self.decision_profiles {
            let path = format!("decision_profiles/{}", p.id);
            if let Some(a) = &p.agent {
                if !self.agents.iter().any(|x| &x.id == a) {
                    issue(true, format!("{path}/agent"), format!("names agent {a}, which is not defined"));
                }
            }
            if let Some(f) = &p.fidelity {
                if FidelityProfile::parse(f).is_none() {
                    issue(true, format!("{path}/fidelity"), format!("names fidelity profile {f:?}, which is not one of embodied, individual, event_based or aggregate"));
                }
            }
            if let Some(a) = &p.archetype {
                if !self.agents.is_empty() && !self.agents.iter().any(|x| &x.archetype == a) {
                    issue(false, format!("{path}/archetype"), format!("no agent has the archetype {a:?}, so nobody resolves to this profile yet"));
                }
            }
            if let Some(g) = &p.group {
                if !self.agents.is_empty() && !self.agents.iter().any(|x| x.memberships.contains(g)) {
                    issue(false, format!("{path}/group"), format!("no agent is a member of {g:?}, so nobody resolves to this profile yet"));
                }
            }
            if p.specificity() == 0 {
                issue(false, path.clone(), "binds to nothing: name an archetype, an agent, a group or a fidelity profile".into());
            }
            for (stage, setting) in [("goal", &p.goal), ("plan", &p.plan)] {
                if let Some(s) = setting {
                    if s.provider.is_empty() {
                        issue(true, format!("{path}/{stage}/provider"), "names no provider, so neither the kernel nor a host can answer this stage".into());
                    }
                    if s.budget < 1 {
                        issue(true, format!("{path}/{stage}/budget"), "must be at least 1".into());
                    }
                }
            }
        }
        for a in &self.agents {
            if let Err(both) = DecisionProfile::resolve(&self.decision_profiles, &a.id, &a.archetype, &a.memberships, FidelityProfile::default().as_str()) {
                issue(true, format!("decision_profiles/{}", both.first), format!("and {} both match {} alike: one binding must be the more specific", both.second, both.agent_id));
            }
        }
        for a in &self.agents {
            for (need, value) in &a.needs {
                if !(0..=1000).contains(value) {
                    issue(true, format!("agents/{}/needs", a.id), format!("{need} must start between 0 and 1000"));
                }
            }
        }
        // Activities and routines as content (A4.1, A4.4): each names goals, archetypes, actors and activities the
        // package defines.
        let archetype_known = |a: &str| self.profiles.iter().any(|p| p.id == a) || self.agents.iter().any(|s| s.archetype == a);
        for (section, ids) in [("activities", self.activities.iter().map(|d| d.id.as_str()).collect::<Vec<_>>()), ("routines", self.routines.iter().map(|r| r.id.as_str()).collect::<Vec<_>>())] {
            for id in ids {
                if id.is_empty() {
                    issue(true, section.to_string(), "a definition has no identifier".into());
                } else if !seen.insert((section, id)) {
                    issue(true, format!("{section}/{id}"), format!("{id} is defined more than once"));
                }
            }
        }
        for d in &self.activities {
            for g in &d.goals {
                if !self.goals.iter().any(|x| &x.id == g) {
                    issue(true, format!("activities/{}/goals", d.id), format!("names goal {g}, which is not defined"));
                }
            }
            for a in &d.subject_archetypes {
                if !archetype_known(a) {
                    issue(true, format!("activities/{}/subject_archetypes", d.id), format!("names archetype {a}, which no profile or agent of this package has"));
                }
            }
        }
        for r in &self.routines {
            match (&r.actor, &r.archetype) {
                (Some(_), Some(_)) | (None, None) => issue(true, format!("routines/{}", r.id), "names one of actor or archetype".into()),
                (Some(a), None) if !self.agents.iter().any(|s| &s.id == a) => issue(true, format!("routines/{}/actor", r.id), format!("names actor {a}, which is not defined")),
                (None, Some(a)) if !archetype_known(a) => issue(true, format!("routines/{}/archetype", r.id), format!("names archetype {a}, which no profile or agent of this package has")),
                _ => {}
            }
            if !self.activities.iter().any(|d| d.id == r.activity) {
                issue(true, format!("routines/{}/activity", r.id), format!("names activity {}, which is not defined", r.activity));
            }
            if r.interval_ticks < 1 {
                issue(true, format!("routines/{}/interval_ticks", r.id), "a routine recurs at least every tick".into());
            }
        }
        out
    }

    /// Creates a started kernel holding this package: its definitions, its agents, and each agent's initial
    /// beliefs queued as observations (they enter the belief stores on the first tick).
    pub fn instantiate(&self) -> Result<AnimusKernel> {
        if let Some(e) = self.validate().into_iter().find(|i| i.error) {
            return Err(NexusError::new(ErrorCode::InvalidSchema, format!("{}: {}", e.path, e.message)));
        }
        let mut cfg = KernelConfig::new(&self.package_id, self.seed);
        cfg.goal_hysteresis = self.goal_hysteresis;
        cfg.failure_cooldown_ticks = self.failure_cooldown_ticks;
        cfg.max_planning_expansions = self.max_planning_expansions;
        cfg.max_agents = cfg.max_agents.max(self.agents.len());
        cfg.max_queue_depth = cfg.max_queue_depth.max(self.agents.iter().map(|a| a.beliefs.len()).sum::<usize>() + 64);
        // However many the package brings to life, each tick they perceive what the world did by then.
        cfg.catch_up = true;
        let mut kernel = AnimusKernel::new(cfg);
        // What the kernel was instantiated from (A12: "Save content and provider hashes"): saved with the snapshot.
        kernel.content = Some(crate::kernel::ContentIdentity { package_id: self.package_id.clone(), version: self.version.clone(), hash: self.package_hash() });
        kernel.need_rules = self.need_rules.clone();
        kernel.goals = self.goals.clone();
        kernel.actions = self.actions.clone();
        kernel.inference_rules = self.inference_rules.clone();
        kernel.belief_decay = self.belief_decay.clone();
        kernel.learning_rules = self.learning_rules.clone();
        kernel.fidelity_policy = self.fidelity.clone();
        kernel.collective_defs = self.collectives.clone();
        kernel.profiles = self.profiles.iter().map(|p| (p.id.clone(), p.clone())).collect();
        kernel.profile_overrides = self.profile_overrides.clone();
        kernel.decision_profiles = self.decision_profiles.iter().map(|p| (p.id.clone(), p.clone())).collect();
        kernel.perception_rules.extend(self.perception_rules.iter().cloned());
        kernel.action_failure_cooldowns = self.action_failure_cooldowns.clone();
        kernel.goal_completion_predicates = self.goal_completion_predicates.clone();
        kernel.goal_retry_policies = self.goal_retry_policies.clone();
        kernel.action_executors = self.action_executors.clone();
        kernel.action_retry_policies = self.action_retry_policies.clone();
        // Activities as content (A4.1): the definitions gate which activities an actor may start.
        kernel.activity_defs = self.activities.iter().map(|d| (d.id.clone(), d.clone())).collect();
        for spec in &self.agents {
            kernel.create_agent(spec.record())?;
            for b in &spec.beliefs {
                kernel.push_observation(Observation {
                    recipient: spec.id.clone(),
                    subject: b.subject.clone(),
                    predicate: b.predicate.clone(),
                    value: b.value.clone(),
                    tick: 0,
                    source: INITIAL_BELIEF_SOURCE.into(),
                    confidence: b.confidence,
                    expiry_tick: None, evidence: nexus::Value::Null
                })?;
            }
        }
        // Routines as content (A4.4): one per actor the content names, so each actor's occurrences start on time.
        for r in &self.routines {
            let def = self.activities.iter().find(|d| d.id == r.activity).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("routines/{}: activity {} is not defined", r.id, r.activity)))?;
            let subjects: Vec<String> = match (&r.actor, &r.archetype) {
                (Some(a), None) => vec![a.clone()],
                (None, Some(arche)) => self.agents.iter().filter(|s| &s.archetype == arche).map(|s| s.id.clone()).collect(),
                _ => return Err(NexusError::new(ErrorCode::InvalidSchema, format!("routines/{}: name one actor or one archetype", r.id))),
            };
            for subject in subjects {
                kernel.register_routine(crate::agency::RoutineDef {
                    routine_id: format!("{}:{subject}", r.id),
                    subject_id: subject,
                    activity_def_id: def.id.clone(),
                    required_units: r.required_units.unwrap_or(def.progress_units),
                    interval_ticks: r.interval_ticks.max(1),
                    next_due_tick: r.first_tick.unwrap_or(1),
                    recurrence_index: 1,
                    max_overlap: r.max_overlap.unwrap_or(1),
                    conflict_scope: r.conflict_scope.clone().unwrap_or_else(|| def.conflict_scope.clone()),
                    created_keys: Default::default(),
                    goal_refs: def.goals.clone(),
                })?;
            }
        }
        kernel.start()?;
        Ok(kernel)
    }
}


/// A decision profile (addendum A6.1; A9: "Define per-profile budgets for decision work"): for a subject's two
/// decision stages, which decision provider answers and how much work the stage may spend. A stage is a goal
/// selection or a plan, as the kernel has always decided them. `"reference"` ([`crate::decision::REFERENCE_PROVIDER`])
/// names the kernel's own goal selection and planner; any other name is a host's, registered with the kernel
/// under that name (AGENTS.md rule 1: the slot is the host's to fill, and ANIMUS links no decision library).
///
/// A profile binds by any of an archetype, an agent, a group (a membership of the agent's) and a fidelity profile,
/// and every binding it sets must match. The binding with the greatest specificity wins ([`DecisionProfile::specificity]);
/// two that match one subject alike are refused (A6.1: "Resolve each archetype to a profile; permit per-agent,
/// per-group, and per-fidelity overrides. Reject ambiguous overrides."). A stage the profile leaves out is the
/// reference's, with the kernel's own budget.
///
/// The profile is content: its identity and version are the package's (A12: "Save content and provider hashes"),
/// and the profile a subject resolved to is read again after a restore from the agent's own record, not saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionProfile {
    pub id: String,
    pub version: u32,
    pub archetype: Option<String>,
    pub agent: Option<String>,
    pub group: Option<String>,
    pub fidelity: Option<String>,
    pub goal: Option<StageSetting>,
    pub plan: Option<StageSetting>,
}

impl Default for DecisionProfile {
    fn default() -> Self {
        DecisionProfile { id: String::new(), version: 1, archetype: None, agent: None, group: None, fidelity: None, goal: None, plan: None }
    }
}

/// Two profiles match one subject with equal specificity (A6.1: "Reject ambiguous overrides"): the subject, and
/// the two by id, in the order the profiles are listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousProfile {
    pub agent_id: String,
    pub first: String,
    pub second: String,
}

impl DecisionProfile {
    pub fn to_value(&self) -> Value {
        let mut m = std::collections::BTreeMap::new();
        m.insert("id".into(), self.id.as_str().into());
        m.insert("version".into(), (self.version as i64).into());
        for (key, binding) in [("archetype", &self.archetype), ("agent", &self.agent), ("group", &self.group), ("fidelity", &self.fidelity)] {
            if let Some(b) = binding {
                m.insert(key.into(), b.as_str().into());
            }
        }
        for (key, stage) in [("goal", &self.goal), ("plan", &self.plan)] {
            if let Some(s) = stage {
                m.insert(key.into(), s.to_value());
            }
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let name = |key: &str| v.get(key).filter(|x| **x != Value::Null).and_then(Value::as_str).map(str::to_string);
        let stage = |key: &str| match v.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(s) => Ok(Some(StageSetting {
                provider: req_str(s, "provider")?,
                budget: u64::try_from(req_int(s, "budget")?).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, format!("{key}/budget must not be negative")))?,
                version: match s.get("version") {
                    None | Some(Value::Null) => None,
                    Some(x) => Some(x.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("{key}/version is a name")))?.to_string()),
                },
            })),
        };
        let version = u32::try_from(int(v, "version", 1)).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "version out of range"))?;
        Ok(DecisionProfile {
            id: req_str(v, "id")?,
            version,
            archetype: name("archetype"),
            agent: name("agent"),
            group: name("group"),
            fidelity: name("fidelity"),
            goal: stage("goal")?,
            plan: stage("plan")?,
        })
    }

    /// How specific the binding is: 4 for an agent, 2 for a group or a fidelity profile and 1 for an archetype,
    /// summed over the bindings the profile sets. An agent's rule always outranks a group's or a fidelity's, and
    /// either an archetype's; a profile that sets several bindings is as specific as their sum. Zero binds nobody.
    pub fn specificity(&self) -> u32 {
        self.agent.as_ref().map_or(0, |_| 4) + self.group.as_ref().map_or(0, |_| 2) + self.fidelity.as_ref().map_or(0, |_| 2) + self.archetype.as_ref().map_or(0, |_| 1)
    }

    /// Whether the profile binds a subject: every binding it sets matches.
    pub fn binds(&self, agent_id: &str, archetype: &str, memberships: &BTreeSet<String>, fidelity: &str) -> bool {
        self.agent.as_ref().map_or(true, |a| a == agent_id)
            && self.archetype.as_ref().map_or(true, |a| a == archetype)
            && self.group.as_ref().map_or(true, |g| memberships.contains(g))
            && self.fidelity.as_ref().map_or(true, |f| f == fidelity)
    }

    /// The profile a subject resolves to among `profiles` (A6.1): the most specific that binds it, `None` when
    /// none does, and an error naming both when two bind it alike.
    pub fn resolve<'a>(profiles: impl IntoIterator<Item = &'a DecisionProfile>, agent_id: &str, archetype: &str, memberships: &BTreeSet<String>, fidelity: &str) -> std::result::Result<Option<&'a DecisionProfile>, AmbiguousProfile> {
        let mut best: Option<(&DecisionProfile, u32)> = None;
        let mut ambiguous: Option<AmbiguousProfile> = None;
        for p in profiles {
            if !p.binds(agent_id, archetype, memberships, fidelity) || p.specificity() == 0 {
                continue;
            }
            match best {
                Some((_, s)) if s > p.specificity() => {}
                // A more specific rule outranks what matched before, alike or not.
                Some((_, s)) if s < p.specificity() => {
                    best = Some((p, p.specificity()));
                    ambiguous = None;
                }
                Some((current, _)) => {
                    if ambiguous.is_none() {
                        ambiguous = Some(AmbiguousProfile { agent_id: agent_id.to_string(), first: current.id.clone(), second: p.id.clone() });
                    }
                }
                None => best = Some((p, p.specificity())),
            }
        }
        match (best, ambiguous) {
            (_, Some(both)) => Err(both),
            (Some((p, _)), None) => Ok(Some(p)),
            (None, None) => Ok(None),
        }
    }
}

/// One stage of a [`DecisionProfile`]: the provider by name, and the work the stage may spend. For the goal stage
/// it is the most candidates the stage considers (A6.2 "Goal selection": the candidates in reference utility
/// order); for the plan stage, the search's node expansions (spec 10.2: "limits for node expansions").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageSetting {
    pub provider: String,
    pub budget: u64,
    /// The provider version the stage is approved for (addendum A6.1: "Reject an incompatible required stage"):
    /// named, a provider of another version does not decide, and the subject records why (`PROVIDER_VERSION`).
    pub version: Option<String>,
}

impl StageSetting {
    pub fn to_value(&self) -> Value {
        let mut v = Value::map([("provider", self.provider.as_str().into()), ("budget", (self.budget as i64).into())]);
        if let (Value::Map(m), Some(version)) = (&mut v, &self.version) {
            m.insert("version".into(), version.as_str().into());
        }
        v
    }
}

/// A persistent activity as content (addendum A4.1): what a course of behaviour is, for whom, and how its progress is
/// counted. The kernel honours these fields: the subject archetypes permitted to carry it out, the capabilities it
/// requires of them, the goal definitions it serves (an instance of it cites them), the progress it needs to be
/// complete, the scope it conflicts in (urgent work interrupts activities in that scope) and whether it can be
/// interrupted. An activity never commits a world effect itself (base §11: intents do, and their outcomes count).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityDefinition {
    pub id: String,
    pub version: u32,
    /// Empty: any archetype may carry it out.
    pub subject_archetypes: Vec<String>,
    /// Shared capability symbols (the vocabulary's `capability` kind).
    pub required_capabilities: Vec<String>,
    /// Goal definitions of this package that the activity serves.
    pub goals: Vec<String>,
    /// Confirmed units that complete it.
    pub progress_units: i64,
    pub conflict_scope: String,
    pub interruptible: bool,
}

impl ActivityDefinition {
    pub fn new(id: &str, progress_units: i64) -> Self {
        ActivityDefinition {
            id: id.into(),
            version: 1,
            subject_archetypes: Vec::new(),
            required_capabilities: Vec::new(),
            goals: Vec::new(),
            progress_units: progress_units.max(1),
            conflict_scope: "default".into(),
            interruptible: true,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m: BTreeMap<nexus::Text, Value> = BTreeMap::new();
        m.insert("id".into(), self.id.as_str().into());
        m.insert("version".into(), (self.version as i64).into());
        let strs = |v: &[String]| Value::List(v.iter().map(|s| s.as_str().into()).collect());
        if !self.subject_archetypes.is_empty() {
            m.insert("subject_archetypes".into(), strs(&self.subject_archetypes));
        }
        if !self.required_capabilities.is_empty() {
            m.insert("required_capabilities".into(), strs(&self.required_capabilities));
        }
        if !self.goals.is_empty() {
            m.insert("goals".into(), strs(&self.goals));
        }
        m.insert("progress_units".into(), self.progress_units.into());
        if self.conflict_scope != "default" {
            m.insert("conflict_scope".into(), self.conflict_scope.as_str().into());
        }
        if !self.interruptible {
            m.insert("interruptible".into(), false.into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let strs = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Ok(ActivityDefinition {
            id: req_str(v, "id")?,
            version: u32::try_from(v.get("version").and_then(Value::as_int).unwrap_or(1)).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "version out of range"))?,
            subject_archetypes: strs("subject_archetypes"),
            required_capabilities: strs("required_capabilities"),
            goals: strs("goals"),
            progress_units: v.get("progress_units").and_then(Value::as_int).unwrap_or(1).max(1),
            conflict_scope: v.get("conflict_scope").and_then(Value::as_str).unwrap_or("default").to_string(),
            interruptible: v.get("interruptible").and_then(Value::as_bool).unwrap_or(true),
        })
    }
}

/// A recurring activity as content (addendum A4.4): for every actor of one archetype, or for one named actor; the
/// activity it repeats, how often, when it first falls due, and what it overrides of the definition (the units that
/// complete an occurrence, how many may overlap, the scope it conflicts in). A routine registered this way keeps a
/// stable occurrence key per recurrence across save and restore (AN-V025).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutineSpec {
    pub id: String,
    /// Every actor of this archetype; exactly one of this and `actor`.
    pub archetype: Option<String>,
    /// One named actor; exactly one of this and `archetype`.
    pub actor: Option<String>,
    pub activity: String,
    pub interval_ticks: nexus::Tick,
    /// None: the first tick after the kernel starts.
    pub first_tick: Option<nexus::Tick>,
    /// None: the definition's progress units.
    pub required_units: Option<i64>,
    /// None: one occurrence at a time.
    pub max_overlap: Option<usize>,
    /// None: the definition's conflict scope.
    pub conflict_scope: Option<String>,
}

impl RoutineSpec {
    pub fn to_value(&self) -> Value {
        let mut m: BTreeMap<nexus::Text, Value> = BTreeMap::new();
        m.insert("id".into(), self.id.as_str().into());
        if let Some(a) = &self.archetype {
            m.insert("archetype".into(), a.as_str().into());
        }
        if let Some(a) = &self.actor {
            m.insert("actor".into(), a.as_str().into());
        }
        m.insert("activity".into(), self.activity.as_str().into());
        m.insert("interval_ticks".into(), self.interval_ticks.into());
        if let Some(t) = self.first_tick {
            m.insert("first_tick".into(), t.into());
        }
        if let Some(u) = self.required_units {
            m.insert("required_units".into(), u.into());
        }
        if let Some(o) = self.max_overlap {
            m.insert("max_overlap".into(), (o as i64).into());
        }
        if let Some(s) = &self.conflict_scope {
            m.insert("conflict_scope".into(), s.as_str().into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(RoutineSpec {
            id: req_str(v, "id")?,
            archetype: v.get("archetype").and_then(Value::as_str).map(str::to_string),
            actor: v.get("actor").and_then(Value::as_str).map(str::to_string),
            activity: req_str(v, "activity")?,
            interval_ticks: v.get("interval_ticks").and_then(Value::as_int).unwrap_or(1),
            first_tick: v.get("first_tick").and_then(Value::as_int),
            required_units: v.get("required_units").and_then(Value::as_int),
            max_overlap: v.get("max_overlap").and_then(Value::as_int).map(|o| o.max(0) as usize),
            conflict_scope: v.get("conflict_scope").and_then(Value::as_str).map(str::to_string),
        })
    }
}
