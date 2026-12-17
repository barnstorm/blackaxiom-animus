//! Core ANIMUS data types: deployment modes, lifecycle states, agents, intents, outcomes, and fidelity (spec 2-5, 7, 11, 12).

use nexus::message::{req_int, req_str};
use nexus::{ErrorCode, NexusError, RecordRef, Result, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeploymentMode {
    #[default]
    Headless,
    Integrated,
    ExternalWorld,
    Distributed,
    /// Read-only mode: emits proposals only, never issues state-changing commands (V-003).
    Observation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceState {
    Created,
    Initializing,
    Ready,
    Running,
    Paused,
    Draining,
    Stopped,
    Failed,
}

impl InstanceState {
    pub fn as_str(self) -> &'static str {
        match self {
            InstanceState::Created => "CREATED",
            InstanceState::Initializing => "INITIALIZING",
            InstanceState::Ready => "READY",
            InstanceState::Running => "RUNNING",
            InstanceState::Paused => "PAUSED",
            InstanceState::Draining => "DRAINING",
            InstanceState::Stopped => "STOPPED",
            InstanceState::Failed => "FAILED",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ClockAuthority {
    #[default]
    Kernel,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SyncMode {
    #[default]
    Strict,
    BoundedStaleness(Tick),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum FidelityProfile {
    Embodied,
    #[default]
    Individual,
    EventBased,
    Aggregate,
}

impl FidelityProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            FidelityProfile::Embodied => "embodied",
            FidelityProfile::Individual => "individual",
            FidelityProfile::EventBased => "event_based",
            FidelityProfile::Aggregate => "aggregate",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "embodied" => Some(FidelityProfile::Embodied),
            "individual" => Some(FidelityProfile::Individual),
            "event_based" => Some(FidelityProfile::EventBased),
            "aggregate" => Some(FidelityProfile::Aggregate),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentLifecycle {
    Active,
    Suspended,
    Migrating,
    Retired,
}

/// Persistent agent record (spec 7.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRecord {
    pub agent_id: String,
    pub world_entity: Option<RecordRef>,
    pub archetype: String,
    pub lifecycle: AgentLifecycle,
    pub location: Option<String>,
    pub needs: BTreeMap<String, i64>,
    pub capabilities: BTreeSet<String>,
    pub preferences: BTreeMap<String, i64>,
    pub memberships: BTreeSet<String>,
    /// Observer policies the host granted the actor, besides its own `belief:<entity>` policy: the policies an
    /// event may be scoped to for it to reach the actor (I-06). Saved with the agent; a snapshot from before
    /// grants none.
    pub observer_policies: BTreeSet<String>,
    /// Goals the world ended for this actor (completed, expired or cancelled: NEXUS 7, the world's word is final),
    /// which its own selection does not choose again until the world sets one of them afresh. A goal the actor
    /// itself left for another is not among them. Saved with the agent; a snapshot from before holds none.
    pub ended_goals: BTreeSet<String>,
    pub current_goal: Option<String>,
    /// The current goal, when it is uninterruptible and its plan stage proved that no plan reaches it: a failed goal,
    /// which does not hold the actor against another (spec 9.2; see `motivation::held_goal`). Cleared when a plan for it
    /// is made or another goal is taken up. Saved with the agent when set; a snapshot from before holds none.
    pub failed_goal: Option<String>,
    pub goal_since_tick: Tick,
    pub fidelity: FidelityProfile,
    pub fidelity_pinned: bool,
    pub fidelity_since_tick: Tick,
    pub next_decision_tick: Tick,
}

impl AgentRecord {
    /// The actor's id in the world: its world entity's `namespace:local_id`, or its own id when it has none
    /// (in the reference world an actor is its own entity).
    pub fn entity_id(&self) -> String {
        self.world_entity.as_ref().map(|r| format!("{}:{}", r.namespace, r.local_id)).unwrap_or_else(|| self.agent_id.clone())
    }

    pub fn new(agent_id: &str, archetype: &str) -> Self {
        AgentRecord {
            agent_id: agent_id.into(),
            world_entity: None,
            archetype: archetype.into(),
            lifecycle: AgentLifecycle::Active,
            location: None,
            needs: BTreeMap::new(),
            capabilities: BTreeSet::new(),
            preferences: BTreeMap::new(),
            memberships: BTreeSet::new(),
            observer_policies: BTreeSet::new(),
            ended_goals: BTreeSet::new(),
            current_goal: None,
            failed_goal: None,
            goal_since_tick: 0,
            fidelity: FidelityProfile::Individual,
            fidelity_pinned: false,
            fidelity_since_tick: 0,
            next_decision_tick: 0,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut v = self.base_value();
        // Written only when it is not the usual state, so existing snapshots keep their hash.
        let lifecycle = match self.lifecycle {
            AgentLifecycle::Active => None,
            AgentLifecycle::Suspended => Some("suspended"),
            AgentLifecycle::Migrating => Some("migrating"),
            AgentLifecycle::Retired => Some("retired"),
        };
        if let Value::Map(m) = &mut v {
            if let Some(entity) = &self.world_entity {
                m.insert("world_entity".into(), entity.to_value());
            }
            if !self.observer_policies.is_empty() {
                m.insert("observer_policies".into(), Value::List(self.observer_policies.iter().map(|s| s.as_str().into()).collect()));
            }
            if !self.ended_goals.is_empty() {
                m.insert("ended_goals".into(), Value::List(self.ended_goals.iter().map(|s| s.as_str().into()).collect()));
            }
            if let Some(g) = &self.failed_goal {
                m.insert("failed_goal".into(), g.as_str().into());
            }
            if let Some(l) = lifecycle {
                m.insert("lifecycle".into(), l.into());
            }
            if self.goal_since_tick != 0 {
                m.insert("goal_since_tick".into(), self.goal_since_tick.into());
            }
            if self.fidelity_since_tick != 0 {
                m.insert("fidelity_since_tick".into(), self.fidelity_since_tick.into());
            }
            if self.fidelity_pinned {
                m.insert("fidelity_pinned".into(), true.into());
            }
        }
        v
    }

    fn base_value(&self) -> Value {
        Value::map([
            ("agent_id", self.agent_id.as_str().into()),
            ("archetype", self.archetype.as_str().into()),
            ("location", self.location.as_deref().map_or(Value::Null, Value::from)),
            ("needs", Value::Map(self.needs.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())),
            ("capabilities", Value::List(self.capabilities.iter().map(|s| s.as_str().into()).collect())),
            ("preferences", Value::Map(self.preferences.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())),
            ("memberships", Value::List(self.memberships.iter().map(|s| s.as_str().into()).collect())),
            ("current_goal", self.current_goal.as_deref().map_or(Value::Null, Value::from)),
            ("fidelity", self.fidelity.as_str().into()),
            ("next_decision_tick", self.next_decision_tick.into()),
        ])
    }
}

/// Action execution state machine (spec 11.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntentStatus {
    Proposed,
    Validating,
    Reserved,
    Rejected,
    Dispatched,
    Running,
    Cancelling,
    Reconciling,
    Committed,
    Failed,
    Cancelled,
}

impl IntentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            IntentStatus::Proposed => "proposed",
            IntentStatus::Validating => "validating",
            IntentStatus::Reserved => "reserved",
            IntentStatus::Rejected => "rejected",
            IntentStatus::Dispatched => "dispatched",
            IntentStatus::Running => "running",
            IntentStatus::Cancelling => "cancelling",
            IntentStatus::Reconciling => "reconciling",
            IntentStatus::Committed => "committed",
            IntentStatus::Failed => "failed",
            IntentStatus::Cancelled => "cancelled",
        }
    }

    /// The state a snapshot writes under `as_str`; `None` for any other name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "proposed" => Some(IntentStatus::Proposed),
            "validating" => Some(IntentStatus::Validating),
            "reserved" => Some(IntentStatus::Reserved),
            "rejected" => Some(IntentStatus::Rejected),
            "dispatched" => Some(IntentStatus::Dispatched),
            "running" => Some(IntentStatus::Running),
            "cancelling" => Some(IntentStatus::Cancelling),
            "reconciling" => Some(IntentStatus::Reconciling),
            "committed" => Some(IntentStatus::Committed),
            "failed" => Some(IntentStatus::Failed),
            "cancelled" => Some(IntentStatus::Cancelled),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, IntentStatus::Rejected | IntentStatus::Committed | IntentStatus::Failed | IntentStatus::Cancelled)
    }
}

