//! BA-CAR-001 AN-06.T3 ("Concurrent activities do not exceed shared resource or execution constraints"), the half
//! that is the world's: NEXUS 13 "Reserve resources at their authoritative owner. Use stable resource order or an
//! atomic bundle. Include reservation ID, intent, owner, quantity, expiry, and lease epoch." When a world the
//! kernel is registered with takes reservations, the kernel asks it for each one an action requires, through the
//! provider contract, and releases them when the intent ends. Alone, its own capacities decide. Either way what it
//! holds is in the snapshot (spec 17: "... execution epochs, reservations, and outstanding operation identifiers").

use animus::kernel::{AnimusKernel, HeldReservation, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef, TemporalConstraint};
use animus::nexus_world::NexusWorld;
use animus::types::{ActionIntent, ActionOutcome, AgentRecord, IntentStatus};
use animus::vocabulary::event;
use animus::world_provider::{event as world_event, ProviderInfo, ReferenceGraphWorld, WorldProvider, WorldSnapshot};
use nexus::provider::ProjectionPage;
use nexus::{cap, ErrorCode, Event, Frontier, NexusError, Observer, Provider, Receipt, Reservation, ReservationProvider, Result, Revision, ServiceDescriptor, Status, Tick, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn goal(id: &str, desired: &str) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: BTreeMap::from([(desired.to_string(), Value::Bool(true))]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::new(),
        terms: Vec::new(),
    }
}

fn action(id: &str, reservations: &[&str], effect: &str) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: BTreeMap::new(),
        predicted_effects: BTreeMap::from([(effect.to_string(), Value::Bool(true))]),
        cost: 1,
        duration_ticks: 5,
        required_capabilities: BTreeSet::new(),
        required_reservations: reservations.iter().map(|s| (*s).into()).collect(),
        interruptible: true,
        parameters: Vec::new(),
    }
}

/// Two smiths who each want to forge a blade, which takes the bellows and the anvil (named out of order).
fn smithy(instance: &str) -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new(instance, 2));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:smith1", "smith")).unwrap();
    k.create_agent(AgentRecord::new("agent:smith2", "smith")).unwrap();
    content(&mut k);
    k
}

fn content(k: &mut AnimusKernel) {
    k.goals.push(goal("goal:forge", "blade.forged"));
    k.actions.push(action("hammer_blade", &["forge.bellows", "forge.anvil"], "blade.forged"));
}

fn step_once(k: &mut AnimusKernel) {
    let next = k.tick() + 1;
    k.step(next, 100).unwrap();
}

fn open(k: &AnimusKernel) -> Vec<ActionIntent> {
    k.intents.values().filter(|i| !i.status.is_terminal()).cloned().collect()
}

fn outcome(intent_id: &str, status: IntentStatus) -> ActionOutcome {
    ActionOutcome { executor_id: None, execution_epoch: None, intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status, completion_tick: 1, effects: Value::Null, event_refs: Vec::new(), reason_code: "DONE".into() }
}

