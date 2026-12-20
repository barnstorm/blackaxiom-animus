//! ANIMUS Addendum 01: Persistent activities, routines, collective agency, assignments,
//! deterministic behavioral adaptation, and fidelity calibration fixtures (A4, A5, A8, A10).

use nexus::{ErrorCode, Label, NexusError, Result, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

// ============================================================================
// A4: Persistent Activities & Routines (AN-V023, AN-V024, AN-V025)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityStatus {
    Proposed,
    Active,
    Suspending,
    Suspended,
    Abandoning,
    Abandoned,
    Completed,
    Failed,
    Rejected,
    Cancelled,
}

impl ActivityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ActivityStatus::Proposed => "proposed",
            ActivityStatus::Active => "active",
            ActivityStatus::Suspending => "suspending",
            ActivityStatus::Suspended => "suspended",
            ActivityStatus::Abandoning => "abandoning",
            ActivityStatus::Abandoned => "abandoned",
            ActivityStatus::Completed => "completed",
            ActivityStatus::Failed => "failed",
            ActivityStatus::Rejected => "rejected",
            ActivityStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        use ActivityStatus::*;
        [Proposed, Active, Suspending, Suspended, Abandoning, Abandoned, Completed, Failed, Rejected, Cancelled]
            .into_iter()
            .find(|x| x.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, ActivityStatus::Abandoned | ActivityStatus::Completed | ActivityStatus::Failed | ActivityStatus::Rejected | ActivityStatus::Cancelled)
    }

    /// Validates transitions per Addendum 01 §A4.3.
    pub fn can_transition_to(self, next: ActivityStatus) -> bool {
        use ActivityStatus::*;
        match self {
            Proposed => matches!(next, Active | Rejected | Cancelled),
            Active => matches!(next, Suspending | Completed | Failed | Abandoning),
            Suspending => matches!(next, Suspended | Completed | Failed),
            Suspended => matches!(next, Active | Abandoning | Failed),
            Abandoning => matches!(next, Abandoned | Completed | Failed),
            Abandoned | Completed | Failed | Rejected | Cancelled => false,
        }
    }
}

/// Persistent activity instance surviving replanning, save/restore, controller transfer, and fidelity change (A4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityInstance {
    pub activity_id: String,
    pub definition_id: String,
    pub subject_id: String,
    pub goal_refs: Vec<String>,
    pub commitment_refs: Vec<String>,
    pub conflict_scope: String,
    pub interruptible: bool,
    pub status: ActivityStatus,
    pub created_tick: Tick,
    pub confirmed_units: i64,
    pub estimated_units: i64,
    pub required_units: i64,
    pub active_plan_id: Option<String>,
    pub active_intent_ids: Vec<String>,
    pub reservation_refs: Vec<String>,
    pub next_wake_tick: Tick,
    pub revision: u64,
    pub interruption_cause: Option<String>,
    /// The executor currently carrying out this activity and the lease epoch under which it acts (NEXUS §13;
    /// ANIMUS §12.2, Addendum A4.2, A10; BA-CAR-002 INT-02.T1). Written to snapshots only when set.
    pub executor_id: Option<String>,
    pub execution_epoch: Option<u64>,
}

impl ActivityInstance {
    pub fn new(activity_id: &str, definition_id: &str, subject_id: &str, required_units: i64, tick: Tick) -> Self {
        ActivityInstance {
            activity_id: activity_id.into(),
            definition_id: definition_id.into(),
            subject_id: subject_id.into(),
            goal_refs: Vec::new(),
            commitment_refs: Vec::new(),
            conflict_scope: "default".into(),
            interruptible: true,
            status: ActivityStatus::Proposed,
            created_tick: tick,
            confirmed_units: 0,
            estimated_units: 0,
            required_units: required_units.max(1),
            active_plan_id: None,
            active_intent_ids: Vec::new(),
            reservation_refs: Vec::new(),
            next_wake_tick: tick,
            revision: 1,
            interruption_cause: None,
            executor_id: None,
            execution_epoch: None,
        }
    }

