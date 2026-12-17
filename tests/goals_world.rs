//! Persistent goals are the world's when a world is present (NEXUS §7; addendum A3, A11; AUTH-005).
//!
//! A world that declares the `agent.goals` family in its descriptor owns every actor's persistent goals, and the
//! kernel's `current_goal` is then a projection. It asks the world to set or cancel a goal (`core:set_goal` through
//! the provider contract: `AnimusKernel::request_goal_update`, and the kernel's own request when it selects a goal
//! for an actor, cancelling the one the actor leaves first), rewrites the goal from the world's committed `goal.set`,
//! `goal.cancelled`, `goal.completed` and `goal.expired`, and takes the goal up from the world's answer to
//! `SharedQuery::Goals` when a snapshot is restored beside the stream (spec 6.3). Without such a world (the
//! reference graph world, no world at all) the kernel's own goal is the record, as it always was.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{AgentRecord, DeploymentMode};
use animus::GoapState;
use animus::vocabulary::{event, world};
use animus::world_provider::ReferenceGraphWorld;
use nexus::ownership::family;
use nexus::provider::{event_readable, ProjectionPage, PUBLIC_POLICY};
use nexus::{cap, Advance, Composition, Cursor, DecisionCollector, ErrorCode, Event, Frontier, Intent, NexusError, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, SharedQuery, Slots, Status, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// One goal as the world keeps it: the record `core:set_goal` writes, in EDICT's shape.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GoalRecord {
    id: String,
    individual: String,
    name: String,
    /// The world's word: `active`, `completed`, `expired` or `cancelled`.
    status: String,
}

impl GoalRecord {
    /// The payload of every `goal.*` event: whose goal, and which.
    fn payload(&self) -> Value {
        Value::map([("id", self.id.as_str().into()), ("individual", self.individual.as_str().into()), ("name", self.name.as_str().into())])
    }

    /// An item of the answer to `SharedQuery::Goals`.
    fn to_value(&self) -> Value {
        Value::map([("id", self.id.as_str().into()), ("holder", self.individual.as_str().into()), ("name", self.name.as_str().into()), ("status", self.status.as_str().into()), ("priority", 100.into())])
    }
}

fn record(individual: &str, name: &str, status: &str) -> GoalRecord {
    GoalRecord { id: format!("goal:{individual}:{name}"), individual: individual.into(), name: name.into(), status: status.into() }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// A world that is neither EDICT nor the reference world, reached only through `nexus::Provider`. It owns goals
/// (it declares the `agent.goals` family): it takes `core:set_goal` into a map keyed by `(individual, name)` with
/// its status, refusing the cancellation of a goal it does not hold as EDICT does, answers `SharedQuery::Goals` to
/// an unrestricted observer, commits `goal.set` and `goal.cancelled` on advance as the command does, and commits
/// `goal.completed` and `goal.expired` when the test says its own evaluation found so. Every event is public, as
/// EDICT's are.
#[derive(Clone, Default)]
struct GoalWorld(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    tick: Tick,
    events: Vec<Event>,
    /// `(individual, name)` -> the record.
    goals: BTreeMap<(String, String), GoalRecord>,
    receipts: BTreeMap<String, Receipt>,
    /// `(command id, parameters)` of every `core:set_goal` taken, in order.
    submitted: Vec<(String, Value)>,
    /// Every query asked, in order.
    queries: Vec<Value>,
    /// Taken but not committed; committed on advance.
    pending: Vec<(String, Value)>,
    /// Refuse every `core:set_goal` (a refused request leaves the local goal as it is).
    refuse: bool,
    /// Declare the goals family (else the world owns facts only, and nothing is put to it).
    owns_goals: bool,
}

impl GoalWorld {
    fn new() -> Self {
        GoalWorld(Arc::new(Mutex::new(Inner { owns_goals: true, ..Inner::default() })))
    }

    /// A world of the same kind that declares no goals family.
    fn without_goals() -> Self {
        GoalWorld::default()
    }

    fn frontier(&self) -> Frontier {
        let inner = self.0.lock().unwrap();
        Frontier { revision: Revision(format!("r{}", inner.events.len())), cursor: inner.events.len() as u64, tick: 1_000_000 }
    }

    /// The world's clock, which its events carry.
    fn at(&self, tick: Tick) {
        self.0.lock().unwrap().tick = tick;
    }

    fn push_event(&self, event_type: &str, r: &GoalRecord, visibility: &str) {
        self.push_event_for(event_type, r, visibility, None);
    }

    /// The same, naming the operation it was committed for, as every event of an operation does (NEXUS §10).
    fn push_event_for(&self, event_type: &str, r: &GoalRecord, visibility: &str, operation: Option<&str>) {
        let mut inner = self.0.lock().unwrap();
        let (seq, tick) = (inner.events.len() as u64 + 1, inner.tick);
        inner.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: vec![r.individual.clone()],
            payload: r.payload(),
            cause_event_ids: Vec::new(),
            correlation_id: operation.map(str::to_string),
            visibility: visibility.into(),
            schema_version: 1,
        });
    }

    /// The host gives an individual a goal through the world: the record is written and `goal.set` committed.
    fn publish_set(&self, individual: &str, name: &str) {
        self.publish_set_under(individual, name, PUBLIC_POLICY);
    }

    /// The same, under a visibility of the test's choosing.
    fn publish_set_under(&self, individual: &str, name: &str, visibility: &str) {
        let r = record(individual, name, "active");
        self.0.lock().unwrap().goals.insert((r.individual.clone(), r.name.clone()), r.clone());
        self.push_event(world::GOAL_SET, &r, visibility);
    }

    /// The world's own evaluation completed an active goal, and commits it.
    fn complete(&self, individual: &str, name: &str) {
        self.end(individual, name, "completed", world::GOAL_COMPLETED);
    }

    /// The world's own evaluation found the deadline passed, and commits it.
    fn expire(&self, individual: &str, name: &str) {
        self.end(individual, name, "expired", world::GOAL_EXPIRED);
    }

    /// The authority that set a goal cancels it: what `core:set_goal` with `status: cancelled` commits.
    fn cancel(&self, individual: &str, name: &str) {
        self.end(individual, name, "cancelled", world::GOAL_CANCELLED);
    }

    /// The same, for an operation of the test's choosing.
    fn cancel_for(&self, individual: &str, name: &str, operation: &str) {
        self.end_for(individual, name, "cancelled", world::GOAL_CANCELLED, Some(operation));
    }

    fn end(&self, individual: &str, name: &str, status: &str, event_type: &str) {
        self.end_for(individual, name, status, event_type, None);
    }

    fn end_for(&self, individual: &str, name: &str, status: &str, event_type: &str, operation: Option<&str>) {
        let r = {
            let mut inner = self.0.lock().unwrap();
            let r = inner.goals.get_mut(&(individual.to_string(), name.to_string())).expect("a goal the world holds");
            r.status = status.into();
            r.clone()
        };
        self.push_event_for(event_type, &r, PUBLIC_POLICY, operation);
    }

    /// A goal the world held before the kernel knew: the record is written, no event is committed.
    fn seed(&self, individual: &str, name: &str, status: &str) {
        let r = record(individual, name, status);
        self.0.lock().unwrap().goals.insert((r.individual.clone(), r.name.clone()), r);
    }

    /// Commits every `core:set_goal` taken since the last commit, as the command does: a goal is set active, or
    /// one that is held is cancelled. Each commits its event under the individual, for the operation that asked.
    fn commit(&self) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().pending);
        for (command_id, p) in pending {
            let cancelled = p.get("status").and_then(Value::as_str) == Some("cancelled");
            let r = {
                let mut inner = self.0.lock().unwrap();
                let r = inner.goals.entry((text(&p, "individual"), text(&p, "name"))).or_insert_with(|| record(&text(&p, "individual"), &text(&p, "name"), "active"));
                r.status = if cancelled { "cancelled".into() } else { "active".into() };
                r.clone()
            };
            self.push_event_for(if cancelled { world::GOAL_CANCELLED } else { world::GOAL_SET }, &r, PUBLIC_POLICY, Some(&command_id));
        }
    }

    fn submitted(&self) -> Vec<(String, Value)> {
        self.0.lock().unwrap().submitted.clone()
    }

    fn queries(&self) -> Vec<Value> {
        self.0.lock().unwrap().queries.clone()
    }

    fn refuse(&self) {
        self.0.lock().unwrap().refuse = true;
    }

    fn accept(&self) {
        self.0.lock().unwrap().refuse = false;
    }

    fn records(&self) -> Vec<GoalRecord> {
        self.0.lock().unwrap().goals.values().cloned().collect()
    }

    fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().events.clone()
    }
}