/// The world tells an agent its blade is forged, so it wants the forge no more.
fn done(k: &mut AnimusKernel, agent: &str) {
    let tick = k.tick();
    k.push_observation(animus::beliefs::Observation { recipient: agent.into(), subject: "blade".into(), predicate: "forged".into(), value: Value::Bool(true), tick, source: "world".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
}

fn conflicts(k: &AnimusKernel) -> Vec<(String, String)> {
    k.filter_events(None, Some(event::RESERVATION_CONFLICT)).iter().map(|e| (e.entity.clone(), e.correlation_id.clone())).collect()
}

// ------------------------------------------------------------------------------------- a world that takes them

#[derive(Default)]
struct Ledger {
    capacity: BTreeMap<String, usize>,
    held: BTreeMap<String, Reservation>,
    asked: Vec<Reservation>,
    released: Vec<(String, u64)>,
}

impl Ledger {
    fn acquire(&mut self, req: &Reservation) -> Result<Receipt> {
        self.asked.push(req.clone());
        let taken = self.held.values().filter(|h| h.resource == req.resource).count();
        if taken >= self.capacity.get(&req.resource).copied().unwrap_or(0) {
            return Err(NexusError::new(ErrorCode::InsufficientResource, format!("{} is taken", req.resource)));
        }
        self.held.insert(req.reservation_id.clone(), req.clone());
        Ok(Receipt::new(&req.reservation_id, Status::Completed))
    }
    fn release(&mut self, reservation_id: &str, lease_epoch: u64) -> Result<Receipt> {
        self.released.push((reservation_id.to_string(), lease_epoch));
        let held = self.held.get(reservation_id).ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, reservation_id))?;
        if held.lease_epoch != lease_epoch {
            return Err(NexusError::new(ErrorCode::NotAuthorised, "another epoch acquired it"));
        }
        self.held.remove(reservation_id);
        Ok(Receipt::new(&format!("{reservation_id}:release"), Status::Completed))
    }
}

/// A world as the kernel's own provider trait: it owns the forge's resources and takes reservations.
#[derive(Clone)]
struct Depot(Arc<Mutex<Ledger>>);

impl Depot {
    fn new(capacity: &[(&str, usize)]) -> Self {
        Depot(Arc::new(Mutex::new(Ledger { capacity: capacity.iter().map(|(r, n)| (r.to_string(), *n)).collect(), ..Ledger::default() })))
    }
}

impl WorldProvider for Depot {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "prov:depot".into(), read_only: false, supports_cancel: false, authority_scopes: vec![nexus::ownership::family::RESOURCES.into()] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "r0".into(), cursor: 0, watermark: 1000, facts: vec![] })
    }
    fn watermark(&self) -> Tick {
        1000
    }
    fn poll_events(&self, _after_cursor: u64, _limit: usize) -> Result<Vec<Event>> {
        Ok(Vec::new())
    }
    fn query(&self, _query: &Value) -> Result<Value> {
        Ok(Value::Null)
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "no commands"))
    }
    fn status(&self, command_id: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::UnknownReference, command_id))
    }
    fn takes_reservations(&self) -> bool {
        true
    }
    fn acquire_reservation(&mut self, req: &Reservation) -> Result<Receipt> {
        self.0.lock().unwrap().acquire(req)
    }
    fn release_reservation(&mut self, reservation_id: &str, lease_epoch: u64) -> Result<Receipt> {
        self.0.lock().unwrap().release(reservation_id, lease_epoch)
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}