    pub fn transition(&mut self, next: ActivityStatus) -> Result<()> {
        if !self.status.can_transition_to(next) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("activity {} cannot transition {} -> {}", self.activity_id, self.status.as_str(), next.as_str()),
            ));
        }
        self.status = next;
        self.revision += 1;
        Ok(())
    }

    /// Records confirmed progress units (only from committed outcomes) and auto-completes when required_units reached.
    /// Rejects arithmetic overflow (spec §3, tw 405).
    pub fn record_confirmed_progress(&mut self, units: i64) -> Result<()> {
        if units < 0 {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "progress units must be non-negative"));
        }
        let next = self
            .confirmed_units
            .checked_add(units)
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "activity progress arithmetic overflow"))?;
        self.confirmed_units = next.min(self.required_units);
        self.estimated_units = self.estimated_units.max(self.confirmed_units);
        self.revision += 1;
        if self.confirmed_units >= self.required_units && self.status == ActivityStatus::Active {
            self.transition(ActivityStatus::Completed)?;
        }
        Ok(())
    }

    /// The instance as a snapshot writes it. The five fields a save used to lose (goal_refs, commitment_refs,
    /// active_intent_ids, reservation_refs and interruption_cause; spec 17, A12) are written when they hold
    /// anything, so a snapshot from before keeps its hash.
    pub fn to_value(&self) -> Value {
        let mut v = Value::map([
            ("activity_id", self.activity_id.as_str().into()),
            ("definition_id", self.definition_id.as_str().into()),
            ("subject_id", self.subject_id.as_str().into()),
            ("conflict_scope", self.conflict_scope.as_str().into()),
            ("interruptible", self.interruptible.into()),
            ("status", self.status.as_str().into()),
            ("created_tick", self.created_tick.into()),
            ("confirmed_units", self.confirmed_units.into()),
            ("estimated_units", self.estimated_units.into()),
            ("required_units", self.required_units.into()),
            ("active_plan_id", self.active_plan_id.as_deref().map_or(Value::Null, Value::from)),
            ("next_wake_tick", self.next_wake_tick.into()),
            ("revision", (self.revision as i64).into()),
        ]);
        let strings = |list: &[String]| Value::List(list.iter().map(|s| s.as_str().into()).collect());
        if let Value::Map(m) = &mut v {
            if !self.goal_refs.is_empty() {
                m.insert("goal_refs".into(), strings(&self.goal_refs));
            }
            if !self.commitment_refs.is_empty() {
                m.insert("commitment_refs".into(), strings(&self.commitment_refs));
            }
            if !self.active_intent_ids.is_empty() {
                m.insert("active_intent_ids".into(), strings(&self.active_intent_ids));
            }
            if !self.reservation_refs.is_empty() {
                m.insert("reservation_refs".into(), strings(&self.reservation_refs));
            }
            if let Some(cause) = &self.interruption_cause {
                m.insert("interruption_cause".into(), cause.as_str().into());
            }
            if let Some(executor) = &self.executor_id {
                m.insert("executor_id".into(), executor.as_str().into());
            }
            if let Some(epoch) = self.execution_epoch {
                m.insert("execution_epoch".into(), (epoch as i64).into());
            }
        }
        v
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let mut a = ActivityInstance::new(
            v.get("activity_id")?.as_str()?,
            v.get("definition_id")?.as_str()?,
            v.get("subject_id")?.as_str()?,
            v.get("required_units").and_then(Value::as_int).unwrap_or(1),
            v.get("created_tick").and_then(Value::as_int).unwrap_or(0),
        );
        a.conflict_scope = v.get("conflict_scope").and_then(Value::as_str).unwrap_or("default").into();
        a.interruptible = v.get("interruptible").and_then(Value::as_bool).unwrap_or(true);
        a.status = v.get("status").and_then(Value::as_str).and_then(ActivityStatus::parse).unwrap_or(ActivityStatus::Active);
        a.confirmed_units = v.get("confirmed_units").and_then(Value::as_int).unwrap_or(0);
        a.estimated_units = v.get("estimated_units").and_then(Value::as_int).unwrap_or(0);
        a.active_plan_id = v.get("active_plan_id").and_then(Value::as_str).map(str::to_string);
        a.next_wake_tick = v.get("next_wake_tick").and_then(Value::as_int).unwrap_or(0);
        a.revision = v.get("revision").and_then(Value::as_int).unwrap_or(1) as u64;
        // Saved with schema 2; a snapshot from before holds none of them.
        let list = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        a.goal_refs = list("goal_refs");
        a.commitment_refs = list("commitment_refs");
        a.active_intent_ids = list("active_intent_ids");
        a.reservation_refs = list("reservation_refs");
        a.interruption_cause = v.get("interruption_cause").and_then(Value::as_str).map(str::to_string);
        a.executor_id = match v.get("executor_id") {
            None | Some(Value::Null) => None,
            Some(Value::Str(s)) => Some(s.to_string()),
            Some(_) => return None,
        };
        a.execution_epoch = match v.get("execution_epoch") {
            None | Some(Value::Null) => None,
            Some(Value::Int(e)) if *e >= 0 => Some(*e as u64),
            Some(_) => return None,
        };
        Some(a)
    }
}

/// Recurring routine generating persistent activities with idempotent occurrence keys (A4.4, AN-V025).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutineDef {
    pub routine_id: String,
    pub subject_id: String,
    pub activity_def_id: String,
    pub required_units: i64,
    pub interval_ticks: Tick,
    pub next_due_tick: Tick,
    pub recurrence_index: u64,
    pub max_overlap: usize,
    pub conflict_scope: String,
    /// Stable occurrence keys (`<routine_id>:<recurrence_index>`) already created so restore never duplicates.
    pub created_keys: BTreeSet<String>,
    /// The goal definitions the activity serves (addendum A4.1, A4.2): each occurrence cites them. Empty for a
    /// routine registered by hand, or from a snapshot written before the field existed.
    pub goal_refs: Vec<String>,
}