/// Action intent envelope tracked in the kernel's durable operation journal (spec 11.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionIntent {
    pub intent_id: String,
    pub agent_id: String,
    pub action_type: String,
    pub parameters: Value,
    pub requested_tick: Tick,
    pub deadline_tick: Option<Tick>,
    pub expected_revisions: BTreeMap<String, String>,
    pub idempotency_key: String,
    pub execution_epoch: u64,
    pub status: IntentStatus,
    pub executor_id: String,
    /// Progress percentage 0..=1000 preserved across fidelity transitions (V-011).
    pub progress: i64,
    pub reservations: Vec<String>,
}

impl ActionIntent {
    /// The intent as the journal and a snapshot write it. The revisions each authority is expected at and the
    /// reservations (spec 11.1, 17) are written when the intent holds any, so a snapshot from before keeps its hash.
    pub fn to_value(&self) -> Value {
        let mut v = Value::map([
            ("intent_id", self.intent_id.as_str().into()),
            ("agent_id", self.agent_id.as_str().into()),
            ("action_type", self.action_type.as_str().into()),
            ("parameters", self.parameters.clone()),
            ("requested_tick", self.requested_tick.into()),
            ("deadline_tick", self.deadline_tick.map_or(Value::Null, Value::from)),
            ("idempotency_key", self.idempotency_key.as_str().into()),
            ("execution_epoch", (self.execution_epoch as i64).into()),
            ("status", self.status.as_str().into()),
            ("executor_id", self.executor_id.as_str().into()),
            ("progress", self.progress.into()),
        ]);
        if let Value::Map(m) = &mut v {
            if !self.expected_revisions.is_empty() {
                m.insert("expected_revisions".into(), Value::Map(self.expected_revisions.iter().map(|(k, r)| (k.into(), r.as_str().into())).collect()));
            }
            if !self.reservations.is_empty() {
                m.insert("reservations".into(), Value::List(self.reservations.iter().map(|s| s.as_str().into()).collect()));
            }
        }
        v
    }
}