/// NEXUS 13, through the kernel's tick: each reservation an action requires is asked of the world that owns the
/// resources, in stable resource order, with the six things the contract names; a bundle the world cannot grant
/// whole is given back; and the intent's end releases what it held, under the epoch that acquired it.
#[test]
fn the_kernel_asks_the_world_that_owns_the_resources_for_each_reservation_and_releases_them() {
    let mut k = smithy("an06-world");
    // The world has two anvils and one pair of bellows. The kernel's own capacities say otherwise, and are not the
    // authority while a world is.
    let depot = Depot::new(&[("forge.anvil", 2), ("forge.bellows", 1)]);
    k.register_provider(Box::new(depot.clone())).unwrap();
    k.resource_capacities.insert("forge.anvil".into(), 0);
    k.resource_capacities.insert("forge.bellows".into(), 5);

    step_once(&mut k);
    let running = open(&k);
    assert_eq!(running.len(), 1, "one pair of bellows, one smith at work");
    let intent = &running[0];
    assert_eq!(intent.agent_id, "agent:smith1");
    {
        let ledger = depot.0.lock().unwrap();
        // Smith 1: anvil then bellows (stable order, whatever order the action names them in), both granted.
        // Smith 2: the anvil granted, the bellows refused, the anvil given back.
        let asked: Vec<(&str, &str, &str)> = ledger.asked.iter().map(|r| (r.owner.as_str(), r.resource.as_str(), r.intent_id.as_str())).collect();
        assert_eq!(
            asked,
            vec![
                ("agent:smith1", "forge.anvil", intent.intent_id.as_str()),
                ("agent:smith1", "forge.bellows", intent.intent_id.as_str()),
                ("agent:smith2", "forge.anvil", "intent.2"),
                ("agent:smith2", "forge.bellows", "intent.2"),
            ]
        );
        let first = &ledger.asked[0];
        assert_eq!(first.reservation_id, "an06-world/res.1", "an id of the kernel's own instance");
        assert_eq!((first.quantity, first.expiry_tick, first.lease_epoch), (1, intent.deadline_tick, intent.execution_epoch), "quantity, expiry and lease epoch");
        assert_eq!(ledger.released, vec![(ledger.asked[2].reservation_id.clone(), ledger.asked[2].lease_epoch)], "the half of smith 2's bundle the world had granted");
        assert_eq!(ledger.held.keys().cloned().collect::<Vec<_>>(), intent.reservations, "the world holds what the intent records, and no more");
    }
    assert_eq!(intent.reservations.len(), 2);
    assert_eq!(conflicts(&k), vec![("agent:smith2".to_string(), "hammer_blade".to_string())]);
    let held: Vec<&HeldReservation> = k.active_reservations.values().collect();
    assert_eq!(held.len(), 2);
    assert!(held.iter().all(|h| h.provider.as_deref() == Some("prov:depot") && h.reservation.intent_id == intent.intent_id && h.reservation.owner == "agent:smith1"));

    // The intent ends: both go back to the world under the epoch that acquired them, and smith 2 gets its turn.
    k.take_dispatched();
    assert!(k.apply_outcome(outcome(&intent.intent_id, IntentStatus::Committed)).unwrap());
    assert!(k.active_reservations.is_empty());
    {
        let ledger = depot.0.lock().unwrap();
        assert!(ledger.held.is_empty());
        assert_eq!(ledger.released.len(), 3);
        assert!(ledger.released[1..].iter().all(|(_, epoch)| *epoch == intent.execution_epoch));
    }
    done(&mut k, "agent:smith1");
    step_once(&mut k);
    let next: Vec<ActionIntent> = open(&k).into_iter().filter(|i| i.agent_id == "agent:smith2").collect();
    assert_eq!(next.len(), 1);
    assert_eq!(depot.0.lock().unwrap().held.values().map(|r| r.owner.as_str()).collect::<BTreeSet<_>>(), BTreeSet::from(["agent:smith2"]));
}

/// The same, with the kernel alone: its own capacities are the limit, the record it keeps of each reservation is
/// the same record, and a bundle is all or nothing.
#[test]
fn alone_the_kernels_own_capacities_decide() {
    let mut k = smithy("an06-alone");
    k.resource_capacities.insert("forge.anvil".into(), 2);
    k.resource_capacities.insert("forge.bellows".into(), 1);
    step_once(&mut k);
    let running = open(&k);
    assert_eq!(running.len(), 1);
    assert_eq!(conflicts(&k), vec![("agent:smith2".to_string(), "hammer_blade".to_string())]);
    let held: Vec<(&str, &str, &str, Option<&str>)> = k.active_reservations.values().map(|h| (h.reservation.resource.as_str(), h.reservation.owner.as_str(), h.reservation.intent_id.as_str(), h.provider.as_deref())).collect();
    assert_eq!(held, vec![("forge.anvil", "agent:smith1", "intent.1", None), ("forge.bellows", "agent:smith1", "intent.1", None)], "nothing of smith 2's refused bundle is held");
    assert_eq!(k.reservations_on("forge.anvil").len(), 1);
    assert!(k.apply_outcome(outcome("intent.1", IntentStatus::Failed)).unwrap());
    assert!(k.active_reservations.is_empty(), "a failed intent releases too");
}

