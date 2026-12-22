//! Core ANIMUS kernel: lifecycle, authority map, 10-step update cycle, reliable execution,
//! reconciliation, cross-authority trade coordinator, persistence, inspector, and host adapters
//! (spec 4-5, 11, 13, 15, 17-19, V-001..V-022).

use crate::agency::{
    ActivityInstance, ActivityStatus, AdaptationEngine, AssignmentRecord, AssignmentStatus,
    CollectiveAgent, RoutineDef,
};
use crate::beliefs::{Belief, BeliefDecayRule, BeliefStore, FactKey, InferenceRule, Obs, Observation, PerceptionRule};
use crate::content::{AmbiguousProfile, DecisionProfile};
use crate::decision::{DecisionProvider, DecisionRecord, DecisionStage, GoalResult, ReferenceProvider, REFERENCE_PROVIDER};
use crate::journal::{EventLog, IntentJournal};
use crate::fidelity::{AggregateCohort, AggregationPolicy, FidelityManager};
use crate::modules::{KernelModule, KernelModuleLoader};
use crate::subjects::Subjects;
use crate::rows::Rows;
use crate::motivation::{held_goal, predicate_met, select_goal, select_goal_by_score, suffix_entry_preconditions, ActivePlan, AgentActionDef, ArchetypeProfile, GoalDef, NeedRule, RetryPolicy, UtilityBreakdown};
use crate::types::{
    ActionIntent, ActionOutcome, AgentLifecycle, AgentRecord, ClockAuthority, DeploymentMode,
    FidelityProfile, InstanceState, IntentStatus, SyncMode,
};
use crate::vocabulary::{assignment_event, event, negotiation, place, world};
use crate::world_provider::{command, WorldProvider, WorldSnapshot};
use nexus::message::{req, req_int, req_str};
use nexus::provider::{event_readable, PUBLIC_POLICY, WITNESSED};
use nexus::{json, ErrorCode, HandoffRequest, Lease, NexusError, Result, Shared, Status, Tick, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The default limit on an active delegation chain's length (`KernelConfig::max_delegation_depth`).
pub const DEFAULT_DELEGATION_DEPTH: usize = 8;
/// The default limit on one issuer's open assignments (`KernelConfig::max_delegation_fanout`).
pub const DEFAULT_DELEGATION_FANOUT: usize = 64;

#[derive(Clone, Debug)]
pub struct KernelConfig {
    pub instance_id: String,
    pub seed: u64,
    pub deployment_mode: DeploymentMode,
    pub clock_authority: ClockAuthority,
    pub sync_mode: SyncMode,
    pub max_agents: usize,
    pub max_planning_expansions: u64,
    pub max_outstanding_requests: usize,
    /// The bound on observations offered to the kernel and not yet delivered (spec 18), and the room the delivery
    /// queue makes per pass. A host's observations wait in a lane of their own, this many at most (0 counts as 1): at
    /// the bound an offered observation is refused with backpressure, and otherwise it is delivered at the next step,
    /// beside the world's carried work and not behind all of it (spec 13: "Apply aging or a fair queue to prevent
    /// starvation"). What the kernel has already taken (a committed event it reads, an observation it makes itself)
    /// is carried instead and delivered in order.
    pub max_queue_depth: usize,
    /// The hard limit on committed world events read and not yet perceived (spec 18: "Set finite limits for ... queue
    /// entries"; spec 13: "Record backlog"). At the limit the kernel reads no further events from a world: they stay in
    /// the world's journal, nothing is dropped, and each refused read is reported (`observation.backlog`).
    pub max_carried_events: usize,
    /// Whether a tick delivers everything its worlds have committed, in as many passes of the delivery queue as that
    /// takes, or makes one pass of one page and carries the rest to the next tick (spec 13: "Expose separate budgets
    /// for ... event processing ... Carry deferred work forward"). One pass is a fixed budget, and what there is to
    /// perceive grows with who is there to act and to see it: an instance whose ticks hold more than a pass falls
    /// further behind each tick, and its actors go on deciding from a world that is gone. A kernel made from a package
    /// catches up; one configured by hand makes one pass unless told otherwise. Either way no more than
    /// `max_queue_depth` observations wait in the queue at a time and nothing is dropped.
    pub catch_up: bool,
    /// Whether the kernel itself asks, at each tick, what an actor's present place offers when the actor believes
    /// nothing of it (spec 14.3: "An agent discovers available affordances through its observations or authorized
    /// queries"): each world that serves locations is asked as the actor (`ask_location`). Off by default: a host
    /// that tells its actors what is around them, or asks on their behalf itself, leaves it off.
    pub discover_locations: bool,
    /// The longest active delegation chain an assignment may extend (A5.1: "Apply finite depth and fan-out limits to
    /// recursive delegation"): a collective at depth `d` below the chain's root may not assign once `d + 1` reaches it.
    pub max_delegation_depth: usize,
    /// The most assignments one issuer may have open at once (A5.1: fan-out).
    pub max_delegation_fanout: usize,
    pub min_fidelity_residence_ticks: Tick,
    pub goal_hysteresis: i64,
    /// Spec 9 (failure cooldowns) and 10.3: after an action fails, or the world refuses it at admission (a
    /// `rejected` receipt), the agent does not choose that same grounded action (the same action on the same
    /// targets) again for this many ticks. 0 disables it.
    pub failure_cooldown_ticks: Tick,
    /// The retention rule for closed journal records (spec 18: "Do not remove persistent records to make room
    /// unless an explicit retention rule permits removal"). `None`, the default: nothing is ever removed. `Some(n)`:
    /// an intent, the id of the outcome that closed it and the receipt it was submitted under are kept for `n`
    /// ticks after it closed, so a repeated outcome or submission inside that window is still recognised, and are
    /// then removed; a receipt final when it was given (an actor created, a refusal) is kept `n` ticks from then.
    /// An open intent is never removed. A host that replays operations after a restore sets `n` no shorter than
    /// the span it may replay: past the window a repeated submission is new work and a repeated outcome is
    /// refused as naming an unknown intent.
    pub journal_retention_ticks: Option<Tick>,
    /// Per-fact-class (predicate) maximum age in ticks under `SyncMode::BoundedStaleness` (spec §6.3, tw 412).
    pub fact_staleness_bounds: BTreeMap<String, Tick>,
    /// Whether the host may touch `agents` and `beliefs` directly between steps, as the public fields allow
    /// today. True by default: `step` then wakes every actor before its first tick and settles every stored
    /// need after its last, so such a host sees exactly what it sees today. A host that sets it to false
    /// promises to use `need`, `agent_mut`, `beliefs_mut` and `settle_all` instead, and actors at rest
    /// stay at rest (ANIMUS-WP2 3.5 point 4). Not part of the configuration hash, the snapshot or the state hash.
    pub host_writes_state_directly: bool,
}

impl KernelConfig {
    pub fn new(instance_id: &str, seed: u64) -> Self {
        KernelConfig {
            instance_id: instance_id.into(),
            seed,
            deployment_mode: DeploymentMode::Headless,
            clock_authority: ClockAuthority::Kernel,
            sync_mode: SyncMode::Strict,
            max_agents: 1000,
            max_planning_expansions: 2000,
            max_outstanding_requests: 4096,
            max_queue_depth: 1024,
            min_fidelity_residence_ticks: 0,
            goal_hysteresis: 50,
            failure_cooldown_ticks: DEFAULT_FAILURE_COOLDOWN,
            journal_retention_ticks: None,
            max_carried_events: 4096,
            catch_up: false,
            discover_locations: false,
            max_delegation_depth: DEFAULT_DELEGATION_DEPTH,
            max_delegation_fanout: DEFAULT_DELEGATION_FANOUT,
            fact_staleness_bounds: BTreeMap::new(),
            host_writes_state_directly: true,
        }
    }
}

/// Read-only inspection view of kernel state and metrics (spec 19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelInspector {
    pub instance_id: String,
    pub state: InstanceState,
    pub tick: Tick,
    pub active_agents: usize,
    pub retired_agents: usize,
    pub outstanding_intents: usize,
    pub committed_outcomes: usize,
    pub resync_count: u64,
    pub backpressure_rejections: u64,
    /// Work carried forward (spec 13: "Record backlog and oldest-event age"): committed events not yet perceived,
    /// observations not yet delivered, and how many ticks the oldest of either has waited.
    pub deferred_events: usize,
    pub deferred_observations: usize,
    pub oldest_deferred_age: Option<Tick>,
    /// Individual decision evaluations performed by the last step (one unit per actor, not per stage).
    pub decision_work_spent: usize,
    pub oldest_due_decision_tick: Option<Tick>,
    /// Due individual actors still awaiting evaluation at this boundary.
    pub missed_decision_windows: usize,
    pub decision_starvation_risk: bool,
    pub failed_providers: Vec<String>,
    pub state_hash: String,
}

/// Cross-authority trade coordinator with two-phase reservation and compensation on commit failure (spec 4, V-022).
#[derive(Clone, Debug, Default)]
pub struct TradeCoordinator {
    pub trades_committed: u64,
    pub trades_compensated: u64,
}

impl TradeCoordinator {
    /// Reserves stock on `prov_a` and payment on `prov_b`, then commits both.
    /// If the second commit fails, compensates by restoring the first authority's stock and releasing reservations (V-022).
    pub fn execute_cross_authority_trade(
        &mut self,
        trade_id: &str,
        prov_a: &mut dyn WorldProvider,
        loc_a: &str,
        res_a: &str,
        qty_a: i64,
        prov_b: &mut dyn WorldProvider,
        loc_b: &str,
        res_b: &str,
        qty_b: i64,
    ) -> Result<bool> {
        let ra = format!("res:{trade_id}:a");
        let rb = format!("res:{trade_id}:b");
        let r1 = prov_a.submit(
            &format!("{trade_id}:reserve_a"),
            command::RESERVE,
            &Value::map([("reservation_id", ra.as_str().into()), ("location", loc_a.into()), ("resource", res_a.into()), ("amount", qty_a.into()), ("owner", trade_id.into())]),
        )?;
        if r1.status != Status::Completed {
            return Ok(false);
        }
        let r2 = prov_b.submit(
            &format!("{trade_id}:reserve_b"),
            command::RESERVE,
            &Value::map([("reservation_id", rb.as_str().into()), ("location", loc_b.into()), ("resource", res_b.into()), ("amount", qty_b.into()), ("owner", trade_id.into())]),
        );
        match r2 {
            Ok(rec) if rec.status == Status::Completed => {}
            _ => {
                // Release first reservation cleanly
                let _ = prov_a.submit(&format!("{trade_id}:release_a"), command::RELEASE, &Value::map([("reservation_id", ra.as_str().into())]));
                self.trades_compensated += 1;
                return Ok(false);
            }
        }
        // Commit A
        let c1 = prov_a.submit(&format!("{trade_id}:commit_a"), command::CONSUME_STOCK, &Value::map([("reservation_id", ra.as_str().into())]))?;
        if c1.status != Status::Completed {
            let _ = prov_b.submit(&format!("{trade_id}:release_b"), command::RELEASE, &Value::map([("reservation_id", rb.as_str().into())]));
            self.trades_compensated += 1;
            return Ok(false);
        }
        // Commit B — if B fails (e.g., provider B unavailable), compensate A by restoring its stock (V-022)!
        let c2 = prov_b.submit(&format!("{trade_id}:commit_b"), command::CONSUME_STOCK, &Value::map([("reservation_id", rb.as_str().into())]));
        match c2 {
            Ok(rec) if rec.status == Status::Completed => {
                self.trades_committed += 1;
                Ok(true)
            }
            _ => {
                let _ = prov_a.submit(
                    &format!("{trade_id}:compensate_a"),
                    command::PRODUCE_STOCK,
                    &Value::map([("location", loc_a.into()), ("resource", res_a.into()), ("amount", qty_a.into())]),
                );
                let _ = prov_b.submit(&format!("{trade_id}:release_b"), command::RELEASE, &Value::map([("reservation_id", rb.as_str().into())]));
                self.trades_compensated += 1;
                Ok(false)
            }
        }
    }
}

/// Host adapter interface (spec 15, V-019, tw 410): translates between kernel IDs and host representations without
/// owning decision state. Exposes all seven §15 adapter operations: Attach, Detach, Observe, Execute (`on_intent`),
/// Interrupt, Checkpoint, and Publish interest.
pub trait HostAdapter {
    fn adapter_id(&self) -> &str;
    fn attach(&mut self, agent_id: &str);
    fn detach(&mut self, agent_id: &str);
    fn on_intent(&mut self, intent: &ActionIntent);
    fn attached_agents(&self) -> Vec<String>;
    /// Deliver host observations to the kernel (spec §15 Observe).
    fn observe(&mut self) -> Vec<Observation> {
        Vec::new()
    }
    /// Request an execution safe point or cancellation on the host (spec §15 Interrupt).
    fn interrupt(&mut self, _agent_id: &str, _conflict_scope: &str, _cause: &str) -> Result<bool> {
        Ok(false)
    }
    /// Return resumable host-side action state for `agent_id` (spec §15 Checkpoint).
    fn checkpoint(&self, _agent_id: &str) -> Option<Value> {
        None
    }
    /// Identify entities requiring additional fidelity demand (spec §15 Publish interest: agent_id -> demand 0..=1000).
    fn publish_interest(&mut self) -> BTreeMap<String, i64> {
        BTreeMap::new()
    }
}

/// Structured diagnostic event emitted by the kernel (spec 19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelEvent {
    pub tick: Tick,
    pub instance_id: String,
    pub entity: String,
    pub event_type: String,
    pub correlation_id: String,
    pub reason_code: String,
    /// The decision provider that answered the subject's stage, when the subject resolved to a decision profile
    /// (addendum A6.1, A12: "Expose ... selected provider and stage ... budget use"); `None` for every other event.
    pub provider: Option<String>,
    /// The work the stage spent when it says so: a search's node expansions. `None` otherwise.
    pub work: Option<u64>,
    /// What the decision rested on, for `goal.selected` (BA-CAR-001 AN-03.T3: "The trace identifies the evaluated
    /// terms and input references"): the selected goal's utility, each term with its contribution (`unknown` when its
    /// input was), and each belief the evaluation read, cited with its sources and evidence. `Null` for other events.
    pub detail: Value,
    /// Causal event identifiers (world events, coordinator/narrative causes, or earlier `animus:ev:<n>` decision
    /// events) that led to this event (NEXUS §10; BA-CAR-002 NX-R01.T3). Serialized when non-empty.
    pub cause_event_ids: Vec<String>,
}

impl KernelEvent {
    /// The event as a snapshot's decision journal writes it (NEXUS §18: "A provider checkpoint shall contain the
    /// history consumed by each dependent engine"): the optional fields only when they are set.
    pub fn to_value(&self) -> Value {
        let mut m: BTreeMap<nexus::Text, Value> = [
            ("tick", Value::from(self.tick)),
            ("instance_id", self.instance_id.as_str().into()),
            ("entity", self.entity.as_str().into()),
            ("event_type", self.event_type.as_str().into()),
            ("correlation_id", self.correlation_id.as_str().into()),
            ("reason_code", self.reason_code.as_str().into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
        if let Some(p) = &self.provider {
            m.insert("provider".into(), p.as_str().into());
        }
        if let Some(w) = self.work {
            m.insert("work".into(), (w as i64).into());
        }
        if self.detail != Value::Null {
            m.insert("detail".into(), self.detail.clone());
        }
        if !self.cause_event_ids.is_empty() {
            m.insert("cause_event_ids".into(), Value::List(self.cause_event_ids.iter().map(|c| c.as_str().into()).collect()));
        }
        Value::Map(m.into())
    }

    /// Reads an event written by [`KernelEvent::to_value`].
    pub fn from_value(v: &Value) -> Result<Self> {
        let work = match v.get("work") {
            None => None,
            Some(w) => Some(w.as_int().and_then(|w| u64::try_from(w).ok()).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "a journal event's work is a whole number"))?),
        };
        let provider = match v.get("provider") {
            None => None,
            Some(p) => Some(p.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "a journal event's provider is a name"))?.to_string()),
        };
        let cause_event_ids = match v.get("cause_event_ids") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::List(l)) => l
                .iter()
                .map(|x| {
                    x.as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "a journal event's cause_event_ids must hold non-empty text"))
                })
                .collect::<Result<Vec<_>>>()?,
            Some(_) => return Err(NexusError::new(ErrorCode::InvalidSchema, "a journal event's cause_event_ids must be a list")),
        };
        Ok(KernelEvent {
            tick: req_int(v, "tick")?,
            instance_id: req_str(v, "instance_id")?,
            entity: req_str(v, "entity")?,
            event_type: req_str(v, "event_type")?,
            correlation_id: req_str(v, "correlation_id")?,
            reason_code: req_str(v, "reason_code")?,
            provider,
            work,
            detail: v.get("detail").cloned().unwrap_or(Value::Null),
            cause_event_ids,
        })
    }
}

/// Extracts deduplicated causal event identifiers from an observation/belief `evidence` value.
pub(crate) fn collect_evidence_events(evidence: &Value, out: &mut Vec<String>) {
    for key in ["event", "event_id"] {
        if let Some(id) = evidence.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if !out.iter().any(|e| e == id) {
                out.push(id.to_string());
            }
        }
    }
    if let Some(list) = evidence.get("cause_events").and_then(Value::as_list) {
        for id in list.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
            if !out.iter().any(|e| e == id) {
                out.push(id.to_string());
            }
        }
    }
}

/// Extracts causal event identifiers from cited belief entries (`UtilityBreakdown::beliefs` or `intent_basis`).
pub(crate) fn collect_cited_belief_events(cited: &[Value], out: &mut Vec<String>) {
    for b in cited {
        if let Some(ev) = b.get("evidence") {
            collect_evidence_events(ev, out);
        }
    }
}

/// Extracts causal event identifiers from the beliefs matching `keys` (`subject.predicate`) in `bs`.
/// As [`collect_belief_key_events`], of facts by their keys: by subject and then predicate, in the order of their
/// names.
fn collect_fact_events(bs: &BeliefStore, facts: &[FactKey], labels: &nexus::Labels, out: &mut Vec<String>) {
    let mut facts = facts.to_vec();
    {
        let space = labels.read();
        facts.sort_by_cached_key(|fact| (space.rank(fact.subject()), space.rank(fact.predicate())));
    }
    for fact in facts {
        if let Some((_, side)) = bs.cite_parts(fact) {
            collect_evidence_events(&side.evidence, out);
        }
    }
}

fn collect_belief_key_events<'a>(bs: &BeliefStore, keys: impl IntoIterator<Item = &'a str>, out: &mut Vec<String>) {
    for key in keys {
        if let Some((subject, predicate)) = crate::content::split_fact(key) {
            if let Some(b) = bs.belief(subject, predicate) {
                collect_evidence_events(&b.evidence, out);
            }
        }
    }
}

/// Priority-queued scheduled event with cancellation token (spec 13).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledEvent {
    pub token: u64,
    pub due_tick: Tick,
    pub priority: i64,
    pub kind: String,
    pub target: String,
    pub cancelled: bool,
}

/// The persistent autonomous agent middleware kernel (spec 5).
/// Most intent explanations kept (oldest dropped first).
pub const MAX_INTENT_BASIS: usize = 1024;

fn list_of<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_list).unwrap_or(&[])
}

/// What the actor remembers behind the cited beliefs of a goal: for each citation `subject.predicate`, the
/// episodes about it, oldest first. A lookup, not a score.
fn memory_behind(bs: &BeliefStore, cited: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for c in cited {
        if let Some((subject, predicate)) = c.get("belief").and_then(Value::as_str).and_then(crate::content::split_fact) {
            out.extend(bs.recall(subject, predicate));
        }
    }
    out
}

/// A plan step as offered to the decision point: itself, every belief the actor holds about each entity it
/// names, and every episode it remembers about them.
fn candidate_for(bs: &BeliefStore, step: &str) -> crate::decision::ActionCandidate {
    let (_, params) = crate::motivation::split_grounded(step);
    let mut beliefs = Vec::new();
    let mut memory = Vec::new();
    if let Some(m) = params.as_map() {
        for subject in m.values().filter_map(Value::as_str) {
            beliefs.extend(bs.cite_all(subject));
            memory.extend(bs.recall_about(subject));
        }
    }
    crate::decision::ActionCandidate { step: step.to_string(), beliefs, memory }
}

/// The goal candidates as the decision point and a provider receive them (spec 8; addendum A6.2): `first`, what
/// the reference chose or a provider chose, then the other eligible goals by utility. Each carries the beliefs it
/// rests on and what the actor remembers behind them.
fn goal_candidates(goals: &[GoalDef], breakdowns: &[UtilityBreakdown], first: Option<&GoalDef>, bs: &BeliefStore) -> Vec<crate::decision::GoalCandidate> {
    let mut ranked: Vec<&UtilityBreakdown> = goals.iter().zip(breakdowns.iter()).filter(|(g, b)| b.eligible && first.map_or(true, |r| r.id != g.id)).map(|(_, b)| b).collect();
    ranked.sort_by(|x, y| y.utility.cmp(&x.utility));
    first
        .and_then(|r| breakdowns.iter().find(|b| b.goal_id == r.id))
        .into_iter()
        .chain(ranked)
        .map(|b| crate::decision::GoalCandidate { goal_id: b.goal_id.clone(), utility: b.utility, eligible: b.eligible, terms: b.terms.clone(), memory: memory_behind(bs, &b.beliefs), beliefs: b.beliefs.clone() })
        .collect()
}

/// The parties a world event names: its subjects, in the event's order (a dealing between two names both).
fn subjects_of(ev: &nexus::Event) -> Vec<String> {
    ev.subject_ids.clone()
}

/// The one subject a perception rule or a projection reads an event under: its first subject, else its actor,
/// else nothing.
fn subject_of(ev: &nexus::Event) -> String {
    ev.subject_ids.first().cloned().or_else(|| ev.actor_id.clone()).unwrap_or_default()
}

/// The observer policies an actor holds (I-06): its own belief policy (`belief:<entity>`, under which the world
/// scopes its beliefs) and whatever the host granted it (`AgentRecord::observer_policies`).
fn policies_of(agent: &AgentRecord) -> Vec<String> {
    let mut policies = vec![world::belief_policy(&agent.entity_id())];
    policies.extend(agent.observer_policies.iter().cloned());
    policies
}

/// Whether an actor may see an event: NEXUS's one rule (`event_readable`), asked for the actor's agent id and
/// for its world entity. A public event is readable by every observer; a witnessed one by the observers it
/// names under `witnesses`; one under any other policy by an observer holding that policy. An actor's observer
/// holds its own `belief:<entity>` policy and the policies the host granted it, and nothing else (`policies_of`).
fn may_see(ev: &nexus::Event, agent_id: &str, agent: &AgentRecord) -> bool {
    // The same answer as event_readable would give, without building an observer for the common cases: a public
    // event is readable by every observer whatever it holds; a witnessed one by the ids it names. Only an event
    // under another policy needs the actor's policies (its own belief policy and what the host granted it).
    if ev.visibility == PUBLIC_POLICY {
        return true;
    }
    let entity = agent.entity_id();
    if ev.visibility == WITNESSED {
        return ev.witnessed_by().any(|w| w == agent_id || w == entity);
    }
    // An event under a belief policy reaches the actor whose world entity it names, or one the host granted that
    // policy: the same answer event_readable gives, with no observer built (the echoes of an actor's own beliefs
    // are many, one per belief put).
    if let Some(holder) = ev.visibility.strip_prefix(world::BELIEF_POLICY_PREFIX) {
        return entity == holder || agent.observer_policies.contains(&ev.visibility);
    }
    let policies = policies_of(agent);
    let held: Vec<&str> = policies.iter().map(String::as_str).collect();
    event_readable(ev, &nexus::Observer::scoped(agent_id, &held)) || event_readable(ev, &nexus::Observer::scoped(&entity, &held))
}

/// What a plan stage's answer was computed from (spec 10.2: "Include the input revision and dependency facts in the
/// result"; addendum A6.3: "Reject incompatible or stale results").
#[derive(Clone, Debug, PartialEq, Eq)]
enum PlanInput {
    /// The request itself: the kernel's own search, which ran on it. Its revision is made when a plan is kept.
    Request,
    /// The revision the provider returned, which is the request's.
    Revision(String),
    /// Another revision than the request's: the answer is refused.
    Stale,
}

impl PlanInput {
    /// The input revision kept with the plan.
    fn revision_of(self, request: crate::decision::PlanRequest) -> InputRevision {
        match self {
            PlanInput::Revision(r) => r.into(),
            PlanInput::Request | PlanInput::Stale => request.into(),
        }
    }
}

/// The input revision of a plan an actor holds (spec 10.2): as a provider or a snapshot gave it, or of the request the
/// kernel's own search answered, hashed when somebody first asks for it. Most plans are replaced before anyone does,
/// and a request shares the beliefs it holds with the actor, so keeping one costs less than hashing it.
#[derive(Clone, Debug)]
struct InputRevision {
    request: Option<Shared<crate::decision::PlanRequest>>,
    hash: std::sync::OnceLock<String>,
}

impl InputRevision {
    fn as_str(&self) -> &str {
        self.hash.get_or_init(|| self.request.as_ref().map(|r| r.revision()).unwrap_or_default())
    }
}

impl From<String> for InputRevision {
    fn from(hash: String) -> InputRevision {
        InputRevision { request: None, hash: hash.into() }
    }
}

impl From<crate::decision::PlanRequest> for InputRevision {
    fn from(request: crate::decision::PlanRequest) -> InputRevision {
        InputRevision { request: Some(request.into()), hash: std::sync::OnceLock::new() }
    }
}

impl PartialEq for InputRevision {
    fn eq(&self, other: &InputRevision) -> bool {
        self.as_str() == other.as_str()
    }
}

/// Who the actors are in their worlds' words: each event finds whom it concerns by name instead of asking every
/// actor. Kept by the kernel's `ActorIndex` as actors are written, and handed to a batch of events as it stood when
/// the batch began.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Embodied {
    /// For each world an actor has an entity in, that entity and the actor's id.
    pub(crate) by_world: BTreeMap<String, BTreeMap<String, String>>,
    /// The actors, in id order, whose entity (`AgentRecord::entity_id`: their own id when they have none) this is.
    pub(crate) by_entity: BTreeMap<String, Vec<String>>,
    /// The actors the host let read something besides, in id order.
    pub(crate) granted: Vec<String>,
}

impl Embodied {
    fn as_entity(&self, entity: &str) -> &[String] {
        self.by_entity.get(entity).map_or(&[], Vec::as_slice)
    }
}

/// The provider id the kernel passes itself for a put that goes to the world the composition hands it (the
/// composition profile): no provider of the kernel's own, so the put is returned as an intent for B3.
pub const CONTRACT_WORLD: &str = "contract:world";

/// One reservation the kernel holds for an intent or a proposal: the request as NEXUS 13 states it ("Include
/// reservation ID, intent, owner, quantity, expiry, and lease epoch") and who granted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldReservation {
    pub reservation: nexus::Reservation,
    /// The world that granted it; `None` when the kernel's own capacities did.
    pub provider: Option<String>,
}

impl HeldReservation {
    pub fn to_value(&self) -> Value {
        let mut v = self.reservation.to_value();
        if let (Some(p), Value::Map(m)) = (&self.provider, &mut v) {
            m.insert("provider".into(), p.as_str().into());
        }
        v
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        Some(HeldReservation { reservation: nexus::Reservation::from_value(v).ok()?, provider: v.get("provider").and_then(Value::as_str).map(str::to_string) })
    }
}

/// Default ticks before an agent retries an action that failed on the same targets.
pub const DEFAULT_FAILURE_COOLDOWN: Tick = 4;

/// A goal proved out of reach is looked at again after this many ticks, though nothing the actor believes has changed:
/// what else a plan may rest on (a capability granted, an action added) is not a belief.
pub const OUT_OF_REACH_TICKS: Tick = 100;

/// Belief receipts kept (oldest dropped first).
pub const MAX_BELIEF_RECEIPTS: usize = 1024;

/// Whether a world's answer to a put says it did not take it.
fn refuses(status: Status) -> bool {
    matches!(status, Status::Failed | Status::Rejected | Status::Cancelled | Status::Expired)
}

/// Goal receipts kept (oldest dropped first).
pub const MAX_GOAL_RECEIPTS: usize = 1024;

/// The channel an observation came through: the one its sensor recorded (a world that grades what was learned
/// names it under `channel`), else the perception rule that taught it, else that it was an observation.
/// The channel a belief resting on `evidence` is put to a world by: what the evidence names as its channel, else the
/// rule that taught it, else plain observation.
fn channel_in(evidence: &Value) -> &str {
    ["channel", "rule"].into_iter().find_map(|k| evidence.get(k).and_then(Value::as_str)).unwrap_or("observation")
}

/// The provider id a belief's source names: a direct event source (`<pid>`), a replacement snapshot
/// (`snapshot:<pid>`) or an authorized query (`query:<pid>`).
fn source_provider(source: &str) -> &str {
    source.strip_prefix("snapshot:").or_else(|| source.strip_prefix("query:")).unwrap_or(source)
}

/// Whether `source` names provenance from provider `pid` (direct event `<pid>`, replacement snapshot
/// `snapshot:<pid>` or authorized query `query:<pid>`).
fn source_matches_provider(source: &str, pid: &str) -> bool {
    source == pid || source.strip_prefix("snapshot:") == Some(pid) || source.strip_prefix("query:") == Some(pid)
}

/// Whether `belief` carries provenance from provider `pid` (direct event, replacement snapshot or query).
fn belief_from_provider(belief: &Belief, pid: &str) -> bool {
    belief.sources.iter().any(|s| source_matches_provider(s, pid))
}

/// A committed world event the kernel read and did not perceive, because the observation queue had no room for
/// what it teaches an actor; perceived first at the next collection, in order, before anything newer (spec 13:
/// deferred work is carried forward, nothing dropped). `source` is the name its observations take: the
/// provider's id on the own-provider path, or `None` on the composition path, where the event's own journal
/// names them. Saved with the snapshot.
#[derive(Clone, Debug)]
struct DeferredEvent {
    source: Option<String>,
    event: Shared<nexus::Event>,
}

#[derive(Clone, Debug)]
struct BeliefOffer {
    actor: nexus::Label,
    observation: Shared<Obs>,
    cumulative: bool,
}

/// The kernel's state as one decision cycle finds it and may leave it (addendum A11: "Commit or abort provisional
/// state according to the world's durable transaction decision"; AN-V039: "Failed world tick discards provisional
/// decision state"): every field a decision cycle touches (its step, the perceptions and cursor reads of a
/// collection, the intents it hands over). `prepare_provisional` captures it
/// and `abort_provisional` puts it back, whole. What a cycle does not change (configuration, content, the
/// providers, the decision point, the modules, the host's requests and the kernel's receipts of what it answered
/// through the contract) is not kept here; nor is a module's own internal state, which is not the kernel's to copy.
///
/// The list is written once: capture and restore are both expanded from it.
#[derive(Clone, Debug)]
struct CycleState {
    tick: Tick,
    provider_cursors: BTreeMap<String, u64>,
    failed_providers: BTreeSet<String>,
    agents: Subjects<AgentRecord>,
    beliefs: Subjects<BeliefStore>,
    plans: crate::plan::Plans,
    plan_input_revisions: Subjects<InputRevision>,
    goal_choices: Subjects<crate::choice::GoalChoices>,
    intent_basis: crate::choice::Explanations,
    intent_basis_order: VecDeque<nexus::Text>,
    intent_steps: Rows<String>,
    failure_cooldowns: crate::journal::Retries<Tick>,
    action_retry_counts: crate::journal::Retries<u32>,
    goal_retry_state: crate::journal::Retries<(u32, Tick)>,
    fidelity: FidelityManager,
    fidelity_released: BTreeSet<String>,
    intents: IntentJournal,
    observation_proposals: Vec<ActionIntent>,
    cancel_requests: BTreeMap<String, String>,
    applied_outcomes: Rows<Option<String>>,
    outcome_consumed_resources: Rows<BTreeMap<String, i64>>,
    handed_over: Shared<BTreeSet<String>>,
    journal_closed: Rows<(Tick, String)>,
    observation_queue: VecDeque<Shared<Obs>>,
    deferred_events: VecDeque<DeferredEvent>,
    deferred_observations: VecDeque<Shared<Obs>>,
    host_inbox: VecDeque<Observation>,
    scheduled_events: BTreeMap<(Tick, i64, u64), ScheduledEvent>,
    cancelled_tokens: BTreeSet<u64>,
    executed_scheduled: Shared<Vec<ScheduledEvent>>,
    event_log: EventLog,
    decision_records: Vec<DecisionRecord>,
    journal_seq: u64,
    activities: BTreeMap<String, ActivityInstance>,
    routines: BTreeMap<String, RoutineDef>,
    collectives: BTreeMap<String, CollectiveAgent>,
    assignments: BTreeMap<String, AssignmentRecord>,
    assignment_targets: BTreeMap<String, String>,
    next_assignment_seq: u64,
    collective_cooldowns: BTreeMap<(String, String), Tick>,
    adaptation: AdaptationEngine,
    contract_families: BTreeSet<String>,
    offered: Vec<nexus::Intent>,
    offered_ids: Rows<(String, Option<String>)>,
    belief_offers: Vec<BeliefOffer>,
    belief_receipts: Rows<nexus::Receipt>,
    belief_receipt_order: VecDeque<nexus::Text>,
    goal_receipts: Rows<nexus::Receipt>,
    goal_receipt_order: VecDeque<nexus::Text>,
    resync_count: u64,
    backpressure_rejections: u64,
    next_intent_seq: u64,
    next_sched_token: u64,
    next_activity_seq: u64,
    goal_temporal_constraints: BTreeMap<String, crate::motivation::TemporalConstraint>,
    agent_goal_temporal_constraints: BTreeMap<(String, String), crate::motivation::TemporalConstraint>,
    resource_capacities: BTreeMap<String, usize>,
    scope_capacities: BTreeMap<String, usize>,
    active_reservations: Rows<HeldReservation>,
    next_reservation_seq: u64,
    negotiations: crate::agency::NegotiationLedger,
    rest: crate::rest::Rest,
}

macro_rules! cycle_fields {
    ($apply:ident($source:ident, $target:ident)) => {
        $apply!($source, $target:
            tick, provider_cursors, failed_providers, agents, beliefs, plans, plan_input_revisions, goal_choices, intent_basis,
            intent_basis_order, intent_steps, failure_cooldowns, action_retry_counts, goal_retry_state, fidelity, fidelity_released, intents,
            observation_proposals, cancel_requests, applied_outcomes, outcome_consumed_resources, handed_over, journal_closed, observation_queue, deferred_events, deferred_observations, host_inbox,
            scheduled_events, cancelled_tokens, executed_scheduled, event_log, decision_records, journal_seq, activities, routines,
            collectives, assignments, assignment_targets, next_assignment_seq, collective_cooldowns, adaptation,
            contract_families, offered, offered_ids, belief_offers, belief_receipts,
            belief_receipt_order, goal_receipts, goal_receipt_order, resync_count, backpressure_rejections,
            next_intent_seq, next_sched_token, next_activity_seq,
            goal_temporal_constraints, agent_goal_temporal_constraints, resource_capacities,
            scope_capacities, active_reservations, next_reservation_seq, negotiations, rest,)
    };
}

macro_rules! capture_cycle_state {
    ($source:ident, $unused:ident: $($field:ident),* $(,)?) => {
        CycleState { $($field: $source.$field.clone(),)* }
    };
}

macro_rules! restore_cycle_state {
    ($source:ident, $target:ident: $($field:ident),* $(,)?) => {
        $($target.$field = $source.$field;)*
    };
}

impl CycleState {
    fn capture(kernel: &AnimusKernel) -> Self {
        cycle_fields!(capture_cycle_state(kernel, unused))
    }

    fn restore(self, kernel: &mut AnimusKernel) {
        let state = self;
        cycle_fields!(restore_cycle_state(state, kernel));
    }
}

/// What a prepared transaction goes back to when the world aborts it (addendum A11). The kernel keeps the cycle's
/// state as it found it; a kernel restored from a snapshot taken while the transaction was prepared has the
/// snapshot of that state instead (A12: "provisional transaction status"), which an abort restores.
enum Backup {
    Cycle(Box<CycleState>),
    Snapshot(Value),
}

/// The content a kernel was instantiated from (A12: "Save content and provider hashes"): the package's id, its
/// version and its hash. Set by `AgentPackage::instantiate`; a host that builds a kernel by hand may set it; written
/// with the snapshot, never taken from one (a restored kernel knows the content it loaded).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentIdentity {
    pub package_id: String,
    pub version: String,
    pub hash: String,
}

/// The kernel's state inventory (BA-CAR-001 AN-11.T4; spec 17; addendum A12): every field of [`AnimusKernel`], by
/// how it survives a save. `snapshot:<path>` is persistent and written at that path of the snapshot body (and so in
/// the state hash, `intent_basis` excepted); `content` and `configuration` are immutable dependencies, which a host loads
/// again and a restore validates by the content identity, the decision profile versions and the configuration hash;
/// `host` is registered again by the host after a restore (providers, executors, deciders, the clock's grant, the
/// instance's lifecycle); `rebuilt` is derived again from persistent state; `transient` is empty between steps;
/// `diagnostic` is a trace (spec 19) that nothing decides by. `tests/snapshot_fields.rs` checks the list against the
/// struct and every persistent field against a fixture's snapshot.
pub const STATE_INVENTORY: &[(&str, &str)] = &[
    ("cfg", "configuration"),
    ("content", "content"),
    ("state", "host"),
    ("tick", "snapshot:/state/tick"),
    ("external_authorized_tick", "host"),
    ("authority_map", "snapshot:/authority_map"),
    ("providers", "host"),
    ("decision_point", "host"),
    ("provider_cursors", "snapshot:/state/provider_cursors"),
    ("provider_revisions", "transient"),
    ("pending_revisions", "transient"),
    ("failed_providers", "rebuilt"),
    ("executors", "host"),
    ("modules", "host"),
    ("agents", "snapshot:/state/agents"),
    ("retired_ids", "rebuilt"),
    ("beliefs", "snapshot:/state/beliefs"),
    ("plans", "snapshot:/state/plans"),
    ("plan_input_revisions", "snapshot:/plan_input_revisions"),
    ("need_rules", "content"),
    ("goals", "content"),
    ("actions", "content"),
    ("inference_rules", "content"),
    ("belief_decay", "content"),
    ("perception_rules", "content"),
    ("learning_rules", "content"),
    ("profiles", "content"),
    ("profile_overrides", "snapshot:/profile_overrides"),
    ("decision_profiles", "content"),
    ("decision_providers", "host"),
    ("reference", "host"),
    ("programs", "rebuilt"),
    ("sensors", "rebuilt"),
    ("wire", "host"),
    ("decision_records", "snapshot:/decision_records"),
    ("goal_choices", "snapshot:/goal_choices"),
    ("intent_basis", "snapshot:/intent_basis"),
    ("intent_basis_order", "snapshot:/intent_basis"),
    ("intent_steps", "snapshot:/intent_steps"),
    ("failure_cooldowns", "snapshot:/failure_cooldowns"),
    ("action_failure_cooldowns", "content"),
    ("goal_completion_predicates", "content"),
    ("goal_retry_policies", "content"),
    ("action_executors", "content"),
    ("action_retry_policies", "content"),
    ("action_retry_counts", "snapshot:/action_retry_counts"),
    ("goal_retry_state", "snapshot:/goal_retry_state"),
    ("fidelity", "snapshot:/state/fidelity"),
    ("intents", "snapshot:/state/intents"),
    ("observation_proposals", "snapshot:/observation_proposals"),
    ("cancel_requests", "snapshot:/cancel_requests"),
    ("applied_outcomes", "snapshot:/applied_outcomes"),
    ("outcome_consumed_resources", "snapshot:/outcome_consumed_resources"),
    ("handed_over", "snapshot:/handed_over"),
    ("journal_closed", "snapshot:/journal_closed"),
    ("observation_queue", "snapshot:/observation_queue"),
    ("deferred_events", "snapshot:/deferred_events"),
    ("deferred_observations", "snapshot:/deferred_observations"),
    ("host_inbox", "snapshot:/host_inbox"),
    ("host_offered_in_tx", "snapshot:/provisional_before/offered"),
    ("scheduled_events", "snapshot:/scheduled_events"),
    ("cancelled_tokens", "snapshot:/cancelled_tokens"),
    ("executed_scheduled", "diagnostic"),
    ("event_log", "snapshot:/journal/events"),
    ("max_event_log", "configuration"),
    ("journal_seq", "snapshot:/journal/head"),
    ("activities", "snapshot:/state/activities"),
    ("routines", "snapshot:/state/routines"),
    ("activity_defs", "content"),
    ("collectives", "snapshot:/state/collectives"),
    ("assignments", "snapshot:/state/assignments"),
    ("collective_defs", "content"),
    ("assignment_targets", "snapshot:/life/assignments"),
    ("next_assignment_seq", "snapshot:/life/next_assignment_seq"),
    ("collective_cooldowns", "snapshot:/life/cooldowns"),
    ("fidelity_policy", "content"),
    ("observation_demand", "snapshot:/life/demand"),
    ("fidelity_requests", "snapshot:/life/requests"),
    ("fidelity_released", "snapshot:/life/released"),
    ("adaptation", "snapshot:/state/adaptation"),
    ("provisional_tx", "snapshot:/provisional_tx"),
    ("provisional_backup", "snapshot:/provisional_before"),
    ("nexus_receipts", "snapshot:/nexus_receipts"),
    ("belief_receipts", "snapshot:/put_receipts/beliefs/receipts"),
    ("belief_receipt_order", "snapshot:/put_receipts/beliefs/order"),
    ("goal_receipts", "snapshot:/put_receipts/goals/receipts"),
    ("goal_receipt_order", "snapshot:/put_receipts/goals/order"),
    ("contract_families", "transient"),
    ("offered", "transient"),
    ("offered_ids", "transient"),
    ("belief_offers", "transient"),
    ("decision_work_spent", "diagnostic"),
    ("resync_count", "diagnostic"),
    ("backpressure_rejections", "diagnostic"),
    ("next_intent_seq", "snapshot:/next_intent_seq"),
    ("next_sched_token", "snapshot:/next_sched_token"),
    ("next_activity_seq", "snapshot:/next_activity_seq"),
    ("goal_temporal_constraints", "snapshot:/state/temporal/goals"),
    ("agent_goal_temporal_constraints", "snapshot:/state/temporal/agents"),
    ("resource_capacities", "snapshot:/state/reservations/resource_capacities"),
    ("scope_capacities", "snapshot:/state/reservations/scope_capacities"),
    ("active_reservations", "snapshot:/state/reservations/held"),
    ("next_reservation_seq", "snapshot:/state/reservations/next_seq"),
    ("negotiations", "snapshot:/state/negotiations"),
];

/// The public definition vectors also support manual configuration. Compare
/// them once at a decision boundary, never per actor or per search.
#[derive(Default)]
struct Programs {
    profiles: BTreeMap<String, ArchetypeProfile>,
    completion: BTreeMap<String, crate::reference::GoapState>,
    base: crate::compiled::Program,
    by_profile: nexus::KeyMap<nexus::Label, crate::compiled::Program>,
}

pub struct AnimusKernel {
    pub cfg: KernelConfig,
    pub content: Option<ContentIdentity>,
    pub state: InstanceState,
    tick: Tick,
    /// Authorised tick when `ClockAuthority::External` is configured (V-018).
    external_authorized_tick: Tick,
    /// Authority map: mutable field scope -> owner provider/service ID (V-004).
    authority_map: BTreeMap<String, String>,
    providers: BTreeMap<String, Box<dyn WorldProvider>>,
    /// Whoever answers the kernel's choices in place of its reference stages (AN-A002, AN-V033). Not saved: a
    /// host sets it again after a restore.
    decision_point: Option<Box<dyn crate::decision::DecisionPoint>>,
    provider_cursors: BTreeMap<String, u64>,
    /// The revision of each world, by its instance id, at the head of its journal, when this step's (or this
    /// collection's) read reached that head and the kernel perceived all of it (spec 6.1 snapshot: "revision, event
    /// cursor"): what its actors' beliefs from that world now rest on. A plan step carries it in `expected_revisions`
    /// for every world a fact of its binding or preconditions came from, so the world refuses the step
    /// (`RevisionConflict`) if it has moved since (spec 4.3: "Include expected revisions in commands"). Read again at
    /// every decision point and empty between steps: nothing of it is saved.
    provider_revisions: BTreeMap<String, String>,
    /// A world whose head this step's read reached while events read are still carried for want of room (spec 13), or
    /// whose read stopped short of its head: its actors' beliefs are behind what the world holds, and a step resting
    /// on its facts waits. Empty between steps.
    pending_revisions: BTreeMap<String, String>,
    failed_providers: BTreeSet<String>,
    executors: BTreeSet<String>,
    modules: Vec<Box<dyn KernelModule>>,
    pub agents: Subjects<AgentRecord>,
    /// Retired agent IDs kept as tombstones so IDs are never reused (spec 7.2).
    retired_ids: BTreeSet<String>,
    pub beliefs: Subjects<BeliefStore>,
    /// The label space every store of this kernel names things in: the one the composition shares, or the kernel's own.
    pub(crate) labels: nexus::Labels,
    /// Which predicates hold free text.
    pub(crate) fact_types: std::sync::Arc<crate::beliefs::FactTypes>,
    /// What an actor with no store believes: nothing. One store, so asking costs nothing.
    pub(crate) no_beliefs: BeliefStore,
    /// Whom the next visit covers (crate::rest::Rest, ANIMUS-WP2): the ids awake, and for each active actor at
    /// rest the tick its stored needs are true for. Built again from the records at a restore; never saved,
    /// hashed or exported.
    pub(crate) rest: crate::rest::Rest,
    /// Who is due to decide, by tick, and who the actors are in their worlds' words: kept in step with `agents` from
    /// the log of the rows written, never saved.
    pub(crate) index: crate::rest::ActorIndex,
    pub plans: crate::plan::Plans,
    /// Input revision (SHA-256 of `PlanRequest`) carried by each agent's active plan (spec §10.2, tw 406).
    plan_input_revisions: Subjects<InputRevision>,
    pub need_rules: Vec<NeedRule>,
    pub goals: Vec<GoalDef>,
    pub actions: Vec<AgentActionDef>,
    pub inference_rules: Vec<InferenceRule>,
    /// How fast each kind of belief fades (spec 8). Empty means beliefs keep their confidence until they expire.
    pub belief_decay: Vec<BeliefDecayRule>,
    /// Sensor rules that turn provider events into observations (spec 8). Starts with the reference graph
    /// world's `open` sensor and its place sensors; a host replaces or extends the list for its own world.
    pub perception_rules: Vec<PerceptionRule>,
    /// Events that move an estimate an actor holds (addendum A8).
    pub learning_rules: Vec<crate::learning::LearningRule>,
    /// Archetype profiles: which goals and actions each kind of agent uses (spec A6.1). An agent whose archetype
    /// has no profile uses every registered goal and action.
    pub profiles: BTreeMap<String, ArchetypeProfile>,
    /// Per-agent profile overrides: agent id -> profile id (spec A6.1).
    pub profile_overrides: BTreeMap<String, String>,
    /// Decision profiles (addendum A6.1, A9): which decision provider decides each stage for a subject, and its
    /// work budget, by id. Content: loaded by the package; the snapshot records each profile's identity and
    /// version beside the content hash (A12), and a subject's profile is read again from its record on restore.
    pub decision_profiles: BTreeMap<String, DecisionProfile>,
    /// Host decision providers by name (addendum A6.1; AN-V033, AN-V043): what a decision profile's stage names
    /// besides `"reference"`. Not saved: a host registers them again after a restore.
    decision_providers: BTreeMap<String, Box<dyn DecisionProvider>>,
    /// The kernel's own provider, under [`REFERENCE_PROVIDER`]: always there.
    reference: ReferenceProvider,
    programs: Programs,
    sensors: crate::sensors::Sensors,
    wire: nexus::Wire,
    /// Recorded calls to non-reference decision providers (addendum A12, AN-V043): tick, subject, provider, stage,
    /// request hash, result hash, and result. It is the accepted result ledger of A12: saved in the snapshot
    /// (`/decision_records`, in the state hash) and given back by a restore, bounded by `MAX_DECISION_RECORDS` (the
    /// oldest dropped with `decision.record_dropped`); a host reads it from [`AnimusKernel::decision_records`] and
    /// writes it via [`DecisionRecord::to_value`].
    decision_records: Vec<DecisionRecord>,
    /// Latest goal evaluation per agent, every candidate with its utility terms (spec 19, A12). Saved in the snapshot
    /// (`/goal_choices`) because a later intent's explanation cites it, and left out of the state hash ([`UNHASHED`]).
    goal_choices: Subjects<crate::choice::GoalChoices>,
    /// Why each recent intent was issued: its goal with the utility terms, and every belief its target and
    /// preconditions rested on, cited with evidence (spec 19). Bounded by `MAX_INTENT_BASIS`; saved in the snapshot
    /// (`/intent_basis`) and left out of the state hash ([`UNHASHED`]).
    pub intent_basis: crate::choice::Explanations,
    intent_basis_order: VecDeque<nexus::Text>,
    /// The grounded plan step each outstanding intent carries out, until its outcome is applied.
    intent_steps: Rows<String>,
    /// (agent, grounded step) -> the first tick the agent may choose that step again after it failed.
    pub failure_cooldowns: crate::journal::Retries<Tick>,
    /// Per-action overrides of `KernelConfig::failure_cooldown_ticks` (action id -> ticks).
    pub action_failure_cooldowns: BTreeMap<String, Tick>,
    /// Separate goal completion predicates (goal id -> fact map; spec §9.2, tw 408).
    pub goal_completion_predicates: BTreeMap<String, crate::reference::GoapState>,
    /// Bounded goal retry policies (goal id -> policy; spec §9.2, tw 408).
    pub goal_retry_policies: BTreeMap<String, RetryPolicy>,
    /// Permitted executor allow-lists per action type (action id -> executor ids; spec §10.1, ARC-007, tw 407).
    pub action_executors: BTreeMap<String, Vec<String>>,
    /// Bounded action retry policies (action id -> policy; spec §10.1, tw 407).
    pub action_retry_policies: BTreeMap<String, RetryPolicy>,
    /// Consecutive failure counts per `(agent_id, grounded_step)` for action retry limits (tw 407).
    action_retry_counts: crate::journal::Retries<u32>,
    /// Goal retry state `(attempts, cooldown_until_tick)` per `(agent_id, goal_id)` (tw 408).
    goal_retry_state: crate::journal::Retries<(u32, Tick)>,
    pub fidelity: FidelityManager,
    /// Durable operation journal: intent_id -> ActionIntent (spec 11, 17).
    pub intents: IntentJournal,
    /// Uncommitted proposals emitted in `DeploymentMode::Observation` (V-003).
    pub observation_proposals: Vec<ActionIntent>,
    /// Requests to stop an intent an executor has taken (A4.5: "Request suspension or cancellation through the
    /// execution coordinator"), by intent id with the reason, until the host takes them (`take_cancellations`). The
    /// executor answers with the intent's outcome, `cancelled` or whatever it reached.
    pub cancel_requests: BTreeMap<String, String>,
    /// Deduplication map of applied terminal outcome IDs to their canonical payload hashes (`None` only for legacy
    /// snapshots written before hashes were persisted; V-009, NEXUS §9, I-12; BA-CAR-002 INT-02.T2).
    applied_outcomes: Rows<Option<String>>,
    /// Authoritative consumed resources reported on terminal intent outcomes (spec §11.2, tw 409), keyed by intent_id.
    outcome_consumed_resources: Rows<BTreeMap<String, i64>>,
    /// The open intents a hand-over moved to a new lease (`hand_off`), until the journal lets them go: an outcome for
    /// one must name the executor that reports it and its epoch (`apply_outcome_from`), since one that names nobody
    /// may be the fenced executor's (spec 12.2: "Reject stale executor commands with an old epoch"; I-14). Saved in
    /// the snapshot (`/handed_over`).
    handed_over: Shared<BTreeSet<String>>,
    journal_closed: Rows<(Tick, String)>,
    /// Bounded observation inbox for backpressure testing (V-021).
    observation_queue: VecDeque<Shared<Obs>>,
    /// Committed world events the kernel read and did not perceive, because the observation queue had no room for
    /// what they teach, in order; perceived first at the next collection (spec 13: deferred work is carried
    /// forward, nothing dropped).
    deferred_events: VecDeque<DeferredEvent>,
    /// Observations the kernel itself made that did not fit the queue, in order; delivered at the next drain, ahead
    /// of anything newer (spec 13: deferred work is carried forward, nothing dropped).
    deferred_observations: VecDeque<Shared<Obs>>,
    /// The host's lane: observations offered through `push_observation` (or `al_receive`), in order, at most
    /// `max_queue_depth` of them; delivered at the next step after the world's carried observations of that pass
    /// (spec 13: a fair queue, so neither stream starves the other).
    host_inbox: VecDeque<Observation>,
    /// What a host offered while a decision transaction was prepared: an abort does not take back what the kernel
    /// accepted (spec 15: "Do not discard committed outcomes"; BA-CAR-001 AN-08.T2), so these go back into the lane.
    host_offered_in_tx: Vec<Observation>,
    /// Priority-ordered scheduled events with cancellation tokens (spec 13).
    scheduled_events: BTreeMap<(Tick, i64, u64), ScheduledEvent>,
    cancelled_tokens: BTreeSet<u64>,
    pub executed_scheduled: Shared<Vec<ScheduledEvent>>,
    /// The decision journal (spec 19; `nexus::journal::DECISION`): the bounded structured events the kernel serves
    /// through `read_events`, saved in the snapshot (`/journal/events`) and left out of the state hash ([`UNHASHED`]).
    pub event_log: EventLog,
    pub max_event_log: usize,
    /// Every event ever recorded, past what the bound keeps: the journal's head (NEXUS §10), so the frontier
    /// and the ids of its entries stay monotone when the log is full. Saved with the journal (`/journal/head`,
    /// snapshot schema 3): a restored kernel's frontier is the saved head and its next event is numbered on from it.
    journal_seq: u64,
    /// Addendum 01: Persistent activities, recurring routines, collectives, assignments, and adaptation.
    pub activities: BTreeMap<String, ActivityInstance>,
    pub routines: BTreeMap<String, RoutineDef>,
    /// Activity definitions loaded from the package (A4.1). When any are loaded an activity must name one its
    /// subject may carry out; a kernel that loaded none accepts any, as before.
    pub activity_defs: BTreeMap<String, crate::content::ActivityDefinition>,
    pub collectives: BTreeMap<String, CollectiveAgent>,
    pub assignments: BTreeMap<String, AssignmentRecord>,
    /// Content collectives (A5): groups that rank targets from beliefs and assign members each round.
    pub collective_defs: Vec<crate::life::CollectiveDef>,
    /// Assignment id -> the target it sends its recipient to.
    pub assignment_targets: BTreeMap<String, String>,
    pub next_assignment_seq: u64,
    /// (collective, target) -> the first tick the collective may send someone there again after it went wrong.
    pub collective_cooldowns: BTreeMap<(String, String), Tick>,
    /// How each agent's fidelity profile is chosen, and what a profile means (spec 12.1). `None`: agents stay at
    /// the profile they have, decide every tick and hear everything they may.
    pub fidelity_policy: Option<crate::life::FidelityPolicy>,
    /// Observation demand per agent, 0..=1000, set by the host (spec 12.1).
    pub observation_demand: BTreeMap<String, i64>,
    /// Host requests: agent -> (profile, executor). They outrank the policy until withdrawn.
    pub fidelity_requests: BTreeMap<String, (FidelityProfile, String)>,
    /// Agents a host gave back while they were not at a safe point; they return to the policy at the next one.
    pub fidelity_released: BTreeSet<String>,
    pub adaptation: AdaptationEngine,
    /// Prepared provisional transactions (addendum A11): tx id -> the tick it was prepared at. The state the
    /// cycle changes is the kernel's own, kept as it was in `provisional_backup` until the world's tick commits.
    pub provisional_tx: BTreeMap<String, Tick>,
    /// Same-tick provisional transaction snapshot (A11, AN-V039): the kernel's state as the cycle found it.
    provisional_backup: Option<(String, Backup)>,
    nexus_receipts: BTreeMap<String, (String, nexus::Receipt)>,
    /// Belief updates the kernel itself put to the world for an actor (an observation or an inference that formed
    /// or confirmed a belief): command id -> the world's answer (NEXUS §9). Bounded, oldest dropped first. Saved
    /// (snapshot schema 3): a put already answered is not made again after a restore (spec 17: the durable operation
    /// journal; BA-CAR-001 AN-11: "idempotency records").
    pub belief_receipts: Rows<nexus::Receipt>,
    /// The ids of `belief_receipts`, oldest first: the order the bound drops them in. Saved with them.
    pub belief_receipt_order: VecDeque<nexus::Text>,
    /// Goal updates the kernel itself put to the world for an actor (a goal it selected for the actor, or one the
    /// actor left): command id -> the world's answer (NEXUS §9). Bounded, oldest dropped first. Saved, as
    /// `belief_receipts` are.
    pub goal_receipts: Rows<nexus::Receipt>,
    /// The ids of `goal_receipts`, oldest first. Saved with them.
    pub goal_receipt_order: VecDeque<nexus::Text>,
    /// In the composition profile (no world of the kernel's own) the state families the world the composition
    /// hands the kernel at B2 declares (NEXUS §7): set for the length of a collection, so that the beliefs and
    /// goals the kernel forms or selects are returned as intents for B3 instead of being submitted to a provider.
    contract_families: BTreeSet<String>,
    /// Belief and goal puts made for the composition to submit at B3 (NEXUS §9, §11), and by operation id what
    /// each was (the actor, and the goal for a goal put), so the world's receipt can be logged when the
    /// composition hands it back.
    offered: Vec<nexus::Intent>,
    offered_ids: Rows<(String, Option<String>)>,
    /// The beliefs each actor has put so far in this step (NEXUS 16: several of one holder go as one command at
    /// the end of the step). Cleared when flushed.
    belief_offers: Vec<BeliefOffer>,
    decision_work_spent: usize,
    pub resync_count: u64,
    pub backpressure_rejections: u64,
    next_intent_seq: u64,
    next_sched_token: u64,
    next_activity_seq: u64,
    /// Optional temporal constraints (deadline / execution window) per goal id (AN-06).
    pub goal_temporal_constraints: BTreeMap<String, crate::motivation::TemporalConstraint>,
    /// Optional per-agent overrides of goal temporal constraints (AN-06).
    pub agent_goal_temporal_constraints: BTreeMap<(String, String), crate::motivation::TemporalConstraint>,
    /// Shared resource concurrency capacities (`resource_key -> max concurrent holders`, AN-06.T3): the limit
    /// when the kernel runs alone. A world that takes reservations is the authority instead (NEXUS 13).
    pub resource_capacities: BTreeMap<String, usize>,
    /// Execution conflict-scope concurrency capacities (`conflict_scope -> max concurrent active activities`, AN-06.T3).
    pub scope_capacities: BTreeMap<String, usize>,
    /// The reservations held for open intents and proposals, by reservation id.
    pub active_reservations: Rows<HeldReservation>,
    /// The number the next reservation id takes (`<instance>/res.<n>`); ids are never reused (spec 7.2).
    pub next_reservation_seq: u64,
    /// Persistent counterparty negotiation ledger (AN-07).
    pub negotiations: crate::agency::NegotiationLedger,
}

impl AnimusKernel {
    /// The label space this kernel names things in.
    pub fn labels(&self) -> &nexus::Labels {
        &self.labels
    }

    /// Names things in `labels` from here on: the space a composition shares between its engines, so a label is the
    /// same number in each. `text` names the predicates that hold free text. What the kernel already holds is read
    /// into the new space. Done at load, before play.
    pub fn share_labels(&mut self, labels: nexus::Labels, text: &[&str]) {
        let types = std::sync::Arc::new(crate::beliefs::FactTypes { text: labels.write(|space| text.iter().map(|p| space.intern(p)).collect()) });
        self.beliefs = Subjects::from_pairs(labels.clone(), self.beliefs.iter().map(|(id, bs)| (id.clone(), BeliefStore::from_value_in(&bs.to_value(), labels.clone(), types.clone()))));
        self.agents = Subjects::from_pairs(labels.clone(), self.agents.iter().map(|(id, a)| (id.clone(), a.clone())));
        self.plans = self.plans.under(labels.clone());
        self.plan_input_revisions = Subjects::from_pairs(labels.clone(), self.plan_input_revisions.iter().map(|(id, r)| (id.clone(), r.clone())));
        // A scored evaluation names its beliefs in the old space: it is kept as what it says.
        self.goal_choices = Subjects::from_pairs(labels.clone(), self.goal_choices.iter().map(|(id, c)| (id.clone(), crate::choice::GoalChoices::Read(Shared::new(c.breakdowns())))));
        let mut intents = IntentJournal::in_space(labels.clone());
        for (id, intent) in self.intents.iter() { intents.insert(id.clone(), intent.clone()); }
        self.intents = intents;
        self.failure_cooldowns.rebind(labels.clone());
        self.action_retry_counts.rebind(labels.clone());
        self.goal_retry_state.rebind(labels.clone());
        self.intent_basis = self.intent_basis.as_read();
        self.no_beliefs = BeliefStore::in_space(labels.clone(), types.clone(), 1);
        self.labels = labels;
        self.fact_types = types;
        self.wire = nexus::Wire::open(self.labels.clone());
        self.compile_profiles();
        // What was compiled names the old space, and so does who is awake.
        self.rebuild_rest();
        self.rest.rules_seen = Default::default();
    }

    /// Joins a composition's wire: the kernel names things in its label space, and the predicates the vocabulary
    /// declares to hold free text keep their text as text.
    pub fn join(&mut self, wire: &nexus::Wire) {
        let text: Vec<std::sync::Arc<str>> = wire.schemas(|schemas| schemas.text_valued()).into_iter().map(|label| wire.labels().name(label)).collect();
        let text: Vec<&str> = text.iter().map(|name| &**name).collect();
        if !self.labels.same_space(wire.labels()) || self.fact_types.text != wire.schemas(|s| s.text_valued().into_iter().collect()) {
            self.share_labels(wire.labels().clone(), &text);
        }
        self.wire = wire.clone();
        self.sensors = crate::sensors::Sensors::compile(&self.perception_rules, &self.learning_rules, &self.fact_types, wire);
    }

    /// What each goal the actor was offered scored at its last decision, in the order they were offered: each term
    /// under its name and each belief the score rests on, cited with its evidence. Made here from the numbers the
    /// decision kept.
    pub fn goal_choices(&self, agent_id: &str) -> Vec<UtilityBreakdown> {
        self.goal_choices.get(agent_id).map(|choices| choices.breakdowns()).unwrap_or_default()
    }

    /// A store with nothing in it, its names in this kernel's label space.
    pub(crate) fn new_store(&self) -> BeliefStore {
        BeliefStore::in_space(self.labels.clone(), self.fact_types.clone(), 64)
    }

    pub fn new(cfg: KernelConfig) -> Self {
        let min_res = cfg.min_fidelity_residence_ticks;
        let labels = nexus::Labels::new(nexus::LabelSpace::new());
        let fact_types = std::sync::Arc::new(crate::beliefs::FactTypes::default());
        AnimusKernel {
            cfg,
            content: None,
            state: InstanceState::Created,
            tick: 0,
            external_authorized_tick: 0,
            authority_map: BTreeMap::new(),
            providers: BTreeMap::new(),
            provider_cursors: BTreeMap::new(),
            provider_revisions: BTreeMap::new(),
            pending_revisions: BTreeMap::new(),
            contract_families: BTreeSet::new(),
            offered: Vec::new(),
            offered_ids: Rows::new(),
            belief_offers: Vec::new(),
            decision_point: None,
            failed_providers: BTreeSet::new(),
            executors: BTreeSet::new(),
            modules: Vec::new(),
            agents: Subjects::new(labels.clone()),
            retired_ids: BTreeSet::new(),
            beliefs: Subjects::new(labels.clone()),
            labels: labels.clone(),
            fact_types: fact_types.clone(),
            no_beliefs: BeliefStore::in_space(labels.clone(), fact_types, 1),
            rest: crate::rest::Rest::new(labels.clone()),
            index: Default::default(),
            plans: crate::plan::Plans::new(labels.clone()),
            plan_input_revisions: Subjects::new(labels.clone()),
            need_rules: Vec::new(),
            goals: Vec::new(),
            actions: Vec::new(),
            inference_rules: Vec::new(),
            belief_decay: Vec::new(),
            perception_rules: std::iter::once(PerceptionRule::reference_open()).chain(crate::world_provider::location_perception()).collect(),
            learning_rules: Vec::new(),
            profiles: BTreeMap::new(),
            profile_overrides: BTreeMap::new(),
            decision_profiles: BTreeMap::new(),
            decision_providers: BTreeMap::new(),
            reference: ReferenceProvider,
            programs: Programs::default(),
            sensors: Default::default(),
            wire: nexus::Wire::open(labels.clone()),
            decision_records: Vec::new(),
            goal_choices: Subjects::new(labels.clone()),
            intent_basis: crate::choice::Explanations::new(),
            intent_basis_order: VecDeque::new(),
            intent_steps: Rows::new(),
            failure_cooldowns: crate::journal::Retries::new(labels.clone()),
            action_failure_cooldowns: BTreeMap::new(),
            goal_completion_predicates: BTreeMap::new(),
            goal_retry_policies: BTreeMap::new(),
            action_executors: BTreeMap::new(),
            action_retry_policies: BTreeMap::new(),
            action_retry_counts: crate::journal::Retries::new(labels.clone()),
            goal_retry_state: crate::journal::Retries::new(labels.clone()),
            fidelity: FidelityManager::new(min_res),
            intents: IntentJournal::in_space(labels.clone()),
            observation_proposals: Vec::new(),
            cancel_requests: BTreeMap::new(),
            applied_outcomes: Rows::new(),
            outcome_consumed_resources: Rows::new(),
            handed_over: Shared::default(),
            journal_closed: Rows::new(),
            observation_queue: VecDeque::new(),
            deferred_events: VecDeque::new(),
            deferred_observations: VecDeque::new(),
            host_inbox: VecDeque::new(),
            host_offered_in_tx: Vec::new(),
            scheduled_events: BTreeMap::new(),
            cancelled_tokens: BTreeSet::new(),
            executed_scheduled: Shared::default(),
            event_log: EventLog::default(),
            max_event_log: 4096,
            journal_seq: 0,
            activities: BTreeMap::new(),
            routines: BTreeMap::new(),
            activity_defs: BTreeMap::new(),
            collectives: BTreeMap::new(),
            assignments: BTreeMap::new(),
            collective_defs: Vec::new(),
            assignment_targets: BTreeMap::new(),
            next_assignment_seq: 0,
            collective_cooldowns: BTreeMap::new(),
            fidelity_policy: None,
            observation_demand: BTreeMap::new(),
            fidelity_requests: BTreeMap::new(),
            fidelity_released: BTreeSet::new(),
            adaptation: AdaptationEngine::default(),
            provisional_tx: BTreeMap::new(),
            provisional_backup: None,
            nexus_receipts: BTreeMap::new(),
            belief_receipts: Rows::new(),
            belief_receipt_order: VecDeque::new(),
            goal_receipts: Rows::new(),
            goal_receipt_order: VecDeque::new(),
            decision_work_spent: 0,
            resync_count: 0,
            backpressure_rejections: 0,
            next_intent_seq: 1,
            next_sched_token: 1,
            next_activity_seq: 1,
            goal_temporal_constraints: BTreeMap::new(),
            agent_goal_temporal_constraints: BTreeMap::new(),
            resource_capacities: BTreeMap::new(),
            scope_capacities: BTreeMap::new(),
            active_reservations: Rows::new(),
            next_reservation_seq: 1,
            negotiations: crate::agency::NegotiationLedger::default(),
        }
    }

    // ---------------------------------------------------------------- Negotiation & Counterparty Proposals (AN-07)

    /// The negotiation stage of the tick (BA-CAR-001 AN-07). Proposals nobody settled in time lapse; the messages
    /// actors or their hosts sent (`proposal.propose`, `.counter`, `.accept`, `.reject` intents waiting in the
    /// journal) are carried out against the ledger and closed with their outcome; then each party whose answer is
    /// awaited, and who has perceived the terms on the table, answers for itself.
    pub(crate) fn run_negotiations(&mut self) {
        use crate::agency::ProposalStatus;
        self.expire_due_proposals();
        let waiting: Vec<String> = self.intents.open().into_iter().filter(|i| i.status == IntentStatus::Dispatched && negotiation::is_message(&i.action_type)).map(|i| i.intent_id.clone()).collect();
        for id in waiting {
            self.carry_out_message(&id);
        }
        let open: Vec<String> = self.negotiations.proposals.values().filter(|p| matches!(p.status, ProposalStatus::Proposed | ProposalStatus::Countered)).map(|p| p.proposal_id.clone()).collect();
        for id in open {
            self.answer_proposal(&id);
        }
    }

    /// Carries out one message intent against the ledger and closes it: committed when the ledger took it (or had
    /// taken the same message before), rejected with the reason when it did not. The outcome goes through the
    /// journal like any other (spec 11.2).
    fn carry_out_message(&mut self, intent_id: &str) {
        let Some(intent) = self.intents.get(intent_id).cloned() else { return };
        let params = &intent.parameters;
        let text = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_string);
        let refused = |reason: &str| -> std::result::Result<Value, String> { Err(reason.to_string()) };
        let key = intent.idempotency_key.clone();
        let duplicate = self.negotiations.applied_message_keys.contains(&key);
        let result: std::result::Result<Value, String> = if duplicate {
            // The same message again (a retry under a new envelope): answered, and nothing is done twice.
            let proposal = self.negotiations.proposals.values().find(|p| p.idempotency_key == key).map(|p| p.proposal_id.clone()).or_else(|| text(negotiation::PROPOSAL_ID));
            Ok(Value::map([("duplicate", true.into()), (negotiation::PROPOSAL_ID, proposal.as_deref().map_or(Value::Null, Value::from))]))
        } else if intent.action_type == negotiation::PROPOSE {
            self.message_propose(&intent).map_err(|e| e.code.as_str().to_string())
        } else {
            match text(negotiation::PROPOSAL_ID) {
                None => refused("INVALID_SCHEMA"),
                Some(pid) => {
                    // An answer says which terms it answers: one that names a revision no longer on the table is a
                    // delayed message, and authorises nothing.
                    let answered = params.get(negotiation::REVISION).and_then(Value::as_int);
                    let current = self.negotiations.proposals.get(&pid).map(|p| p.revision as i64);
                    let needs_revision = intent.action_type != negotiation::REJECT;
                    if current.is_some() && (answered.map_or(needs_revision, |r| Some(r) != current)) {
                        refused("STALE_REVISION")
                    } else {
                        let done = match intent.action_type.as_str() {
                            negotiation::COUNTER => match params.get(negotiation::TERMS) {
                                Some(terms @ Value::Map(_)) => self.counter_offer(&pid, &intent.agent_id, terms.clone(), &key, None).map(|_| ()),
                                _ => Err(NexusError::new(ErrorCode::InvalidSchema, "a counter puts terms")),
                            },
                            negotiation::ACCEPT => self.accept_offer(&pid, &intent.agent_id, &key).map(|_| ()),
                            _ => self.reject_offer(&pid, &intent.agent_id, &key, &text(negotiation::REASON).unwrap_or_else(|| "REJECTED".into())).map(|_| ()),
                        };
                        match done {
                            Ok(()) => Ok(Value::map([(negotiation::PROPOSAL_ID, pid.as_str().into())])),
                            Err(e) if e.message.contains("no more revisions") => refused("REVISIONS_EXHAUSTED"),
                            Err(e) => refused(e.code.as_str()),
                        }
                    }
                }
            }
        };
        let (status, effects, reason) = match result {
            Ok(effects) => (IntentStatus::Committed, effects, "DELIVERED".to_string()),
            Err(reason) => (IntentStatus::Rejected, Value::Null, reason),
        };
        let now = self.tick;
        let _ = self.apply_outcome_unchecked(ActionOutcome { intent_id: intent_id.to_string(), outcome_id: format!("{intent_id}:delivered"), status, completion_tick: now, effects, event_refs: Vec::new(), reason_code: reason });
        // Both parties have authorised the same terms: the commitment is made, or put to the world.
        let accepted: Vec<String> = self.negotiations.proposals.values().filter(|p| p.status == crate::agency::ProposalStatus::Accepted && p.commit_intent_id.is_none()).map(|p| p.proposal_id.clone()).collect();
        for pid in accepted {
            self.settle_proposal(&pid);
        }
    }

    /// `proposal.propose`: a new proposal from the intent's actor, under the next proposal id.
    fn message_propose(&mut self, intent: &ActionIntent) -> Result<Value> {
        let params = &intent.parameters;
        let names = |k: &str| -> Vec<String> { params.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default() };
        let counterparty = req_str(params, negotiation::COUNTERPARTY)?;
        // An actor that opens an offer as a step of its own plan puts the terms it prefers to open with: each
        // integer preference `offer.<term>.open` it holds (BA-CAR-001 AN-07.T1: "Two subjects with different
        // preferences can propose"). Terms the message names are taken as named.
        let opening = || -> Option<Value> {
            let a = self.agents.get(&intent.agent_id)?;
            let terms: BTreeMap<nexus::Text, Value> = a
                .preferences
                .iter()
                .filter_map(|(k, v)| k.strip_prefix(negotiation::PREFERENCE_PREFIX).and_then(|t| t.strip_suffix(".open")).map(|t| (t.into(), Value::Int(*v))))
                .collect();
            (!terms.is_empty()).then_some(Value::Map(terms.into()))
        };
        let terms = match params.get(negotiation::TERMS) {
            Some(t @ Value::Map(_)) => t.clone(),
            None => opening().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "a proposal puts terms, or its proposer prefers some to open with"))?,
            _ => return Err(NexusError::new(ErrorCode::InvalidSchema, "a proposal puts terms")),
        };
        if counterparty == intent.agent_id {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "a proposal is put to another"));
        }
        let pid = format!("proposal.{}", self.negotiations.next_proposal_seq + 1);
        let mut record = crate::agency::ProposalRecord::new(&pid, &intent.agent_id, &counterparty, terms, self.tick, &intent.idempotency_key);
        record.expires_tick = params.get(negotiation::EXPIRES_TICK).and_then(Value::as_int);
        record.required_reservations = names(negotiation::RESERVATIONS);
        record.required_capabilities = names(negotiation::CAPABILITIES).into_iter().collect();
        record.commit_action = params.get(negotiation::COMMIT_ACTION).and_then(Value::as_str).filter(|a| !a.is_empty()).map(str::to_string);
        if let Some(n) = params.get(negotiation::MAX_REVISIONS).and_then(Value::as_int) {
            record.max_revisions = n.max(1) as u64;
        }
        // The proposer authorises what it proposes: it must hold what the proposal requires of a party.
        let proposer = self.agent(&intent.agent_id)?;
        if let Some(missing) = record.required_capabilities.iter().find(|c| !proposer.capabilities.contains(*c)) {
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("{} lacks required capability {missing} to propose", intent.agent_id)));
        }
        self.propose_offer(record)?;
        self.negotiations.next_proposal_seq += 1;
        Ok(Value::map([(negotiation::PROPOSAL_ID, pid.as_str().into())]))
    }

    /// What one party put reaches the other as an observation (spec 6.3): the proposal is the subject, and the
    /// value says which revision, who put it and the terms.
    fn tell_of_offer(&mut self, proposal_id: &str, to: &str, by: &str) {
        let Some(p) = self.negotiations.proposals.get(proposal_id) else { return };
        let value = Value::map([("revision", (p.revision as i64).into()), ("by", by.into()), ("terms", p.terms.clone())]);
        let now = self.tick;
        self.carry_observation(Observation {
            recipient: to.to_string(),
            subject: proposal_id.to_string(),
            predicate: negotiation::OFFER.into(),
            value,
            tick: now,
            source: format!("proposal:{by}"),
            confidence: 1000,
            expiry_tick: None,
            evidence: Value::map([(negotiation::PROPOSAL_ID, proposal_id.into()), ("by", by.into())]),
        });
    }

    /// The answers `agent` may give to `p`, the reference rule's first (BA-CAR-001 AN-07: "Two subjects with
    /// different preferences"). The rule reads the actor's own preferences: an integer term `<term>` it would
    /// authorise lies between `offer.<term>.min` and `offer.<term>.max`, where it has either. Terms within its
    /// limits it accepts. Terms outside them it revises, each to its own nearest limit, while the proposal may
    /// still be revised, and otherwise rejects. An actor without a capability the proposal requires cannot
    /// authorise it, and rejects.
    fn proposal_answers(agent: &AgentRecord, p: &crate::agency::ProposalRecord) -> Vec<Value> {
        let answer = |kind: &str, extra: Option<(&str, Value)>| Value::Map([("answer".into(), Value::from(kind))].into_iter().chain(extra.map(|(k, v)| (k.into(), v))).collect());
        let reject = |reason: &str| answer(negotiation::REJECT, Some((negotiation::REASON, reason.into())));
        if p.required_capabilities.iter().any(|c| !agent.capabilities.contains(c)) {
            return vec![reject("CAPABILITY")];
        }
        let bound = |term: &str, side: &str| agent.preferences.get(&format!("{}{term}.{side}", negotiation::PREFERENCE_PREFIX)).copied();
        let mut revised = p.terms.as_map().cloned().unwrap_or_default();
        let mut objects = false;
        for (term, value) in revised.iter_mut() {
            let Some(n) = value.as_int() else { continue };
            let wanted = bound(term, "max").map_or(n, |max| n.min(max));
            let wanted = bound(term, "min").map_or(wanted, |min| wanted.max(min));
            if wanted != n {
                *value = wanted.into();
                objects = true;
            }
        }
        let accept = answer(negotiation::ACCEPT, None);
        if !objects {
            vec![accept, reject("DECLINED")]
        } else if p.revision < p.max_revisions {
            vec![answer(negotiation::COUNTER, Some((negotiation::TERMS, Value::Map(revised.into())))), reject("TERMS"), accept]
        } else {
            vec![reject("REVISIONS_EXHAUSTED"), accept]
        }
    }

    /// The party whose authorisation an open proposal waits on answers it, when it is one of the kernel's active
    /// actors and has perceived the terms on the table (it believes the revision it is to answer). The answer is
    /// the reference rule's on its own preferences, or the decision point's when one is installed (D1), and is
    /// issued as the actor's own message intent and carried out at once.
    fn answer_proposal(&mut self, proposal_id: &str) {
        let Some(p) = self.negotiations.proposals.get(proposal_id).cloned() else { return };
        let awaited = if !p.counterparty_authorized {
            p.counterparty_id.clone()
        } else if !p.proposer_authorized {
            p.proposer_id.clone()
        } else {
            return;
        };
        // A party at the aggregate profile does not answer for itself (spec 12.1): the offer waits, or lapses.
        let Some(agent) = self.agents.get(&awaited).filter(|a| a.lifecycle == AgentLifecycle::Active && a.fidelity != FidelityProfile::Aggregate).cloned() else { return };
        let perceived = self.beliefs.get(&awaited).and_then(|b| b.get(proposal_id, negotiation::OFFER).get("revision").and_then(Value::as_int));
        if perceived != Some(p.revision as i64) {
            return;
        }
        let candidates = Self::proposal_answers(&agent, &p);
        let now = self.tick;
        let chosen = match self.decision_point.as_mut() {
            None => candidates.first().cloned(),
            Some(point) => {
                let request = crate::decision::DecisionRequest::Proposal { agent_id: awaited.clone(), tick: now, proposal: p.to_value(), candidates: candidates.clone() };
                match point.decide(&request) {
                    crate::decision::DecisionAnswer::Choose(i) => candidates.get(i).cloned(),
                    crate::decision::DecisionAnswer::Decline => None,
                }
            }
        };
        let Some(chosen) = chosen else { return };
        let Some(action) = chosen.get("answer").and_then(Value::as_str).map(str::to_string) else { return };
        let mut parameters = BTreeMap::from([(negotiation::PROPOSAL_ID.into(), Value::from(proposal_id)), (negotiation::REVISION.into(), Value::Int(p.revision as i64))]);
        for extra in [negotiation::TERMS, negotiation::REASON] {
            if let Some(v) = chosen.get(extra) {
                parameters.insert(extra.into(), v.clone());
            }
        }
        if let Some(intent_id) = self.issue_intent(&awaited, &action, Value::Map(parameters.into()), p.expires_tick) {
            self.carry_out_message(&intent_id);
        }
    }

    /// Issues an intent the kernel itself makes for an actor outside its plan (a negotiation message, or the
    /// world action a commitment is), under the actor's lease, with the next intent id. An Observation deployment
    /// proposes and does not dispatch (V-003), and the limit on outstanding requests applies.
    fn issue_intent(&mut self, agent_id: &str, action_type: &str, parameters: Value, deadline_tick: Option<Tick>) -> Option<String> {
        let now = self.tick;
        let seq = self.next_intent_seq;
        let intent_id = format!("intent.{seq}");
        let lease = self.fidelity.leases.current(agent_id).map(|l| (l.holder.clone(), l.epoch));
        let intent = ActionIntent {
            intent_id: intent_id.clone(),
            agent_id: agent_id.to_string(),
            action_type: action_type.to_string(),
            parameters,
            requested_tick: now,
            deadline_tick: Some(deadline_tick.unwrap_or(now + 100)),
            expected_revisions: BTreeMap::new(),
            idempotency_key: format!("{}/intent.{seq}", self.cfg.instance_id),
            execution_epoch: lease.as_ref().map_or(1, |l| l.1),
            status: IntentStatus::Dispatched,
            executor_id: lease.map_or(crate::life::DEFAULT_EXECUTOR.into(), |l| l.0),
            progress: 0,
            reservations: Vec::new(),
        };
        if self.cfg.deployment_mode == DeploymentMode::Observation {
            let mut proposed = intent;
            proposed.status = IntentStatus::Proposed;
            self.observation_proposals.push(proposed);
            return None;
        }
        if self.outstanding() >= self.cfg.max_outstanding_requests {
            return None;
        }
        self.next_intent_seq += 1;
        self.intents.insert(intent_id.clone(), intent);
        Some(intent_id)
    }

    /// Both parties have authorised the terms (BA-CAR-001 AN-07.T2: "No commitment becomes effective without the
    /// required authorization"; correction: "Validate all final commitments through the authoritative
    /// provider"). Each must still hold what the proposal requires. A proposal that names no world action is then
    /// committed. One that names a world action waits on the world: the action goes out as the proposer's own
    /// intent, with the proposal, the counterparty and the terms, and its outcome decides
    /// (`settle_from_outcome`).
    fn settle_proposal(&mut self, proposal_id: &str) {
        use crate::agency::ProposalStatus;
        let Some(p) = self.negotiations.proposals.get(proposal_id).cloned() else { return };
        if p.status != ProposalStatus::Accepted || !p.proposer_authorized || !p.counterparty_authorized || p.commit_intent_id.is_some() {
            return;
        }
        for party in [&p.proposer_id, &p.counterparty_id] {
            let capable = self.agents.get(party).map_or(false, |a| p.required_capabilities.iter().all(|c| a.capabilities.contains(c)));
            if !capable {
                self.end_proposal(proposal_id, ProposalStatus::Rejected, party, "CAPABILITY");
                return;
            }
        }
        // With a world, a commitment is the world's to validate (correction: "Validate all final commitments through
        // the authoritative provider"): a proposal that names no world action for it cannot become effective, and is
        // rejected. Alone, the kernel's ledger is the record (AGENTS.md rule 1).
        let world_present = !self.providers.is_empty() || !self.contract_families.is_empty();
        match p.commit_action.as_deref() {
            None if world_present => self.end_proposal(proposal_id, ProposalStatus::Rejected, &p.proposer_id, "UNVALIDATED"),
            None => self.commit_proposal(proposal_id, None, &[]),
            Some(action) => {
                let parameters = Value::map([(negotiation::PROPOSAL_ID, proposal_id.into()), (negotiation::COUNTERPARTY, p.counterparty_id.as_str().into()), (negotiation::TERMS, p.terms.clone())]);
                if let Some(intent_id) = self.issue_intent(&p.proposer_id, action, parameters, p.expires_tick) {
                    if let Some(open) = self.negotiations.proposals.get_mut(proposal_id) {
                        open.commit_intent_id = Some(intent_id);
                    }
                }
            }
        }
    }

    /// The outcome of the intent that carried a proposal's commit action to the world: committed, the commitment
    /// is effective and cites the intent and the events the world committed; ended any other way, the world has
    /// refused, the proposal is rejected with the outcome's reason and there is no commitment.
    fn settle_from_outcome(&mut self, outcome: &ActionOutcome) {
        use crate::agency::ProposalStatus;
        let Some(p) = self.negotiations.proposals.values().find(|p| p.commit_intent_id.as_deref() == Some(outcome.intent_id.as_str()) && p.status == ProposalStatus::Accepted).cloned() else { return };
        if outcome.status == IntentStatus::Committed {
            self.commit_proposal(&p.proposal_id, Some(&outcome.intent_id), &outcome.event_refs);
        } else {
            let reason = if outcome.reason_code.is_empty() { outcome.status.as_str() } else { outcome.reason_code.as_str() };
            self.end_proposal(&p.proposal_id, ProposalStatus::Rejected, &p.proposer_id, reason);
        }
    }

    /// Makes the one commitment of a proposal both parties have authorised, and releases what it reserved.
    fn commit_proposal(&mut self, proposal_id: &str, intent_id: Option<&str>, event_refs: &[String]) {
        use crate::agency::ProposalStatus;
        let now = self.tick;
        let Some(p) = self.negotiations.proposals.get(proposal_id).cloned() else { return };
        if p.status != ProposalStatus::Accepted || p.commitment_id.is_some() {
            return;
        }
        self.negotiations.next_commitment_seq += 1;
        let cid = format!("commitment.{}", self.negotiations.next_commitment_seq);
        let mut commitment = BTreeMap::from([
            ("commitment_id".into(), Value::from(cid.as_str())),
            ("proposal_id".into(), proposal_id.into()),
            ("proposer_id".into(), p.proposer_id.as_str().into()),
            ("counterparty_id".into(), p.counterparty_id.as_str().into()),
            ("terms".into(), p.terms.clone()),
            ("committed_tick".into(), now.into()),
        ]);
        if let Some(intent_id) = intent_id {
            commitment.insert("intent_id".into(), intent_id.into());
            commitment.insert("event_refs".into(), Value::List(event_refs.iter().map(|e| e.as_str().into()).collect()));
        }
        self.negotiations.commitments.insert(cid.as_str().into(), Value::Map(commitment.into()));
        self.release_reservations_for(proposal_id);
        if let Some(prop) = self.negotiations.proposals.get_mut(proposal_id) {
            prop.status = ProposalStatus::Committed;
            prop.commitment_id = Some(cid.clone());
            prop.reservation_refs.clear();
        }
        self.record_caused_event(&p.proposer_id, event::PROPOSAL_COMMITTED, &cid, proposal_id, event_refs.to_vec());
    }

    /// Ends an open proposal as rejected or expired: what it reserved is released, and the event says who or what
    /// ended it and why.
    fn end_proposal(&mut self, proposal_id: &str, status: crate::agency::ProposalStatus, by: &str, reason: &str) {
        let Some(p) = self.negotiations.proposals.get_mut(proposal_id).filter(|p| !p.status.is_terminal()) else { return };
        p.status = status;
        p.reservation_refs.clear();
        self.release_reservations_for(proposal_id);
        let kind = if status == crate::agency::ProposalStatus::Expired { event::PROPOSAL_EXPIRED } else { event::PROPOSAL_REJECTED };
        self.record_event(by, kind, proposal_id, reason);
    }

    /// Enters a new proposal in the ledger: acquires what it reserves as one bundle, and tells the counterparty.
    fn propose_offer(&mut self, mut proposal: crate::agency::ProposalRecord) -> Result<String> {
        let _ = self.agent(&proposal.proposer_id)?;
        let _ = self.agent(&proposal.counterparty_id)?;
        if !proposal.required_reservations.is_empty() {
            let refs = self.acquire_reservations(&proposal.proposal_id, &proposal.proposer_id, &proposal.required_reservations, &Value::Null, proposal.expires_tick)?;
            proposal.reservation_refs = refs;
        }
        let id = proposal.proposal_id.clone();
        let counterparty = proposal.counterparty_id.clone();
        let proposer = proposal.proposer_id.clone();
        self.negotiations.applied_message_keys.insert(proposal.idempotency_key.clone());
        self.negotiations.proposals.insert(id.clone(), proposal);
        self.record_event(&counterparty, event::PROPOSAL_PROPOSED, &id, &proposer);
        self.tell_of_offer(&id, &counterparty, &proposer);
        Ok(id)
    }

    /// The open proposal `actor_id` is a party to, or why its message cannot be taken.
    fn open_proposal_of(&mut self, proposal_id: &str, actor_id: &str) -> Result<crate::agency::ProposalRecord> {
        let now = self.tick;
        let p = self.negotiations.proposals.get(proposal_id).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown proposal {proposal_id}")))?.clone();
        if p.status.is_terminal() {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("proposal {proposal_id} is already {}", p.status.as_str())));
        }
        if actor_id != p.proposer_id && actor_id != p.counterparty_id {
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("{actor_id} is not a party to {proposal_id}")));
        }
        if p.commit_intent_id.is_none() && p.expires_tick.map_or(false, |e| now >= e) {
            self.end_proposal(proposal_id, crate::agency::ProposalStatus::Expired, &p.proposer_id, "EXPIRED");
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("proposal {proposal_id} has expired")));
        }
        Ok(p)
    }

    /// A party puts other terms: a new revision, authorised by the party that put it and by no one else.
    fn counter_offer(&mut self, proposal_id: &str, actor_id: &str, new_terms: Value, message_key: &str, new_expires_tick: Option<Tick>) -> Result<bool> {
        use crate::agency::ProposalStatus;
        let p = self.open_proposal_of(proposal_id, actor_id)?;
        if p.status == ProposalStatus::Accepted {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("proposal {proposal_id} is already accepted")));
        }
        if p.revision >= p.max_revisions {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("proposal {proposal_id} allows no more revisions")));
        }
        let other_party = if actor_id == p.proposer_id { p.counterparty_id.clone() } else { p.proposer_id.clone() };
        self.negotiations.applied_message_keys.insert(message_key.into());
        if let Some(p) = self.negotiations.proposals.get_mut(proposal_id) {
            p.terms = new_terms;
            p.status = ProposalStatus::Countered;
            p.revision += 1;
            p.proposer_authorized = actor_id == p.proposer_id;
            p.counterparty_authorized = actor_id == p.counterparty_id;
            if let Some(exp) = new_expires_tick {
                p.expires_tick = Some(exp);
            }
        }
        self.record_event(&other_party, event::PROPOSAL_COUNTERED, proposal_id, actor_id);
        self.tell_of_offer(proposal_id, &other_party, actor_id);
        Ok(true)
    }

    /// A party authorises the terms on the table. It must hold what the proposal requires of a party.
    fn accept_offer(&mut self, proposal_id: &str, actor_id: &str, message_key: &str) -> Result<bool> {
        use crate::agency::ProposalStatus;
        let p = self.open_proposal_of(proposal_id, actor_id)?;
        let agent = self.agent(actor_id)?;
        if let Some(missing) = p.required_capabilities.iter().find(|c| !agent.capabilities.contains(*c)) {
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("{actor_id} lacks required capability {missing} to authorize {proposal_id}")));
        }
        self.negotiations.applied_message_keys.insert(message_key.into());
        if let Some(p) = self.negotiations.proposals.get_mut(proposal_id) {
            if actor_id == p.proposer_id {
                p.proposer_authorized = true;
            }
            if actor_id == p.counterparty_id {
                p.counterparty_authorized = true;
            }
            if p.proposer_authorized && p.counterparty_authorized {
                p.status = ProposalStatus::Accepted;
            }
        }
        self.record_event(actor_id, event::PROPOSAL_ACCEPTED, proposal_id, "ACCEPTED");
        Ok(true)
    }

    /// A party ends an open proposal. One whose commitment is with the world is the world's to end.
    fn reject_offer(&mut self, proposal_id: &str, actor_id: &str, message_key: &str, reason: &str) -> Result<bool> {
        let p = self.open_proposal_of(proposal_id, actor_id)?;
        if p.commit_intent_id.is_some() {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("proposal {proposal_id} waits on the world")));
        }
        self.negotiations.applied_message_keys.insert(message_key.into());
        self.end_proposal(proposal_id, crate::agency::ProposalStatus::Rejected, actor_id, reason);
        Ok(true)
    }

    /// Proposals nobody settled by their expiry lapse. One whose commitment is with the world does not lapse
    /// under it: the world's outcome decides.
    pub(crate) fn expire_due_proposals(&mut self) {
        let now = self.tick;
        let due: Vec<(String, String)> = self
            .negotiations
            .proposals
            .values()
            .filter(|p| !p.status.is_terminal() && p.commit_intent_id.is_none() && p.expires_tick.map_or(false, |e| now >= e))
            .map(|p| (p.proposal_id.clone(), p.proposer_id.clone()))
            .collect();
        for (id, proposer) in due {
            self.end_proposal(&id, crate::agency::ProposalStatus::Expired, &proposer, "EXPIRED");
        }
    }

    // ---------------------------------------------------------------- Temporal constraints & reservations (AN-06)

    /// Sets an execution window / deadline constraint for a goal across all agents (AN-06.T1).
    pub fn set_goal_temporal(&mut self, goal_id: &str, constraint: crate::motivation::TemporalConstraint) {
        self.goal_temporal_constraints.insert(goal_id.into(), constraint);
    }

    /// Sets an execution window / deadline constraint for a specific agent's goal (AN-06.T1).
    pub fn set_agent_goal_temporal(&mut self, agent_id: &str, goal_id: &str, constraint: crate::motivation::TemporalConstraint) {
        self.agent_goal_temporal_constraints.insert((agent_id.into(), goal_id.into()), constraint);
    }

    /// Resolves the active temporal constraint for `(agent_id, goal_id)`, preferring per-agent overrides.
    pub fn temporal_constraint_for(&self, agent_id: &str, goal_id: &str) -> Option<crate::motivation::TemporalConstraint> {
        self.agent_goal_temporal_constraints
            .get(&(agent_id.into(), goal_id.into()))
            .copied()
            .or_else(|| self.goal_temporal_constraints.get(goal_id).copied())
    }

    /// Reports a change in a temporal dependency (deadline moved, execution window changed), invalidating
    /// affected plans and waking affected agents for immediate reevaluation (AN-06.T3).
    pub fn report_temporal_change(&mut self, goal_or_agent: &str, new_constraint: crate::motivation::TemporalConstraint) {
        let now = self.tick;
        let is_agent = self.agents.contains_key(goal_or_agent);
        if !is_agent {
            self.goal_temporal_constraints.insert(goal_or_agent.into(), new_constraint);
        } else if let Some(g) = self.agents.get(goal_or_agent).and_then(|a| a.current_goal.clone()) {
            self.agent_goal_temporal_constraints.insert((goal_or_agent.into(), g), new_constraint);
        }
        let affected: Vec<String> = self
            .plans
            .rows()
            .filter(|(aid, p)| aid.as_str() == goal_or_agent || p.goal_id() == goal_or_agent)
            .map(|(aid, _)| aid.clone())
            .collect();
        for aid in affected {
            let goal = self.plans.row(&aid).map(|p| p.goal_id().to_string()).unwrap_or_default();
            if let Some(p) = self.plans.row_mut(&aid) {
                p.invalidate();
            }
            self.wake(&aid);
            if let Some(a) = self.agents.get_mut(&aid) {
                a.next_decision_tick = a.next_decision_tick.min(now);
            }
            self.record_event(&aid, event::TEMPORAL_CHANGED, goal_or_agent, "WINDOW_CHANGED");
            // An intent sent under the old window is obsolete if the new window does not hold it: one no executor has
            // taken is cancelled, with its reservations, and the executor of one under way is asked to stop it; the actor
            // replans (AN-06.T3: "A change in a temporal dependency causes reevaluation").
            let Some(tc) = self.temporal_constraint_for(&aid, &goal) else { continue };
            let obsolete: Vec<String> = self
                .intents
                .values()
                .filter(|i| i.agent_id == aid && !i.status.is_terminal())
                .filter(|i| {
                    let duration = self.actions.iter().find(|a| a.id == i.action_type).map_or(0, |a| a.duration_ticks.max(0));
                    tc.earliest_tick.map_or(false, |e| e > now) || tc.deadline_tick.map_or(false, |d| now > d || i.requested_tick.max(now).saturating_add(duration) > d)
                })
                .map(|i| i.intent_id.clone())
                .collect();
            for intent_id in obsolete {
                self.withdraw_intent(&intent_id, "WINDOW_CHANGED");
            }
        }
    }

    /// Reports an execution delay for an agent, invalidating its active plan and waking it for reevaluation (AN-06.T3).
    pub fn report_action_delay(&mut self, agent_id: &str, _extra_ticks: Tick) {
        let now = self.tick;
        if let Some(p) = self.plans.row_mut(agent_id) {
            p.invalidate();
        }
        self.wake(&agent_id);
        if let Some(a) = self.agents.get_mut(agent_id) {
            a.next_decision_tick = a.next_decision_tick.min(now);
        }
        self.record_event(agent_id, event::TEMPORAL_CHANGED, agent_id, "DELAY_REPORTED");
    }

    /// The world reservations are asked of (NEXUS 13: "Reserve resources at their authoritative owner"): the first
    /// registered provider, in id order, that takes them. `None`: the kernel's own capacities decide.
    fn reservation_world(&self) -> Option<String> {
        self.providers.iter().find(|(id, p)| !self.failed_providers.contains(*id) && p.takes_reservations()).map(|(id, _)| id.clone())
    }

    /// The reservations held on `resource`.
    pub fn reservations_on(&self, resource: &str) -> Vec<&HeldReservation> {
        let mut held: Vec<(&String, &HeldReservation)> = self.active_reservations.each().filter(|(_, _, h)| h.reservation.resource == resource).map(|(_, id, h)| (id, h)).collect();
        held.sort_unstable_by(|a, b| a.0.cmp(b.0));
        held.into_iter().map(|(_, h)| h).collect()
    }

    /// Acquires the reservations `owner_ref` (an intent or a proposal) requires, for `agent`, as one bundle in stable
    /// resource order (spec 11.3; NEXUS 13: "Use stable resource order or an atomic bundle. Include reservation
    /// ID, intent, owner, quantity, expiry, and lease epoch"). With a world that takes reservations registered,
    /// each is asked of that world through the provider contract, and what was granted is given back when a later
    /// one of the bundle is refused. Alone, the kernel's own capacities are checked for the whole bundle before
    /// any is held. Returns the reservation ids, in the order acquired.
    pub(crate) fn acquire_reservations(&mut self, owner_ref: &str, agent: &str, resources: &[String], params: &Value, expiry_tick: Option<Tick>) -> Result<Vec<String>> {
        if self.cfg.deployment_mode == DeploymentMode::Observation {
            return Err(NexusError::new(ErrorCode::NotAuthorised, "observation mode forbids acquiring reservations"));
        }
        let mut resolved: Vec<String> = resources
            .iter()
            .map(|r| {
                let mut key = r.clone();
                if let Some(m) = params.as_map() {
                    for (k, v) in m {
                        if let Some(s) = v.as_str() {
                            key = key.replace(&format!("{{{k}}}"), s);
                        }
                    }
                }
                key
            })
            .collect();
        resolved.sort();
        resolved.dedup();

        let world = self.reservation_world();
        if world.is_none() {
            // Check all capacities before holding any reservation (atomic bundle, spec 11.3).
            for res in &resolved {
                if let Some(&cap) = self.resource_capacities.get(res) {
                    let held = self.reservations_on(res).len();
                    if held >= cap {
                        return Err(NexusError::new(ErrorCode::WorkLimitReached, format!("resource {res} is at capacity {cap}")));
                    }
                }
            }
        }
        let lease_epoch = self.fidelity.leases.current(agent).map_or(1, |l| l.epoch);
        let mut ids: Vec<String> = Vec::with_capacity(resolved.len());
        for res in resolved {
            let rid = format!("{}/res.{}", self.cfg.instance_id, self.next_reservation_seq);
            self.next_reservation_seq += 1;
            let reservation = nexus::Reservation { reservation_id: rid.clone(), intent_id: owner_ref.to_string(), owner: agent.to_string(), resource: res, quantity: 1, expiry_tick, lease_epoch };
            if let Some(pid) = world.as_deref() {
                let granted = match self.ask_provider(pid).and_then(|p| p.acquire_reservation(&reservation)) {
                    Ok(receipt) if !matches!(receipt.status, Status::Rejected | Status::Failed) => Ok(()),
                    Ok(receipt) => Err(NexusError::new(receipt.code.unwrap_or(ErrorCode::InsufficientResource), receipt.message)),
                    Err(e) => Err(e),
                };
                if let Err(e) = granted {
                    // The bundle is all or nothing: what the world granted of it goes back.
                    for id in ids {
                        self.release_reservation(&id);
                    }
                    return Err(e);
                }
            }
            self.active_reservations.insert(rid.clone(), HeldReservation { reservation, provider: world.clone() });
            ids.push(rid);
        }
        Ok(ids)
    }

    /// Gives one reservation back: to the world that granted it, under the lease epoch that acquired it, and out
    /// of the kernel's record.
    fn release_reservation(&mut self, reservation_id: &str) {
        let Some(held) = self.active_reservations.remove(reservation_id) else { return };
        if let Some(pid) = held.provider.as_deref() {
            if let Ok(provider) = self.ask_provider(pid) {
                let _ = provider.release_reservation(reservation_id, held.reservation.lease_epoch);
            }
        }
    }

    /// Releases all reservations held for `owner_ref` (an intent or a proposal).
    pub fn release_reservations_for(&mut self, owner_ref: &str) {
        let mut ids: Vec<String> = self.active_reservations.each().filter(|(_, _, h)| h.reservation.intent_id == owner_ref).map(|(_, id, _)| id.clone()).collect();
        ids.sort_unstable();
        for id in ids {
            self.release_reservation(&id);
        }
    }

    /// Renews an active reservation before it expires (spec §11.3: "Use expiry and renewal to recover abandoned
    /// reservations"; tw 401). Rejects unknown reservations (`UnknownReference`) and non-future or already-expired
    /// ticks (`PreconditionFailed`).
    pub fn renew_reservation(&mut self, reservation_id: &str, new_expiry_tick: Tick) -> Result<()> {
        if new_expiry_tick <= self.tick {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("renewal expiry {new_expiry_tick} must be after current tick {}", self.tick),
            ));
        }
        let (provider_id, owner, lease_epoch, current_expiry) = {
            let held = self
                .active_reservations
                .get(reservation_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown reservation {reservation_id}")))?;
            (
                held.provider.clone(),
                held.reservation.owner.clone(),
                held.reservation.lease_epoch,
                held.reservation.expiry_tick,
            )
        };
        if current_expiry.map_or(false, |exp| exp <= self.tick) {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("reservation {reservation_id} has already expired")));
        }
        if let Some(pid) = provider_id.as_deref() {
            match self.ask_provider(pid).and_then(|p| p.renew_reservation(reservation_id, new_expiry_tick, lease_epoch)) {
                Ok(receipt) if !matches!(receipt.status, Status::Rejected | Status::Failed) => {}
                Ok(receipt) => {
                    return Err(NexusError::new(receipt.code.unwrap_or(ErrorCode::PreconditionFailed), receipt.message));
                }
                Err(e) if e.code == ErrorCode::Unsupported => {}
                Err(e) => return Err(e),
            }
        }
        if let Some(held) = self.active_reservations.get_mut(reservation_id) {
            held.reservation.expiry_tick = Some(new_expiry_tick);
        }
        self.record_event(&owner, event::RESERVATION_RENEWED, reservation_id, "RENEWED");
        Ok(())
    }

    /// Expires overdue reservations at `now` and performs §18 recovery ("Reservation expired | Stop conflicting
    /// execution and reacquire or replan"; spec §11.3, §18; tw 401): releases expired holds, emits
    /// `reservation.expired`, withdraws conflicting open intents, invalidates affected plans, and wakes owners.
    fn sweep_expired_reservations(&mut self, now: Tick) {
        let mut expired: Vec<(String, String, String)> = self
            .active_reservations
            .each()
            .filter(|(_, _, h)| h.reservation.expiry_tick.map_or(false, |exp| exp <= now))
            .map(|(_, rid, h)| (rid.clone(), h.reservation.owner.clone(), h.reservation.intent_id.clone()))
            .collect();
        expired.sort_unstable();
        for (rid, owner, owner_ref) in expired {
            self.release_reservation(&rid);
            self.record_event(&owner, event::RESERVATION_EXPIRED, &rid, "EXPIRED");
            for act in self.activities.values_mut() {
                act.reservation_refs.retain(|r| r != &rid);
            }
            let conflicting: Vec<String> = self
                .intents
                .values()
                .filter(|i| !i.status.is_terminal() && (i.intent_id == owner_ref || i.reservations.contains(&rid)))
                .map(|i| i.intent_id.clone())
                .collect();
            for intent_id in conflicting {
                self.withdraw_intent(&intent_id, "RESERVATION_EXPIRED");
            }
            if let Some(plan) = self.plans.row_mut(&owner) {
                plan.invalidate();
            }
            self.wake(&owner);
            if let Some(agent) = self.agents.get_mut(&owner) {
                agent.next_decision_tick = agent.next_decision_tick.min(now);
            }
        }
    }

    // ---------------------------------------------------------------- Addendum 01: Activities & Routines (A4)

    /// Starts a persistent activity for an actor (A4.2, A4.3). Refuses a duplicate `activity_id` with
    /// `DuplicateConflict` and lifts `next_activity_seq` past any numeric `activity.<n>` suffix so live and restored
    /// counters agree (spec 7.2). With activity definitions loaded (A4.1), the activity must name one, its subject
    /// must be of an archetype the definition permits and hold the capabilities it requires, and an instance that
    /// cites no goal takes up the definition's. The units and scope it was started with are kept: they are the
    /// starter's to say (a routine overrides its definition's through its own terms). An activity commits no world
    /// effect itself (base §11).
    pub fn start_activity(&mut self, mut activity: ActivityInstance) -> Result<String> {
        self.reject_if_not_accepting_work("start_activity")?;
        if self.retired_ids.contains(&activity.subject_id) {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "a retired actor cannot start an activity"));
        }
        if self.activities.contains_key(&activity.activity_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("activity {} already exists", activity.activity_id)));
        }
        if let Some(def) = self.activity_defs.get(&activity.definition_id) {
            let subject = self.agent(&activity.subject_id)?;
            if !def.subject_archetypes.is_empty() && !def.subject_archetypes.contains(&subject.archetype) {
                return Err(NexusError::new(ErrorCode::NotAuthorised, format!("{} is a {} and does not carry out {}", subject.agent_id, subject.archetype, def.id)));
            }
            if let Some(missing) = def.required_capabilities.iter().find(|c| !subject.capabilities.contains(*c)) {
                return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("{} lacks the capability {} that {} requires", subject.agent_id, missing, def.id)));
            }
            if activity.goal_refs.is_empty() {
                activity.goal_refs = def.goals.clone();
            }
        } else if !self.activity_defs.is_empty() {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("{} is not an activity definition of this package", activity.definition_id)));
        }
        if let Some(&cap) = self.scope_capacities.get(&activity.conflict_scope) {
            let active_in_scope = self
                .activities
                .values()
                .filter(|a| a.conflict_scope == activity.conflict_scope && !a.status.is_terminal())
                .count();
            if active_in_scope >= cap {
                return Err(NexusError::new(
                    ErrorCode::WorkLimitReached,
                    format!("conflict scope {} is at capacity {cap}", activity.conflict_scope),
                ));
            }
        }
        if activity.status == ActivityStatus::Proposed {
            activity.transition(ActivityStatus::Active)?;
        }
        if activity.executor_id.is_none() {
            if let Some(lease) = self.fidelity.leases.current(&activity.subject_id) {
                activity.executor_id = Some(lease.holder.clone());
                activity.execution_epoch = Some(lease.epoch);
            }
        }
        let id = activity.activity_id.clone();
        if let Some(n) = id.strip_prefix("activity.").and_then(|s| s.parse::<u64>().ok()) {
            self.next_activity_seq = self.next_activity_seq.max(n.saturating_add(1));
        }
        self.record_event(&activity.subject_id, event::ACTIVITY_STARTED, &id, "START");
        self.activities.insert(id.clone(), activity);
        Ok(id)
    }

    /// Interrupts any active interruptible activity for `subject_id` in `conflict_scope` so urgent work can run (A4.5,
    /// AN-V024): the activity is suspending; an intent of it that no executor has taken yet is cancelled (its
    /// reservations released, `intent.cancelled` with reason `SUSPENDED`), and the executor of one already under way is
    /// asked to stop it (`take_cancellations`) and its outcome is waited for (A4.3: "A suspension or abandonment must
    /// not imply that outstanding effects did not occur"). An action under way that may not be interrupted (its
    /// definition's `interruptible: false`) is not asked to stop: it runs to its outcome, which counts, and the activity
    /// waits for it (spec 9.2: "A critical interruption must cancel or suspend only actions that permit interruption";
    /// A4.5 step 1: "Check the interruption policy and the active action's safe boundary"); `interruption.deferred`
    /// (`UNINTERRUPTIBLE`) names it. One no executor has taken has not begun, and is withdrawn as any other. With nothing
    /// outstanding the activity is suspended at once; otherwise when the last outcome comes. Confirmed progress is
    /// kept, so resuming never repeats committed work. Every activity is checked before any is changed.
    pub fn interrupt_for_urgent(&mut self, subject_id: &str, conflict_scope: &str, cause: &str) -> Result<Vec<String>> {
        let ids: Vec<String> = self.activities.values().filter(|a| a.subject_id == subject_id && a.conflict_scope == conflict_scope && a.status == ActivityStatus::Active).map(|a| a.activity_id.clone()).collect();
        if let Some(id) = ids.iter().find(|id| !self.activities[*id].interruptible) {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("activity {id} is uninterruptible")));
        }
        for id in &ids {
            let act = self.activities.get_mut(id).expect("listed above");
            act.transition(ActivityStatus::Suspending)?;
            act.interruption_cause = Some(cause.into());
            for intent_id in act.active_intent_ids.clone() {
                if self.runs_to_outcome(&intent_id) {
                    self.record_event(subject_id, event::INTERRUPTION_DEFERRED, &intent_id, "UNINTERRUPTIBLE");
                    continue;
                }
                self.withdraw_intent(&intent_id, "SUSPENDED");
            }
            let act = self.activities.get_mut(id).expect("listed above");
            if act.status == ActivityStatus::Suspending && act.active_intent_ids.is_empty() {
                act.transition(ActivityStatus::Suspended)?;
                self.record_event(subject_id, event::ACTIVITY_SUSPENDED, id, cause);
            }
        }
        Ok(ids)
    }

    /// Whether `intent_id` is an action under way (an executor has taken it, and it has no outcome yet) whose definition,
    /// in its actor's profile, may not be interrupted (spec 9.2, 10.1).
    fn runs_to_outcome(&self, intent_id: &str) -> bool {
        let Some(intent) = self.intents.get(intent_id) else { return false };
        if intent.status == IntentStatus::Dispatched || intent.status.is_terminal() {
            return false;
        }
        self.profile_for(&intent.agent_id).1.iter().find(|a| a.id == intent.action_type).map_or(false, |a| !a.interruptible)
    }

    /// Resumes a suspended activity from its preserved `confirmed_units` (A4.5, AN-V024).
    pub fn resume_activity(&mut self, activity_id: &str) -> Result<()> {
        let act = self
            .activities
            .get_mut(activity_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown activity {activity_id}")))?;
        // Revalidated before it resumes (A4.5 step 6): its subject must still be one that may carry it out.
        if act.status != ActivityStatus::Suspended {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("activity {activity_id} is {} and resumes only when suspended", act.status.as_str())));
        }
        let (subj, def_id) = (act.subject_id.clone(), act.definition_id.clone());
        if let Some(def) = self.activity_defs.get(&def_id) {
            let subject = self.agent(&subj)?;
            if let Some(missing) = def.required_capabilities.iter().find(|c| !subject.capabilities.contains(*c)) {
                return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("{subj} no longer holds the capability {missing} that {def_id} requires")));
            }
        }
        let now = self.tick;
        let act = self.activities.get_mut(activity_id).expect("found above");
        act.transition(ActivityStatus::Active)?;
        act.interruption_cause = None;
        // The actor takes the work up again at its next decision, from the plan step after the last committed one.
        self.wake(&subj);
        if let Some(a) = self.agents.get_mut(&subj) {
            a.next_decision_tick = a.next_decision_tick.min(now);
        }
        self.record_event(&subj, event::ACTIVITY_RESUMED, activity_id, "RESUME");
        Ok(())
    }

    pub fn register_routine(&mut self, routine: RoutineDef) -> Result<()> {
        if self.routines.contains_key(&routine.routine_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("routine {} already exists", routine.routine_id)));
        }
        self.routines.insert(routine.routine_id.clone(), routine);
        Ok(())
    }

    fn process_due_routines(&mut self, now: Tick) -> Result<()> {
        let rids: Vec<String> = self.routines.keys().cloned().collect();
        for rid in rids {
            let due = self.routines[&rid].next_due_tick <= now;
            if !due {
                continue;
            }
            let (subj, def_id, req_units, scope, max_ov, interval, rec_idx, goal_refs) = {
                let r = &self.routines[&rid];
                (r.subject_id.clone(), r.activity_def_id.clone(), r.required_units, r.conflict_scope.clone(), r.max_overlap, r.interval_ticks, r.recurrence_index, r.goal_refs.clone())
            };
            if self.retired_ids.contains(&subj) {
                continue;
            }
            let occ_key = format!("{rid}:{rec_idx}");
            if self.routines[&rid].created_keys.contains(&occ_key) {
                continue;
            }
            let active_overlap = self
                .activities
                .values()
                .filter(|a| a.subject_id == subj && a.definition_id == def_id && !a.status.is_terminal())
                .count();
            // The conflict scope's capacity binds a routine's occurrence as it binds a started activity (AN-06.T3).
            let scope_full = self.scope_capacities.get(&scope).map_or(false, |cap| self.activities.values().filter(|a| a.conflict_scope == scope && !a.status.is_terminal()).count() >= *cap);
            if scope_full {
                self.record_event(&subj, event::ROUTINE_OCCURRENCE_CREATED, &occ_key, "SCOPE_FULL");
            }
            if active_overlap < max_ov && !scope_full {
                let aid = format!("activity.{}", self.next_activity_seq);
                self.next_activity_seq += 1;
                let mut act = ActivityInstance::new(&aid, &def_id, &subj, req_units, now);
                act.conflict_scope = scope;
                act.goal_refs = goal_refs;
                if let Some(def) = self.activity_defs.get(&def_id) {
                    act.interruptible = def.interruptible;
                }
                act.transition(ActivityStatus::Active)?;
                if let Some(lease) = self.fidelity.leases.current(&subj) {
                    act.executor_id = Some(lease.holder.clone());
                    act.execution_epoch = Some(lease.epoch);
                }
                self.activities.insert(aid.clone(), act);
                self.record_event(&subj, event::ROUTINE_OCCURRENCE_CREATED, &occ_key, "DUE");
            }
            let r = self.routines.get_mut(&rid).unwrap();
            r.created_keys.insert(occ_key);
            r.recurrence_index += 1;
            r.next_due_tick = now + interval;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- Addendum 01: Collective Agency & Delegation Safety (A5, AN-V030, AN-V031)

    pub fn register_collective(&mut self, collective: CollectiveAgent) -> Result<()> {
        if self.collectives.contains_key(&collective.subject_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("collective {} already registered", collective.subject_id)));
        }
        if collective.autonomous {
            self.wake(&collective.subject_id);
            let store = self.new_store();
            self.beliefs.get_or_insert_with(collective.subject_id.clone(), || store);
        }
        self.collectives.insert(collective.subject_id.clone(), collective);
        Ok(())
    }

    /// Returns true when `issuer_id` holds explicit domain authority to issue a compulsory assignment to
    /// `recipient_id` under `scope` (addendum A5.2: "A compulsory assignment requires explicit domain authority").
    /// Ordinary delegation scopes do not satisfy this check. When a world owns `capabilities`, it requires an
    /// explicit `compulsory:<scope>` or `compulsory:*` grant from the world (or declared `compulsory_scopes` for a
    /// registered group whose membership the world holds for the recipient); otherwise declared `compulsory_scopes`.
    pub fn has_compulsory_authority(&self, issuer_id: &str, recipient_id: &str, scope: &str) -> bool {
        let Some(issuer) = self.collectives.get(issuer_id) else {
            return false;
        };
        let world_authority = self
            .providers
            .values()
            .any(|p| p.describe().authority_scopes.iter().any(|s| s == nexus::ownership::family::CAPABILITIES))
            || self.contract_world_owns(nexus::ownership::family::CAPABILITIES);
        let declared = issuer.compulsory_scopes.contains(scope) || issuer.compulsory_scopes.contains("*");
        if world_authority {
            let compulsory_cap = format!("compulsory:{scope}");
            issuer.granted_scopes.contains(&compulsory_cap)
                || issuer.granted_scopes.contains("compulsory:*")
                || (declared && self.agents.get(recipient_id).map_or(false, |a| a.memberships.contains(scope)))
        } else {
            declared
        }
    }

    /// Proposes an assignment from `issuer_id` to `recipient_id`.
    /// Rejects duplicate `assignment_id` (`DuplicateConflict`), unauthorized issuers, compulsory assignments lacking
    /// explicit compulsory domain authority (`NotAuthorised`), expired deadlines at or before the current tick
    /// (`PreconditionFailed`), and cyclic delegation chains (spec 7.2, A5.1-A5.2, AN-V031, BA-CAR-002 AN-R01.T2):
    /// the issuer must be a registered collective whose authority covers the scope (when a world owns capabilities,
    /// the world's grants or the group the world holds the recipient a member of; else its registration's), the
    /// recipient one of its members, the chain it extends no longer than `max_delegation_depth`, and the issuer's
    /// open assignments fewer than `max_delegation_fanout`. A numeric `assignment.<n>` id advances
    /// `next_assignment_seq` past `n` so live and restored counters agree (spec 7.2).
    pub fn propose_assignment(&mut self, assignment: AssignmentRecord) -> Result<String> {
        self.reject_if_not_accepting_work("propose_assignment")?;
        if self.assignments.contains_key(&assignment.assignment_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("assignment {} already exists", assignment.assignment_id)));
        }
        let issuer = self
            .collectives
            .get(&assignment.issuer_id)
            .ok_or_else(|| NexusError::new(ErrorCode::NotAuthorised, format!("issuer {} is not an authorized collective", assignment.issuer_id)))?;
        // Who validates the issuer's rights (A5.2): a world that owns capabilities, by what it granted the collective;
        // with none, the registration the host made.
        // A collective formed over a group delegates within that group: the registered group is the authority there
        // (A5.2: "The registered group or world authority"), and the world says who belongs to it, so a recipient the
        // world holds as the group's member (its projected memberships) may be assigned under the group's scope.
        let world_authority = self.providers.values().any(|p| p.describe().authority_scopes.iter().any(|s| s == nexus::ownership::family::CAPABILITIES)) || self.contract_world_owns(nexus::ownership::family::CAPABILITIES);
        let declared = issuer.delegated_scopes.contains(&assignment.scope) || issuer.delegated_scopes.contains("*");
        let authorised = if world_authority {
            issuer.granted_scopes.contains(&assignment.scope) || issuer.granted_scopes.contains("*") || (declared && self.agents.get(&assignment.recipient_id).map_or(false, |a| a.memberships.contains(&assignment.scope)))
        } else {
            declared
        };
        if !authorised {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("collective {} lacks delegation authority for scope {}", assignment.issuer_id, assignment.scope),
            ));
        }
        if assignment.compulsory && !self.has_compulsory_authority(&assignment.issuer_id, &assignment.recipient_id, &assignment.scope) {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("collective {} lacks explicit compulsory domain authority for scope {}", assignment.issuer_id, assignment.scope),
            ));
        }
        if assignment.issuer_id == assignment.recipient_id {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "self-delegation cycle rejected"));
        }
        if !self.collectives[&assignment.issuer_id].members.contains(&assignment.recipient_id) {
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("{} is not a member of {}", assignment.recipient_id, assignment.issuer_id)));
        }
        if let Some(deadline) = assignment.deadline_tick {
            if deadline <= self.tick {
                self.record_event(&assignment.issuer_id, event::ASSIGNMENT_REJECTED, &assignment.assignment_id, "DEADLINE");
                return Err(NexusError::new(
                    ErrorCode::PreconditionFailed,
                    format!("assignment {} deadline {} is at or before current tick {}", assignment.assignment_id, deadline, self.tick),
                ));
            }
        }
        // A recipient answers an assignment for itself (A5.2): one at the aggregate profile decides only as its cohort
        // (spec 12.1), so it is not offered work until it is individual again.
        if !self.decides_individually(&assignment.recipient_id) {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("{} is aggregate: it decides as its cohort, not for itself", assignment.recipient_id)));
        }
        let open = self.assignments.values().filter(|a| a.issuer_id == assignment.issuer_id && !a.status.is_terminal()).count();
        if open >= self.cfg.max_delegation_fanout {
            return Err(NexusError::new(ErrorCode::WorkLimitReached, format!("collective {} has {open} assignments open, the limit", assignment.issuer_id)));
        }
        // The issuer's depth: the longest active chain of assignments that reaches it from above.
        let depth = {
            let mut depth = 0usize;
            let mut level: BTreeSet<String> = BTreeSet::from([assignment.issuer_id.clone()]);
            let mut seen = level.clone();
            while !level.is_empty() && depth <= self.cfg.max_delegation_depth {
                let above: BTreeSet<String> = self.assignments.values().filter(|a| !a.status.is_terminal() && level.contains(&a.recipient_id)).map(|a| a.issuer_id.clone()).filter(|i| seen.insert(i.clone())).collect();
                if above.is_empty() {
                    break;
                }
                depth += 1;
                level = above;
            }
            depth
        };
        if depth + 1 > self.cfg.max_delegation_depth {
            return Err(NexusError::new(ErrorCode::WorkLimitReached, format!("a delegation chain of {} exceeds the limit of {}", depth + 1, self.cfg.max_delegation_depth)));
        }
        // Check for cycles in active delegation chain: does recipient already transitively delegate to issuer?
        let mut frontier = vec![assignment.recipient_id.clone()];
        let mut visited: BTreeSet<String> = BTreeSet::new();
        while let Some(cur) = frontier.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            for a in self.assignments.values() {
                if !a.status.is_terminal() && a.issuer_id == cur {
                    if a.recipient_id == assignment.issuer_id {
                        return Err(NexusError::new(ErrorCode::InvalidSchema, "cyclic delegation chain rejected"));
                    }
                    frontier.push(a.recipient_id.clone());
                }
            }
        }
        let id = assignment.assignment_id.clone();
        if let Some(n) = id.strip_prefix("assignment.").and_then(|s| s.parse::<u64>().ok()) {
            self.next_assignment_seq = self.next_assignment_seq.max(n.saturating_add(1));
        }
        self.record_event(&assignment.recipient_id, &assignment_event(AssignmentStatus::Proposed), &id, &assignment.issuer_id);
        self.assignments.insert(id.clone(), assignment);
        Ok(id)
    }

    pub fn update_assignment_status(&mut self, assignment_id: &str, next: AssignmentStatus) -> Result<()> {
        self.set_assignment_status(assignment_id, next, "TRANSITION")
    }

    /// Moves an assignment to `next` when the schema permits the transition, and logs it with why (A5.2: "Use an
    /// operation receipt for the acceptance and terminal disposition"): the event names the recipient, the
    /// assignment and the reason.
    fn set_assignment_status(&mut self, assignment_id: &str, next: AssignmentStatus, reason: &str) -> Result<()> {
        let a = self
            .assignments
            .get_mut(assignment_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown assignment {assignment_id}")))?;
        a.transition(next)?;
        let subj = a.recipient_id.clone();
        self.record_event(&subj, &assignment_event(next), assignment_id, reason);
        Ok(())
    }

    /// The recipient's own answer to an assignment proposed to it (A5.2: "The recipient must accept or decline
    /// according to the applicable policy"), and why. A compulsory assignment backed by explicit domain authority
    /// is accepted and nobody is asked (A5.2: "A compulsory assignment requires explicit domain authority").
    /// Otherwise the reference rule is the recipient's own priorities: it declines when the goal it would choose
    /// now, on its own beliefs, is of a higher priority class than the assignment. A decision point stands in
    /// front of the rule (D1) and is put the assignment with the two answers, the rule's first.
    pub(crate) fn decide_assignment(&mut self, assignment: &AssignmentRecord) -> (bool, &'static str) {
        if assignment.compulsory && self.has_compulsory_authority(&assignment.issuer_id, &assignment.recipient_id, &assignment.scope) {
            return (true, "COMPULSORY");
        }
        let now = self.tick;
        let member = assignment.recipient_id.as_str();
        // A member held by a goal that may not be interrupted declines what it may decline, whatever the order's
        // priority (spec 9.2; ORACLE 13: "An emergency priority shall not override an uninterruptible transaction").
        let (own, held) = {
            let (mut goals, _) = self.profile_for(member);
            if let Some(a) = self.agents.get(member) {
                goals.retain(|g| !a.ended_goals.contains(&g.id));
            }
            self.wake(member);
            let empty = &self.no_beliefs;
            let bs = self.beliefs.get(member).unwrap_or(empty);
            let own = self.agents.get(member).and_then(|a| select_goal(a, bs, &goals, now, self.cfg.goal_hysteresis).map(|g| g.priority_class)).unwrap_or(i64::MIN);
            (own, self.agents.get(member).map_or(false, |a| held_goal(a, bs, &goals).is_some()))
        };
        let accepts = !held && own <= assignment.priority_class;
        let Some(point) = self.decision_point.as_mut() else {
            return if accepts {
                (true, "ACCEPTED")
            } else if held {
                (false, "UNINTERRUPTIBLE")
            } else {
                (false, "HIGHER_PRIORITY")
            };
        };
        use crate::decision::{ASSIGNMENT_ACCEPT, ASSIGNMENT_DECLINE};
        let candidates: Vec<String> = if accepts { vec![ASSIGNMENT_ACCEPT.into(), ASSIGNMENT_DECLINE.into()] } else { vec![ASSIGNMENT_DECLINE.into(), ASSIGNMENT_ACCEPT.into()] };
        let request = crate::decision::DecisionRequest::Assignment { agent_id: member.to_string(), tick: now, assignment: crate::life::assignment_value(assignment, None), candidates };
        match point.decide(&request) {
            crate::decision::DecisionAnswer::Choose(i) => match &request {
                crate::decision::DecisionRequest::Assignment { candidates, .. } => (candidates.get(i).map_or(false, |c| c == ASSIGNMENT_ACCEPT), "HOST"),
                _ => (false, "HOST"),
            },
            crate::decision::DecisionAnswer::Decline => (false, "HOST_DECLINED"),
        }
    }

    /// Recipient accepts or declines a proposed assignment (A5.2). On decline, triggers the issuing collective's
    /// configured failure policy (`Replan`, `Reassign`, `Escalate`, `Abort`). Refuses acceptance when the assignment's
    /// deadline has already passed (`PreconditionFailed`), expiring it with reason `DEADLINE`.
    pub fn respond_assignment(&mut self, assignment_id: &str, accept: bool, reason: &str) -> Result<()> {
        let (issuer_id, recipient_id, deadline, status) = {
            let a = self
                .assignments
                .get(assignment_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown assignment {assignment_id}")))?;
            (a.issuer_id.clone(), a.recipient_id.clone(), a.deadline_tick, a.status)
        };
        if accept {
            if !status.is_terminal() && deadline.map_or(false, |d| self.tick >= d) {
                let _ = self.set_assignment_status(assignment_id, AssignmentStatus::Expired, "DEADLINE");
                return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("assignment {assignment_id} expired at tick {}", deadline.unwrap())));
            }
            self.set_assignment_status(assignment_id, AssignmentStatus::Accepted, reason)?;
            self.set_assignment_status(assignment_id, AssignmentStatus::Active, reason)?;
            if let Some(col) = self.collectives.get_mut(&issuer_id) {
                if let Some(task) = col.shared_plan.iter_mut().find(|t| t.assignment_id.as_deref() == Some(assignment_id)) {
                    task.status = AssignmentStatus::Active;
                }
            }
            // Work taken on is a decision event for the recipient (spec 13): its next turn is not put off.
            let now = self.tick;
            self.wake(&recipient_id);
            if let Some(a) = self.agents.get_mut(&recipient_id) {
                a.next_decision_tick = a.next_decision_tick.min(now);
            }
        } else {
            self.set_assignment_status(assignment_id, AssignmentStatus::Declined, reason)?;
            self.on_collective_task_failed(&issuer_id, assignment_id, &recipient_id, AssignmentStatus::Declined, reason);
        }
        Ok(())
    }

    /// Reports a terminal outcome (`Fulfilled` or `Failed`) for an active assignment (A5.2, A5.3).
    /// On failure, triggers the issuing collective's configured failure policy.
    pub fn report_assignment_outcome(&mut self, assignment_id: &str, fulfilled: bool, reason: &str) -> Result<()> {
        let (issuer_id, recipient_id) = {
            let a = self
                .assignments
                .get(assignment_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown assignment {assignment_id}")))?;
            (a.issuer_id.clone(), a.recipient_id.clone())
        };
        let next = if fulfilled { AssignmentStatus::Fulfilled } else { AssignmentStatus::Failed };
        self.set_assignment_status(assignment_id, next, reason)?;
        if fulfilled {
            // The step is done in the shared plan's progress record and in the collective's plan, which is complete
            // when its last step is (the collective then decides again, as an agent whose plan is complete does).
            let mut done = false;
            if let Some(col) = self.collectives.get_mut(&issuer_id) {
                if let Some(task) = col.shared_plan.iter_mut().find(|t| t.assignment_id.as_deref() == Some(assignment_id)) {
                    task.status = AssignmentStatus::Fulfilled;
                    done = true;
                }
            }
            if done {
                if let Some(plan) = self.plans.row_mut(&issuer_id) {
                    plan.advance();
                }
            }
        } else {
            self.on_collective_task_failed(&issuer_id, assignment_id, &recipient_id, AssignmentStatus::Failed, reason);
        }
        Ok(())
    }

    fn on_collective_task_failed(
        &mut self,
        issuer_id: &str,
        assignment_id: &str,
        recipient_id: &str,
        status: AssignmentStatus,
        reason: &str,
    ) {
        use crate::agency::CollectiveFailurePolicy;
        let now = self.tick;
        let Some((policy, lease_ticks, action_step, leader_id, has_other_candidate)) = self.collectives.get_mut(issuer_id).and_then(|col| {
            let task = col.shared_plan.iter_mut().find(|t| t.assignment_id.as_deref() == Some(assignment_id))?;
            task.declined_by.insert(recipient_id.to_string());
            let action_step = task.action_step.clone();
            let declined = task.declined_by.clone();
            let has_other = col.members.iter().any(|m| !declined.contains(m));
            Some((col.failure_policy, col.lease_ticks.max(1), action_step, col.leader_id.clone(), has_other))
        }) else {
            return;
        };

        let effective = match policy {
            CollectiveFailurePolicy::Reassign if has_other_candidate => CollectiveFailurePolicy::Reassign,
            CollectiveFailurePolicy::Reassign => CollectiveFailurePolicy::Replan,
            other => other,
        };

        match effective {
            CollectiveFailurePolicy::Reassign => {
                if let Some(col) = self.collectives.get_mut(issuer_id) {
                    if let Some(task) = col.shared_plan.iter_mut().find(|t| t.assignment_id.as_deref() == Some(assignment_id)) {
                        task.assignee = None;
                        task.assignment_id = None;
                        task.status = AssignmentStatus::Proposed;
                        task.intent_id = None;
                    }
                }
            }
            CollectiveFailurePolicy::Replan => {
                self.failure_cooldowns.insert((issuer_id.to_string(), action_step.clone()), now + lease_ticks);
                self.record_event(issuer_id, event::ACTION_COOLDOWN, &action_step, reason);
                if let Some(plan) = self.plans.row_mut(issuer_id) {
                    plan.invalidate();
                }
                if let Some(col) = self.collectives.get_mut(issuer_id) {
                    col.shared_plan.clear();
                    col.shared_plan_steps.clear();
                }
            }
            CollectiveFailurePolicy::Escalate => {
                if let Some(col) = self.collectives.get_mut(issuer_id) {
                    if let Some(task) = col.shared_plan.iter_mut().find(|t| t.assignment_id.as_deref() == Some(assignment_id)) {
                        task.status = AssignmentStatus::Suspended;
                    }
                }
                self.record_event(issuer_id, event::COLLECTIVE_ESCALATED, assignment_id, reason);
                if let Some(leader) = leader_id.filter(|l| self.agents.contains_key(l)) {
                    self.carry_observation(Observation {
                        recipient: leader,
                        subject: issuer_id.to_string(),
                        predicate: crate::vocabulary::collective::ASSIGNMENT_ESCALATED.into(),
                        value: status.as_str().into(),
                        tick: now,
                        source: format!("assignment:{assignment_id}"),
                        confidence: 1000,
                        expiry_tick: None,
                        evidence: Value::map([("assignment", assignment_id.into()), ("reason", reason.into())]),
                    });
                }
            }
            CollectiveFailurePolicy::Abort => {
                // The collective gives the goal up. It leaves it alone for one lease, as a collective leaves a
                // target that just went wrong (`collective_cooldowns`): without that it would take the same goal
                // up on the next tick and the response would be no response.
                let mut given_up = None;
                if let Some(col) = self.collectives.get_mut(issuer_id) {
                    given_up = col.active_goal.take();
                    col.shared_plan.clear();
                    col.shared_plan_steps.clear();
                    col.revision += 1;
                }
                if let Some(goal) = given_up {
                    self.collective_cooldowns.insert((issuer_id.to_string(), goal), now + lease_ticks);
                }
                self.plans.remove(issuer_id);
            }
        }
    }

    /// Autonomous decision lifecycle for registered collectives with `autonomous == true` (addendum A5.1-A5.3).
    /// Selects a collective goal from permitted observations, produces a shared plan without a domain-specific
    /// controller, and issues authorized assignments to eligible members.
    pub(crate) fn run_autonomous_collectives(&mut self) {
        let now = self.tick;
        let ids: Vec<String> = self
            .collectives
            .iter()
            .filter(|(_, c)| c.autonomous)
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        for cid in ids {
            // Expire overdue assignments issued by this collective.
            let overdue: Vec<(String, String)> = self
                .assignments
                .values()
                .filter(|a| a.issuer_id == cid && !a.status.is_terminal() && a.deadline_tick.map_or(false, |d| now >= d))
                .map(|a| (a.assignment_id.clone(), a.recipient_id.clone()))
                .collect();
            for (aid, recipient) in overdue {
                if self.set_assignment_status(&aid, AssignmentStatus::Expired, "DEADLINE").is_ok() {
                    self.on_collective_task_failed(&cid, &aid, &recipient, AssignmentStatus::Expired, "DEADLINE");
                }
            }

            let Some(col) = self.collectives.get(&cid).cloned() else { continue };

            // The collective decides on what it was told itself (A5.1: "shared observations ... Do not infer that
            // membership grants access to private beliefs"): a member's beliefs, its leader's included, reach it only as
            // observations addressed to it (A5.3: "permitted reports"). Before, the leader's whole store was read.
            let bs = self.beliefs.get(&cid).cloned().unwrap_or_default();

            // Build synthetic subject record with union of active members' capabilities for planning.
            let mut synth = AgentRecord::new(&cid, "collective");
            synth.current_goal = col.active_goal.clone();
            synth.failed_goal = col.failed_goal.clone();
            for m in &col.members {
                if let Some(a) = self.agents.get(m).filter(|a| a.lifecycle == AgentLifecycle::Active) {
                    for cap in &a.capabilities {
                        synth.capabilities.insert(cap.clone());
                    }
                }
            }

            // The goals and actions are the collective's own profile's, as an actor's are (A5: "the same lifecycle,
            // observation, decision, intent, and outcome interfaces as an individual agent"), narrowed to its declared
            // collective goals.
            let (profile_goals, actions) = self.profile_for(&cid);
            let goals: Vec<GoalDef> = if col.collective_goals.is_empty() { profile_goals } else { profile_goals.into_iter().filter(|g| col.collective_goals.contains(&g.id)).collect() };
            // A goal the collective gave up (the `Abort` response) is not its candidate until its lease has run.
            let goals: Vec<GoalDef> = goals.into_iter().filter(|g| self.collective_cooldowns.get(&(cid.clone(), g.id.clone())).map_or(true, |until| now >= *until)).collect();
            if goals.is_empty() {
                continue;
            }
            let profile = match self.decision_profile_for(&cid) {
                Ok(p) => p,
                Err(_) => {
                    self.record_event(&cid, event::GOAL_REJECTED, "", "AMBIGUOUS_PROFILE");
                    continue;
                }
            };
            if let Some(profile) = profile.as_ref() {
                if !self.check_profile_providers(&cid, profile) {
                    continue;
                }
            }

            // The goal stage, by the collective's decision profile's provider or the kernel's own, then the decision
            // point in front of it, exactly as for an actor (addendum A6.2; D1).
            let (goal_provider, goal_budget) = profile.as_ref().and_then(|p| p.goal.as_ref()).map_or((REFERENCE_PROVIDER, u64::MAX), |s| (s.provider.as_str(), s.budget));
            let goal_provider = goal_provider.to_string();
            let breakdowns: Vec<UtilityBreakdown> = goals.iter().map(|g| g.breakdown(&synth, &bs)).collect();
            let reference = select_goal(&synth, &bs, &goals, now, self.cfg.goal_hysteresis).cloned();
            // A goal that may not be interrupted holds the collective as it holds an actor (spec 9.2; A5: "the same ...
            // decision ... interfaces as an individual agent"): no stage is put the choice of another.
            let held = held_goal(&synth, &bs, &goals).cloned();
            if let Some(goal) = &held {
                if let Some(instead) = select_goal_by_score(&synth, &bs, &goals, now, self.cfg.goal_hysteresis).filter(|g| g.id != goal.id) {
                    let instead = instead.id.clone();
                    self.record_event(&cid, event::GOAL_HELD, &goal.id, "UNINTERRUPTIBLE");
                    self.detail_last_event(Value::map([("instead_of", instead.as_str().into())]));
                }
            }
            let request = crate::decision::GoalRequest {
                agent_id: cid.clone(),
                tick: now,
                budget: goal_budget,
                current_goal: col.active_goal.clone(),
                candidates: goal_candidates(&goals, &breakdowns, reference.as_ref(), &bs),
                relationships: bs.relationships.clone(),
                beliefs: bs.clone(),
            };
            let first: Option<GoalDef> = if held.is_some() { None } else { match self.goal_stage(profile.as_ref(), &request) {
                Ok(GoalResult::Selected(id)) => {
                    let found = goals.iter().find(|g| g.id == id).cloned();
                    if found.is_none() {
                        self.reject_goal(&cid, profile.as_ref(), "INVALID_RESULT");
                    }
                    found
                }
                Ok(GoalResult::None) => {
                    if goal_provider != REFERENCE_PROVIDER {
                        self.reject_goal(&cid, profile.as_ref(), "NO_GOAL");
                    }
                    None
                }
                Ok(GoalResult::BudgetExhausted) => {
                    self.reject_goal(&cid, profile.as_ref(), "BUDGET_EXHAUSTED");
                    None
                }
                Err(e) => {
                    let reason = if crate::decision::is_replay_mismatch(&e) { "REPLAY_MISMATCH" } else { "PROVIDER_FAILED" };
                    self.reject_goal(&cid, profile.as_ref(), reason);
                    None
                }
            } };
            let mut goal_reason = if goal_provider == REFERENCE_PROVIDER { "UTILITY" } else { "PROVIDER" };
            let chosen = match (first, self.decision_point.as_mut()) {
                _ if held.is_some() => held.clone(),
                (None, _) => None,
                (Some(g), None) => Some(g),
                (Some(g), Some(point)) => {
                    goal_reason = "HOST";
                    let point_request = crate::decision::DecisionRequest::SelectGoal {
                        agent_id: cid.clone(),
                        tick: now,
                        current_goal: col.active_goal.clone(),
                        candidates: goal_candidates(&goals, &breakdowns, Some(&g), &bs),
                        relationships: bs.relationships.clone(),
                    };
                    match point.decide(&point_request) {
                        crate::decision::DecisionAnswer::Choose(i) => match &point_request {
                            crate::decision::DecisionRequest::SelectGoal { candidates, .. } => candidates.get(i).and_then(|c| goals.iter().find(|g| g.id == c.goal_id).cloned()),
                            _ => None,
                        },
                        crate::decision::DecisionAnswer::Decline => None,
                    }
                }
            };
            let Some(goal) = chosen else {
                if goal_reason == "HOST" {
                    self.record_event(&cid, event::GOAL_SELECTED, "", "HOST_DECLINED");
                }
                continue;
            };

            if col.active_goal.as_deref() != Some(goal.id.as_str()) {
                if let Some(c) = self.collectives.get_mut(&cid) {
                    c.active_goal = Some(goal.id.clone());
                    c.failed_goal = None;
                    c.revision += 1;
                }
                let named = profile.as_ref().map(|_| goal_provider.as_str());
                self.record_stage_event(&cid, event::GOAL_SELECTED, &goal.id, goal_reason, named, None);
                let mut causes = Vec::new();
                if let Some(b) = breakdowns.iter().find(|b| b.goal_id == goal.id) {
                    collect_cited_belief_events(&b.beliefs, &mut causes);
                }
                collect_belief_key_events(&bs, goal.eligibility.keys().map(|k| k.as_str()), &mut causes);
                self.attach_causes_to_last_event(causes);
            }

            let needs_plan = self.plans.row(&cid).map_or(true, |p| !p.valid() || p.goal_id() != goal.id || p.is_complete())
                || self.collectives[&cid].shared_plan.is_empty();
            if needs_plan && !actions.is_empty() {
                let cooling: BTreeSet<String> = self
                    .failure_cooldowns
                    .of(&cid)
                    .filter(|(_, until)| **until > now)
                    .map(|(s, _)| s.clone())
                    .collect();
                // The plan stage, by the collective's profile's provider or the kernel's own search; another provider's
                // plan is checked as an actor's is (A6.3) before it becomes the shared plan.
                let (plan_provider, plan_budget) = profile.as_ref().and_then(|p| p.plan.as_ref()).map_or((REFERENCE_PROVIDER, self.cfg.max_planning_expansions), |s| (s.provider.as_str(), s.budget));
                let plan_provider = plan_provider.to_string();
                let named = profile.as_ref().map(|_| plan_provider.as_str());
                let request = crate::decision::PlanRequest {
                    agent_id: cid.clone(),
                    tick: now,
                    budget: plan_budget,
                    agent: synth.clone().into(),
                    beliefs: bs.clone(),
                    goal: goal.clone(),
                    actions: actions.clone().into(),
                    excluded: cooling,
                    temporal: self.temporal_constraint_for(&cid, &goal.id),
                };
                let planned = match self.plan_stage(profile.as_ref(), &request) {
                    Ok((outcome, PlanInput::Stale)) => {
                        self.record_stage_event(&cid, event::PLAN_REJECTED, &goal.id, "STALE_REVISION", named.as_deref(), outcome.work);
                        None
                    }
                    Ok((outcome, _)) => match outcome.result {
                        Ok(plan) => {
                            let invalid = if plan_provider == REFERENCE_PROVIDER {
                                None
                            } else if outcome.work.map_or(false, |w| w > plan_budget) {
                                Some("BUDGET_EXCEEDED")
                            } else {
                                crate::motivation::check_plan(&synth, &bs, &goal, &actions, &request.excluded, &plan.steps).err()
                            };
                            // The collective's goal under a window or deadline: a shared plan that cannot meet it is
                            // rejected as an actor's is (AN-06.T1).
                            let invalid = invalid.or_else(|| request.temporal.filter(|tc| !tc.feasible(now, crate::motivation::plan_duration(&plan.steps, &actions))).map(|_| "DEADLINE_EXCEEDED"));
                            match invalid {
                                None => Some(plan),
                                Some(reason) => {
                                    self.record_stage_event(&cid, event::PLAN_REJECTED, &goal.id, reason, named.as_deref(), outcome.work);
                                    self.note_goal_failure(&cid, &goal, Some(reason));
                                    None
                                }
                            }
                        }
                        Err(o) => {
                            let verdict = crate::motivation::PlanVerdict::of(&Ok(Err(o)));
                            let reason = if request.temporal.is_some() && verdict == crate::motivation::PlanVerdict::ProvenInfeasible { "INFEASIBLE_TEMPORAL" } else { verdict.reason_code() };
                            self.record_stage_event(&cid, event::PLAN_REJECTED, &goal.id, reason, named.as_deref(), outcome.work);
                            self.note_goal_failure(&cid, &goal, Some(reason));
                            None
                        }
                    },
                    Err(e) => {
                        let reason = if crate::decision::is_replay_mismatch(&e) { "REPLAY_MISMATCH" } else { "PROVIDER_FAILED" };
                        self.record_stage_event(&cid, event::PLAN_REJECTED, &goal.id, reason, named.as_deref(), None);
                        None
                    }
                };
                if let Some(plan) = planned {
                    let scope = if col.assignment_scope.is_empty() { cid.clone() } else { col.assignment_scope.clone() };
                    let tasks: Vec<crate::agency::SharedPlanTask> = plan
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(idx, step)| crate::agency::SharedPlanTask {
                            step_index: idx,
                            action_step: step.clone(),
                            scope: scope.clone(),
                            assignee: None,
                            assignment_id: None,
                            status: AssignmentStatus::Proposed,
                            declined_by: BTreeSet::new(),
                            intent_id: None,
                        })
                        .collect();
                    if let Some(c) = self.collectives.get_mut(&cid) {
                        c.shared_plan_steps = plan.steps.clone();
                        c.shared_plan = tasks;
                        c.revision += 1;
                    }
                    let deps: Vec<String> = plan.dependencies.iter().cloned().collect();
                    self.plans.insert(cid.clone(), plan);
                    let reason = if plan_provider == REFERENCE_PROVIDER { "GOAP" } else { "PROVIDER" };
                    let mut causes = Vec::new();
                    if let Some(goal_ev) = self.last_decision_event_id(&cid, event::GOAL_SELECTED, &goal.id) {
                        causes.push(goal_ev);
                    }
                    collect_belief_key_events(&bs, deps.iter().map(String::as_str), &mut causes);
                    self.record_stage_event(&cid, event::PLAN_GENERATED, &goal.id, reason, named.as_deref(), None);
                    self.attach_causes_to_last_event(causes);
                    self.note_goal_failure(&cid, &goal, Some("PLANNED"));
                }
            }

            // Issue an authorized assignment for the next ready unassigned step in the shared plan.
            let next_task = self.collectives.get(&cid).and_then(|c| {
                for (i, t) in c.shared_plan.iter().enumerate() {
                    if t.status == AssignmentStatus::Fulfilled {
                        continue;
                    }
                    if t.assignment_id.is_none() && t.status == AssignmentStatus::Proposed {
                        return Some((i, t.clone()));
                    }
                    // Earlier step is still in progress or suspended: respect step dependency order.
                    return None;
                }
                None
            });

            if let Some((task_idx, task)) = next_task {
                let base_action_id = crate::motivation::grounded_action(&task.action_step);
                let req_caps: BTreeSet<String> = actions.iter().find(|a| a.id == base_action_id).map(|a| a.required_capabilities.clone()).unwrap_or_default();
                let busy: BTreeSet<String> = self
                    .assignments
                    .values()
                    .filter(|a| a.issuer_id == cid && !a.status.is_terminal())
                    .map(|a| a.recipient_id.clone())
                    .collect();
                let mut eligible: Vec<(usize, String)> = col
                    .members
                    .iter()
                    .filter(|m| !busy.contains(*m) && !task.declined_by.contains(*m))
                    .filter(|m| {
                        self.agents.get(*m).map_or(false, |a| {
                            a.lifecycle == AgentLifecycle::Active && req_caps.iter().all(|cap| a.capabilities.contains(cap))
                        })
                    })
                    // A member is handed only work its own profile offers it (A5.2: "The kernel must not bypass a
                    // recipient's execution constraints").
                    .filter(|m| self.profile_for(m).1.iter().any(|a| a.id == base_action_id))
                    .map(|m| (self.open_intents_of(m), m.clone()))
                    .collect();
                // The stable allocation (A5.3): the member with the fewest open intents, then by id.
                eligible.sort();
                if let Some((_, member)) = eligible.into_iter().next() {
                    let id = format!("assignment.{}", self.next_assignment_seq);
                    let record = AssignmentRecord {
                        assignment_id: id.clone(),
                        issuer_id: cid.clone(),
                        recipient_id: member.clone(),
                        activity_def_id: task.action_step.clone(),
                        scope: task.scope.clone(),
                        priority_class: col.priority_class,
                        deadline_tick: Some(now + col.lease_ticks.max(1)),
                        compulsory: col.compulsory,
                        status: AssignmentStatus::Proposed,
                        cause: format!("collective goal {} step {}", goal.id, task.step_index),
                    };
                    match self.propose_assignment(record) {
                        Ok(asgn_id) => {
                            if let Some(c) = self.collectives.get_mut(&cid) {
                                if let Some(t) = c.shared_plan.get_mut(task_idx) {
                                    t.assignee = Some(member.clone());
                                    t.assignment_id = Some(asgn_id.clone());
                                }
                            }
                            // The recipient answers for itself (A5.2), unless the collective is one whose recipients
                            // are answered for from outside, through `respond_assignment`.
                            if col.auto_accept {
                                let proposed = self.assignments[&asgn_id].clone();
                                let (accept, reason) = self.decide_assignment(&proposed);
                                let _ = self.respond_assignment(&asgn_id, accept, reason);
                            }
                        }
                        Err(e) => {
                            self.record_event(&cid, event::ASSIGNMENT_REJECTED, &task.action_step, e.code.as_str());
                        }
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- Addendum 01: Same-Tick Provisional Transactions (A11, AN-V039)

    /// Begins the transaction `tx_id`: what the kernel changes from here is provisional until `commit_provisional`.
    ///
    /// The kernel is in one transaction at a time. One still prepared when the next begins was never decided, so it
    /// was not committed (NEXUS 11: "Commit the associated A-Life decision state only when PWSE commits the tick;
    /// otherwise discard or restore it"): it is discarded as an abort discards it, and one kernel event names it.
    pub fn prepare_provisional(&mut self, tx_id: &str) -> Result<()> {
        if self.provisional_tx.contains_key(tx_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("transaction {tx_id} is already prepared")));
        }
        let undecided: Vec<String> = self.provisional_tx.keys().cloned().collect();
        for old in undecided {
            self.abort_provisional(&old)?;
            let instance = self.cfg.instance_id.clone();
            self.record_event(&instance, event::TRANSACTION_DISCARDED, &old, "UNDECIDED");
        }
        self.provisional_tx.insert(tx_id.into(), self.tick);
        self.host_offered_in_tx.clear();
        self.provisional_backup = Some((tx_id.into(), Backup::Cycle(Box::new(CycleState::capture(self)))));
        for provider in self.decision_providers.values_mut() {
            provider.prepare_provisional(tx_id);
        }
        Ok(())
    }

    pub fn commit_provisional(&mut self, tx_id: &str) -> Result<()> {
        if self.provisional_tx.remove(tx_id).is_none() {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("transaction {tx_id} is not prepared")));
        }
        if self.provisional_backup.as_ref().map_or(false, |(id, _)| id == tx_id) {
            self.provisional_backup = None;
            self.host_offered_in_tx.clear();
        }
        for provider in self.decision_providers.values_mut() {
            provider.commit_provisional(tx_id);
        }
        Ok(())
    }

    pub fn abort_provisional(&mut self, tx_id: &str) -> Result<()> {
        if self.provisional_tx.remove(tx_id).is_none() {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("transaction {tx_id} is not prepared")));
        }
        for provider in self.decision_providers.values_mut() {
            provider.abort_provisional(tx_id);
        }
        if let Some((id, backup)) = self.provisional_backup.take() {
            if id == tx_id {
                // What the aborted cycle acquired from a world goes back to it: the kernel's record of it is about
                // to be undone, and the world's would otherwise outlive it.
                let held_before: BTreeSet<String> = match &backup {
                    Backup::Cycle(state) => state.active_reservations.keys().cloned().collect(),
                    Backup::Snapshot(body) => body
                        .get("state")
                        .and_then(|st| st.get("reservations"))
                        .and_then(|r| r.get("held"))
                        .and_then(Value::as_list)
                        .unwrap_or(&[])
                        .iter()
                        .filter_map(HeldReservation::from_value)
                        .map(|h| h.reservation.reservation_id)
                        .collect(),
                };
                let acquired: Vec<String> = self.active_reservations.keys().filter(|id| !held_before.contains(*id)).cloned().collect();
                for id in acquired {
                    self.release_reservation(&id);
                }
                let offered = std::mem::take(&mut self.host_offered_in_tx);
                match backup {
                    Backup::Cycle(state) => state.restore(self),
                    Backup::Snapshot(body) => {
                        let checksum = json::hash(&body);
                        self.restore_snapshot(&Value::map([("body", body), ("checksum", checksum.as_str().into())]))?;
                    }
                }
                // What the host offered during the transaction was accepted: it waits in the lane again.
                self.host_inbox.extend(offered);
            }
        }
        Ok(())
    }

    /// Loads replaceable runtime modules in dependency order (spec 5.1).
    pub fn attach_modules(&mut self, modules: Vec<Box<dyn KernelModule>>, available_caps: &BTreeSet<String>) -> Result<()> {
        self.modules = KernelModuleLoader::load(modules, available_caps)?;
        Ok(())
    }

    pub fn record_event(&mut self, entity: &str, event_type: &str, correlation_id: &str, reason_code: &str) {
        self.record_stage_event(entity, event_type, correlation_id, reason_code, None, None);
    }

    /// Records a kernel event carrying causal event identifiers (NEXUS §10; BA-CAR-002 NX-R01.T3).
    pub fn record_caused_event(&mut self, entity: &str, event_type: &str, correlation_id: &str, reason_code: &str, cause_event_ids: Vec<String>) {
        self.record_stage_event(entity, event_type, correlation_id, reason_code, None, None);
        self.attach_causes_to_last_event(cause_event_ids);
    }

    /// Records a kernel event (spec 19), naming the decision provider that answered the subject's stage and the work
    /// it spent when the subject resolved to a decision profile (addendum A12: "Expose ... selected provider and
    /// stage ... budget use"); with none, the event is as it always was.
    fn record_stage_event(&mut self, entity: &str, event_type: &str, correlation_id: &str, reason_code: &str, provider: Option<&str>, work: Option<u64>) {
        // The bound (spec 19: "bounded retention"): a journal restored from a kernel with a larger bound comes back
        // whole and is trimmed here, oldest first, so a cursor before what is kept is refused, never misread.
        while !self.event_log.is_empty() && self.event_log.len() >= self.max_event_log {
            self.event_log.pop_front();
        }
        self.journal_seq += 1;
        self.event_log.push(KernelEvent {
            tick: self.tick,
            instance_id: self.cfg.instance_id.clone(),
            entity: entity.into(),
            event_type: event_type.into(),
            correlation_id: correlation_id.into(),
            reason_code: reason_code.into(),
            provider: provider.map(str::to_string),
            work,
            detail: Value::Null,
            cause_event_ids: Vec::new(),
        });
    }

    /// Attaches deduplicated, acyclic causal event identifiers to the event just recorded (NEXUS §10; NX-R01.T3).
    /// Drops empty identifiers and any self/forward `animus:ev:<n>` reference (`n >= self.journal_seq`).
    fn attach_causes_to_last_event(&mut self, causes: Vec<String>) {
        let current_seq = self.journal_seq;
        let Some(last) = self.event_log.last_mut() else { return };
        for c in causes {
            if c.is_empty() {
                continue;
            }
            if let Some(n) = c.strip_prefix("animus:ev:").and_then(|s| s.parse::<u64>().ok()) {
                if n >= current_seq {
                    continue;
                }
            }
            if !last.cause_event_ids.iter().any(|existing| existing == &c) {
                last.cause_event_ids.push(c);
            }
        }
    }

    /// The `animus:ev:<seq>` identifier of the most recent kept decision-journal event matching
    /// `(entity, event_type, correlation_id)`, if still retained in `event_log`: a goal or plan event.
    fn last_decision_event_id(&self, entity: &str, event_type: &str, correlation_id: &str) -> Option<String> {
        let first_kept = self.journal_seq.saturating_sub(self.event_log.len() as u64);
        self.event_log.latest(entity, event_type, correlation_id).map(|i| format!("animus:ev:{}", first_kept + i as u64 + 1))
    }

    /// Causal event identifiers behind a dispatched intent (decision-journal `plan.generated` / `goal.selected`
    /// events plus world event IDs recorded in the intent's basis beliefs; NEXUS §10; BA-CAR-002 NX-R01.T3).
    pub fn intent_cause_event_ids(&self, intent_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let push = |out: &mut Vec<String>, id: String| {
            if !id.is_empty() && !out.iter().any(|e| e == &id) {
                out.push(id);
            }
        };
        if let Some(basis) = self.intent_basis.basis(intent_id) {
            let (agent, goal) = basis.agent_and_goal();
            if !agent.is_empty() && !goal.is_empty() {
                if let Some(ev) = self.last_decision_event_id(agent, event::PLAN_GENERATED, goal) {
                    push(&mut out, ev);
                }
                if let Some(ev) = self.last_decision_event_id(agent, event::GOAL_SELECTED, goal) {
                    push(&mut out, ev);
                }
            }
            basis.cited_events(&mut out);
        }
        out
    }

    /// Attaches what a decision rested on to the event just recorded (`KernelEvent::detail`).
    fn detail_last_event(&mut self, detail: Value) {
        if let Some(e) = self.event_log.last_mut() {
            e.detail = detail;
        }
    }

    /// Registers a host decision provider under `name`, which a decision profile's stage then names (addendum
    /// A6.1; AGENTS.md rule 1: the slot is the host's to fill, and ANIMUS links no decision library). Refused: an
    /// empty name, the kernel's own `"reference"` (always there), a name already registered, or a provider whose
    /// own name is another. Not saved: a host registers again after a restore.
    pub fn register_decision_provider(&mut self, name: &str, provider: Box<dyn DecisionProvider>) -> Result<()> {
        if name.is_empty() {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "a decision provider is registered under a name"));
        }
        if name == REFERENCE_PROVIDER {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("{name} is the kernel's own decision provider and is always there")));
        }
        if self.decision_providers.contains_key(name) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("decision provider {name} is already registered")));
        }
        if provider.name() != name {
            return Err(NexusError::new(ErrorCode::InvalidSchema, format!("decision provider {} is not registered as {name}", provider.name())));
        }
        self.decision_providers.insert(name.to_string(), provider);
        Ok(())
    }

    /// The names of the decision providers registered, in order.
    pub fn decision_provider_names(&self) -> Vec<&str> {
        self.decision_providers.keys().map(String::as_str).collect()
    }

    /// Unconsumed recorded external answers across all registered decision providers (BA-CAR-002 SYS-R03.T3). Empty
    /// when every registered replay provider has consumed all of its recorded answers (or when only live providers are
    /// registered).
    pub fn unconsumed_decision_records(&self) -> BTreeMap<String, Vec<DecisionRecord>> {
        self.decision_providers
            .iter()
            .filter_map(|(name, provider)| {
                let remaining = provider.unconsumed_records();
                (!remaining.is_empty()).then(|| (name.clone(), remaining))
            })
            .collect()
    }

    /// Recorded calls to non-reference decision providers (addendum A12, AN-V043): the accepted result ledger.
    ///
    /// It is saved with the kernel snapshot (`decision_records`) and given back by a restore (A12: "Extend the base
    /// checkpoint with ... accepted result ledger"). A host that replays a run also writes the records it takes with
    /// [`DecisionRecord::to_value`] and supplies them to [`crate::decision::RecordedProvider`].
    pub fn decision_records(&self) -> &[DecisionRecord] {
        &self.decision_records
    }

    /// Puts the goal stage to the provider the subject's profile names (addendum A6.2 "Goal selection"): the
    /// kernel's own under `"reference"`, else the host's registered by that name. An unregistered name is an error
    /// the loop reports before it asks (one event, `PROVIDER_UNKNOWN`). Every call to a non-reference provider is
    /// recorded in [`AnimusKernel::decision_records`] for replay (addendum A12, AN-V043).
    fn goal_stage(&mut self, profile: Option<&DecisionProfile>, request: &crate::decision::GoalRequest) -> Result<GoalResult> {
        let name = profile.and_then(|p| p.goal.as_ref()).map_or(REFERENCE_PROVIDER, |s| s.provider.as_str());
        if name == REFERENCE_PROVIDER {
            return self.reference.select_goal(request);
        }
        let request_hash = request.revision();
        let Some(provider) = self.decision_providers.get_mut(name) else {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("decision provider {name} is not registered")));
        };
        let version = provider.version().to_string();
        // A provider that panics fails its call and nothing else (addendum A6.4: "A failed external provider must not
        // prevent independent agents from acting").
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider.select_goal(request)))
            .unwrap_or_else(|_| Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("decision provider {name} panicked"))));
        if !res.as_ref().err().map_or(false, crate::decision::is_replay_mismatch) {
            let value = match &res {
                Ok(r) => r.to_value(),
                Err(e) => crate::decision::error_to_value(e),
            };
            self.record_decision(DecisionRecord::new(request.tick, request.agent_id.clone(), name.to_string(), version, DecisionStage::Goal, request_hash, value));
        }
        res
    }

    /// Keeps a recorded provider call, at most [`MAX_DECISION_RECORDS`] of them: at the bound the oldest goes, with one
    /// `decision.record_dropped` event naming its job (spec 19: "Use bounded retention"). A host that replays a run
    /// takes the records as they come (`take_decision_records`).
    fn record_decision(&mut self, record: DecisionRecord) {
        if self.decision_records.len() >= MAX_DECISION_RECORDS {
            let dropped = self.decision_records.remove(0);
            let instance = self.cfg.instance_id.clone();
            self.record_event(&instance, event::DECISION_RECORD_DROPPED, &dropped.job_id, "RECORD_LIMIT");
        }
        self.decision_records.push(record);
    }

    /// Takes the recorded provider calls kept so far, oldest first, leaving none (addendum A12: a host writes them
    /// beside its snapshots for replay).
    pub fn take_decision_records(&mut self) -> Vec<DecisionRecord> {
        std::mem::take(&mut self.decision_records)
    }

    /// Returns the input revision (SHA-256 of `PlanRequest`) recorded on `agent_id`'s active plan (spec §10.2, tw 406).
    pub fn plan_input_revision(&self, agent_id: &str) -> Option<&str> {
        self.plan_input_revisions.get(agent_id).map(InputRevision::as_str)
    }

    /// Configures a separate completion predicate for `goal_id` (spec §9.2, tw 408).
    pub fn set_goal_completion_predicate(&mut self, goal_id: &str, predicate: crate::reference::GoapState) {
        self.goal_completion_predicates.insert(goal_id.into(), predicate);
    }

    /// Configures a bounded retry policy for `goal_id` (spec §9.2, tw 408).
    pub fn set_goal_retry_policy(&mut self, goal_id: &str, policy: RetryPolicy) {
        self.goal_retry_policies.insert(goal_id.into(), policy);
    }

    /// Configures permitted executor IDs for `action_id` (spec §10.1, ARC-007, tw 407).
    pub fn set_action_executors(&mut self, action_id: &str, executors: Vec<String>) {
        self.action_executors.insert(action_id.into(), executors);
    }

    /// Configures a bounded retry policy for `action_id` (spec §10.1, tw 407).
    pub fn set_action_retry_policy(&mut self, action_id: &str, policy: RetryPolicy) {
        self.action_retry_policies.insert(action_id.into(), policy);
    }

    /// Evaluates whether `goal` is complete under `beliefs`, consulting its separate `completion_predicate`
    /// when configured and otherwise `desired_state` (spec §9.2, tw 408).
    pub fn goal_is_complete(&self, goal: &GoalDef, beliefs: &BeliefStore) -> bool {
        match self.goal_completion_predicates.get(&goal.id) {
            Some(pred) if !pred.is_empty() => predicate_met(pred, beliefs),
            _ => goal.met(beliefs),
        }
    }

    /// Whether `goal_id` is currently blocked for `agent_id` by its goal `retry_policy` (backoff or exhausted), or,
    /// with no policy of its own, because it was proved out of reach ([`Self::set_aside`]).
    fn goal_retry_blocked(&self, agent_id: &str, goal_id: &str, now: Tick) -> bool {
        let Some(&(attempts, until)) = self.goal_retry_state.get(&(agent_id.to_string(), goal_id.to_string())) else {
            return false;
        };
        self.goal_retry_policies.get(goal_id).is_some_and(|policy| attempts >= policy.max_retries) || now < until
    }

    /// Sets aside a goal the search proved no plan reaches (spec 9.2: "failure cooldowns"), so that the actor turns to
    /// its next goal and does not search again for what it knows it cannot have. The proof rests on what the actor
    /// believes and on the steps it may take: the goal is a candidate again when a belief changes
    /// ([`Self::take_up_again`]) or a step's cooldown ends, and is looked at again in any case after
    /// [`OUT_OF_REACH_TICKS`]. Kept with the goals' retry state, at no attempts.
    fn set_aside(&mut self, aid: &str, goal_id: &str, now: Tick) {
        let cooled = self.failure_cooldowns.of(aid).map(|(_, until)| *until).filter(|until| *until > now).min();
        let until = now.saturating_add(OUT_OF_REACH_TICKS).min(cooled.unwrap_or(Tick::MAX));
        let Some(beliefs) = self.beliefs.get_mut(aid) else { return };
        beliefs.settle();
        self.goal_retry_state.insert((aid.to_string(), goal_id.to_string()), (0, until));
        self.wake(aid);
        if let Some(a) = self.agents.get_mut(aid) {
            a.next_decision_tick = a.next_decision_tick.min(now + 1);
        }
    }

    /// The goals set aside are candidates again once the actor believes something else than it did.
    fn take_up_again(&mut self, aid: &str) {
        if self.goal_retry_state.is_empty() || self.beliefs.get(aid).is_some_and(BeliefStore::settled) {
            return;
        }
        let aside: Vec<String> = self.goal_retry_state.of(aid).filter(|(_, (attempts, _))| *attempts == 0).map(|(goal, _)| goal.clone()).collect();
        for goal in aside {
            self.goal_retry_state.remove(&(aid.to_string(), goal));
        }
    }

    /// Whether `executor_id` is permitted to carry out `action_id` under `action_executors` (spec §10.1, tw 407).
    fn action_allows_executor(&self, action_id: &str, executor_id: &str) -> bool {
        match self.action_executors.get(action_id) {
            Some(allowed) if !allowed.is_empty() => allowed.iter().any(|e| e == executor_id),
            _ => true,
        }
    }

    /// Puts the stage to the provider the subject's profile names, returning the outcome and the input it was
    /// computed from (spec §10.2, tw 406; [`PlanInput`]). The kernel's own search answers from the request itself, so
    /// nothing is hashed for it here: the revision is made where a plan is kept.
    fn plan_stage(&mut self, profile: Option<&DecisionProfile>, request: &crate::decision::PlanRequest) -> Result<(crate::decision::PlanOutcome, PlanInput)> {
        let (mut outcome, input, made) = self.plan_stage_made(profile, request)?;
        if let (Ok(plan), Some(made)) = (&mut outcome.result, made) {
            let space = self.labels.read();
            plan.dependencies = made.rests.iter().map(|key| crate::compiled::fact_text(*key, &space)).collect();
        }
        Ok((outcome, input))
    }

    /// As [`plan_stage`](Self::plan_stage). When the kernel's own search made the plan from the subject's pinned
    /// program, the third value is what the search knows of it, and the plan's `dependencies` are left for the
    /// taker to read from there.
    fn plan_stage_made(&mut self, profile: Option<&DecisionProfile>, request: &crate::decision::PlanRequest) -> Result<(crate::decision::PlanOutcome, PlanInput, Option<crate::plan::Made>)> {
        let name = profile.and_then(|p| p.plan.as_ref()).map_or(REFERENCE_PROVIDER, |s| s.provider.as_str());
        if name == REFERENCE_PROVIDER {
            // A suffix repair can ask for a synthetic goal. Only use the
            // pinned program for its own goal and action definitions.
            let p = self.program_of(&request.agent_id);
            if std::ptr::eq(&*request.actions, &*p.defs) {
                if let Some(index) = p.goals.iter().position(|g| g == &request.goal) {
                    let (result, cut, work) = crate::compiled::plan_made(
                        &request.agent, &request.beliefs, &request.goal.id, &p.conditions[index].desired.facts,
                        &p.defs, &p.actions, &request.excluded, request.budget, request.temporal.map(|tc| (tc, request.tick)),
                    )?;
                    let (result, made) = match result {
                        Ok((plan, made)) => (Ok(plan), Some(made)),
                        Err(outcome) => (Err(outcome), None),
                    };
                    return Ok((crate::decision::PlanOutcome { result, cut, work: Some(work) }, PlanInput::Request, made));
                }
            }
            return Ok((self.reference.plan(request)?, PlanInput::Request, None));
        }
        let request_hash = request.revision();
        let Some(provider) = self.decision_providers.get_mut(name) else {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("decision provider {name} is not registered")));
        };
        let version = provider.version().to_string();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider.plan_with_revision(request)))
            .unwrap_or_else(|_| Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("decision provider {name} panicked"))));
        if !res.as_ref().err().map_or(false, crate::decision::is_replay_mismatch) {
            let value = match &res {
                Ok((r, _)) => r.to_value(),
                Err(e) => crate::decision::error_to_value(e),
            };
            self.record_decision(DecisionRecord::new(request.tick, request.agent_id.clone(), name.to_string(), version, DecisionStage::Plan, request_hash.clone(), value));
        }
        res.map(|(outcome, returned)| (outcome, if returned == request_hash { PlanInput::Revision(returned) } else { PlanInput::Stale }, None))
    }

    /// Attempts to reuse a valid suffix of `old_plan` on partial invalidation (spec §10.3: "Reuse the valid suffix
    /// when possible"; tw 406): first tries directly valid suffixes from the current beliefs; otherwise plans only a
    /// prefix reaching the weakest entry preconditions of the earliest consistent tail suffix and splices it.
    fn try_reuse_valid_suffix(
        &mut self,
        profile: Option<&DecisionProfile>,
        request: &crate::decision::PlanRequest,
        rest: &[crate::plan::Step],
    ) -> Option<(ActivePlan, Option<crate::plan::Made>)> {
        if rest.is_empty() {
            return None;
        }
        // Case A on the steps as the plan bound them, when the request is of the subject's pinned program (as the
        // plan stage asks) and every step is bound: nothing is grounded again in text.
        let pinned = {
            let p = self.program_of(&request.agent_id);
            if std::ptr::eq(&*request.actions, &*p.defs) && rest.iter().all(|s| s.bound.is_some()) {
                p.goals.iter().position(|g| g == &request.goal).map(|index| (p.conditions.clone(), index, p.actions.clone()))
            } else {
                None
            }
        };
        if let Some((conditions, index, actions)) = &pinned {
            for k in 0..rest.len() {
                let suffix = &rest[k..];
                if let Ok((made, cost, duration)) = crate::compiled::check_bound(&request.agent, &request.beliefs, &conditions[*index].desired.facts, &request.actions, actions, &request.excluded, suffix) {
                    if request.temporal.map_or(true, |tc| tc.feasible(request.tick, duration)) {
                        let plan = ActivePlan { goal_id: request.goal.id.clone(), steps: suffix.iter().map(|s| s.text.clone()).collect(), next_step: 0, cost, dependencies: BTreeSet::new(), valid: true };
                        return Some((plan, Some(made)));
                    }
                }
            }
        }
        let rem: Vec<String> = rest.iter().map(|s| s.text.clone()).collect();
        let rem = rem.as_slice();
        let build_plan = |steps: Vec<String>| -> ActivePlan {
            let mut deps = BTreeSet::new();
            let mut cost = 0i64;
            for step in &steps {
                let action_id = crate::motivation::grounded_action(step);
                if let Some(def) = request.actions.iter().find(|a| a.id == action_id) {
                    cost = cost.saturating_add(def.cost);
                    if let Some(g) = def.ground_step(&request.beliefs, request.agent.location.as_deref(), step) {
                        deps.extend(g.preconditions.keys().map(|k| k.to_string()));
                    }
                }
            }
            ActivePlan { goal_id: request.goal.id.clone(), steps, next_step: 0, cost, dependencies: deps, valid: true }
        };
        // Case A: a remaining suffix is directly valid from current beliefs (e.g., an intermediate fact already holds).
        if pinned.is_none() {
            let state = crate::motivation::believed_state(&request.agent, &request.beliefs);
            for k in 0..rem.len() {
                let suffix = &rem[k..];
                if crate::motivation::check_steps(&request.agent, &request.beliefs, &state, &request.goal, &request.actions, &request.excluded, suffix).is_ok()
                    && request.temporal.map_or(true, |tc| tc.feasible(request.tick, crate::motivation::plan_duration(suffix, &request.actions)))
                {
                    return Some((build_plan(suffix.to_vec()), None));
                }
            }
        }
        // Case B: replan only the invalidated prefix to reach the entry preconditions of a valid tail suffix.
        for k in 1..rem.len() {
            let tail = &rem[k..];
            let Some(entry_needed) = suffix_entry_preconditions(&request.agent, &request.beliefs, &request.goal, &request.actions, &request.excluded, tail) else {
                continue;
            };
            let mut sub_goal = request.goal.clone();
            sub_goal.desired_state = entry_needed;
            let mut sub_req = request.clone();
            sub_req.goal = sub_goal;
            if let Ok((outcome, input)) = self.plan_stage(profile, &sub_req) {
                if input != PlanInput::Stale {
                    if let Ok(prefix) = outcome.result {
                        let mut spliced = prefix.steps;
                        spliced.extend(tail.iter().cloned());
                        if crate::motivation::check_plan(&request.agent, &request.beliefs, &request.goal, &request.actions, &request.excluded, &spliced).is_ok()
                            && request.temporal.map_or(true, |tc| tc.feasible(request.tick, crate::motivation::plan_duration(&spliced, &request.actions)))
                        {
                            return Some((build_plan(spliced), None));
                        }
                    }
                }
            }
        }
        None
    }

    /// Checks that every provider named by `profile`'s stages is registered and at the version the stage is approved
    /// for (addendum A6.1: "Reject an incompatible required stage"; A5: same decision interface for individuals and
    /// collectives). On refusal records one `goal.rejected` event (`PROVIDER_UNKNOWN` or `PROVIDER_VERSION`, naming
    /// the profile and the provider) and returns `false` before any stage runs or mutates state.
    fn check_profile_providers(&mut self, subject_id: &str, profile: &DecisionProfile) -> bool {
        let missing = profile
            .goal
            .iter()
            .chain(profile.plan.iter())
            .map(|s| s.provider.as_str())
            .find(|name| *name != REFERENCE_PROVIDER && !self.decision_providers.contains_key(*name));
        if let Some(missing) = missing {
            self.record_stage_event(subject_id, event::GOAL_REJECTED, &profile.id, "PROVIDER_UNKNOWN", Some(missing), None);
            return false;
        }
        // A stage approved for one version of its provider is not decided by another (addendum A6.1).
        let unapproved = profile.goal.iter().chain(profile.plan.iter()).find(|s| {
            s.version.as_deref().map_or(false, |wanted| {
                let have = if s.provider == REFERENCE_PROVIDER { self.reference.version() } else { self.decision_providers[&s.provider].version() };
                have != wanted
            })
        });
        if let Some(stage) = unapproved {
            let name = stage.provider.clone();
            self.record_stage_event(subject_id, event::GOAL_REJECTED, &profile.id, "PROVIDER_VERSION", Some(&name), None);
            return false;
        }
        true
    }

    /// A goal stage that gave no goal (addendum A6.4: "A rejected result may cause a new job, fallback, or wait"):
    /// one event, naming the profile and the provider that answered, and the subject keeps the goal and plan it has.
    fn reject_goal(&mut self, agent: &str, profile: Option<&DecisionProfile>, reason: &str) {
        let provider = profile.and_then(|p| p.goal.as_ref()).map(|s| s.provider.as_str());
        self.record_stage_event(agent, event::GOAL_REJECTED, profile.map_or("", |p| p.id.as_str()), reason, provider, None);
    }

    pub fn filter_events(&self, entity: Option<&str>, event_type: Option<&str>) -> Vec<&KernelEvent> {
        self.event_log
            .iter()
            .map(|e| &**e)
            .filter(|e| entity.map_or(true, |en| e.entity == en) && event_type.map_or(true, |et| e.event_type == et))
            .collect()
    }

    /// Schedules a cancellable event on the priority queue (spec 13). Returns its cancellation token.
    pub fn schedule_event(&mut self, due_tick: Tick, priority: i64, kind: &str, target: &str) -> u64 {
        let token = self.next_sched_token;
        self.next_sched_token += 1;
        let ev = ScheduledEvent {
            token,
            due_tick,
            priority,
            kind: kind.into(),
            target: target.into(),
            cancelled: false,
        };
        self.scheduled_events.insert((due_tick, priority, token), ev);
        token
    }

    /// Cancels a previously scheduled event by token (spec 13).
    pub fn cancel_scheduled(&mut self, token: u64) -> bool {
        self.cancelled_tokens.insert(token)
    }

    pub fn suspend_agent(&mut self, agent_id: &str) -> Result<()> {
        self.wake(agent_id);
        let a = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")))?;
        if a.lifecycle == AgentLifecycle::Retired {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "retired agent cannot be suspended"));
        }
        a.lifecycle = AgentLifecycle::Suspended;
        Ok(())
    }

    pub fn reactivate_agent(&mut self, agent_id: &str) -> Result<()> {
        // The actor returns to the visit: without this wake it would sit outside both maps while Active (3.3).
        self.wake(agent_id);
        let a = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")))?;
        if a.lifecycle != AgentLifecycle::Suspended {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "only suspended agents can be reactivated"));
        }
        a.lifecycle = AgentLifecycle::Active;
        Ok(())
    }

    pub fn tick(&self) -> Tick {
        self.tick
    }

    /// Synchronizes all enabled §15 host adapter operations with the kernel (spec §15, tw 410):
    /// applies published fidelity interest, ingests host observations, delivers dispatched intents for attached
    /// actors, and forwards cancellation/interruption requests to `adapter.interrupt`.
    pub fn sync_host_adapter(&mut self, adapter: &mut dyn HostAdapter) -> Result<()> {
        for (agent_id, demand) in adapter.publish_interest() {
            if self.agents.contains_key(&agent_id) {
                self.set_observation_demand(&agent_id, demand)?;
            }
        }
        for obs in adapter.observe() {
            self.push_observation(obs)?;
        }
        let attached: BTreeSet<String> = adapter.attached_agents().into_iter().collect();
        let dispatched = self.take_dispatched();
        for intent in dispatched {
            if attached.is_empty() || attached.contains(&intent.agent_id) {
                adapter.on_intent(&intent);
            }
        }
        let cancellations = self.take_cancellations();
        for (intent_id, reason) in cancellations {
            if let Some(intent) = self.intents.get(&intent_id) {
                if attached.is_empty() || attached.contains(&intent.agent_id) {
                    let scope = self
                        .activities
                        .values()
                        .find(|a| a.active_intent_ids.contains(&intent_id))
                        .map_or("default", |a| a.conflict_scope.as_str());
                    let _ = adapter.interrupt(&intent.agent_id, scope, &reason)?;
                }
            }
        }
        Ok(())
    }

    /// Drives one bounded step together with a `HostAdapter`: applies interest and observations before stepping,
    /// then forwards dispatched intents and cancellations to the adapter (spec §15, tw 410).
    pub fn step_with_adapter(&mut self, target_tick: Tick, work_budget: usize, adapter: &mut dyn HostAdapter) -> Result<Tick> {
        for (agent_id, demand) in adapter.publish_interest() {
            if self.agents.contains_key(&agent_id) {
                self.set_observation_demand(&agent_id, demand)?;
            }
        }
        for obs in adapter.observe() {
            self.push_observation(obs)?;
        }
        let reached = self.step(target_tick, work_budget)?;
        self.sync_host_adapter(adapter)?;
        Ok(reached)
    }

    /// Captures the authoritative execution checkpoint for `agent_id` combined with any resumable host-side
    /// state from `adapter.checkpoint` (spec §15 Checkpoint, tw 410).
    pub fn checkpoint_with_adapter(&self, agent_id: &str, adapter: &dyn HostAdapter) -> Result<Value> {
        let mut cp = nexus::ActivityHandoff::execution_checkpoint(self, agent_id)?;
        if let (Some(host_state), Value::Map(m)) = (adapter.checkpoint(agent_id), &mut cp) {
            m.insert("host_checkpoint".into(), host_state);
        }
        Ok(cp)
    }

    /// Configured maximum age in ticks for `predicate` under `SyncMode::BoundedStaleness` (spec §6.3, tw 412).
    fn staleness_bound_for(&self, predicate: &str) -> Option<Tick> {
        match self.cfg.sync_mode {
            SyncMode::Strict => None,
            SyncMode::BoundedStaleness(default_max) => Some(
                self.cfg
                    .fact_staleness_bounds
                    .get(predicate)
                    .copied()
                    .unwrap_or(default_max)
                    .max(0),
            ),
        }
    }

    /// Marks beliefs whose age exceeds their configured fact-class staleness bound and invalidates dependent plans
    /// (spec §6.3, §18; tw 412).
    fn enforce_bounded_staleness(&mut self, now: Tick) {
        let default_max = match self.cfg.sync_mode {
            SyncMode::Strict => return,
            SyncMode::BoundedStaleness(m) => m.max(0),
        };
        // The bound of each fact class, by the predicate's label.
        let bounds: nexus::KeyMap<nexus::Label, Tick> = {
            let space = self.labels.read();
            self.cfg.fact_staleness_bounds.iter().filter_map(|(predicate, bound)| Some((space.find(predicate)?, *bound))).collect()
        };
        let active: Vec<nexus::Label> = self.agents.present().iter().copied().filter(|who| self.agents.at(*who).is_some_and(|a| a.lifecycle == AgentLifecycle::Active)).collect();
        for who in active {
            let mut stale: Vec<(crate::beliefs::FactKey, Value)> = Vec::new();
            if let Some(bs) = self.beliefs.at(who) {
                for (row, evidence) in bs.facts() {
                    let bound = bounds.get(&row.key.predicate()).copied().unwrap_or(default_max).max(0);
                    let effective = evidence.get("effective_tick").and_then(Value::as_int).unwrap_or(row.updated_tick);
                    let age = now.saturating_sub(effective).max(0);
                    if age > bound && evidence.get("stale").and_then(Value::as_bool) != Some(true) {
                        let mut map = evidence.as_map().cloned().unwrap_or_default();
                        map.insert("stale".into(), true.into());
                        map.insert("age_ticks".into(), age.into());
                        stale.push((row.key, Value::Map(map.into())));
                    }
                }
            }
            if stale.is_empty() {
                continue;
            }
            // In the order of the facts' text, as every listing of beliefs is.
            let facts: Vec<String> = {
                let space = self.labels.read();
                stale.sort_by_key(|(key, _)| (space.rank(key.subject()), space.rank(key.predicate())));
                stale.iter().map(|(key, _)| format!("{}.{}", space.name(key.subject()), space.name(key.predicate()))).collect()
            };
            let aid = self.agents.id_at(who).cloned().expect("present");
            for ((fact, evidence), key) in stale.into_iter().zip(facts) {
                self.wake(&aid);
                if let Some(bs) = self.beliefs.at_mut(who) {
                    bs.set_evidence(fact, evidence);
                }
                self.record_event(&aid, event::OBSERVATION_STALE, &key, "STALE_BELIEF");
                self.plans.fact_changed(who, fact);
            }
        }
    }

    /// Authorizes logical time advance when `ClockAuthority::External` is configured (V-018).
    pub fn authorize_external_tick(&mut self, tick: Tick) -> Result<()> {
        if tick < self.external_authorized_tick {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, "external tick cannot move backwards"));
        }
        self.external_authorized_tick = tick;
        Ok(())
    }

    /// Registers authoritative ownership of a mutable field scope; rejects overlapping ownership (AUTH-001, V-004).
    /// The owner of a scope registering it again is no overlap: after a restore the authority map is the saved one,
    /// and a world attached again registers the scopes it owned.
    pub fn register_authority(&mut self, scope: &str, owner: &str) -> Result<()> {
        if let Some(prev) = self.authority_map.get(scope) {
            if prev != owner {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!("authority conflict on scope {scope}: already owned by {prev}, cannot assign to {owner}"),
                ));
            }
            return Ok(());
        }
        self.authority_map.insert(scope.into(), owner.into());
        Ok(())
    }

    /// Registers a provider's authority scopes atomically: every scope is checked for conflict before any is written,
    /// so a conflicting later scope leaves `authority_map` unchanged (AUTH-001, V-004, GEN-05).
    pub(crate) fn register_authorities(&mut self, scopes: &[String], owner: &str) -> Result<()> {
        for scope in scopes {
            if let Some(prev) = self.authority_map.get(scope) {
                if prev != owner {
                    return Err(NexusError::new(
                        ErrorCode::DuplicateConflict,
                        format!("authority conflict on scope {scope}: already owned by {prev}, cannot assign to {owner}"),
                    ));
                }
            }
        }
        for scope in scopes {
            self.authority_map.insert(scope.clone(), owner.into());
        }
        Ok(())
    }

    /// The hash of the kernel's configuration (spec 17: "A kernel snapshot must contain the configuration hash"):
    /// what a host compares with the one a snapshot was saved under.
    pub fn configuration_hash(&self) -> String {
        json::hash(&self.configuration_value())
    }

    fn configuration_value(&self) -> Value {
        let mode = |m: &DeploymentMode| match m {
            DeploymentMode::Headless => "headless",
            DeploymentMode::Integrated => "integrated",
            DeploymentMode::ExternalWorld => "external_world",
            DeploymentMode::Distributed => "distributed",
            DeploymentMode::Observation => "observation",
        };
        let clock = match self.cfg.clock_authority {
            ClockAuthority::Kernel => "kernel",
            ClockAuthority::External => "external",
        };
        let sync = match self.cfg.sync_mode {
            SyncMode::Strict => Value::from("strict"),
            SyncMode::BoundedStaleness(t) => Value::map([("bounded_staleness", t.into())]),
        };
        Value::map([
            ("instance_id", self.cfg.instance_id.as_str().into()),
            ("seed", (self.cfg.seed as i64).into()),
            ("deployment_mode", mode(&self.cfg.deployment_mode).into()),
            ("clock_authority", clock.into()),
            ("sync_mode", sync),
            ("max_agents", (self.cfg.max_agents as i64).into()),
            ("max_planning_expansions", (self.cfg.max_planning_expansions as i64).into()),
            ("max_outstanding_requests", (self.cfg.max_outstanding_requests as i64).into()),
            ("max_queue_depth", (self.cfg.max_queue_depth as i64).into()),
            ("min_fidelity_residence_ticks", self.cfg.min_fidelity_residence_ticks.into()),
            ("goal_hysteresis", self.cfg.goal_hysteresis.into()),
            ("failure_cooldown_ticks", self.cfg.failure_cooldown_ticks.into()),
        ]
        .into_iter()
        // Written only when the host set one, so a configuration without it hashes as it did.
        .chain(self.cfg.journal_retention_ticks.map(|n| ("journal_retention_ticks", Value::from(n))))
        .chain((self.cfg.max_carried_events != 4096).then(|| ("max_carried_events", Value::from(self.cfg.max_carried_events as i64))))
        // A kernel made from a package catches up and one made by hand does not: written when the host chose otherwise.
        .chain((self.cfg.catch_up != self.content.is_some()).then(|| ("catch_up", Value::from(self.cfg.catch_up))))
        .chain(self.cfg.discover_locations.then(|| ("discover_locations", Value::from(true))))
        .chain((self.cfg.max_delegation_depth != DEFAULT_DELEGATION_DEPTH).then(|| ("max_delegation_depth", Value::from(self.cfg.max_delegation_depth as i64))))
        .chain((self.cfg.max_delegation_fanout != DEFAULT_DELEGATION_FANOUT).then(|| ("max_delegation_fanout", Value::from(self.cfg.max_delegation_fanout as i64))))
        .chain((!self.cfg.fact_staleness_bounds.is_empty()).then(|| {
            (
                "fact_staleness_bounds",
                Value::Map(self.cfg.fact_staleness_bounds.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect()),
            )
        })))
    }

    /// Puts the kernel's choices (goal, next action) to `point` instead of its reference stages. The
    /// candidates are still the reference mechanisms' (utility order, GOAP plan); the answer picks one or declines.
    pub fn set_decision_point(&mut self, point: impl crate::decision::DecisionPoint + 'static) {
        self.decision_point = Some(Box::new(point));
    }

    /// Removes the decision point; the reference order stands again.
    pub fn take_decision_point(&mut self) -> Option<Box<dyn crate::decision::DecisionPoint>> {
        self.decision_point.take()
    }

    /// In the composition profile the kernel reads the world's journal through the contract after a cursor; this sets
    /// it. A host that opens a fresh session beside a world that has just run its setup sets it to 0, so the actors
    /// perceive the setup: the world's initial state in event form (what link's `perceive_setup` did). A restore keeps
    /// the cursor the snapshot holds (spec 6.3), so a loaded session never replays its past.
    pub fn rewind_contract_events(&mut self, cursor: nexus::Cursor) {
        self.provider_cursors.insert("nexus".into(), cursor);
    }

    /// Attaches a world to the kernel. A kernel that holds no cursor for it starts from the provider's snapshot
    /// (spec 5.2 step 7). A kernel restored from its snapshot already holds the cursor it committed for a
    /// provider of this id: it resumes the stream strictly after that cursor (spec 6.3, 17), and the provider's
    /// own report of its first unread event does not replace it. A host that re-attaches the world after a load
    /// puts back what lies after that cursor; the kernel then neither re-reads what it had read nor takes a
    /// fresh feed for a gap in the stream.
    pub fn register_provider(&mut self, provider: Box<dyn WorldProvider>) -> Result<()> {
        let info = provider.describe();
        if self.providers.contains_key(&info.id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("provider {} already registered", info.id)));
        }
        self.register_authorities(&info.authority_scopes, &info.id)?;
        if !self.provider_cursors.contains_key(&info.id) {
            let cursor = provider.snapshot().map(|s| s.cursor).unwrap_or(0);
            self.provider_cursors.insert(info.id.clone(), cursor);
        }
        // A world that owns beliefs or goals holds the actors' already: they are taken up beside the stream the
        // cursor resumes (spec 6.3).
        let takes_beliefs = info.authority_scopes.iter().any(|s| s == nexus::ownership::family::BELIEFS);
        let takes_goals = info.authority_scopes.iter().any(|s| s == nexus::ownership::family::GOALS);
        self.providers.insert(info.id.clone(), provider);
        // An actor with no location of its own starts where this world holds its individual (AUTH-005).
        let here: Vec<String> = self.agents.iter().filter(|(_, a)| a.location.is_none() && a.world_entity.as_ref().map_or(false, |e| e.instance_id == info.id)).map(|(id, _)| id.clone()).collect();
        self.take_up_location(here);
        if takes_beliefs {
            let agents: Vec<String> = self.agents.keys().cloned().collect();
            self.take_up_beliefs(&info.id, agents);
        }
        if takes_goals {
            let agents: Vec<String> = self.agents.keys().cloned().collect();
            self.take_up_goals(&info.id, agents);
        }
        Ok(())
    }

    pub fn provider_mut(&mut self, id: &str) -> Option<&mut (dyn WorldProvider + 'static)> {
        self.providers.get_mut(id).map(|b| b.as_mut())
    }

    pub fn register_executor(&mut self, executor_id: &str) {
        self.executors.insert(executor_id.into());
    }

    /// The executors a host registered (spec 5: "Register providers and executors"), in id order. The kernel
    /// keeps the list for whoever reads it; a lease is granted to the executor a hand-over or a fidelity profile
    /// names, registered or not.
    pub fn registered_executors(&self) -> Vec<&str> {
        self.executors.iter().map(String::as_str).collect()
    }

    /// How many intents each actor has open, for those that have any (spec 14.2: a candidate's existing
    /// obligations).
    pub fn open_intent_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for i in self.intents.open() {
            *counts.entry(i.agent_id.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// The requests outstanding (spec 18): the intents whose outcome is not yet known.
    fn outstanding(&self) -> usize {
        self.intents.open_len()
    }

    /// Applies the retention rule, when the host set one: closed records older than it are removed, each intent
    /// with the outcome id that closed it, its plan step and basis, and the receipt it was submitted under.
    fn prune_journal(&mut self) {
        let Some(keep) = self.cfg.journal_retention_ticks else { return };
        let now = self.tick;
        // A closed intent with no record of when it closed (one from a snapshot written before there was a rule)
        // is kept the whole window from here.
        let unrecorded: Vec<String> = self.intents.each().filter(|(_, id, i)| i.status.is_terminal() && !self.journal_closed.contains_key(id)).map(|(_, id, _)| id.clone()).collect();
        for id in unrecorded {
            self.journal_closed.insert(id, (now, String::new()));
        }
        let old: Vec<String> = self.journal_closed.each().filter(|(_, _, (closed, _))| closed.saturating_add(keep.max(0)) < now).map(|(_, id, _)| id.clone()).collect();
        for id in old {
            let Some((_, outcome_id)) = self.journal_closed.remove(&id) else { continue };
            if self.intents.get(&id).map_or(false, |i| !i.status.is_terminal()) {
                continue;
            }
            self.intents.remove(&id);
            self.applied_outcomes.remove(&outcome_id);
            self.outcome_consumed_resources.remove(&id);
            // Asked first: taking something out of a set the backup shares copies it.
            if self.handed_over.contains(&id) {
                self.handed_over.remove(&id);
            }
            self.nexus_receipts.remove(&id);
            self.intent_steps.remove(&id);
            self.intent_basis.remove(&id);
        }
    }

    /// Rejects operations that create new work when the instance is draining, stopped, failed, or initializing
    /// (spec §5.2: "Reject operations that are not valid for the current state"; tw 404).
    fn reject_if_not_accepting_work(&self, op: &str) -> Result<()> {
        if matches!(
            self.state,
            InstanceState::Initializing | InstanceState::Draining | InstanceState::Stopped | InstanceState::Failed
        ) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("cannot {op} in state {}", self.state.as_str()),
            ));
        }
        Ok(())
    }

    /// Runs the 10-step initialization procedure (spec §5.2, tw 404):
    /// Created -> Initializing -> Ready (or Failed on validation/provider error).
    pub fn initialize(&mut self) -> Result<()> {
        if self.state != InstanceState::Created {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("cannot initialize from {}", self.state.as_str()),
            ));
        }
        self.state = InstanceState::Initializing;
        let run = (|| -> Result<()> {
            // Step 1: Validate instance configuration.
            if self.cfg.instance_id.trim().is_empty()
                || self.cfg.max_agents == 0
                || self.cfg.max_planning_expansions == 0
                || self.cfg.max_outstanding_requests == 0
                || self.cfg.min_fidelity_residence_ticks < 0
                || self.cfg.failure_cooldown_ticks < 0
            {
                return Err(NexusError::new(ErrorCode::InvalidSchema, "invalid instance configuration"));
            }
            // Step 2: Validate schemas and identifiers (non-empty, unique goal/action/routine IDs).
            let mut goal_ids = BTreeSet::new();
            for g in &self.goals {
                if g.id.trim().is_empty() || !goal_ids.insert(g.id.as_str()) {
                    return Err(NexusError::new(ErrorCode::InvalidSchema, format!("invalid or duplicate goal id {:?}", g.id)));
                }
            }
            let mut action_ids = BTreeSet::new();
            for a in &self.actions {
                if a.id.trim().is_empty() || !action_ids.insert(a.id.as_str()) {
                    return Err(NexusError::new(ErrorCode::InvalidSchema, format!("invalid or duplicate action id {:?}", a.id)));
                }
            }
            // Steps 3-5: Verify providers, negotiate capabilities, and validate the authority map.
            for (scope, owner) in &self.authority_map {
                if scope.trim().is_empty() || owner.trim().is_empty() {
                    return Err(NexusError::new(ErrorCode::InvalidSchema, "authority map entries must be non-empty"));
                }
            }
            for (pid, prov) in &self.providers {
                let info = prov.describe();
                for scope in &info.authority_scopes {
                    if let Some(existing) = self.authority_map.get(scope) {
                        if existing != pid {
                            return Err(NexusError::new(
                                ErrorCode::DuplicateConflict,
                                format!("authority conflict on scope {scope}: {existing} vs {pid}"),
                            ));
                        }
                    }
                }
            }
            // Step 6: Ensure initial kernel state consistency for existing agents.
            let ids: Vec<String> = self.agents.keys().cloned().collect();
            for aid in &ids {
                self.wake(aid);
                let store = self.new_store();
                self.beliefs.get_or_insert_with(aid.clone(), || store);
            }
            // Step 7: Establish world snapshots and event cursors for registered providers.
            // Isolate individual unavailable providers (V-017) when another provider is healthy; fail
            // initialization when every registered provider is unavailable so no world frontier exists.
            let provider_ids: Vec<String> = self.providers.keys().cloned().collect();
            let mut last_err = None;
            let mut healthy = 0usize;
            for pid in &provider_ids {
                match self.providers[pid].snapshot() {
                    Ok(snap) => {
                        self.failed_providers.remove(pid);
                        self.provider_cursors.entry(pid.clone()).or_insert(snap.cursor);
                        healthy += 1;
                    }
                    Err(e) => {
                        self.failed_providers.insert(pid.clone());
                        last_err = Some(e);
                    }
                }
            }
            if !provider_ids.is_empty() && healthy == 0 {
                return Err(last_err.unwrap_or_else(|| NexusError::new(ErrorCode::ProviderUnavailable, "no world provider available")));
            }
            // Step 8: Reconcile incomplete operations already past deadline.
            let now = self.tick;
            let overdue: Vec<String> = self
                .intents
                .values()
                .filter(|i| matches!(i.status, IntentStatus::Dispatched | IntentStatus::Running) && i.deadline_tick.map_or(false, |d| now > d))
                .map(|i| i.intent_id.clone())
                .collect();
            for id in overdue {
                let agent = {
                    let i = self.intents.get_mut(&id).expect("listed above");
                    i.status = IntentStatus::Reconciling;
                    i.agent_id.clone()
                };
                self.record_event(&agent, event::INTENT_TIMEOUT, &id, "INIT_RECONCILE");
            }
            // Step 9: Scheduler ready (existing queues and cursors validated).
            Ok(())
        })();
        match run {
            Ok(()) => {
                // Step 10: Set the instance status to READY.
                self.state = InstanceState::Ready;
                Ok(())
            }
            Err(e) => {
                self.state = InstanceState::Failed;
                Err(e)
            }
        }
    }

    pub fn start(&mut self) -> Result<()> {
        if self.state == InstanceState::Created {
            self.initialize()?;
        }
        if !matches!(self.state, InstanceState::Ready | InstanceState::Paused) {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("cannot start from {}", self.state.as_str())));
        }
        self.compile_profiles();
        self.state = InstanceState::Running;
        Ok(())
    }

    pub fn pause(&mut self) -> Result<()> {
        if self.state != InstanceState::Running {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "instance is not running"));
        }
        self.state = InstanceState::Paused;
        Ok(())
    }

    /// Graceful drain: stops new intents while preserving and reporting outstanding work (spec §5.2, tw 404).
    /// Only a running or paused instance can begin draining; a repeat is idempotent.
    pub fn drain(&mut self) -> Result<()> {
        if !matches!(self.state, InstanceState::Running | InstanceState::Paused | InstanceState::Draining) {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("cannot drain from {}", self.state.as_str())));
        }
        self.state = InstanceState::Draining;
        Ok(())
    }

    /// Lists non-terminal outstanding work (open intent IDs in canonical order) that must settle before graceful
    /// shutdown completes (spec §5.2, tw 404).
    pub fn drain_outstanding_work(&self) -> Vec<String> {
        self.intents
            .iter()
            .filter(|(_, i)| !i.status.is_terminal())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Completes graceful shutdown into `STOPPED` once all outstanding work has settled (spec §5.2, tw 404).
    /// Refuses while running, failed, already stopped, initializing, or while any non-terminal intent remains.
    pub fn stop(&mut self) -> Result<()> {
        if !matches!(self.state, InstanceState::Created | InstanceState::Ready | InstanceState::Paused | InstanceState::Draining) {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("cannot stop from {}", self.state.as_str())));
        }
        let open = self.drain_outstanding_work();
        if !open.is_empty() {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("cannot stop with {} outstanding intent(s): {}", open.len(), open.join(", ")),
            ));
        }
        self.state = InstanceState::Stopped;
        Ok(())
    }

    pub fn create_agent(&mut self, agent: AgentRecord) -> Result<()> {
        self.reject_if_not_accepting_work("create_agent")?;
        if self.agents.len() >= self.cfg.max_agents {
            return Err(NexusError::new(ErrorCode::WorkLimitReached, "max_agents limit reached"));
        }
        if self.agents.contains_key(&agent.agent_id) || self.retired_ids.contains(&agent.agent_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("agent id {} already used", agent.agent_id)));
        }
        let id = agent.agent_id.clone();
        self.fidelity.grant_lease(&id, "executor:default");
        // A write of the beliefs map is preceded by a wake (3.5 point 1); the id names no actor yet, so this is
        // nothing for now.
        self.wake(&id);
        self.beliefs.insert(id.clone(), self.new_store());
        let has_entity = agent.world_entity.is_some();
        self.wake(&id);
        self.agents.insert(id.clone(), agent);
        // The new actor is awake from its first tick (3.7).
        self.wake(&id);
        // What the world already holds of the actor's beliefs and goals is taken up, when a world that owns them is
        // present.
        if has_entity {
            self.take_up_location(vec![id.clone()]);
            if let Some(pid) = self.beliefs_provider().map(str::to_string) {
                self.take_up_beliefs(&pid, vec![id.clone()]);
            }
            if let Some(pid) = self.goals_provider().map(str::to_string) {
                self.take_up_goals(&pid, vec![id]);
            }
        }
        Ok(())
    }

    /// Grants an actor the observer policies the host lets it read besides its own beliefs and what is public
    /// or witnessed (I-06): an event under one of them reaches the actor, as one under `belief:<entity>` does.
    /// The list replaces what it held.
    pub fn set_agent_observer_policies(&mut self, agent_id: &str, policies: BTreeSet<String>) -> Result<()> {
        self.wake(agent_id);
        let a = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")))?;
        a.observer_policies = policies;
        Ok(())
    }

    /// Retire the agency record, not its world entity. Retain the record as a tombstone (spec 7.2).
    /// A host must first reconcile the actor's outstanding execution or move it out of a cohort.
    pub fn retire_agent(&mut self, agent_id: &str) -> Result<()> {
        let agent = self.agent(agent_id)?;
        if agent.lifecycle == AgentLifecycle::Retired || self.open_intents_of(agent_id) != 0 || self.cohort_of(agent_id).is_some() {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("cannot retire {agent_id}: already retired or still executing")));
        }
        self.wake(&agent_id);
        self.wake(agent_id);
        self.agents.get_mut(agent_id).expect("validated actor").lifecycle = AgentLifecycle::Retired;
        self.retired_ids.insert(agent_id.into());
        Ok(())
    }

    /// Offers a host's observation (spec 15 "Observe"). It waits in the host's lane, delivered at the next step after
    /// the world's carried observations of that pass; at the lane's bound (`max_queue_depth`, 0 counting as 1) it is
    /// refused with backpressure (spec 18: "Reject new work when a hard limit is reached"). The world's carried work
    /// does not hold it back, and it does not hold that work back (spec 13: "Apply aging or a fair queue to prevent
    /// starvation"). One accepted while a decision transaction is prepared survives the transaction's abort.
    pub fn push_observation(&mut self, obs: Observation) -> Result<()> {
        if self.host_inbox.len() >= self.cfg.max_queue_depth.max(1) {
            self.backpressure_rejections += 1;
            return Err(NexusError::new(ErrorCode::WorkLimitReached, "observation queue backpressure"));
        }
        if !self.provisional_tx.is_empty() {
            self.host_offered_in_tx.push(obs.clone());
        }
        self.host_inbox.push_back(obs);
        Ok(())
    }

    /// Runs up to `work_budget` ticks and performs up to `work_budget` individual decisions across the call
    /// (both normalized to at least one as before). Planning stages retain their own work limits.
    /// (Spec 5.3, 13, A9, AN-R02.T3.)
    pub fn step(&mut self, target_tick: Tick, work_budget: usize) -> Result<Tick> {
        if self.state != InstanceState::Running && self.state != InstanceState::Draining {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("cannot step in state {}", self.state.as_str())));
        }
        if target_tick < self.tick {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, "target tick is in the past"));
        }
        // Respect external clock authority (V-018).
        let mut effective_target = target_tick;
        if self.cfg.clock_authority == ClockAuthority::External {
            effective_target = effective_target.min(self.external_authorized_tick);
        }
        // Respect strict provider watermark or bounded-staleness maximum lag (spec §6.3, V-018, tw 412).
        match self.cfg.sync_mode {
            SyncMode::Strict => {
                for (pid, p) in &self.providers {
                    if !self.failed_providers.contains(pid) {
                        effective_target = effective_target.min(p.watermark());
                    }
                }
            }
            SyncMode::BoundedStaleness(max_age) => {
                let bound = max_age.max(0);
                for (pid, p) in &self.providers {
                    if !self.failed_providers.contains(pid) {
                        let ceiling = p.watermark().saturating_add(bound);
                        if effective_target > ceiling {
                            effective_target = ceiling;
                        }
                    }
                }
            }
        }

        self.decision_work_spent = 0;
        let mut budget_left = work_budget.max(1);
        let mut decision_budget = budget_left;
        if self.cfg.host_writes_state_directly {
            // The host has not promised to leave the public fields alone: everything is awake before the first
            // tick and everything is settled after the last, so what it reads or writes between steps is what it
            // saw before (ANIMUS-WP2 3.5 point 4).
            self.wake_all();
        }
        while self.tick < effective_target && budget_left > 0 {
            self.tick += 1;
            budget_left = budget_left.saturating_sub(1);
            self.step_one_tick(&mut decision_budget)?;
        }
        if self.cfg.host_writes_state_directly {
            self.settle_all();
        }
        Ok(self.tick)
    }

    /// Delivers one world event to every agent it may reach, through the perception rules (V-005), and writes
    /// each actor's projections from it when it is the world committing a change to that actor's own
    /// relationships, memberships, capabilities, beliefs or goals (addendum A3, A5.1, A8, A11; AUTH-005).
    ///
    /// Who it may reach is NEXUS's rule, asked of each agent by its id and by its world entity (`may_see`): a
    /// public event reaches every agent that hears broadcasts, and any other reaches the agents it names.
    /// The observations the perception rules yield for one event, to the agents it may reach. Visibility bounds
    /// every sensor (V-005): only existing agents the event may reach. A public event reaches every agent that
    /// hears broadcasts, and no observer is built for it. `pid` is the source each observation is named under.
    fn observations_of(&self, pid: &str, ev: &nexus::Event, typed: &nexus::TypedEvent, who: &Embodied, now: Tick) -> Vec<Shared<Obs>> {
        // Who may see it is asked only of an event some rule makes something of: most of what a world commits back are
        // the echoes of the actors' own beliefs, one for each belief put, and asking every actor about each of them
        // costs the square of how many there are.
        let mut rules = self.sensors.for_event(typed.event_type).peekable();
        if rules.peek().is_none() { return Vec::new(); }
        // Only a broadcast needs all recipients. Resolve a named recipient
        // directly, even under public visibility, and retain payload order.
        let public = ev.visibility == PUBLIC_POLICY;
        let audience = std::cell::OnceCell::new();
        // Each actor by its label, in the order of the actors' ids.
        let labelled = |ids: Vec<String>| -> Vec<nexus::Label> { ids.iter().filter_map(|id| self.agents.label_of(id)).collect() };
        let visible = || audience.get_or_init(|| {
            if public {
                return self.agents.present().iter().copied().filter(|actor| self.agents.at(*actor).is_some_and(|a| self.hears(a))).collect::<Vec<nexus::Label>>();
            }
            let visible: Vec<String> = if ev.visibility == WITNESSED {
                let mut seen_by = BTreeSet::new();
                for witness in ev.witnessed_by() {
                    seen_by.extend(who.as_entity(witness).iter().cloned());
                    if self.agents.contains_key(witness) {
                        seen_by.insert(witness.to_string());
                    }
                }
                seen_by.into_iter().collect()
            } else if let Some(holder) = ev.visibility.strip_prefix(world::BELIEF_POLICY_PREFIX) {
                let may = who.as_entity(holder).iter().chain(&who.granted).filter(|id| may_see(ev, id, &self.agents[*id]));
                may.cloned().collect::<BTreeSet<String>>().into_iter().collect()
            } else {
                // Under any other policy, only an actor the host granted that policy: an actor's own policy is its belief
                // policy (`policies_of`), which is the case above.
                who.granted.iter().filter(|id| may_see(ev, id, &self.agents[*id])).cloned().collect()
            };
            labelled(visible)
        });
        let named = |id: &str| {
            let actor = self.agents.label_of(id)?;
            let agent = self.agents.at(actor)?;
            (if public { self.hears(agent) } else { may_see(ev, id, agent) }).then_some(actor)
        };
        let subject = subject_of(ev);
        let mut observed = Vec::new();
        for sensor in rules {
            let seen = self.sensors.rules[sensor.rule].see(&ev.event_id, &ev.event_type, &subject, || visible().clone(), named, now, |i, _| sensor.read(i, typed, &self.wire, &ev.payload));
            let Some(seen) = seen else { continue };
            // What is learned is named once, whoever learns it.
            let (subject, predicate, source, value) = self.fact_named(&seen.subject, &seen.predicate, pid, &seen.value);
            observed.extend(seen.recipients.iter().map(|recipient| {
                Shared::new(Obs {
                    recipient: *recipient,
                    subject,
                    predicate,
                    value: value.clone(),
                    tick: now,
                    source,
                    confidence: seen.confidence,
                    expiry_tick: seen.expiry_tick,
                    evidence: seen.evidence.clone(),
                })
            }));
        }
        observed
    }

    /// The labels of a fact's subject, its predicate and who told it, and the cell of its value as a belief holds
    /// it. The label space is written only when one of the names is new.
    fn fact_named(&self, subject: &str, predicate: &str, source: &str, value: &Value) -> (nexus::Label, nexus::Label, nexus::Label, nexus::Cell) {
        {
            let space = self.labels.read();
            if let (Some(s), Some(p), Some(from)) = (space.find(subject), space.find(predicate), space.find(source)) {
                if let Some(cell) = self.fact_types.find_cell(p, value, &space) {
                    return (s, p, from, cell);
                }
            }
        }
        self.labels.write(|space| {
            let p = space.intern(predicate);
            (space.intern(subject), p, space.intern(source), self.fact_types.cell(p, value, space))
        })
    }

    /// The observation in labels, its names added to the label space.
    pub(crate) fn obs_in(&self, obs: &Observation) -> Obs {
        self.no_beliefs.obs_of(obs)
    }

    /// A queue of observations as a snapshot holds it: each in text.
    fn queue_value(&self, queue: &VecDeque<Shared<Obs>>) -> Value {
        let space = self.labels.read();
        Value::List(queue.iter().map(|o| o.to_observation(&space).to_value()).collect())
    }

    /// Delivers one world event to every agent it may reach, through the perception rules (V-005), and writes
    /// each actor's projections from it when it is the world committing a change to that actor's own
    /// relationships, memberships, capabilities, beliefs or goals (addendum A3, A5.1, A8, A11; AUTH-005).
    ///
    /// Who it may reach is NEXUS's rule, asked of each agent by its id and by its world entity (`may_see`): a
    /// public event reaches every agent that hears broadcasts, and any other reaches the agents it names.
    fn perceive_event(&mut self, pid: &str, ev: &nexus::Event, who: &Embodied, now: Tick) {
        self.sync_sensors();
        let typed = self.wire.event(ev);
        let observed = self.observations_of(pid, ev, &typed, who, now);
        self.perceive_with(ev, who, self.sensors.projection(typed.event_type), observed);
    }

    /// Applies an event whose observations are computed: the projections from the event (spec 5.3 step 2), then
    /// each observation carried to the queue (step 3). Neither depends on the other: the projections write where
    /// an actor is and what it holds, and visibility reads what an actor is.
    ///
    /// `projection` is the one that reads events of this type, looked up by the type's label: an event is not put
    /// to each projection in turn to be told it is not theirs.
    fn perceive_with(&mut self, ev: &nexus::Event, who: &Embodied, projection: Option<crate::sensors::Projection>, observed: Vec<Shared<Obs>>) {
        use crate::sensors::Projection;
        match projection {
            Some(Projection::Location) => self.project_location(ev, who),
            Some(Projection::Relationship) => self.project_relationship(ev, who),
            Some(Projection::Membership) => self.project_membership(ev, who),
            Some(Projection::Capability) => self.project_capability(ev, who),
            Some(Projection::Belief) => self.project_belief(ev, who),
            Some(Projection::Goal) => self.project_goal(ev, who),
            None => {}
        }
        for obs in observed {
            self.carry_obs(obs);
        }
    }

    /// The actors whose entity is `entity` and that may see `ev`, in id order.
    fn concerned(&self, ev: &nexus::Event, who: &Embodied, entity: &str) -> Vec<String> {
        who.as_entity(entity).iter().filter(|id| may_see(ev, id, &self.agents[*id])).cloned().collect()
    }

    /// The event as the composition delivers it: as it was committed, with the actor ids of the entities it names
    /// added under `agents` for the perception rules. Its payload, its parties and its visibility are its own.
    /// Only the perception rules read them there, so an event no rule makes anything of is seen as it is.
    fn nexus_view<'a>(&self, event: &'a nexus::Event, who: &Embodied) -> Cow<'a, nexus::Event> {
        if !self.labels.find(&event.event_type).is_some_and(|ty| self.sensors.needs_aliases(ty)) {
            return Cow::Borrowed(event);
        }
        let fields = who.by_world.get(&event.source).map(|actors| event.actor_fields(|entity| actors.get(entity).cloned())).unwrap_or_default();
        if fields.is_empty() {
            return Cow::Borrowed(event);
        }
        let mut payload = event.payload.as_map().cloned().unwrap_or_default();
        payload.insert("agents".into(), Value::Map(fields.into()));
        Cow::Owned(event.with_payload(Value::Map(payload.into())))
    }

    /// Whether the observation queue has room for one more. A depth of 0 admits the kernel's own work one at a
    /// time: nothing the kernel accepted is lost; what a host pours in is still refused at its bound.
    fn queue_has_room(&self) -> bool {
        self.observation_queue.len() < self.cfg.max_queue_depth.max(1)
    }

    /// Queues an observation the kernel itself made, for this tick's drain; when the queue has no room for it, or
    /// older work already waits, it waits behind that work instead of being refused (spec 13: deferred work is
    /// carried forward, nothing dropped). What a host pours in goes through `push_observation`, whose refusal is
    /// the bound's (V-021).
    pub(crate) fn carry_observation(&mut self, obs: Observation) {
        let obs = self.obs_in(&obs);
        self.carry_obs(Shared::new(obs));
    }

    /// As [`carry_observation`](Self::carry_observation), of an observation already in labels.
    fn carry_obs(&mut self, obs: Shared<Obs>) {
        if self.deferred_observations.is_empty() && self.queue_has_room() {
            self.observation_queue.push_back(obs);
        } else {
            self.deferred_observations.push_back(obs);
        }
    }

    /// How many more committed events the kernel may take from `source` now (spec 18: a hard limit on queue entries).
    /// `None` at the limit: the read is refused, reported once per refusal as `observation.backlog` with the number
    /// carried, and the events stay in the world's journal.
    fn carry_room(&mut self, source: &str) -> Option<usize> {
        let carried = self.deferred_events.len();
        let room = self.cfg.max_carried_events.saturating_sub(carried);
        if room == 0 {
            self.record_event(source, event::OBSERVATION_BACKLOG, &carried.to_string(), "CARRIED_LIMIT");
            return None;
        }
        Some(room)
    }

    /// Moves carried observations back into the queue, in order, as long as it has room.
    fn admit_deferred(&mut self) {
        while self.queue_has_room() {
            let Some(obs) = self.deferred_observations.pop_front() else { break };
            self.observation_queue.push_back(obs);
        }
    }

    /// Writes an actor's location from the world's committed event: `individual.arrived`, which is what
    /// `core:relocate_individual` commits (AUTH-005: the kernel updates its projections from provider events;
    /// spec 15: an adapter keeps no copy of position). The individual is the payload's `individual` and the
    /// place its `place`; only an actor that is the individual writes its location, the place as the world
    /// names it (an actor with no world entity is its own entity, as for every projection). Who may see the
    /// event is not asked: an actor's own whereabout is not information it may lack (5.3 applies events to
    /// the projections in step 2 and sorts observations by visibility in step 3). An event that does not say
    /// where writes nothing: nothing is guessed.
    fn project_location(&mut self, ev: &nexus::Event, who: &Embodied) {
        if ev.event_type != world::INDIVIDUAL_ARRIVED {
            return;
        }
        let Some(individual) = ev.payload.get("individual").and_then(Value::as_str) else { return };
        let Some(place) = ev.payload.get("place").and_then(Value::as_str).filter(|s| !s.is_empty()) else { return };
        for id in who.as_entity(individual) {
            self.wake(&id);
            if let Some(a) = self.agents.get_mut(id) {
                a.location = Some(place.to_string());
            }
            self.record_caused_event(id, event::LOCATION_PROJECTED, place, "COMMITTED", vec![ev.event_id.clone()]);
        }
    }

    /// Writes an actor's relationship summaries from the world's committed event. The event is the world's
    /// `relationship.dimension_changed`: its parties are `subjects: [from, to]` and it carries `dimension` and
    /// `value`. Only an actor that is `from`, and that may see the event, writes `<to>.<dimension>`; what
    /// others feel about the actor, a stranger's relationship, and a concealed dealing (addendum A8) are not
    /// its summary. Nothing is estimated: the value is the world's.
    fn project_relationship(&mut self, ev: &nexus::Event, who: &Embodied) {
        if ev.event_type != world::RELATIONSHIP_DIMENSION_CHANGED {
            return;
        }
        let Some(dimension) = ev.payload.get("dimension").and_then(Value::as_str) else { return };
        let Some(value) = ev.payload.get("value").and_then(Value::as_int) else { return };
        let parties = subjects_of(ev);
        let [from, to] = parties.as_slice() else { return };
        // The key the actor's summary is written under.
        let key = format!("{to}.{dimension}");
        for id in self.concerned(ev, who, from) {
            self.wake(&id);
            if let Some(bs) = self.beliefs.get_mut(&id) {
                bs.relationships.insert(key.clone(), value);
            }
            self.record_caused_event(&id, event::RELATIONSHIP_SUMMARIZED, &key, "COMMITTED", vec![ev.event_id.clone()]);
        }
    }

    /// Writes an actor's memberships from the world's committed event: `membership.started` and
    /// `membership.ended`, which are what `core:add_member` and `core:remove_member` commit (addendum A3,
    /// A5.1: membership is the world's). The institution and the individual are the event's subjects, in that
    /// order. Only an actor that is the individual, and that may see the event, takes up or lays down the
    /// institution. Nothing is inferred: who else is a member is not the actor's projection.
    fn project_membership(&mut self, ev: &nexus::Event, who: &Embodied) {
        let joined = match ev.event_type.as_str() {
            world::MEMBERSHIP_STARTED => true,
            world::MEMBERSHIP_ENDED => false,
            _ => return,
        };
        let parties = subjects_of(ev);
        let [institution, individual] = parties.as_slice() else { return };
        for id in self.concerned(ev, who, individual) {
            self.wake(&id);
            if let Some(a) = self.agents.get_mut(&id) {
                if joined {
                    a.memberships.insert(institution.clone());
                } else {
                    a.memberships.remove(institution);
                }
            }
            self.record_caused_event(&id, event::MEMBERSHIP_PROJECTED, institution, if joined { "STARTED" } else { "ENDED" }, vec![ev.event_id.clone()]);
        }
    }

    /// Writes an actor's capabilities from the world's committed grants: `authority.granted` and
    /// `authority.revoked`, which are what `core:grant_authority` and `core:revoke_authority` commit (addendum
    /// A8: the capabilities that decide whether an action is allowed are the world's). The grant's subject is
    /// the event's subject (for a revocation, which names the grant first, its last subject); the payload's
    /// `action` is the capability. An `allow` adds it; a `deny`, and a revocation, remove it. The event must
    /// say which action it is about: the kernel reads no grant record and does not guess. A grant to an
    /// institution or an office is not the actor's; who inherits a grant is the world's rule (AN-A005).
    fn project_capability(&mut self, ev: &nexus::Event, who: &Embodied) {
        let subject = subject_of(ev);
        let (subject, allowed, reason) = match ev.event_type.as_str() {
            world::AUTHORITY_GRANTED => match ev.payload.get("effect").and_then(Value::as_str) {
                Some("deny") => (subject, false, "DENY"),
                _ => (subject, true, "ALLOW"),
            },
            world::AUTHORITY_REVOKED => (subjects_of(ev).pop().unwrap_or_default(), false, "REVOKED"),
            _ => return,
        };
        let Some(action) = ev.payload.get("action").and_then(Value::as_str).map(str::to_string) else { return };
        for id in if subject.is_empty() { Vec::new() } else { self.concerned(ev, who, &subject) } {
            self.wake(&id);
            if let Some(a) = self.agents.get_mut(&id) {
                if allowed {
                    a.capabilities.insert(action.clone());
                } else {
                    a.capabilities.remove(&action);
                }
            }
            self.record_caused_event(&id, event::CAPABILITY_PROJECTED, &action, reason, vec![ev.event_id.clone()]);
        }
        // A grant to a registered collective is the scope it may delegate (A5.2: the world authority validates the
        // issuer's rights). The grant's action is the scope.
        if let Some(c) = self.collectives.get_mut(&subject) {
            if allowed {
                c.granted_scopes.insert(action.clone());
            } else {
                c.granted_scopes.remove(&action);
            }
            self.record_caused_event(&subject, event::CAPABILITY_PROJECTED, &action, reason, vec![ev.event_id.clone()]);
        }
    }

    /// Writes an actor's belief from the world's committed record: `belief.updated`, which is what
    /// `core:set_belief` commits (addendum A11: when the world owns a belief, the local projection is updated
    /// from the committed record). The holder and what the belief is about are the subjects; the payload holds
    /// `holder`, `subject`, `predicate`, `value` and `confidence`, and `sources` when the world says them. For
    /// the actor that is the holder, and that may see the event, the belief is the world's: value, confidence,
    /// sources (when given; else what the actor had), the tick, and not inferred. Nothing is estimated and
    /// nothing is guessed: an event that does not say what the belief now is writes nothing, and another
    /// holder's belief is not the actor's.
    fn project_belief(&mut self, ev: &nexus::Event, who: &Embodied) {
        // A batch (beliefs.updated) carries each committed belief under `beliefs`; each is projected as the single
        // event's would be.
        if ev.event_type == world::BELIEFS_UPDATED {
            if let Some(entries) = ev.payload.get("beliefs").and_then(Value::as_list) {
                for entry in entries {
                    self.project_one_belief(ev, ev.payload.get("holder").or_else(|| entry.get("holder")), entry, who);
                }
            }
            return;
        }
        if ev.event_type != world::BELIEF_UPDATED {
            return;
        }
        self.project_one_belief(ev, ev.payload.get("holder"), &ev.payload, who);
    }

    /// One committed belief: `said` is what the event says of it, and `holder` whose it is.
    fn project_one_belief(&mut self, ev: &nexus::Event, holder: Option<&Value>, said: &Value, who: &Embodied) {
        fn text(v: Option<&Value>) -> Option<&str> {
            v.and_then(Value::as_str).filter(|s| !s.is_empty())
        }
        let (Some(holder), Some(subject), Some(predicate)) = (text(holder), text(said.get("subject")), text(said.get("predicate"))) else { return };
        let Some(value) = said.get("value").filter(|v| **v != Value::Null) else { return };
        let Some(confidence) = said.get("confidence").and_then(Value::as_int) else { return };
        let sources: Option<Vec<&str>> = said.get("sources").and_then(Value::as_list).map(|l| l.iter().filter_map(Value::as_str).collect());
        for id in self.concerned(ev, who, holder) {
            self.confirm_projected(&id, subject, predicate, value, confidence, sources.as_deref(), ev.tick, &ev.event_id);
        }
    }

    fn confirm_projected(&mut self, id: &str, subject: &str, predicate: &str, value: &Value,
        confidence: i64, sources: Option<&[&str]>, tick: Tick, event_id: &str) {
        let evidence = || Value::map([("event", event_id.into())]);
        let changed = self.write_belief(id, subject, predicate, value, confidence.clamp(0, 1000), sources, tick, evidence);
        self.record_caused_event(id, event::BELIEF_PROJECTED, &format!("{subject}.{predicate}"),
            if changed { "CHANGED" } else { "CONFIRMED" }, vec![event_id.to_owned()]);
    }

    // The common echo from the world carries one holder and many changes.
    // Only the actor ids that own the named entity are candidates. Witness
    // lists, scripted sensors and custom visibility policies keep the full
    // event path, which can also defer the page for queue pressure.
    fn project_batch(&mut self, ev: &nexus::TypedEvent, who: &Embodied) -> bool {
        let Some((kind, holder, entries)) = self.sensors.belief_batch else { return false };
        if ev.event_type != kind || self.sensors.for_event(kind).next().is_some() { return false; }
        let visibility = self.labels.name(ev.visibility);
        let policy_holder = visibility.strip_prefix(world::BELIEF_POLICY_PREFIX);
        if visibility.as_ref() != PUBLIC_POLICY && policy_holder.is_none() { return false; }
        let (header, batch) = self.wire.schemas(|s| (ev.field(holder, s), ev.field(entries, s).rows()));
        let Some(batch) = batch else { return false };
        if batch.fields().len() != 8 { return false; }
        let owner = match header {
            nexus::Cell::Label(id) => self.labels.name(*id),
            nexus::Cell::Data(value) if value.as_str().is_some() => std::sync::Arc::from(value.as_str().unwrap()),
            _ => return false,
        };
        if owner.is_empty() { return false; }
        let actors = who.as_entity(&owner);
        if actors.is_empty() { return true; }
        for row in batch.iter() {
            let (Some(subject), Some(predicate), Some(confidence)) =
                (row[2].as_label(), row[3].as_label(), row[5].as_int()) else { continue };
            let subject = self.labels.name(subject);
            let predicate = self.labels.name(predicate);
            if subject.is_empty() || predicate.is_empty() { continue; }
            let value;
            let content = match &row[4] {
                nexus::Cell::Absent | nexus::Cell::Null => continue,
                nexus::Cell::Data(data) => data.as_ref(),
                cell => {
                    value = cell.value_or_unknown(&self.labels.read());
                    &value
                }
            };
            let sources: Option<Vec<&str>> = row[6].as_data().and_then(Value::as_list)
                .map(|items| items.iter().filter_map(Value::as_str).collect());
            for id in actors {
                if policy_holder.is_some_and(|allowed| allowed != owner.as_ref())
                    && !self.agents[id].observer_policies.iter().any(|p| p == visibility.as_ref()) {
                    continue;
                }
                self.confirm_projected(id, &subject, &predicate, content, confidence, sources.as_deref(), ev.tick, ev.event_id.as_str());
            }
        }
        true
    }

    /// Writes one belief of `agent_id` as the world has it, and marks what rests on it: a changed value marks
    /// the actor's plan for validation (spec 10.3), and any word from the world moves what the actor's utility
    /// reads, so it is a decision event (spec 13). `sources`, when given, replace what the actor had; else they
    /// are kept (a world whose event does not say them). `evidence` is what a belief the actor did not hold rests on.
    /// Returns whether the value changed.
    fn write_belief(&mut self, agent_id: &str, subject: &str, predicate: &str, value: &Value, confidence: i64, sources: Option<&[&str]>, tick: Tick, evidence: impl FnOnce() -> Value) -> bool {
        self.wake(&agent_id);
        let before = self.held_in_text(agent_id, subject, predicate, value);
        let changed = match self.beliefs.get_mut(agent_id) {
            None => false,
            Some(bs) => bs.confirm(subject, predicate, value, confidence, sources, tick).unwrap_or_else(|| {
                let (subject, predicate) = (subject.to_string(), predicate.to_string());
                let sources = sources.unwrap_or(&[]).iter().map(|s| s.to_string()).collect();
                let belief = Belief { subject: subject.clone(), predicate: predicate.clone(), value: value.clone(), confidence, sources, updated_tick: tick, expiry_tick: None, inferred: false, evidence: evidence(), placed: true };
                bs.put(belief);
                true
            }),
        };
        if changed {
            self.fact_changed(agent_id, subject, predicate);
        }
        // The world's word is a decision event when it says something the actor did not hold (see `deliver_queued`):
        // the echo of the actor's own belief, committed as it was offered, is not.
        if before != self.held_in_text(agent_id, subject, predicate, value) {
            self.decide_by(agent_id, self.tick);
        }
        changed
    }

    /// Writes an actor's goal from the world's committed record (addendum A11: when the world owns a goal, the
    /// local projection is updated from the committed record). The individual is the event's subject; the payload
    /// holds `id`, `individual` and `name`. For the actor that is the individual, and that may see the event:
    /// `goal.set` naming a goal the kernel has a definition for makes it the actor's current goal, from the
    /// event's tick, with the plan marked for validation (spec 10.3) and the actor woken (spec 13). A name the
    /// kernel has no definition for is not adopted, since it cannot plan a goal it has no definition for (spec
    /// 9.2), and is logged as unknown. `goal.cancelled`, `goal.completed` and `goal.expired` for the actor's
    /// current goal clear it, mark the plan for validation and wake the actor: the world's word is final for
    /// whether the actor still pursues the goal. An end for another individual's goal, or one the actor may not
    /// see, writes nothing. A goal so ended, current or not, is kept as ended (`AgentRecord::ended_goals`) and is
    /// not the actor's own choice again until the world sets it (NEXUS 7). The one end that is not kept is the
    /// world's record of the actor's own choice to leave a goal for another: the actor ended nothing but its
    /// pursuit, and may come back to it (spec 9.2: the goal is selected among the eligible ones).
    fn project_goal(&mut self, ev: &nexus::Event, who: &Embodied) {
        let status = if ev.event_type == world::GOAL_SET {
            "SET"
        } else if ev.event_type == world::GOAL_CANCELLED {
            "CANCELLED"
        } else if ev.event_type == world::GOAL_COMPLETED {
            "COMPLETED"
        } else if ev.event_type == world::GOAL_EXPIRED {
            "EXPIRED"
        } else {
            return;
        };
        let text = |k: &str| ev.payload.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let (Some(individual), Some(name)) = (text("individual"), text("name")) else { return };
        let Some(id) = self.concerned(ev, who, &individual).into_iter().next() else { return };
        if status == "SET" {
            // The kernel cannot plan a goal it has no definition for (spec 9.2), so it does not adopt the name: the
            // world's record stands, and the actor's does not move.
            if !self.goals.iter().any(|g| g.id == name) {
                self.record_caused_event(&id, event::GOAL_UNKNOWN, &name, status, vec![ev.event_id.clone()]);
                return;
            }
            self.wake(&id);
            if let Some(a) = self.agents.get_mut(&id) {
                a.current_goal = Some(name.clone());
                a.goal_since_tick = ev.tick;
                // Set afresh by the world: pursue-able again by the actor's own choice.
                a.ended_goals.remove(&name);
            }
        } else {
            // Ended by the world's word, current or not: the actor's own selection does not choose it again until
            // the world sets it (NEXUS 7). The actor's own cancel, as the world committed it, is not such a word:
            // it takes nothing from what the actor may choose, and gives back nothing the world has ended.
            let own_cancel = status == "CANCELLED" && self.is_own_cancel(ev, &id, &name);
            let is_current = self.agents.get(&id).and_then(|a| a.current_goal.as_deref()) == Some(name.as_str());
            self.wake(&id);
            if let Some(a) = self.agents.get_mut(&id) {
                if !own_cancel {
                    a.ended_goals.insert(name.clone());
                }
                if is_current {
                    a.current_goal = None;
                }
            }
            if !is_current {
                self.record_caused_event(&id, event::GOAL_PROJECTED, &name, status, vec![ev.event_id.clone()]);
                return;
            }
        }
        // Marked for validation (spec 10.3): replanned at the next decision. A word from the world about the goal
        // is a decision event (spec 13): an agent that decides only now and then is woken.
        if let Some(plan) = self.plans.row_mut(&id) {
            plan.invalidate();
        }
        self.wake(&id);
        if let Some(a) = self.agents.get_mut(&id) {
            a.next_decision_tick = a.next_decision_tick.min(self.tick);
        }
        self.record_caused_event(&id, event::GOAL_PROJECTED, &name, status, vec![ev.event_id.clone()]);
    }

    /// Takes up where the world holds each of `agent_ids`: an actor with a world entity and no location of its
    /// own asks the world its entity names (its `instance_id`) for the record's `place_id`, as
    /// `SharedQuery::EntityAttr` (spec 6.3: a snapshot is taken up beside the stream; AUTH-005; spec 15: the
    /// adapter keeps no copy of position). Done when a world is registered, when an actor is created while its
    /// world is, and on a restore with it present. A location the actor already has is kept: the world said
    /// nothing about a change, and an arrival will. An actor with no world entity is not asked (AN-V042).
    /// Nothing is logged: this is where the stream starts, not a change the stream carries.
    fn take_up_location(&mut self, agent_ids: Vec<String>) {
        for agent_id in agent_ids {
            let Some((pid, entity)) = self
                .agents
                .get(&agent_id)
                .filter(|a| a.location.is_none() && a.world_entity.is_some())
                .map(|a| (a.world_entity.as_ref().map(|r| r.instance_id.clone()).unwrap_or_default(), a.entity_id()))
            else {
                continue;
            };
            let Ok(answer) = self
                .providers
                .get(&pid)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {pid}")))
                .and_then(|p| p.query(&nexus::SharedQuery::EntityAttr { entity_id: entity, key: world::PLACE_ATTR.to_string() }.to_value()))
            else {
                continue;
            };
            let items = match answer {
                Value::Null => Vec::new(),
                Value::List(items) => items,
                item => vec![item],
            };
            let Some(place) = items.first().and_then(|i| i.get("value")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string) else { continue };
            self.wake(&agent_id);
            if let Some(a) = self.agents.get_mut(&agent_id) {
                a.location = Some(place);
            }
        }
    }

    /// Takes up the beliefs the world holds for each of `agent_ids`, from its answer to `SharedQuery::Beliefs`
    /// (spec 6.3: a snapshot is taken up beside the event stream; addendum A11). Done when a world that owns
    /// beliefs is registered, when an actor is created while one is registered, and on a restore with one
    /// present. The world scopes its answer to the holder's belief policy: where the kernel's observer may not
    /// read it, it is empty and nothing is written. A belief the actor holds that the world does not list stays:
    /// the world said nothing about it. Nothing is put to the world, and nothing is logged: this is where the
    /// stream starts, not a change the stream carries.
    fn take_up_beliefs(&mut self, provider_id: &str, agent_ids: Vec<String>) {
        if self.beliefs_provider() != Some(provider_id) {
            return;
        }
        for agent_id in agent_ids {
            let Some(entity) = self.agents.get(&agent_id).filter(|a| a.world_entity.is_some()).map(AgentRecord::entity_id) else { continue };
            let Ok(answer) = self
                .providers
                .get(provider_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {provider_id}")))
                .and_then(|p| p.query(&nexus::SharedQuery::Beliefs { holder: entity, subject: None }.to_value()))
            else {
                continue;
            };
            let items = match answer {
                Value::Null => Vec::new(),
                Value::List(items) => items,
                item => vec![item],
            };
            for item in items {
                let text = |k: &str| item.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
                let (Some(subject), Some(predicate), Some(value), Some(confidence)) = (text("subject"), text("predicate"), item.get("value").filter(|v| **v != Value::Null), item.get("confidence").and_then(Value::as_int)) else { continue };
                let sources: Vec<&str> = item.get("sources").and_then(Value::as_list).unwrap_or(&[]).iter().filter_map(Value::as_str).collect();
                let evidence = || item.get("id").and_then(Value::as_str).map_or(Value::Null, |id| Value::map([("record", id.into())]));
                self.write_belief(&agent_id, subject, predicate, value, confidence.clamp(0, 1000), Some(&sources), self.tick, evidence);
            }
        }
    }

    /// Takes up the goal the world holds for each of `agent_ids`, from its answer to `SharedQuery::Goals` (spec
    /// 6.3: a snapshot is taken up beside the event stream; addendum A11). Done when a world that owns goals is
    /// registered, when an actor is created while one is registered, and on a restore with one present. The first
    /// goal the world lists as active, among those the kernel has a definition for, becomes the actor's current
    /// goal when it has none (it cannot plan a goal it has no definition for, spec 9.2); a goal the actor already
    /// holds is kept. Where the kernel's observer may not read the answer, it is empty and nothing is written.
    /// Nothing is put to the world, and nothing is logged: this is where the stream starts, not a change the
    /// stream carries.
    fn take_up_goals(&mut self, provider_id: &str, agent_ids: Vec<String>) {
        if self.goals_provider() != Some(provider_id) {
            return;
        }
        for agent_id in agent_ids {
            if self.agents.get(&agent_id).map_or(true, |a| a.world_entity.is_none() || a.current_goal.is_some()) {
                continue;
            }
            let entity = self.agents[&agent_id].entity_id();
            let Ok(answer) = self
                .providers
                .get(provider_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {provider_id}")))
                .and_then(|p| p.query(&nexus::SharedQuery::Goals { holder: entity, name: None }.to_value()))
            else {
                continue;
            };
            let items = match answer {
                Value::Null => Vec::new(),
                Value::List(items) => items,
                item => vec![item],
            };
            let active = || items.iter().filter(|i| i.get("status").and_then(Value::as_str) == Some("active")).filter_map(|i| i.get("name").and_then(Value::as_str));
            let Some(name) = active().find(|n| self.goals.iter().any(|g| &g.id == *n)).map(str::to_string) else { continue };
            self.wake(&agent_id);
            if let Some(a) = self.agents.get_mut(&agent_id) {
                a.current_goal = Some(name);
                a.goal_since_tick = self.tick;
            }
        }
    }

    /// What every request of the world has in common: observation mode issues nothing (V-003), the actor
    /// (`agent_id`, when the request is an actor's) must exist, and so must the provider.
    fn asking(&self, provider_id: &str, agent_id: Option<&str>, command_id: &str, what: &str) -> Result<()> {
        if self.cfg.deployment_mode == DeploymentMode::Observation {
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("observation mode issues no {what} for {command_id}")));
        }
        if let Some(agent_id) = agent_id {
            self.agent(agent_id)?;
        }
        if !self.providers.contains_key(provider_id) {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {provider_id}")));
        }
        Ok(())
    }

    fn ask_provider(&mut self, provider_id: &str) -> Result<&mut (dyn WorldProvider + 'static)> {
        self.providers.get_mut(provider_id).map(|b| b.as_mut()).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {provider_id}")))
    }

    /// Asks the world to set one dimension of the actor's relationship to `to` (addendum A8: the world owns
    /// relationships, so the kernel submits a permitted update instead of mutating its copy). The summary
    /// changes only when the world commits the change and the actor perceives it. Observation mode issues
    /// nothing (V-003).
    pub fn request_relationship_update(&mut self, provider_id: &str, agent_id: &str, to: &str, dimension: &str, value: i64, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, Some(agent_id), command_id, "relationship update")?;
        let from = self.agent(agent_id)?.entity_id();
        self.ask_provider(provider_id)?.submit(
            command_id,
            world::SET_DIMENSION,
            &Value::map([("from", from.as_str().into()), ("to", to.into()), ("dimension", dimension.into()), ("value", value.into())]),
        )
    }

    /// Asks the world to make the actor a member of `institution` (addendum A3, A5.1: membership is the world's,
    /// so the kernel submits the world's own `core:add_member`). The projection changes only when the world
    /// commits the change and the actor perceives it. Observation mode issues nothing (V-003).
    pub fn request_membership(&mut self, provider_id: &str, agent_id: &str, institution: &str, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, Some(agent_id), command_id, "membership request")?;
        let individual = self.agent(agent_id)?.entity_id();
        self.ask_provider(provider_id)?.submit(command_id, world::ADD_MEMBER, &Value::map([("institution", institution.into()), ("individual", individual.into())]))
    }

    /// Asks the world to end the actor's membership of `institution` (`core:remove_member`), as
    /// `request_membership` asks for it to start.
    pub fn request_membership_end(&mut self, provider_id: &str, agent_id: &str, institution: &str, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, Some(agent_id), command_id, "membership request")?;
        let individual = self.agent(agent_id)?.entity_id();
        self.ask_provider(provider_id)?.submit(command_id, world::REMOVE_MEMBER, &Value::map([("institution", institution.into()), ("individual", individual.into())]))
    }

    /// Asks the world to let the actor do `action` (addendum A8: the capabilities that decide whether an action
    /// is allowed are the world's, so the kernel submits the world's own `core:grant_authority`: an `allow` to
    /// the actor's world entity). The projection changes only when the world commits the grant and the actor
    /// perceives it. Observation mode issues nothing (V-003).
    pub fn request_capability_grant(&mut self, provider_id: &str, agent_id: &str, action: &str, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, Some(agent_id), command_id, "capability grant")?;
        let subject = self.agent(agent_id)?.entity_id();
        self.ask_provider(provider_id)?.submit(command_id, world::GRANT_AUTHORITY, &Value::map([("subject", subject.into()), ("action", action.into()), ("effect", "allow".into())]))
    }

    /// Asks the world to end a grant, by the id the world gave it (`core:revoke_authority`). The grant is the
    /// world's record: the kernel names it and holds nothing of it.
    pub fn request_capability_revoke(&mut self, provider_id: &str, grant: &str, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, None, command_id, "capability revocation")?;
        self.ask_provider(provider_id)?.submit(command_id, world::REVOKE_AUTHORITY, &Value::map([("grant", grant.into())]))
    }

    /// The world that owns persistent beliefs, when there is one: the first registered provider, in id order,
    /// whose descriptor declares `nexus::ownership::family::BELIEFS` (NEXUS §7). `None` when the kernel runs
    /// alone or beside a world of another kind: its own belief store is then the record (addendum A3).
    fn beliefs_provider(&self) -> Option<&str> {
        self.providers.iter().find(|(_, p)| p.describe().authority_scopes.iter().any(|s| s == nexus::ownership::family::BELIEFS)).map(|(id, _)| id.as_str())
    }

    /// Asks the world to record what the actor believes (NEXUS §7: persistent beliefs are the world's in the
    /// integrated profile, so the kernel submits the world's own `core:set_belief` instead of keeping the only
    /// copy; addendum A3, A11). `holder` is the actor's world entity and `proposition` is `{subject, predicate,
    /// value}`; `source` and `channel` say where the actor learned it. The kernel's own store does not change: it
    /// is rewritten when the world commits `belief.updated` and the actor perceives it. Observation mode issues
    /// nothing (V-003).
    pub fn request_belief_update(&mut self, provider_id: &str, agent_id: &str, subject: &str, predicate: &str, value: Value, confidence: i64, source: &str, channel: &str, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, Some(agent_id), command_id, "belief update")?;
        let params = self.belief_parameters(agent_id, subject, predicate, value, confidence, source, channel)?;
        self.ask_provider(provider_id)?.submit(command_id, world::SET_BELIEF, &params)
    }

    /// What a belief put carries: the holder (the actor's world entity), the proposition, the confidence and where
    /// the actor learned it. Shared by the own-provider path and the composition path.
    fn belief_parameters(&self, agent_id: &str, subject: &str, predicate: &str, value: Value, confidence: i64, source: &str, channel: &str) -> Result<Value> {
        let holder = self.agent(agent_id)?.entity_id();
        Ok(Self::held_by(&holder, Self::belief_entry(subject, predicate, value, confidence, source, channel)))
    }

    /// A belief as one of several put for one holder: the put without the holder.
    fn belief_entry(subject: &str, predicate: &str, value: Value, confidence: i64, source: &str, channel: &str) -> Value {
        Value::map([
            ("proposition", Value::map([("subject", subject.into()), ("predicate", predicate.into()), ("value", value)])),
            ("confidence", confidence.clamp(0, 1000).into()),
            ("source", source.into()),
            ("channel", channel.into()),
        ])
    }

    /// The entry as a put of its own.
    fn held_by(holder: &str, mut entry: Value) -> Value {
        if let Value::Map(m) = &mut entry {
            m.insert("holder".into(), holder.into());
        }
        entry
    }

    /// The intent a belief put becomes in the composition profile: submitted by the composition at B3 in the
    /// kernel's name, under the actor, with the id a replay would resubmit (NEXUS §9).
    fn offered_intent(&self, agent_id: &str, action_type: &str, parameters: Value, operation_id: &str) -> nexus::Intent {
        nexus::Intent {
            operation_id: operation_id.into(),
            issuer_id: format!("animus:{}", self.cfg.instance_id),
            actor_ref: Some(agent_id.into()),
            action_type: action_type.into(),
            schema_version: 1,
            effective_tick: None,
            expected_revisions: Default::default(),
            execution_epoch: None,
            parameters,
        }
    }

    /// Whether the world the composition handed the kernel at B2 declares `family` (NEXUS §7): in the composition
    /// profile that is how the kernel knows the world owns beliefs or goals.
    fn contract_world_owns(&self, family: &str) -> bool {
        self.contract_families.contains(family)
    }

    /// Records the world's answer to a put the kernel made through the composition, by the put's id.
    fn remember_offer_receipt(&mut self, receipt: nexus::Receipt) {
        let id = receipt.operation_id.clone();
        let Some((agent, goal)) = self.offered_ids.remove(&id) else { return };
        if id.contains(":belief:") || id.contains(":beliefs:") {
            // The world did not take the put: what was put with it is the actor's alone again. Which of the actor's
            // beliefs that was is not kept, so all of them are, and each is put again by its next telling.
            if refuses(receipt.status) {
                self.unplace(&agent);
            }
            self.belief_receipt_order.push_back((&id).into());
            while self.belief_receipt_order.len() > MAX_BELIEF_RECEIPTS {
                if let Some(old) = self.belief_receipt_order.pop_front() {
                    self.belief_receipts.remove(&old);
                }
            }
            self.belief_receipts.insert(id, receipt);
        } else {
            self.record_event(&agent, event::GOAL_PUT, goal.as_deref().unwrap_or(""), receipt.status.as_str());
            self.goal_receipt_order.push_back((&id).into());
            while self.goal_receipt_order.len() > MAX_GOAL_RECEIPTS {
                if let Some(old) = self.goal_receipt_order.pop_front() {
                    self.goal_receipts.remove(&old);
                }
            }
            self.goal_receipts.insert(id, receipt);
        }
    }

    /// The world that owns persistent goals, when there is one: the first registered provider, in id order, whose
    /// descriptor declares `nexus::ownership::family::GOALS` (NEXUS §7). `None` when the kernel runs alone or beside
    /// a world of another kind: its own goal record is then the record (addendum A3).
    fn goals_provider(&self) -> Option<&str> {
        self.providers.iter().find(|(_, p)| p.describe().authority_scopes.iter().any(|s| s == nexus::ownership::family::GOALS)).map(|(id, _)| id.as_str())
    }

    /// Asks the world to record what the actor pursues (NEXUS §7: persistent goals are the world's in the
    /// integrated profile, so the kernel submits the world's own `core:set_goal` instead of keeping the only
    /// copy; addendum A3, A11). `Some(name)` sets the goal for the actor's world entity; `None` cancels the
    /// actor's current goal by name, and with no current goal there is nothing to cancel: refused locally, nothing
    /// sent. The kernel's own record does not change: it is rewritten when the world commits `goal.set` or
    /// `goal.cancelled` and the actor perceives it. Observation mode issues nothing (V-003).
    pub fn request_goal_update(&mut self, provider_id: &str, agent_id: &str, goal: Option<&str>, command_id: &str) -> Result<nexus::Receipt> {
        self.asking(provider_id, Some(agent_id), command_id, "goal update")?;
        let params = self.goal_parameters(agent_id, goal, command_id)?;
        self.ask_provider(provider_id)?.submit(command_id, world::SET_GOAL, &params)
    }

    /// What a goal put carries: the actor's world entity, the goal, and `cancelled` for one the actor leaves.
    fn goal_parameters(&self, agent_id: &str, goal: Option<&str>, command_id: &str) -> Result<Value> {
        let individual = self.agent(agent_id)?.entity_id();
        Ok(match goal {
            Some(name) => Value::map([("individual", individual.as_str().into()), ("name", name.into())]),
            None => match self.agent(agent_id)?.current_goal.as_deref() {
                Some(name) => Value::map([("individual", individual.as_str().into()), ("name", name.into()), ("status", "cancelled".into())]),
                None => return Err(NexusError::new(ErrorCode::InvalidTransition, format!("agent {agent_id} has no goal to cancel for {command_id}"))),
            },
        })
    }

    /// The id of a goal put the kernel makes for an actor: the same for a replay of the same decision (NEXUS §9).
    fn goal_put_id(&self, agent_id: &str, name: &str, set: bool, tick: Tick) -> String {
        format!("{}:goal:{}:{}:{}:{}", self.cfg.instance_id, agent_id, name, if set { "set" } else { "cancel" }, tick)
    }

    /// Whether the world committed `ev` for the cancel the kernel itself put when the actor left goal `name`: the
    /// event's correlation id is that put's operation id (NEXUS §10: each event identifies its correlation ID). It
    /// is read from the id alone, so it holds after a load and however many puts were answered since. An event
    /// that names no operation, or another's, is somebody else's word.
    fn is_own_cancel(&self, ev: &nexus::Event, agent_id: &str, name: &str) -> bool {
        let Some(operation) = ev.correlation_id.as_deref() else { return false };
        let tick = operation.rsplit(':').next().and_then(|t| t.parse::<Tick>().ok());
        tick.map_or(false, |t| operation == self.goal_put_id(agent_id, name, false, t))
    }

    /// Puts a goal the actor now pursues (`set`), or one it leaves (`cancel`), to the world that owns goals, as
    /// the actor's own `core:set_goal` under the id a replay would resubmit (NEXUS §9), and records the world's
    /// answer and logs it (`goal.put`, with the receipt's code). An actor with no world entity has no goals in
    /// the world; a put already made this tick is not made again; in observation mode nothing is issued (V-003).
    /// A refused or failed request leaves the local goal as it is.
    fn offer_goal(&mut self, provider_id: &str, agent_id: &str, set: bool, name: &str, tick: Tick) {
        if self.cfg.deployment_mode == DeploymentMode::Observation || self.agents.get(agent_id).map_or(true, |a| a.world_entity.is_none()) {
            return;
        }
        let command_id = self.goal_put_id(agent_id, name, set, tick);
        if self.goal_receipts.contains_key(&command_id) || self.offered_ids.contains_key(&command_id) {
            return;
        }
        // In the composition profile the put is an intent the composition submits at B3 (NEXUS §11).
        if provider_id == CONTRACT_WORLD {
            if let Ok(parameters) = self.goal_parameters(agent_id, if set { Some(name) } else { None }, &command_id) {
                self.offered.push(self.offered_intent(agent_id, world::SET_GOAL, parameters, &command_id));
                self.offered_ids.insert(command_id.clone(), (agent_id.to_string(), Some(if set { name.to_string() } else { format!("{name} (cancelled)") })));
            }
            return;
        }
        let receipt = match self.request_goal_update(provider_id, agent_id, if set { Some(name) } else { None }, &command_id) {
            Ok(r) => r,
            Err(e) => nexus::Receipt::rejected(&command_id, &e),
        };
        self.record_event(agent_id, event::GOAL_PUT, name, receipt.status.as_str());
        self.goal_receipt_order.push_back((&command_id).into());
        while self.goal_receipt_order.len() > MAX_GOAL_RECEIPTS {
            if let Some(old) = self.goal_receipt_order.pop_front() {
                self.goal_receipts.remove(&old);
            }
        }
        self.goal_receipts.insert(command_id, receipt);
    }

    /// Holds a belief the actor has just formed or confirmed, to be put to the world that owns beliefs at the end
    /// of the step (`flush_belief_offers`), as the observation that formed it. An actor with no world entity has no
    /// beliefs in the world; in observation mode nothing is issued (V-003).
    pub(crate) fn offer_belief(&mut self, recipient: nexus::Label, obs: &Shared<Obs>, cumulative: bool) {
        if self.cfg.deployment_mode == DeploymentMode::Observation || self.agents.at(recipient).map_or(true, |a| a.world_entity.is_none()) {
            return;
        }
        self.belief_offers.push(BeliefOffer { actor: recipient, observation: obs.clone(), cumulative });
    }

    /// The world that owns beliefs took these of the actor's: each that still says what was put is the world's too
    /// (`Belief::placed`).
    fn place(&mut self, actor: nexus::Label, put: &[(FactKey, nexus::Cell)]) {
        let Some(bs) = self.beliefs.at(actor) else { return };
        // The rows that still say what was put, and are not yet the world's.
        let held: Vec<FactKey> = put.iter().filter(|(key, value)| bs.row(*key).is_some_and(|row| !row.placed && row.value == *value)).map(|(key, _)| *key).collect();
        if held.is_empty() {
            return;
        }
        self.wake_at(actor);
        let bs = self.beliefs.at_mut(actor).expect("held");
        for key in held {
            bs.mark_placed(key, true);
        }
    }

    /// The world that owns beliefs holds none of the actor's for certain: each is put again by its next telling.
    fn unplace(&mut self, agent_id: &str) {
        let placed: Vec<crate::beliefs::FactKey> = self.beliefs.get(agent_id).map_or_else(Vec::new, |bs| bs.rows().iter().filter(|row| row.placed).map(|row| row.key).collect());
        if placed.is_empty() {
            return;
        }
        self.wake(&agent_id);
        let bs = self.beliefs.get_mut(agent_id).expect("held");
        for key in placed {
            bs.mark_placed(key, false);
        }
    }

    /// Puts the beliefs each actor offered during this step, the actors in the order of their ids: one belief goes
    /// as the actor's own `core:set_belief` under `<instance>:belief:<agent>:<subject>:<predicate>:<tick>`, the id
    /// a replay would resubmit (NEXUS §9); several go as one `core:set_beliefs` for the holder under
    /// `<instance>:beliefs:<agent>:<tick>` (NEXUS 16). A belief already put under its own id, in this step or
    /// before, is not put again. The world's receipt is recorded under the id it answers; in the composition
    /// profile the put is an intent the composition submits at B3, and the world's answer comes back through
    /// `apply_outcome`. A refused or failed request leaves the local belief as it is.
    fn flush_belief_offers(&mut self, provider_id: &str, tick: Tick) {
        let mut held = std::mem::take(&mut self.belief_offers);
        if held.is_empty() {
            return;
        }
        {
            let space = self.labels.read();
            // Stable: an actor's offers stay in the order it formed them.
            held.sort_by_cached_key(|offer| space.rank(offer.actor));
        }
        // A receipt can answer a belief's own id only if it names the belief's tick: the ticks the kept receipts
        // name, read once, spare every other offer the making of its id.
        let mut answered: Vec<Tick> = self.belief_receipts.each().filter_map(|(_, id, _)| id.rsplit_once(':')?.1.parse().ok()).collect();
        answered.sort_unstable();
        answered.dedup();
        let instance = self.cfg.instance_id.clone();
        let mut rest = held.as_slice();
        while let Some(actor) = rest.first().map(|offer| offer.actor) {
            let run = rest.iter().take_while(|offer| offer.actor == actor).count();
            let (group, after) = rest.split_at(run);
            rest = after;
            let holder = self.agents.at(actor).map(|a| a.entity_id()).unwrap_or_default();
            // The command a world reads is text: the offers are spelt out here, where they leave, and nowhere before.
            let command = {
                let space = self.labels.read();
                let agent_id = space.name(actor);
                let own_id = |o: &Obs| format!("{}:belief:{}:{}:{}:{}", instance, agent_id, space.name(o.subject), space.name(o.predicate), o.tick);
                // Ordinary tellings keep their first offer. An A8 estimate already includes earlier
                // evidence, so replace the value in that slot without changing order or operation id.
                let mut entries: Vec<&Obs> = Vec::with_capacity(group.len());
                for offer in group {
                    let o = &offer.observation;
                    if let Some(entry) = entries.iter_mut().find(|e| e.tick == o.tick && e.key() == o.key()) {
                        if offer.cumulative {
                            *entry = o;
                        }
                        continue;
                    }
                    if answered.binary_search(&o.tick).is_ok() && self.belief_receipts.contains_key(&own_id(o)) {
                        continue;
                    }
                    entries.push(o);
                }
                let entry = |o: &Obs, holder: Option<&str>| {
                    let mut entry = BTreeMap::from([
                        ("proposition".into(), Value::map([("subject", space.name(o.subject).into()), ("predicate", space.name(o.predicate).into()), ("value", o.value.value_or_unknown(&space))])),
                        ("confidence".into(), o.confidence.clamp(0, 1000).into()),
                        ("source".into(), space.name(o.source).into()),
                        ("channel".into(), channel_in(&o.evidence).into()),
                    ]);
                    if let Some(holder) = holder {
                        entry.insert("holder".into(), holder.into());
                    }
                    Value::Map(entry.into())
                };
                entries.first().map(|first| {
                    let (command_id, action, params) = match entries.len() {
                        1 => (own_id(first), world::SET_BELIEF, entry(first, Some(&holder))),
                        _ => (
                            format!("{}:beliefs:{}:{}", instance, agent_id, tick),
                            world::SET_BELIEFS,
                            Value::map([("holder", holder.as_str().into()), ("beliefs", Value::List(entries.iter().map(|o| entry(o, None)).collect()))]),
                        ),
                    };
                    let put: Vec<(FactKey, nexus::Cell)> = entries.iter().map(|o| (o.key(), o.value.clone())).collect();
                    (agent_id.to_string(), command_id, action, params, put)
                })
            };
            let Some((agent_id, command_id, action, params, put)) = command else { continue };
            if provider_id == CONTRACT_WORLD {
                self.offered.push(self.offered_intent(&agent_id, action, params, &command_id));
                // The world's until it says otherwise: its answer comes back through `remember_offer_receipt`.
                self.place(actor, &put);
                self.offered_ids.insert(command_id, (agent_id, None));
                continue;
            }
            let receipt = match self.ask_provider(provider_id).and_then(|p| p.submit(&command_id, action, &params)) {
                Ok(r) => r,
                Err(e) => nexus::Receipt::rejected(&command_id, &e),
            };
            if !refuses(receipt.status) {
                self.place(actor, &put);
            }
            self.belief_receipt_order.push_back((&command_id).into());
            while self.belief_receipt_order.len() > MAX_BELIEF_RECEIPTS {
                if let Some(old) = self.belief_receipt_order.pop_front() {
                    self.belief_receipts.remove(&old);
                }
            }
            self.belief_receipts.insert(command_id, receipt);
        }
    }

    /// Resynchronizes the scope of provider `pid` after a gap in its event stream (spec 6.3: "On a gap, suspend
    /// operations that depend on affected facts and request a replacement snapshot"; spec 18: "Provider event gap
    /// | Resynchronize the affected scope"). Pre-gap events from `pid` still carried in `deferred_events` are
    /// drained first (leaving other providers' carried events untouched, V-017) and perceived through the same
    /// `nexus_view` that `perceive_deferred` applies on the composition path; a detected gap also hands the events
    /// committed contiguously before it as `before`, and they are perceived as any others; a history the provider
    /// says is gone (`HISTORY_GAP`, NEXUS §10, §20) hands none. The caller has set the cursor to `new_cursor` under
    /// its own key; on the composition path the snapshot is the world's facts at its frontier and `pid` its instance
    /// id, the name its events are perceived under. The snapshot's cursor is where the stream resumes, strictly
    /// after it (the events after the gap in the same page are not perceived: the snapshot is the state they led
    /// to). Each fact of the snapshot reaches, as an observation named after the snapshot, the actors that hold a
    /// belief or a pending observation from the gapped provider about it (what it confirms stands, what it
    /// contradicts is replaced — and a contradicted pending observation is removed before it is believed — a stale
    /// belief, refreshed; spec 18) and teaches nobody else (V-005); a fact with arguments names no belief and is not
    /// applied. The place the snapshot holds for an actor's individual is that actor's location, as the record's
    /// is at a registration (AUTH-005). What the lost events changed cannot be known, so every plan resting on a
    /// belief or pending observation whose source is the gapped provider is suspended and its actor wakes, as a
    /// changed fact does today (spec 10.3, 13); a plan resting on nothing of that provider's stands (V-017: the
    /// unaffected goes on). One kernel event records the resynchronization with the old and the new cursor (spec 19).
    fn resynchronize(&mut self, pid: &str, old_cursor: u64, new_cursor: u64, before: &[nexus::Event], snap: &WorldSnapshot, now: Tick) {
        // Pre-gap events from `pid` still carried in `deferred_events` belong to the stream before this gap:
        // perceive them now (applying `nexus_view` on composition events, matching `perceive_deferred`) so their
        // facts are reconciled with the snapshot and cannot replay stale pre-gap values on a later tick, leaving
        // other providers' carried events untouched (V-017).
        self.sync_sensors();
        let who = self.embodied();
        if !self.deferred_events.is_empty() {
            let mut kept = VecDeque::with_capacity(self.deferred_events.len());
            let mut pre_gap = Vec::new();
            for d in self.deferred_events.drain(..) {
                if d.source.as_deref().unwrap_or(&d.event.source) == pid {
                    pre_gap.push(d);
                } else {
                    kept.push_back(d);
                }
            }
            self.deferred_events = kept;
            for d in &pre_gap {
                let view = d.source.is_none().then(|| self.nexus_view(&d.event, &who));
                let ev = view.as_deref().unwrap_or(&d.event);
                self.perceive_event(pid, ev, &who, now);
            }
        }
        for ev in before {
            self.perceive_event(pid, ev, &who, now);
        }
        // The snapshot's word goes only to an actor this world told of the fact before — through a stored belief or
        // a pending observation in `observation_queue` / `deferred_observations` whose source is the world, its
        // snapshot or a query to it: the world's facts reach an actor through what it may perceive (spec 8; V-005),
        // and a gap does not widen that. An actor that believes the same thing from elsewhere is told nothing.
        for fact in &snap.facts {
            if fact.arguments.is_empty() {
                let mut holders: BTreeSet<String> = self
                    .beliefs
                    .iter()
                    .filter(|(_, bs)| bs.belief(&fact.subject, &fact.predicate).is_some_and(|b| belief_from_provider(&b, pid)))
                    .map(|(id, _)| id.clone())
                    .collect();
                // A fact nothing has named is in no queued observation.
                let labels = self.labels.clone();
                let named = {
                    let space = labels.read();
                    space.find(&fact.subject).zip(space.find(&fact.predicate)).map(|(s, p)| (FactKey::new(s, p), self.fact_types.find_cell(p, &fact.value, &space)))
                };
                if let Some((key, value)) = named {
                    let from_world = |obs: &Obs| obs.key() == key && source_matches_provider(&labels.name(obs.source), pid);
                    for obs in self.observation_queue.iter().chain(self.deferred_observations.iter()) {
                        if from_world(obs) {
                            holders.insert(labels.name(obs.recipient).to_string());
                        }
                    }
                    // A queued observation from `pid` that the snapshot contradicts is removed before it is believed
                    // (never written to the belief store, episodes or a beliefs-owning world).
                    let contradicted = |obs: &Obs| from_world(obs) && Some(&obs.value) != value.as_ref();
                    self.observation_queue.retain(|obs| !contradicted(obs));
                    self.deferred_observations.retain(|obs| !contradicted(obs));
                }
                for recipient in holders {
                    self.carry_observation(Observation {
                        recipient,
                        subject: fact.subject.clone(),
                        predicate: fact.predicate.clone(),
                        value: fact.value.clone(),
                        tick: now,
                        source: format!("snapshot:{pid}"),
                        confidence: 1000,
                        expiry_tick: None,
                        evidence: Value::map([("revision", snap.revision.as_str().into()), ("authority", fact.authority.as_str().into())]),
                    });
                }
            }
            if fact.predicate == world::PLACE_ATTR {
                if let Some(place) = fact.value.as_str().filter(|s| !s.is_empty()) {
                    self.wake_all();
                    let moved: Vec<nexus::Label> = self.agents.present().iter().copied().filter(|who| self.agents.at(*who).is_some_and(|a| a.entity_id() == fact.subject)).collect();
                    for who in moved {
                        self.agents.at_mut(who).expect("present").location = Some(place.to_string());
                    }
                }
            }
        }
        let mut woken: Vec<String> = Vec::new();
        let planning: Vec<String> = self.plans.keys().cloned().collect();
        for agent_id in &planning {
            let plan = &self.plans[agent_id];
            let rests_on_provider = plan.dependencies.iter().any(|key| {
                let Some((s, p)) = crate::content::split_fact(key) else { return false };
                let in_beliefs = self
                    .beliefs
                    .get(agent_id)
                    .and_then(|bs| bs.belief(s, p))
                    .is_some_and(|b| belief_from_provider(&b, pid));
                let in_pending = self.labels.find(agent_id).zip(self.labels.find(s)).zip(self.labels.find(p)).is_some_and(|((actor, s), p)| {
                    self.observation_queue.iter().chain(self.deferred_observations.iter()).any(|obs| {
                        obs.recipient == actor && obs.key() == FactKey::new(s, p) && source_matches_provider(&self.labels.name(obs.source), pid)
                    })
                });
                in_beliefs || in_pending
            });
            if rests_on_provider {
                if let Some(plan) = self.plans.row_mut(agent_id) {
                    plan.invalidate();
                }
                woken.push(agent_id.clone());
            }
        }
        // The operations that depend on affected facts are suspended (spec 6.3): an intent of a woken actor that is still
        // the kernel's own (dispatched and not yet handed to an executor) is cancelled, its reservations released, and
        // the actor plans again from the reconciled beliefs; one an executor already has is the executor's, and its
        // owner validates it at commit (spec 11.3).
        let suspended: Vec<String> = self.intents.open().into_iter().filter(|i| i.status == IntentStatus::Dispatched && woken.contains(&i.agent_id) && !negotiation::is_message(&i.action_type)).map(|i| i.intent_id.clone()).collect();
        for id in suspended {
            let agent = self.intents[&id].agent_id.clone();
            let _ = self.apply_outcome_unchecked(ActionOutcome { intent_id: id.clone(), outcome_id: format!("{id}:resynchronized"), status: IntentStatus::Cancelled, completion_tick: now, effects: Value::Null, event_refs: vec![], reason_code: ErrorCode::HistoryGap.as_str().into() });
            self.record_event(&agent, event::INTENT_CANCELLED, &id, ErrorCode::HistoryGap.as_str());
        }
        for id in woken {
            self.wake(&id);
            if let Some(a) = self.agents.get_mut(&id) {
                a.next_decision_tick = a.next_decision_tick.min(now);
            }
        }
        self.record_event(pid, event::PROVIDER_RESYNCHRONIZED, &format!("{old_cursor}->{new_cursor}"), ErrorCode::HistoryGap.as_str());
        self.resync_count += 1;
    }

    /// Resynchronizes from a world behind the NEXUS contract at `frontier`: its facts there, as the kernel's observer
    /// may read them, are the replacement snapshot (spec 6.3), `resynchronize` drains and reconciles only this
    /// world's carried `deferred_events` while leaving other providers' carried events untouched (V-017), and the
    /// journal is read on from the frontier's cursor.
    fn resynchronize_with(&mut self, world: &dyn nexus::Provider, observer: &nexus::Observer, frontier: &nexus::Frontier, tick: Tick) -> Result<()> {
        let page = world.query_at(Some(frontier), &nexus::SharedQuery::Facts { subject: None, predicate: None }.to_value(), observer)?;
        let snapshot = WorldSnapshot {
            revision: frontier.revision.0.clone(),
            cursor: frontier.cursor,
            watermark: frontier.tick,
            facts: page.items.iter().filter_map(|i| nexus::Fact::from_value(i).ok()).collect(),
        };
        let source = world.describe().instance_id;
        let cursor = self.provider_cursors.get("nexus").copied().unwrap_or(0);
        self.provider_cursors.insert("nexus".into(), snapshot.cursor);
        self.resynchronize(&source, cursor, snapshot.cursor, &[], &snapshot, tick);
        Ok(())
    }

    /// Contracts actors into one aggregate cohort (spec 12.2: "When aggregation removes individual detail, preserve
    /// identities and committed obligations in a ledger ... Conserve declared quantities during expansion and
    /// contraction"; addendum A10). `holdings` gives, for each member, the declared quantities the cohort conserves
    /// (the host's or the world's figures: the kernel holds no inventory of its own). The ledger keeps each member's
    /// identity, the assignments it is committed to, the policy, and for each `protected` member its quantities and
    /// its needs, preferences and location; each member moves to the `Aggregate` profile under a new lease held by
    /// `executor`, with one `fidelity.changed` event (reason `contracted`).
    ///
    /// Refused with nothing changed: an existing cohort id, no members, an unknown actor, one already aggregate or in
    /// another cohort, one pinned or inside its minimum residence, one with an open intent (A10: "Do not force
    /// aggregation of an unconvertible action"), or totals that do not fit (BA-CAR-001 AN-10.T1, AN-10.T2).
    pub fn contract_cohort(&mut self, cohort_id: &str, holdings: &BTreeMap<String, BTreeMap<String, i64>>, policy: AggregationPolicy, protected: BTreeSet<String>, executor: &str) -> Result<()> {
        let refuse = |why: String| Err(NexusError::new(ErrorCode::PreconditionFailed, format!("cohort {cohort_id}: {why}")));
        if self.fidelity.cohorts.contains_key(cohort_id) {
            return refuse("already exists".into());
        }
        if holdings.is_empty() {
            return refuse("has no members".into());
        }
        if let Some(p) = protected.iter().find(|p| !holdings.contains_key(*p)) {
            return refuse(format!("{p} is protected and not a member"));
        }
        let now = self.tick;
        let mut members = Vec::new();
        let mut attributes = BTreeMap::new();
        for (id, quantities) in holdings {
            // The member's stored needs are settled before they are read into the cohort (ANIMUS-WP2 3.5 point 2).
            self.wake(id);
            let a = self.agent(id)?;
            if a.fidelity == FidelityProfile::Aggregate || self.fidelity.cohorts.values().any(|c| c.member_ids.contains(id)) {
                return refuse(format!("{id} is already aggregate"));
            }
            if a.fidelity_pinned || now - a.fidelity_since_tick < self.fidelity.min_residence_ticks {
                return refuse(format!("{id} may not change profile now"));
            }
            if self.open_intents_of(id) > 0 {
                return refuse(format!("{id} has an action under way"));
            }
            let obligations: Vec<String> = self.assignments.values().filter(|x| &x.recipient_id == id && x.status == AssignmentStatus::Active).map(|x| x.assignment_id.clone()).collect();
            if protected.contains(id) {
                let ints = |m: &BTreeMap<String, i64>| Value::Map(m.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect());
                attributes.insert(
                    id.clone(),
                    BTreeMap::from([
                        ("needs".into(), ints(&a.needs)),
                        ("preferences".into(), ints(&a.preferences)),
                        ("location".into(), a.location.as_deref().map_or(Value::Null, Value::from)),
                    ]),
                );
            }
            members.push((id.clone(), quantities.clone(), obligations));
        }
        let mut cohort = AggregateCohort::contract_with_protected(cohort_id, &members, policy, protected, attributes)?;
        cohort.check().map_err(|e| NexusError::new(ErrorCode::InvalidSchema, e))?;
        // What a revert gives back if the conversion fails (spec 12.2): each member's profile and executor now.
        for id in holdings.keys() {
            let executor = self.fidelity.leases.current(id).map_or_else(|| crate::life::DEFAULT_EXECUTOR.to_string(), |l| l.holder.clone());
            cohort.previous.insert(id.clone(), (self.agents[id].fidelity, executor));
        }
        for id in holdings.keys() {
            self.wake(&id);
            let agent = self.agents.get_mut(id).expect("checked above");
            self.fidelity.transition(agent, FidelityProfile::Aggregate, executor, now, 0, None, Vec::new(), false)?;
            self.record_event(id, event::FIDELITY_CHANGED, cohort_id, "contracted");
        }
        self.fidelity.cohorts.insert(cohort_id.into(), cohort);
        Ok(())
    }

    /// Expands a cohort back into its members (spec 12.2: "Use a seeded allocation rule for reproducible
    /// reconstruction"): each member gets its quantities as the cohort's policy gives them back (exactly, or a seeded
    /// share of what is not protected under `StatisticalRedistribution`) and its obligations, returns to the
    /// `Individual` profile under a new lease held by `executor` with one `fidelity.changed` event (reason
    /// `expanded`), and the ledger is closed. The allocations are returned, by member, for the world or host that
    /// holds the quantities. Refused with nothing changed: an unknown cohort, a member pinned or inside its minimum
    /// residence, or a ledger that cannot be expanded within an `i64`.
    pub fn expand_cohort(&mut self, cohort_id: &str, seed: u64, executor: &str) -> Result<Vec<(String, BTreeMap<String, i64>, Vec<String>)>> {
        let cohort = self.fidelity.cohorts.get(cohort_id).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown cohort {cohort_id}")))?;
        let now = self.tick;
        for id in &cohort.member_ids {
            let a = self.agent(id)?;
            if a.fidelity_pinned || now - a.fidelity_since_tick < self.fidelity.min_residence_ticks {
                return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("cohort {cohort_id}: {id} may not change profile now")));
            }
        }
        let allocations = cohort.expand(seed)?;
        let members = cohort.member_ids.clone();
        for id in &members {
            self.wake(&id);
            let agent = self.agents.get_mut(id).expect("checked above");
            self.fidelity.transition(agent, FidelityProfile::Individual, executor, now, 0, None, Vec::new(), false)?;
            self.record_event(id, event::FIDELITY_CHANGED, cohort_id, "expanded");
        }
        self.fidelity.cohorts.remove(cohort_id);
        Ok(allocations)
    }

    /// Undoes a contraction whose conversion failed (spec 12.2: "If conversion fails, preserve the checkpoint and restore
    /// the previous profile with a new lease or suspend the operation"; BA-CAR-001 SYS-06, GEN-05): the world that holds
    /// the quantities did not move them into the cohort's account, so nothing is allocated. Each member goes back to the
    /// profile it had before `contract_cohort`, carried out by the executor it had then, under a new lease at a later
    /// epoch, with one `fidelity.changed` event (reason `reverted`); the ledger is closed and the members, in order, are
    /// returned. A revert is the failure path of a conversion, not a change of profile chosen for its own sake: it is
    /// done inside the minimum residence and for a pinned member, which an expansion is not.
    ///
    /// Refused with nothing changed: an unknown cohort (`UnknownReference`), or a ledger naming a member that is not an
    /// actor or is not at the aggregate profile (`PreconditionFailed`).
    pub fn revert_contraction(&mut self, cohort_id: &str) -> Result<Vec<String>> {
        let cohort = self.fidelity.cohorts.get(cohort_id).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown cohort {cohort_id}")))?;
        for id in &cohort.member_ids {
            let a = self.agent(id)?;
            if a.fidelity != FidelityProfile::Aggregate {
                return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("cohort {cohort_id}: {id} is not aggregate, so there is no contraction of it to undo")));
            }
        }
        let cohort = self.fidelity.cohorts.remove(cohort_id).expect("checked above");
        let now = self.tick;
        for id in &cohort.member_ids {
            let (profile, executor) = cohort.previous.get(id).cloned().unwrap_or_else(|| (FidelityProfile::Individual, crate::life::DEFAULT_EXECUTOR.to_string()));
            self.wake(&id);
            let agent = self.agents.get_mut(id).expect("checked above");
            self.fidelity.transition(agent, profile, &executor, now, 0, None, Vec::new(), true)?;
            self.record_event(id, event::FIDELITY_CHANGED, cohort_id, "reverted");
        }
        Ok(cohort.member_ids)
    }

    /// Asks the world serving `provider_id` about a place on the actor's behalf (spec 14.3: an agent discovers
    /// what a location exposes through authorized queries) and tells the actor what came back: one observation
    /// per field the answer holds (`offers`, `capacity`, `access`, `hazard`, `within`), under the predicates
    /// `vocabulary::place` names. What the world did not say stays unknown. The query goes out under the actor's own observer. The answer is returned as
    /// the world gave it; `Null` when it knows no such place.
    pub fn ask_location(&mut self, provider_id: &str, agent_id: &str, location: &str) -> Result<Value> {
        let query = Value::map([("kind", "location".into()), ("location", location.into())]);
        let answer = self.ask_world(provider_id, agent_id, &query)?;
        if let Some(fields) = answer.as_map() {
            for (field, predicate) in [("affordances", place::OFFERS), ("capacity", place::CAPACITY), ("access", place::ACCESS), ("hazards", place::HAZARD), ("within", place::WITHIN)] {
                if let Some(value) = fields.get(field) {
                    self.tell(agent_id, location, predicate, value.clone(), provider_id, &query);
                }
            }
        }
        Ok(answer)
    }

    /// Asks the world for the route from `from` to `to` for the actor (spec 6.4: estimation and validation as a
    /// service; the ids are opaque to the kernel) and tells the actor what came back as `{to}.route`: the
    /// estimate as the world returned it, with its duration, risk and traversal restriction. `Null` when there
    /// is no route.
    pub fn ask_route(&mut self, provider_id: &str, agent_id: &str, from: &str, to: &str) -> Result<Value> {
        let who = self.agent(agent_id)?.entity_id();
        let query = Value::map([("kind", "route".into()), ("from", from.into()), ("to", to.into()), ("who", who.into())]);
        let answer = self.ask_world(provider_id, agent_id, &query)?;
        if answer != Value::Null {
            self.tell(agent_id, to, place::ROUTE, answer.clone(), provider_id, &query);
        }
        Ok(answer)
    }

    fn agent(&self, agent_id: &str) -> Result<&AgentRecord> {
        self.agents.get(agent_id).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {agent_id}")))
    }

    /// Puts `query` to the world `provider_id` as the actor, which must exist: under the actor's own observer (its
    /// entity and `policies_of`, I-06), so an answer holds only what the actor may read, never what the kernel's
    /// registered observer could (spec 14.3: "authorized queries"; BA-CAR-001 AN-02.T3: grounding does not expose
    /// hidden facts).
    fn ask_world(&self, provider_id: &str, agent_id: &str, query: &Value) -> Result<Value> {
        let agent = self.agent(agent_id)?;
        let policies = policies_of(agent);
        let held: Vec<&str> = policies.iter().map(String::as_str).collect();
        let observer = nexus::Observer::scoped(&agent.entity_id(), &held);
        self.providers
            .get(provider_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {provider_id}")))?
            .query_as(query, &observer)
    }

    /// Tells an actor something the world answered on its behalf: an observation of full confidence from
    /// `query:<provider>`, carrying the query as its evidence. An observation that does not fit the queue is
    /// carried, never dropped (`carry_observation`); `push_observation` is the form that refuses at the bound
    /// (V-021), for what a host pours in.
    fn tell(&mut self, agent_id: &str, subject: &str, predicate: &str, value: Value, provider_id: &str, query: &Value) {
        self.carry_observation(Observation {
            recipient: agent_id.into(),
            subject: subject.into(),
            predicate: predicate.into(),
            value,
            tick: self.tick,
            source: format!("query:{provider_id}"),
            confidence: 1000,
            expiry_tick: None,
            evidence: Value::map([("provider", provider_id.into()), ("query", query.clone())]),
        });
    }

    /// One tick of the update cycle (spec 5.3). What the tick read of its own worlds' revisions served its decisions
    /// and is forgotten after it: the next tick reads them again.
    fn step_one_tick(&mut self, decision_budget: &mut usize) -> Result<()> {
        let result = self.step_one_tick_inner(decision_budget);
        let own: Vec<String> = self.providers.keys().cloned().collect();
        for w in own {
            self.provider_revisions.remove(&w);
            self.pending_revisions.remove(&w);
        }
        result
    }

    /// The world persistent beliefs are put to, when one declares the family: the kernel's own provider's id, or the
    /// marker of the world the composition hands it.
    fn beliefs_world(&self) -> Option<String> {
        self.beliefs_provider().map(str::to_string).or_else(|| self.contract_world_owns(&nexus::ownership::family::BELIEFS).then(|| CONTRACT_WORLD.to_string()))
    }

    /// Delivers what is queued and, pass after pass, every event carried behind it, at most `max_queue_depth`
    /// observations in the queue at a time.
    fn deliver_carried(&mut self, now: Tick) {
        self.deliver_queued(now);
        while !self.deferred_events.is_empty() {
            let carried = std::mem::take(&mut self.deferred_events);
            self.perceive_deferred(carried, now);
            self.deliver_queued(now);
        }
    }

    /// Drains the queued observations into the actors' belief stores: each is kept as an episode, forms or confirms a
    /// belief, invalidates the plan that rests on it and wakes its actor; a belief formed or confirmed is offered to
    /// the world that owns beliefs.
    /// Marks the actor's plan for validation when it rests on `subject.predicate` (spec 10.3). A plan that does not is
    /// not written, nor copied for it.
    fn fact_changed(&mut self, agent_id: &str, subject: &str, predicate: &str) {
        let Some(plan) = self.plans.row(agent_id) else { return };
        if !plan.valid() || plan.rests().is_empty() {
            return;
        }
        // A fact nothing has named is one no plan rests on.
        let fact = {
            let space = self.labels.read();
            match (space.find(subject), space.find(predicate)) {
                (Some(subject), Some(predicate)) => FactKey::new(subject, predicate),
                _ => return,
            }
        };
        if plan.rests_on(fact) {
            self.plans.row_mut(agent_id).expect("held").invalidate();
        }
    }

    /// What `agent_id` holds about a fact as its decision reads it, set against `value`: whether it holds the
    /// fact, whether what it holds is `value`, how sure it is, and whether it only inferred it. Taken before and
    /// after the store is told `value`, the two differ exactly when the actor learned something: a belief formed,
    /// a value replaced, a confidence moved, an inference borne out. The tick, the sources and the evidence of a
    /// belief are memory, and a decision reads none of them.
    fn held_in_text(&self, agent_id: &str, subject: &str, predicate: &str, value: &Value) -> Option<(bool, i64, bool)> {
        let bs = self.beliefs.get(agent_id)?;
        let row = bs.row(bs.key_of(subject, predicate)?)?;
        let same = bs.types().find_cell(row.key.predicate(), value, &bs.labels().read()).as_ref() == Some(&row.value);
        Some((same, row.confidence, row.inferred))
    }

    /// As [`held_in_text`](Self::held_in_text), of a fact by its key and a value as a cell.
    fn held_as_decided(bs: &BeliefStore, key: crate::beliefs::FactKey, value: &nexus::Cell) -> Option<(bool, i64, bool)> {
        bs.row(key).map(|row| (row.value == *value, row.confidence, row.inferred))
    }

    /// Wakes the actor: it decides at `tick` at the latest.
    fn decide_by_at(&mut self, actor: nexus::Label, tick: Tick) {
        if self.agents.at(actor).is_some_and(|a| a.next_decision_tick > tick) {
            self.wake_at(actor);
            self.agents.at_mut(actor).expect("held").next_decision_tick = tick;
        }
    }

    /// As [`decide_by_at`](Self::decide_by_at), of the actor by its id.
    fn decide_by(&mut self, agent_id: &str, tick: Tick) {
        if self.agents.get(agent_id).is_some_and(|a| a.next_decision_tick > tick) {
            self.wake(&agent_id);
            self.agents.get_mut(agent_id).expect("held").next_decision_tick = tick;
        }
    }

    /// Whether `obs` is a repeat its rule says to ignore (`Repeat::Ignore`): the actor holds the fact exactly as
    /// told (the value, no less sure, from a source it already has, with the same expiry, not as an inference, not
    /// gone stale), and the world that owns beliefs holds it too wherever the actor's beliefs are put to one. Such
    /// an observation would change nothing but the tick and the evidence of the belief.
    fn is_ignored_repeat(&self, obs: &Obs, beliefs_world: bool) -> bool {
        let Some(rule) = obs.evidence.get("rule").and_then(Value::as_str) else { return false };
        if !self.labels.find(rule).is_some_and(|id| self.sensors.ignored.contains(&id)) {
            return false;
        }
        let Some(bs) = self.beliefs.at(obs.recipient) else { return false };
        // Where the actor's beliefs are put to a world, the world must hold this one: a belief it refused, or was
        // never asked for, is put again by the next observation as it always was.
        let put = beliefs_world && self.cfg.deployment_mode != DeploymentMode::Observation && self.agents.at(obs.recipient).is_some_and(|a| a.world_entity.is_some());
        let key = obs.key();
        let Some(row) = bs.row(key) else { return false };
        row.value == obs.value
            && row.confidence >= obs.confidence.clamp(0, 1000)
            && !row.inferred
            && bs.has_source(key, obs.source)
            && row.expiry_tick == obs.expiry_tick
            && bs.evidence(key).get("stale").and_then(Value::as_bool) != Some(true)
            && (row.placed || !put)
    }

    /// The learning rule this observation is evidence for, if it is.
    fn lesson_of(&self, obs: &Obs) -> Option<Shared<crate::learning::Lesson>> {
        let rule = obs.evidence.get("rule").and_then(Value::as_str)?;
        self.sensors.lessons.get(&self.labels.find(rule)?).cloned()
    }

    /// What the actor estimates after this evidence (addendum A8), as an observation of its estimate; none when the
    /// evidence teaches nothing: it is no number, the facts the rule asks for are not believed, or it has taught this
    /// actor before. The estimate it starts from is the belief it holds now, so lessons of one tick add up in order.
    fn learn(&mut self, lesson: &crate::learning::Lesson, obs: &Obs, now: Tick) -> Option<Obs> {
        let held = |key: crate::beliefs::FactKey| self.beliefs.at(obs.recipient).and_then(|bs| bs.row(key)).filter(|row| row.expiry_tick.map_or(true, |t| t > now));
        let toward = lesson.toward(&obs.value, obs.subject, |key, value| held(key).is_some_and(|row| row.value == *value))?;
        let from = held(obs.key()).and_then(|row| row.value.as_int()).unwrap_or(lesson.initial);
        let estimate = lesson.arithmetic.step(from, toward).ok()?;
        if let Some(event) = obs.evidence.get("event").and_then(Value::as_str) {
            if !self.adaptation.teach(&lesson.arithmetic.rule_id, event, obs.recipient, now.saturating_add(lesson.keep)) {
                return None;
            }
        }
        let mut evidence = obs.evidence.as_map().cloned().unwrap_or_default();
        evidence.insert("from".into(), from.into());
        evidence.insert("toward".into(), toward.into());
        Some(Obs { value: nexus::Cell::Int(estimate), evidence: Value::Map(evidence.into()), ..obs.clone() })
    }

    fn deliver_queued(&mut self, now: Tick) {
        let beliefs_world = self.beliefs_world();
        self.sync_sensors();
        let some_ignore = !self.sensors.ignored.is_empty();
        let some_learn = !self.sensors.lessons.is_empty();
        self.adaptation.prune(now);
        loop {
            // Carried observations go back into the queue as it empties, behind what was already there; then the
            // host's lane (spec 13: a fair queue).
            if self.observation_queue.is_empty() {
                self.admit_deferred();
            }
            if self.observation_queue.is_empty() {
                if let Some(obs) = self.host_inbox.pop_front() {
                    let obs = self.obs_in(&obs);
                    self.observation_queue.push_back(obs.into());
                }
            }
            let Some(obs) = self.observation_queue.pop_front() else { break };
            // A repeat its rule says to ignore is dropped whole: no episode, no write, no wake, nothing put.
            if some_ignore && self.is_ignored_repeat(&obs, beliefs_world.is_some()) {
                continue;
            }
            // Evidence of a learning rule becomes what the actor now estimates, or nothing.
            let lesson = some_learn.then(|| self.lesson_of(&obs)).flatten();
            let obs = match &lesson {
                None => obs,
                Some(lesson) => match self.learn(lesson, &obs, now) {
                    Some(estimate) => Shared::new(estimate),
                    None => continue,
                },
            };
            let recipient = obs.recipient;
            let mut formed_or_confirmed = false;
            if !self.beliefs.has(recipient) {
                let id = self.labels.name(recipient);
                if self.collectives.contains_key(&*id) {
                    self.wake(&id);
                    let store = self.new_store();
                    self.beliefs.insert(id.to_string(), store);
                }
            }
            // The observation forms or confirms a belief: the actor is pulled into the next visit first
            // (3.5 point 1). The wake above serves the collective's fresh store only, which this branch does
            // not reach for an actor that already holds one.
            self.wake_at(recipient);
            let mut learned = false;
            let key = obs.key();
            if let Some(bs) = self.beliefs.at_mut(recipient) {
                let before = Self::held_as_decided(bs, key, &obs.value);
                formed_or_confirmed = bs.observe_obs(obs.clone());
                learned = before != Self::held_as_decided(bs, key, &obs.value);
            }
            // What the actor is told again teaches it nothing: the observation is remembered and the belief's tick,
            // sources and evidence follow it, but the plan is marked only "on a relevant fact change" (spec 10.3),
            // and the decision is brought forward only by news (spec 13: observation delivery is a decision event;
            // addendum A9: "Coalesce equivalent wake-up requests while preserving required observations").
            if learned {
                self.plans.fact_changed(recipient, key);
                self.decide_by_at(recipient, now);
            }
            if formed_or_confirmed && beliefs_world.is_some() {
                self.offer_belief(recipient, &obs, lesson.is_some());
            }
        }
    }

    fn step_one_tick_inner(&mut self, decision_budget: &mut usize) -> Result<()> {
        let now = self.tick;
        // The rules are taken in before anything else of the tick (ANIMUS-WP2 3.6): a change since the last
        // visit wakes everyone, so no rule applies to an actor whose needs an older rule set left behind.
        self.sync_rules();
        self.prune_journal();

        // What did not fit the observation queue last tick is perceived first, in order, before anything newer
        // (spec 13: deferred work is carried forward).
        if !self.deferred_events.is_empty() {
            let deferred: VecDeque<DeferredEvent> = self.deferred_events.drain(..).collect();
            self.perceive_deferred(deferred, now);
        }
        // 1-2. Poll provider events (or snapshot-poll providers without subscribe), detect gaps (V-016),
        // enforce bounded staleness (spec §6.1, §6.3, tw 412), and isolate failed providers (V-017).
        let mut provider_ids: VecDeque<String> = self.providers.keys().cloned().collect();
        while let Some(pid) = provider_ids.pop_front() {
            if !self.providers[&pid].supports_subscribe() {
                match self.providers[&pid].snapshot() {
                    Ok(snap) => {
                        self.failed_providers.remove(&pid);
                        self.provider_cursors.insert(pid.clone(), snap.cursor);
                        self.provider_revisions.insert(pid.clone(), snap.revision.clone());
                        let active_ids: Vec<String> = self
                            .agents
                            .iter()
                            .filter(|(_, a)| a.lifecycle == AgentLifecycle::Active)
                            .map(|(id, _)| id.clone())
                            .collect();
                        for fact in &snap.facts {
                            if !fact.arguments.is_empty() {
                                continue;
                            }
                            let age = now.saturating_sub(fact.effective_tick).max(0);
                            let stale = self.staleness_bound_for(&fact.predicate).map_or(false, |b| age > b);
                            let evidence = Value::map([
                                ("freshness", "snapshot_polled".into()),
                                ("polled_tick", now.into()),
                                ("effective_tick", fact.effective_tick.into()),
                                ("age_ticks", age.into()),
                                ("stale", stale.into()),
                                ("revision", snap.revision.as_str().into()),
                                ("authority", fact.authority.as_str().into()),
                            ]);
                            let fact_key = format!("{}.{}", fact.subject, fact.predicate);
                            for aid in &active_ids {
                                self.carry_observation(Observation {
                                    recipient: aid.clone(),
                                    subject: fact.subject.clone(),
                                    predicate: fact.predicate.clone(),
                                    value: fact.value.clone(),
                                    tick: now,
                                    source: format!("snapshot:{pid}"),
                                    confidence: 1000,
                                    expiry_tick: None,
                                    evidence: evidence.clone(),
                                });
                                if stale {
                                    self.record_event(aid, event::OBSERVATION_STALE, &fact_key, "STALE_FACT");
                                    self.fact_changed(aid, &fact.subject, &fact.predicate);
                                }
                            }
                        }
                    }
                    Err(_) => {
                        self.failed_providers.insert(pid.clone());
                    }
                }
                continue;
            }
            let cursor = self.provider_cursors.get(&pid).copied().unwrap_or(0);
            // At the limit on carried events nothing more is read: the world keeps the events, the cursor stays.
            let Some(room) = self.carry_room(&pid) else { continue };
            let polled = self.providers.get(&pid).unwrap().poll_page(cursor, room.min(256));
            // Whether the page moved the cursor, so that there may be another after it.
            let mut read_on = false;
            match polled {
                // A provider that keeps the cursor contract (NEXUS §10): the kernel resumes after the page's own next
                // cursor and reads no gap into a sequence the observer may not read (I-16); the provider says itself
                // when its history is gone.
                Ok((events, Some(next_cursor))) => {
                    self.failed_providers.remove(&pid);
                    self.provider_cursors.insert(pid.clone(), next_cursor);
                    read_on = !events.is_empty() && next_cursor > cursor;
                    self.perceive_bounded(events.into_iter().map(Into::into).collect(), now, Some(&pid));
                }
                // A feed under its own sequence numbers, with no page cursor: a missing sequence is the gap (spec 6.3).
                Ok((events, None)) => {
                    self.failed_providers.remove(&pid);
                    let mut expected_next = cursor + 1;
                    let mut contiguous = 0usize;
                    for ev in &events {
                        if ev.sequence > expected_next {
                            break;
                        }
                        expected_next = ev.sequence + 1;
                        contiguous += 1;
                    }
                    if contiguous < events.len() {
                        // V-016: a gap resynchronizes the scope from a replacement snapshot (spec 6.3, 18). One the
                        // provider cannot give leaves the cursor: the page is polled again next tick, as before.
                        if let Ok(snap) = self.providers.get(&pid).unwrap().snapshot() {
                            self.provider_cursors.insert(pid.clone(), snap.cursor);
                            self.resynchronize(&pid, cursor, snap.cursor, &events[..contiguous], &snap, now);
                        }
                    } else if let Some(last) = events.last() {
                        self.provider_cursors.insert(pid.clone(), last.sequence);
                        read_on = last.sequence > cursor;
                        // 3. Deliver permitted observations to eligible agents (V-005), as many as the queue holds
                        // room for; the rest is carried to the next tick, in order (spec 13).
                        self.perceive_bounded(events.into_iter().map(Into::into).collect(), now, Some(&pid));
                    }
                }
                Err(e) if e.code == ErrorCode::HistoryGap => {
                    // The provider says its history after the cursor is gone (NEXUS §10, §20): the same resynchronization
                    // from its snapshot. It answered, so it is not a failed provider (V-017 is for one that cannot).
                    self.failed_providers.remove(&pid);
                    if let Ok(snap) = self.providers.get(&pid).unwrap().snapshot() {
                        self.provider_cursors.insert(pid.clone(), snap.cursor);
                        self.resynchronize(&pid, cursor, snap.cursor, &[], &snap, now);
                    }
                }
                Err(_) => {
                    // V-017: Provider failure isolated; independent agents/providers continue.
                    self.failed_providers.insert(pid.clone());
                }
            }
            if read_on && self.cfg.catch_up {
                self.deliver_carried(now);
                provider_ids.push_front(pid);
                continue;
            }
            if !self.failed_providers.contains(&pid) {
                let read_to = self.provider_cursors.get(&pid).copied().unwrap_or(0);
                let head = self.providers.get(&pid).and_then(|p| p.head());
                self.note_revision(&pid, read_to, head);
            }
        }

        // Spec 14.3: an actor discovers what its place offers through authorized queries. With `discover_locations`, an
        // actor that believes nothing of what its present place offers asks each working world that serves locations,
        // as itself, and what comes back is perceived with this tick's observations (BA-CAR-001 AN-09.T3).
        if self.cfg.discover_locations {
            let worlds: Vec<String> = self
                .providers
                .iter()
                .filter(|(id, p)| !self.failed_providers.contains(*id) && p.topology().iter().any(|t| t == crate::world_provider::topology::LOCATIONS))
                .map(|(id, _)| id.clone())
                .collect();
            let asks: Vec<(String, String)> = self
                .agents
                .values()
                .filter_map(|a| a.location.clone().map(|l| (a.agent_id.clone(), l)))
                .filter(|(id, l)| self.beliefs.get(id).map_or(true, |b| b.get(l, place::OFFERS) == Value::Unknown))
                .collect();
            for (agent_id, location) in asks {
                for world in &worlds {
                    // A world that cannot answer leaves the actor not knowing; it is asked again at the next tick.
                    let _ = self.ask_location(world, &agent_id, &location);
                }
            }
        }

        // 3-4. Drain queued observations into agent belief stores, invalidate dependent plans, apply inferences.
        // Persistent beliefs are the world's when a world declares the beliefs family (NEXUS §7; addendum A3, A11):
        // an observation that forms or confirms an actor's belief is put to that world as the actor's own
        // `core:set_belief`, and so is each belief an inference rule forms or changes. The local store keeps the
        // belief either way: it is the projection, rewritten when the world commits (`project_belief`). Standalone,
        // the store is the record and nothing is put anywhere.
        // The own provider's id, or the marker of the world the composition hands the kernel (which declares the
        // family in its descriptor).
        let beliefs_world = self.beliefs_world();
        let goals_world = self.goals_provider().map(str::to_string).or_else(|| self.contract_world_owns(&nexus::ownership::family::GOALS).then(|| CONTRACT_WORLD.to_string()));
        self.deliver_queued(now);
        if self.cfg.catch_up {
            self.deliver_carried(now);
        }
        // The visit covers the ids awake (crate::rest, ANIMUS-WP2): the same work as the loop it replaced,
        // walked with a cursor over who is awake, in id order.
        self.visit(now, &beliefs_world);
        // The beliefs offered during this step go to the world that owns them now, each actor's as one command.
        if let Some(pid) = beliefs_world.as_deref() {
            self.flush_belief_offers(pid, now);
        }

        // 5. Execute due scheduled events (skipping cancelled tokens) and attached kernel modules.
        let due_keys: Vec<(Tick, i64, u64)> = self
            .scheduled_events
            .range(..=(now, i64::MAX, u64::MAX))
            .map(|(k, _)| *k)
            .collect();
        for key in due_keys {
            if let Some(ev) = self.scheduled_events.remove(&key) {
                if !self.cancelled_tokens.remove(&ev.token) && !ev.cancelled {
                    self.record_event(&ev.target, &format!("scheduled.{}", ev.kind), &format!("sched:{}", ev.token), "DUE");
                    self.executed_scheduled.push(ev);
                }
            }
        }
        for m in &mut self.modules {
            m.on_tick(now)?;
        }

        // 4b. Under SyncMode::BoundedStaleness, enforce configured per-fact-class maximum age on beliefs
        // (spec §6.3, §18; tw 412).
        if matches!(self.cfg.sync_mode, SyncMode::BoundedStaleness(_)) {
            self.enforce_bounded_staleness(now);
        }

        // 5a. Expire overdue reservations and stop conflicting execution / invalidate plans (spec §11.3, §18; tw 401).
        self.sweep_expired_reservations(now);

        // 5b. Process due recurring routines (Addendum 01 A4.4, AN-V025).
        self.process_due_routines(now)?;

        // If draining, do not issue new intents (spec 5.2).
        if self.state == InstanceState::Draining {
            return Ok(());
        }

        // Spec 11.2: a dispatched intent whose deadline has passed enters reconciliation; it is never re-sent blind.
        let overdue: Vec<String> = self
            .intents
            .open()
            .into_iter()
            .filter(|i| matches!(i.status, IntentStatus::Dispatched | IntentStatus::Running) && i.deadline_tick.map_or(false, |d| now > d))
            .map(|i| i.intent_id.clone())
            .collect();
        for id in overdue {
            let agent = {
                let i = self.intents.get_mut(&id).expect("listed above");
                i.status = IntentStatus::Reconciling;
                i.agent_id.clone()
            };
            self.record_event(&agent, event::INTENT_TIMEOUT, &id, "DEADLINE");
        }

        // Groups hand out work, expire overdue proposals, and choose each agent's level of detail before anyone decides.
        self.run_negotiations();
        self.run_collectives();
        self.run_autonomous_collectives();
        // Expire any remaining overdue assignments (e.g., manually proposed from a passive collective, A5.2).
        let overdue_assignments: Vec<String> = self
            .assignments
            .values()
            .filter(|a| !a.status.is_terminal() && a.deadline_tick.map_or(false, |d| now >= d))
            .map(|a| a.assignment_id.clone())
            .collect();
        for aid in overdue_assignments {
            let _ = self.set_assignment_status(&aid, AssignmentStatus::Expired, "DEADLINE");
        }
        self.apply_fidelity();

        // 7-9. Evaluate due agents, select goals, plan from beliefs, and dispatch (or propose in Observation mode).
        // With room, keep the stable id order. Under overload use oldest due tick first and rotate ties in
        // stable id order. Leave an unserved actor's existing due tick intact: wakes coalesce via min(), and
        // the existing agent record carries owed work across checkpoint and provisional abort.
        // Only actors with goals can be due: decision_due is false for every actor when there are no goals. With
        // goals, who is due is read from the queue of due decisions (`ActorIndex`): the tick lists the actors whose
        // tick has come, not every actor.
        let mut due: Vec<_> = if self.goals.is_empty() {
            // Nobody is due. The index is kept only while events read it; either way the log of written rows never
            // grows past a tick's writes.
            self.keep_or_drop_index();
            Vec::new()
        } else {
            self.due_actors(now)
        };
        if due.len() > *decision_budget {
            let rotating_first = (now.saturating_sub(1) as usize) % due.len();
            let mut ordered: Vec<_> = due.into_iter().enumerate().collect();
            let count = ordered.len();
            ordered.sort_by_key(|(index, id)| (self.agents[id].next_decision_tick, (index + count - rotating_first) % count));
            due = ordered.into_iter().map(|(_, id)| id).collect();
            for id in due.drain(*decision_budget..) {
                let due_tick = self.agents[&id].next_decision_tick;
                self.record_event(&id, event::DECISION_DEFERRED, &id, "BUDGET_EXHAUSTED");
                self.detail_last_event(Value::map([("due_tick", due_tick.into())]));
            }
        }
        *decision_budget -= due.len();
        self.decision_work_spent += due.len();
        if !due.is_empty() && (*self.programs.base.goals != self.goals || *self.programs.base.defs != self.actions
            || self.programs.completion != self.goal_completion_predicates || self.programs.profiles != self.profiles) {
            self.compile_profiles();
        }
        for aid in due {
            // The actor's stored needs are settled before anything of its decision reads them (3.5 point 2).
            self.wake(&aid);
            // The next decision is one interval on (spec 12.1 decision frequency); an outcome or a new observation
            // brings it forward.
            let interval = self.decision_interval(&aid);
            self.wake(&aid);
            if let Some(a) = self.agents.get_mut(&aid) {
                a.next_decision_tick = now.saturating_add(interval);
            }
            // Spec 11 and 10.3: the agent keeps choosing goals and revising its plan, but while one of its intents has
            // an unknown outcome it issues no other; it never sends the same plan step twice.
            let mut awaiting_outcome = !self.intents.open_of(&aid).is_empty();
            let program = if self.profile_is_missing(&aid) {
                crate::compiled::Program::default()
            } else {
                self.program_of(&aid).clone()
            };
            if self.beliefs.get(&aid).is_some_and(|bs| !bs.uses(&program.layout)) {
                self.beliefs.get_mut(&aid).unwrap().bind(&program.layout);
            }
            let (mut goals, actions, mut compiled) = (program.goals, program.defs, program.conditions);
            self.take_up_again(&aid);
            // A goal the world ended for this actor, or whose goal retry_policy is cooling/exhausted (spec §9.2, tw 408),
            // is not its candidate again until permitted.
            let open = |g: &GoalDef| !self.agents[&aid].ended_goals.contains(&g.id) && !self.goal_retry_blocked(&aid, &g.id, now);
            if !goals.iter().all(open) {
                compiled = goals.iter().zip(compiled.iter()).filter(|(g, _)| open(g)).map(|(_, c)| c.clone()).collect::<Vec<_>>().into();
                goals = goals.iter().filter(|g| open(g)).cloned().collect::<Vec<_>>().into();
            }
            // Clear retry state on any goal that has already met its completion predicate.
            {
                let empty = &self.no_beliefs;
                let bs = self.beliefs.get(&aid).unwrap_or(empty);
                let done_ids: Vec<String> = if self.goal_retry_state.is_empty() { Vec::new() } else { compiled.iter().filter(|g| g.complete(bs)).map(|g| g.id.clone()).collect() };
                for gid in done_ids {
                    self.goal_retry_state.remove(&(aid.clone(), gid));
                }
            }
            // The goal that holds the actor until its boundary, when its current current goal may not be interrupted (spec 9.2;
            // evaluates separate `completion_predicate` when configured, tw 408).
            let held: Option<&GoalDef> = {
                let empty = &self.no_beliefs;
                crate::compiled::held_goal(&self.agents[&aid], self.beliefs.get(&aid).unwrap_or(empty), &compiled, true).map(|i| &goals[i])
            };
            // Work the actor accepted (A5.2) comes before its own plan's next step: the step of the shared plan it
            // took is its intent this turn. It goes on choosing its own goal and revising its own plan below. While a
            // goal holds the actor, the work waits for the goal's boundary (spec 9.2: "An uninterruptible operation must
            // finish or reach a declared safe boundary before the next conflicting action begins"; A5.2: "The kernel
            // must not bypass a recipient's execution constraints").
            if !awaiting_outcome && held.is_none() && self.work_assignment(&aid) {
                awaiting_outcome = true;
            }
            if goals.is_empty() {
                continue;
            }
            // The decision profile the subject resolves to (addendum A6.1): with none it decides as it always did;
            // two that match it alike, and it does not decide, one event saying why (A6.1: "Reject ambiguous overrides").
            let profile = match self.decision_profile_for(&aid) {
                Ok(profile) => profile,
                Err(_) => {
                    self.record_event(&aid, event::GOAL_REJECTED, "", "AMBIGUOUS_PROFILE");
                    continue;
                }
            };
            // A profile whose provider the host has not registered, or whose version is not approved for a stage,
            // gives a defined result with nothing changed (addendum A6.1).
            if let Some(profile) = profile.as_ref() {
                if !self.check_profile_providers(&aid, profile) {
                    continue;
                }
            }
            // The goal stage (addendum A6.2 "Goal selection"): the candidates in the reference utility order, put to
            // the profile's provider when the subject resolves to one and else to the kernel's own; then the decision
            // point (D1: it stays in front of both stages).
            let (goal_provider, goal_budget) = profile.as_ref().and_then(|p| p.goal.as_ref()).map_or((REFERENCE_PROVIDER, u64::MAX), |s| (s.provider.as_str(), s.budget));
            let mut goal_reason = "UTILITY";
            let chosen_goal: Option<&GoalDef> = if let Some(goal) = held {
                // A held goal is the goal, and no stage is put the choice of another (addendum A6.4: "Give applicable
                // hard constraints and interruption rules precedence over scores"): `goal.held` names the goal that the
                // scores would have taken instead, when there is one.
                let empty = &self.no_beliefs;
                let instead = crate::compiled::select_goal_by_score(&self.agents[&aid], self.beliefs.get(&aid).unwrap_or(empty), &compiled, now, self.cfg.goal_hysteresis).map(|i| &goals[i]).filter(|g| g.id != goal.id).map(|g| g.id.clone());
                if let Some(instead) = instead {
                    self.record_event(&aid, event::GOAL_HELD, &goal.id, "UNINTERRUPTIBLE");
                    self.detail_last_event(Value::map([("instead_of", instead.as_str().into())]));
                }
                Some(goal)
            } else {
                let a = &self.agents[&aid];
                let bs = self.beliefs.get(&aid).cloned().unwrap_or_default();
                // Every goal is scored in numbers; what a breakdown says of it in text is made only where it is read.
                let mut scored = crate::choice::Scored { goals: goals.clone(), items: Vec::with_capacity(compiled.len()), terms: Vec::new(), cited: Vec::new(), labels: self.labels.clone() };
                for goal in compiled.iter() {
                    let item = goal.score(a, &bs, &mut scored.terms, &mut scored.cited);
                    scored.items.push(item);
                }
                let reference_at = crate::compiled::select_goal(a, &bs, &compiled, now, self.cfg.goal_hysteresis);
                let reference = reference_at.map(|i| &goals[i]);
                let current_goal = a.current_goal.clone();
                // The kernel's own stage takes the first eligible candidate within its budget, the candidates being
                // the reference choice and then the other eligible goals by utility (`goal_candidates`): read from
                // the scores, with no request made. Another provider, or a host that decides, is put the request.
                let own = goal_provider == REFERENCE_PROVIDER;
                let own_result = own.then(|| {
                    let eligible = |i: &usize| scored.items[*i].eligible;
                    let within = usize::try_from(goal_budget).unwrap_or(usize::MAX);
                    let mut ranked: Vec<usize> = Vec::new();
                    if !(within > 0 && reference_at.is_some_and(|i| eligible(&i))) {
                        ranked = (0..scored.items.len()).filter(|i| eligible(i) && reference_at != Some(*i)).collect();
                        ranked.sort_by(|x, y| scored.items[*y].utility.cmp(&scored.items[*x].utility));
                    }
                    let order = || reference_at.into_iter().chain(ranked.iter().copied());
                    match order().take(within).find(eligible) {
                        Some(i) => GoalResult::Selected(goals[i].id.clone()),
                        None if order().any(|i| eligible(&i)) => GoalResult::BudgetExhausted,
                        None => GoalResult::None,
                    }
                });
                let choices = crate::choice::GoalChoices::Scored(Shared::new(scored));
                let asked = own_result.is_none() || self.decision_point.is_some();
                let breakdowns: Vec<UtilityBreakdown> = if asked { choices.breakdowns() } else { Vec::new() };
                self.goal_choices.insert(aid.clone(), choices);
                let relationships = if asked { bs.relationships.clone() } else { Default::default() };
                let stage = match own_result {
                    Some(result) => Ok(result),
                    None => {
                        let request = crate::decision::GoalRequest {
                            agent_id: aid.clone(),
                            tick: now,
                            budget: goal_budget,
                            current_goal: current_goal.clone(),
                            candidates: goal_candidates(&goals, &breakdowns, reference, &bs),
                            relationships: relationships.clone(),
                            beliefs: bs.clone(),
                        };
                        self.goal_stage(profile.as_ref(), &request)
                    }
                };
                let mut first: Option<&GoalDef> = match stage {
                    Ok(GoalResult::Selected(id)) => match goals.iter().find(|g| g.id == id) {
                        Some(g) => Some(g),
                        // A result naming a goal the subject was not offered is refused, not taken (A6.3: "Reject incompatible or stale results").
                        None => {
                            self.reject_goal(&aid, profile.as_ref(), "INVALID_RESULT");
                            goal_reason = "REJECTED";
                            None
                        }
                    },
                    // A provider other than the kernel's own that names no goal says so in an event (spec 19: "goal
                    // selection"); the subject keeps the goal and plan it has.
                    Ok(GoalResult::None) => {
                        if goal_provider != REFERENCE_PROVIDER {
                            self.reject_goal(&aid, profile.as_ref(), "NO_GOAL");
                            goal_reason = "REJECTED";
                        }
                        None
                    }
                    Ok(GoalResult::BudgetExhausted) => {
                        self.reject_goal(&aid, profile.as_ref(), "BUDGET_EXHAUSTED");
                        goal_reason = "REJECTED";
                        None
                    }
                    Err(e) => {
                        let reason = if crate::decision::is_replay_mismatch(&e) { "REPLAY_MISMATCH" } else { "PROVIDER_FAILED" };
                        self.reject_goal(&aid, profile.as_ref(), reason);
                        goal_reason = "REJECTED";
                        None
                    }
                };
                if goal_reason == "REJECTED" {
                    None
                } else {
                    if goal_provider != REFERENCE_PROVIDER {
                        goal_reason = "PROVIDER";
                    }
                    // Candidates in the reference order: what the stage chose, then the other eligible goals by utility. Each
                    // carries the beliefs it rests on, what the actor remembers behind them, and the actor's summaries of
                    // its dealings (spec 8).
                    match self.decision_point.as_mut() {
                        None => first,
                        Some(point) => {
                            goal_reason = "HOST";
                            let candidates = goal_candidates(&goals, &breakdowns, first, &bs);
                            let point_request = crate::decision::DecisionRequest::SelectGoal {
                                agent_id: aid.clone(),
                                tick: now,
                                current_goal,
                                candidates,
                                relationships: relationships.clone(),
                            };
                            first = match point.decide(&point_request) {
                                crate::decision::DecisionAnswer::Choose(i) => match &point_request {
                                    crate::decision::DecisionRequest::SelectGoal { candidates, .. } => candidates.get(i).and_then(|c| goals.iter().find(|g| g.id == c.goal_id)),
                                    _ => None,
                                },
                                crate::decision::DecisionAnswer::Decline => None,
                            };
                            if first.is_none() {
                                goal_reason = "HOST_DECLINED";
                            }
                            first
                        }
                    }
                }
            };
            let Some(goal) = chosen_goal else {
                if goal_reason == "HOST_DECLINED" {
                    self.record_event(&aid, event::GOAL_SELECTED, "", goal_reason);
                }
                continue;
            };
            // Persistent goals are the world's when a world declares the goals family (NEXUS §7; addendum A3, A11):
            // the goal the actor takes up is put to that world as its own `core:set_goal`, and the one it leaves is
            // cancelled first. Standalone, the kernel's own record is the goal and nothing is put anywhere.
            let previous = self.agents.get(&aid).and_then(|a| a.current_goal.clone());
            if previous.as_deref() != Some(goal.id.as_str()) {
                // A goal taken up has not failed (yet).
                self.wake(&aid);
                if let Some(a) = self.agents.get_mut(&aid) {
                    a.failed_goal = None;
                }
                if let Some(pid) = goals_world.as_deref() {
                    if let Some(old) = previous.as_deref().filter(|old| *old != goal.id.as_str()) {
                        self.offer_goal(pid, &aid, false, old, now);
                    }
                    self.offer_goal(pid, &aid, true, &goal.id, now);
                }
                self.wake(&aid);
                if let Some(a) = self.agents.get_mut(&aid) {
                    a.current_goal = Some(goal.id.clone());
                    a.goal_since_tick = now;
                    self.record_stage_event(&aid, event::GOAL_SELECTED, &goal.id, goal_reason, profile.as_ref().map(|_| goal_provider), None);
                    let mut goal_causes = Vec::new();
                    let chosen = self.goal_choices.get(&aid).and_then(|all| all.of(&goal.id));
                    if let Some(b) = &chosen {
                        collect_cited_belief_events(&b.beliefs, &mut goal_causes);
                    }
                    if let Some(bs) = self.beliefs.get(&aid) {
                        collect_belief_key_events(bs, goal.eligibility.keys().map(|k| k.as_str()), &mut goal_causes);
                    }
                    self.attach_causes_to_last_event(goal_causes);
                    let detail = chosen.as_ref().map(|b| {
                        Value::map([
                            ("utility", b.utility.into()),
                            ("terms", Value::List(b.terms.iter().map(|(label, c)| Value::map([("term", label.as_str().into()), ("contribution", c.map_or(Value::Unknown, Value::from))])).collect())),
                            ("inputs", Value::List(b.beliefs.clone())),
                        ])
                    });
                    if let Some(detail) = detail {
                        self.detail_last_event(detail);
                    }
                }
            }
            let needs_plan = self
                .plans
                .row(&aid)
                .map_or(true, |p| !p.valid() || p.goal_id() != goal.id || p.is_complete());
            // A goal that is met has a plan of no steps, and that plan stands for as long as the goal is met: the
            // search is not run again each time the actor decides to be told the same (spec 10.3: "Replan after an
            // invalid action, a changed goal, or a failed outcome").
            let own_search = profile.as_ref().and_then(|p| p.plan.as_ref()).map_or(true, |s| s.provider == REFERENCE_PROVIDER);
            let needs_plan = needs_plan && !(own_search && self.met_plan_stands(&aid, &goal, &actions));
            if needs_plan && !actions.is_empty() {
                let mut cooling: BTreeSet<String> = self.failure_cooldowns.of(&aid).filter(|(_, until)| **until > now).map(|(s, _)| s.clone()).collect();
                // Steps whose action retry_policy max_retries is exhausted stay excluded (spec §10.1, tw 407).
                for (step, &count) in self.action_retry_counts.of(&aid) {
                    let action_id = crate::motivation::grounded_action(step);
                    if self.action_retry_policies.get(action_id).is_some_and(|rp| count >= rp.max_retries) {
                        cooling.insert(step.clone());
                    }
                }
                // The plan stage (spec 10.2): by the profile's provider when the subject resolves to one, and else the
                // kernel's own search. A limit the search reached is reported, never dropped in silence (spec 10.2; spec
                // 19): an action whose candidate set was cut, and a plan the search could not make, each in its own event.
                let temporal = self.temporal_constraint_for(&aid, &goal.id);
                let (plan_provider, plan_budget) = profile.as_ref().and_then(|p| p.plan.as_ref()).map_or((REFERENCE_PROVIDER, self.cfg.max_planning_expansions), |s| (s.provider.as_str(), s.budget));
                let request = crate::decision::PlanRequest {
                    agent_id: aid.clone(),
                    tick: now,
                    budget: plan_budget,
                    agent: self.agents.hold(&aid).expect("the actor deciding has a record"),
                    beliefs: self.beliefs[&aid].clone(),
                    goal: goal.clone(),
                    actions: actions.clone(),
                    excluded: cooling,
                    temporal,
                };
                let named = profile.as_ref().map(|_| plan_provider);
                // Spec §10.3 ("Reuse the valid suffix when possible", tw 406): when an existing plan for this goal was
                // invalidated by a fact change, try reusing its valid suffix before full scratch replanning.
                let reused_suffix = self
                    .plans
                    .row(&aid)
                    .filter(|p| !p.valid() && p.goal_id() == goal.id && !p.is_complete())
                    .map(|p| p.steps()[p.next_step()..].to_vec())
                    .and_then(|rest| self.try_reuse_valid_suffix(profile.as_ref(), &request, &rest));
                if let Some((plan, made)) = reused_suffix {
                    let mut causes = Vec::new();
                    if let Some(goal_ev) = self.last_decision_event_id(&aid, event::GOAL_SELECTED, &goal.id) {
                        causes.push(goal_ev);
                    }
                    if let Some(bs) = self.beliefs.get(&aid) {
                        match &made {
                            Some(made) => collect_fact_events(bs, &made.rests, &self.labels, &mut causes),
                            None => collect_belief_key_events(bs, plan.dependencies.iter().map(String::as_str), &mut causes),
                        }
                    }
                    match made {
                        Some(made) => self.plans.take_made(aid.clone(), plan, made),
                        None => self.plans.take(aid.clone(), plan, &actions),
                    }
                    self.plan_input_revisions.insert(aid.clone(), InputRevision::from(request));
                    self.record_stage_event(&aid, event::PLAN_GENERATED, &goal.id, "SUFFIX_REUSED", named, None);
                    self.attach_causes_to_last_event(causes);
                    self.note_goal_failure(&aid, &goal, Some("PLANNED"));
                } else {
                match self.plan_stage_made(profile.as_ref(), &request) {
                    Ok((outcome, input, made)) => {
                        let work = profile.as_ref().map(|_| outcome.work).flatten();
                        if input == PlanInput::Stale {
                            let causes: Vec<String> = self.last_decision_event_id(&aid, event::GOAL_SELECTED, &goal.id).into_iter().collect();
                            self.record_stage_event(&aid, event::PLAN_REJECTED, &goal.id, "STALE_REVISION", named, work);
                            self.attach_causes_to_last_event(causes);
                        } else {
                        for action in &outcome.cut {
                            self.record_stage_event(&aid, event::PLAN_GROUNDED, action, "BUDGET_EXHAUSTED", named, None);
                        }
                        match outcome.result {
                            Ok(plan) => {
                                // A plan another provider gave is checked before it is taken (addendum A6.3: "Before a
                                // result enters arbitration, validate its schema ... Reject incompatible or stale
                                // results"): its goal, each step against the subject's profile, capabilities, beliefs and
                                // cooldowns, the preconditions in order, the goal reached, and the work it spent within the
                                // stage's budget (A9: "Define per-profile budgets for decision work").
                                let invalid: Option<&str> = if plan.goal_id != goal.id {
                                    Some("INVALID_RESULT")
                                } else if plan_provider == REFERENCE_PROVIDER {
                                    None
                                } else if outcome.work.map_or(false, |w| w > plan_budget) {
                                    Some("BUDGET_EXCEEDED")
                                } else {
                                    crate::motivation::check_plan(&request.agent, &request.beliefs, &goal, &actions, &request.excluded, &plan.steps).err()
                                };
                                let temporally_feasible = temporal.map_or(true, |tc| tc.feasible(now, crate::motivation::plan_duration(&plan.steps, &actions)));
                                match invalid {
                                    None if temporally_feasible => {
                                        let mut causes = Vec::new();
                                        if let Some(goal_ev) = self.last_decision_event_id(&aid, event::GOAL_SELECTED, &goal.id) {
                                            causes.push(goal_ev);
                                        }
                                        // What the plan rests on is behind it: the beliefs, by subject and then
                                        // predicate in the order of their names.
                                        if let Some(bs) = self.beliefs.get(&aid) {
                                            match &made {
                                                Some(made) => collect_fact_events(bs, &made.rests, &self.labels, &mut causes),
                                                None => collect_belief_key_events(bs, plan.dependencies.iter().map(String::as_str), &mut causes),
                                            }
                                        }
                                        match made {
                                            Some(made) => self.plans.take_made(aid.clone(), plan, made),
                                            None => self.plans.take(aid.clone(), plan, &actions),
                                        }
                                        self.plan_input_revisions.insert(aid.clone(), input.revision_of(request));
                                        let reason = if plan_provider == REFERENCE_PROVIDER { "GOAP" } else { "PROVIDER" };
                                        self.record_stage_event(&aid, event::PLAN_GENERATED, &goal.id, reason, named, work);
                                        self.attach_causes_to_last_event(causes);
                                        self.note_goal_failure(&aid, &goal, Some("PLANNED"));
                                    }
                                    None => {
                                        let causes: Vec<String> = self.last_decision_event_id(&aid, event::GOAL_SELECTED, &goal.id).into_iter().collect();
                                        self.record_stage_event(&aid, event::PLAN_REJECTED, &goal.id, "DEADLINE_EXCEEDED", named, work);
                                        self.attach_causes_to_last_event(causes);
                                        self.note_goal_failure(&aid, &goal, Some("DEADLINE_EXCEEDED"));
                                    }
                                    Some(reason) => {
                                        let causes: Vec<String> = self.last_decision_event_id(&aid, event::GOAL_SELECTED, &goal.id).into_iter().collect();
                                        self.record_stage_event(&aid, event::PLAN_REJECTED, &goal.id, reason, named, work);
                                        self.attach_causes_to_last_event(causes);
                                    }
                                }
                            }
                            // The actor keeps the plan it has (spec 18: defer); the verdict says why there is no new one.
                            Err(outcome) => {
                                let verdict = crate::motivation::PlanVerdict::of(&Ok(Err(outcome)));
                                let reason = if temporal.is_some() && verdict == crate::motivation::PlanVerdict::ProvenInfeasible {
                                    "INFEASIBLE_TEMPORAL"
                                } else {
                                    verdict.reason_code()
                                };
                                self.record_stage_event(&aid, event::PLAN_REJECTED, &goal.id, reason, named, work);
                                self.note_goal_failure(&aid, &goal, Some(reason));
                                // Only what the kernel's own stages chose and proved: a provider or a host that
                                // decides is offered every goal.
                                let own = self.decision_point.is_none() && goal_provider == REFERENCE_PROVIDER && plan_provider == REFERENCE_PROVIDER;
                                if own && reason == "PROVEN_INFEASIBLE" && goal.interruptible && !self.goal_retry_policies.contains_key(&goal.id) {
                                    self.set_aside(&aid, &goal.id, now);
                                }
                            }
                        }
                        }
                    }
                    Err(e) => {
                        let reason = if crate::decision::is_replay_mismatch(&e) { "REPLAY_MISMATCH" } else { "PROVIDER_FAILED" };
                        self.record_stage_event(&aid, event::PLAN_REJECTED, &goal.id, reason, named, None);
                    }
                }
                }
            }
            if awaiting_outcome {
                continue;
            }
            // The action choice: the plan's remaining steps in order, put to the decision point when one holds it.
            let offered: Option<(String, usize)> = match self.decision_point.as_mut() {
                None => self.plans.row(&aid).filter(|p| p.valid() && p.goal_id() == goal.id).and_then(|p| p.current().map(|step| (step.text.clone(), p.next_step()))),
                Some(point) => {
                    // Each step goes with what the actor believes and remembers of the entities it names (spec 8,
                    // 14.3: a hazard, an access rule or a route it has learned is among them).
                    let bs = self.beliefs.get(&aid).cloned().unwrap_or_default();
                    let candidates: Vec<crate::decision::ActionCandidate> = self
                        .plans
                        .row(&aid)
                        .filter(|p| p.valid() && p.goal_id() == goal.id)
                        .map(|p| p.steps()[p.next_step().min(p.steps().len())..].iter().map(|step| candidate_for(&bs, &step.text)).collect())
                        .unwrap_or_default();
                    let request = crate::decision::DecisionRequest::NextAction { agent_id: aid.clone(), tick: now, goal_id: goal.id.clone(), candidates, relationships: bs.relationships.clone() };
                    match point.decide(&request) {
                        crate::decision::DecisionAnswer::Choose(i) => {
                            match self.plans.row_mut(&aid).filter(|p| p.valid() && p.goal_id() == goal.id) {
                                None => None,
                                Some(plan) => {
                                    let at = plan.next_step() + i;
                                    if at < plan.steps().len() {
                                        plan.choose(at);
                                        Some((plan.steps()[at].text.clone(), at))
                                    } else {
                                        None
                                    }
                                }
                            }
                        }
                        crate::decision::DecisionAnswer::Decline => None,
                    }
                }
            };
            if let Some((step, at)) = offered {
                self.dispatch_step(&aid, &step, Some(at), &actions, &program.actions, &goal.id);
            }
        }
        Ok(())
    }

    /// What the plan stage said of `goal` for `subject` (an actor or a collective) bears on whether the goal holds it
    /// (`motivation::held_goal`): an uninterruptible goal the search proved no plan reaches (`PROVEN_INFEASIBLE`, and
    /// within its window `INFEASIBLE_TEMPORAL` or `DEADLINE_EXCEEDED`) has failed, and holds the subject no longer; a
    /// plan made for it (`PLANNED`) clears that. A search that ran out of budget proves nothing (spec 10.2: "Do not
    /// report that a goal is impossible unless the search proves that result"), nor does a provider's rejected result.
    /// Whether the actor's plan for `goal` is the one of no steps that the kernel's own search made when the goal
    /// was met, and the goal is met still. Read from the goal's compiled facts and what the actor believes now, so
    /// it holds however the beliefs were written. A goal with a window is left to the search, which judges the
    /// window each time.
    fn met_plan_stands(&self, aid: &str, goal: &GoalDef, actions: &Shared<Vec<AgentActionDef>>) -> bool {
        let Some(plan) = self.plans.row(aid) else { return false };
        if !plan.valid() || plan.goal_id() != goal.id || !plan.steps().is_empty() {
            return false;
        }
        if self.temporal_constraint_for(aid, &goal.id).is_some() {
            return false;
        }
        let program = self.program_of(aid);
        if !std::ptr::eq(&**actions, &*program.defs) {
            return false;
        }
        let Some(index) = program.goals.iter().position(|g| g == goal) else { return false };
        match (self.agents.get(aid), self.beliefs.get(aid)) {
            (Some(agent), Some(beliefs)) => crate::compiled::holds(agent, beliefs, &program.conditions[index].desired.facts),
            _ => false,
        }
    }

    fn note_goal_failure(&mut self, subject: &str, goal: &GoalDef, verdict: Option<&str>) {
        if matches!(verdict, Some("PROVEN_INFEASIBLE" | "INFEASIBLE_TEMPORAL" | "DEADLINE_EXCEEDED")) {
            if let Some(rp) = self.goal_retry_policies.get(&goal.id).cloned() {
                let key = (subject.to_string(), goal.id.clone());
                let (prev, _) = self.goal_retry_state.get(&key).copied().unwrap_or((0, 0));
                let attempts = prev.saturating_add(1);
                let until = self.tick.saturating_add(rp.backoff_ticks);
                self.goal_retry_state.insert(key, (attempts, until));
                if attempts >= rp.max_retries {
                    self.record_event(subject, event::GOAL_REJECTED, &goal.id, "RETRY_EXHAUSTED");
                }
            }
        }
        let failed = match verdict {
            Some("PROVEN_INFEASIBLE" | "INFEASIBLE_TEMPORAL" | "DEADLINE_EXCEEDED") => !goal.interruptible,
            Some("PLANNED") => false,
            _ => return,
        };
        self.wake(&subject);
        let slot = match self.agents.get_mut(subject) {
            Some(a) => &mut a.failed_goal,
            None => match self.collectives.get_mut(subject) {
                Some(c) => &mut c.failed_goal,
                None => return,
            },
        };
        if failed {
            *slot = Some(goal.id.clone());
        } else if slot.as_deref() == Some(goal.id.as_str()) {
            *slot = None;
        }
    }

    /// Issues the intent for a step an actor is to do now (spec 11.1): its own plan's, or the step of a shared plan
    /// it accepted an assignment for. Either way the actor's execution constraints hold (A5.2: "The kernel must not
    /// bypass a recipient's execution constraints"): the reservations the action requires are acquired first, the
    /// intent goes out under the actor's lease, an Observation deployment proposes and does not dispatch, and the
    /// limit on outstanding requests applies. Returns the id of the intent it dispatched.
    ///
    /// `own` is the step's place in the actor's own plan, when it is one of that plan's: the plan bound it when it
    /// was taken. `compiled` are the compiled forms of `actions`, place for place.
    fn dispatch_step(&mut self, aid: &str, step: &str, own: Option<usize>, actions: &[AgentActionDef], compiled: &[crate::compiled::CompiledAction], goal_id: &str) -> Option<String> {
        let now = self.tick;
        // A grounded step carries its parameter binding (spec 10.2); the intent names the action and its targets.
        let (action_id, parameters) = crate::motivation::split_grounded(step);
        // Which action it is and what its parameters are bound to: as the plan bound it, or read from the step now
        // (an assigned step, or a plan put in with no actions to read it against).
        let kept = own
            .and_then(|at| self.plans.row(aid).and_then(|p| p.steps().get(at)))
            .filter(|s| s.text == step)
            .and_then(|s| s.bound.clone())
            .filter(|b| actions.get(b.def).is_some_and(|def| def.id == action_id) && compiled.len() == actions.len());
        let bound = kept.or_else(|| if compiled.len() == actions.len() { crate::plan::Bound::of(step, actions, &self.labels.read()) } else { None });
        // The binding is checked again before anything is reserved or sent (spec 3: "Re-read the necessary facts.
        // Revalidate the action"; BA-CAR-001 AN-02.T3, AN-09.T2): a step whose target the actor no longer believes is
        // what it was bound for, or whose capability the actor no longer holds, goes nowhere. The actor's plan is
        // marked for replanning and the actor decides again now.
        self.wake(aid);
        let checked = match (self.agents.get(aid), &bound) {
            (None, _) | (_, None) => Err("UNKNOWN_ACTION"),
            (Some(agent), Some(bound)) => {
                let bs = self.beliefs.get(aid).unwrap_or(&self.no_beliefs);
                if !actions[bound.def].required_capabilities.iter().all(|c| agent.capabilities.contains(c)) {
                    Err("MISSING_CAPABILITY")
                } else if compiled[bound.def].binding_holds(bs, agent.location.as_deref(), &bound.targets, &self.labels.read()) {
                    Ok(())
                } else {
                    Err("UNBELIEVED_BINDING")
                }
            }
        };
        if let Err(reason) = checked {
            self.record_event(aid, event::PLAN_REJECTED, goal_id, reason);
            self.detail_last_event(Value::map([("step", step.into())]));
            if let Some(plan) = self.plans.row_mut(aid).filter(|p| p.goal_id() == goal_id) {
                plan.invalidate();
            }
            self.wake(&aid);
            if let Some(a) = self.agents.get_mut(aid) {
                a.next_decision_tick = a.next_decision_tick.min(now);
            }
            return None;
        }
        let executor_id = self.fidelity.leases.current(aid).map_or("executor:default".to_string(), |l| l.holder.clone());
        if !self.action_allows_executor(&action_id, &executor_id) {
            self.record_event(aid, event::PLAN_REJECTED, goal_id, "UNSUPPORTED_EXECUTOR");
            self.detail_last_event(Value::map([("step", step.into()), ("executor", executor_id.as_str().into())]));
            return None;
        }
        // The definition is only read here; borrowing it spares a deep copy per dispatched step.
        let bound = bound.expect("checked above");
        let action_def = actions.get(bound.def);
        let temporal = self.temporal_constraint_for(aid, goal_id);
        // Nothing goes out before the window opens (AN-06.T1: "an execution window"): the step waits, and the actor
        // decides again when the window opens.
        if let Some(earliest) = temporal.and_then(|t| t.earliest_tick).filter(|e| *e > now) {
            self.wake(&aid);
            if let Some(a) = self.agents.get_mut(aid) {
                a.next_decision_tick = a.next_decision_tick.min(earliest);
            }
            return None;
        }
        // A goal whose activity is suspended is not worked on until the activity resumes (A4.5: "Distinguish a goal
        // that remains valid from an activity that can execute now").
        if self.activities.values().any(|a| a.subject_id == aid && a.goal_refs.iter().any(|g| g == goal_id) && matches!(a.status, ActivityStatus::Suspending | ActivityStatus::Suspended)) {
            return None;
        }
        // The revisions of the worlds the step's facts came from, as the kernel last read them (spec 4.3, 11.1): the
        // world refuses the step if it has moved since, and the actor re-reads and revalidates (BA-CAR-001 AN-02.T3).
        // While events the kernel read from such a world are still carried, the actor's beliefs are behind them: the
        // step waits for them, as it waits for its window, and the actor decides again at the next tick.
        // One pass builds the step's fact keys; the revisions and the basis read the same list (both would
        // otherwise derive it again, with a substitution and a sort per dispatched step).
        let facts = compiled[bound.def].step_facts(&actions[bound.def], &bound.targets, &self.labels);
        let expected_revisions = match self.expected_revisions_for(aid, &facts) {
            Ok(expected) => expected,
            Err(_) => {
                self.wake(&aid);
                if let Some(a) = self.agents.get_mut(aid) {
                    a.next_decision_tick = a.next_decision_tick.min(now + 1);
                }
                return None;
            }
        };
        let epoch = self.fidelity.leases.current(aid).map_or(1, |l| l.epoch);
        // The limit on outstanding requests holds new work back before anything is reserved for it (spec 18).
        if self.cfg.deployment_mode != DeploymentMode::Observation && self.outstanding() >= self.cfg.max_outstanding_requests {
            return None;
        }
        let seq = self.next_intent_seq;
        let intent_id = format!("intent.{seq}");
        let deadline_tick = temporal.and_then(|t| t.deadline_tick).or_else(|| Some(now + action_def.map_or(100, |a| a.duration_ticks.max(100))));
        // Spec 2.3, V-003: Observation mode emits uncommitted proposals only and acquires no reservations.
        // Spec 10.1, 11.3, AN-06.T3: otherwise acquire required reservations in stable order before dispatching.
        let reservations = if self.cfg.deployment_mode == DeploymentMode::Observation {
            Vec::new()
        } else if let Some(req_res) = action_def.map(|a| a.required_reservations.as_slice()).filter(|r| !r.is_empty()) {
            match self.acquire_reservations(&intent_id, aid, req_res, &parameters, deadline_tick) {
                Ok(ids) => ids,
                Err(_) => {
                    self.record_event(aid, event::RESERVATION_CONFLICT, &action_id, "RESOURCE_BUSY");
                    return None;
                }
            }
        } else {
            Vec::new()
        };
        self.next_intent_seq += 1;
        let intent = ActionIntent {
            intent_id: intent_id.clone(),
            agent_id: aid.to_string(),
            action_type: action_id,
            parameters,
            requested_tick: now,
            deadline_tick,
            expected_revisions,
            idempotency_key: format!("{}/intent.{seq}", self.cfg.instance_id),
            execution_epoch: epoch,
            status: IntentStatus::Proposed,
            executor_id: executor_id.clone(),
            progress: 0,
            reservations,
        };
        if self.cfg.deployment_mode == DeploymentMode::Observation {
            // V-003: Observation mode emits proposals only, never dispatches mutations.
            self.observation_proposals.push(intent);
            return None;
        }
        let mut dispatched = intent;
        dispatched.status = IntentStatus::Dispatched;
        let basis = self.basis_of(aid, step, facts);
        self.intent_basis.insert(dispatched.intent_id.clone(), basis);
        self.intent_steps.insert(dispatched.intent_id.clone(), step.to_string());
        self.intent_basis_order.push_back((&dispatched.intent_id).into());
        while self.intent_basis_order.len() > MAX_INTENT_BASIS {
            if let Some(old) = self.intent_basis_order.pop_front() {
                self.intent_basis.remove(&old);
            }
        }
        // The intent and its reservations are the actor's active activity's for this goal (A4.2: `active_intent_ids`,
        // `reservation_refs`): its outcome is the activity's progress.
        for activity in self.activities.values_mut().filter(|a| a.subject_id == aid && a.status == ActivityStatus::Active && a.goal_refs.iter().any(|g| g == goal_id)) {
            activity.active_intent_ids.push(dispatched.intent_id.clone());
            activity.reservation_refs.extend(dispatched.reservations.iter().cloned());
            activity.revision += 1;
        }
        self.intents.insert(dispatched.intent_id.clone(), dispatched);
        Some(intent_id)
    }

    /// How many of an actor's intents have no terminal outcome yet.
    /// Whether the subject decides as an individual (spec 12.1: the aggregate profile's decision representation is
    /// "Cohort or group"): every active profile but `Aggregate`. A subject at the aggregate profile selects no goal,
    /// plans nothing, sends no intent, answers no assignment or proposal and is offered no work, until a profile
    /// change (an expansion, a revert, a host's request) makes it individual again. Its beliefs, needs and
    /// obligations stay as they are for that moment. A subject that is not an actor record (a collective) is not at
    /// a profile and is not held back here.
    pub fn decides_individually(&self, agent_id: &str) -> bool {
        !self.agents.get(agent_id).map_or(false, |a| a.fidelity == FidelityProfile::Aggregate)
    }

    /// The cohort whose ledger holds the subject, if any.
    pub fn cohort_of(&self, agent_id: &str) -> Option<&str> {
        self.fidelity.cohorts.iter().find(|(_, c)| c.member_ids.iter().any(|m| m == agent_id)).map(|(id, _)| id.as_str())
    }

    pub(crate) fn open_intents_of(&self, agent_id: &str) -> usize {
        self.intents.open_of(agent_id).len()
    }

    /// The step of a shared plan `agent_id` has accepted and not yet issued an intent for (A5.3: "shared plans with
    /// subject-specific tasks"): the issuing collective, the assignment, the step and the collective's goal. The
    /// earliest assignment first.
    fn assigned_step(&self, agent_id: &str) -> Option<(String, String, String, String)> {
        self.assignments.values().filter(|a| a.recipient_id == agent_id && a.status == AssignmentStatus::Active).find_map(|a| {
            let col = self.collectives.get(&a.issuer_id)?;
            let task = col.shared_plan.iter().find(|t| t.assignment_id.as_deref() == Some(a.assignment_id.as_str()) && t.intent_id.is_none() && t.status == AssignmentStatus::Active)?;
            Some((a.issuer_id.clone(), a.assignment_id.clone(), task.action_step.clone(), col.active_goal.clone().unwrap_or_default()))
        })
    }

    /// An actor's turn at the work it accepted (A5.2, A5.3): the assigned step is put to the decision point as the
    /// actor's next action when a point is installed, and is then the actor's own intent, recorded against the
    /// step so the intent's outcome is the assignment's. Returns whether an intent went out.
    fn work_assignment(&mut self, aid: &str) -> bool {
        let Some((collective_id, assignment_id, step, goal_id)) = self.assigned_step(aid) else { return false };
        let now = self.tick;
        if let Some(point) = self.decision_point.as_mut() {
            let empty = &self.no_beliefs;
            let bs = self.beliefs.get(aid).unwrap_or(empty);
            let request = crate::decision::DecisionRequest::NextAction { agent_id: aid.to_string(), tick: now, goal_id: goal_id.clone(), candidates: vec![candidate_for(bs, &step)], relationships: bs.relationships.clone() };
            if point.decide(&request) != crate::decision::DecisionAnswer::Choose(0) {
                return false;
            }
        }
        // The recipient does the step as one of its own actions: its profile's, not every action loaded (A5.2).
        let program = if self.profile_is_missing(aid) { crate::compiled::Program::default() } else { self.program_of(aid).clone() };
        let Some(intent_id) = self.dispatch_step(aid, &step, None, &program.defs, &program.actions, &goal_id) else { return false };
        if let Some(task) = self.collectives.get_mut(&collective_id).and_then(|c| c.shared_plan.iter_mut().find(|t| t.assignment_id.as_deref() == Some(assignment_id.as_str()))) {
            task.intent_id = Some(intent_id);
        }
        true
    }

    /// The assignment whose step `intent_id` carries out, if it is still active.
    fn assignment_of_intent(&self, intent_id: &str) -> Option<String> {
        self.collectives
            .values()
            .flat_map(|c| c.shared_plan.iter())
            .find(|t| t.intent_id.as_deref() == Some(intent_id))
            .and_then(|t| t.assignment_id.clone())
            .filter(|id| self.assignments.get(id).map_or(false, |a| a.status == AssignmentStatus::Active))
    }

    /// Records, for this step, the revision `head` names for `world` when the read reached that head (`read_to`) and
    /// the kernel perceived all of it, so its actors' beliefs from that world are what the world held at that
    /// revision. A read that stopped short of the head, or events of that world still carried for want of room, leave it
    /// pending: its actors' beliefs are behind it, and a step resting on its facts waits for the next read.
    fn note_revision(&mut self, world: &str, read_to: u64, head: Option<(u64, String)>) {
        let Some((head_cursor, revision)) = head else { return };
        if read_to >= head_cursor && self.deferred_events.iter().all(|d| d.source.as_deref().unwrap_or(&d.event.source) != world) {
            self.pending_revisions.remove(world);
            self.provider_revisions.insert(world.to_string(), revision);
        } else {
            self.provider_revisions.remove(world);
            self.pending_revisions.insert(world.to_string(), revision);
        }
    }

    /// The revisions a step's intent expects (spec 4.3: "Include expected revisions in commands"; 11.1
    /// `expected_revisions`): for each world a fact the step rests on came from (a belief's source: the world, its
    /// snapshot or a query to it), the revision the kernel last read that world at, keyed by the world's instance id
    /// as `nexus::Intent` keys it. A step that rests on nothing a world said expects nothing. `Err` names a world the
    /// step rests on whose read events are still carried (`pending_revisions`): the actor's beliefs are behind what
    /// the kernel read, and no revision it could name is the one they hold.
    fn expected_revisions_for(&self, agent_id: &str, facts: &[FactKey]) -> std::result::Result<BTreeMap<String, String>, String> {
        let mut expected = BTreeMap::new();
        let Some(bs) = self.beliefs.get(agent_id) else { return Ok(expected) };
        if self.pending_revisions.is_empty() && self.provider_revisions.is_empty() {
            return Ok(expected);
        }
        let space = self.labels.read();
        for fact in facts {
            let Some(sources) = bs.sources_of(*fact) else { continue };
            for source in sources {
                let world = source_provider(space.name(*source));
                if self.pending_revisions.contains_key(world) {
                    return Err(world.to_string());
                }
                if let Some(revision) = self.provider_revisions.get(world) {
                    expected.insert(world.to_string(), revision.clone());
                }
            }
        }
        Ok(expected)
    }

    /// Why the step is issued: what an explanation of its intent is made from (spec 19).
    fn basis_of(&self, agent_id: &str, step: &str, mut facts: Vec<FactKey>) -> crate::choice::Basis {
        let empty = &self.no_beliefs;
        let bs = self.beliefs.get(agent_id).unwrap_or(empty);
        let goal_id = self.plans.row(agent_id).map(|p| p.goal_id().to_string()).unwrap_or_default();
        // An explanation cites them by subject and then by predicate, in the order of their names.
        {
            let space = self.labels.read();
            facts.sort_by_cached_key(|fact| (space.rank(fact.subject()), space.rank(fact.predicate())));
        }
        let cited = facts.iter().map(|fact| bs.cite_parts(*fact)).collect();
        crate::choice::Basis::of(agent_id, step, goal_id, self.goal_choices.get(agent_id), facts, cited, self.labels.clone())
    }

    /// The decision profile a subject resolves to (addendum A6.1): the most specific whose binding matches it,
    /// `None` when none does (the subject decides as the kernel always did), and an error naming both when two
    /// match it alike. Read again from the agent's record after a restore: nothing of it is saved.
    pub fn decision_profile_for(&self, agent_id: &str) -> std::result::Result<Option<DecisionProfile>, AmbiguousProfile> {
        let Some(a) = self.agents.get(agent_id) else {
            // A collective resolves as a subject of its own, by its id or the archetype `collective` (A5.1: "decision
            // profile"); it holds no memberships and decides at the individual fidelity.
            if self.collectives.contains_key(agent_id) {
                return DecisionProfile::resolve(self.decision_profiles.values(), agent_id, "collective", &BTreeSet::new(), FidelityProfile::Individual.as_str()).map(|p| p.cloned());
            }
            return Ok(None);
        };
        DecisionProfile::resolve(self.decision_profiles.values(), agent_id, &a.archetype, &a.memberships, a.fidelity.as_str()).map(|p| p.cloned())
    }

    /// The goals and actions a subject uses: its override profile, else its archetype's (for an individual agent,
    /// its declared archetype; for a registered collective, `"collective"`, matching `decision_profile_for`, addendum
    /// A5 and A6.1), else everything registered.
    ///
    /// An override that names a profile the kernel has not loaded gives the subject nothing to choose from: it fails
    /// closed (addendum A6.1; BA-CAR-001 AN-04.T1, AN-11.T3), and a restore refuses a snapshot whose override names one.
    pub fn profile_for(&self, agent_id: &str) -> (Vec<GoalDef>, Vec<AgentActionDef>) {
        if self.profile_is_missing(agent_id) {
            return (Vec::new(), Vec::new());
        }
        self.offered_by(self.profile_id_of(agent_id))
    }

    /// Whether the subject's override names a profile the kernel does not have.
    fn profile_is_missing(&self, agent_id: &str) -> bool {
        self.profile_overrides.get(agent_id).map_or(false, |pid| !self.profiles.contains_key(pid))
    }

    /// The profile `agent_id` goes by: the one its override names, else its archetype's, registered or not.
    fn profile_id_of(&self, agent_id: &str) -> Option<&str> {
        self.profile_overrides
            .get(agent_id)
            .map(String::as_str)
            .or_else(|| self.agents.get(agent_id).map(|a| a.archetype.as_str()))
            .or_else(|| self.collectives.contains_key(agent_id).then_some("collective"))
    }

    fn sync_sensors(&mut self) {
        if !self.sensors.current(&self.perception_rules, &self.learning_rules) {
            self.sensors = crate::sensors::Sensors::compile(&self.perception_rules, &self.learning_rules, &self.fact_types, &self.wire);
        }
    }

    fn compile_profiles(&mut self) {
        self.sensors = crate::sensors::Sensors::compile(&self.perception_rules, &self.learning_rules, &self.fact_types, &self.wire);
        self.programs = self.labels.write(|space| {
            let mut compile = |id| {
                let (goals, defs) = self.offered_by(id);
                crate::compiled::Program::compile(goals, defs, &self.goal_completion_predicates, &self.fact_types, space)
            };
            let base = compile(None);
            let profiles: Vec<_> = self.profiles.keys().map(|id| (id, compile(Some(id.as_str())))).collect();
            Programs {
                profiles: self.profiles.clone(),
                completion: self.goal_completion_predicates.clone(),
                base,
                by_profile: profiles.into_iter().map(|(id, p)| (space.intern(id),p)).collect(),
            }
        });
        for id in self.agents.keys() {
            let layout = self.program_of(id).layout.clone();
            if let Some(bs) = self.beliefs.get_mut(id) { bs.bind(&layout); }
        }
    }

    fn program_of(&self, agent: &str) -> &crate::compiled::Program {
        self.profile_id_of(agent).and_then(|id| self.labels.find(id))
            .and_then(|label| self.programs.by_profile.get(&label)).unwrap_or(&self.programs.base)
    }

    /// The goals and actions the profile offers; all the kernel has when no such profile is registered.
    fn offered_by(&self, profile: Option<&str>) -> (Vec<GoalDef>, Vec<AgentActionDef>) {
        match profile.and_then(|pid| self.profiles.get(pid)) {
            None => (self.goals.clone(), self.actions.clone()),
            Some(p) => (
                self.goals.iter().filter(|g| p.goals.is_empty() || p.goals.contains(&g.id)).cloned().collect(),
                self.actions.iter().filter(|a| p.actions.is_empty() || p.actions.contains(&a.id)).cloned().collect(),
            ),
        }
    }

    /// Hands newly dispatched intents to their executor (spec 11.2 Dispatched -> Running; spec 16 `al_poll` returns
    /// executor intents). Each intent is handed over once, in intent-id order; the executor reports its terminal
    /// result through `apply_outcome`, or the kernel reconciles it after its deadline.
    pub fn take_dispatched(&mut self) -> Vec<ActionIntent> {
        let mut out = Vec::new();
        // A negotiation message is the kernel's own to carry out, in its tick (AN-07): no executor is handed one.
        let waiting: Vec<String> = self.intents.open().into_iter().filter(|i| i.status == IntentStatus::Dispatched && !negotiation::is_message(&i.action_type)).map(|i| i.intent_id.clone()).collect();
        for id in waiting {
            let i = self.intents.get_mut(&id).expect("listed above");
            i.status = IntentStatus::Running;
            out.push(i.clone());
        }
        out
    }

    /// The cancellations the kernel asks of executors (A4.5 step 2), by intent id with the reason, oldest id first;
    /// taken, they are the host's to carry out. An intent that ends before they are taken needs none.
    pub fn take_cancellations(&mut self) -> Vec<(String, String)> {
        let open: Vec<(String, String)> = std::mem::take(&mut self.cancel_requests).into_iter().filter(|(i, _)| self.intents.get(i).map_or(false, |x| !x.status.is_terminal())).collect();
        open
    }

    /// Ends an intent nobody has taken (`Dispatched`) as cancelled, with its reservations, and asks the executor of one
    /// already under way to stop it (`cancel_requests`); `intent.cancelled` says which and why.
    fn withdraw_intent(&mut self, intent_id: &str, reason: &str) {
        let Some(intent) = self.intents.get(intent_id) else { return };
        let agent = intent.agent_id.clone();
        match intent.status {
            IntentStatus::Dispatched => {
                let outcome = ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("{intent_id}:{}", reason.to_lowercase()), status: IntentStatus::Cancelled, completion_tick: self.tick, effects: Value::Null, event_refs: vec![], reason_code: reason.into() };
                if self.apply_outcome_unchecked(outcome).is_ok() {
                    self.record_event(&agent, event::INTENT_CANCELLED, intent_id, reason);
                }
            }
            s if !s.is_terminal() => {
                self.cancel_requests.insert(intent_id.into(), reason.to_string());
                self.record_event(&agent, event::INTENT_CANCELLED, intent_id, &format!("{reason}_REQUESTED"));
            }
            _ => {}
        }
    }

    /// Intents whose outcome is not yet known, for an executor or adapter to reconcile after a restore.
    pub fn outstanding_intents(&self) -> Vec<&ActionIntent> {
        self.intents.open()
    }

    /// Submits a manual or adapter-driven intent through the durable operation journal.
    /// Rejects world-changing submissions in Observation mode (V-003), allows idempotent replay of an identical
    /// existing intent (`agent_id`, `action_type`, `parameters`, `idempotency_key`), refuses reuse of an existing
    /// intent or operation id with different content (`DuplicateConflict`, spec 7.2, NEXUS §9, GEN-05), validates
    /// execution epoch (V-012), and lifts `next_intent_seq` past any numeric `intent.<n>` suffix so live and
    /// restored counters agree (spec 7.2).
    pub fn submit_intent(&mut self, mut intent: ActionIntent) -> Result<String> {
        self.reject_if_not_accepting_work("submit_intent")?;
        if !self.action_allows_executor(&intent.action_type, &intent.executor_id) {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("executor {} is not permitted for action {}", intent.executor_id, intent.action_type),
            ));
        }
        if self.cfg.deployment_mode == DeploymentMode::Observation {
            intent.status = IntentStatus::Proposed;
            let id = intent.intent_id.clone();
            self.observation_proposals.push(intent);
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("observation mode forbids mutating intent {id}")));
        }
        // An intent already in the journal is accepted again only when its semantic content matches (spec 7.2:
        // "Do not reuse an identifier within a simulation instance"; NEXUS §9: "Return the original receipt on
        // identical duplicate submission. Reject the same ID with a different payload").
        if let Some(existing) = self.intents.get(&intent.intent_id) {
            if existing.agent_id == intent.agent_id
                && existing.action_type == intent.action_type
                && existing.parameters == intent.parameters
                && existing.idempotency_key == intent.idempotency_key
            {
                return Ok(intent.intent_id);
            }
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("intent {} already exists with different content", intent.intent_id),
            ));
        }
        if self.nexus_receipts.contains_key(&intent.intent_id) {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("operation id {} already used", intent.intent_id),
            ));
        }
        if self.retired_ids.contains(&intent.agent_id) {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "a retired actor cannot submit an intent"));
        }
        self.fidelity.validate_epoch(&intent.agent_id, &intent.executor_id, intent.execution_epoch)?;
        let id = intent.intent_id.clone();
        if let Some(n) = id.strip_prefix("intent.").and_then(|s| s.parse::<u64>().ok()) {
            self.next_intent_seq = self.next_intent_seq.max(n.saturating_add(1));
        }
        intent.status = IntentStatus::Dispatched;
        self.intents.insert(id.clone(), intent);
        Ok(id)
    }

    /// Applies a terminal outcome an executor reports without naming itself (the outcome of spec 11.2), idempotently
    /// (V-009). Returns `Ok(true)` if applied, `Ok(false)` if already applied (duplicate delivery ignored).
    ///
    /// An outcome that names nobody is taken as the word of the executor the intent went to, and is fenced as that
    /// executor's report would be. After a hand-over moved the intent to a new lease it could be the fenced executor's
    /// as well as the new one's, so it is refused with `NotAuthorised`, one `outcome.rejected` event
    /// (`REPORTER_REQUIRED`) and no other change; the executor that holds the actor reports under its own name and
    /// epoch (`apply_outcome_from`) (spec 12.2: "Reject stale executor commands with an old epoch"; I-14: "Revoked
    /// epoch cannot commit effects"; BA-CAR-001 AN-10.T3). A world's receipt through the contract is the authority's
    /// word, not an executor's, and is applied by `DecisionCollector::apply_outcome`.
    /// Checks whether `outcome.outcome_id` was already applied (spec 11.2, NEXUS §9, I-12; BA-CAR-002 INT-02.T2).
    /// Returns `Ok(Some(false))` for an identical duplicate (or a legacy snapshot entry with no recorded hash),
    /// `Err(DuplicateConflict)` for a conflicting payload under the same `outcome_id` with zero mutation, and
    /// `Ok(None)` when this `outcome_id` has not yet been applied.
    fn check_applied_outcome(&self, outcome: &ActionOutcome) -> Result<Option<bool>> {
        if let Some(prev_hash) = self.applied_outcomes.get(&outcome.outcome_id) {
            if let Some(prev) = prev_hash {
                if prev != &outcome.payload_hash() {
                    return Err(NexusError::new(
                        ErrorCode::DuplicateConflict,
                        format!("outcome {} already applied with a different payload", outcome.outcome_id),
                    ));
                }
            }
            return Ok(Some(false));
        }
        Ok(None)
    }

    /// Authoritative consumed resources recorded on the terminal outcome of `intent_id` (spec §11.2, tw 409).
    pub fn consumed_resources_for(&self, intent_id: &str) -> Option<&BTreeMap<String, i64>> {
        self.outcome_consumed_resources.get(intent_id)
    }

    pub fn apply_outcome(&mut self, outcome: ActionOutcome) -> Result<bool> {
        if let Some(dup) = self.check_applied_outcome(&outcome)? {
            return Ok(dup);
        }
        if self.handed_over.contains(&outcome.intent_id) {
            let agent_id = self.intents.get(&outcome.intent_id).map(|i| i.agent_id.clone()).unwrap_or_default();
            self.record_event(&agent_id, event::OUTCOME_REJECTED, &outcome.intent_id, "REPORTER_REQUIRED");
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("intent {} was handed over: its outcome must name the executor that reports it and its epoch", outcome.intent_id),
            ));
        }
        self.apply_outcome_of_record(outcome)
    }

    /// Applies an outcome as the word of the intent's executor of record: the authority's answer (a world's receipt
    /// through the contract, a provider's status at reconciliation) or an unnamed executor report `apply_outcome`
    /// admitted.
    fn apply_outcome_of_record(&mut self, outcome: ActionOutcome) -> Result<bool> {
        let Some(intent) = self.intents.get(&outcome.intent_id) else { return self.apply_outcome_unchecked(outcome) };
        let (executor_id, execution_epoch) = (intent.executor_id.clone(), intent.execution_epoch);
        self.apply_outcome_from(outcome, &executor_id, execution_epoch)
    }

    /// Records confirmed progress (`0..=1000`) on an open intent from the executor holding the actor's current lease
    /// at `execution_epoch` (spec 12.2, NEXUS §13, I-14; BA-CAR-002 INT-02.T1). A late or wrong-epoch report is
    /// refused with `NotAuthorised`, one `outcome.rejected` (`STALE_EPOCH`) event, and zero state mutation; a
    /// non-monotonic regression or out-of-range value is refused without mutation.
    pub fn report_intent_progress_from(&mut self, intent_id: &str, progress: i64, executor_id: &str, execution_epoch: u64) -> Result<i64> {
        let (agent_id, current_executor, current_epoch, status, current_progress) = {
            let intent = self
                .intents
                .get(intent_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown intent {intent_id}")))?;
            (intent.agent_id.clone(), intent.executor_id.clone(), intent.execution_epoch, intent.status, intent.progress)
        };
        let lease_fenced = self.fidelity.leases.current(&agent_id).is_some()
            && self.fidelity.validate_epoch(&agent_id, executor_id, execution_epoch).is_err();
        if lease_fenced || current_executor != executor_id || current_epoch != execution_epoch {
            self.record_event(&agent_id, event::OUTCOME_REJECTED, intent_id, "STALE_EPOCH");
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("stale executor progress report for intent {intent_id} (executor {executor_id} epoch {execution_epoch})"),
            ));
        }
        if status.is_terminal() {
            return Err(NexusError::new(ErrorCode::InvalidTransition, format!("intent {intent_id} is already {}", status.as_str())));
        }
        if !(0..=1000).contains(&progress) {
            return Err(NexusError::new(ErrorCode::InvalidSchema, format!("intent progress {progress} must be in 0..=1000")));
        }
        if progress < current_progress {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("intent {intent_id} progress {progress} cannot regress below confirmed progress {current_progress}"),
            ));
        }
        let intent = self.intents.get_mut(intent_id).expect("checked above");
        intent.progress = progress;
        Ok(intent.progress)
    }

    /// Records confirmed progress units on an active (or suspending) `ActivityInstance` from the executor holding
    /// the subject's current lease at `execution_epoch` (addendum A4.1, A4.2, A10; NEXUS §13, I-14; BA-CAR-002
    /// INT-02.T1). A late or wrong-epoch report is refused with `NotAuthorised`, one `outcome.rejected`
    /// (`STALE_EPOCH`) event, and zero state mutation.
    pub fn report_activity_progress_from(&mut self, activity_id: &str, units: i64, executor_id: &str, execution_epoch: u64) -> Result<i64> {
        let (subject_id, act_executor, act_epoch, status) = {
            let act = self
                .activities
                .get(activity_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown activity {activity_id}")))?;
            (act.subject_id.clone(), act.executor_id.clone(), act.execution_epoch, act.status)
        };
        let lease_fenced = self.fidelity.leases.current(&subject_id).is_some()
            && self.fidelity.validate_epoch(&subject_id, executor_id, execution_epoch).is_err();
        let act_fenced = act_executor.as_deref().is_some_and(|e| e != executor_id)
            || act_epoch.is_some_and(|ep| ep != execution_epoch);
        if lease_fenced || act_fenced {
            self.record_event(&subject_id, event::OUTCOME_REJECTED, activity_id, "STALE_EPOCH");
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("stale executor progress report for activity {activity_id} (executor {executor_id} epoch {execution_epoch})"),
            ));
        }
        if !matches!(status, ActivityStatus::Active | ActivityStatus::Suspending) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("activity {activity_id} is {} and cannot record progress", status.as_str()),
            ));
        }
        let act = self.activities.get_mut(activity_id).expect("checked above");
        act.record_confirmed_progress(units)?;
        if act.status == ActivityStatus::Suspending && act.confirmed_units >= act.required_units {
            act.transition(ActivityStatus::Completed)?;
        }
        Ok(act.confirmed_units)
    }

    /// Applies an outcome an executor reports under its own name and the epoch of the lease it acted under (an
    /// outcome message that names `executor_id` and `execution_epoch`, read by `ActionOutcome::reporter_of`). It is
    /// taken only from the executor that holds the actor's lease at that epoch: a report from one a transition or a
    /// hand-over fenced is refused with `NotAuthorised`, one `outcome.rejected` event (`STALE_EPOCH`) and no other
    /// change (spec 12.2, "Reject stale executor commands with an old epoch"; I-14; BA-CAR-001 AN-10.T3).
    pub fn apply_outcome_from(&mut self, outcome: ActionOutcome, executor_id: &str, execution_epoch: u64) -> Result<bool> {
        if let Some(dup) = self.check_applied_outcome(&outcome)? {
            return Ok(dup);
        }
        if let Some(intent) = self.intents.get(&outcome.intent_id) {
            if self.fidelity.leases.current(&intent.agent_id).is_some() && self.fidelity.validate_epoch(&intent.agent_id, executor_id, execution_epoch).is_err() {
                let agent_id = intent.agent_id.clone();
                self.record_event(&agent_id, event::OUTCOME_REJECTED, &outcome.intent_id, "STALE_EPOCH");
                return Err(NexusError::new(
                    ErrorCode::NotAuthorised,
                    format!("stale executor outcome for intent {} (executor {executor_id} epoch {execution_epoch})", outcome.intent_id),
                ));
            }
        }
        self.apply_outcome_unchecked(outcome)
    }

    fn apply_outcome_unchecked(&mut self, outcome: ActionOutcome) -> Result<bool> {
        if let Some(dup) = self.check_applied_outcome(&outcome)? {
            return Ok(dup);
        }
        // Validate explicit consumed_resources before mutating any state (spec §11.2, tw 409).
        let consumed = outcome.consumed_resources()?;
        // An outcome for an intent the journal does not hold (one never issued, or one closed and removed under
        // the retention rule) is refused, and leaves no record of itself behind.
        if !self.intents.contains_key(&outcome.intent_id) {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown intent {}", outcome.intent_id)));
        }
        self.applied_outcomes.insert(outcome.outcome_id.clone(), Some(outcome.payload_hash()));
        if !consumed.is_empty() {
            self.outcome_consumed_resources.insert(outcome.intent_id.clone(), consumed);
        }
        let intent = self
            .intents
            .get_mut(&outcome.intent_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown intent {}", outcome.intent_id)))?;
        intent.status = outcome.status;
        if outcome.status.is_terminal() && self.cfg.journal_retention_ticks.is_some() {
            self.journal_closed.insert(outcome.intent_id.clone(), (self.tick, outcome.outcome_id.clone()));
        }
        let agent_id = intent.agent_id.clone();
        let intent_parameters = intent.parameters.clone();
        let intent_action = intent.action_type.clone();
        let intent_reservations = intent.reservations.clone();
        // An intent that carries out a step of a shared plan reports to the collective, not to the actor's own
        // plan (A5.3: "Propagate outcomes upward only through permitted reports"): committed, the assignment is
        // fulfilled; ended any other way, it failed and the collective's configured response follows.
        let assigned = if outcome.status.is_terminal() { self.assignment_of_intent(&outcome.intent_id) } else { None };
        // A negotiation message, and the world action a proposal's commitment is, are not steps of the actor's own
        // plan either: the first is closed here, the second settles its proposal.
        let settles = self.negotiations.proposals.values().any(|p| p.commit_intent_id.as_deref() == Some(outcome.intent_id.as_str()));
        // A message the actor sent as a step of its own plan (an opening offer) is that plan's step.
        let own_step = assigned.is_none() && !settles && (!negotiation::is_message(&intent_action) || self.intent_steps.contains_key(&outcome.intent_id));
        if settles && outcome.status.is_terminal() {
            self.settle_from_outcome(&outcome);
        }
        if let Some(assignment_id) = assigned.as_deref() {
            let reason = if outcome.reason_code.is_empty() { outcome.status.as_str() } else { outcome.reason_code.as_str() };
            self.report_assignment_outcome(assignment_id, outcome.status == IntentStatus::Committed, reason)?;
        }
        if outcome.status.is_terminal() {
            self.release_reservations_for(&outcome.intent_id);
            // Action completion is a decision event (spec 13).
            let now = self.tick;
            self.wake(&agent_id);
            if let Some(a) = self.agents.get_mut(&agent_id) {
                a.next_decision_tick = a.next_decision_tick.min(now);
            }
            if matches!(outcome.status, IntentStatus::Committed | IntentStatus::Failed) {
                self.report_to_collectives(&agent_id, &intent_parameters, outcome.status == IntentStatus::Committed, &outcome.reason_code);
            }
        }
        let step = if outcome.status.is_terminal() { self.intent_steps.remove(&outcome.intent_id) } else { None };
        // A failed outcome, and a refusal at admission (spec 11.2: `Validating --> Rejected`, as a receipt `rejected`
        // says it), are a failed outcome for the step (spec 10.3: replan after an invalid action; spec 13: action
        // completion is a decision event): the step cools down, so the plan is made again without it and the actor
        // tries something else instead of sending what the owner refused on every tick.
        // A refusal because the world moved since the step was grounded (`REVISION_CONFLICT`) is not a refusal of the
        // step: the actor re-reads the facts and revalidates the step before it goes out again, and replans only
        // when the step no longer holds (spec 4.3: "On a conflict ... Re-read the necessary facts. Revalidate the
        // action. Replan only when necessary"; 18: "Revision conflict | Refresh facts and revalidate"). It does not
        // cool down, and the plan stands; `dispatch_step` checks the binding against what the actor then believes.
        let revision_conflict = outcome.reason_code == ErrorCode::RevisionConflict.as_str();
        if matches!(outcome.status, IntentStatus::Failed | IntentStatus::Rejected) && !revision_conflict {
            let action_id = crate::motivation::grounded_action(step.as_deref().unwrap_or(&intent_action));
            let step_key = step.clone().unwrap_or_else(|| intent_action.clone());
            if let Some(rp) = self.action_retry_policies.get(action_id).cloned() {
                let rk = (agent_id.clone(), step_key.clone());
                let count = self.action_retry_counts.get(&rk).copied().unwrap_or(0).saturating_add(1);
                self.action_retry_counts.insert(rk, count);
                if count >= rp.max_retries {
                    self.record_caused_event(&agent_id, event::ACTION_COOLDOWN, &step_key, "RETRY_EXHAUSTED", outcome.event_refs.clone());
                } else if rp.backoff_ticks > 0 {
                    let until = self.tick.saturating_add(rp.backoff_ticks);
                    self.failure_cooldowns.insert((agent_id.clone(), step_key.clone()), until);
                    let reason = if outcome.status == IntentStatus::Failed { "FAILED" } else { "REJECTED" };
                    self.record_caused_event(&agent_id, event::ACTION_COOLDOWN, &step_key, reason, outcome.event_refs.clone());
                }
            } else {
                let ticks = self.action_failure_cooldowns.get(action_id).copied().unwrap_or(self.cfg.failure_cooldown_ticks);
                if let Some(step_s) = step.as_ref().filter(|_| ticks > 0) {
                    let until = self.tick + ticks;
                    self.failure_cooldowns.insert((agent_id.clone(), step_s.clone()), until);
                    let reason = if outcome.status == IntentStatus::Failed { "FAILED" } else { "REJECTED" };
                    self.record_caused_event(&agent_id, event::ACTION_COOLDOWN, step_s, reason, outcome.event_refs.clone());
                }
            }
        }
        if outcome.status == IntentStatus::Committed {
            if let Some(step_key) = step.as_deref() {
                self.action_retry_counts.remove(&(agent_id.clone(), step_key.to_string()));
            }
            if let Some(plan) = self.plans.row_mut(&agent_id).filter(|_| own_step) {
                plan.advance();
            }
            // A committed outcome of an intent an activity holds (A4.2: `active_intent_ids`) is a committed effect of
            // the activity, and counts as one confirmed unit of its progress, in its definition's units; a failed
            // outcome is none (addendum A4.1: "Use the intent and outcome protocol in base §11. Progress must
            // distinguish estimated progress, confirmed progress, and committed effects").
            for activity in self.activities.values_mut().filter(|a| a.active_intent_ids.contains(&outcome.intent_id)) {
                activity.record_confirmed_progress(1)?;
                // A suspension pending this outcome that the outcome completes is a completion (A4.3).
                if activity.status == ActivityStatus::Suspending && activity.confirmed_units >= activity.required_units {
                    activity.transition(ActivityStatus::Completed)?;
                }
            }
            // Apply any need satisfaction reported in committed outcome effects
            if let Some(sat) = outcome.effects.get("satisfy_need").and_then(Value::as_str) {
                let delta = outcome.effects.get("amount").and_then(Value::as_int).unwrap_or(500);
                self.wake(&agent_id);
                if let Some(a) = self.agents.get_mut(&agent_id) {
                    let cur = a.needs.get(sat).copied().unwrap_or(0);
                    a.needs.insert(sat.into(), (cur - delta).max(0));
                }
            }
            if let Some(loc) = outcome.effects.get("location").and_then(Value::as_str) {
                self.wake(&agent_id);
                if let Some(a) = self.agents.get_mut(&agent_id) {
                    a.location = Some(loc.into());
                }
            }
        } else if matches!(outcome.status, IntentStatus::Failed | IntentStatus::Rejected) && !revision_conflict {
            if let Some(plan) = self.plans.row_mut(&agent_id).filter(|_| own_step) {
                plan.invalidate();
            }
        }
        // An activity's intent that has an outcome is no longer outstanding, nor are its reservations; a suspension
        // that waited for it is complete (A4.3: "Use a pending state while an action outcome is unknown").
        if outcome.status.is_terminal() {
            let mut suspended: Vec<(String, String, String)> = Vec::new();
            for activity in self.activities.values_mut().filter(|a| a.active_intent_ids.contains(&outcome.intent_id)) {
                activity.active_intent_ids.retain(|i| i != &outcome.intent_id);
                activity.reservation_refs.retain(|r| !intent_reservations.contains(r));
                activity.revision += 1;
                if activity.status == ActivityStatus::Suspending && activity.active_intent_ids.is_empty() {
                    activity.transition(ActivityStatus::Suspended)?;
                    suspended.push((activity.subject_id.clone(), activity.activity_id.clone(), activity.interruption_cause.clone().unwrap_or_default()));
                }
            }
            for (subject, id, cause) in suspended {
                self.record_caused_event(&subject, event::ACTIVITY_SUSPENDED, &id, &cause, outcome.event_refs.clone());
            }
        }
        Ok(true)
    }

    /// Enters `Reconciling` after a timeout and queries the provider for authoritative command status (V-010).
    /// Recovers a committed result without re-executing the command.
    pub fn reconcile_intent(&mut self, intent_id: &str, provider_id: &str) -> Result<IntentStatus> {
        let idemp = {
            let intent = self
                .intents
                .get_mut(intent_id)
                .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown intent {intent_id}")))?;
            intent.status = IntentStatus::Reconciling;
            intent.idempotency_key.clone()
        };
        let receipt = self
            .providers
            .get(provider_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown provider {provider_id}")))?
            .status(&idemp)?;
        let final_status = match receipt.status {
            Status::Completed => IntentStatus::Committed,
            Status::Failed | Status::Rejected => IntentStatus::Failed,
            Status::Cancelled => IntentStatus::Cancelled,
            _ => IntentStatus::Reconciling,
        };
        if final_status.is_terminal() {
            self.apply_outcome_of_record(ActionOutcome {
                intent_id: intent_id.into(),
                outcome_id: format!("reconciled:{idemp}"),
                status: final_status,
                completion_tick: 0,
                effects: Value::Null,
                event_refs: receipt.event_refs,
                reason_code: "RECONCILED".into(),
            })?;
        }
        Ok(final_status)
    }

    /// Canonical state value for deterministic hashing and replay comparison (V-014).
    pub fn canonical_state(&self) -> Value {
        let mut v = self.canonical_base();
        // Written only when there are any, so a kernel without them keeps its hash: the assignment ledger, the
        // collectives with their delegated scopes (A5), and the adaptation estimates with their applied keys (A8).
        if let Value::Map(m) = &mut v {
            if !self.assignments.is_empty() {
                m.insert("assignments".into(), self.assignments_value());
            }
            if !self.collectives.is_empty() {
                m.insert("collectives".into(), Value::Map(self.collectives.iter().map(|(id, c)| (id.into(), c.to_value())).collect()));
            }
            if !self.negotiations.is_empty() {
                m.insert("negotiations".into(), self.negotiations.to_value());
            }
            // Spec 17: "A kernel snapshot must contain ... reservations". What is held, the limits the kernel was
            // given and the counter its reservation ids come from; and the temporal constraints plans are checked
            // against (AN-06).
            if !self.active_reservations.is_empty() || !self.resource_capacities.is_empty() || !self.scope_capacities.is_empty() || self.next_reservation_seq != 1 {
                let capacities = |c: &BTreeMap<String, usize>| Value::Map(c.iter().map(|(k, n)| (k.into(), Value::Int(*n as i64))).collect());
                m.insert(
                    "reservations".into(),
                    Value::map([
                        ("held", Value::List(self.active_reservations.values().map(HeldReservation::to_value).collect())),
                        ("resource_capacities", capacities(&self.resource_capacities)),
                        ("scope_capacities", capacities(&self.scope_capacities)),
                        ("next_seq", (self.next_reservation_seq as i64).into()),
                    ]),
                );
            }
            if !self.goal_temporal_constraints.is_empty() || !self.agent_goal_temporal_constraints.is_empty() {
                m.insert(
                    "temporal".into(),
                    Value::map([
                        ("goals", Value::Map(self.goal_temporal_constraints.iter().map(|(g, c)| (g.into(), c.to_value())).collect())),
                        (
                            "agents",
                            Value::List(self.agent_goal_temporal_constraints.iter().map(|((a, g), c)| Value::map([("agent", a.as_str().into()), ("goal", g.as_str().into()), ("constraint", c.to_value())])).collect()),
                        ),
                    ]),
                );
            }
            if !self.adaptation.taught.is_empty() {
                let record = |event: &String, rule: &String, taught: &crate::agency::Taught| {
                    // By name: two kernels may have numbered the same actors differently.
                    let mut actors: Vec<_> = taught.actors.iter().map(|who| self.labels.name(*who)).collect();
                    actors.sort_unstable();
                    Value::map([("event", event.as_str().into()), ("rule", rule.as_str().into()), ("until", taught.until.into()), ("actors", Value::List(actors.iter().map(|a| Value::from(&**a)).collect()))])
                };
                m.insert("taught".into(), Value::List(self.adaptation.taught.iter().flat_map(|(event, rules)| rules.iter().map(move |(rule, t)| (event, rule, t))).map(|(e, r, t)| record(e, r, t)).collect()));
            }
            if !self.adaptation.estimates.is_empty() || !self.adaptation.applied_keys.is_empty() {
                m.insert(
                    "adaptation".into(),
                    Value::map([
                        ("estimates", Value::List(self.adaptation.estimates.iter().map(|((s, f), e)| Value::map([("subject", s.as_str().into()), ("field", f.as_str().into()), ("estimate", (*e).into())])).collect())),
                        ("applied_keys", Value::List(self.adaptation.applied_keys.iter().map(|k| k.as_str().into()).collect())),
                    ]),
                );
            }
        }
        v
    }

    fn canonical_base(&self) -> Value {
        Value::map([
            ("instance_id", self.cfg.instance_id.as_str().into()),
            ("seed", (self.cfg.seed as i64).into()),
            ("tick", self.tick.into()),
            ("agents", Value::Map(self.agents.iter().map(|(k, _)| (k.into(), self.settled_agent(k).expect("the iterated actor is held").to_value())).collect())),
            ("beliefs", Value::Map(self.beliefs.iter().map(|(k, v)| (k.into(), v.to_value())).collect())),
            ("plans", Value::Map(self.plans.iter().map(|(k, v)| (k.into(), v.to_value())).collect())),
            ("activities", Value::Map(self.activities.iter().map(|(k, v)| (k.into(), v.to_value())).collect())),
            ("routines", Value::Map(self.routines.iter().map(|(k, v)| (k.into(), v.to_value())).collect())),
            ("intents", Value::Map(self.intents.iter().map(|(k, v)| (k.into(), v.to_value())).collect())),
            ("provider_cursors", Value::Map(self.provider_cursors.iter().map(|(k, v)| (k.into(), Value::Int(*v as i64))).collect())),
            ("fidelity", self.fidelity.to_value()),
        ])
    }

    /// The hash of everything a snapshot keeps that bears on what the kernel does next (spec 22 V-014: "identical
    /// canonical state hashes"; BA-CAR-001 AN-11.T4): the hashed state, and beside it the journal's applied outcomes
    /// and closing record, the plan step behind each open intent, the cooldowns, the scheduler, the queues and carried
    /// work, the counters, the receipts, the transaction in progress, the authority map, the overrides, the host's
    /// fidelity requests and demand, and the identity of the content and configuration. Left out ([`UNHASHED`]):
    /// `intent_basis`, the explanation of each intent (spec 19 diagnostics), and the decision journal, the record of
    /// what the kernel did and why, which a refusal that changes nothing still writes to. Both are saved and
    /// restored; the journal is compared by reading it (`read_events`).
    pub fn state_hash(&self) -> String {
        let mut body = self.snapshot_body();
        strip_unhashed(&mut body);
        json::hash(&body)
    }

    /// Exports a checksummed kernel snapshot (spec 17, V-015).
    pub fn export_snapshot(&self) -> Value {
        let body = self.snapshot_body();
        let checksum = json::hash(&body);
        Value::map([("body", body), ("checksum", checksum.as_str().into())])
    }

    /// A kernel with this one's configuration, content identity and profiles, and no state: what a snapshot body is
    /// read into to see what it gives back, and what the state before a prepared transaction is written from.
    fn scratch(&self) -> AnimusKernel {
        let mut k = AnimusKernel::new(self.cfg.clone());
        // In this kernel's label space: what is read into it is in this kernel's labels, and it names them as this
        // kernel does.
        let text: Vec<std::sync::Arc<str>> = self.fact_types.text.iter().map(|predicate| self.labels.name(*predicate)).collect();
        let text: Vec<&str> = text.iter().map(|name| &**name).collect();
        k.share_labels(self.labels.clone(), &text);
        k.content = self.content.clone();
        k.decision_profiles = self.decision_profiles.clone();
        k.profiles = self.profiles.clone();
        k
    }

    fn snapshot_body(&self) -> Value {
        let mut body = Value::map([
            ("schema_version", SCHEMA_VERSION.into()),
            ("state", self.canonical_state()),
            ("applied_outcomes", Value::List(self.applied_outcomes.keys().map(|s| s.as_str().into()).collect())),
            ("next_intent_seq", (self.next_intent_seq as i64).into()),
            // Behaviour that must survive a save: refusals cooling down, and the plan step behind each open intent.
            // The intent basis travels too, so an explanation reads the same after a load.
            (
                "failure_cooldowns",
                Value::List(
                    self.failure_cooldowns
                        .iter()
                        .map(|((agent, step), until)| Value::map([("agent", agent.as_str().into()), ("step", step.as_str().into()), ("until", (*until).into())]))
                        .collect(),
                ),
            ),
            ("intent_steps", Value::Map(self.intent_steps.iter().map(|(k, v)| (k.into(), Value::from(v.as_str()))).collect())),
            ("intent_basis", Value::List(self.intent_basis_order.iter().filter_map(|id| self.intent_basis.get(id).map(|b| Value::map([("intent", id.as_str().into()), ("basis", b.clone())]))).collect())),
            // The transaction the kernel is in (addendum A11, A12: provisional transaction status). The decision state
            // itself is the kernel's own and is saved as it stands.
            ("provisional_tx", Value::Map(self.provisional_tx.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())),
            // When each closed intent was closed, and by which outcome: what the retention rule goes by (spec 18).
            (
                "journal_closed",
                Value::List(self.journal_closed.iter().map(|(id, (tick, outcome))| Value::map([("intent", id.as_str().into()), ("tick", (*tick).into()), ("outcome", outcome.as_str().into())])).collect()),
            ),
            // What the update cycle has pending (spec 17; V-015): the scheduler's queue with its cancellation tokens and
            // its next token, the observations perceived and not yet delivered (in the composition profile, those the
            // kernel perceived at B4 of the saved tick), and the activity id counter. Kept beside the hashed state, so
            // a save made before them still loads, with nothing pending.
            (
                "scheduled_events",
                Value::List(
                    self.scheduled_events
                        .values()
                        .map(|ev| {
                            Value::map([
                                ("token", (ev.token as i64).into()),
                                ("due_tick", (ev.due_tick as i64).into()),
                                ("priority", ev.priority.into()),
                                ("kind", ev.kind.as_str().into()),
                                ("target", ev.target.as_str().into()),
                                ("cancelled", ev.cancelled.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("cancelled_tokens", Value::List(self.cancelled_tokens.iter().map(|t| (*t as i64).into()).collect())),
            ("next_sched_token", (self.next_sched_token as i64).into()),
            ("next_activity_seq", (self.next_activity_seq as i64).into()),
            ("observation_queue", self.queue_value(&self.observation_queue)),
            // Carried work (spec 13): the events not yet perceived, with the name each one's observations take, and
            // the observations not yet delivered.
            ("deferred_events", Value::List(self.deferred_events.iter().map(|d| nexus::Event::to_value(&d.event)).collect())),
            ("deferred_sources", Value::List(self.deferred_events.iter().map(|d| d.source.as_deref().map_or(Value::Null, Value::from)).collect())),
            ("deferred_observations", self.queue_value(&self.deferred_observations)),
            ("host_inbox", Value::List(self.host_inbox.iter().map(Observation::to_value).collect())),
            // What the kernel answered through the contract (NEXUS §9; spec 17: the durable operation journal): a replayed
            // operation id is answered from its receipt, and nothing is dispatched twice.
            (
                "nexus_receipts",
                Value::Map(self.nexus_receipts.iter().map(|(id, (hash, r))| (id.into(), Value::map([("payload_hash", hash.as_str().into()), ("receipt", r.to_value())]))).collect()),
            ),
            // Schema 2 (spec 17: "the configuration hash ... the authority map"; A12: "decision profiles ... Save
            // content and provider hashes"; A6.1: per-agent profile overrides): what the host and the world set, kept
            // beside the hashed state; and the content the kernel was instantiated from, when it was.
            ("configuration_hash", self.configuration_hash().as_str().into()),
            ("authority_map", Value::Map(self.authority_map.iter().map(|(s, o)| (s.into(), o.as_str().into())).collect())),
            ("profile_overrides", Value::Map(self.profile_overrides.iter().map(|(a, p)| (a.into(), p.as_str().into())).collect())),
            ("content", self.content.as_ref().map_or(Value::Null, |c| Value::map([("package_id", c.package_id.as_str().into()), ("version", c.version.as_str().into()), ("hash", c.hash.as_str().into())]))),
            // Schema 3: the decision journal the kernel serves on the contract (NEXUS §8, §10, `read_events` and
            // `get_frontier` of `nexus::journal::DECISION`): its head, the sequence the last event took, and the events
            // the bound still keeps. A restored kernel numbers on from the head and answers a reader's cursor from
            // before the save as the saved kernel would (NEXUS §10: "Do not rewrite prior events"; §18: "A provider
            // checkpoint shall contain the history consumed by each dependent engine"; BA-CAR-001 AN-11: "sequence
            // counters").
            ("journal", Value::map([("head", (self.journal_seq as i64).into()), ("events", Value::List(self.event_log.iter().map(|e| e.to_value()).collect()))])),
            // Schema 3: the accepted result ledger (addendum A12: "Extend the base checkpoint with ... accepted result
            // ledger"): each call a host's decision provider answered, oldest first, as `decision_records` keeps them; the
            // bound drops the oldest from it (`decision.record_dropped`) and a host takes them (`take_decision_records`).
            ("decision_records", Value::List(self.decision_records.iter().map(DecisionRecord::to_value).collect())),
            // Schema 3: the world's answers to the belief and goal puts the kernel made, by put id and in the order the
            // retention bound drops them: a put already answered is not made again (spec 17: "the durable operation
            // journal"; BA-CAR-001 AN-11: "idempotency records").
            (
                "put_receipts",
                Value::map([
                    ("beliefs", receipts_value(&self.belief_receipts, &self.belief_receipt_order)),
                    ("goals", receipts_value(&self.goal_receipts, &self.goal_receipt_order)),
                ]),
            ),
            // Schema 3: what each actor's last goal evaluation weighed, which the explanation of the intents it sends
            // later cites (spec 19; A12: "rejected alternatives"); kept out of the state hash with the explanations.
            ("goal_choices", Value::Map(self.goal_choices.iter().map(|(a, c)| (a.into(), c.to_value())).collect())),
        ]);
        if !self.decision_profiles.is_empty() {
            if let Value::Map(m) = &mut body {
                m.insert(
                    "decision_profiles".into(),
                    Value::Map(self.decision_profiles.iter().map(|(id, p)| (id.into(), (p.version as i64).into())).collect()),
                );
            }
        }
        if let (life @ Value::Map(_), Value::Map(m)) = (self.life_snapshot(), &mut body) {
            m.insert("life".into(), life);
        }
        if let Value::Map(m) = &mut body {
            // Canonical payload hashes of applied outcomes (NEXUS §9, I-12; BA-CAR-002 INT-02.T2): written when any
            // applied outcome holds a hash, so snapshots from before keep their hash and still restore cleanly.
            let outcome_hashes: BTreeMap<nexus::Text, Value> = self
                .applied_outcomes
                .iter()
                .filter_map(|(id, h)| h.as_ref().map(|h| (id.into(), h.as_str().into())))
                .collect();
            if !outcome_hashes.is_empty() {
                m.insert("applied_outcome_hashes".into(), Value::Map(outcome_hashes.into()));
            }
            if !self.outcome_consumed_resources.is_empty() {
                m.insert(
                    "outcome_consumed_resources".into(),
                    Value::Map(
                        self.outcome_consumed_resources
                            .iter()
                            .map(|(id, res)| (id.into(), Value::Map(res.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())))
                            .collect(),
                    ),
                );
            }
            if !self.plan_input_revisions.is_empty() {
                m.insert(
                    "plan_input_revisions".into(),
                    Value::Map(self.plan_input_revisions.iter().map(|(a, r)| (a.into(), r.as_str().into())).collect()),
                );
            }
            if !self.action_retry_counts.is_empty() {
                m.insert(
                    "action_retry_counts".into(),
                    Value::List(
                        self.action_retry_counts
                            .iter()
                            .map(|((agent, step), count)| Value::map([("agent", agent.as_str().into()), ("step", step.as_str().into()), ("count", (*count as i64).into())]))
                            .collect(),
                    ),
                );
            }
            // A goal set aside is one no longer once a belief has changed: the next decision would say so.
            let retries: Vec<Value> = self
                .goal_retry_state
                .iter()
                .filter(|((agent, _), (attempts, _))| *attempts > 0 || self.beliefs.get(agent.as_str()).is_some_and(BeliefStore::settled))
                .map(|((agent, goal), (attempts, until))| {
                    Value::map([("agent", agent.as_str().into()), ("goal", goal.as_str().into()), ("attempts", (*attempts as i64).into()), ("until", (*until).into())])
                })
                .collect();
            if !retries.is_empty() {
                m.insert("goal_retry_state".into(), Value::List(retries));
            }
            // Proposals an Observation deployment emitted and the host has not taken (V-003): written when there are any.
            if !self.observation_proposals.is_empty() {
                m.insert("observation_proposals".into(), Value::List(self.observation_proposals.iter().map(ActionIntent::to_value).collect()));
            }
            // The open intents a hand-over moved to a new lease, whose outcome must name its reporter: written when there
            // are any.
            if !self.handed_over.is_empty() {
                m.insert("handed_over".into(), Value::List(self.handed_over.iter().map(|s| s.as_str().into()).collect()));
            }
            // The revision each world was read at: written when there are any.
            // Cancellations asked of executors and not yet taken: written when there are any.
            if !self.cancel_requests.is_empty() {
                m.insert("cancel_requests".into(), Value::List(self.cancel_requests.iter().map(|(i, r)| Value::map([("intent_id", i.as_str().into()), ("reason", r.as_str().into())])).collect()));
            }
            // The state a prepared transaction goes back to when the world aborts it (addendum A11; A12: "provisional
            // transaction status"): the snapshot of the kernel as the cycle found it.
            if let Some((tx, backup)) = &self.provisional_backup {
                let before = match backup {
                    Backup::Snapshot(before) => before.clone(),
                    Backup::Cycle(state) => {
                        let mut k = self.scratch();
                        k.authority_map = self.authority_map.clone();
                        k.profile_overrides = self.profile_overrides.clone();
                        k.retired_ids = self.retired_ids.clone();
                        k.nexus_receipts = self.nexus_receipts.clone();
                        k.observation_demand = self.observation_demand.clone();
                        k.fidelity_requests = self.fidelity_requests.clone();
                        (**state).clone().restore(&mut k);
                        k.snapshot_body()
                    }
                };
                m.insert(
                    "provisional_before".into(),
                    Value::map([("tx", tx.as_str().into()), ("body", before), ("offered", Value::List(self.host_offered_in_tx.iter().map(Observation::to_value).collect()))]),
                );
            }
        }
        body
    }

    /// Restores kernel state from a checksummed snapshot, applying schema migrations when needed (spec 17, V-015).
    /// The snapshot is read in full before any of it replaces the kernel's state: a damaged record, wherever it
    /// sits, is refused with the kernel exactly as it was (spec 17: "Reject incompatible state without changing the
    /// source snapshot").
    pub fn restore_snapshot(&mut self, snap: &Value) -> Result<()> {
        let body = req(snap, "body")?.clone();
        let checksum = req_str(snap, "checksum")?;
        if json::hash(&body) != checksum {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "animus snapshot checksum mismatch"));
        }
        let ver = req_int(&body, "schema_version")?;
        if ver > SCHEMA_VERSION || ver < 0 {
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, format!("unsupported snapshot schema_version {ver}")));
        }
        let body = migrate_snapshot(body, ver)?;
        self.check_dependencies(&body)?;
        // Read into a kernel of the same configuration, a sound snapshot gives back what it holds: a record dropped or
        // defaulted on the way in (a damaged one) shows as a difference, and the snapshot is refused with this kernel as
        // it was (spec 17: "Reject incompatible state without changing the source snapshot"; BA-CAR-001 AN-11.T3).
        let mut scratch = self.scratch();
        Restored::read(&body, &self.labels, &self.fact_types)?.apply(&mut scratch);
        given_back(&body, &scratch.snapshot_body(), "")?;
        Restored::read(&body, &self.labels, &self.fact_types)?.apply(self);
        // The resting state is built again from the restored records (3.7): every actor awake, nothing behind,
        // swept at the restored tick, the rules as loaded.
        self.rebuild_rest();
        // A world registered here that the snapshot holds no cursor for is read from now on, as one registered after the
        // restore would be: what it commits before the kernel starts reaches the actors (spec 5.2 step 7, 6.3).
        for (pid, provider) in &self.providers {
            if !self.provider_cursors.contains_key(pid) {
                self.provider_cursors.insert(pid.clone(), provider.snapshot().map(|s| s.cursor).unwrap_or(0));
            }
        }
        // A world that owns beliefs or goals, present at the restore, holds what the actors believe or pursue beyond
        // the snapshot: it is taken up beside the stream (spec 6.3; addendum A11).
        if let Some(pid) = self.beliefs_provider().map(str::to_string) {
            let agents: Vec<String> = self.agents.keys().cloned().collect();
            self.take_up_beliefs(&pid, agents);
        }
        if let Some(pid) = self.goals_provider().map(str::to_string) {
            let agents: Vec<String> = self.agents.keys().cloned().collect();
            self.take_up_goals(&pid, agents);
        }
        // An actor that had no location of its own when saved starts where its world holds its individual now.
        let here: Vec<String> = self.agents.iter().filter(|(_, a)| a.location.is_none() && a.world_entity.is_some()).map(|(id, _)| id.clone()).collect();
        self.take_up_location(here);
        Ok(())
    }

    /// The immutable dependencies a snapshot was taken under, validated against this kernel's before anything is read
    /// (BA-CAR-001 AN-11.T4, AN-04.T3; addendum A12: "Save content and provider hashes"; spec 17: "the configuration
    /// hash"): the configuration hash, the content package (id, version and hash) when the snapshot names one, the
    /// version of each decision profile it records, and every profile a per-agent override names. A mismatch is
    /// `IncompatibleVersion`, with the kernel unchanged: the host loads the content and configuration the snapshot was
    /// taken under, then restores.
    fn check_dependencies(&self, body: &Value) -> Result<()> {
        let refuse = |what: String| Err(NexusError::new(ErrorCode::IncompatibleVersion, what));
        if let Some(saved) = body.get("configuration_hash").and_then(Value::as_str) {
            if saved != self.configuration_hash() {
                return refuse(format!("the snapshot was taken under configuration {saved}, this kernel runs {}", self.configuration_hash()));
            }
        }
        if let Some(saved) = body.get("content").filter(|c| **c != Value::Null) {
            let text = |k: &str| saved.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let (id, version, hash) = (text("package_id"), text("version"), text("hash"));
            match &self.content {
                Some(c) if c.package_id == id && c.version == version && c.hash == hash => {}
                Some(c) => return refuse(format!("the snapshot was taken with content {id} {version} ({hash}), this kernel loaded {} {} ({})", c.package_id, c.version, c.hash)),
                None => return refuse(format!("the snapshot was taken with content {id} {version}, this kernel loaded none")),
            }
        }
        let saved_profiles = body.get("decision_profiles").and_then(Value::as_map);
        for (id, p) in &self.decision_profiles {
            let saved = saved_profiles.and_then(|m| m.get(id.as_str())).and_then(Value::as_int);
            if saved != Some(p.version as i64) {
                return refuse(format!("decision profile {id} is version {} here and {saved:?} in the snapshot", p.version));
            }
        }
        if let Some(gone) = saved_profiles.into_iter().flatten().map(|(id, _)| id).find(|id| !self.decision_profiles.contains_key(id.as_str())) {
            return refuse(format!("decision profile {gone} was loaded when the snapshot was taken and is not here"));
        }
        for (agent, profile) in body.get("profile_overrides").and_then(Value::as_map).into_iter().flatten() {
            if !profile.as_str().map_or(false, |p| self.profiles.contains_key(p)) {
                return refuse(format!("{agent}'s profile override names {profile:?}, which this kernel has not loaded"));
            }
        }
        Ok(())
    }

    fn decision_due(&self, id: &str, now: Tick) -> bool {
        !self.goals.is_empty() && self.agents.get(id).is_some_and(|a| a.lifecycle == AgentLifecycle::Active && a.next_decision_tick <= now) && self.decides_individually(id)
    }

    /// Read-only inspection snapshot (spec 19).
    pub fn inspect(&self) -> KernelInspector {
        let mut oldest_due_decision_tick = None;
        let mut missed_decision_windows = 0;
        if self.state == InstanceState::Running {
            for (id, agent) in self.agents.iter() {
                if self.decision_due(id, self.tick) {
                    let due = agent.next_decision_tick;
                    oldest_due_decision_tick = Some(oldest_due_decision_tick.map_or(due, |old: Tick| old.min(due)));
                    missed_decision_windows += 1;
                }
            }
        }
        KernelInspector {
            instance_id: self.cfg.instance_id.clone(),
            state: self.state,
            tick: self.tick,
            active_agents: self.agents.values().filter(|a| a.lifecycle == AgentLifecycle::Active).count(),
            retired_agents: self.retired_ids.len(),
            outstanding_intents: self.outstanding(),
            committed_outcomes: self.applied_outcomes.len(),
            resync_count: self.resync_count,
            backpressure_rejections: self.backpressure_rejections,
            deferred_events: self.deferred_events.len(),
            deferred_observations: self.deferred_observations.len(),
            oldest_deferred_age: self.oldest_deferred_age(),
            decision_work_spent: self.decision_work_spent,
            oldest_due_decision_tick,
            missed_decision_windows,
            decision_starvation_risk: missed_decision_windows != 0,
            failed_providers: self.failed_providers.iter().cloned().collect(),
            state_hash: self.state_hash(),
        }
    }
}

/// The most recorded provider calls a kernel keeps before the oldest goes (spec 19: bounded retention).
pub const MAX_DECISION_RECORDS: usize = 4096;

/// The counters a restore lifts past every id the snapshot holds (spec 7.2: "Do not reuse an identifier"): given
/// back at or above what the snapshot wrote.
const LIFTED_COUNTERS: &[&str] = &[
    "/next_intent_seq",
    "/next_sched_token",
    "/next_activity_seq",
    "/life/next_assignment_seq",
    "/state/reservations/next_seq",
    "/state/negotiations/next_proposal_seq",
    "/state/negotiations/next_commitment_seq",
];
/// What a restore checks against the kernel rather than reads (`check_dependencies`), and the schema version.
const NOT_READ: &[&str] = &["/schema_version", "/configuration_hash", "/content", "/decision_profiles", "/state/instance_id", "/state/seed"];

/// Whether `back` gives back every record of `saved`: each key of a map with its value, each list whole and in order.
/// `back` may say more (a field the snapshot left out is read as its default and written).
fn given_back(saved: &Value, back: &Value, path: &str) -> Result<()> {
    if NOT_READ.contains(&path) {
        return Ok(());
    }
    let lost = || Err(NexusError::new(ErrorCode::InvalidSchema, format!("the snapshot's record at {} is damaged: it does not read back as written", if path.is_empty() { "/" } else { path })));
    if LIFTED_COUNTERS.contains(&path) {
        return match (saved.as_int(), back.as_int()) {
            (Some(a), Some(b)) if b >= a => Ok(()),
            _ => lost(),
        };
    }
    match (saved, back) {
        (Value::Map(a), Value::Map(b)) => {
            for (k, v) in a {
                let at = format!("{path}/{k}");
                match b.get(k) {
                    Some(w) => given_back(v, w, &at)?,
                    None if *v == Value::Null || NOT_READ.contains(&at.as_str()) => {}
                    None => return Err(NexusError::new(ErrorCode::InvalidSchema, format!("the snapshot's record at {at} is damaged: it does not read back"))),
                }
            }
            Ok(())
        }
        (Value::List(a), Value::List(b)) if a.len() == b.len() => {
            for (i, (v, w)) in a.iter().zip(b).enumerate() {
                given_back(v, w, &format!("{path}/{i}"))?;
            }
            Ok(())
        }
        (a, b) if a == b => Ok(()),
        _ => lost(),
    }
}

/// Receipts as a snapshot writes them: the order the retention bound drops them in, and each receipt by its put id.
fn receipts_value(receipts: &Rows<nexus::Receipt>, order: &VecDeque<nexus::Text>) -> Value {
    Value::map([
        ("order", Value::List(order.iter().map(|id| id.as_str().into()).collect())),
        ("receipts", Value::Map(receipts.iter().map(|(id, r)| (id.into(), r.to_value())).collect())),
    ])
}

/// Reads receipts written by [`receipts_value`]; none when the snapshot has none (schema 2 or before).
fn receipts_from(v: Option<&Value>) -> Result<(Rows<nexus::Receipt>, VecDeque<nexus::Text>)> {
    let Some(v) = v else { return Ok((Rows::new(), VecDeque::new())) };
    let bad = || NexusError::new(ErrorCode::InvalidSchema, "the put receipts do not read");
    let order = v.get("order").and_then(Value::as_list).ok_or_else(bad)?.iter().map(|id| id.as_str().map(nexus::Text::from).ok_or_else(bad)).collect::<Result<VecDeque<_>>>()?;
    let receipts = v.get("receipts").and_then(Value::as_map).ok_or_else(bad)?.iter().map(|(id, r)| Ok((id.to_string(), nexus::Receipt::from_value(r)?))).collect::<Result<Vec<_>>>()?;
    Ok((Rows::from_pairs(receipts), order))
}

/// An intent as a snapshot writes it (spec 11.1, 17).
fn intent_from_value(id: &str, iv: &Value) -> Result<ActionIntent> {
                // Each intent comes back in the state it was saved in. A name the kernel does not know is refused, not read
                // as dispatched: a running or refused intent used to come back queued, and the restored kernel's state
                // hash was not the saved one's.
                let status = IntentStatus::parse(iv.get("status").and_then(Value::as_str).unwrap_or("dispatched"))
                    .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("intent {id} has an unknown status")))?;
    Ok(ActionIntent {
                        intent_id: id.to_string(),
                        agent_id: req_str(iv, "agent_id")?,
                        action_type: req_str(iv, "action_type")?,
                        parameters: iv.get("parameters").cloned().unwrap_or(Value::Null),
                        requested_tick: req_int(iv, "requested_tick")?,
                        deadline_tick: iv.get("deadline_tick").and_then(Value::as_int),
                        // The revisions each authority is expected at, and the reservations (spec 11.1, 17): written
                        // when the intent holds any, so a snapshot from before holds none.
                        expected_revisions: iv.get("expected_revisions").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.into(), v.to_string()))).collect()).unwrap_or_default(),
                        idempotency_key: req_str(iv, "idempotency_key")?,
                        execution_epoch: req_int(iv, "execution_epoch")? as u64,
                        status,
                        executor_id: req_str(iv, "executor_id")?,
                        progress: iv.get("progress").and_then(Value::as_int).unwrap_or(0),
                        reservations: iv.get("reservations").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
    })
}

/// The parts of a snapshot body the state hash leaves out (`AnimusKernel::state_hash`): the explanations of intents,
/// the goal evaluations they cite, and the decision journal. Saved and restored with the rest.
pub const UNHASHED: &[&str] = &["intent_basis", "journal", "goal_choices"];

/// Removes from a snapshot body what the state hash leaves out ([`UNHASHED`]), and from the body of the state a
/// prepared transaction goes back to, which a snapshot carries whole (`provisional_before`).
pub fn strip_unhashed(body: &mut Value) {
    if let Value::Map(m) = body {
        for key in UNHASHED {
            m.remove(*key);
        }
        if let Some(Value::Map(before)) = m.get_mut("provisional_before") {
            if let Some(inner) = before.get_mut("body") {
                strip_unhashed(inner);
            }
        }
    }
}

/// The snapshot schema this kernel writes (spec 17: "schema versions"). Schema 3 adds the decision journal (its head
/// and the events the bound keeps), the accepted result ledger (`decision_records`), the receipts of the belief and
/// goal puts (`put_receipts`) and the goal evaluations (`goal_choices`); a snapshot of schema 2 or before has none of
/// them and restores them empty, except that a kernel restored from one keeps the journal head it had and starts an
/// empty journal there, so no sequence is issued twice. Schema 2 carries what 1 did not: the
/// cohort ledgers, the collectives, the adaptation estimates and applied keys, the authority map, the profile
/// overrides, an intent's expected revisions and reservations, an activity's goal, commitment, intent and
/// reservation references and its interruption cause, the content block and the configuration hash. Every one of
/// them is optional in the body (a snapshot from before loads with it empty), and the transition count left the
/// hashed state.
pub const SCHEMA_VERSION: i64 = 3;

/// Brings a snapshot body from the version it was written at up to `SCHEMA_VERSION`, one step per version in
/// order (spec 17: "Support schema migration functions. Apply migrations in version order."). A step adds only
/// what its version writes, so a snapshot from before loads with that part empty.
fn migrate_snapshot(mut body: Value, ver: i64) -> Result<Value> {
    for v in ver..SCHEMA_VERSION {
        let Value::Map(m) = &mut body else { return Err(NexusError::new(ErrorCode::InvalidSchema, "a snapshot body is a map")) };
        match v {
            // Schema 0 wrote neither the applied outcomes nor the intent counter.
            0 => {
                m.insert("schema_version".into(), 1.into());
                m.entry("applied_outcomes".into()).or_insert_with(|| Value::List(vec![]));
                m.entry("next_intent_seq".into()).or_insert_with(|| 1.into());
            }
            // Schema 1 wrote none of what 2 adds; each of them is read as empty when absent, so there is nothing
            // to put in, and the version alone says which fields a kernel of that schema could have written.
            // Schema 1 also hashed the fidelity block's transition count, which is history and not state (spec 12.2
            // step 9 publishes each transition as an event): it is not carried.
            1 => {
                m.insert("schema_version".into(), 2.into());
                if let Some(Value::Map(fidelity)) = m.get_mut("state").and_then(|st| if let Value::Map(st) = st { st.get_mut("fidelity") } else { None }) {
                    fidelity.remove("transition_count");
                }
            }
            // Schema 2 wrote no decision journal: it is read as absent (`Restored::journal` is `None`).
            2 => {
                m.insert("schema_version".into(), 3.into());
            }
            other => unreachable!("no migration from schema {other}"),
        }
    }
    Ok(body)
}

/// A snapshot read in full and not yet applied: every part of the kernel's state that a restore replaces. All of
/// it is read before any of it is written (`read` touches nothing), so a damaged record, wherever it sits, is
/// refused with the kernel as it was.
struct Restored {
    tick: Tick,
    agents: Subjects<AgentRecord>,
    /// The retired agents of the snapshot, and only they: the tombstones of the state being replaced go with it.
    retired_ids: BTreeSet<String>,
    beliefs: Subjects<BeliefStore>,
    plans: crate::plan::Plans,
    activities: BTreeMap<String, ActivityInstance>,
    routines: BTreeMap<String, RoutineDef>,
    /// The leases as the snapshot writes them; `None` when it writes none (a snapshot from before they were saved).
    leases: Option<Vec<Lease>>,
    /// The cohort ledgers; `None` when the snapshot writes none (a snapshot from before them).
    cohorts: Option<BTreeMap<String, AggregateCohort>>,
    /// The collectives with their delegated scopes (A5).
    collectives: BTreeMap<String, CollectiveAgent>,
    /// The negotiation ledger (AN-07).
    negotiations: crate::agency::NegotiationLedger,
    /// What the kernel holds reserved, its capacities and its reservation counter (spec 17).
    reservations: (Rows<HeldReservation>, BTreeMap<String, usize>, BTreeMap<String, usize>, u64),
    /// The temporal constraints, per goal and per agent and goal (AN-06).
    temporal: (BTreeMap<String, crate::motivation::TemporalConstraint>, BTreeMap<(String, String), crate::motivation::TemporalConstraint>),
    /// The adaptation estimates and applied keys (A8); the rules are content and stay the kernel's own.
    adaptation: (BTreeMap<(String, String), i64>, BTreeSet<String>, Vec<(String, String, Tick, Vec<String>)>),
    /// The authority map (spec 17): scope -> owner.
    authority_map: BTreeMap<String, String>,
    /// `None` when the snapshot writes no overrides: the content's own stand (A6.1).
    profile_overrides: Option<BTreeMap<String, String>>,
    intents: IntentJournal,
    /// `None` when the snapshot writes no cursors (a snapshot from before they were saved).
    provider_cursors: Option<BTreeMap<String, u64>>,
    applied_outcomes: Rows<Option<String>>,
    outcome_consumed_resources: Rows<BTreeMap<String, i64>>,
    handed_over: Shared<BTreeSet<String>>,
    journal_closed: Rows<(Tick, String)>,
    provisional_tx: BTreeMap<String, Tick>,
    plan_input_revisions: Subjects<InputRevision>,
    failure_cooldowns: crate::journal::Retries<Tick>,
    action_retry_counts: crate::journal::Retries<u32>,
    goal_retry_state: crate::journal::Retries<(u32, Tick)>,
    intent_steps: Rows<String>,
    intent_basis: crate::choice::Explanations,
    intent_basis_order: VecDeque<nexus::Text>,
    next_intent_seq: u64,
    scheduled_events: BTreeMap<(Tick, i64, u64), ScheduledEvent>,
    cancelled_tokens: BTreeSet<u64>,
    next_sched_token: u64,
    next_activity_seq: u64,
    observation_queue: VecDeque<Shared<Obs>>,
    deferred_events: VecDeque<DeferredEvent>,
    deferred_observations: VecDeque<Shared<Obs>>,
    host_inbox: VecDeque<Observation>,
    host_offered_in_tx: Vec<Observation>,
    life: crate::life::ParsedLife,
    nexus_receipts: BTreeMap<String, (String, nexus::Receipt)>,
    observation_proposals: Vec<ActionIntent>,
    cancel_requests: BTreeMap<String, String>,
    /// The prepared transaction's id and the snapshot body of the state it goes back to on abort.
    provisional_before: Option<(String, Value)>,
    /// The decision journal's head and kept events; `None` when the snapshot has no journal (schema 2 or before).
    journal: Option<(u64, VecDeque<KernelEvent>)>,
    /// The accepted result ledger (A12).
    decision_records: Vec<DecisionRecord>,
    /// The receipts of the belief puts and the goal puts, each with the order the bound drops them in.
    belief_receipts: (Rows<nexus::Receipt>, VecDeque<nexus::Text>),
    goal_receipts: (Rows<nexus::Receipt>, VecDeque<nexus::Text>),
    /// What each actor's last goal evaluation weighed.
    goal_choices: Subjects<crate::choice::GoalChoices>,
}

impl Restored {
    /// Reads a snapshot body at `SCHEMA_VERSION`. Touches nothing until it has read all of it.
    fn read(body: &Value, labels: &nexus::Labels, types: &std::sync::Arc<crate::beliefs::FactTypes>) -> Result<Self> {
        let st = req(body, "state")?;
        let tick = req_int(st, "tick")?;
        // Additions to schema 1; a snapshot without them restores them empty.
        let journal_closed = Rows::from_pairs(list_of(body, "journal_closed")
            .iter()
            .filter_map(|c| Some((c.get("intent")?.as_str()?.to_string(), (c.get("tick")?.as_int()?, c.get("outcome")?.as_str()?.to_string())))));
        let provisional_tx = body.get("provisional_tx").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, v)| v.as_int().map(|t| (k.into(), t))).collect()).unwrap_or_default();
        let mut plan_input_revisions = Subjects::new(labels.clone());
        if let Some(pir) = body.get("plan_input_revisions") {
            let map = pir.as_map().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "plan_input_revisions must be a map"))?;
            for (agent, rev_v) in map {
                let rev = rev_v
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("plan_input_revisions[{agent}] must be non-empty text")))?;
                plan_input_revisions.insert(agent.to_string(), InputRevision::from(rev.to_string()));
            }
        }
        let mut action_retry_counts = crate::journal::Retries::new(labels.clone());
        if let Some(arc) = body.get("action_retry_counts") {
            let list = arc.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "action_retry_counts must be a list"))?;
            for entry in list {
                let agent = req_str(entry, "agent")?;
                let step = req_str(entry, "step")?;
                let count = u32::try_from(req_int(entry, "count")?)
                    .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "action_retry_counts.count must be non-negative"))?;
                action_retry_counts.insert((agent, step), count);
            }
        }
        let mut goal_retry_state = crate::journal::Retries::new(labels.clone());
        if let Some(grs) = body.get("goal_retry_state") {
            let list = grs.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "goal_retry_state must be a list"))?;
            for entry in list {
                let agent = req_str(entry, "agent")?;
                let goal = req_str(entry, "goal")?;
                let attempts = u32::try_from(req_int(entry, "attempts")?)
                    .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "goal_retry_state.attempts must be non-negative"))?;
                let until = req_int(entry, "until")?;
                goal_retry_state.insert((agent, goal), (attempts, until));
            }
        }
        let mut failure_cooldowns = crate::journal::Retries::new(labels.clone());
        for (key, until) in list_of(body, "failure_cooldowns")
            .iter()
            .filter_map(|c| Some(((c.get("agent")?.as_str()?.to_string(), c.get("step")?.as_str()?.to_string()), c.get("until")?.as_int()?)))
        { failure_cooldowns.insert(key, until); }
        let intent_steps = Rows::from_pairs(body.get("intent_steps").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.into(), s.to_string()))).collect::<Vec<_>>()).unwrap_or_default());
        let mut intent_basis = crate::choice::Explanations::new();
        let mut intent_basis_order = VecDeque::new();
        for b in list_of(body, "intent_basis") {
            if let (Some(id), Some(basis)) = (b.get("intent").and_then(Value::as_str), b.get("basis")) {
                intent_basis.insert(id.to_string(), crate::choice::Basis::read(basis.clone()));
                intent_basis_order.push_back(nexus::Text::from(id));
            }
        }
        let mut next_intent_seq = req_int(body, "next_intent_seq")? as u64;
        // What the update cycle had pending (spec 17; V-015): the queue, the observations perceived and not yet
        // delivered, the carried work, and the counters. A snapshot from before holds none.
        let mut scheduled_events = BTreeMap::new();
        for ev in list_of(body, "scheduled_events") {
            let token = ev.get("token").and_then(Value::as_int).unwrap_or(0) as u64;
            let due_tick = ev.get("due_tick").and_then(Value::as_int).unwrap_or(0) as Tick;
            let priority = ev.get("priority").and_then(Value::as_int).unwrap_or(0);
            let event = ScheduledEvent {
                token,
                due_tick,
                priority,
                kind: ev.get("kind").and_then(Value::as_str).unwrap_or_default().to_string(),
                target: ev.get("target").and_then(Value::as_str).unwrap_or_default().to_string(),
                cancelled: ev.get("cancelled").and_then(Value::as_bool).unwrap_or(false),
            };
            scheduled_events.insert((due_tick, priority, token), event);
        }
        let cancelled_tokens: BTreeSet<u64> = list_of(body, "cancelled_tokens").iter().filter_map(|t| t.as_int().map(|t| t as u64)).collect();
        // The counter is never below a token the queue still holds, whatever a damaged snapshot says (a token is never reused).
        let next_sched_token = body
            .get("next_sched_token")
            .and_then(Value::as_int)
            .map(|t| t as u64)
            .unwrap_or(1)
            .max(scheduled_events.keys().map(|(_, _, t)| t.saturating_add(1)).max().unwrap_or(1));

        // A queued observation is kept in labels: its names are named here, as they would be on its way in.
        let naming = BeliefStore::in_space(labels.clone(), types.clone(), 1);
        let queued = |key: &str| -> VecDeque<Shared<Obs>> { list_of(body, key).iter().filter_map(Observation::from_value).map(|o| Shared::new(naming.obs_of(&o))).collect() };
        let observation_queue = queued("observation_queue");
        let sources = list_of(body, "deferred_sources");
        let mut deferred_events = VecDeque::new();
        for (i, e) in list_of(body, "deferred_events").iter().enumerate() {
            if let Ok(ev) = nexus::Event::from_value(e) {
                deferred_events.push_back(DeferredEvent { source: sources.get(i).and_then(Value::as_str).map(str::to_string), event: ev.into() });
            }
        }
        let deferred_observations = queued("deferred_observations");
        let host_inbox: VecDeque<Observation> = list_of(body, "host_inbox").iter().filter_map(Observation::from_value).collect();
        let host_offered_in_tx: Vec<Observation> = body.get("provisional_before").map(|p| list_of(p, "offered").iter().filter_map(Observation::from_value).collect()).unwrap_or_default();
        let mut applied_outcomes: Rows<Option<String>> = Rows::from_pairs(list_of(body, "applied_outcomes")
            .iter()
            .filter_map(|x| x.as_str().map(|s| (s.to_string(), None))));
        if let Some(hashes) = body.get("applied_outcome_hashes") {
            let map = hashes
                .as_map()
                .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "applied_outcome_hashes must be a map"))?;
            for (id, hv) in map {
                let hash = hv
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("applied_outcome_hashes[{id}] must be non-empty text")))?;
                let slot = applied_outcomes.get_mut(id.as_str()).ok_or_else(|| {
                    NexusError::new(ErrorCode::InvalidSchema, format!("applied_outcome_hashes names unknown applied outcome {id}"))
                })?;
                *slot = Some(hash.to_string());
            }
        }
        let mut outcome_consumed_resources = Rows::new();
        if let Some(cr_map) = body.get("outcome_consumed_resources") {
            let map = cr_map
                .as_map()
                .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "outcome_consumed_resources must be a map"))?;
            for (intent_id, res_v) in map {
                outcome_consumed_resources.insert(intent_id.to_string(), crate::types::parse_consumed_resources(res_v)?);
            }
        }
        let provider_cursors = st
            .get("provider_cursors")
            .and_then(Value::as_map)
            .map(|cursors| cursors.iter().filter_map(|(k, v)| v.as_int().map(|n| (k.into(), n as u64))).collect());
        let life = AnimusKernel::parse_life(body.get("life").unwrap_or(&Value::Null));
        // Schema 2: the authority map and the profile overrides, kept beside the hashed state.
        let authority_map: BTreeMap<String, String> = body.get("authority_map").and_then(Value::as_map).map(|m| m.iter().filter_map(|(s, o)| o.as_str().map(|o| (s.into(), o.to_string()))).collect()).unwrap_or_default();
        let profile_overrides = body.get("profile_overrides").and_then(Value::as_map).map(|m| m.iter().filter_map(|(a, p)| p.as_str().map(|p| (a.into(), p.to_string()))).collect());
        let mut agents = Subjects::new(labels.clone());
        let mut retired_ids = BTreeSet::new();
        if let Some(agents_map) = st.get("agents").and_then(Value::as_map) {
            for (id, av) in agents_map {
                let arch = av.get("archetype").and_then(Value::as_str).unwrap_or("default");
                let mut a = AgentRecord::new(id, arch);
                a.world_entity = av.get("world_entity").map(nexus::RecordRef::from_value).transpose()?;
                a.location = av.get("location").and_then(Value::as_str).map(str::to_string);
                a.current_goal = av.get("current_goal").and_then(Value::as_str).map(str::to_string);
                a.failed_goal = av.get("failed_goal").and_then(Value::as_str).map(str::to_string);
                a.next_decision_tick = av.get("next_decision_tick").and_then(Value::as_int).unwrap_or(0);
                if let Some(f) = av.get("fidelity").and_then(Value::as_str).and_then(FidelityProfile::parse) {
                    a.fidelity = f;
                }
                if let Some(nm) = av.get("needs").and_then(Value::as_map) {
                    for (nk, nv) in nm {
                        if let Some(i) = nv.as_int() {
                            a.needs.insert(nk.to_string(), i);
                        }
                    }
                }
                let names = |k: &str| -> BTreeSet<String> { av.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default() };
                a.capabilities = names("capabilities");
                a.memberships = names("memberships");
                // A snapshot from before the host could grant policies grants none.
                a.observer_policies = names("observer_policies");
                // A snapshot from before ended goals were kept holds none.
                a.ended_goals = names("ended_goals");
                a.preferences = av.get("preferences").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, x)| x.as_int().map(|i| (k.into(), i))).collect()).unwrap_or_default();
                a.lifecycle = match av.get("lifecycle").and_then(Value::as_str) {
                    Some("suspended") => AgentLifecycle::Suspended,
                    Some("migrating") => AgentLifecycle::Migrating,
                    Some("retired") => AgentLifecycle::Retired,
                    _ => AgentLifecycle::Active,
                };
                if a.lifecycle == AgentLifecycle::Retired {
                    retired_ids.insert(id.to_string());
                }
                a.goal_since_tick = av.get("goal_since_tick").and_then(Value::as_int).unwrap_or(0);
                a.fidelity_since_tick = av.get("fidelity_since_tick").and_then(Value::as_int).unwrap_or(0);
                a.fidelity_pinned = av.get("fidelity_pinned").and_then(Value::as_bool).unwrap_or(false);
                agents.insert(id.to_string(), a);
            }
        }
        let mut beliefs: Subjects<BeliefStore> = st
            .get("beliefs")
            .and_then(Value::as_map)
            .map(|m| Subjects::from_pairs(labels.clone(), m.iter().map(|(id, bv)| (id.to_string(), BeliefStore::from_value_in(bv, labels.clone(), types.clone())))))
            .unwrap_or_else(|| Subjects::new(labels.clone()));
        // Goals were set aside on what these actors believed, and they believe it still.
        for ((agent, _), (attempts, _)) in goal_retry_state.iter() {
            if *attempts == 0 {
                if let Some(store) = beliefs.get_mut(agent) {
                    store.settle();
                }
            }
        }
        let mut plans = crate::plan::Plans::new(labels.clone());
        for (id, pv) in st.get("plans").and_then(Value::as_map).into_iter().flat_map(|m| m.iter()) {
            if let Some(plan) = ActivePlan::from_value(pv) {
                plans.insert(id.to_string(), plan);
            }
        }
        let activities: BTreeMap<String, ActivityInstance> = st
            .get("activities")
            .and_then(Value::as_map)
            .map(|m| m.iter().filter_map(|(id, av)| Some((id.into(), ActivityInstance::from_value(av)?))).collect())
            .unwrap_or_default();
        // Activity ids are never reused (spec 7.2): the counter is not below the number of any `activity.N` the
        // snapshot holds, whatever a damaged snapshot says.
        let highest = activities
            .keys()
            .filter_map(|id| id.strip_prefix("activity.").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0);
        let next_activity_seq = body
            .get("next_activity_seq")
            .and_then(Value::as_int)
            .map(|t| t.max(1) as u64)
            .unwrap_or(1)
            .max(highest.saturating_add(1));
        let routines: BTreeMap<String, RoutineDef> = st
            .get("routines")
            .and_then(Value::as_map)
            .map(|m| m.iter().filter_map(|(id, rv)| Some((id.into(), RoutineDef::from_value(rv)?))).collect())
            .unwrap_or_default();
        // Each lease as the snapshot writes it: {agent_id, executor_id, epoch, active} (spec 17), the agent the
        // lease's scope and the executor its holder. Nothing is checked against the live state: a restore
        // reconciles at the owner (NEXUS §18).
        let leases = st.get("fidelity").and_then(|f| f.get("leases")).and_then(Value::as_list).map(|leases| {
            leases
                .iter()
                .filter_map(|lv| {
                    let epoch = lv.get("epoch").and_then(Value::as_int)?;
                    Some(Lease {
                        scope: lv.get("agent_id").and_then(Value::as_str)?.to_string(),
                        holder: lv.get("executor_id").and_then(Value::as_str)?.to_string(),
                        epoch: epoch as u64,
                        active: lv.get("active").and_then(Value::as_bool).unwrap_or(true),
                    })
                })
                .collect()
        });
        // The cohort ledgers, as the snapshot writes them under the fidelity block (schema 2; absent before).
        let cohorts: Option<BTreeMap<String, AggregateCohort>> = st
            .get("fidelity")
            .and_then(|f| f.get("cohorts"))
            .and_then(Value::as_map)
            .map(|m| m.iter().filter_map(|(id, cv)| Some((id.into(), AggregateCohort::from_value(cv)?))).collect());
        // A ledger that cannot give its members back as its policy says does not load (addendum A10; AN-10.T4):
        // an exact cohort without what it retained would otherwise expand to nothing.
        for cohort in cohorts.iter().flat_map(|c| c.values()) {
            cohort.check().map_err(|why| NexusError::new(ErrorCode::InvalidSchema, why))?;
        }
        let collectives: BTreeMap<String, CollectiveAgent> = st
            .get("collectives")
            .and_then(Value::as_map)
            .map(|m| m.iter().filter_map(|(id, cv)| Some((id.into(), CollectiveAgent::from_value(cv)?))).collect())
            .unwrap_or_default();
        let negotiations = st
            .get("negotiations")
            .map(crate::agency::NegotiationLedger::from_value)
            .unwrap_or_default();
        let reserved = st.get("reservations").unwrap_or(&Value::Null);
        let held: Rows<HeldReservation> = Rows::from_pairs(reserved.get("held").and_then(Value::as_list).unwrap_or(&[]).iter().filter_map(HeldReservation::from_value).map(|h| (h.reservation.reservation_id.clone(), h)));
        let capacities = |key: &str| -> BTreeMap<String, usize> {
            reserved.get(key).and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, n)| n.as_int().map(|n| (k.into(), n.max(0) as usize))).collect()).unwrap_or_default()
        };
        // Reservation ids are never reused (spec 7.2): the counter is past every id the snapshot holds.
        let highest = held.keys().filter_map(|id| id.rsplit_once("res.").and_then(|(_, n)| n.parse::<u64>().ok())).max();
        let saved_seq = reserved.get("next_seq").and_then(Value::as_int).unwrap_or(1).max(1) as u64;
        let reservations = (held, capacities("resource_capacities"), capacities("scope_capacities"), highest.map_or(saved_seq, |h| saved_seq.max(h.saturating_add(1))));
        let timed = st.get("temporal").unwrap_or(&Value::Null);
        let temporal = (
            timed.get("goals").and_then(Value::as_map).map(|m| m.iter().filter_map(|(g, c)| Some((g.into(), crate::motivation::TemporalConstraint::from_value(c)?))).collect()).unwrap_or_default(),
            timed
                .get("agents")
                .and_then(Value::as_list)
                .unwrap_or(&[])
                .iter()
                .filter_map(|e| Some(((e.get("agent")?.as_str()?.to_string(), e.get("goal")?.as_str()?.to_string()), crate::motivation::TemporalConstraint::from_value(e.get("constraint")?)?)))
                .collect(),
        );
        let mut estimates: BTreeMap<(String, String), i64> = BTreeMap::new();
        let mut applied_keys: BTreeSet<String> = BTreeSet::new();
        let mut taught: Vec<(String, String, Tick, Vec<String>)> = Vec::new();
        for t in st.get("taught").and_then(Value::as_list).unwrap_or(&[]) {
            let until = t.get("until").and_then(Value::as_int).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "taught has no until"))?;
            let actors = t.get("actors").and_then(Value::as_list).unwrap_or(&[]).iter().filter_map(|a| a.as_str().map(str::to_string)).collect();
            taught.push((req_str(t, "event")?, req_str(t, "rule")?, until, actors));
        }
        if let Some(ad) = st.get("adaptation") {
            for e in ad.get("estimates").and_then(Value::as_list).unwrap_or(&[]) {
                if let (Some(s), Some(f), Some(v)) = (e.get("subject").and_then(Value::as_str), e.get("field").and_then(Value::as_str), e.get("estimate").and_then(Value::as_int)) {
                    estimates.insert((s.to_string(), f.to_string()), v);
                }
            }
            applied_keys = ad.get("applied_keys").and_then(Value::as_list).map(|l| l.iter().filter_map(|k| k.as_str().map(str::to_string)).collect()).unwrap_or_default();
        }
        let mut observation_proposals = Vec::new();
        for iv in list_of(body, "observation_proposals") {
            let id = req_str(iv, "intent_id")?;
            observation_proposals.push(intent_from_value(&id, iv)?);
        }
        let mut cancel_requests = BTreeMap::new();
        for cv in list_of(body, "cancel_requests") {
            cancel_requests.insert(req_str(cv, "intent_id")?, req_str(cv, "reason")?);
        }
        let provisional_before = match body.get("provisional_before") {
            None => None,
            Some(p) => Some((req_str(p, "tx")?, req(p, "body")?.clone())),
        };
        let mut intents = IntentJournal::in_space(labels.clone());
        if let Some(intents_map) = st.get("intents").and_then(Value::as_map) {
            for (id, iv) in intents_map {
                intents.insert(id.to_string(), intent_from_value(id, iv)?);
            }
        }
        // Intent ids are never reused (spec 7.2): the counter is not below the number of any `intent.N` the snapshot
        // holds, whatever a damaged snapshot says.
        let highest = intents.keys().filter_map(|id| id.strip_prefix("intent.").and_then(|n| n.parse::<u64>().ok())).max().unwrap_or(0);
        next_intent_seq = next_intent_seq.max(highest.saturating_add(1));
        // The open intents a hand-over moved: each names an intent the snapshot holds, or the snapshot is refused.
        let mut handed_over: BTreeSet<String> = BTreeSet::new();
        for x in list_of(body, "handed_over") {
            match x.as_str().filter(|id| intents.contains_key(*id)) {
                Some(id) => handed_over.insert(id.to_string()),
                None => return Err(NexusError::new(ErrorCode::InvalidSchema, format!("handed_over names no intent the snapshot holds: {}", json::encode(&x)))),
            };
        }
        // What the kernel answered through the contract (NEXUS §9): a replayed operation id is answered from its
        // receipt and nothing is dispatched twice. A snapshot from before kept none.
        let mut nexus_receipts = BTreeMap::new();
        for (id, rv) in body.get("nexus_receipts").and_then(Value::as_map).into_iter().flatten() {
            let hash = req_str(rv, "payload_hash")?.to_string();
            let receipt = rv.get("receipt").map(nexus::Receipt::from_value).transpose()?.ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("receipt {id} has none")))?;
            nexus_receipts.insert(id.to_string(), (hash, receipt));
        }
        let journal = match body.get("journal") {
            None => None,
            Some(j) => {
                let head = u64::try_from(req_int(j, "head")?).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "the decision journal's head is a whole number"))?;
                let events = j.get("events").and_then(Value::as_list).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "the decision journal lists its events"))?;
                if events.len() as u64 > head {
                    return Err(NexusError::new(ErrorCode::InvalidSchema, format!("the decision journal keeps {} events under head {head}", events.len())));
                }
                let parsed: VecDeque<KernelEvent> = events.iter().map(KernelEvent::from_value).collect::<Result<VecDeque<_>>>()?;
                // Reject cyclic or forward causal references within this decision journal (NEXUS §10; NX-R01.T3).
                let first_kept = head - parsed.len() as u64;
                for (i, ev) in parsed.iter().enumerate() {
                    let seq = first_kept + i as u64 + 1;
                    for cause in &ev.cause_event_ids {
                        if let Some(n) = cause.strip_prefix("animus:ev:").and_then(|s| s.parse::<u64>().ok()) {
                            if n >= seq {
                                return Err(NexusError::new(
                                    ErrorCode::InvalidSchema,
                                    format!("decision journal event animus:ev:{seq} has cyclic or forward cause {cause}"),
                                ));
                            }
                        }
                    }
                }
                Some((head, parsed))
            }
        };
        let decision_records = list_of(body, "decision_records").iter().map(DecisionRecord::from_value).collect::<Result<Vec<_>>>()?;
        let puts = body.get("put_receipts");
        let belief_receipts = receipts_from(puts.and_then(|p| p.get("beliefs")))?;
        let goal_receipts = receipts_from(puts.and_then(|p| p.get("goals")))?;
        let mut goal_choices = Subjects::new(labels.clone());
        for (agent, choices) in body.get("goal_choices").and_then(Value::as_map).into_iter().flatten() {
            let list = choices.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("{agent}'s goal choices are a list")))?;
            goal_choices.insert(agent.to_string(), crate::choice::GoalChoices::Read(Shared::new(list.iter().map(UtilityBreakdown::from_value).collect::<Result<Vec<_>>>()?)));
        }
        Ok(Restored {
            decision_records,
            belief_receipts,
            goal_receipts,
            goal_choices,
            journal,
            tick,
            agents,
            retired_ids,
            beliefs,
            plans,
            activities,
            routines,
            leases,
            cohorts,
            collectives,
            negotiations,
            reservations,
            temporal,
            adaptation: (estimates, applied_keys, taught),
            authority_map,
            profile_overrides,
            intents,
            provider_cursors,
            applied_outcomes,
            outcome_consumed_resources,
            handed_over: handed_over.into(),
            journal_closed,
            provisional_tx,
            plan_input_revisions,
            failure_cooldowns,
            action_retry_counts,
            goal_retry_state,
            intent_steps,
            intent_basis,
            intent_basis_order,
            next_intent_seq,
            scheduled_events,
            cancelled_tokens,
            next_sched_token,
            next_activity_seq,
            observation_queue,
            deferred_events,
            deferred_observations,
            host_inbox,
            host_offered_in_tx,
            life,
            nexus_receipts,
            observation_proposals,
            cancel_requests,
            provisional_before,
        })
    }

    /// Replaces the kernel's state with what was read. What belonged to the state being replaced goes with it.
    fn apply(self, k: &mut AnimusKernel) {
        let Restored {
            tick,
            agents,
            retired_ids,
            beliefs,
            plans,
            activities,
            routines,
            leases,
            cohorts,
            collectives,
            negotiations,
            reservations,
            temporal,
            adaptation,
            authority_map,
            profile_overrides,
            intents,
            provider_cursors,
            applied_outcomes,
            outcome_consumed_resources,
            handed_over,
            journal_closed,
            provisional_tx,
            plan_input_revisions,
            failure_cooldowns,
            action_retry_counts,
            goal_retry_state,
            intent_steps,
            intent_basis,
            intent_basis_order,
            next_intent_seq,
            scheduled_events,
            cancelled_tokens,
            next_sched_token,
            next_activity_seq,
            observation_queue,
            deferred_events,
            deferred_observations,
            host_inbox,
            host_offered_in_tx,
            life,
            nexus_receipts,
            observation_proposals,
            cancel_requests,
            provisional_before,
            journal,
            decision_records,
            belief_receipts,
            goal_receipts,
            goal_choices,
        } = self;
        k.decision_records = decision_records;
        k.goal_choices = goal_choices;
        k.tick = tick;
        k.decision_work_spent = 0;
        // The decision journal goes on from the saved head (NEXUS §10). A snapshot without one leaves the head where this
        // kernel had it and the journal empty from there: a sequence is never issued twice.
        match journal {
            Some((head, events)) => {
                k.journal_seq = head;
                k.event_log = events.into_iter().collect();
            }
            None => k.event_log.clear(),
        }
        // Observations queued before the restore belonged to the state being replaced; kept, they would be
        // delivered a second time on top of the restored memory.
        k.observation_queue = observation_queue;
        k.deferred_events = deferred_events;
        k.deferred_observations = deferred_observations;
        k.host_inbox = host_inbox;
        k.host_offered_in_tx = host_offered_in_tx;
        // What the world answered to the kernel's belief and goal puts: a put already answered is not made again.
        (k.belief_receipts, k.belief_receipt_order) = belief_receipts;
        (k.goal_receipts, k.goal_receipt_order) = goal_receipts;
        // A transaction the kernel was in belongs to the state being replaced; the snapshot carries the one to restore.
        k.provisional_backup = provisional_before.map(|(tx, body)| (tx, Backup::Snapshot(body)));
        k.provisional_tx = provisional_tx;
        k.observation_proposals = observation_proposals;
        k.cancel_requests = cancel_requests;
        k.plan_input_revisions = plan_input_revisions;
        k.failure_cooldowns = failure_cooldowns;
        k.action_retry_counts = action_retry_counts;
        k.goal_retry_state = goal_retry_state;
        k.intent_steps = intent_steps;
        k.intent_basis = intent_basis;
        k.intent_basis_order = intent_basis_order;
        k.next_intent_seq = next_intent_seq;
        k.scheduled_events = scheduled_events;
        k.cancelled_tokens = cancelled_tokens;
        k.next_sched_token = next_sched_token;
        k.next_activity_seq = next_activity_seq;
        k.applied_outcomes = applied_outcomes;
        k.outcome_consumed_resources = outcome_consumed_resources;
        k.handed_over = handed_over;
        k.journal_closed = journal_closed;
        if let Some(cursors) = provider_cursors {
            k.provider_cursors = cursors;
        }
        k.apply_life(life);
        k.agents = agents;
        k.retired_ids = retired_ids;
        k.beliefs = beliefs;
        k.plans = plans;
        k.activities = activities;
        k.routines = routines;
        // What the snapshot does not hold, the restored kernel does not hold either: the leases and cohort ledgers of
        // the state being replaced go with it.
        k.fidelity.leases.restore(leases.unwrap_or_default());
        k.fidelity.cohorts = cohorts.unwrap_or_default().into();
        k.collectives = collectives;
        k.negotiations = negotiations;
        (k.active_reservations, k.resource_capacities, k.scope_capacities, k.next_reservation_seq) = reservations;
        (k.goal_temporal_constraints, k.agent_goal_temporal_constraints) = temporal;
        k.adaptation.estimates = adaptation.0;
        k.adaptation.applied_keys = adaptation.1;
        k.adaptation.taught.clear();
        for (event, rule, until, actors) in adaptation.2 {
            let mut actors: Vec<_> = actors.iter().map(|a| k.labels.intern(a)).collect();
            actors.sort_unstable();
            k.adaptation.remember(&event, &rule, crate::agency::Taught { until, actors });
        }
        k.authority_map = authority_map;
        if let Some(overrides) = profile_overrides {
            k.profile_overrides = overrides;
        }
        k.intents = intents;
        k.nexus_receipts = nexus_receipts;
    }
}

impl AnimusKernel {
    /// Whether `observer` is authorised to inspect private agency state belonging to `subject_id` (NEXUS §8, I-06;
    /// ANIMUS A12: separate privileged diagnostics from agent-visible information; BA-CAR-002 NX-R01.T1). An
    /// unrestricted observer may read every subject; a scoped observer may read only itself, subjects it explicitly
    /// reads for (`observer.subjects`), or subjects whose `belief:<id>` policy it holds.
    fn observer_may_see_subject(&self, observer: &nexus::Observer, subject_id: &str) -> bool {
        if observer.unrestricted {
            return true;
        }
        let entity_id = self.agents.get(subject_id).map(AgentRecord::entity_id);
        let matches = |name: &str| {
            observer.id == name
                || observer.subjects.contains(name)
                || observer.may_read(&format!("belief:{name}"))
        };
        matches(subject_id) || entity_id.as_deref().is_some_and(matches)
    }

    /// Visibility policy for a decision-journal event (NEXUS §8, §10, I-06, I-16; BA-CAR-002 NX-R01.T1). System and
    /// lifecycle creation events are `"public"`; an agent's or collective's internal decision events are scoped to
    /// `belief:<entity>` so unauthorised observers do not read another actor's private decision traces.
    fn journal_event_visibility(&self, e: &KernelEvent) -> String {
        if matches!(
            e.event_type.as_str(),
            crate::vocabulary::message::AGENT_CREATED
                | event::AGENT_RETIRED
                | event::PROVIDER_RESYNCHRONIZED
                | event::OBSERVATION_BACKLOG
                | event::TRANSACTION_DISCARDED
                | event::DECISION_RECORD_DROPPED
        ) {
            return nexus::provider::PUBLIC_POLICY.into();
        }
        if let Some(a) = self.agents.get(&e.entity) {
            return format!("belief:{}", a.entity_id());
        }
        if self.collectives.contains_key(&e.entity) {
            return format!("belief:{}", e.entity);
        }
        nexus::provider::PUBLIC_POLICY.into()
    }

    /// Strictly observer-scoped projection of kernel state for a non-unrestricted observer (NEXUS §8, I-06;
    /// BA-CAR-002 NX-R01.T1): returns only the subjects `observer` is authorised to view, omitting all other subjects'
    /// records, beliefs, plans, activities, routines, intents, and global diagnostic state. Returns `NotAuthorised`
    /// when the observer is authorised for no subject in this kernel.
    fn scoped_state(&self, observer: &nexus::Observer) -> Result<Value> {
        let agents: BTreeMap<nexus::Text, Value> = self
            .agents
            .iter()
            .filter(|(id, _)| self.observer_may_see_subject(observer, id))
            .map(|(id, _)| (id.into(), self.settled_agent(id).expect("the iterated actor is held").to_value()))
            .collect();
        let collectives: BTreeSet<&str> = self
            .collectives
            .keys()
            .map(String::as_str)
            .filter(|id| self.observer_may_see_subject(observer, id))
            .collect();
        if agents.is_empty() && collectives.is_empty() {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("observer {} is not authorised for kernel state", observer.id),
            ));
        }
        let sees = |id: &str| agents.contains_key(id) || collectives.contains(id);
        let beliefs: BTreeMap<nexus::Text, Value> = self
            .beliefs
            .iter()
            .filter(|(id, _)| sees(id))
            .map(|(id, b)| (id.into(), b.to_value()))
            .collect();
        let plans: BTreeMap<nexus::Text, Value> = self
            .plans
            .iter()
            .filter(|(id, _)| sees(id))
            .map(|(id, p)| (id.into(), p.to_value()))
            .collect();
        let activities: BTreeMap<nexus::Text, Value> = self
            .activities
            .iter()
            .filter(|(_, a)| sees(&a.subject_id))
            .map(|(id, a)| (id.into(), a.to_value()))
            .collect();
        let routines: BTreeMap<nexus::Text, Value> = self
            .routines
            .iter()
            .filter(|(_, r)| sees(&r.subject_id))
            .map(|(id, r)| (id.into(), r.to_value()))
            .collect();
        let intents: BTreeMap<nexus::Text, Value> = self
            .intents
            .iter()
            .filter(|(_, i)| sees(&i.agent_id))
            .map(|(id, i)| (id.into(), i.to_value()))
            .collect();
        Ok(Value::map([
            ("instance_id", self.cfg.instance_id.as_str().into()),
            ("tick", self.tick.into()),
            ("agents", Value::Map(agents.into())),
            ("beliefs", Value::Map(beliefs.into())),
            ("plans", Value::Map(plans.into())),
            ("activities", Value::Map(activities.into())),
            ("routines", Value::Map(routines.into())),
            ("intents", Value::Map(intents.into())),
        ]))
    }
}

impl nexus::Provider for AnimusKernel {
    fn join_wire(&mut self, wire: &nexus::Wire) {
        self.join(wire);
    }

    fn describe(&self) -> nexus::ServiceDescriptor {
        let id = format!("animus:{}", self.cfg.instance_id);
        let mut d = nexus::ServiceDescriptor::new(&id, "animus", env!("CARGO_PKG_VERSION"));
        // Shared family names (NEXUS §7): what the kernel owns, whoever else is present.
        d.authority_scopes = [nexus::ownership::family::MOTIVATION, nexus::ownership::family::WORKING_MEMORY, nexus::ownership::family::PLANS, nexus::ownership::family::ACTIVITIES]
            .iter()
            .map(|s| s.to_string())
            .collect();
        d.capabilities = [
            nexus::cap::STATE_QUERY,
            nexus::cap::HISTORY_READ,
            nexus::cap::ACTION_SUBMIT,
            nexus::cap::ACTION_STATUS,
            nexus::cap::ACTION_CANCEL,
            nexus::cap::CHECKPOINT_EXPORT,
            nexus::cap::CHECKPOINT_RESTORE,
            nexus::cap::EXECUTION_CHECKPOINT,
            nexus::cap::EXECUTION_FENCING,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        d
    }

    fn get_frontier(&self, _scope: &str) -> Result<nexus::Frontier> {
        Ok(nexus::Frontier {
            revision: nexus::Revision(format!("r{}", self.tick)),
            cursor: self.journal_seq,
            tick: self.tick,
        })
    }

    fn query_at(&self, frontier: Option<&nexus::Frontier>, query: &Value, observer: &nexus::Observer) -> Result<nexus::provider::ProjectionPage> {
        let f = self.get_frontier("animus")?;
        if let Some(req_f) = frontier {
            if *req_f != f {
                return Err(NexusError::new(ErrorCode::StaleCursor, "historical frontier unavailable"));
            }
        }
        let kind = query.get("kind").and_then(Value::as_str).unwrap_or("agents");
        let items = if observer.unrestricted {
            match kind {
                "agents" => self
                    .agents
                    .iter()
                    .map(|(id, _)| self.settled_agent(id).expect("the iterated actor is held").to_value())
                    .collect(),
                "activities" => self.activities.values().map(ActivityInstance::to_value).collect(),
                _ => vec![self.canonical_state()],
            }
        } else {
            match kind {
                "agents" => self
                    .agents
                    .iter()
                    .filter(|(_, a)| self.observer_may_see_subject(observer, &a.agent_id))
                    .map(|(id, _)| self.settled_agent(id).expect("the iterated actor is held").to_value())
                    .collect(),
                "activities" => self
                    .activities
                    .values()
                    .filter(|a| self.observer_may_see_subject(observer, &a.subject_id))
                    .map(ActivityInstance::to_value)
                    .collect(),
                _ => vec![self.scoped_state(observer)?],
            }
        };
        Ok(nexus::provider::ProjectionPage { frontier: f, items })
    }

    /// The kernel's decision journal (NEXUS §10: what its actors chose and why), read through the contract (NEXUS §8).
    fn read_events(&self, scope: &str, after: nexus::Cursor, through: Option<nexus::Cursor>, filter: &nexus::EventFilter, observer: &nexus::Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        if scope != nexus::journal::DECISION {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("the kernel keeps the {} journal, not {scope}", nexus::journal::DECISION)));
        }
        let head = self.journal_seq;
        let through = through.unwrap_or(head);
        if after > head || through > head {
            return Err(NexusError::new(ErrorCode::StaleCursor, format!("cursor beyond the journal head {head}")));
        }
        // The oldest entry the bound still holds: a cursor behind it is a retention gap (`HISTORY_GAP`, NEXUS §10,
        // §20; BA-CAR-002 NX-R01.T1), never answered with later entries under those numbers.
        let first_kept = head - self.event_log.len() as u64;
        if after < first_kept {
            return Err(NexusError::new(ErrorCode::HistoryGap, format!("cursor {after} is before the oldest entry the journal keeps ({first_kept})")));
        }
        let end = through.min(after.saturating_add(limit as u64));
        let slice: Vec<_> = self.event_log.iter().skip((after - first_kept) as usize).take((end - after) as usize).collect();
        let next_cursor = end;
        let source = format!("animus:{}", self.cfg.instance_id);
        let events = slice
            .into_iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let visibility = self.journal_event_visibility(e);
                let visible = observer.may_read(&visibility)
                    || (visibility != nexus::provider::PUBLIC_POLICY && self.observer_may_see_subject(observer, &e.entity));
                if !visible {
                    return None;
                }
                let ev = nexus::Event {
                    event_id: format!("animus:ev:{}", after + i as u64 + 1),
                    source: source.clone(),
                    sequence: after + i as u64 + 1,
                    tick: e.tick,
                    event_type: e.event_type.clone(),
                    actor_id: Some(e.entity.clone()),
                    subject_ids: vec![e.entity.clone()],
                    payload: {
                        // The reason, and for a decision's event the provider that answered and the work it spent (addendum A12).
                        let mut payload: BTreeMap<nexus::Text, Value> = Some(("reason".into(), e.reason_code.as_str().into())).into_iter().collect();
                        if let Some(provider) = &e.provider {
                            payload.insert("provider".into(), provider.as_str().into());
                        }
                        if let Some(work) = e.work {
                            payload.insert("work".into(), (work as i64).into());
                        }
                        if e.detail != Value::Null {
                            payload.insert("detail".into(), e.detail.clone());
                        }
                        Value::Map(payload.into())
                    },
                    cause_event_ids: e.cause_event_ids.clone(),
                    correlation_id: Some(e.correlation_id.clone()),
                    visibility,
                    schema_version: 1,
                };
                filter.matches(&ev).then(|| ev.into())
            })
            .collect();
        Ok(nexus::provider::EventPage { events, next_cursor, frontier: self.get_frontier("animus")? })
    }

    fn submit(&mut self, intent: &nexus::Intent) -> Result<nexus::Receipt> {
        let hash = intent.payload_hash();
        if let Some((prev_hash, prev_rec)) = self.nexus_receipts.get(&intent.operation_id) {
            if prev_hash == &hash {
                return Ok(prev_rec.clone());
            }
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("{} reused with different payload", intent.operation_id)));
        }
        // What the kernel does with a submitted intent: it creates an agent on its one message (spec 16), or
        // takes an actor's intent for an action it knows into its durable operation journal. Anything else is
        // refused with a receipt, not accepted and dropped.
        let mut r = nexus::Receipt::new(&intent.operation_id, Status::Rejected);
        r.authority_revision = Some(format!("r{}", self.tick));
        let administrative = matches!(intent.action_type.as_str(), crate::vocabulary::message::AGENT_CREATE | crate::vocabulary::message::AGENT_RETIRE);
        if administrative && self.intents.contains_key(&intent.operation_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("{} already exists as an intent", intent.operation_id)));
        }
        if intent.action_type == crate::vocabulary::message::AGENT_CREATE {
            let id = req_str(&intent.parameters, crate::vocabulary::message::AGENT_ID)?;
            let archetype = intent.parameters.get(crate::vocabulary::message::ARCHETYPE).and_then(Value::as_str).unwrap_or("default");
            let mut record = AgentRecord::new(&id, archetype);
            // The observer policies the host grants the actor (I-06), when the message names any.
            record.observer_policies = intent.parameters.get(crate::vocabulary::message::OBSERVER_POLICIES).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            // The starting levels of the actor's needs, when the message names any: a promoted actor enters with them.
            record.needs = intent.parameters.get(crate::vocabulary::message::NEEDS).and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, v)| v.as_int().map(|i| (k.into(), i))).collect()).unwrap_or_default();
            match self.create_agent(record) {
                Err(e) => {
                    r.code = Some(e.code);
                    r.message = e.message;
                }
                Ok(()) => {
                    let causes = intent.causation_refs().unwrap_or_default();
                    self.record_caused_event(&id, crate::vocabulary::message::AGENT_CREATED, &intent.operation_id, "created", causes);
                    r.status = Status::Completed;
                    r.message = format!("agent {id} created");
                }
            }
        } else if intent.action_type == crate::vocabulary::message::AGENT_RETIRE {
            let lifecycle_authority = !intent.issuer_id.is_empty() && intent.actor_ref.is_none() && intent.execution_epoch.is_none();
            if !lifecycle_authority {
                r.code = Some(ErrorCode::NotAuthorised);
                r.message = "agent.retire is an administrative host operation, not an actor intent".into();
            } else if intent.schema_version != 1 {
                r.code = Some(ErrorCode::IncompatibleVersion);
                r.message = "agent.retire requires schema version 1".into();
            } else {
                let id = req_str(&intent.parameters, crate::vocabulary::message::AGENT_ID)?;
                match self.retire_agent(&id) {
                    Err(e) => {
                        r.code = Some(e.code);
                        r.message = e.message;
                    }
                    Ok(()) => {
                        self.record_caused_event(&id, event::AGENT_RETIRED, &intent.operation_id, "RETIRED", intent.causation_refs().unwrap_or_default());
                        r.status = Status::Completed;
                        r.message = format!("agent {id} retired");
                        r.event_refs.push(format!("animus:ev:{}", self.journal_seq));
                    }
                }
            }
        } else if let Some(agent) = intent.actor_ref.clone() {
            let message = negotiation::is_message(&intent.action_type);
            if message || self.actions.iter().any(|a| a.id == intent.action_type) {
                let kernel_intent = ActionIntent {
                    intent_id: intent.operation_id.clone(),
                    agent_id: agent,
                    action_type: intent.action_type.clone(),
                    parameters: intent.parameters.clone(),
                    requested_tick: intent.effective_tick.unwrap_or(self.tick),
                    deadline_tick: None,
                    // The revisions the submitter grounded the binding on (spec 4.3, "Include expected revisions in
                    // commands"; 11.1): carried on, so a world that moved since refuses the stale binding.
                    expected_revisions: intent.expected_revisions.clone(),
                    // A message's identity is its operation id (NEXUS 9): two actors may well say the same thing.
                    idempotency_key: if message { intent.operation_id.clone() } else { hash.clone() },
                    execution_epoch: intent.execution_epoch.unwrap_or(0),
                    status: IntentStatus::Dispatched,
                    executor_id: crate::life::DEFAULT_EXECUTOR.into(),
                    progress: 0,
                    reservations: Vec::new(),
                };
                self.submit_intent(kernel_intent)?;
                r.status = Status::Accepted;
                r.message = format!("intent {} taken into the journal", intent.operation_id);
            } else {
                if self.intents.contains_key(&intent.operation_id) {
                    return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("{} already exists as an intent", intent.operation_id)));
                }
                r.code = Some(ErrorCode::Unsupported);
                r.message = format!("animus takes agent.create, agent.retire, the negotiation messages and its own actions; not {}", intent.action_type);
            }
        } else {
            if self.intents.contains_key(&intent.operation_id) {
                return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("{} already exists as an intent", intent.operation_id)));
            }
            r.code = Some(ErrorCode::Unsupported);
            r.message = format!("animus takes agent.create, agent.retire and an actor's own actions; not {}", intent.action_type);
        }
        // A submission answered for good at once (an actor created, a refusal) is a closed record from now.
        if r.status != Status::Accepted && self.cfg.journal_retention_ticks.is_some() {
            self.journal_closed.insert(intent.operation_id.clone(), (self.tick, String::new()));
        }
        self.nexus_receipts.insert(intent.operation_id.clone(), (hash, r.clone()));
        Ok(r)
    }

    fn status(&self, operation_id: &str) -> Result<nexus::Receipt> {
        if let Some(i) = self.intents.get(operation_id) {
            if i.status == IntentStatus::Cancelled {
                if let Some((_, r)) = self.nexus_receipts.get(operation_id) {
                    if r.status == Status::Cancelled {
                        return Ok(r.clone());
                    }
                }
            }
            let mut r = nexus::Receipt::new(operation_id, intent_status(i.status));
            r.authority_revision = Some(format!("r{}", self.tick));
            r.message = format!("{} on {}", i.action_type, i.executor_id);
            return Ok(r);
        }
        self.nexus_receipts
            .get(operation_id)
            .map(|(_, r)| r.clone())
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown operation {operation_id}")))
    }

    fn cancel(&mut self, operation_id: &str, reason: &str) -> Result<nexus::Receipt> {
        // Validate existence and non-terminal state before mutating anything (NEXUS §8, §9, §11, I-08; BA-CAR-002
        // NX-R01.T1): a terminal receipt is never overwritten.
        let in_intents = self.intents.get(operation_id).map(|i| intent_status(i.status));
        let in_receipts = self.nexus_receipts.get(operation_id).map(|(_, r)| r.status);
        match (in_intents, in_receipts) {
            (None, None) => {
                return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown operation {operation_id}")));
            }
            (Some(st), _) if st.is_terminal() => {
                return Err(NexusError::new(ErrorCode::InvalidTransition, format!("{operation_id} is {}", st.as_str())));
            }
            (_, Some(st)) if st.is_terminal() => {
                return Err(NexusError::new(ErrorCode::InvalidTransition, format!("{operation_id} is {}", st.as_str())));
            }
            _ => {}
        }

        if reason == nexus::contract::WITHDRAW_REASON {
            self.release_reservations_for(operation_id);
            self.intents.remove(operation_id);
            self.intent_steps.remove(operation_id);
            self.intent_basis.remove(operation_id);
            if self.handed_over.contains(operation_id) {
                self.handed_over.remove(operation_id);
            }
            self.journal_closed.remove(operation_id);
            self.cancel_requests.remove(operation_id);
            for act in self.activities.values_mut() {
                act.active_intent_ids.retain(|id| id != operation_id);
            }
            let mut r = self
                .nexus_receipts
                .remove(operation_id)
                .map(|(_, r)| r)
                .unwrap_or_else(|| nexus::Receipt::new(operation_id, Status::Cancelled));
            r.status = Status::Cancelled;
            r.authority_revision = Some(format!("r{}", self.tick));
            r.message = reason.into();
            return Ok(r);
        }

        if let Some(i) = self.intents.get_mut(operation_id) {
            i.status = IntentStatus::Cancelled;
            if self.cfg.journal_retention_ticks.is_some() {
                self.journal_closed.insert(operation_id.to_string(), (self.tick, String::new()));
            }
        }
        self.release_reservations_for(operation_id);
        self.intent_steps.remove(operation_id);
        for act in self.activities.values_mut() {
            act.active_intent_ids.retain(|id| id != operation_id);
        }
        if let Some((_, r)) = self.nexus_receipts.get_mut(operation_id) {
            r.status = Status::Cancelled;
            r.authority_revision = Some(format!("r{}", self.tick));
            r.message = reason.into();
            return Ok(r.clone());
        }
        let mut r = nexus::Receipt::new(operation_id, Status::Cancelled);
        r.authority_revision = Some(format!("r{}", self.tick));
        r.message = reason.into();
        Ok(r)
    }
}

/// Maps the kernel's intent states onto NEXUS receipt statuses.
fn intent_status(s: IntentStatus) -> Status {
    match s {
        IntentStatus::Rejected => Status::Rejected,
        IntentStatus::Dispatched | IntentStatus::Reserved | IntentStatus::Proposed | IntentStatus::Validating => Status::Queued,
        IntentStatus::Running | IntentStatus::Cancelling => Status::Running,
        IntentStatus::Reconciling => Status::Reconciling,
        IntentStatus::Committed => Status::Completed,
        IntentStatus::Failed => Status::Failed,
        IntentStatus::Cancelled => Status::Cancelled,
    }
}

impl AnimusKernel {
    /// Registers any NEXUS provider (EDICT, the game's own world, an external service) as this kernel's
    /// world (ARC-005). Everything the kernel does with it goes through `nexus::Provider`.
    pub fn register_nexus_provider(&mut self, provider: Box<dyn nexus::Provider>, observer: nexus::Observer) -> Result<()> {
        self.register_provider(Box::new(crate::nexus_world::NexusWorld::new(provider, observer)))
    }
}

impl nexus::Advance for AnimusKernel {
    fn advance_to(&mut self, target: Tick, budget: usize) -> Result<nexus::Frontier> {
        AnimusKernel::step(self, target, budget)?;
        Ok(nexus::Frontier { revision: nexus::Revision(format!("r{}", self.tick)), cursor: self.journal_seq, tick: self.tick })
    }
}

impl nexus::Checkpoint for AnimusKernel {
    fn state_hash(&self) -> String {
        AnimusKernel::state_hash(self)
    }

    fn export_checkpoint(&self) -> Result<Value> {
        Ok(AnimusKernel::export_snapshot(self))
    }

    fn restore_checkpoint(&mut self, checkpoint: &Value) -> Result<()> {
        AnimusKernel::restore_snapshot(self, checkpoint)
    }
}

impl nexus::DecisionCollector for AnimusKernel {
    fn join_wire(&mut self, wire: &nexus::Wire) {
        self.join(wire);
    }

    /// Runs the kernel's decision cycle for `tick` against a read-only view of the world (NEXUS §11, B2).
    ///
    /// With a world of its own (registered through `NexusWorld`), the kernel dispatches its intents through
    /// it in the committed-frontier profile, so nothing is returned for the composition to submit. Without
    /// one, the intents it dispatched are returned as NEXUS intents for the composition to submit at B3.
    /// Either way the cycle's state is provisional under `tx_id` until `commit_decisions`.
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, world: &dyn nexus::Provider, observer: &nexus::Observer, budget: usize) -> Result<Vec<nexus::Intent>> {
        self.prepare_provisional(tx_id)?;
        if self.providers.is_empty() {
            // With no world of its own, perceive what the world committed since the last collection through the
            // contract: the phase view carries the journal up to the phase, observer-scoped; and the families the
            // world declares (NEXUS §7) tell the kernel, for this collection, whether the world owns beliefs and
            // goals, so the puts it makes are returned as intents for B3.
            self.contract_families = world.describe().authority_scopes.iter().cloned().collect();
            // What did not fit the observation queue when the composition last delivered the journal is perceived first,
            // in order, before anything newer.
            let deferred: VecDeque<DeferredEvent> = self.deferred_events.drain(..).collect();
            if !deferred.is_empty() {
                self.perceive_deferred(deferred, tick);
            }
            let source = world.describe().instance_id;
            while let Some(room) = self.carry_room(&source) {
                let cursor = self.provider_cursors.get("nexus").copied().unwrap_or(0);
                match world.read_typed(nexus::journal::WORLD, cursor, None, &nexus::EventFilter::any(), observer, room.min(256), &self.wire) {
                    Ok(page) => {
                        let more = self.cfg.catch_up && page.next_cursor > cursor && page.next_cursor < page.frontier.cursor;
                        self.perceive_page(&page.events, tick);
                        self.provider_cursors.insert("nexus".into(), page.next_cursor);
                        self.note_revision(&source, page.next_cursor, Some((page.frontier.cursor, page.frontier.revision.0)));
                        if more {
                            self.deliver_carried(tick);
                            continue;
                        }
                    }
                    // The world's history after the cursor is gone, or the cursor is past its head (NEXUS §8, §10, §20):
                    // resynchronize the scope from the world's facts at its frontier, as a detected gap is from a
                    // provider's snapshot (spec 6.3, 18). One the world cannot give leaves the cursor, and the kernel
                    // asks again at the next collection.
                    Err(e) if matches!(e.code, ErrorCode::HistoryGap | ErrorCode::StaleCursor) => {
                        if let Ok(frontier) = world.get_frontier(nexus::journal::WORLD) {
                            if self.resynchronize_with(world, observer, &frontier, tick).is_ok() {
                                self.note_revision(&source, frontier.cursor, Some((frontier.cursor, frontier.revision.0.clone())));
                            }
                        }
                    }
                    // Any other read error leaves the cursor where it was; the world's next answer is read at the next collection.
                    Err(_) => {}
                }
                break;
            }
        }
        // An actor with a world entity and no location of its own starts where the world holds its individual (AUTH-005):
        // taken up through the contract at the first collection, as it is at a registration (spec 6.3).
        let pending: Vec<(String, String)> = self.agents.values().filter(|a| a.location.is_none() && a.world_entity.is_some()).map(|a| (a.agent_id.clone(), a.entity_id())).collect();
        for (agent_id, entity) in pending {
            let query = nexus::SharedQuery::EntityAttr { entity_id: entity, key: world::PLACE_ATTR.to_string() }.to_value();
            if let Ok(page) = world.query_at(None, &query, observer) {
                if let Some(place) = page.items.first().and_then(|i| i.get("value")).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    self.wake(&agent_id);
                    if let Some(a) = self.agents.get_mut(&agent_id) {
                        a.location = Some(place.to_string());
                    }
                }
            }
        }
        let stepped = AnimusKernel::step(self, tick, budget);
        // What this collection read of the world's revision served its decisions; the next collection reads it again.
        self.provider_revisions.clear();
        self.pending_revisions.clear();
        self.contract_families.clear();
        if let Err(e) = stepped {
            // A failed collection must not leave its provisional transaction prepared or leak perceived state (NEXUS §11; tw 583).
            let _ = self.abort_provisional(tx_id);
            return Err(e);
        }
        if !self.providers.is_empty() {
            return Ok(Vec::new());
        }
        let instance = self.cfg.instance_id.clone();
        let mut intents: Vec<nexus::Intent> = self
            .take_dispatched()
            .into_iter()
            .map(|i| nexus::Intent {
                operation_id: i.intent_id,
                issuer_id: format!("animus:{instance}"),
                actor_ref: Some(i.agent_id),
                action_type: i.action_type,
                schema_version: 1,
                // Effective at the boundary this collection is for (addendum A11: the next permitted boundary), not at the
                // tick a catch-up cycle planned it: the world refuses an intent whose effective tick is not after its own.
                effective_tick: Some(tick),
                // The revisions the step was grounded on (spec 4.3): the world compares its own and refuses a stale one.
                expected_revisions: i.expected_revisions,
                execution_epoch: Some(i.execution_epoch),
                parameters: i.parameters,
            })
            .collect();
        // The belief and goal puts of this collection follow the dispatched intents (NEXUS §11: B3 submits them all).
        intents.extend(std::mem::take(&mut self.offered));
        Ok(intents)
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.commit_provisional(tx_id)
    }

    /// Rebuilds what the kernel holds from the world after a gap in its journal (NEXUS §10: "Recover by replay or
    /// compatible snapshot and cursor"; spec 6.3; BA-CAR-001 AN-08.T3): reads the world's facts at `frontier` through
    /// `observer`, reconciles the beliefs the world gave its actors and the plans and intents resting on them, and
    /// reads on from `frontier.cursor`. A world that cannot answer leaves the gap unresolved (an error), and the
    /// composition asks again.
    fn resynchronize(&mut self, world: &dyn nexus::Provider, observer: &nexus::Observer, frontier: &nexus::Frontier) -> Result<()> {
        let tick = self.tick;
        self.resynchronize_with(world, observer, frontier, tick)
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        // A failed tick drops what the world queued (NEXUS §11): the puts made for it are forgotten, and no
        // receipt will name them. The next collection puts again under its own ids.
        self.offered.clear();
        self.offered_ids.clear();
        self.abort_provisional(tx_id)
    }

    /// Delivers committed world events (B4). A kernel with its own world has already polled them; otherwise
    /// they go through the perception rules like polled events.
    ///
    /// Each committed event is applied once per scope (NEXUS §10). Without a world of its own, the kernel read
    /// the world's journal through its own cursor at B2 (`collect_decisions`: the phase view carries the journal
    /// up to the phase), and the composition hands it the journal page again here. Only the events after that
    /// cursor are new: the rest were perceived already, and perceiving them again would write every episode
    /// twice. The cursor moves to the greatest sequence applied.
    fn observe_events(&mut self, events: &[Shared<nexus::Event>]) -> Result<()> {
        let wire = self.wire.clone();
        let page: Vec<_> = events.iter().map(|e| Shared::new(wire.event(e))).collect();
        self.observe_typed(&page, &wire)
    }

    fn observe_typed(&mut self, events: &[Shared<nexus::TypedEvent>], wire: &nexus::Wire) -> Result<()> {
        if !self.providers.is_empty() || events.is_empty() { return Ok(()); }
        if !self.wire.same_wire(wire) {
            // Standalone collector passed to a composition without registration.
            let text: Vec<_> = events.iter().map(|e| Shared::new(wire.text_event(e))).collect();
            return self.observe_events(&text);
        }
        let cursor = self.provider_cursors.get("nexus").copied().unwrap_or(0);
        if events.iter().all(|e| e.sequence <= cursor) { return Ok(()); }
        let source = self.labels.name(events[0].source);
        let Some(room) = self.carry_room(&source) else { return Ok(()) };
        let fresh: Vec<_> = events.iter().filter(|e| e.sequence > cursor).take(room).cloned().collect();
        if let Some(last) = fresh.iter().map(|e| e.sequence).max() {
            self.provider_cursors.insert("nexus".into(), last);
        }
        self.perceive_page(&fresh, self.tick);
        Ok(())
    }

    /// Applies a terminal receipt for an intent the kernel took (`Provider::submit`) to that intent.
    fn apply_outcome(&mut self, receipt: &nexus::Receipt) -> Result<()> {
        if self.offered_ids.contains_key(&receipt.operation_id) {
            self.remember_offer_receipt(receipt.clone());
            return Ok(());
        }
        if !self.intents.contains_key(&receipt.operation_id) {
            return Ok(());
        }
        let status = match receipt.status {
            Status::Completed => IntentStatus::Committed,
            Status::Failed => IntentStatus::Failed,
            Status::Rejected => IntentStatus::Rejected,
            Status::Cancelled => IntentStatus::Cancelled,
            _ => return Ok(()),
        };
        self.apply_outcome_of_record(
            ActionOutcome {
                intent_id: receipt.operation_id.clone(),
                outcome_id: format!("{}:outcome", receipt.operation_id),
                status,
                completion_tick: 0,
                effects: Value::Map(BTreeMap::new().into()),
                event_refs: receipt.event_refs.clone(),
                reason_code: receipt.code.map(|c| c.as_str().to_string()).unwrap_or_default(),
            },
        )?;
        Ok(())
    }

    /// A narrative request that names one of the kernel's actors (NEXUS §14, AUTH-003, AUTH-004): a motivation
    /// request, which the narrative asks and never decides. The kernel puts it to the actor's decision authority
    /// through the one point the host already holds (rule 3: no second answer shape), as a
    /// [`crate::decision::DecisionRequest::Narrative`] carrying the request as data: `Choose` accepts it and
    /// `Decline` refuses it with `DECLINED`. With no decision point nobody takes it up (`NO_DECISION_HANDLER`),
    /// and an actor the kernel does not hold, by its world entity or its agent id, is `UNKNOWN_ACTOR`. The ask
    /// and its answer are logged (`narrative.request`, reason code `accepted`, `declined` or `refused`) under the
    /// agent, or under the name the narrative used when the kernel holds no such actor.
    fn narrative_request(&mut self, req: &nexus::NarrativeRequest) -> Result<nexus::InterventionDecision> {
        use crate::decision::{DecisionAnswer, DecisionRequest};
        use nexus::InterventionDecision;
        let actor = req.actor_id.as_deref().unwrap_or_default();
        let agent_id = self.agents.values().find(|a| a.entity_id() == actor || a.agent_id == actor).map(|a| a.agent_id.clone());
        let entity = agent_id.clone().unwrap_or_else(|| actor.to_string());
        let causes = req.causation_refs();
        let Some(point) = self.decision_point.as_mut() else {
            self.record_caused_event(&entity, event::NARRATIVE_REQUEST, &req.request_id, "refused", causes);
            return Ok(InterventionDecision::Refuse { reason: "NO_DECISION_HANDLER".into() });
        };
        let Some(agent_id) = agent_id else {
            self.record_caused_event(&entity, event::NARRATIVE_REQUEST, &req.request_id, "refused", causes);
            return Ok(InterventionDecision::Refuse { reason: "UNKNOWN_ACTOR".into() });
        };
        let request = DecisionRequest::Narrative { agent_id: agent_id.clone(), tick: self.tick, request: req.to_value() };
        let (decision, reason) = match point.decide(&request) {
            DecisionAnswer::Choose(_) => (InterventionDecision::Accept, "accepted"),
            DecisionAnswer::Decline => (InterventionDecision::Refuse { reason: "DECLINED".into() }, "declined"),
        };
        self.record_caused_event(&agent_id, event::NARRATIVE_REQUEST, &req.request_id, reason, causes);
        Ok(decision)
    }
}

// --------------------------------------------------------------------------------------------------- NEXUS §13: activity hand-over

/// The checkpoint version of the kernel's execution checkpoint (NEXUS §13: the destination refuses one it does
/// not support). Bumped when the shape below changes.
pub const CHECKPOINT_VERSION: u32 = 1;

impl nexus::ActivityHandoff for AnimusKernel {
    /// The actor's resumable activity at a safe point (spec 12.2 step 3; addendum A4.2, A10; NEXUS §13): its profile,
    /// executor and epoch, where it is, the tick, its open intents with their confirmed progress, reservations and
    /// epochs, and its non-terminal `ActivityInstance`s with their confirmed progress, executors and epochs, as data
    /// the destination executor needs to carry the activity on. Between ticks is a safe point; the composition
    /// hands over only at a barrier.
    fn execution_checkpoint(&self, actor_id: &str) -> Result<Value> {
        // The checkpoint carries the actor's needs as they stand now (3.5 point 3): settled, not as stored.
        let a = self
            .settled_agent(actor_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown agent {actor_id}")))?;
        let lease = self.fidelity.leases.current(actor_id).ok_or_else(|| NexusError::new(ErrorCode::NotAuthorised, format!("no execution lease for {actor_id}")))?;
        let intents: Vec<Value> = self
            .intents
            .values()
            .filter(|i| i.agent_id == actor_id && !i.status.is_terminal())
            .map(|i| {
                Value::map([
                    ("id", i.intent_id.as_str().into()),
                    ("action", i.action_type.as_str().into()),
                    ("status", i.status.as_str().into()),
                    ("executor", i.executor_id.as_str().into()),
                    ("execution_epoch", (i.execution_epoch as i64).into()),
                    ("progress", i.progress.into()),
                    ("reservations", Value::List(i.reservations.iter().map(|r| r.as_str().into()).collect())),
                ])
            })
            .collect();
        let activities: Vec<Value> = self
            .activities
            .values()
            .filter(|act| act.subject_id == actor_id && !act.status.is_terminal())
            .map(|act| {
                Value::map([
                    ("activity_id", act.activity_id.as_str().into()),
                    ("definition_id", act.definition_id.as_str().into()),
                    ("status", act.status.as_str().into()),
                    ("confirmed_units", act.confirmed_units.into()),
                    ("estimated_units", act.estimated_units.into()),
                    ("required_units", act.required_units.into()),
                    ("executor", act.executor_id.as_deref().unwrap_or(lease.holder.as_str()).into()),
                    ("execution_epoch", (act.execution_epoch.unwrap_or(lease.epoch) as i64).into()),
                    ("active_intent_ids", Value::List(act.active_intent_ids.iter().map(|id| id.as_str().into()).collect())),
                    ("reservation_refs", Value::List(act.reservation_refs.iter().map(|r| r.as_str().into()).collect())),
                    ("revision", (act.revision as i64).into()),
                ])
            })
            .collect();
        Ok(Value::map([
            ("agent_id", actor_id.into()),
            ("profile", a.fidelity.as_str().into()),
            ("executor", lease.holder.as_str().into()),
            ("execution_epoch", (lease.epoch as i64).into()),
            ("location", a.location.as_deref().map_or(Value::Null, Value::from)),
            ("tick", self.tick.into()),
            ("intents", Value::List(intents)),
            ("activities", Value::List(activities)),
        ]))
    }

    /// Transfers the actor (spec 12.2 steps 5 to 7; AUTH-006, AUTH-007; I-14; BA-CAR-002 INT-02.T1): the executor
    /// named holds the actor's lease at the revoked epoch, the checkpoint version is one the kernel supports and is
    /// the actor's own, the granted epoch is the next one, and any confirmed progress carried by the checkpoint is
    /// valid and not behind what is already confirmed; then the old lease is revoked and the new one granted at that
    /// epoch. Any refusal leaves the prior executor's lease, intents and activities as they were.
    ///
    /// Every open intent and non-terminal `ActivityInstance` of the actor goes with it (NEXUS §13: "Preserve entity
    /// identity, progress, resource claims, and operation ID"; spec 12.2 step 8: "Resume execution from the
    /// checkpoint"; I-14: "Revoked epoch cannot commit effects"): each keeps its id, state, confirmed progress and
    /// reservations (resuming from any newer confirmed progress carried by the checkpoint), and its executor and
    /// epoch of record become the new lease's. The new executor reports progress and outcomes; a report under an
    /// earlier executor or epoch is refused (`report_intent_progress_from`, `report_activity_progress_from`,
    /// `apply_outcome_from`). The receipt lists moved intents under `intents` and moved activities under `activities`.
    fn hand_off(&mut self, req: &HandoffRequest) -> Result<nexus::Receipt> {
        self.agent(&req.actor_id)?;
        self.fidelity.validate_epoch(&req.actor_id, &req.from_executor, req.revoked_epoch)?;
        if req.checkpoint_version != CHECKPOINT_VERSION {
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, format!("checkpoint version {} is not supported; this kernel writes version {CHECKPOINT_VERSION}", req.checkpoint_version)));
        }
        if req.checkpoint.get("agent_id").and_then(Value::as_str) != Some(req.actor_id.as_str()) {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "the checkpoint is not this actor's"));
        }
        if req.granted_epoch != req.revoked_epoch + 1 {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("the epoch after {} is {}, not {}", req.revoked_epoch, req.revoked_epoch + 1, req.granted_epoch)));
        }
        // Validate any intent and activity confirmed progress carried by the checkpoint before mutating anything.
        let mut intent_progress_updates: BTreeMap<String, i64> = BTreeMap::new();
        if let Some(cp_intents) = req.checkpoint.get("intents") {
            let list = cp_intents.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "checkpoint intents must be a list"))?;
            for entry in list {
                let id = req_str(entry, "id")?;
                if let Some(pv) = entry.get("progress") {
                    let progress = pv
                        .as_int()
                        .filter(|p| (0..=1000).contains(p))
                        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("checkpoint intent {id} progress must be an integer in 0..=1000")))?;
                    if let Some(existing) = self.intents.get(&id).filter(|i| i.agent_id == req.actor_id && !i.status.is_terminal()) {
                        if progress < existing.progress {
                            return Err(NexusError::new(
                                ErrorCode::RevisionConflict,
                                format!("checkpoint progress {progress} for intent {id} is behind confirmed progress {}", existing.progress),
                            ));
                        }
                        if progress > existing.progress {
                            intent_progress_updates.insert(id, progress);
                        }
                    }
                }
            }
        }
        let mut activity_progress_updates: BTreeMap<String, i64> = BTreeMap::new();
        if let Some(cp_activities) = req.checkpoint.get("activities") {
            let list = cp_activities.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "checkpoint activities must be a list"))?;
            for entry in list {
                let aid = req_str(entry, "activity_id")?;
                if let Some(cv) = entry.get("confirmed_units") {
                    let units = cv
                        .as_int()
                        .filter(|u| *u >= 0)
                        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("checkpoint activity {aid} confirmed_units must be a non-negative integer")))?;
                    if let Some(existing) = self.activities.get(&aid).filter(|a| a.subject_id == req.actor_id && !a.status.is_terminal()) {
                        if units > existing.required_units {
                            return Err(NexusError::new(
                                ErrorCode::InvalidSchema,
                                format!("checkpoint confirmed_units {units} for activity {aid} exceeds required_units {}", existing.required_units),
                            ));
                        }
                        if units < existing.confirmed_units {
                            return Err(NexusError::new(
                                ErrorCode::RevisionConflict,
                                format!("checkpoint confirmed_units {units} for activity {aid} is behind confirmed progress {}", existing.confirmed_units),
                            ));
                        }
                        if units > existing.confirmed_units {
                            activity_progress_updates.insert(aid, units);
                        }
                    }
                }
            }
        }

        let lease = self.fidelity.grant_lease(&req.actor_id, &req.to_executor);
        let mut moved: Vec<Value> = Vec::new();
        let open: Vec<String> = self.intents.open_of(&req.actor_id).into_iter().map(|i| i.intent_id.clone()).collect();
        for id in open {
            let i = self.intents.get_mut(&id).expect("listed above");
            i.executor_id = lease.holder.clone();
            i.execution_epoch = lease.epoch;
            if let Some(&progress) = intent_progress_updates.get(&i.intent_id) {
                i.progress = progress;
            }
            moved.push(i.intent_id.as_str().into());
        }
        let mut moved_activities: Vec<Value> = Vec::new();
        for act in self.activities.values_mut().filter(|a| a.subject_id == req.actor_id && !a.status.is_terminal()) {
            act.executor_id = Some(lease.holder.clone());
            act.execution_epoch = Some(lease.epoch);
            if let Some(&target_units) = activity_progress_updates.get(&act.activity_id) {
                let delta = target_units - act.confirmed_units;
                act.record_confirmed_progress(delta)?;
                if act.status == ActivityStatus::Suspending && act.confirmed_units >= act.required_units {
                    act.transition(ActivityStatus::Completed)?;
                }
            } else {
                act.revision += 1;
            }
            moved_activities.push(act.activity_id.as_str().into());
        }
        // From here an outcome for a moved intent must say who reports it (`apply_outcome`).
        self.handed_over.extend(moved.iter().filter_map(Value::as_str).map(str::to_string));
        self.record_event(&req.actor_id, event::FIDELITY_CHANGED, &req.to_executor, "handoff");
        let mut r = nexus::Receipt::new(&req.operation_id, Status::Completed);
        r.authority_revision = Some(format!("epoch:{}", lease.epoch));
        r.details = Value::map([
            ("actor", req.actor_id.as_str().into()),
            ("from_executor", req.from_executor.as_str().into()),
            ("to_executor", req.to_executor.as_str().into()),
            ("revoked_epoch", (req.revoked_epoch as i64).into()),
            ("granted_epoch", (lease.epoch as i64).into()),
            ("resource_claims", Value::List(req.resource_claims.iter().map(|c| c.as_str().into()).collect())),
            ("intents", Value::List(moved)),
            ("activities", Value::List(moved_activities)),
        ]);
        Ok(r)
    }
}

impl AnimusKernel {
    /// Perceives events in order while the observation queue has room for what each one teaches an actor; an event
    /// the queue has no room for, and the rest after it, are carried to the next collection, ahead of anything
    /// newer (spec 13: deferred work is carried forward, nothing dropped). `source` is the provider each
    /// observation is named under on the own-provider path; `None` is the composition path, where the event's own
    /// journal names them. Nothing the world committed is dropped: a page larger than the queue (a large world's
    /// whole setup journal, a crowded tick) is perceived over a few collections instead of losing its tail, as the
    /// bounded queue's refusal used to (V-021 keeps the bound for what a host pours in through `al_receive`). An
    /// event that teaches more than the queue holds is perceived when the queue is empty, and what does not fit of
    /// it is carried as observations (`carry_observation`).
    fn perceive_bounded(&mut self, events: Vec<Shared<nexus::Event>>, now: Tick, source: Option<&str>) {
        let deferred: VecDeque<DeferredEvent> = events.into_iter().map(|event| DeferredEvent { source: source.map(str::to_string), event }).collect();
        self.perceive_deferred(deferred, now);
    }

    /// Perceives carried events in order by the rule of `perceive_bounded`; what still has no room is carried
    /// again. Nothing newer is perceived ahead of carried observations (`admit_deferred` fills the queue first).
    fn perceive_deferred(&mut self, mut events: VecDeque<DeferredEvent>, now: Tick) {
        self.admit_deferred();
        if events.is_empty() {
            return;
        }
        let who = self.embodied();
        let depth = self.cfg.max_queue_depth.max(1);
        self.sync_sensors();
        while let Some(d) = events.pop_front() {
            let message = self.wire.event(&d.event);
            let view = d.source.is_none().then(|| self.nexus_view(&d.event, &who));
            let ev = view.as_deref().unwrap_or(&d.event);
            let pid = d.source.as_deref().unwrap_or(&d.event.source);
            let observed = self.observations_of(pid, ev, &message, &who, now);
            if !self.deferred_observations.is_empty() || (!self.observation_queue.is_empty() && self.observation_queue.len() + observed.len() > depth) {
                self.deferred_events.push_back(d);
                self.deferred_events.extend(events);
                return;
            }
            self.perceive_with(ev, &who, self.sensors.projection(message.event_type), observed);
        }
    }

    /// Perceives a page of the world's events as the composition hands them over, in order, by the same rule as
    /// carried events. Which rules and which projection read an event is looked up by its type's label. An event
    /// that nothing reads is perceived by doing nothing: it is not spelt out in text. An event something reads is,
    /// for the projections and the checkpoint of carried events, which take the whole event; the sensors read the
    /// slots it came in.
    fn perceive_page(&mut self, page: &[Shared<nexus::TypedEvent>], now: Tick) {
        self.admit_deferred();
        if page.is_empty() {
            return;
        }
        let who = self.embodied();
        let depth = self.cfg.max_queue_depth.max(1);
        self.sync_sensors();
        for (at, message) in page.iter().enumerate() {
            if !self.sensors.reads(message.event_type) {
                // It keeps its place behind work that waits: it is carried with what follows it.
                if !self.deferred_observations.is_empty() || (!self.observation_queue.is_empty() && self.observation_queue.len() > depth) {
                    self.carry_page(&page[at..]);
                    return;
                }
                continue;
            }
            if self.deferred_observations.is_empty() && self.observation_queue.len() <= depth && self.project_batch(message, &who) {
                continue;
            }
            let d = DeferredEvent { source: None, event: Shared::new(self.wire.text_event(message)) };
            let view = self.nexus_view(&d.event, &who);
            let observed = self.observations_of(&d.event.source, &view, message, &who, now);
            if !self.deferred_observations.is_empty() || (!self.observation_queue.is_empty() && self.observation_queue.len() + observed.len() > depth) {
                drop(view);
                self.deferred_events.push_back(d);
                self.carry_page(&page[at + 1..]);
                return;
            }
            self.perceive_with(&view, &who, self.sensors.projection(message.event_type), observed);
        }
    }

    /// Carries the events of a page that were not perceived, each as the checkpoint keeps it.
    fn carry_page(&mut self, rest: &[Shared<nexus::TypedEvent>]) {
        let carried: Vec<DeferredEvent> = rest.iter().map(|e| DeferredEvent { source: None, event: Shared::new(self.wire.text_event(e)) }).collect();
        self.deferred_events.extend(carried);
    }

    /// How many committed world events wait for the next collection, not yet perceived (spec 13).
    pub fn deferred_events(&self) -> usize {
        self.deferred_events.len()
    }

    /// How many observations wait to be delivered, not yet in the queue (spec 13).
    pub fn deferred_observations(&self) -> usize {
        self.deferred_observations.len()
    }

    /// How many ticks the oldest carried event or observation has waited (spec 13: oldest-event age).
    fn oldest_deferred_age(&self) -> Option<Tick> {
        let oldest = self.deferred_events.front().map(|e| e.event.tick).into_iter().chain(self.deferred_observations.front().map(|o| o.tick)).min();
        oldest.map(|t| self.tick.saturating_sub(t))
    }
}
