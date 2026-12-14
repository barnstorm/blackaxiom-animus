//! Hazards, access rules and space that does not depend on the provider (spec 6.4, 14.3; AGENTS.md rule 3).
//!
//! A location exposes affordances, capacity, access rules, hazards and containment as data. The world answers
//! whether an entity may enter, and estimates a route with a duration, a risk and a traversal restriction. The
//! kernel holds no space of its own: location and route ids are opaque to it, it asks the world's topology
//! service, and it tells the actor what came back. What the actor then believes goes to the decision point with
//! the step it bears on. Nothing is weighed: whoever decides reads the data, or the fixed order stands.

use animus::beliefs::Observation;
use animus::decision::{DecisionAnswer, DecisionRequest};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::world_provider::{Location, ReferenceGraphWorld, RouteEdge, WorldProvider, topology};
use animus::life::AFFORDANCE_OFFERS;
use animus::{builtin_vocabulary, reference_world_vocabulary, TOPOLOGY_OWNER, GoapState};
use nexus::provider::{ProjectionPage, PUBLIC_POLICY};
use nexus::{cap, Cursor, ErrorCode, Frontier, Observer, Provider, RecordRef, Result, Revision, ServiceDescriptor, Status, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn q(kind: &str, fields: &[(&str, Value)]) -> Value {
    let mut m = BTreeMap::from([("kind".to_string(), kind.into())]);
    for (k, v) in fields {
        m.insert((*k).to_string(), v.clone());
    }
    Value::Map(m)
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn mine_with_access(access: &[&str]) -> Location {
    let mut mine = Location::new("mine");
    mine.access = access.iter().map(|s| s.to_string()).collect();
    mine
}

// ------------------------------------------------------------------ the reference semantic location (14.3)

#[test]
fn a_location_exposes_affordances_capacity_access_rules_hazards_and_containment() {
    let mut w = ReferenceGraphWorld::new("world");
    let mut mine = Location::new("mine");
    mine.within = Some("hill".into());
    mine.affordances = vec!["dig".into()];
    mine.capacity = Some(2);
    mine.access = vec!["person:a".into(), "person:b".into()];
    mine.hazards = vec!["collapse".into(), "gas".into()];
    w.set_location(mine, None);
    let loc = w.query(&q("location", &[("location", "mine".into())])).unwrap();
    assert_eq!(strs(loc.get("affordances")), vec!["dig"]);
    assert_eq!(loc.get("within"), Some(&"hill".into()));
    assert_eq!(loc.get("capacity"), Some(&2.into()));
    assert_eq!(strs(loc.get("access")), vec!["person:a", "person:b"]);
    assert_eq!(strs(loc.get("hazards")), vec!["collapse", "gas"]);
    assert_eq!(w.query(&q("location", &[("location", "nowhere".into())])).unwrap(), Value::Null, "an unknown place is no place");
    // The change is published, with everything the place now exposes.
    let events = w.poll_events(0, 10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!((events[0].event_type.as_str(), events[0].subject_ids[0].as_str()), ("location.changed", "mine"));
    assert_eq!(strs(events[0].payload.get("hazards")), vec!["collapse", "gas"]);
    assert_eq!(events[0].visibility, PUBLIC_POLICY);
    // And exposed as facts, under the topology authority.
    let facts: BTreeMap<(String, String), Value> = w.snapshot().unwrap().facts.into_iter().map(|f| ((f.subject.clone(), f.predicate.clone()), f.value)).collect();
    for predicate in [AFFORDANCE_OFFERS, "capacity", "access", "hazard", "within"] {
        assert!(facts.keys().any(|(s, p)| s == "mine" && p == predicate), "{predicate} is not exposed: {facts:?}");
    }
    // Limited capacity: two owners may hold a reservation here; a third is refused; a holder may reserve again.
    w.set_stock("mine", "iron", 100);
    let reserve = |w: &mut ReferenceGraphWorld, id: &str, owner: &str| {
        w.submit(id, "reserve", &Value::map([("reservation_id", id.into()), ("location", "mine".into()), ("resource", "iron".into()), ("amount", 10.into()), ("owner", owner.into())])).unwrap()
    };
    assert_eq!(reserve(&mut w, "res:1", "person:a").status, Status::Completed);
    assert_eq!(reserve(&mut w, "res:2", "person:b").status, Status::Completed);
    let third = reserve(&mut w, "res:3", "person:c");
    assert_ne!(third.status, Status::Completed);
    assert_eq!(third.code, Some(ErrorCode::WorkLimitReached), "mine holds two");
    assert_eq!(reserve(&mut w, "res:4", "person:a").status, Status::Completed);
}

#[test]
fn a_route_is_estimated_with_duration_risk_and_restriction_and_the_world_validates_travel() {
    let mut w = ReferenceGraphWorld::new("world");
    w.add_route("camp", "mine", 5, false);
    w.set_route(RouteEdge { from: "camp".into(), to: "mine".into(), cost: 5, duration: 8, risk: 300, open: true }, None);
    w.add_route("camp", "market", 3, false);
    w.set_location(mine_with_access(&["person:b"]), None);
    let route = |w: &ReferenceGraphWorld, who: &str, from: &str, to: &str| w.query(&q("route", &[("from", from.into()), ("to", to.into()), ("who", who.into())])).unwrap();
    let refused = route(&w, "person:a", "camp", "mine");
    assert_eq!((refused.get("cost"), refused.get("duration"), refused.get("risk")), (Some(&5.into()), Some(&8.into()), Some(&300.into())));
    assert_eq!(strs(refused.get("path")), vec!["camp", "mine"]);
    assert_eq!(refused.get("restriction"), Some(&"forbidden".into()), "the route is estimated, and restricted for this traveller");
    assert_eq!(route(&w, "person:b", "camp", "mine").get("restriction"), Some(&Value::Null), "and open to one the place admits");
    // A closed route is still estimated, as restricted; no route at all is nothing.
    w.set_route_open("camp", "market", false, None);
    let closed = route(&w, "person:a", "camp", "market");
    assert_eq!((closed.get("cost"), closed.get("duration"), closed.get("restriction")), (Some(&3.into()), Some(&3.into()), Some(&"closed".into())));
    assert_eq!(route(&w, "person:a", "mine", "market"), Value::Null);
    // Validation asks the world; a forbidden entry is refused at submission.
    let validate = |agent: &str, to: &str| w.validate("travel", &Value::map([("agent_id", agent.into()), ("from", "camp".into()), ("to", to.into())])).unwrap();
    assert!(!validate("person:a", "mine"));
    assert!(validate("person:b", "mine"));
    assert!(!validate("person:b", "market"));
    let travel = |w: &mut ReferenceGraphWorld, id: &str, agent: &str, to: &str| {
        w.submit(id, "travel", &Value::map([("agent_id", agent.into()), ("from", "camp".into()), ("to", to.into())])).unwrap()
    };
    let refused = travel(&mut w, "t:1", "person:a", "mine");
    assert_eq!(refused.code, Some(ErrorCode::NotAuthorised));
    assert_eq!(travel(&mut w, "t:2", "person:b", "mine").status, Status::Completed);
}

#[test]
fn a_world_says_which_topology_it_serves_and_the_names_are_shared() {
    let t = ReferenceGraphWorld::new("world").topology();
    for c in [topology::LOCATIONS, topology::CONNECTIVITY, topology::ROUTE, topology::CONDITIONS, topology::OPPORTUNITIES] {
        assert!(t.iter().any(|x| x == c), "{c} is not served: {t:?}");
    }
    assert!(!t.iter().any(|x| x == topology::PROXIMITY), "a graph has no geometry to query");
    let v = reference_world_vocabulary();
    for c in [topology::LOCATIONS, topology::CONNECTIVITY, topology::ROUTE, topology::PROXIMITY, topology::CONDITIONS, topology::OPPORTUNITIES] {
        let s = v.get(nexus::SymbolKind::Capability, c).unwrap();
        assert_eq!(s.owner, TOPOLOGY_OWNER, "{c} is the world's name (edict:topology), not the reference world's");
    }
    assert!(v.contains(nexus::SymbolKind::Event, "location.changed"));
    // The kernel's own vocabulary names what it teaches from a location and a route answer.
    let k = builtin_vocabulary();
    for p in [AFFORDANCE_OFFERS, "capacity", "access", "hazard", "within", "route"] {
        assert!(k.contains(nexus::SymbolKind::Predicate, p), "predicate {p} is not defined by the kernel");
    }
}

// ------------------------------------------------------------------ a world that is neither EDICT nor the reference

/// Places whose ids are whatever the world likes, and routes between them, reached only through `nexus::Provider`.
#[derive(Default)]
struct SpaceInner {
    locations: BTreeMap<String, Value>,
    routes: BTreeMap<(String, String), Value>,
    queries: Vec<Value>,
}

#[derive(Clone, Default)]
struct Space(Arc<Mutex<SpaceInner>>);

impl Provider for Space {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:space", "tiny_space", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), topology::LOCATIONS.into(), topology::ROUTE.into()]);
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
            "route" => {
                let (from, to) = (query.get("from").and_then(Value::as_str).unwrap_or(""), query.get("to").and_then(Value::as_str).unwrap_or(""));
                inner.routes.get(&(from.into(), to.into())).cloned().unwrap_or(Value::Null)
            }
            _ => Value::Null,
        };
        // As a well-behaved provider: nothing found is an empty page.
        let items = if item == Value::Null { vec![] } else { vec![item] };
        Ok(ProjectionPage { frontier: self.get_frontier("space")?, items })
    }
    fn read_events(&self, scope: &str, _after: Cursor, through: Option<Cursor>, _filter: &nexus::EventFilter, _o: &Observer, _limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        Ok(nexus::provider::EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("space")? })
    }
}

