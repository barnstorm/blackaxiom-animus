//! What keeps a population living at an affordable cost: how much detail each agent is simulated in and who
//! carries out its actions (spec 12, A10), groups that hand work to their members (spec 14.2, A5), and the
//! opportunities a place offers (spec 14.3).
//!
//! All three are content. A kernel with none of it behaves exactly as before.

use crate::agency::{AssignmentRecord, AssignmentStatus, CollectiveAgent};
use crate::beliefs::{BeliefStore, Observation, PerceptionRecipients, PerceptionRule, PerceptionSource};
use crate::fidelity::FidelityCheckpoint;
use crate::kernel::AnimusKernel;
use crate::types::{AgentLifecycle, FidelityProfile};
use crate::vocabulary::event;
use nexus::message::req_str;
use nexus::{ErrorCode, NexusError, Result, Tick, Value};
use crate::reference::{UtilityCandidate, UtilityEvaluator};
use std::collections::{BTreeMap, BTreeSet};

/// The executor every agent starts with: the abstract one, whose intents the kernel's owner routes itself.
pub const DEFAULT_EXECUTOR: &str = "executor:default";

fn bad(m: impl Into<String>) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, m)
}

fn int(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key).and_then(Value::as_int).unwrap_or(default)
}

fn names(v: &Value, key: &str) -> BTreeSet<String> {
    v.get(key).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------- fidelity

/// How much of what happens an agent is told at a profile (spec 12.1 observation detail).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationDetail {
    /// Every event the agent is permitted to see.
    All,
    /// Only events addressed to it: what it witnessed, was told, or was sent. Broadcast events pass it by.
    Addressed,
}

/// What a fidelity profile means for an agent held at it (spec 12.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileSettings {
    /// Ticks between decisions. An outcome or a change to a fact its plan rests on wakes the agent sooner.
    pub decision_interval: Tick,
    pub observes: ObservationDetail,
    /// Who carries out the agent's actions at this profile.
    pub executor: String,
    /// Most agents held at this profile at once (the resource budget); 0 means no limit.
    pub max_agents: usize,
}

impl Default for ProfileSettings {
    fn default() -> Self {
        ProfileSettings { decision_interval: 1, observes: ObservationDetail::All, executor: DEFAULT_EXECUTOR.into(), max_agents: 0 }
    }
}

/// One line of the selection policy: an agent that meets it is held at `profile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FidelityRule {
    pub id: String,
    pub profile: FidelityProfile,
    /// Observation demand (0..=1000) at or above which the rule applies. The host sets an agent's demand.
    pub min_demand: i64,
    /// Priority class of the agent's current goal at or above which the rule applies (task significance).
    pub min_significance: i64,
    /// Only agents of these archetypes; empty means every archetype.
    pub archetypes: BTreeSet<String>,
}

/// Chooses each agent's fidelity profile (spec 12.1): the first rule it meets, in order, else the default. A host
/// request outranks the rules. A profile at its budget passes the agent on to the next rule it meets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FidelityPolicy {
    pub profiles: BTreeMap<String, ProfileSettings>,
    pub rules: Vec<FidelityRule>,
    pub default_profile: FidelityProfile,
    /// An agent already held by a rule stays until its demand falls this far below the rule's `min_demand`.
    pub hysteresis: i64,
    pub min_residence_ticks: Tick,
}

impl Default for FidelityPolicy {
    fn default() -> Self {
        FidelityPolicy { profiles: BTreeMap::new(), rules: Vec::new(), default_profile: FidelityProfile::Individual, hysteresis: 0, min_residence_ticks: 0 }
    }
}

impl FidelityPolicy {
    pub fn settings(&self, profile: FidelityProfile) -> ProfileSettings {
        self.declared(profile).cloned().unwrap_or_default()
    }

    /// What the policy says of a profile, when it says anything.
    fn declared(&self, profile: FidelityProfile) -> Option<&ProfileSettings> {
        self.profiles.get(profile.as_str())
    }

    pub fn to_value(&self) -> Value {
        let profiles = self
            .profiles
            .iter()
            .map(|(id, p)| {
                (
                    id.into(),
                    Value::map([
                        ("decision_interval", p.decision_interval.into()),
                        ("observes", if p.observes == ObservationDetail::All { "all" } else { "addressed" }.into()),
                        ("executor", p.executor.as_str().into()),
                        ("max_agents", (p.max_agents as i64).into()),
                    ]),
                )
            })
            .collect();
        let rules = self
            .rules
            .iter()
            .map(|r| {
                Value::map([
                    ("id", r.id.as_str().into()),
                    ("profile", r.profile.as_str().into()),
                    ("min_demand", r.min_demand.into()),
                    ("min_significance", r.min_significance.into()),
                    ("archetypes", Value::List(r.archetypes.iter().map(|a| a.as_str().into()).collect())),
                ])
            })
            .collect();
        Value::map([
            ("default", self.default_profile.as_str().into()),
            ("hysteresis", self.hysteresis.into()),
            ("min_residence_ticks", self.min_residence_ticks.into()),
            ("profiles", Value::Map(profiles)),
            ("rules", Value::List(rules)),
        ])
    }