impl Advance for GoalWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.0.lock().unwrap().tick = target;
        self.commit();
        Ok(Frontier { tick: target, ..self.frontier() })
    }
}

impl Provider for GoalWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = if self.0.lock().unwrap().owns_goals { vec![family::GOALS.into(), family::FACTS.into()] } else { vec![family::FACTS.into()] };
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
        self.0.lock().unwrap().queries.push(q.clone());
        match SharedQuery::try_from_value(q)?.expect("a shared query") {
            // What the holder pursues, as the world keeps it. An unrestricted observer reads it; a scoped one reads nothing.
            SharedQuery::Goals { holder, name } => Ok(ProjectionPage {
                frontier: self.frontier(),
                items: if o.unrestricted {
                    self.0.lock().unwrap().goals.values().filter(|g| g.individual == holder && name.as_deref().map_or(true, |n| g.name == n)).map(GoalRecord::to_value).collect()
                } else {
                    Vec::new()
                },
            }),
            _ => Ok(ProjectionPage { frontier: self.frontier(), items: vec![] }),
        }
    }
    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        let (events, next_cursor) = {
            let inner = self.0.lock().unwrap();
            (inner.events.iter().filter(|e| e.sequence > after).take(limit).filter(|e| event_readable(e, o) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect(), inner.events.len() as u64)
        };
        Ok(nexus::provider::EventPage { events, next_cursor, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        let mut inner = self.0.lock().unwrap();
        inner.submitted.push((intent.operation_id.clone(), intent.parameters.clone()));
        let rejected = |code: ErrorCode, message: &str| Receipt::rejected(&intent.operation_id, &NexusError::new(code, message));
        if intent.action_type != world::SET_GOAL {
            return Ok(rejected(ErrorCode::Unsupported, "not taken"));
        }
        // A replay resubmits the same id: the world answers from its receipts (NEXUS §9).
        if let Some(prev) = inner.receipts.get(&intent.operation_id) {
            return Ok(prev.clone());
        }
        let (individual, name) = (text(&intent.parameters, "individual"), text(&intent.parameters, "name"));
        let cancel = intent.parameters.get("status").and_then(Value::as_str) == Some("cancelled");
        let receipt = if inner.refuse {
            rejected(ErrorCode::NotAuthorised, "refused")
        } else if individual.is_empty() || name.is_empty() {
            rejected(ErrorCode::InvalidSchema, "a goal names its individual and its name")
        } else if cancel && !inner.goals.contains_key(&(individual.clone(), name.clone())) {
            // Cancelling names a goal and ends it; it does not invent its terms, as EDICT refuses an unknown goal.
            rejected(ErrorCode::UnknownReference, &format!("goal:{individual}:{name}"))
        } else {
            inner.pending.push((intent.operation_id.clone(), intent.parameters.clone()));
            Receipt::new(&intent.operation_id, Status::Accepted)
        };
        inner.receipts.insert(intent.operation_id.clone(), receipt.clone());
        Ok(receipt)
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.0.lock().unwrap().receipts.get(operation_id).cloned().ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, operation_id))
    }
}

/// An actor that is `person:<entity>` in the world.
fn actor(id: &str, entity: &str) -> AgentRecord {
    let mut a = AgentRecord::new(id, "trader");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", entity).unwrap());
    a
}

