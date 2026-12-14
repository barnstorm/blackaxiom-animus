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
    ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status, completion_tick: 1, effects: Value::Null, event_refs: Vec::new(), reason_code: "DONE".into() }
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

/// BA-CAR-001 AN-06.T3 ("Concurrent activities do not exceed shared resource or execution constraints"), spec 2.3
/// ("In observation mode, the kernel must not issue state-changing commands. It must identify proposals as
/// uncommitted"), V-003 ("Observation mode emits proposals and no mutations"), GEN-04 and GEN-05.
///
/// In DeploymentMode::Observation, dispatch_step emits uncommitted Proposed intents into observation_proposals without
/// acquiring reservations locally or issuing acquire_reservation commands to any world provider (standalone,
/// WorldProvider, ReferenceGraphWorld, NexusWorld, or via a collective member's work_assignment), and checkpoint/restore
/// matches the uninterrupted run hash for hash.
#[test]
fn observation_mode_emits_proposals_without_acquiring_or_leaking_reservations() {
    use animus::agency::{CollectiveAgent, CollectiveFailurePolicy};
    use animus::types::DeploymentMode;

    let observation_cfg = |instance: &str| {
        let mut cfg = KernelConfig::new(instance, 2);
        cfg.deployment_mode = DeploymentMode::Observation;
        cfg
    };

    // 1. Standalone Observation mode with tight resource_capacities = 1: stepping twice must keep emitting proposals
    // without leaking entries into active_reservations or exhausting capacities.
    let mut k = AnimusKernel::new(observation_cfg("an06-obs-alone"));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:smith1", "smith")).unwrap();
    k.create_agent(AgentRecord::new("agent:smith2", "smith")).unwrap();
    content(&mut k);
    k.resource_capacities.insert("forge.anvil".into(), 1);
    k.resource_capacities.insert("forge.bellows".into(), 1);

    step_once(&mut k);
    assert_eq!(k.observation_proposals.len(), 2, "both smiths emit uncommitted proposals");
    assert!(k.observation_proposals.iter().all(|p| p.status == IntentStatus::Proposed && p.reservations.is_empty()));
    assert!(k.intents.is_empty(), "nothing dispatched in Observation mode");
    assert!(k.active_reservations.is_empty(), "no local reservation leaked in Observation mode");
    assert_eq!(k.next_reservation_seq, 1, "reservation counter untouched in Observation mode");
    assert!(conflicts(&k).is_empty(), "no false conflict in Observation mode");

    // Checkpoint/restore parity (GEN-04): save after tick 1, restore, step both through tick 2.
    let snap = k.export_snapshot();
    let mut r = AnimusKernel::new(observation_cfg("an06-obs-alone"));
    r.start().unwrap();
    content(&mut r);
    r.restore_snapshot(&snap).unwrap();
    assert_eq!(r.state_hash(), k.state_hash(), "restored Observation kernel matches saved state hash");

    step_once(&mut k);
    step_once(&mut r);
    assert_eq!(k.observation_proposals.len(), 4, "capacity 1 was never leaked so tick 2 still emits proposals");
    assert!(k.observation_proposals.iter().all(|p| p.status == IntentStatus::Proposed && p.reservations.is_empty()));
    assert!(k.active_reservations.is_empty());
    assert_eq!(k.next_reservation_seq, 1);
    assert!(conflicts(&k).is_empty());
    assert_eq!(r.state_hash(), k.state_hash(), "restored Observation kernel equals uninterrupted kernel after tick 2");
    assert_eq!(r.observation_proposals, k.observation_proposals);
    assert!(r.active_reservations.is_empty());

    // 2. Observation mode with a reservation-taking WorldProvider (Depot): zero acquire/release calls reach the world.
    let depot = Depot::new(&[("forge.anvil", 1), ("forge.bellows", 1)]);
    let mut kw = AnimusKernel::new(observation_cfg("an06-obs-depot"));
    kw.start().unwrap();
    kw.create_agent(AgentRecord::new("agent:smith1", "smith")).unwrap();
    kw.create_agent(AgentRecord::new("agent:smith2", "smith")).unwrap();
    content(&mut kw);
    kw.register_provider(Box::new(depot.clone())).unwrap();
    step_once(&mut kw);
    step_once(&mut kw);
    assert_eq!(kw.observation_proposals.len(), 4);
    assert!(kw.observation_proposals.iter().all(|p| p.status == IntentStatus::Proposed && p.reservations.is_empty()));
    assert!(kw.active_reservations.is_empty());
    assert_eq!(kw.next_reservation_seq, 1);
    {
        let ledger = depot.0.lock().unwrap();
        assert!(ledger.asked.is_empty(), "Observation mode must send zero acquire_reservation calls to the world: {:?}", ledger.asked);
        assert!(ledger.held.is_empty());
        assert!(ledger.released.is_empty());
    }

    // 3. Observation mode with ReferenceGraphWorld::with_reservation_authority(): stock stays intact.
    let mut ref_world = ReferenceGraphWorld::new("prov:market").with_reservation_authority();
    ref_world.add_location("market");
    ref_world.set_stock("market", "iron", 1);
    let mut kr = AnimusKernel::new(observation_cfg("an06-obs-ref"));
    kr.start().unwrap();
    kr.create_agent(AgentRecord::new("agent:smith1", "smith")).unwrap();
    kr.goals.push(goal("goal:forge", "blade.forged"));
    kr.actions.push(action("forge_iron", &["market.iron"], "blade.forged"));
    kr.register_provider(Box::new(ref_world)).unwrap();
    step_once(&mut kr);
    step_once(&mut kr);
    assert_eq!(kr.observation_proposals.len(), 2);
    assert!(kr.active_reservations.is_empty());
    assert_eq!(kr.next_reservation_seq, 1);
    assert!(conflicts(&kr).is_empty());

    // 4. Observation mode with NexusWorld::with_reservations(): zero reservation calls through NEXUS contract.
    let yard_ledger = Rc::new(RefCell::new(YardReservations(Ledger {
        capacity: BTreeMap::from([("forge.anvil".to_string(), 1), ("forge.bellows".to_string(), 1)]),
        ..Ledger::default()
    })));
    let handle: Rc<RefCell<dyn ReservationProvider>> = yard_ledger.clone();
    let nexus_world = NexusWorld::new(Box::new(Yard), Observer::unrestricted("animus")).with_reservations(handle);
    let mut kn = AnimusKernel::new(observation_cfg("an06-obs-nexus"));
    kn.start().unwrap();
    kn.create_agent(AgentRecord::new("agent:smith1", "smith")).unwrap();
    content(&mut kn);
    kn.register_provider(Box::new(nexus_world)).unwrap();
    step_once(&mut kn);
    step_once(&mut kn);
    assert_eq!(kn.observation_proposals.len(), 2);
    assert!(kn.active_reservations.is_empty());
    assert!(yard_ledger.borrow().0.asked.is_empty(), "Observation mode must not call ReservationProvider::acquire_reservation");
    assert!(yard_ledger.borrow().0.held.is_empty());

    // 5. Observation mode via collective member work_assignment -> dispatch_step: also acquires no reservation.
    let col_depot = Depot::new(&[("forge.anvil", 1), ("forge.bellows", 1)]);
    let mut kc = AnimusKernel::new(observation_cfg("an06-obs-col"));
    kc.start().unwrap();
    let mut member = AgentRecord::new("agent:worker", "worker");
    member.capabilities.insert("forge".into());
    kc.create_agent(member).unwrap();
    let mut g = goal("goal:guild_blade", "blade.forged");
    g.eligibility.insert("guild.order".into(), Value::Bool(true));
    kc.goals.push(g);
    let mut act = action("hammer_blade", &["forge.bellows", "forge.anvil"], "blade.forged");
    act.required_capabilities.insert("forge".into());
    kc.actions.push(act);
    let mut col = CollectiveAgent::new("collective:guild");
    col.members = BTreeSet::from(["agent:worker".into()]);
    col.delegated_scopes = BTreeSet::from(["scope:guild".into()]);
    col.collective_goals = vec!["goal:guild_blade".into()];
    col.assignment_scope = "scope:guild".into();
    col.failure_policy = CollectiveFailurePolicy::Replan;
    col.autonomous = true;
    kc.register_collective(col).unwrap();
    kc.register_provider(Box::new(col_depot.clone())).unwrap();
    kc.push_observation(animus::beliefs::Observation {
        recipient: "collective:guild".into(),
        subject: "guild".into(),
        predicate: "order".into(),
        value: Value::Bool(true),
        tick: 0,
        source: "host".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    step_once(&mut kc);
    step_once(&mut kc);
    assert!(!kc.observation_proposals.is_empty(), "member emits uncommitted proposal for collective assignment step");
    assert!(kc.observation_proposals.iter().all(|p| p.status == IntentStatus::Proposed && p.reservations.is_empty()));
    assert!(kc.active_reservations.is_empty());
    assert_eq!(kc.next_reservation_seq, 1);
    assert!(col_depot.0.lock().unwrap().asked.is_empty(), "collective work_assignment in Observation mode must not reserve on world");
}

/// tw 401 (ANIMUS §10.1, §11.3 "Use expiry and renewal to recover abandoned reservations", §18 "Reservation
/// expired | Stop conflicting execution and reacquire or replan"; V-008): reservations expire on tick advance
/// in both ReferenceGraphWorld and AnimusKernel, renewal extends active reservations before expiry, and
/// expired reservations stop conflicting execution, invalidate the agent's plan, and allow reacquisition/replanning.
#[test]
fn reservation_expiry_renewal_and_expired_recovery_on_kernel_and_reference_world() {
    use animus::vocabulary::event as kernel_event;

    // 1. ReferenceGraphWorld: expiry on tick advance restores stock; renewal before expiry keeps it held.
    let mut world = ReferenceGraphWorld::new("prov:world").with_reservation_authority();
    world.add_location("forge");
    world.set_stock("forge", "anvil", 1);
    let r1 = world
        .acquire_reservation(&Reservation {
            reservation_id: "res:1".into(),
            intent_id: "intent.1".into(),
            owner: "agent:smith1".into(),
            resource: "forge.anvil".into(),
            quantity: 1,
            expiry_tick: Some(3),
            lease_epoch: 1,
        })
        .unwrap();
    assert_eq!(r1.status, Status::Completed);
    assert_eq!(world.available_stock("forge", "anvil"), 0);

    // Renew before expiry: extends to tick 6 so advancing to tick 4 keeps it held.
    world.advance_to(2);
    assert_eq!(world.available_stock("forge", "anvil"), 0);
    let renewed = world.renew_reservation("res:1", 6, 1).unwrap();
    assert_eq!(renewed.status, Status::Completed);
    world.advance_to(4);
    assert_eq!(world.available_stock("forge", "anvil"), 0, "renewed reservation stays held at tick 4");
    // Advancing to tick 6 expires it and restores stock with a resource.released event.
    world.advance_to(6);
    assert_eq!(world.available_stock("forge", "anvil"), 1, "expired reservation restores stock");
    let released: Vec<_> = world
        .poll_events(0, 100)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == world_event::RESOURCE_RELEASED)
        .collect();
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].payload.get("reason").and_then(Value::as_str), Some("EXPIRED"));

    // 2. AnimusKernel with ReferenceGraphWorld reservation authority: renew, save/restore, expire & recover.
    let mut k = smithy("tw401-recovery");
    let mut world = ReferenceGraphWorld::new("prov:world").with_reservation_authority();
    world.add_location("forge");
    world.set_stock("forge", "anvil", 1);
    world.set_stock("forge", "bellows", 1);
    k.register_provider(Box::new(world)).unwrap();
    // Action duration is 5 ticks, so deadline at tick 6 is feasible at tick 1 and sets expiry_tick = Some(6).
    k.set_goal_temporal("goal:forge", TemporalConstraint { earliest_tick: Some(1), deadline_tick: Some(6) });
    step_once(&mut k); // tick 1: smith1 acquires forge.anvil & forge.bellows expiring at tick 6.
    let running = open(&k);
    assert_eq!(running.len(), 1);
    let smith1_intent = running[0].intent_id.clone();
    let res_ids: Vec<String> = running[0].reservations.clone();
    assert_eq!(res_ids.len(), 2);
    assert_eq!(k.active_reservations[&res_ids[0]].reservation.expiry_tick, Some(6));

    // Invalid renewals are rejected without mutating state.
    assert_eq!(k.renew_reservation("res:nope", 10).unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.renew_reservation(&res_ids[0], 1).unwrap_err().code, ErrorCode::PreconditionFailed);

    // Renew first reservation to tick 9 (leaving second expiring at tick 6), verify snapshot preserves renewal.
    k.renew_reservation(&res_ids[0], 9).unwrap();
    assert_eq!(k.active_reservations[&res_ids[0]].reservation.expiry_tick, Some(9));
    let snap = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("tw401-recovery", 2));
    restored.start().unwrap();
    content(&mut restored);
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.active_reservations[&res_ids[0]].reservation.expiry_tick, Some(9));
    assert_eq!(restored.state_hash(), k.state_hash());

    // Advance to tick 5: neither reservation expired yet; take_dispatched transitions intent to Running.
    let dispatched = k.take_dispatched();
    assert_eq!(dispatched.len(), 1);
    k.step(5, 100).unwrap();
    assert_eq!(k.active_reservations.len(), 2);

    // Remove temporal deadline so after expiry/recovery an actor can reacquire/replan cleanly at tick 7.
    k.goal_temporal_constraints.remove("goal:forge");

    // Advance to tick 6: res_ids[1] expires -> reservation.expired emitted, conflicting running intent receives
    // cancellation request (stop conflicting execution), plan invalidated for reacquisition/replanning!
    step_once(&mut k); // tick 6
    assert!(!k.active_reservations.contains_key(&res_ids[1]), "expired reservation must be swept");
    assert!(k.active_reservations.contains_key(&res_ids[0]), "renewed reservation must remain until tick 9");
    let expired_events = k.filter_events(Some("agent:smith1"), Some(kernel_event::RESERVATION_EXPIRED));
    assert_eq!(expired_events.len(), 1, "reservation.expired must be recorded");
    assert_eq!(expired_events[0].correlation_id, res_ids[1]);
    let cancels = k.take_cancellations();
    assert!(
        cancels.iter().any(|(id, reason)| id == &smith1_intent && reason == "RESERVATION_EXPIRED"),
        "conflicting running intent must be asked to stop on reservation expiry: {cancels:?}"
    );
    // Cancel outcome settles smith1's old intent (releasing remaining res_ids[0]), allowing recovery/reacquisition on tick 4.
    assert!(k.apply_outcome(outcome(&smith1_intent, IntentStatus::Cancelled)).unwrap());
    assert!(k.active_reservations.is_empty(), "all old reservations released after cancellation settles");

    step_once(&mut k); // tick 4: smith reacquires cleanly and dispatches new intent!
    let recovered = open(&k);
    assert_eq!(recovered.len(), 1, "after expired-reservation recovery, an eligible actor reacquires and proceeds");
    assert_ne!(recovered[0].intent_id, smith1_intent);
    assert_eq!(k.active_reservations.len(), 2);
}