/// Internal carrier key inside `ActionOutcome::effects` that preserves source compatibility with external
/// struct literals while exposing explicit top-level `"consumed_resources"` on the wire, in `payload_hash`,
/// and in kernel accounting (ANIMUS SPECIFICATION.md §11.2; tw 409).
pub const CONSUMED_RESOURCES_CARRIER_KEY: &str = "$animus.consumed_resources";
const WRAPPED_EFFECTS_CARRIER_KEY: &str = "$animus.effects";

pub fn parse_consumed_resources(v: &Value) -> Result<BTreeMap<String, i64>> {
    let m = v
        .as_map()
        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "consumed_resources must be a map of resource name to non-negative integer"))?;
    let mut out = BTreeMap::new();
    for (k, val) in m {
        if k.trim().is_empty() {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "consumed_resources keys must be non-empty"));
        }
        let n = val
            .as_int()
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("consumed_resources[{k}] must be an integer")))?;
        if n < 0 {
            return Err(NexusError::new(ErrorCode::InvalidSchema, format!("consumed_resources[{k}] must not be negative")));
        }
        out.insert(k.to_string(), n);
    }
    Ok(out)
}

/// Authoritative terminal outcome delivered back to the kernel (spec 11.2, V-009).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionOutcome {
    pub intent_id: String,
    pub outcome_id: String,
    pub status: IntentStatus,
    pub completion_tick: Tick,
    pub effects: Value,
    pub event_refs: Vec<String>,
    pub reason_code: String,
}