/// A kernel with one actor (`agent:a`, `person:a` in the world) beside the goals world.
fn with_world(id: &str) -> (GoalWorld, AnimusKernel) {
    let world = GoalWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new(id, 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    (world, k)
}

/// A goal an actor may always pursue.
fn goal(id: &str, priority: i64) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: priority,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([(format!("{id}.reached").into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }
}

/// A goal an actor may pursue once it believes `fact`.
fn goal_when(id: &str, priority: i64, fact: &str) -> GoalDef {
    let mut g = goal(id, priority);
    g.eligibility = GoapState::from([(fact.into(), true.into())]);
    g
}

/// A goal an actor may pursue while its `need` is at least `min`.
fn goal_while(id: &str, priority: i64, need: &str, min: i64) -> GoalDef {
    let mut g = goal(id, priority);
    g.need_trigger = Some((need.into(), min));
    g
}

fn action(id: &str) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([(format!("{id}.reached").into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    }
}

/// The actor comes to believe it is in danger, which makes `goal_when(.., "agent:a.danger")` eligible.
fn danger(k: &mut AnimusKernel) {
    believes_danger(k, true, 0);
}

/// The actor learns at `tick` whether it is in danger.
fn believes_danger(k: &mut AnimusKernel, value: bool, tick: Tick) {
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "agent:a".into(), predicate: "danger".into(), value: value.into(), tick, source: "self".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
}

/// The id under which the kernel puts an actor's goal to the world at `tick`: one a replay resubmits, so the
/// world answers from its receipts.
fn goal_command(instance: &str, agent: &str, name: &str, verb: &str, tick: Tick) -> String {
    format!("{instance}:goal:{agent}:{name}:{verb}:{tick}")
}

fn set_goal(individual: &str, name: &str) -> Value {
    Value::map([("individual", individual.into()), ("name", name.into())])
}

fn cancel_goal(individual: &str, name: &str) -> Value {
    Value::map([("individual", individual.into()), ("name", name.into()), ("status", "cancelled".into())])
}

fn current(k: &AnimusKernel) -> Option<String> {
    k.agents["agent:a"].current_goal.clone()
}

/// `(correlation id, reason code)` of every event of `event_type` logged for `agent:a`, in order.
fn logged(k: &AnimusKernel, event_type: &str) -> Vec<(String, String)> {
    k.filter_events(Some("agent:a"), Some(event_type)).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect()
}

// ------------------------------------------------------------- the world is asked (NEXUS §7, §9)

/// A goal the kernel selects for an actor is put to the world as the actor's own (`core:set_goal`: the actor's
/// world entity and the goal's name), under an id a replay resubmits, and the world's answer is recorded and
/// logged. What the world commits is then the actor's, and nothing is put again while the goal stands. When the
/// actor switches, the goal it leaves is cancelled before the new one is set.
#[test]
fn a_selected_goal_is_put_to_the_world_and_a_switch_cancels_the_old_goal_before_it_sets_the_new() {
    let (mut world, mut k) = with_world("chosen");
    k.goals = vec![goal("goal:eat", 1), goal_when("goal:flee", 2, "agent:a.danger")];
    k.actions = vec![action("goal:eat"), action("goal:flee")];
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:eat"));
    let set = goal_command("chosen", "agent:a", "goal:eat", "set", 1);
    assert_eq!(world.submitted(), vec![(set.clone(), set_goal("person:a", "goal:eat"))]);
    assert_eq!(k.goal_receipts[&set].status, Status::Accepted, "the world's answer is recorded");
    assert_eq!(logged(&k, event::GOAL_PUT), vec![("goal:eat".into(), "accepted".into())], "and logged with the receipt's code");

    // What the world commits is the actor's: the projection is written, and nothing is put again while the goal stands.
    Advance::advance_to(&mut world, 1, 100).unwrap();
    k.step(2, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:eat"));
    assert_eq!(logged(&k, event::GOAL_PROJECTED), vec![("goal:eat".into(), "SET".into())]);
    assert_eq!(world.submitted().len(), 1);

    // Danger makes the higher-priority goal eligible: the goal left is cancelled first, then the new one is set.
    danger(&mut k);
    k.step(3, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:flee"));
    assert_eq!(
        world.submitted()[1..],
        vec![
            (goal_command("chosen", "agent:a", "goal:eat", "cancel", 3), cancel_goal("person:a", "goal:eat")),
            (goal_command("chosen", "agent:a", "goal:flee", "set", 3), set_goal("person:a", "goal:flee")),
        ]
    );
    assert_eq!(k.goal_receipts[&goal_command("chosen", "agent:a", "goal:eat", "cancel", 3)].status, Status::Accepted);
    assert_eq!(k.goal_receipts[&goal_command("chosen", "agent:a", "goal:flee", "set", 3)].status, Status::Accepted);
    assert_eq!(logged(&k, event::GOAL_PUT), vec![("goal:eat".into(), "accepted".into()), ("goal:eat".into(), "accepted".into()), ("goal:flee".into(), "accepted".into())]);
    k.step(4, 100).unwrap();
    assert_eq!(world.submitted().len(), 3, "the goal that stands is not put again");

    // What the world commits from the two: the one left is cancelled, the new one set; both public.
    Advance::advance_to(&mut world, 4, 100).unwrap();
    assert_eq!(world.records(), vec![record("person:a", "goal:eat", "cancelled"), record("person:a", "goal:flee", "active")]);
    let events = world.events();
    assert_eq!(events.iter().map(|e| (e.event_type.as_str(), e.visibility.as_str())).collect::<Vec<_>>(), vec![(world::GOAL_SET, PUBLIC_POLICY), (world::GOAL_CANCELLED, PUBLIC_POLICY), (world::GOAL_SET, PUBLIC_POLICY)]);
}

/// A refused request leaves the local goal as it is, records the receipt, and is not asked again while the goal
/// stands. A later switch is asked under its own ids.
#[test]
fn a_refused_put_leaves_the_local_goal_as_it_is_and_is_not_asked_again() {
    let (world, mut k) = with_world("refused");
    k.goals = vec![goal("goal:eat", 1), goal_when("goal:flee", 2, "agent:a.danger")];
    k.actions = vec![action("goal:eat"), action("goal:flee")];
    world.refuse();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:eat"), "the local goal stands");
    assert_eq!(world.submitted().len(), 1, "asked once");
    let refused = goal_command("refused", "agent:a", "goal:eat", "set", 1);
    assert_eq!(k.goal_receipts[&refused].status, Status::Rejected);
    assert_eq!(logged(&k, event::GOAL_PUT), vec![("goal:eat".into(), "rejected".into())]);
    k.step(2, 100).unwrap();
    assert_eq!(world.submitted().len(), 1, "not asked again while the goal stands");
    world.accept();
    danger(&mut k);
    k.step(3, 100).unwrap();
    assert_eq!(world.submitted().len(), 3, "the switch is asked under its own ids");
    // The world never held the goal it refused, so it refuses the cancellation too, as EDICT refuses an unknown
    // goal; the new goal is taken.
    let cancel = &k.goal_receipts[&goal_command("refused", "agent:a", "goal:eat", "cancel", 3)];
    assert_eq!((cancel.status, cancel.code), (Status::Rejected, Some(ErrorCode::UnknownReference)));
    assert_eq!(k.goal_receipts[&goal_command("refused", "agent:a", "goal:flee", "set", 3)].status, Status::Accepted);
}

/// A goal update is asked of the world through the provider contract (`request_goal_update`, addendum A11): `Some`
/// sets a goal, `None` cancels the actor's current one by name. Nothing is copied into the kernel's own record,
/// which changes only when the world commits and the actor perceives it. With no current goal there is nothing
/// to cancel: refused locally, nothing sent. An unknown world or actor is refused; what the world refuses comes
/// back as its receipt.
#[test]
fn a_goal_update_is_asked_of_the_world_and_a_cancel_without_a_goal_is_refused_locally() {
    let (mut world, mut k) = with_world("asked");
    let r = k.request_goal_update("tiny:world", "agent:a", Some("goal:eat"), "op:g:1").unwrap();
    assert_eq!(r.status, Status::Accepted);
    assert_eq!(world.submitted(), vec![("op:g:1".to_string(), set_goal("person:a", "goal:eat"))]);
    assert!(current(&k).is_none(), "a request is not a local copy");

    // The world commits the goal it took (the kernel has not stepped, so it has not perceived it). Cancelling
    // names the actor's current goal, which the world must hold.
    Advance::advance_to(&mut world, 1, 100).unwrap();
    k.agents.get_mut("agent:a").unwrap().current_goal = Some("goal:eat".into());
    assert_eq!(k.request_goal_update("tiny:world", "agent:a", None, "op:g:2").unwrap().status, Status::Accepted);
    assert_eq!(world.submitted()[1], ("op:g:2".to_string(), cancel_goal("person:a", "goal:eat")));
    assert_eq!(current(&k).as_deref(), Some("goal:eat"), "and still nothing is copied");

    // With no current goal there is nothing to cancel: refused locally, nothing sent.
    k.agents.get_mut("agent:a").unwrap().current_goal = None;
    assert_eq!(k.request_goal_update("tiny:world", "agent:a", None, "op:g:3").unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(world.submitted().len(), 2);

    // A goal the world does not hold cannot be cancelled there: the world's refusal is the answer.
    k.agents.get_mut("agent:a").unwrap().current_goal = Some("goal:never".into());
    let r = k.request_goal_update("tiny:world", "agent:a", None, "op:g:4").unwrap();
    assert_eq!((r.status, r.code), (Status::Rejected, Some(ErrorCode::UnknownReference)));

    assert_eq!(k.request_goal_update("nowhere", "agent:a", Some("goal:eat"), "op:x").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_goal_update("tiny:world", "agent:nobody", Some("goal:eat"), "op:y").unwrap_err().code, ErrorCode::UnknownReference);
    assert!(k.goal_receipts.is_empty(), "a host's request is answered to the host; the receipts kept are the kernel's own");
}

/// A world that does not declare the goals family (the reference graph world, a world of facts) is asked nothing:
/// the kernel's own goal is the record, as it always was. An actor with no world entity has no goals in the
/// world, and puts nothing to a world that owns them.
#[test]
fn with_a_world_that_owns_no_goals_nothing_is_put_to_it() {
    // The reference graph world, read-only here: anything put to it would come back refused and be recorded.
    let mut reference = ReferenceGraphWorld::new("world");
    reference.read_only = true;
    reference.add_route("settlement", "market", 2, true);
    let mut k = AnimusKernel::new(KernelConfig::new("reference", 1));
    k.goals = vec![goal("goal:eat", 1)];
    k.actions = vec![action("goal:eat")];
    let mut a = AgentRecord::new("agent:a", "trader");
    a.world_entity = Some(RecordRef::new("world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.register_provider(Box::new(reference)).unwrap();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:eat"), "the goal is selected as before");
    assert!(k.goal_receipts.is_empty(), "nothing was put to a world that owns no goals");

    // A world of facts that declares no goals family.
    let world = GoalWorld::without_goals();
    let mut k = AnimusKernel::new(KernelConfig::new("facts", 1));
    k.goals = vec![goal("goal:eat", 1)];
    k.actions = vec![action("goal:eat")];
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:eat"));
    assert!(world.submitted().is_empty());
    assert!(k.goal_receipts.is_empty());
    assert!(world.queries().iter().all(|q| q.get("kind").and_then(Value::as_str) != Some("goals")), "and asked nothing about goals");

    // An actor with no world entity beside the goals world: nothing is put for it.
    let (world, mut k) = with_world("noentity");
    k.create_agent(AgentRecord::new("agent:own", "trader")).unwrap();
    k.goals = vec![goal("goal:eat", 1)];
    k.actions = vec![action("goal:eat")];
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:own"].current_goal.as_deref(), Some("goal:eat"), "it pursues its goal as before");
    assert_eq!(world.submitted(), vec![(goal_command("noentity", "agent:a", "goal:eat", "set", 1), set_goal("person:a", "goal:eat"))]);
}

/// Observation mode issues no goal update, neither the kernel's own request nor a host's (V-003). The actor
/// still decides.
#[test]
fn observation_mode_issues_no_goal_update() {
    let (world, mut k) = with_world("watching");
    k.cfg.deployment_mode = DeploymentMode::Observation;
    k.goals = vec![goal("goal:eat", 1)];
    k.actions = vec![action("goal:eat")];
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:eat"), "the actor still decides");
    assert!(world.submitted().is_empty());
    assert!(k.goal_receipts.is_empty(), "nothing was issued, so nothing came back");
    assert_eq!(k.request_goal_update("tiny:world", "agent:a", Some("goal:eat"), "op:x").unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.request_goal_update("tiny:world", "agent:a", None, "op:y").unwrap_err().code, ErrorCode::NotAuthorised);
    assert!(world.submitted().is_empty());
}

// -------------------------------------------------- the world's committed goal is the actor's (A11)

/// What the world commits about the individual is the actor's goal (addendum A11): a `goal.set` for the actor's
/// world entity that names a goal the kernel has a definition for makes it the actor's current goal, from the
/// event's tick; the plan is marked for validation and the actor wakes. A name the kernel has no definition for
/// is not adopted (it cannot plan such a goal) and is logged as unknown. Another individual's goal is not the
/// actor's, and one the actor may not see writes nothing. Nothing is put to the world: its word is where the
/// goal came from.
#[test]
fn the_worlds_goal_set_is_the_actors_and_an_unknown_name_is_not_adopted() {
    let (world, mut k) = with_world("given");
    k.goals = vec![goal("goal:patrol", 1), goal("goal:rest", 1)];
    k.actions = vec![action("goal:patrol"), action("goal:rest")];
    k.start().unwrap();
    // The host gives the actor a goal through the world. The actor would not decide again until tick 50.
    world.at(1);
    world.publish_set("person:a", "goal:patrol");
    k.agents.get_mut("agent:a").unwrap().next_decision_tick = 50;
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    assert_eq!(k.agents["agent:a"].goal_since_tick, 1, "the event's tick");
    assert_eq!(logged(&k, event::GOAL_PROJECTED), vec![("goal:patrol".into(), "SET".into())]);
    assert_eq!(k.plans["agent:a"].goal_id, "goal:patrol", "woken: it planned for the goal the world gave it at the event's tick, not at 50");
    assert_eq!(k.agents["agent:a"].next_decision_tick, 2);
    assert!(world.submitted().is_empty(), "nothing is put: the goal came from the world");

    // A name the kernel has no definition for is not adopted: it cannot plan such a goal.
    world.at(2);
    world.publish_set("person:a", "goal:elsewhere");
    k.step(2, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    assert_eq!(logged(&k, event::GOAL_UNKNOWN), vec![("goal:elsewhere".into(), "SET".into())]);
    assert_eq!(logged(&k, event::GOAL_PROJECTED).len(), 1);

    // Another individual's goal is not the actor's.
    world.at(3);
    world.publish_set("person:z", "goal:rest");
    k.step(3, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    assert_eq!(logged(&k, event::GOAL_PROJECTED).len(), 1);

    // One the actor may not see writes nothing.
    world.at(4);
    world.publish_set_under("person:a", "goal:rest", "sealed");
    k.step(4, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    assert_eq!(logged(&k, event::GOAL_PROJECTED).len(), 1);
    assert_eq!(logged(&k, event::GOAL_UNKNOWN).len(), 1);
    assert!(world.submitted().is_empty());
}

/// The world's word is final for whether the actor still pursues a goal: `goal.completed`, `goal.expired` and
/// `goal.cancelled` for the actor's current goal clear it, mark the plan for validation and wake the actor. An
/// end for a goal that is not the actor's current one, or for another individual, writes nothing. Nothing is put
/// to the world: the world ended it.
#[test]
fn completed_expired_and_cancelled_goals_of_the_actor_clear_its_goal_and_wake_it() {
    let (mut world, mut k) = with_world("ended");
    k.goals = vec![goal_while("goal:patrol", 1, "duty", 500)];
    k.actions = vec![action("goal:patrol")];
    k.agents.get_mut("agent:a").unwrap().needs.insert("duty".into(), 1000);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    Advance::advance_to(&mut world, 1, 100).unwrap();
    k.step(2, 100).unwrap();
    assert_eq!(logged(&k, event::GOAL_PROJECTED), vec![("goal:patrol".into(), "SET".into())]);
    let mut projected = 1;
    for (tick, end, reason) in [(3, GoalWorld::complete as fn(&GoalWorld, &str, &str), "COMPLETED"), (5, GoalWorld::expire, "EXPIRED"), (7, GoalWorld::cancel, "CANCELLED")] {
        // The host gives the goal again through the world; the actor takes it up, and plans for it while its need
        // still asks for it.
        world.at(tick - 1);
        world.publish_set("person:a", "goal:patrol");
        k.step(tick - 1, 100).unwrap();
        assert_eq!(current(&k).as_deref(), Some("goal:patrol"), "taken up again at {}", tick - 1);
        projected += 1;
        assert!(k.plans["agent:a"].valid, "planned for");
        // The need no longer asks for the goal, so the kernel's own selection does not choose it again, and the
        // actor would not decide until 50: what follows is the world's doing.
        k.agents.get_mut("agent:a").unwrap().needs.insert("duty".into(), 0);
        k.agents.get_mut("agent:a").unwrap().next_decision_tick = 50;
        // The world ends it.
        world.at(tick);
        end(&world, "person:a", "goal:patrol");
        k.step(tick, 100).unwrap();
        assert_eq!(current(&k), None, "{reason}: the world's word is final");
        assert!(!k.plans["agent:a"].valid, "{reason}: the plan is marked for validation");
        assert_eq!(k.agents["agent:a"].next_decision_tick, tick + 1, "{reason}: woken, it decided at the event's tick, not at 50");
        projected += 1;
        assert_eq!(logged(&k, event::GOAL_PROJECTED).last(), Some(&("goal:patrol".to_string(), reason.to_string())));
        assert_eq!(logged(&k, event::GOAL_PROJECTED).len(), projected);
        assert_eq!(world.submitted().len(), 1, "nothing is put: the world ended it");
        k.agents.get_mut("agent:a").unwrap().needs.insert("duty".into(), 1000);
    }

    // An end for a goal of the actor that is not its current one moves no current goal, and is remembered as
    // ended: the actor's own selection will not choose it until the world sets it.
    world.at(8);
    world.publish_set("person:a", "goal:patrol");
    k.step(8, 100).unwrap();
    projected += 1;
    world.seed("person:a", "goal:other", "active");
    world.at(9);
    world.complete("person:a", "goal:other");
    k.step(9, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    projected += 1;
    assert_eq!(logged(&k, event::GOAL_PROJECTED).len(), projected);
    assert!(k.agents["agent:a"].ended_goals.contains("goal:other"));

    // Nor for another individual's.
    world.seed("person:z", "goal:patrol", "active");
    world.at(10);
    world.complete("person:z", "goal:patrol");
    k.step(10, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    assert_eq!(logged(&k, event::GOAL_PROJECTED).len(), projected);
}

/// In the same-tick profile, without a world of its own, the projection is written from the events the
/// composition delivers at B4, as the other projections are.
#[test]
fn in_the_same_tick_profile_the_projection_is_written_from_the_delivered_events() {
    let mut k = AnimusKernel::new(KernelConfig::new("same_tick", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.goals = vec![goal("goal:patrol", 1)];
    k.actions = vec![action("goal:patrol")];
    assert!(k.provider_mut("tiny:world").is_none(), "no world of its own");
    let ev = |seq: u64, tick: Tick, event_type: &str, name: &str| Event {
        event_id: format!("edict:ev:{seq}"),
        source: "edict:world".into(),
        sequence: seq,
        tick,
        event_type: event_type.into(),
        actor_id: None,
        subject_ids: vec!["person:a".into()],
        payload: record("person:a", name, "active").payload(),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    DecisionCollector::observe_events(&mut k, &[ev(1, 1, world::GOAL_SET, "goal:patrol").into()]).unwrap();
    assert_eq!((current(&k).as_deref(), k.agents["agent:a"].goal_since_tick), (Some("goal:patrol"), 1));
    DecisionCollector::observe_events(&mut k, &[ev(2, 2, world::GOAL_COMPLETED, "goal:patrol").into()]).unwrap();
    assert_eq!(current(&k), None);
    assert_eq!(logged(&k, event::GOAL_PROJECTED), vec![("goal:patrol".into(), "SET".into()), ("goal:patrol".into(), "COMPLETED".into())]);
}

// ------------------------------------------------------ the snapshot beside the stream (spec 6.3)

/// A kernel restored beside a world that already holds its actors' goals takes up the active one from the world's
/// answer to `SharedQuery::Goals` (spec 6.3: the snapshot beside the stream): when the world is registered after
/// the restore, when the restore follows the registration, and when an actor is created while such a world is
/// registered. The first active goal the kernel has a definition for becomes the actor's when it has none; a
/// goal the kernel already holds is kept; an active goal it has no definition for is not taken up (it cannot plan
/// it). Where the kernel's observer may not read the answer, nothing is written, and a world that owns no goals
/// is asked nothing. Nothing is put to the world, and nothing is logged: it is where the stream starts.
#[test]
fn a_kernel_restored_beside_its_world_takes_up_the_active_goal_the_world_holds() {
    let mut k = AnimusKernel::new(KernelConfig::new("beside", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.create_agent(AgentRecord::new("agent:own", "trader")).unwrap();
    let snapshot = k.export_snapshot();
    let world = GoalWorld::new();
    // A completed goal sorts before the active one: the status decides, not the order.
    world.seed("person:a", "goal:done", "completed");
    world.seed("person:a", "goal:patrol", "active");
    world.seed("person:z", "goal:other", "active");
    world.seed("person:u", "goal:alien", "active");
    let goals = || vec![goal("goal:done", 1), goal("goal:other", 1), goal("goal:patrol", 1)];

    // Restored first, then the world registered.
    let mut restored = AnimusKernel::new(KernelConfig::new("beside", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    restored.goals = goals();
    assert!(restored.agents["agent:a"].current_goal.is_none());
    restored.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    assert_eq!(restored.agents["agent:a"].current_goal.as_deref(), Some("goal:patrol"), "the first active goal, as the world keeps it");
    assert!(restored.agents["agent:own"].current_goal.is_none(), "an actor with no world entity has no goals in the world");
    assert!(restored.filter_events(Some("agent:a"), Some(event::GOAL_PROJECTED)).is_empty(), "nothing is logged: it is where the stream starts");
    assert!(world.submitted().is_empty(), "nothing is put");
    assert_eq!(restored.goal_receipts.is_empty(), true);
    assert_eq!(world.queries().iter().filter(|q| q.get("kind").and_then(Value::as_str) == Some("goals")).cloned().collect::<Vec<_>>(), vec![SharedQuery::Goals { holder: "person:a".into(), name: None }.to_value()]);

    // Registered first, then restored: the same. (The goal definitions are content the host loads before it
    // restores: a goal is taken up only among those the kernel knows.)
    let mut other = AnimusKernel::new(KernelConfig::new("beside", 1));
    other.goals = goals();
    other.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    other.restore_snapshot(&snapshot).unwrap();
    assert_eq!(other.agents["agent:a"].current_goal.as_deref(), Some("goal:patrol"));

    // An actor created while such a world is registered takes up its goal too.
    other.create_agent(actor("agent:late", "z")).unwrap();
    assert_eq!(other.agents["agent:late"].current_goal.as_deref(), Some("goal:other"));

    // An active goal the kernel has no definition for is not taken up: it cannot plan it.
    other.create_agent(actor("agent:alien", "u")).unwrap();
    assert!(other.agents["agent:alien"].current_goal.is_none());

    // A goal the kernel already holds is kept: the world's answer does not replace it.
    let mut keeps = AnimusKernel::new(KernelConfig::new("beside", 1));
    keeps.goals = goals();
    keeps.restore_snapshot(&snapshot).unwrap();
    keeps.agents.get_mut("agent:a").unwrap().current_goal = Some("goal:done".into());
    keeps.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    assert_eq!(keeps.agents["agent:a"].current_goal.as_deref(), Some("goal:done"));

    // Where the kernel's observer may not read the answer, it is empty and nothing is written.
    let mut blind = AnimusKernel::new(KernelConfig::new("beside", 1));
    blind.goals = goals();
    blind.restore_snapshot(&snapshot).unwrap();
    blind.register_nexus_provider(Box::new(world.clone()), Observer::scoped("animus", &[PUBLIC_POLICY])).unwrap();
    assert!(blind.agents["agent:a"].current_goal.is_none());

    // A world that owns no goals is asked nothing.
    let mut facts = AnimusKernel::new(KernelConfig::new("beside", 1));
    facts.goals = goals();
    facts.restore_snapshot(&snapshot).unwrap();
    let facts_world = GoalWorld::without_goals();
    facts.register_nexus_provider(Box::new(facts_world.clone()), Observer::unrestricted("animus")).unwrap();
    assert!(facts.agents["agent:a"].current_goal.is_none());
    assert!(facts_world.queries().iter().all(|q| q.get("kind").and_then(Value::as_str) != Some("goals")));
}

/// A goal the world ended stays ended for that actor until the world sets it again (NEXUS 7: the world's word is
/// final): the kernel's own selection does not choose it again, however much the need asks, nothing more is put,
/// and the actor's record remembers it across a snapshot.
#[test]
fn a_goal_the_world_ended_is_not_selected_again_until_the_world_sets_it() {
    let (mut world, mut k) = with_world("ended2");
    k.goals = vec![goal_while("goal:patrol", 1, "duty", 500)];
    k.actions = vec![action("goal:patrol")];
    k.agents.get_mut("agent:a").unwrap().needs.insert("duty".into(), 1000);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    Advance::advance_to(&mut world, 1, 100).unwrap();
    k.step(2, 100).unwrap();
    // The world completes it while the need still asks for it.
    world.at(3);
    world.complete("person:a", "goal:patrol");
    k.step(3, 100).unwrap();
    assert_eq!(current(&k), None);
    assert!(k.agents["agent:a"].ended_goals.contains("goal:patrol"), "remembered as ended");
    // The next decision, need asking: not chosen again, nothing put.
    k.agents.get_mut("agent:a").unwrap().next_decision_tick = 4;
    k.step(4, 100).unwrap();
    assert_eq!(current(&k), None, "an ended goal is not the actor's again by its own choice");
    assert_eq!(world.submitted().len(), 1, "nothing more is put");
    // Remembered across a snapshot.
    let snap = k.export_snapshot();
    let mut again = AnimusKernel::new(KernelConfig::new("ended2", 1));
    again.restore_snapshot(&snap).unwrap();
    assert!(again.agents["agent:a"].ended_goals.contains("goal:patrol"));
    // The world sets it again: pursued again.
    world.at(5);
    world.publish_set("person:a", "goal:patrol");
    k.step(5, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
    assert!(k.agents["agent:a"].ended_goals.is_empty());
    // And once more: expired, then a decision with the need asking does not take it back.
    world.at(6);
    world.expire("person:a", "goal:patrol");
    k.step(6, 100).unwrap();
    k.agents.get_mut("agent:a").unwrap().next_decision_tick = 7;
    k.step(7, 100).unwrap();
    assert_eq!(current(&k), None);
    assert_eq!(world.submitted().len(), 1);
}

/// A goal the actor left for another is still its own to choose: the world's `goal.cancelled` for the put the
/// kernel made when the actor left it is the record of that choice, not the world's word against the goal. The
/// actor goes back and forth as its reasons do, each time through the world, and the goal it returns to is set
/// there again.
#[test]
fn a_goal_the_actor_left_for_another_is_its_own_to_take_up_again() {
    let (mut world, mut k) = with_world("return");
    k.goals = vec![goal("goal:eat", 1), goal_when("goal:flee", 2, "agent:a.danger")];
    k.actions = vec![action("goal:eat"), action("goal:flee")];
    k.start().unwrap();
    let mut tick = 0;
    for round in 1..=3 {
        for (in_danger, goal, left) in [(false, "goal:eat", "goal:flee"), (true, "goal:flee", "goal:eat")] {
            tick += 1;
            believes_danger(&mut k, in_danger, tick);
            k.step(tick, 100).unwrap();
            assert_eq!(current(&k).as_deref(), Some(goal), "round {round}: taken up at {tick}");
            assert!(k.goal_receipts.contains_key(&goal_command("return", "agent:a", goal, "set", tick)), "round {round}: put to the world");
            // The world commits both puts, and the actor perceives them.
            Advance::advance_to(&mut world, tick, 100).unwrap();
            tick += 1;
            k.step(tick, 100).unwrap();
            assert_eq!(current(&k).as_deref(), Some(goal));
            assert!(k.agents["agent:a"].ended_goals.is_empty(), "round {round}: nobody ended a goal");
            let left_status = world.records().into_iter().find(|r| r.name == left).map(|r| r.status);
            assert!(left_status.map_or(round == 1, |s| s == "cancelled"), "round {round}: the world holds the one left as cancelled");
        }
    }
    assert_eq!(logged(&k, event::GOAL_PROJECTED).iter().filter(|(_, r)| r == "CANCELLED").count(), 5, "each goal left is still projected");
}

/// The same over a save: the goal is left, the kernel is saved and loaded, and only then does the world commit the
/// cancel. The loaded kernel knows the put for its own.
#[test]
fn a_goal_left_before_a_save_is_taken_up_again_after_the_load() {
    let (mut world, mut k) = with_world("saved");
    let content = |k: &mut AnimusKernel| {
        k.goals = vec![goal("goal:eat", 1), goal_when("goal:flee", 2, "agent:a.danger")];
        k.actions = vec![action("goal:eat"), action("goal:flee")];
    };
    content(&mut k);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    Advance::advance_to(&mut world, 1, 100).unwrap();
    k.step(2, 100).unwrap();
    believes_danger(&mut k, true, 3);
    k.step(3, 100).unwrap();
    assert_eq!(current(&k).as_deref(), Some("goal:flee"));
    let snapshot = k.export_snapshot();
    drop(k);
    assert!(!world.events().iter().any(|e| e.event_type == world::GOAL_CANCELLED), "not committed before the save");
    Advance::advance_to(&mut world, 3, 100).unwrap();

    let mut again = AnimusKernel::new(KernelConfig::new("saved", 1));
    content(&mut again);
    again.restore_snapshot(&snapshot).unwrap();
    again.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    again.start().unwrap();
    again.step(4, 100).unwrap();
    assert_eq!(logged(&again, event::GOAL_PROJECTED).iter().filter(|(g, r)| g == "goal:eat" && r == "CANCELLED").count(), 1, "perceived after the load");
    assert!(again.agents["agent:a"].ended_goals.is_empty());
    believes_danger(&mut again, false, 5);
    again.step(5, 100).unwrap();
    assert_eq!(current(&again).as_deref(), Some("goal:eat"));
}

/// A cancel that is not the put the kernel made when this actor left this goal is somebody else's word, and final
/// until the world sets the goal again (NEXUS 7): one that names no operation, the host's own, the kernel's put
/// for another actor, and what a rule of the world does in answer to the actor's own `set`, which carries that
/// put's id.
#[test]
fn a_goal_somebody_else_cancelled_is_not_taken_up_again() {
    let others = [
        None,
        Some("host:op:7".to_string()),
        Some(goal_command("others", "agent:b", "goal:patrol", "cancel", 1)),
        Some(goal_command("others", "agent:a", "goal:patrol", "set", 1)),
        Some(format!("{}:again", goal_command("others", "agent:a", "goal:patrol", "cancel", 1))),
    ];
    for operation in others {
        let (mut world, mut k) = with_world("others");
        k.goals = vec![goal_while("goal:patrol", 1, "duty", 500)];
        k.actions = vec![action("goal:patrol")];
        k.agents.get_mut("agent:a").unwrap().needs.insert("duty".into(), 1000);
        k.start().unwrap();
        k.step(1, 100).unwrap();
        Advance::advance_to(&mut world, 1, 100).unwrap();
        k.step(2, 100).unwrap();
        assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
        world.at(3);
        match &operation {
            Some(id) => world.cancel_for("person:a", "goal:patrol", id),
            None => world.cancel("person:a", "goal:patrol"),
        }
        for tick in 3..=5 {
            k.agents.get_mut("agent:a").unwrap().next_decision_tick = tick;
            k.step(tick, 100).unwrap();
            assert_eq!(current(&k), None, "{operation:?}: not taken up again at {tick}");
        }
        assert!(k.agents["agent:a"].ended_goals.contains("goal:patrol"), "{operation:?}: remembered as ended");
        assert_eq!(world.submitted().len(), 1, "{operation:?}: nothing more is put");
    }
}

/// When the world ends a goal as the actor leaves it, the world's word stands, whichever of the two is committed
/// first: the actor's own cancel neither ends the goal for the actor nor takes back that it was ended.
#[test]
fn a_goal_the_world_ended_as_the_actor_left_it_stays_ended() {
    for world_first in [true, false] {
        let (mut world, mut k) = with_world("crossed");
        k.goals = vec![goal("goal:eat", 1), goal_when("goal:flee", 2, "agent:a.danger")];
        k.actions = vec![action("goal:eat"), action("goal:flee")];
        k.start().unwrap();
        k.step(1, 100).unwrap();
        Advance::advance_to(&mut world, 1, 100).unwrap();
        k.step(2, 100).unwrap();
        believes_danger(&mut k, true, 3);
        k.step(3, 100).unwrap();
        assert_eq!(current(&k).as_deref(), Some("goal:flee"));
        world.at(3);
        if world_first {
            world.complete("person:a", "goal:eat");
        }
        Advance::advance_to(&mut world, 3, 100).unwrap();
        if !world_first {
            world.complete("person:a", "goal:eat");
        }
        k.step(4, 100).unwrap();
        assert_eq!(k.agents["agent:a"].ended_goals.iter().collect::<Vec<_>>(), vec!["goal:eat"], "world first: {world_first}");
        believes_danger(&mut k, false, 5);
        k.step(5, 100).unwrap();
        assert_ne!(current(&k).as_deref(), Some("goal:eat"), "world first: {world_first}: not the actor's to take back");
        // Until the world sets it.
        world.at(6);
        world.publish_set("person:a", "goal:eat");
        k.step(6, 100).unwrap();
        assert_eq!(current(&k).as_deref(), Some("goal:eat"));
        assert!(k.agents["agent:a"].ended_goals.is_empty());
    }
}

/// Through the composition, the way a session runs, a goal the actor left is taken up again just the same: the
/// cancel is an intent the composition submits at B3, and the event that comes back names it.
#[test]
fn through_the_composition_a_goal_the_actor_left_is_taken_up_again() {
    let mut world = GoalWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("composedr", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.goals = vec![goal("goal:eat", 1), goal_when("goal:flee", 2, "agent:a.danger")];
    k.actions = vec![action("goal:eat"), action("goal:flee")];
    k.start().unwrap();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:composedr".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:r", &slots, &[&world]).unwrap();
    let mut taken_up = Vec::new();
    for tick in 1..=12 {
        // Two ticks of danger after every two without.
        believes_danger(&mut k, (tick - 1) / 2 % 2 == 1, tick);
        comp.step_tick(&mut world, Some(&mut k), None, &Observer::unrestricted("coord"), tick, 100).unwrap();
        let now = current(&k).unwrap_or_default();
        if taken_up.last() != Some(&now) {
            taken_up.push(now);
        }
    }
    assert_eq!(taken_up, ["goal:eat", "goal:flee", "goal:eat", "goal:flee", "goal:eat", "goal:flee"]);
    assert!(k.agents["agent:a"].ended_goals.is_empty());
    assert_eq!(world.events().iter().filter(|e| e.event_type == world::GOAL_CANCELLED).count(), 5, "each goal left was cancelled in the world");
}

/// Through the composition (no world of the kernel's own) a goal the kernel selects for an actor is returned as a
/// `core:set_goal` intent for B3, under the actor's world entity, and the world's receipt is handed back and
/// recorded (NEXUS §7, §11).
#[test]
fn through_the_composition_a_selected_goal_reaches_the_world_as_an_intent_at_b3() {
    let mut world = GoalWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("composedg", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.goals = vec![goal_while("goal:patrol", 1, "duty", 500)];
    k.actions = vec![action("goal:patrol")];
    k.agents.get_mut("agent:a").unwrap().needs.insert("duty".into(), 1000);
    k.start().unwrap();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:composedg".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:g", &slots, &[&world]).unwrap();
    comp.step_tick(&mut world, Some(&mut k), None, &Observer::unrestricted("coord"), 1, 100).unwrap();
    let id = format!("{}:goal:{}:{}:set:{}", "composedg", "agent:a", "goal:patrol", 1);
    let puts: Vec<_> = world.submitted().into_iter().filter(|(op, _)| op == &id).collect();
    assert_eq!(puts.len(), 1, "the selected goal reached the world at B3: {:?}", world.submitted());
    assert_eq!(puts[0].1.get("individual").and_then(Value::as_str), Some("person:a"));
    assert_eq!(puts[0].1.get("name").and_then(Value::as_str), Some("goal:patrol"));
    assert_eq!(k.goal_receipts[&id].status, Status::Accepted, "the composition handed the receipt back");
    assert_eq!(current(&k).as_deref(), Some("goal:patrol"));
}