fn space() -> Space {
    let inner = SpaceInner {
        locations: BTreeMap::from([
            ("north wing".to_string(), Value::map([("id", "north wing".into()), ("hazards", Value::List(vec!["fire".into()])), ("access", Value::List(vec!["person:a".into()]))])),
            ("mine shaft:2".to_string(), Value::map([("id", "mine shaft:2".into()), ("within", "hill".into()), ("affordances", Value::List(vec!["dig".into()])), ("capacity", 3.into()), ("hazards", Value::List(vec![]))])),
        ]),
        routes: BTreeMap::from([(("north wing".to_string(), "mine shaft:2".to_string()), Value::map([("cost", 4.into()), ("duration", 6.into()), ("risk", 120.into()), ("path", Value::List(vec!["north wing".into(), "mine shaft:2".into()])), ("restriction", "forbidden".into())]))]),
        queries: vec![],
    };
    Space(Arc::new(Mutex::new(inner)))
}

#[test]
fn the_kernel_asks_the_world_about_space_and_keeps_its_ids_opaque() {
    let world = space();
    let mut k = AnimusKernel::new(KernelConfig::new("space", 1));
    let mut a = AgentRecord::new("agent:a", "miner");
    a.location = Some("north wing".into());
    a.world_entity = Some(RecordRef::new("tiny:space", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    // What the world serves is the world's to say.
    assert_eq!(k.provider_mut("tiny:space").unwrap().topology(), vec![topology::LOCATIONS.to_string(), topology::ROUTE.to_string()]);

    let place = k.ask_location("tiny:space", "agent:a", "mine shaft:2").unwrap();
    assert_eq!(strs(place.get("affordances")), vec!["dig"]);
    let route = k.ask_route("tiny:space", "agent:a", "north wing", "mine shaft:2").unwrap();
    assert_eq!(route.get("restriction"), Some(&"forbidden".into()));
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let bs = &k.beliefs["agent:a"];
    assert_eq!(bs.get("mine shaft:2", AFFORDANCE_OFFERS), &Value::List(vec!["dig".into()]));
    assert_eq!(bs.get("mine shaft:2", "within"), &"hill".into());
    assert_eq!(bs.get("mine shaft:2", "capacity"), &3.into());
    assert_eq!(bs.get("mine shaft:2", "hazard"), &Value::List(vec![]));
    assert_eq!(bs.get("mine shaft:2", "access"), &Value::Unknown, "what the place did not say is unknown, not invented");
    assert_eq!(bs.get("mine shaft:2", "route"), &route, "the estimate as the world gave it");
    let evidence = bs.beliefs[&("mine shaft:2".to_string(), "route".to_string())].evidence.clone();
    assert_eq!(evidence.get("provider"), Some(&"tiny:space".into()));
    assert_eq!(evidence.get("query").and_then(|q| q.get("who")), Some(&"person:a".into()), "asked in the actor's name");
    // The ids reached the world exactly as the actor uses them, and the route was asked in the actor's name.
    let queries = world.0.lock().unwrap().queries.clone();
    let asked = |kind: &str| queries.iter().find(|q| q.get("kind").and_then(Value::as_str) == Some(kind)).cloned().unwrap_or_else(|| panic!("no {kind} query"));
    assert_eq!(asked("location").get("location"), Some(&"mine shaft:2".into()));
    let route = asked("route");
    assert_eq!((route.get("from"), route.get("to"), route.get("who")), (Some(&"north wing".into()), Some(&"mine shaft:2".into()), Some(&"person:a".into())));
}

// ----------------------------------------------------------------------- hazards inform the choice (rule 3)

fn hazard(belief: &Value) -> bool {
    belief.get("belief").and_then(Value::as_str).map_or(false, |k| k.ends_with(".hazard")) && belief.get("value").and_then(Value::as_list).map_or(false, |l| !l.is_empty())
}

fn camp_kernel(world: ReferenceGraphWorld) -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("camp", 1));
    k.goals = vec![GoalDef {
        id: "goal:rounds".into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent.at.mine".into(), true.into()), ("agent.at.market".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }];
    k.actions = vec![AgentActionDef {
        id: "go".into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([("agent.at.{to}".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "to".into(), believed: "is_place".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    }];
    let mut a = AgentRecord::new("agent:a", "trader");
    a.location = Some("camp".into());
    k.create_agent(a).unwrap();
    k.register_provider(Box::new(world)).unwrap();
    for place in ["mine", "market"] {
        k.push_observation(Observation { recipient: "agent:a".into(), subject: place.into(), predicate: "is_place".into(), value: true.into(), tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
        k.ask_location("world", "agent:a", place).unwrap();
    }
    k
}

fn camp_world() -> ReferenceGraphWorld {
    let mut w = ReferenceGraphWorld::new("world");
    w.add_route("camp", "mine", 2, false);
    w.add_route("camp", "market", 2, false);
    let mut mine = Location::new("mine");
    mine.hazards = vec!["collapse".into()];
    w.set_location(mine, None);
    w.set_location(Location::new("market"), None);
    w
}

#[test]
fn a_hazard_the_actor_knows_goes_to_the_decision_point_with_the_step_it_bears_on() {
    let mut k = camp_kernel(camp_world());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    k.set_decision_point(move |req: &DecisionRequest| match req {
        DecisionRequest::NextAction { candidates, .. } => {
            log.borrow_mut().push(req.clone());
            candidates.iter().position(|c| !c.beliefs.iter().any(hazard)).map_or(DecisionAnswer::Decline, DecisionAnswer::Choose)
        }
        DecisionRequest::SelectGoal { .. } => DecisionAnswer::Choose(0),
        DecisionRequest::Narrative { .. } | DecisionRequest::Assignment { .. } | DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
    });
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let log = seen.borrow();
    let candidates = log.iter().find_map(|r| match r {
        DecisionRequest::NextAction { candidates, .. } => Some(candidates.clone()),
        _ => None,
    }).expect("the action choice was put to the point");
    let mine = candidates.iter().find(|c| c.step == "go?to=mine").expect("the plan would go to the mine");
    assert!(mine.beliefs.iter().any(hazard), "what the actor learned of the mine's hazard goes with the step: {:?}", mine.beliefs);
    assert!(mine.beliefs.iter().any(|b| b.get("belief") == Some(&"mine.is_place".into())));
    let sent = k.take_dispatched();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].action_type.as_str(), sent[0].parameters.get("to")), ("go", Some(&"market".into())), "the host sent the actor where it learned there is no hazard");

    // With nobody answering, the reference order stands: the plan's first step.
    let mut plain = camp_kernel(camp_world());
    plain.start().unwrap();
    plain.step(1, 100).unwrap();
    let sent = plain.take_dispatched();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].action_type, "go");
}