impl ActionOutcome {
    /// Attaches explicit `consumed_resources` accounting to this outcome (spec §11.2, tw 409).
    /// Validates that every resource name is non-empty and every amount is non-negative.
    pub fn with_consumed_resources(mut self, resources: BTreeMap<String, i64>) -> Result<Self> {
        for (k, v) in &resources {
            if k.trim().is_empty() {
                return Err(NexusError::new(ErrorCode::InvalidSchema, "consumed_resources keys must be non-empty"));
            }
            if *v < 0 {
                return Err(NexusError::new(ErrorCode::InvalidSchema, format!("consumed_resources[{k}] must not be negative")));
            }
        }
        let cr_val = Value::Map(resources.into_iter().map(|(k, v)| (k.into(), Value::Int(v))).collect());
        match &mut self.effects {
            Value::Map(m) => {
                m.insert(CONSUMED_RESOURCES_CARRIER_KEY.into(), cr_val);
            }
            other => {
                let prev = std::mem::replace(other, Value::Null);
                let mut m = BTreeMap::new();
                if prev != Value::Null {
                    m.insert(WRAPPED_EFFECTS_CARRIER_KEY.into(), prev);
                }
                m.insert(CONSUMED_RESOURCES_CARRIER_KEY.into(), cr_val);
                self.effects = Value::Map(m.into());
            }
        }
        Ok(self)
    }

    /// Reads and validates explicit `consumed_resources` attached to this outcome (spec §11.2, tw 409).
    pub fn consumed_resources(&self) -> Result<BTreeMap<String, i64>> {
        match self.effects.get(CONSUMED_RESOURCES_CARRIER_KEY) {
            None | Some(Value::Null) => Ok(BTreeMap::new()),
            Some(v) => parse_consumed_resources(v),
        }
    }

    /// Returns the actual effects payload without the internal `consumed_resources` carrier.
    pub fn actual_effects(&self) -> Value {
        match &self.effects {
            Value::Map(m) if m.contains_key(CONSUMED_RESOURCES_CARRIER_KEY) => {
                if let Some(wrapped) = m.get(WRAPPED_EFFECTS_CARRIER_KEY) {
                    wrapped.clone()
                } else {
                    let mut cleaned = m.clone();
                    cleaned.remove(CONSUMED_RESOURCES_CARRIER_KEY);
                    if cleaned.is_empty() { Value::Null } else { Value::Map(cleaned) }
                }
            }
            other => other.clone(),
        }
    }

    /// Canonical SHA-256 hash of the outcome's semantic payload (NEXUS §9, I-12; BA-CAR-002 INT-02.T2):
    /// covers `intent_id`, `status`, `effects`, `consumed_resources`, `event_refs`, and `reason_code`.
    /// `outcome_id` and `completion_tick` are excluded (mirroring `nexus::Intent::payload_hash` excluding
    /// `operation_id` and `effective_tick`) so a redelivery at a later tick stays idempotent while any
    /// conflicting semantic payload under the same `outcome_id` is refused with `DuplicateConflict`.
    pub fn payload_hash(&self) -> String {
        let mut v = self.to_value();
        if let Value::Map(m) = &mut v {
            m.remove("outcome_id");
            m.remove("completion_tick");
        }
        nexus::json::hash(&v)
    }