    pub fn from_value(v: &Value) -> Result<FidelityPolicy> {
        let profile = |s: &str| FidelityProfile::parse(s).ok_or_else(|| bad(format!("unknown fidelity profile {s:?} (embodied, individual, event_based, aggregate)")));
        let mut profiles = BTreeMap::new();
        for (id, p) in v.get("profiles").and_then(Value::as_map).into_iter().flatten() {
            profile(id)?;
            profiles.insert(
                id.to_string(),
                ProfileSettings {
                    decision_interval: int(p, "decision_interval", 1),
                    observes: match p.get("observes").and_then(Value::as_str) {
                        None | Some("all") => ObservationDetail::All,
                        Some("addressed") => ObservationDetail::Addressed,
                        Some(o) => return Err(bad(format!("observes must be all or addressed, not {o:?}"))),
                    },
                    executor: p.get("executor").and_then(Value::as_str).filter(|e| !e.is_empty()).unwrap_or(DEFAULT_EXECUTOR).to_string(),
                    max_agents: int(p, "max_agents", 0).max(0) as usize,
                },
            );
        }
        let mut rules = Vec::new();
        for r in v.get("rules").and_then(Value::as_list).unwrap_or(&[]) {
            rules.push(FidelityRule {
                id: req_str(r, "id")?,
                profile: profile(&req_str(r, "profile")?)?,
                min_demand: int(r, "min_demand", 0),
                min_significance: int(r, "min_significance", 0),
                archetypes: names(r, "archetypes"),
            });
        }
        Ok(FidelityPolicy {
            profiles,
            rules,
            default_profile: profile(v.get("default").and_then(Value::as_str).unwrap_or("individual"))?,
            hysteresis: int(v, "hysteresis", 0),
            min_residence_ticks: int(v, "min_residence_ticks", 0),
        })
    }

    /// Problems as `(is an error, path, message)`.
    pub fn issues(&self, archetypes: &BTreeSet<&str>) -> Vec<(bool, String, String)> {
        let mut out = Vec::new();
        for (id, p) in &self.profiles {
            if p.decision_interval < 1 {
                out.push((true, format!("fidelity/profiles/{id}"), "decision_interval must be at least 1".into()));
            }
        }
        if !(0..=1000).contains(&self.hysteresis) || self.min_residence_ticks < 0 {
            out.push((true, "fidelity".into(), "hysteresis must be between 0 and 1000, and min_residence_ticks not negative".into()));
        }
        let mut seen = BTreeSet::new();
        for r in &self.rules {
            let path = format!("fidelity/rules/{}", r.id);
            if !seen.insert(&r.id) {
                out.push((true, path.clone(), "two rules share this id".into()));
            }
            if !(0..=1000).contains(&r.min_demand) {
                out.push((true, path.clone(), "min_demand must be between 0 and 1000".into()));
            }
            if r.min_demand == 0 && r.min_significance <= 0 && r.archetypes.is_empty() {
                out.push((false, path.clone(), "this rule has no condition, so every agent meets it and the rules after it never apply".into()));
            }
            for a in r.archetypes.iter().filter(|a| !archetypes.is_empty() && !archetypes.contains(a.as_str())) {
                out.push((false, path.clone(), format!("no agent has the archetype {a:?}")));
            }
        }
        out
    }
}

// ----------------------------------------------------------------------------------------------- collectives

/// A group that hands work to its members (A5): it gathers candidate targets from what it believes, ranks them
/// with the kernel's own reference utility evaluator (`crate::reference`), and assigns members to the best. It reads beliefs only, never the world, so a
/// wrong belief sends members somewhere the world then refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectiveDef {
    pub id: String,
    /// Its members are the active agents holding this membership.
    pub group: String,
    /// The agent whose beliefs the collective decides on (its leader), as the content grants it. `None`: the collective
    /// decides on what is addressed to it alone, never on its members' beliefs (A5.1: "Do not infer that membership
    /// grants access to private beliefs").
    pub speaks_for: Option<String>,
    /// A target is any subject believed to have this predicate (with exactly `target_equals`, if given).
    pub target_believed: String,
    pub target_equals: Option<Value>,
    /// Ranking: for each `(predicate, weight)`, the believed integer `{target}.<predicate>` times the weight.
    pub score: Vec<(String, i64)>,
    /// Targets scoring below this are left alone.
    pub min_score: i64,
    /// Members sent to one target at a time.
    pub per_target: usize,
    /// Most assignments open at once; 0 means no limit.
    pub max_active: usize,
    /// What an assigned member is told: it comes to believe `{target}.<assigns> = true`, and false again when the
    /// assignment ends. Members' goals and actions use that belief like any other.
    pub assigns: String,
    /// A member needs these capabilities to be assigned.
    pub required_capabilities: BTreeSet<String>,
    /// An assignment not ended by then expires.
    pub lease_ticks: Tick,
    /// Ticks between rounds of assignment.
    pub interval: Tick,
    pub priority_class: i64,
    /// A member busy with a goal of a higher priority class declines, unless the assignment is compulsory.
    pub compulsory: bool,
}