impl RoutineDef {
    pub fn new(routine_id: &str, subject_id: &str, activity_def_id: &str, interval_ticks: Tick, first_tick: Tick) -> Self {
        RoutineDef {
            routine_id: routine_id.into(),
            subject_id: subject_id.into(),
            activity_def_id: activity_def_id.into(),
            required_units: 1,
            interval_ticks: interval_ticks.max(1),
            next_due_tick: first_tick,
            recurrence_index: 1,
            max_overlap: 1,
            conflict_scope: "routine".into(),
            created_keys: BTreeSet::new(),
            goal_refs: Vec::new(),
        }
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("routine_id", self.routine_id.as_str().into()),
            ("subject_id", self.subject_id.as_str().into()),
            ("activity_def_id", self.activity_def_id.as_str().into()),
            ("required_units", self.required_units.into()),
            ("interval_ticks", self.interval_ticks.into()),
            ("next_due_tick", self.next_due_tick.into()),
            ("recurrence_index", (self.recurrence_index as i64).into()),
            ("max_overlap", (self.max_overlap as i64).into()),
            ("conflict_scope", self.conflict_scope.as_str().into()),
            ("created_keys", Value::List(self.created_keys.iter().map(|s| s.as_str().into()).collect())),
            ("goal_refs", Value::List(self.goal_refs.iter().map(|s| s.as_str().into()).collect())),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let mut r = RoutineDef::new(
            v.get("routine_id")?.as_str()?,
            v.get("subject_id")?.as_str()?,
            v.get("activity_def_id")?.as_str()?,
            v.get("interval_ticks").and_then(Value::as_int).unwrap_or(1),
            v.get("next_due_tick").and_then(Value::as_int).unwrap_or(0),
        );
        r.required_units = v.get("required_units").and_then(Value::as_int).unwrap_or(1);
        r.recurrence_index = v.get("recurrence_index").and_then(Value::as_int).unwrap_or(1) as u64;
        r.max_overlap = v.get("max_overlap").and_then(Value::as_int).unwrap_or(1) as usize;
        r.conflict_scope = v.get("conflict_scope").and_then(Value::as_str).unwrap_or("routine").into();
        r.created_keys = v
            .get("created_keys")
            .and_then(Value::as_list)
            .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        r.goal_refs = v.get("goal_refs").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Some(r)
    }
}

// ============================================================================
// A5: Collective Agency & Assignments (AN-V030, AN-V031)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignmentStatus {
    Proposed,
    Accepted,
    Declined,
    Active,
    Suspended,
    Fulfilled,
    Failed,
    Revoked,
    Expired,
}

impl AssignmentStatus {
    pub const ALL: [AssignmentStatus; 9] = [
        AssignmentStatus::Proposed,
        AssignmentStatus::Accepted,
        AssignmentStatus::Declined,
        AssignmentStatus::Active,
        AssignmentStatus::Suspended,
        AssignmentStatus::Fulfilled,
        AssignmentStatus::Failed,
        AssignmentStatus::Revoked,
        AssignmentStatus::Expired,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            AssignmentStatus::Proposed => "proposed",
            AssignmentStatus::Accepted => "accepted",
            AssignmentStatus::Declined => "declined",
            AssignmentStatus::Active => "active",
            AssignmentStatus::Suspended => "suspended",
            AssignmentStatus::Fulfilled => "fulfilled",
            AssignmentStatus::Failed => "failed",
            AssignmentStatus::Revoked => "revoked",
            AssignmentStatus::Expired => "expired",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "proposed" => Some(AssignmentStatus::Proposed),
            "accepted" => Some(AssignmentStatus::Accepted),
            "declined" => Some(AssignmentStatus::Declined),
            "active" => Some(AssignmentStatus::Active),
            "suspended" => Some(AssignmentStatus::Suspended),
            "fulfilled" => Some(AssignmentStatus::Fulfilled),
            "failed" => Some(AssignmentStatus::Failed),
            "revoked" => Some(AssignmentStatus::Revoked),
            "expired" => Some(AssignmentStatus::Expired),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            AssignmentStatus::Declined | AssignmentStatus::Fulfilled | AssignmentStatus::Failed | AssignmentStatus::Revoked | AssignmentStatus::Expired
        )
    }

    pub fn can_transition_to(self, next: AssignmentStatus) -> bool {
        use AssignmentStatus::*;
        match self {
            Proposed => matches!(next, Accepted | Declined | Revoked | Expired),
            Accepted => matches!(next, Active | Suspended | Revoked | Expired | Failed),
            Active => matches!(next, Fulfilled | Failed | Suspended | Revoked | Expired),
            Suspended => matches!(next, Active | Revoked | Expired | Failed),
            Declined | Fulfilled | Failed | Revoked | Expired => false,
        }
    }
}

/// Configured response when a collective assignment is declined, failed, or expired (A5.2, A5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectiveFailurePolicy {
    Replan,
    Reassign,
    Escalate,
    Abort,
}

impl Default for CollectiveFailurePolicy {
    fn default() -> Self {
        CollectiveFailurePolicy::Replan
    }
}

impl CollectiveFailurePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            CollectiveFailurePolicy::Replan => "replan",
            CollectiveFailurePolicy::Reassign => "reassign",
            CollectiveFailurePolicy::Escalate => "escalate",
            CollectiveFailurePolicy::Abort => "abort",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "replan" => Some(CollectiveFailurePolicy::Replan),
            "reassign" => Some(CollectiveFailurePolicy::Reassign),
            "escalate" => Some(CollectiveFailurePolicy::Escalate),
            "abort" => Some(CollectiveFailurePolicy::Abort),
            _ => None,
        }
    }
}