    /// The outcome as a message carries it (spec 11.2: "A terminal outcome must include the intent identifier,
    /// status, completion tick, actual effects or committed event references, consumed resources, and reason
    /// code").
    pub fn to_value(&self) -> Value {
        let mut v = Value::map([
            ("intent_id", self.intent_id.as_str().into()),
            ("outcome_id", self.outcome_id.as_str().into()),
            ("status", self.status.as_str().into()),
            ("completion_tick", self.completion_tick.into()),
            ("effects", self.actual_effects()),
            ("event_refs", Value::List(self.event_refs.iter().map(|s| s.as_str().into()).collect())),
            ("reason_code", self.reason_code.as_str().into()),
        ]);
        if let Ok(cr) = self.consumed_resources() {
            if !cr.is_empty() {
                if let Value::Map(m) = &mut v {
                    m.insert("consumed_resources".into(), Value::Map(cr.into_iter().map(|(k, n)| (k.into(), Value::Int(n))).collect()));
                }
            }
        }
        v
    }

    /// The outcome as an executor reports it: the message with the executor that reports it and the execution epoch
    /// of the lease it acted under (spec 12.2, "Reject stale executor commands with an old epoch"; I-14).
    pub fn to_value_from(&self, executor_id: &str, execution_epoch: u64) -> Value {
        let mut v = self.to_value();
        if let Value::Map(m) = &mut v {
            m.insert(crate::vocabulary::message::EXECUTOR_ID.into(), executor_id.into());
            m.insert(crate::vocabulary::message::EXECUTION_EPOCH.into(), (execution_epoch as i64).into());
        }
        v
    }

    /// Who an outcome message says reported it: the executor and the epoch it acted under, named together or not at
    /// all. `None` when it names neither: the word of the intent's executor of record, as the world's receipt through
    /// the contract is. One of the two alone, or an epoch below zero, is malformed (`InvalidSchema`).
    pub fn reporter_of(v: &Value) -> Result<Option<(String, u64)>> {
        let executor = v.get(crate::vocabulary::message::EXECUTOR_ID);
        let epoch = v.get(crate::vocabulary::message::EXECUTION_EPOCH);
        match (executor, epoch) {
            (None, None) => Ok(None),
            (Some(e), Some(n)) => match (e.as_str(), n.as_int().and_then(|n| u64::try_from(n).ok())) {
                (Some(e), Some(n)) => Ok(Some((e.to_string(), n))),
                _ => Err(NexusError::new(ErrorCode::InvalidSchema, "an outcome's executor is a name and its epoch a count")),
            },
            _ => Err(NexusError::new(ErrorCode::InvalidSchema, "an outcome names its executor and its epoch together or not at all")),
        }
    }

    /// Reads an outcome. The intent, the outcome's own id and a known status are required of every one; a
    /// terminal one must also say when it completed and why. Effects and event references may be left out.
    pub fn from_value(v: &Value) -> Result<Self> {
        let status_name = req_str(v, "status")?;
        let status = IntentStatus::parse(&status_name).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("unknown intent status {status_name:?}")))?;
        let (completion_tick, reason_code) = if status.is_terminal() {
            (req_int(v, "completion_tick")?, req_str(v, "reason_code")?)
        } else {
            (v.get("completion_tick").and_then(Value::as_int).unwrap_or(0), v.get("reason_code").and_then(Value::as_str).unwrap_or("").to_string())
        };
        let mut outcome = ActionOutcome {
            intent_id: req_str(v, "intent_id")?,
            outcome_id: req_str(v, "outcome_id")?,
            status,
            completion_tick,
            effects: v.get("effects").cloned().unwrap_or(Value::Null),
            event_refs: v.get("event_refs").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            reason_code,
        };
        if let Some(cr) = v.get("consumed_resources") {
            if !matches!(cr, Value::Null) {
                let parsed = parse_consumed_resources(cr)?;
                if !parsed.is_empty() {
                    outcome = outcome.with_consumed_resources(parsed)?;
                }
            }
        }
        Ok(outcome)
    }
}