/// The reference graph world as the authority, when it is told to be (a stock is a place's resource: `forge.anvil`
/// is the anvil at the forge): it reserves from its stock, says so in its own events, and refuses what it has not.
#[test]
fn the_reference_world_grants_reservations_from_its_stock_when_it_is_the_authority() {
    let mut k = smithy("an06-reference");
    let mut world = ReferenceGraphWorld::new("prov:world").with_reservation_authority();
    world.add_location("forge");
    world.set_stock("forge", "anvil", 2);
    world.set_stock("forge", "bellows", 1);
    k.register_provider(Box::new(world)).unwrap();
    step_once(&mut k);
    let running = open(&k);
    assert_eq!(running.len(), 1);
    assert_eq!(conflicts(&k), vec![("agent:smith2".to_string(), "hammer_blade".to_string())]);
    assert!(k.active_reservations.values().all(|h| h.provider.as_deref() == Some("prov:world")));
    // What the world committed: two reservations for smith 1, one for smith 2 and its release.
    let seen = |k: &mut AnimusKernel, kind: &str| k.provider_mut("prov:world").unwrap().poll_events(0, 100).unwrap().iter().filter(|e| e.event_type == kind).count();
    assert_eq!((seen(&mut k, world_event::RESOURCE_RESERVED), seen(&mut k, world_event::RESOURCE_RELEASED)), (3, 1));
    assert!(k.apply_outcome(outcome(&running[0].intent_id, IntentStatus::Committed)).unwrap());
    assert_eq!(seen(&mut k, world_event::RESOURCE_RELEASED), 3);

    // A reference world that was not made the authority is asked nothing: the kernel's capacities stand.
    let mut k = smithy("an06-reference-off");
    let mut world = ReferenceGraphWorld::new("prov:world");
    world.add_location("forge");
    k.register_provider(Box::new(world)).unwrap();
    step_once(&mut k);
    assert_eq!(open(&k).len(), 2, "no stock and no limit of the kernel's own: both smiths work");
    assert!(k.active_reservations.values().all(|h| h.provider.is_none()));
    assert_eq!(k.provider_mut("prov:world").unwrap().poll_events(0, 100).unwrap().len(), 0);
}

// ---------------------------------------------------------------------------- a world behind the NEXUS contract

struct Yard;

impl Provider for Yard {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("yard:world", "yard", "1");
        d.authority_scopes = vec![nexus::ownership::family::RESOURCES.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::RESERVATION_ACQUIRE.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&Frontier>, _q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        Ok(ProjectionPage { frontier: self.get_frontier("world")?, items: vec![] })
    }
    fn read_events(&self, _scope: &str, _after: nexus::Cursor, through: Option<nexus::Cursor>, _filter: &nexus::EventFilter, _o: &Observer, _limit: usize) -> Result<nexus::provider::EventPage> {
        Ok(nexus::provider::EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("world")? })
    }
}

struct YardReservations(Ledger);

impl ReservationProvider for YardReservations {
    fn acquire_reservation(&mut self, req: Reservation) -> Result<Receipt> {
        self.0.acquire(&req)
    }
    fn release_reservation(&mut self, reservation_id: &str, lease_epoch: u64) -> Result<Receipt> {
        self.0.release(reservation_id, lease_epoch)
    }
}