/// One step of a collective's shared plan with separate assignment and progress tracking (A5.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedPlanTask {
    pub step_index: usize,
    pub action_step: String,
    pub scope: String,
    pub assignee: Option<String>,
    pub assignment_id: Option<String>,
    pub status: AssignmentStatus,
    pub declined_by: BTreeSet<String>,
    /// The intent the assignee issued for this step once it accepted the assignment (A5.3: "Store one plan
    /// definition with separate progress records"): the intent's outcome is the assignment's.
    pub intent_id: Option<String>,
}

impl SharedPlanTask {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("step_index", (self.step_index as i64).into()),
            ("action_step", self.action_step.as_str().into()),
            ("scope", self.scope.as_str().into()),
            ("assignee", self.assignee.as_deref().map_or(Value::Null, Value::from)),
            ("assignment_id", self.assignment_id.as_deref().map_or(Value::Null, Value::from)),
            ("status", self.status.as_str().into()),
            ("declined_by", Value::List(self.declined_by.iter().map(|s| s.as_str().into()).collect())),
            ("intent_id", self.intent_id.as_deref().map_or(Value::Null, Value::from)),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        Some(SharedPlanTask {
            step_index: v.get("step_index").and_then(Value::as_int).unwrap_or(0) as usize,
            action_step: v.get("action_step")?.as_str()?.to_string(),
            scope: v.get("scope").and_then(Value::as_str).unwrap_or("").to_string(),
            assignee: v.get("assignee").and_then(Value::as_str).map(str::to_string),
            assignment_id: v.get("assignment_id").and_then(Value::as_str).map(str::to_string),
            status: v.get("status").and_then(Value::as_str).and_then(AssignmentStatus::parse).unwrap_or(AssignmentStatus::Proposed),
            declined_by: v
                .get("declined_by")
                .and_then(Value::as_list)
                .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            intent_id: v.get("intent_id").and_then(Value::as_str).map(str::to_string),
        })
    }
}

/// Collective agent coordinating members through authorized assignments (A5.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectiveAgent {
    pub subject_id: String,
    pub members: BTreeSet<String>,
    /// Scopes this collective is authorized to assign, as its registration declares them: the authority when no
    /// world owns capabilities (the host fills the world slot).
    pub delegated_scopes: BTreeSet<String>,
    /// Scopes for which this collective has explicit declared compulsory assignment authority (A5.2: "A compulsory
    /// assignment requires explicit domain authority"). Distinct from ordinary `delegated_scopes`: delegation
    /// alone does not authorize compulsory assignments. When a world owns capabilities, the world grants
    /// compulsory authority via `compulsory:<scope>` or `compulsory:*` in `granted_scopes` (or within a group
    /// whose membership the world holds for the recipient).
    pub compulsory_scopes: BTreeSet<String>,
    /// The scopes the world granted the collective, projected from the world's own authority events (`authority.granted`
    /// to the collective's subject id, `authority.revoked`). When a world owns capabilities, only these may be delegated
    /// (A5.2: "The registered group or world authority must validate the issuer's rights").
    pub granted_scopes: BTreeSet<String>,
    pub collective_goals: Vec<String>,
    pub shared_plan_steps: Vec<String>,
    pub revision: u64,
    /// Optional designated leader: told when a step is escalated. Its beliefs reach the collective only as observations
    /// addressed to the collective (A5.1: "Do not infer that membership grants access to private beliefs").
    pub leader_id: Option<String>,
    /// Scope used when proposing assignments for shared plan tasks; validated against `delegated_scopes`.
    pub assignment_scope: String,
    /// Configured response on declined, failed, or expired assignments (A5.2, A5.3).
    pub failure_policy: CollectiveFailurePolicy,
    /// Currently selected collective goal (A5.1).
    pub active_goal: Option<String>,
    /// The active goal, when it is uninterruptible and its plan stage proved that no plan reaches it: a failed goal,
    /// which does not hold the collective against another (spec 9.2; see `motivation::held_goal`). Cleared when a plan
    /// for it is made or another goal is taken up.
    pub failed_goal: Option<String>,
    /// Shared plan tasks with per-step assignment progress (A5.3).
    pub shared_plan: Vec<SharedPlanTask>,
    /// Whether assignments are compulsory (requires explicit domain authority, A5.2).
    pub compulsory: bool,
    /// Priority class of assignments issued by this collective.
    pub priority_class: i64,
    /// Lease duration in ticks for assignments issued by this collective.
    pub lease_ticks: Tick,
    /// When true, the kernel runs the autonomous goal-selection, planning, and assignment lifecycle for this collective.
    pub autonomous: bool,
    /// When true, each recipient answers for itself when the assignment is proposed (its own priorities, or the
    /// decision point when one is installed); when false, a host answers for it through `respond_assignment`.
    pub auto_accept: bool,
}

impl CollectiveAgent {
    pub fn new(subject_id: &str) -> Self {
        CollectiveAgent {
            subject_id: subject_id.into(),
            members: BTreeSet::new(),
            delegated_scopes: BTreeSet::new(),
            compulsory_scopes: BTreeSet::new(),
            granted_scopes: BTreeSet::new(),
            collective_goals: Vec::new(),
            shared_plan_steps: Vec::new(),
            revision: 1,
            leader_id: None,
            assignment_scope: String::new(),
            failure_policy: CollectiveFailurePolicy::Replan,
            active_goal: None,
            failed_goal: None,
            shared_plan: Vec::new(),
            compulsory: false,
            priority_class: 0,
            lease_ticks: 10,
            autonomous: false,
            auto_accept: true,
        }
    }