impl CollectiveDef {
    pub fn to_value(&self) -> Value {
        let mut targets = vec![("believed", self.target_believed.as_str().into())];
        if let Some(e) = &self.target_equals {
            targets.push(("equals", e.clone()));
        }
        let mut v = Value::map([
            ("id", self.id.as_str().into()),
            ("group", self.group.as_str().into()),
            ("targets", Value::map(targets)),
            ("score", Value::List(self.score.iter().map(|(p, w)| Value::map([("belief", p.as_str().into()), ("weight", (*w).into())])).collect())),
            ("min_score", self.min_score.into()),
            ("per_target", (self.per_target as i64).into()),
            ("max_active", (self.max_active as i64).into()),
            ("assigns", self.assigns.as_str().into()),
            ("capabilities", Value::List(self.required_capabilities.iter().map(|c| c.as_str().into()).collect())),
            ("lease_ticks", self.lease_ticks.into()),
            ("interval", self.interval.into()),
            ("priority_class", self.priority_class.into()),
            ("compulsory", self.compulsory.into()),
        ]);
        if let (Some(s), Value::Map(m)) = (&self.speaks_for, &mut v) {
            m.insert("speaks_for".into(), s.as_str().into());
        }
        v
    }

    pub fn from_value(v: &Value) -> Result<CollectiveDef> {
        let id = req_str(v, "id")?;
        let targets = v.get("targets").ok_or_else(|| bad(format!("collective {id} has no targets")))?;
        let mut score = Vec::new();
        for s in v.get("score").and_then(Value::as_list).unwrap_or(&[]) {
            score.push((req_str(s, "belief")?, int(s, "weight", 1)));
        }
        Ok(CollectiveDef {
            group: req_str(v, "group")?,
            speaks_for: v.get("speaks_for").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
            target_believed: req_str(targets, "believed")?,
            target_equals: targets.get("equals").filter(|e| **e != Value::Null).cloned(),
            score,
            min_score: int(v, "min_score", i64::MIN / 4),
            per_target: int(v, "per_target", 1).max(0) as usize,
            max_active: int(v, "max_active", 0).max(0) as usize,
            assigns: req_str(v, "assigns")?,
            required_capabilities: names(v, "capabilities"),
            lease_ticks: int(v, "lease_ticks", 10),
            interval: int(v, "interval", 1),
            priority_class: int(v, "priority_class", 0),
            compulsory: v.get("compulsory").and_then(Value::as_bool).unwrap_or(false),
            id,
        })
    }
}

pub(crate) fn assignment_value(a: &AssignmentRecord, target: Option<&String>) -> Value {
    Value::map([
        ("id", a.assignment_id.as_str().into()),
        ("issuer", a.issuer_id.as_str().into()),
        ("recipient", a.recipient_id.as_str().into()),
        ("activity", a.activity_def_id.as_str().into()),
        ("scope", a.scope.as_str().into()),
        ("priority_class", a.priority_class.into()),
        ("deadline_tick", a.deadline_tick.map_or(Value::Null, Value::from)),
        ("compulsory", a.compulsory.into()),
        ("status", a.status.as_str().into()),
        ("cause", a.cause.as_str().into()),
        ("target", target.map_or(Value::Null, |t| t.as_str().into())),
    ])
}

fn status_from(s: &str) -> AssignmentStatus {
    AssignmentStatus::ALL.into_iter().find(|x| x.as_str() == s).unwrap_or(AssignmentStatus::Proposed)
}

/// The part of a snapshot this module owns (fidelity requests and demand, the assignment ledger with its targets
/// and counter, the collective cooldowns), as `AnimusKernel::parse_life` reads it and `apply_life` takes it in.
pub(crate) struct ParsedLife {
    observation_demand: BTreeMap<String, i64>,
    fidelity_requests: BTreeMap<String, (FidelityProfile, String)>,
    fidelity_released: BTreeSet<String>,
    assignments: BTreeMap<String, AssignmentRecord>,
    assignment_targets: BTreeMap<String, String>,
    next_assignment_seq: u64,
    collective_cooldowns: BTreeMap<(String, String), Tick>,
}

// ----------------------------------------------------------------------------------------------- affordances

/// What an agent believes of an opportunity (spec 14.3): whether it is available, the action it offers, and the
/// place it is at. The sensors below teach these three predicates and `affordances` reads them.
pub const AFFORDANCE_AVAILABLE: &str = "available";
pub const AFFORDANCE_OFFERS: &str = "offers";
pub const AFFORDANCE_AT: &str = "at";