/// A world reached through NEXUS's provider contract takes reservations through NEXUS's reservation contract
/// (`nexus::ReservationProvider`, the `reservation.acquire` capability): the adapter hands each request on as it is.
#[test]
fn a_world_behind_the_nexus_contract_is_asked_through_the_reservation_contract() {
    let mut k = smithy("an06-nexus");
    let ledger = Rc::new(RefCell::new(YardReservations(Ledger { capacity: BTreeMap::from([("forge.anvil".to_string(), 1), ("forge.bellows".to_string(), 1)]), ..Ledger::default() })));
    let handle: Rc<RefCell<dyn ReservationProvider>> = ledger.clone();
    let world = NexusWorld::new(Box::new(Yard), Observer::unrestricted("animus")).with_reservations(handle);
    assert!(world.takes_reservations());
    k.register_provider(Box::new(world)).unwrap();
    step_once(&mut k);
    let running = open(&k);
    assert_eq!(running.len(), 1);
    assert_eq!(ledger.borrow().0.held.len(), 2);
    assert!(k.active_reservations.values().all(|h| h.provider.as_deref() == Some("yard:world")));
    assert!(k.apply_outcome(outcome(&running[0].intent_id, IntentStatus::Committed)).unwrap());
    assert!(ledger.borrow().0.held.is_empty());

    // Without the reservation contract the adapter takes none, whatever the descriptor says.
    assert!(!NexusWorld::new(Box::new(Yard), Observer::unrestricted("animus")).takes_reservations());
}

// ------------------------------------------------------------------------------------------------- the snapshot

/// Spec 17: "A kernel snapshot must contain ... reservations ...". What the kernel holds, the limits it was given,
/// the counter its reservation ids come from and the temporal constraints a plan is checked against (AN-06.T1) all
/// survive a save: the restored kernel refuses and grants exactly as the one that was never interrupted.
#[test]
fn reservations_capacities_and_temporal_constraints_survive_a_restore() {
    let mut k = smithy("an06-save");
    k.resource_capacities.insert("forge.anvil".into(), 1);
    k.scope_capacities.insert("forge_floor".into(), 1);
    k.set_goal_temporal("goal:forge", TemporalConstraint { earliest_tick: Some(1), deadline_tick: Some(60) });
    k.set_agent_goal_temporal("agent:smith2", "goal:forge", TemporalConstraint { earliest_tick: None, deadline_tick: Some(50) });
    step_once(&mut k);
    assert_eq!(open(&k).len(), 1);
    assert_eq!(k.active_reservations.len(), 2);

    let snapshot = k.export_snapshot();
    let mut r = AnimusKernel::new(KernelConfig::new("an06-save", 2));
    r.start().unwrap();
    content(&mut r);
    r.restore_snapshot(&snapshot).unwrap();
    assert_eq!(r.active_reservations, k.active_reservations);
    assert_eq!(r.resource_capacities, k.resource_capacities);
    assert_eq!(r.scope_capacities, k.scope_capacities);
    assert_eq!(r.goal_temporal_constraints, k.goal_temporal_constraints);
    assert_eq!(r.agent_goal_temporal_constraints, k.agent_goal_temporal_constraints);
    assert_eq!(r.temporal_constraint_for("agent:smith2", "goal:forge"), Some(TemporalConstraint { earliest_tick: None, deadline_tick: Some(50) }));
    assert_eq!(r.state_hash(), k.state_hash());

    // Both go on: smith 2 is refused the anvil in both, then smith 1's intent ends and smith 2's reservations take
    // the same ids in both.
    for kernel in [&mut k, &mut r] {
        step_once(kernel);
        assert_eq!(conflicts(kernel).last(), Some(&("agent:smith2".to_string(), "hammer_blade".to_string())));
        kernel.take_dispatched();
        assert!(kernel.apply_outcome(outcome("intent.1", IntentStatus::Committed)).unwrap());
        done(kernel, "agent:smith1");
        step_once(kernel);
    }
    assert_eq!(r.active_reservations, k.active_reservations);
    assert_eq!(r.active_reservations.keys().map(String::as_str).collect::<Vec<_>>(), vec!["an06-save/res.3", "an06-save/res.4"], "the counter went on from where the save left it");
    assert_eq!(r.state_hash(), k.state_hash());
    assert_ne!(r.state_hash(), smithy("an06-save").state_hash());
}