    /// The collective as a snapshot writes it (A12: "collective records"): a registered collective and the scopes
    /// delegated to it survive a restore, so an assignment it issues afterwards is authorised.
    pub fn to_value(&self) -> Value {
        let mut m = std::collections::BTreeMap::new();
        m.insert("subject_id".into(), self.subject_id.as_str().into());
        m.insert("members".into(), Value::List(self.members.iter().map(|s| s.as_str().into()).collect()));
        m.insert("delegated_scopes".into(), Value::List(self.delegated_scopes.iter().map(|s| s.as_str().into()).collect()));
        if !self.compulsory_scopes.is_empty() {
            m.insert("compulsory_scopes".into(), Value::List(self.compulsory_scopes.iter().map(|s| s.as_str().into()).collect()));
        }
        // Written only when the world granted something, so a collective without grants keeps its snapshot as it was.
        if !self.granted_scopes.is_empty() {
            m.insert("granted_scopes".into(), Value::List(self.granted_scopes.iter().map(|s| s.as_str().into()).collect()));
        }
        m.insert("collective_goals".into(), Value::List(self.collective_goals.iter().map(|s| s.as_str().into()).collect()));
        m.insert("shared_plan_steps".into(), Value::List(self.shared_plan_steps.iter().map(|s| s.as_str().into()).collect()));
        m.insert("revision".into(), (self.revision as i64).into());
        // Autonomous lifecycle fields written only when non-default so passive collectives keep their exact hash.
        if let Some(ref leader) = self.leader_id {
            m.insert("leader_id".into(), leader.as_str().into());
        }
        if !self.assignment_scope.is_empty() {
            m.insert("assignment_scope".into(), self.assignment_scope.as_str().into());
        }
        if self.failure_policy != CollectiveFailurePolicy::Replan {
            m.insert("failure_policy".into(), self.failure_policy.as_str().into());
        }
        if let Some(ref g) = self.active_goal {
            m.insert("active_goal".into(), g.as_str().into());
        }
        if let Some(ref g) = self.failed_goal {
            m.insert("failed_goal".into(), g.as_str().into());
        }
        if !self.shared_plan.is_empty() {
            m.insert("shared_plan".into(), Value::List(self.shared_plan.iter().map(SharedPlanTask::to_value).collect()));
        }
        if self.compulsory {
            m.insert("compulsory".into(), true.into());
        }
        if self.priority_class != 0 {
            m.insert("priority_class".into(), self.priority_class.into());
        }
        if self.lease_ticks != 10 {
            m.insert("lease_ticks".into(), self.lease_ticks.into());
        }
        if self.autonomous {
            m.insert("autonomous".into(), true.into());
        }
        if !self.auto_accept {
            m.insert("auto_accept".into(), false.into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let names = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Some(CollectiveAgent {
            subject_id: v.get("subject_id")?.as_str()?.to_string(),
            members: names("members"),
            delegated_scopes: names("delegated_scopes"),
            compulsory_scopes: names("compulsory_scopes"),
            granted_scopes: names("granted_scopes"),
            collective_goals: v.get("collective_goals").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            shared_plan_steps: v.get("shared_plan_steps").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            revision: v.get("revision").and_then(Value::as_int).unwrap_or(1) as u64,
            leader_id: v.get("leader_id").and_then(Value::as_str).map(str::to_string),
            assignment_scope: v.get("assignment_scope").and_then(Value::as_str).unwrap_or("").to_string(),
            failure_policy: v
                .get("failure_policy")
                .and_then(Value::as_str)
                .and_then(CollectiveFailurePolicy::parse)
                .unwrap_or(CollectiveFailurePolicy::Replan),
            active_goal: v.get("active_goal").and_then(Value::as_str).map(str::to_string),
            failed_goal: v.get("failed_goal").and_then(Value::as_str).map(str::to_string),
            shared_plan: v
                .get("shared_plan")
                .and_then(Value::as_list)
                .map(|l| l.iter().filter_map(SharedPlanTask::from_value).collect())
                .unwrap_or_default(),
            compulsory: v.get("compulsory").and_then(Value::as_bool).unwrap_or(false),
            priority_class: v.get("priority_class").and_then(Value::as_int).unwrap_or(0),
            lease_ticks: v.get("lease_ticks").and_then(Value::as_int).unwrap_or(10),
            autonomous: v.get("autonomous").and_then(Value::as_bool).unwrap_or(false),
            auto_accept: v.get("auto_accept").and_then(Value::as_bool).unwrap_or(true),
        })
    }
}

/// Authorized assignment from a collective/issuer to a recipient (A5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssignmentRecord {
    pub assignment_id: String,
    pub issuer_id: String,
    pub recipient_id: String,
    pub activity_def_id: String,
    pub scope: String,
    pub priority_class: i64,
    pub deadline_tick: Option<Tick>,
    pub compulsory: bool,
    pub status: AssignmentStatus,
    pub cause: String,
}

impl AssignmentRecord {
    pub fn transition(&mut self, next: AssignmentStatus) -> Result<()> {
        if !self.status.can_transition_to(next) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("assignment {} cannot transition {} -> {}", self.assignment_id, self.status.as_str(), next.as_str()),
            ));
        }
        self.status = next;
        Ok(())
    }
}