/// The reference semantic location sensors (spec 14.3): an event that describes an opportunity (`offer`, with
/// `available`, and usually `action` and `place`) tells whoever may see it that the opportunity is `available`,
/// what it `offers`, and where it is `at`. Agents then choose it with their ordinary goals and actions.
pub fn affordance_perception() -> Vec<PerceptionRule> {
    [(AFFORDANCE_AVAILABLE, "available"), (AFFORDANCE_OFFERS, "action"), (AFFORDANCE_AT, "place")]
        .into_iter()
        .map(|(predicate, field)| PerceptionRule {
            id: format!("perception:affordance_{predicate}"),
            event_type: "*".into(),
            subject: PerceptionSource::Payload("offer".into()),
            predicate: PerceptionSource::Literal(predicate.into()),
            value: PerceptionSource::Payload(field.into()),
            confidence: 1000,
            confidence_from: None,
            recipients: PerceptionRecipients::Visible,
            expires_after: None,
            evidence_fields: vec!["event_id".into(), "place".into()],
            repeat: crate::beliefs::Repeat::Remember,
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------ the kernel

impl AnimusKernel {
    /// The settings of a profile under the kernel's policy; the defaults when there is no policy.
    pub fn profile_settings(&self, profile: FidelityProfile) -> ProfileSettings {
        self.fidelity_policy.as_ref().map_or_else(ProfileSettings::default, |p| p.settings(profile))
    }

    /// How much an agent is being observed, 0..=1000 (spec 12.1 observation demand). The host sets it; the
    /// policy's rules read it.
    pub fn set_observation_demand(&mut self, agent_id: &str, demand: i64) -> Result<()> {
        if !self.agents.contains_key(agent_id) {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")));
        }
        if demand <= 0 {
            self.observation_demand.remove(agent_id);
        } else {
            self.observation_demand.insert(agent_id.into(), demand.min(1000));
        }
        Ok(())
    }

    /// Whether an agent can change hands now: none of its intents is awaiting an outcome (spec 12.2 step 2).
    pub fn at_safe_point(&self, agent_id: &str) -> bool {
        self.intents.open_of(agent_id).is_empty()
    }

    /// A host asks for an agent at a profile, carried out by `executor` (the profile's own executor if `None`).
    /// The request outranks the policy until it is withdrawn. It is applied now if the agent is at a safe point
    /// (the checkpoint is returned), otherwise at its next one (`None`).
    pub fn request_fidelity(&mut self, agent_id: &str, profile: FidelityProfile, executor: Option<&str>) -> Result<Option<FidelityCheckpoint>> {
        if !self.agents.contains_key(agent_id) {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")));
        }
        if let Some(cohort) = self.cohort_of(agent_id) {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("{agent_id} is a member of cohort {cohort}: its profile changes when the cohort is expanded or reverted")));
        }
        let executor = executor.map(str::to_string).unwrap_or_else(|| self.profile_settings(profile).executor);
        self.fidelity_requests.insert(agent_id.into(), (profile, executor.clone()));
        if !self.at_safe_point(agent_id) {
            return Ok(None);
        }
        self.change_fidelity(agent_id, profile, &executor, "HOST_REQUEST", true).map(Some)
    }

    /// The host gives an agent back: the policy chooses its profile again, and its executor changes with a new
    /// epoch, now if it is at a safe point, otherwise at its next one.
    pub fn withdraw_fidelity_request(&mut self, agent_id: &str) -> Result<Option<FidelityCheckpoint>> {
        if self.fidelity_requests.remove(agent_id).is_none() {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("{agent_id} is not held by a host request")));
        }
        // A cohort's member is given back to the policy, which takes it up once the cohort is expanded or reverted.
        if self.cohort_of(agent_id).is_some() {
            return Ok(None);
        }
        if !self.at_safe_point(agent_id) {
            self.fidelity_released.insert(agent_id.into());
            return Ok(None);
        }
        let (profile, executor, reason) = self.policy_choice(agent_id, &mut BTreeMap::new());
        self.change_fidelity(agent_id, profile, &executor, &format!("RELEASED:{reason}"), true).map(Some)
    }

    fn change_fidelity(&mut self, agent_id: &str, target: FidelityProfile, executor: &str, reason: &str, force: bool) -> Result<FidelityCheckpoint> {
        let now = self.tick();
        let active = self.intents.open_of(agent_id).first().map(|i| i.intent_id.clone());
        // A write of the actor's record settles its stored needs first (ANIMUS-WP2 3.5 point 1).
        self.wake(agent_id);
        let agent = self.agents.get_mut(agent_id).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")))?;
        let cp = self.fidelity.transition(agent, target, executor, now, 0, active, Vec::new(), force)?;
        // A new profile may decide more or less often; let the agent decide at once under it.
        agent.next_decision_tick = now;
        for act in self.activities.values_mut().filter(|a| a.subject_id == agent_id && !a.status.is_terminal()) {
            act.executor_id = Some(executor.to_string());
            act.execution_epoch = Some(cp.execution_epoch);
        }
        self.fidelity_released.remove(agent_id);
        self.record_event(agent_id, event::FIDELITY_CHANGED, target.as_str(), reason);
        Ok(cp)
    }

    /// What the policy holds an agent at: `(profile, executor, the rule's id)`. `held` counts agents already
    /// placed at each profile this round, for the budgets.
    fn policy_choice(&self, agent_id: &str, held: &mut BTreeMap<String, usize>) -> (FidelityProfile, String, String) {
        let Some(agent) = self.agents.get(agent_id) else { return (FidelityProfile::Individual, DEFAULT_EXECUTOR.into(), "default".into()) };
        let Some(policy) = &self.fidelity_policy else { return (agent.fidelity, DEFAULT_EXECUTOR.into(), "no_policy".into()) };
        let demand = self.observation_demand.get(agent_id).copied().unwrap_or(0);
        let significance = agent.current_goal.as_ref().and_then(|g| self.goals.iter().find(|d| &d.id == g)).map_or(0, |g| g.priority_class);
        let room = |profile: FidelityProfile, held: &mut BTreeMap<String, usize>| {
            let max = policy.declared(profile).map_or(0, |s| s.max_agents);
            let n = held.entry(profile.as_str().to_string()).or_insert(0);
            if max == 0 || *n < max {
                *n += 1;
                true
            } else {
                false
            }
        };
        for r in &policy.rules {
            if !r.archetypes.is_empty() && !r.archetypes.contains(&agent.archetype) {
                continue;
            }
            let slack = if agent.fidelity == r.profile { policy.hysteresis } else { 0 };
            if demand >= r.min_demand - slack && significance >= r.min_significance && room(r.profile, held) {
                return (r.profile, policy.settings(r.profile).executor, r.id.clone());
            }
        }
        room(policy.default_profile, held);
        (policy.default_profile, policy.settings(policy.default_profile).executor, "default".into())
    }

    /// One round of fidelity selection (spec 12.1): host requests first, then the most observed and the most
    /// significant, so a budget goes to those who need it most. An agent changes only at a safe point, and a pin
    /// or the minimum residence time keeps it where it is.
    pub(crate) fn apply_fidelity(&mut self) {
        if self.fidelity_policy.is_none() && self.fidelity_requests.is_empty() && self.fidelity_released.is_empty() {
            return;
        }
        self.fidelity.min_residence_ticks = self.fidelity_policy.as_ref().map_or(0, |p| p.min_residence_ticks);
        let mut order: Vec<(bool, i64, i64, String)> = self
            .agents
            .iter()
            .filter(|(_, a)| a.lifecycle == AgentLifecycle::Active)
            // A cohort's member keeps the aggregate profile while the cohort's ledger holds it: only the cohort's
            // expansion or revert changes it (spec 12.2), so neither the policy nor a request moves it alone.
            .filter(|(id, _)| self.cohort_of(id).is_none())
            .map(|(id, a)| {
                let significance = a.current_goal.as_ref().and_then(|g| self.goals.iter().find(|d| &d.id == g)).map_or(0, |g| g.priority_class);
                (!self.fidelity_requests.contains_key(id), -self.observation_demand.get(id).copied().unwrap_or(0), -significance, id.clone())
            })
            .collect();
        order.sort();
        let mut held: BTreeMap<String, usize> = BTreeMap::new();
        for (_, _, _, id) in order {
            let (target, executor, reason, force) = match self.fidelity_requests.get(&id).cloned() {
                Some((profile, executor)) => {
                    *held.entry(profile.as_str().to_string()).or_insert(0) += 1;
                    (profile, executor, "HOST_REQUEST".to_string(), true)
                }
                None => {
                    let (p, e, r) = self.policy_choice(&id, &mut held);
                    let released = self.fidelity_released.contains(&id);
                    (p, e, if released { format!("RELEASED:{r}") } else { r }, released)
                }
            };
            let current = self.agents.get(&id).map(|a| a.fidelity);
            let executor_now = self.fidelity.leases.current(&id).map(|l| l.holder.clone()).unwrap_or_default();
            if (current != Some(target) || executor_now != executor) && self.at_safe_point(&id) {
                let _ = self.change_fidelity(&id, target, &executor, &reason, force);
            }
        }
    }

    /// Whether an agent at its present profile is told about an event that was not addressed to it.
    pub(crate) fn hears_broadcasts(&self, agent_id: &str) -> bool {
        match (&self.fidelity_policy, self.agents.get(agent_id)) {
            (Some(p), Some(a)) => p.declared(a.fidelity).map_or(true, |s| s.observes == ObservationDetail::All),
            _ => true,
        }
    }

    pub(crate) fn decision_interval(&self, agent_id: &str) -> Tick {
        match (&self.fidelity_policy, self.agents.get(agent_id)) {
            (Some(p), Some(a)) => p.declared(a.fidelity).map_or(1, |s| s.decision_interval.max(1)),
            _ => 1,
        }
    }

    // ------------------------------------------------------------------------------------------ collectives

    fn collective_sources(&self, def: &CollectiveDef) -> Vec<String> {
        match &def.speaks_for {
            Some(s) => vec![s.clone()],
            None => vec![def.id.clone()],
        }
    }

    /// The most confident integer belief about `{target}.<predicate>` among the collective's sources.
    fn collective_factor(&self, sources: &[String], target: &str, predicate: &str) -> Option<(i64, String)> {
        let key = (target.to_string(), predicate.to_string());
        sources
            .iter()
            .filter_map(|s| self.beliefs.get(s).and_then(|b| b.beliefs.get(&key)).and_then(|b| b.value.as_int().map(|v| (b.confidence, v, s.clone()))))
            .max_by(|a, b| a.0.cmp(&b.0).then(b.2.cmp(&a.2)))
            .map(|(_, v, s)| (v, s))
    }

    fn end_assignment(&mut self, assignment_id: &str, status: AssignmentStatus, reason: &str) {
        let Some(a) = self.assignments.get(assignment_id).cloned() else { return };
        if self.update_assignment_status(assignment_id, status).is_err() {
            return;
        }
        let now = self.tick();
        let Some(target) = self.assignment_targets.get(assignment_id).cloned() else { return };
        let Some(def) = self.collective_defs.iter().find(|d| d.id == a.issuer_id).cloned() else { return };
        let evidence = Value::map([("assignment", assignment_id.into()), ("collective", def.id.as_str().into()), ("ended", status.as_str().into()), ("reason", reason.into())]);
        // The member is told its orders are over; the leader hears how it went, as a report from the member. An
        // observation that does not fit the queue is carried, not dropped (spec 13).
        self.carry_observation(Observation {
            recipient: a.recipient_id.clone(),
            subject: target.clone(),
            predicate: def.assigns.clone(),
            value: false.into(),
            tick: now,
            source: format!("assignment:{assignment_id}"),
            confidence: 1000,
            expiry_tick: None,
            evidence: evidence.clone(),
        });
        if let Some(leader) = def.speaks_for.as_ref().filter(|l| self.agents.contains_key(*l)) {
            self.carry_observation(Observation {
                recipient: leader.clone(),
                subject: target.clone(),
                predicate: format!("{}_outcome", def.assigns),
                value: status.as_str().into(),
                tick: now,
                source: format!("report:{}", a.recipient_id),
                confidence: 1000,
                expiry_tick: None,
                evidence,
            });
        }
        if status != AssignmentStatus::Fulfilled {
            // A target that just went wrong is left alone for one lease before anyone is sent again.
            self.collective_cooldowns.insert((def.id.clone(), target), now + def.lease_ticks.max(1));
        }
    }

    /// An intent's outcome, reported up (A5.3): an active assignment whose target the intent named is fulfilled
    /// by a committed outcome and failed by a refused one.
    pub(crate) fn report_to_collectives(&mut self, agent_id: &str, parameters: &Value, committed: bool, reason: &str) {
        if self.assignments.is_empty() {
            return;
        }
        let named: BTreeSet<&str> = parameters.as_map().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str).collect();
        let done: Vec<String> = self
            .assignments
            .values()
            .filter(|a| a.recipient_id == agent_id && a.status == AssignmentStatus::Active)
            .filter(|a| self.assignment_targets.get(&a.assignment_id).map_or(false, |t| named.contains(t.as_str())))
            .map(|a| a.assignment_id.clone())
            .collect();
        for id in done {
            self.end_assignment(&id, if committed { AssignmentStatus::Fulfilled } else { AssignmentStatus::Failed }, reason);
        }
    }

    /// One round for every collective (A5): expire overdue assignments, rank the targets it believes in, and
    /// assign free members to the best, within its limits.
    pub(crate) fn run_collectives(&mut self) {
        if self.collective_defs.is_empty() {
            return;
        }
        let now = self.tick();
        for def in self.collective_defs.clone() {
            let overdue: Vec<String> = self
                .assignments
                .values()
                .filter(|a| a.issuer_id == def.id && !a.status.is_terminal() && a.deadline_tick.map_or(false, |d| now >= d))
                .map(|a| a.assignment_id.clone())
                .collect();
            for id in overdue {
                self.end_assignment(&id, AssignmentStatus::Expired, "DEADLINE");
            }
            if def.interval > 1 && now % def.interval != 0 {
                continue;
            }
            let all_members: Vec<String> =
                self.agents.values().filter(|a| a.lifecycle == AgentLifecycle::Active && a.memberships.contains(&def.group)).map(|a| a.agent_id.clone()).collect();
            let member_set: BTreeSet<String> = all_members.iter().cloned().collect();
            match self.collectives.get_mut(&def.id) {
                Some(c) if c.members != member_set => {
                    c.members = member_set;
                    c.revision += 1;
                }
                Some(_) => {}
                None => {
                    let mut c = CollectiveAgent::new(&def.id);
                    c.members = member_set;
                    c.delegated_scopes.insert(def.group.clone());
                    if def.compulsory {
                        c.compulsory_scopes.insert(def.group.clone());
                    }
                    let _ = self.register_collective(c);
                }
            }
            // Candidates and their ranking come from beliefs alone.
            // A collective that speaks for nobody holds what it is told in a store of its own.
            if def.speaks_for.is_none() {
                // A collective is not an actor: the wake is nothing for it (ANIMUS-WP2 3.5 point 1's letter).
                self.wake(&def.id);
                self.beliefs.get_or_insert_with(def.id.clone(), || BeliefStore::new(64));
            }
            let sources = self.collective_sources(&def);
            let empty = BeliefStore::default();
            let targets: BTreeSet<String> =
                sources.iter().flat_map(|s| self.beliefs.get(s).unwrap_or(&empty).subjects_with(&def.target_believed, def.target_equals.as_ref())).map(str::to_string).collect();
            let candidates: Vec<UtilityCandidate> = targets
                .iter()
                .filter(|t| self.collective_cooldowns.get(&(def.id.clone(), (*t).clone())).map_or(true, |until| now >= *until))
                .map(|t| UtilityCandidate {
                    id: t.clone(),
                    eligible: true,
                    factors: def.score.iter().filter_map(|(p, _)| self.collective_factor(&sources, t, p).map(|(v, _)| (p.clone(), v))).collect(),
                    payload: Value::Null,
                })
                .collect();
            let ranking = UtilityEvaluator { weights: def.score.iter().cloned().collect(), min_score: def.min_score }.evaluate(&candidates, 4096);

            let open = |k: &AnimusKernel| -> Vec<AssignmentRecord> { k.assignments.values().filter(|a| a.issuer_id == def.id && !a.status.is_terminal()).cloned().collect() };
            let busy: BTreeSet<String> = open(self).iter().map(|a| a.recipient_id.clone()).collect();
            let mut free: Vec<(usize, String)> = all_members
                .iter()
                .filter(|m| !busy.contains(*m))
                // A member at the aggregate profile decides as its cohort and answers no assignment (spec 12.1).
                .filter(|m| self.decides_individually(m))
                .filter(|m| self.agents.get(*m).map_or(false, |a| def.required_capabilities.iter().all(|c| a.capabilities.contains(c))))
                .map(|m| (self.open_intents_of(m), m.clone()))
                .collect();
            free.sort();
            let mut free: Vec<String> = free.into_iter().map(|(_, m)| m).collect();
            let mut total = open(self).len();
            for (target, score, _) in ranking.ranked {
                let taken = open(self).iter().filter(|a| self.assignment_targets.get(&a.assignment_id) == Some(&target)).count();
                let mut slots = def.per_target.saturating_sub(taken);
                while slots > 0 && !free.is_empty() && (def.max_active == 0 || total < def.max_active) {
                    let member = free.remove(0);
                    let id = format!("assignment.{}", self.next_assignment_seq);
                    let record = AssignmentRecord {
                        assignment_id: id.clone(),
                        issuer_id: def.id.clone(),
                        recipient_id: member.clone(),
                        activity_def_id: def.assigns.clone(),
                        scope: def.group.clone(),
                        priority_class: def.priority_class,
                        deadline_tick: Some(now + def.lease_ticks.max(1)),
                        compulsory: def.compulsory,
                        status: AssignmentStatus::Proposed,
                        cause: format!("{target} scored {score}"),
                    };
                    if self.propose_assignment(record).is_err() {
                        continue;
                    }
                    self.assignment_targets.insert(id.clone(), target.clone());
                    // The member answers for itself (A5.2): by its own priorities, more important business declining,
                    // judged on what it would choose to do now on its own beliefs; or by the decision point, when one
                    // stands in front. One rule for every collective (`decide_assignment`).
                    let proposed = self.assignments[&id].clone();
                    let (accept, reason) = self.decide_assignment(&proposed);
                    if self.respond_assignment(&id, accept, reason).is_err() || !accept {
                        continue;
                    }
                    let ranked_on: Vec<Value> = def
                        .score
                        .iter()
                        .filter_map(|(p, _)| self.collective_factor(&sources, &target, p).map(|(_, holder)| self.beliefs[&holder].cite(&format!("{target}.{p}"))))
                        .collect();
                    // The order is an observation; one that does not fit the queue is carried, not dropped (spec 13).
                    self.carry_observation(Observation {
                        recipient: member.clone(),
                        subject: target.clone(),
                        predicate: def.assigns.clone(),
                        value: true.into(),
                        tick: now,
                        source: format!("assignment:{id}"),
                        confidence: 1000,
                        expiry_tick: None,
                        evidence: Value::map([
                            ("assignment", id.as_str().into()),
                            ("collective", def.id.as_str().into()),
                            ("score", score.into()),
                            ("ranked_on", Value::List(ranked_on)),
                        ]),
                    });
                    slots -= 1;
                    total += 1;
                }
            }
        }
    }

    // --------------------------------------------------------------------------------------------- reading

    /// The opportunities an agent knows of (spec 14.3): each subject it holds an `available` belief about, with
    /// what it offers and where, as the agent believes them.
    pub fn affordances(&self, agent_id: &str) -> Vec<Value> {
        let Some(bs) = self.beliefs.get(agent_id) else { return Vec::new() };
        bs.subjects_with(AFFORDANCE_AVAILABLE, None)
            .into_iter()
            .map(|s| {
                Value::map([
                    ("id", s.into()),
                    ("available", bs.get(&s, AFFORDANCE_AVAILABLE).clone()),
                    ("offers", bs.get(&s, AFFORDANCE_OFFERS).clone()),
                    ("at", bs.get(&s, AFFORDANCE_AT).clone()),
                ])
            })
            .collect()
    }

    /// Assignments, open and ended, with their targets.
    pub fn assignments_value(&self) -> Value {
        Value::List(self.assignments.values().map(|a| assignment_value(a, self.assignment_targets.get(&a.assignment_id))).collect())
    }

    /// The part of a snapshot this module owns; `Null` when every field and counter is at its initial value.
    pub(crate) fn life_snapshot(&self) -> Value {
        if self.observation_demand.is_empty()
            && self.fidelity_requests.is_empty()
            && self.fidelity_released.is_empty()
            && self.assignments.is_empty()
            && self.collective_cooldowns.is_empty()
            && self.next_assignment_seq == 0
        {
            return Value::Null;
        }
        Value::map([
            ("demand", Value::Map(self.observation_demand.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())),
            (
                "requests",
                Value::Map(self.fidelity_requests.iter().map(|(k, (p, e))| (k.into(), Value::map([("profile", p.as_str().into()), ("executor", e.as_str().into())]))).collect()),
            ),
            ("released", Value::List(self.fidelity_released.iter().map(|a| a.as_str().into()).collect())),
            ("assignments", self.assignments_value()),
            ("next_assignment_seq", (self.next_assignment_seq as i64).into()),
            (
                "cooldowns",
                Value::List(self.collective_cooldowns.iter().map(|((c, t), until)| Value::map([("collective", c.as_str().into()), ("target", t.as_str().into()), ("until", (*until).into())])).collect()),
            ),
        ])
    }

    /// The part of a snapshot this module owns, read and not yet applied (the kernel's `Restored` reads all of a
    /// snapshot before any of it replaces its state).
    pub(crate) fn parse_life(v: &Value) -> ParsedLife {
        let observation_demand = v.get("demand").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, x)| x.as_int().map(|i| (k.into(), i))).collect()).unwrap_or_default();
        let fidelity_requests = v
            .get("requests")
            .and_then(Value::as_map)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, r)| Some((k.into(), (FidelityProfile::parse(r.get("profile")?.as_str()?)?, r.get("executor")?.as_str()?.to_string()))))
                    .collect()
            })
            .unwrap_or_default();
        let fidelity_released = names(v, "released");
        let mut assignments = BTreeMap::new();
        let mut assignment_targets = BTreeMap::new();
        for a in v.get("assignments").and_then(Value::as_list).unwrap_or(&[]) {
            let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let id = text("id");
            if let Some(t) = a.get("target").and_then(Value::as_str) {
                assignment_targets.insert(id.clone(), t.to_string());
            }
            assignments.insert(
                id.clone(),
                AssignmentRecord {
                    assignment_id: id,
                    issuer_id: text("issuer"),
                    recipient_id: text("recipient"),
                    activity_def_id: text("activity"),
                    scope: text("scope"),
                    priority_class: int(a, "priority_class", 0),
                    deadline_tick: a.get("deadline_tick").and_then(Value::as_int),
                    compulsory: a.get("compulsory").and_then(Value::as_bool).unwrap_or(false),
                    status: status_from(&text("status")),
                    cause: text("cause"),
                },
            );
        }
        // Assignment ids are never reused (spec 7.2): the counter is not below the number of any `assignment.N` the
        // snapshot holds, whatever a damaged snapshot says. A snapshot that holds none restores the counter it saved:
        // a fresh kernel starts at 0, and a session saved before its first assignment loads to the same run.
        let highest = assignments.keys().filter_map(|id| id.strip_prefix("assignment.").and_then(|n| n.parse::<u64>().ok())).max();
        let saved = int(v, "next_assignment_seq", 0).max(0) as u64;
        let next_assignment_seq = highest.map_or(saved, |h| saved.max(h.saturating_add(1)));
        let collective_cooldowns = v
            .get("cooldowns")
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .filter_map(|c| Some(((c.get("collective")?.as_str()?.to_string(), c.get("target")?.as_str()?.to_string()), c.get("until")?.as_int()?)))
            .collect();
        ParsedLife { observation_demand, fidelity_requests, fidelity_released, assignments, assignment_targets, next_assignment_seq, collective_cooldowns }
    }

    /// Takes the part of a snapshot this module owns into the kernel: it replaces what the kernel held.
    pub(crate) fn apply_life(&mut self, life: ParsedLife) {
        let ParsedLife { observation_demand, fidelity_requests, fidelity_released, assignments, assignment_targets, next_assignment_seq, collective_cooldowns } = life;
        self.observation_demand = observation_demand;
        self.fidelity_requests = fidelity_requests;
        self.fidelity_released = fidelity_released;
        self.assignments = assignments;
        self.assignment_targets = assignment_targets;
        self.next_assignment_seq = next_assignment_seq;
        self.collective_cooldowns = collective_cooldowns;
    }
}
