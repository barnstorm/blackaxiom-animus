//! Affordances (spec 3: "An action opportunity exposed by a provider, entity, or location"; spec 14.3: "An agent
//! discovers available affordances through its observations or authorized queries"): opportunities a provider's
//! events describe are learned through the reference sensors, chosen by the actor's ordinary planner for where it
//! is and what work it does, and dropped when they close; and one action definition is taken the same way from the
//! reference graph world and from a world reached only through the contract.

use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
use animus::world_provider::{Location, ProviderInfo, ReferenceGraphWorld, WorldProvider, WorldSnapshot};
use animus::GoapState;
use nexus::provider::{ProjectionPage, PUBLIC_POLICY};
use nexus::{cap, Cursor, ErrorCode, Event, Frontier, NexusError, Observer, Provider, Result, Revision, ServiceDescriptor, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

fn goal(id: &str, wants: (&str, Value)) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([(wants.0.to_string(), wants.1)]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }
}

fn action(id: &str, param: ActionParam, preconditions: GoapState, effects: GoapState) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions,
        predicted_effects: effects,
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![param],
    }
}

fn targets(k: &mut AnimusKernel) -> Vec<Value> {
    k.take_dispatched().into_iter().map(|i| i.parameters.get("target").or_else(|| i.parameters.get("place")).cloned().unwrap_or(Value::Null)).collect()
}