// ============================================================================
// A8: Behavioral Adaptation (AN-V032)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdaptationRule {
    pub rule_id: String,
    pub target_field: String,
    pub min_value: i64,
    pub max_value: i64,
    /// Fixed-point learning rate in 0..=1000 (e.g. 200 = 0.20).
    pub learning_rate: i64,
}

impl AdaptationRule {
    /// The reference formula: `old` moved toward `observed_value` by the rate, within the bounds. Whole numbers, and
    /// what is left of a division is dropped.
    pub fn step(&self, old: i64, observed_value: i64) -> Result<i64> {
        let rate = self.learning_rate.clamp(0, 1000);
        let diff = observed_value
            .checked_sub(old)
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "adaptation delta arithmetic overflow"))?;
        let scaled = diff
            .checked_mul(rate)
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "adaptation rate arithmetic overflow"))?;
        let delta = scaled / 1000;
        Ok(old
            .checked_add(delta)
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "adaptation estimate arithmetic overflow"))?
            .clamp(self.min_value, self.max_value))
    }
}

/// Whom one event has taught by one rule, and until when that is remembered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taught {
    pub until: Tick,
    /// In the order of their labels, each once.
    pub actors: Vec<Label>,
}

/// Deterministic, bounded, idempotent behavioral adaptation engine (A8, AN-V032).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdaptationEngine {
    pub rules: BTreeMap<String, AdaptationRule>,
    /// `(subject_id, target_field) -> estimate`
    pub estimates: BTreeMap<(String, String), i64>,
    /// Applied idempotency keys `(rule_id, subject_id, source_id)` so each evidence applies once.
    pub applied_keys: BTreeSet<String>,
    /// What authored rules have taught: by event, then by rule. One entry serves every actor the event taught, since
    /// one event may teach them all.
    pub taught: BTreeMap<String, BTreeMap<String, Taught>>,
    /// The events to forget, by the tick each is due. Made from `taught` on a restore.
    due: BTreeMap<Tick, Vec<(String, String)>>,
}

impl AdaptationEngine {
    /// Records that this event has taught this actor by this rule; false when it already has. The record is kept until
    /// `until` (A8: "retention policy"), counted from the first actor it taught.
    pub fn teach(&mut self, rule_id: &str, event_id: &str, actor: Label, until: Tick) -> bool {
        if let Some(taught) = self.taught.get_mut(event_id).and_then(|rules| rules.get_mut(rule_id)) {
            let Err(at) = taught.actors.binary_search(&actor) else { return false };
            taught.actors.insert(at, actor);
            return true;
        }
        self.remember(event_id, rule_id, Taught { until, actors: vec![actor] });
        true
    }

    /// Puts a record in, with the tick it is due to be forgotten. The actors are in order.
    pub(crate) fn remember(&mut self, event_id: &str, rule_id: &str, taught: Taught) {
        self.due.entry(taught.until).or_default().push((event_id.to_string(), rule_id.to_string()));
        self.taught.entry(event_id.to_string()).or_default().insert(rule_id.to_string(), taught);
    }

    /// Forgets the events whose rule no longer keeps them.
    pub fn prune(&mut self, now: Tick) {
        while let Some(entry) = self.due.first_entry().filter(|e| *e.key() <= now) {
            for (event, rule) in entry.remove() {
                if let Some(rules) = self.taught.get_mut(&event) {
                    rules.remove(&rule);
                    if rules.is_empty() {
                        self.taught.remove(&event);
                    }
                }
            }
        }
    }

    pub fn register_rule(&mut self, rule: AdaptationRule) {
        self.rules.insert(rule.rule_id.clone(), rule);
    }

    /// Updates a subject's estimate from a permitted observed outcome.
    /// Rejects concealed/unpermitted evidence (`permitted == false`) and ignores duplicate keys (`Ok(None)`).
    pub fn adapt(
        &mut self,
        rule_id: &str,
        subject_id: &str,
        source_id: &str,
        observed_value: i64,
        permitted: bool,
    ) -> Result<Option<i64>> {
        if !permitted {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("concealed or unpermitted evidence {source_id} cannot drive adaptation"),
            ));
        }
        let rule = self
            .rules
            .get(rule_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown adaptation rule {rule_id}")))?
            .clone();
        let key = format!("{rule_id}:{subject_id}:{source_id}");
        if self.applied_keys.contains(&key) {
            return Ok(None);
        }
        let ek = (subject_id.to_string(), rule.target_field.clone());
        let old = match self.estimates.get(&ek).copied() {
            Some(v) => v,
            None => rule
                .min_value
                .checked_add(rule.max_value)
                .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "adaptation bounds arithmetic overflow"))?
                / 2,
        };
        let updated = rule.step(old, observed_value)?;
        self.applied_keys.insert(key);
        self.estimates.insert(ek, updated);
        Ok(Some(updated))
    }

    pub fn estimate(&self, subject_id: &str, target_field: &str) -> Option<i64> {
        self.estimates.get(&(subject_id.into(), target_field.into())).copied()
    }
}

// ============================================================================
// A10: Fidelity Calibration Fixtures (AN-V040)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationSample {
    pub duration_ticks: i64,
    pub conserved_resources: BTreeMap<String, i64>,
    pub obligations_fulfilled: u64,
    pub success_rate_permille: i64, // 0..=1000
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationFixture {
    pub action_class: String,
    pub max_duration_delta: i64,
    pub max_success_rate_delta: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationReport {
    pub action_class: String,
    pub passed: bool,
    pub exact_invariants_match: bool,
    pub duration_delta: i64,
    pub success_rate_delta: i64,
    pub reason: String,
}

impl CalibrationFixture {
    /// Compares abstract and embodied samples: requires exact agreement on conserved resources
    /// and mandatory obligations, and bounded tolerance on duration and stochastic success rate (A10, AN-V040).
    pub fn verify(&self, abstract_sample: &CalibrationSample, embodied_sample: &CalibrationSample) -> CalibrationReport {
        let exact_ok = abstract_sample.conserved_resources == embodied_sample.conserved_resources
            && abstract_sample.obligations_fulfilled == embodied_sample.obligations_fulfilled;
        let dur_delta = (abstract_sample.duration_ticks - embodied_sample.duration_ticks).abs();
        let rate_delta = (abstract_sample.success_rate_permille - embodied_sample.success_rate_permille).abs();
        let tol_ok = dur_delta <= self.max_duration_delta && rate_delta <= self.max_success_rate_delta;
        let passed = exact_ok && tol_ok;
        let reason = if !exact_ok {
            "conserved resources or mandatory obligations diverged".into()
        } else if !tol_ok {
            format!("tolerance exceeded: duration_delta={dur_delta}, rate_delta={rate_delta}")
        } else {
            "OK".into()
        };
        CalibrationReport {
            action_class: self.action_class.clone(),
            passed,
            exact_invariants_match: exact_ok,
            duration_delta: dur_delta,
            success_rate_delta: rate_delta,
            reason,
        }
    }
}

// ============================================================================
// AN-07: Generic Counterparty Negotiation & Proposal Lifecycle
// ============================================================================

/// Lifecycle state of a domain-neutral counterparty proposal (BA-CAR-001 AN-07).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalStatus {
    Proposed,
    Countered,
    Accepted,
    Rejected,
    Expired,
    Committed,
}

impl ProposalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProposalStatus::Proposed => "proposed",
            ProposalStatus::Countered => "countered",
            ProposalStatus::Accepted => "accepted",
            ProposalStatus::Rejected => "rejected",
            ProposalStatus::Expired => "expired",
            ProposalStatus::Committed => "committed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "proposed" => Some(ProposalStatus::Proposed),
            "countered" => Some(ProposalStatus::Countered),
            "accepted" => Some(ProposalStatus::Accepted),
            "rejected" => Some(ProposalStatus::Rejected),
            "expired" => Some(ProposalStatus::Expired),
            "committed" => Some(ProposalStatus::Committed),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, ProposalStatus::Rejected | ProposalStatus::Expired | ProposalStatus::Committed)
    }
}

/// Domain-neutral counterparty proposal with reservation, authorization, and idempotency tracking (AN-07).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalRecord {
    pub proposal_id: String,
    pub proposer_id: String,
    pub counterparty_id: String,
    pub terms: Value,
    pub required_reservations: Vec<String>,
    pub reservation_refs: Vec<String>,
    pub required_capabilities: BTreeSet<String>,
    pub proposer_authorized: bool,
    pub counterparty_authorized: bool,
    pub status: ProposalStatus,
    pub revision: u64,
    pub created_tick: Tick,
    pub expires_tick: Option<Tick>,
    pub idempotency_key: String,
    pub commitment_id: Option<String>,
    /// The world action the commitment is, when the proposal names one: the commitment is then effective only
    /// when that action's outcome is committed (`vocabulary::negotiation::COMMIT_ACTION`).
    pub commit_action: Option<String>,
    /// The proposer's intent that carries the commit action to the world, once both parties have authorised.
    pub commit_intent_id: Option<String>,
    /// The revision at which a party that objects rejects instead of revising.
    pub max_revisions: u64,
}