/// The world's answer to each outstanding intent is reported, so the actor may decide again.
fn settle(k: &mut AnimusKernel, tick: i64, tag: &str) {
    for i in k.intents.values().filter(|i| !i.status.is_terminal()).map(|i| i.intent_id.clone()).collect::<Vec<_>>() {
        k.apply_outcome(ActionOutcome { executor_id: None, execution_epoch: None, intent_id: i.clone(), outcome_id: format!("{tag}:{i}"), status: IntentStatus::Committed, completion_tick: tick, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
    }
}

// ------------------------------------------------------------------ opportunities through a provider's events

/// A host's feed under its own sequence numbers: it commits what it is told to.
#[derive(Clone, Default)]
struct Feed(Arc<Mutex<Vec<Event>>>);

impl Feed {
    fn offer(&self, sequence: u64, offer: &str, action: &str, place: &str, available: bool) {
        self.0.lock().unwrap().push(Event {
            event_id: format!("provider:world:event:{sequence}"),
            source: "provider:world".into(),
            sequence,
            tick: 1,
            event_type: "offer.opened".into(),
            actor_id: None,
            subject_ids: vec![offer.into()],
            payload: Value::map([("offer", offer.into()), ("action", action.into()), ("place", place.into()), ("available", available.into())]),
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }
}

impl WorldProvider for Feed {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "provider:world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "r1".into(), cursor: 0, watermark: 1000, facts: vec![] })
    }
    fn watermark(&self) -> Tick {
        1000
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        Ok(self.0.lock().unwrap().iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }
    fn query(&self, _query: &Value) -> Result<Value> {
        Ok(Value::Null)
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> Result<nexus::Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "read only"))
    }
    fn status(&self, command_id: &str) -> Result<nexus::Receipt> {
        Err(NexusError::new(ErrorCode::UnknownReference, command_id))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}

/// Spec 14.3: "A location does not prescribe all agent behavior. An agent discovers available affordances through
/// its observations or authorized queries." Three opportunities arrive through the provider's events; the smith at
/// the forge takes the one that is its work where it is, not the right work elsewhere or other work here. When the
/// anvil is taken and a second smith's opportunity opens at the forge, the next intent is for that one; when
/// nothing offered fits, nothing is dispatched.
#[test]
fn opportunities_are_discovered_through_a_provider_and_follow_the_context() {
    let mut k = AnimusKernel::new(KernelConfig::new("affordance", 2));
    let mut a = AgentRecord::new("agent:1", "smith");
    a.location = Some("place:forge".into());
    k.create_agent(a).unwrap();
    k.goals.push(goal("goal:work", ("agent.working", true.into())));
    // The opportunity must be available, offer the smith's work, and be where the smith is.
    let slot = ActionParam { name: "target".into(), believed: "available".into(), equals: Some(true.into()), rank_by: None, also: vec![("offers".into(), "example:smith".into()), ("at".into(), "$location".into())] };
    k.actions = vec![action("action:take", slot, GoapState::from([("{target}.available".into(), true.into())]), GoapState::from([("agent.working".into(), true.into())]))];
    // The affordance sensors are not among the kernel's defaults: a host or a package adds them (spec 8: sensor
    // providers for direct perception and public information).
    k.perception_rules.extend(animus::affordance_perception());
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    // The right work elsewhere, other work here, and the right work here.
    feed.offer(1, "offer:far", "example:smith", "place:yard", true);
    feed.offer(2, "offer:stall", "example:trade", "place:forge", true);
    feed.offer(3, "offer:anvil", "example:smith", "place:forge", true);

    k.start().unwrap();
    k.step(1, 100).unwrap();
    let known: Vec<(String, Value, Value)> = k.affordances("agent:1").into_iter().map(|o| (o.get("id").and_then(Value::as_str).unwrap_or("").to_string(), o.get("offers").cloned().unwrap_or(Value::Null), o.get("at").cloned().unwrap_or(Value::Null))).collect();
    assert_eq!(
        known,
        vec![("offer:anvil".to_string(), "example:smith".into(), "place:forge".into()), ("offer:far".to_string(), "example:smith".into(), "place:yard".into()), ("offer:stall".to_string(), "example:trade".into(), "place:forge".into())],
        "three opportunities learned through the provider, in canonical order"
    );
    assert_eq!(targets(&mut k), vec!["offer:anvil".into()], "the smith at the forge takes the anvil: offer:far is elsewhere, offer:stall is other work");
    let basis = nexus::json::encode(&k.intent_basis.values().next().unwrap());
    assert!(basis.contains("offer:anvil.offers") && basis.contains("offer:anvil.at") && basis.contains("offer:anvil.available"), "the intent cites what the smith believed of its choice: {basis}");

    // The context changes: the anvil is taken, and a second smith's opportunity opens at the forge.
    feed.offer(4, "offer:anvil", "example:smith", "place:forge", false);
    feed.offer(5, "offer:forge2", "example:smith", "place:forge", true);
    settle(&mut k, 1, "first");
    k.step(2, 100).unwrap();
    assert_eq!(targets(&mut k), vec!["offer:forge2".into()], "the next intent is for the opportunity that fits now");
    let still_known: Vec<(String, Value)> = k.affordances("agent:1").into_iter().map(|o| (o.get("id").and_then(Value::as_str).unwrap_or("").to_string(), o.get("available").cloned().unwrap_or(Value::Null))).collect();
    assert_eq!(still_known, vec![("offer:anvil".to_string(), false.into()), ("offer:far".to_string(), true.into()), ("offer:forge2".to_string(), true.into()), ("offer:stall".to_string(), true.into())], "what changed is what the smith now believes");

    // Every opportunity at the forge is gone: nothing fits, so nothing is dispatched.
    feed.offer(6, "offer:forge2", "example:smith", "place:forge", false);
    settle(&mut k, 2, "second");
    k.step(3, 100).unwrap();
    assert!(targets(&mut k).is_empty(), "nothing is taken that does not fit");
    assert_eq!(k.plans["agent:1"].valid, false, "the plan that rested on the closed opportunity is marked for validation (spec 10.3)");
    assert_eq!(k.plans["agent:1"].steps, vec!["action:take?target=offer:forge2"], "and nothing replaced it: no opportunity is left");
    let rejected = k.filter_events(Some("agent:1"), Some(animus::vocabulary::event::PLAN_REJECTED));
    assert!(rejected.iter().any(|e| e.reason_code == "PROVEN_INFEASIBLE"), "why there is no new plan is on record: {:?}", rejected.iter().map(|e| e.reason_code.as_str()).collect::<Vec<_>>());
}

// ------------------------------------------------- one action, the graph world and a contract world

/// Places whose ids are whatever the world likes, reached only through `nexus::Provider` (neither EDICT nor the
/// reference world), answering the location query.
#[derive(Clone, Default)]
struct Space(Arc<Mutex<SpaceInner>>);

#[derive(Default)]
struct SpaceInner {
    locations: BTreeMap<String, Value>,
    queries: Vec<Value>,
}

impl Provider for Space {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:space", "tiny_space", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), animus::world_provider::topology::LOCATIONS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&Frontier>, query: &Value, _o: &Observer) -> Result<ProjectionPage> {
        let mut inner = self.0.lock().unwrap();
        inner.queries.push(query.clone());
        let item = match query.get("kind").and_then(Value::as_str).unwrap_or("") {
            "location" => inner.locations.get(query.get("location").and_then(Value::as_str).unwrap_or("")).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        };
        let items = if item == Value::Null { vec![] } else { vec![item] };
        Ok(ProjectionPage { frontier: self.get_frontier("space")?, items })
    }
    fn read_events(&self, scope: &str, _after: Cursor, through: Option<Cursor>, _filter: &nexus::EventFilter, _o: &Observer, _limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        Ok(nexus::provider::EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("space")? })
    }
}

/// The same work in a place's terms: what the place `offers`. A location's affordances are that list, in the
/// reference graph world and in any world that answers the location query.
fn work_action() -> AgentActionDef {
    let smith_work = Value::List(vec!["example:smith".into()]);
    action(
        "action:work",
        ActionParam { name: "place".into(), believed: "offers".into(), equals: None, rank_by: None, also: vec![("offers".into(), smith_work.clone())] },
        GoapState::from([("{place}.offers".into(), smith_work)]),
        GoapState::from([("agent.working".into(), true.into()), ("worked_at".into(), "{place}".into())]),
    )
}

fn smith() -> AgentRecord {
    let mut a = AgentRecord::new("agent:1", "smith");
    a.location = Some("camp".into());
    a
}

/// AN-09.T3: "the same content and action definitions operate across graph-based worlds and physical simulation
/// hosts with equivalent behavior" as far as the kernel goes. One action definition is taken the same way from the
/// reference graph world (its own `location` query) and from a contract world (the same query through
/// `NexusWorld`): each is asked about both places on the smith's behalf, and the smith works where the smith's work
/// is offered, under the same ids the world uses.
#[test]
fn the_same_action_is_taken_from_a_graph_world_and_a_contract_world() {
    let forge = Value::map([("id", "forge".into()), ("affordances", Value::List(vec!["example:smith".into()]))]);
    let yard = Value::map([("id", "yard".into()), ("affordances", Value::List(vec!["example:trade".into()]))]);

    // The reference graph world: places with affordances, answering its own location query.
    let mut world = ReferenceGraphWorld::new("world");
    let mut f = Location::new("forge");
    f.affordances = vec!["example:smith".into()];
    world.set_location(f, None);
    let mut y = Location::new("yard");
    y.affordances = vec!["example:trade".into()];
    world.set_location(y, None);
    assert_eq!(world.query(&Value::map([("kind", "location".into()), ("location", "forge".into())])).unwrap().get("affordances"), Some(&Value::List(vec!["example:smith".into()])));
    let mut graph = AnimusKernel::new(KernelConfig::new("graph", 1));
    graph.create_agent(smith()).unwrap();
    graph.goals.push(goal("goal:work", ("agent.working", true.into())));
    graph.actions = vec![work_action()];
    graph.register_provider(Box::new(world)).unwrap();
    assert_eq!(graph.provider_mut("world").unwrap().topology(), vec![animus::world_provider::topology::LOCATIONS.to_string(), animus::world_provider::topology::CONNECTIVITY.to_string(), animus::world_provider::topology::ROUTE.to_string(), animus::world_provider::topology::CONDITIONS.to_string(), animus::world_provider::topology::OPPORTUNITIES.to_string()]);
    for place in ["forge", "yard"] {
        // Asked on the smith's behalf; what came back is told to the smith, and believed at the next step.
        graph.ask_location("world", "agent:1", place).unwrap();
    }

    // A contract world: the same two places, reached only through the contract.
    let space = Space::default();
    {
        let mut inner = space.0.lock().unwrap();
        inner.locations.insert("forge".into(), forge);
        inner.locations.insert("yard".into(), yard);
    }
    let mut contract = AnimusKernel::new(KernelConfig::new("contract", 1));
    contract.create_agent(smith()).unwrap();
    contract.goals.push(graph.goals[0].clone());
    contract.actions = graph.actions.clone();
    contract.register_nexus_provider(Box::new(space.clone()), Observer::unrestricted("animus")).unwrap();
    assert_eq!(contract.provider_mut("tiny:space").unwrap().topology(), vec![animus::world_provider::topology::LOCATIONS.to_string()], "what a world serves is the world's to say");
    for place in ["forge", "yard"] {
        contract.ask_location("tiny:space", "agent:1", place).unwrap();
    }
    // (The kernel read the world's facts once, at the registration: the snapshot beside the stream, spec 6.3.)
    let asked: Vec<String> = space.0.lock().unwrap().queries.iter().filter(|q| q.get("kind").and_then(Value::as_str) == Some("location")).map(|q| q.get("location").and_then(Value::as_str).unwrap_or("").to_string()).collect();
    assert_eq!(asked, vec!["forge", "yard"], "the contract world was asked about both places, with the kernel's own names for them");

    // Each steps once and the smith works at the forge: the same intent from both worlds, the yard's other work left alone.
    graph.start().unwrap();
    contract.start().unwrap();
    graph.step(1, 100).unwrap();
    contract.step(1, 100).unwrap();
    for k in [&graph, &contract] {
        assert_eq!(k.beliefs["agent:1"].get("forge", "offers"), &Value::List(vec!["example:smith".into()]), "what the forge offers, as the world said it");
        assert_eq!(k.beliefs["agent:1"].get("yard", "offers"), &Value::List(vec!["example:trade".into()]));
    }
    assert_eq!(graph.beliefs["agent:1"].get("yard", "offers"), contract.beliefs["agent:1"].get("yard", "offers"), "the same beliefs from both worlds");
    let (from_graph, from_contract) = (graph.take_dispatched(), contract.take_dispatched());
    assert_eq!(from_graph.len(), 1, "from the graph world");
    assert_eq!(from_contract.len(), 1, "from the contract world");
    assert_eq!(
        (from_graph[0].action_type.as_str(), from_graph[0].parameters.clone()),
        (from_contract[0].action_type.as_str(), from_contract[0].parameters.clone()),
        "one action definition, the same intent from two worlds"
    );
    assert_eq!((from_graph[0].action_type.as_str(), from_graph[0].parameters.get("place")), ("action:work", Some(&"forge".into())), "where the smith's work is offered");
    assert_eq!(graph.plans["agent:1"].steps, contract.plans["agent:1"].steps);
}