impl ProposalRecord {
    pub fn new(
        proposal_id: &str,
        proposer_id: &str,
        counterparty_id: &str,
        terms: Value,
        created_tick: Tick,
        idempotency_key: &str,
    ) -> Self {
        ProposalRecord {
            proposal_id: proposal_id.into(),
            proposer_id: proposer_id.into(),
            counterparty_id: counterparty_id.into(),
            terms,
            required_reservations: Vec::new(),
            reservation_refs: Vec::new(),
            required_capabilities: BTreeSet::new(),
            proposer_authorized: true,
            counterparty_authorized: false,
            status: ProposalStatus::Proposed,
            revision: 1,
            created_tick,
            expires_tick: None,
            idempotency_key: idempotency_key.into(),
            commitment_id: None,
            commit_action: None,
            commit_intent_id: None,
            max_revisions: crate::vocabulary::negotiation::DEFAULT_MAX_REVISIONS,
        }
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("proposal_id", self.proposal_id.as_str().into()),
            ("proposer_id", self.proposer_id.as_str().into()),
            ("counterparty_id", self.counterparty_id.as_str().into()),
            ("terms", self.terms.clone()),
            ("required_reservations", Value::List(self.required_reservations.iter().map(|s| s.as_str().into()).collect())),
            ("reservation_refs", Value::List(self.reservation_refs.iter().map(|s| s.as_str().into()).collect())),
            ("required_capabilities", Value::List(self.required_capabilities.iter().map(|s| s.as_str().into()).collect())),
            ("proposer_authorized", self.proposer_authorized.into()),
            ("counterparty_authorized", self.counterparty_authorized.into()),
            ("status", self.status.as_str().into()),
            ("revision", (self.revision as i64).into()),
            ("created_tick", self.created_tick.into()),
            ("expires_tick", self.expires_tick.map_or(Value::Null, Value::from)),
            ("idempotency_key", self.idempotency_key.as_str().into()),
            ("commitment_id", self.commitment_id.as_deref().map_or(Value::Null, Value::from)),
            ("commit_action", self.commit_action.as_deref().map_or(Value::Null, Value::from)),
            ("commit_intent_id", self.commit_intent_id.as_deref().map_or(Value::Null, Value::from)),
            ("max_revisions", (self.max_revisions as i64).into()),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let strings = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Some(ProposalRecord {
            proposal_id: v.get("proposal_id")?.as_str()?.to_string(),
            proposer_id: v.get("proposer_id")?.as_str()?.to_string(),
            counterparty_id: v.get("counterparty_id")?.as_str()?.to_string(),
            terms: v.get("terms").cloned().unwrap_or(Value::Null),
            required_reservations: strings("required_reservations"),
            reservation_refs: strings("reservation_refs"),
            required_capabilities: v
                .get("required_capabilities")
                .and_then(Value::as_list)
                .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            proposer_authorized: v.get("proposer_authorized").and_then(Value::as_bool).unwrap_or(true),
            counterparty_authorized: v.get("counterparty_authorized").and_then(Value::as_bool).unwrap_or(false),
            status: v.get("status").and_then(Value::as_str).and_then(ProposalStatus::parse).unwrap_or(ProposalStatus::Proposed),
            revision: v.get("revision").and_then(Value::as_int).unwrap_or(1) as u64,
            created_tick: v.get("created_tick").and_then(Value::as_int).unwrap_or(0),
            expires_tick: v.get("expires_tick").and_then(Value::as_int),
            idempotency_key: v.get("idempotency_key").and_then(Value::as_str).unwrap_or("").to_string(),
            commitment_id: v.get("commitment_id").and_then(Value::as_str).map(str::to_string),
            commit_action: v.get("commit_action").and_then(Value::as_str).map(str::to_string),
            commit_intent_id: v.get("commit_intent_id").and_then(Value::as_str).map(str::to_string),
            max_revisions: v.get("max_revisions").and_then(Value::as_int).map_or(crate::vocabulary::negotiation::DEFAULT_MAX_REVISIONS, |n| n.max(1) as u64),
        })
    }
}

/// Persistent ledger of active/historical counterparty proposals, idempotency keys, and commitments (AN-07).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NegotiationLedger {
    pub proposals: BTreeMap<String, ProposalRecord>,
    pub applied_message_keys: BTreeSet<String>,
    pub commitments: BTreeMap<nexus::Text, Value>,
    pub next_commitment_seq: u64,
    /// The number of the last proposal id issued (`proposal.<n>`); ids are never reused (spec 7.2).
    pub next_proposal_seq: u64,
}

impl NegotiationLedger {
    pub fn is_empty(&self) -> bool {
        self.proposals.is_empty()
            && self.applied_message_keys.is_empty()
            && self.commitments.is_empty()
            && self.next_proposal_seq == 0
            && self.next_commitment_seq == 0
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("proposals", Value::Map(self.proposals.iter().map(|(k, p)| (k.into(), p.to_value())).collect())),
            ("applied_message_keys", Value::List(self.applied_message_keys.iter().map(|s| s.as_str().into()).collect())),
            ("commitments", Value::Map(self.commitments.clone().into())),
            ("next_commitment_seq", (self.next_commitment_seq as i64).into()),
            ("next_proposal_seq", (self.next_proposal_seq as i64).into()),
        ])
    }

    pub fn from_value(v: &Value) -> Self {
        let proposals: BTreeMap<String, ProposalRecord> =
            v.get("proposals").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, pv)| Some((k.into(), ProposalRecord::from_value(pv)?))).collect()).unwrap_or_default();
        let commitments = v.get("commitments").and_then(Value::as_map).cloned().unwrap_or_default();
        // Proposal and commitment ids are never reused (spec 7.2): neither counter is below any `proposal.N` or
        // `commitment.N` the ledger holds.
        let highest_proposal = proposals.keys().filter_map(|id| id.strip_prefix("proposal.").and_then(|n| n.parse::<u64>().ok())).max().unwrap_or(0);
        let highest_commitment = commitments.keys().filter_map(|id| id.strip_prefix("commitment.").and_then(|n| n.parse::<u64>().ok())).max().unwrap_or(0);
        NegotiationLedger {
            proposals,
            applied_message_keys: v
                .get("applied_message_keys")
                .and_then(Value::as_list)
                .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            commitments,
            next_commitment_seq: (v.get("next_commitment_seq").and_then(Value::as_int).unwrap_or(0).max(0) as u64).max(highest_commitment),
            next_proposal_seq: (v.get("next_proposal_seq").and_then(Value::as_int).unwrap_or(0).max(0) as u64).max(highest_proposal),
        }
    }
}
