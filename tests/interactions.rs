//! What an actor may do is checked when it does it, and what it learns of a place it learns as itself (BA-CAR-001
//! AN-02.T3, AN-09.T2, AN-09.T3; spec 3: "Re-read the necessary facts. Revalidate the action"; spec 10.2; spec 14.3:
//! "An agent discovers available affordances through its observations or authorized queries").

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
use animus::vocabulary::{event, world};
use animus::world_provider::{Location, ReferenceGraphWorld};
use animus::GoapState;
use nexus::provider::ProjectionPage;
use nexus::{cap, Cursor, DecisionCollector, Event, Frontier, Observer, Provider, RecordRef, Result, Revision, ServiceDescriptor, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

fn goal(id: &str, desired: GoapState) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: desired,
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }
}

fn action(id: &str, preconditions: GoapState, effects: GoapState, capabilities: &[&str], parameters: Vec<ActionParam>) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions,
        predicted_effects: effects,
        cost: 1,
        duration_ticks: 1,
        required_capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        required_reservations: vec![],
        interruptible: true,
        parameters,
    }
}

fn tell(k: &mut AnimusKernel, who: &str, subject: &str, predicate: &str, value: Value, tick: i64) {
    k.push_observation(Observation { recipient: who.into(), subject: subject.into(), predicate: predicate.into(), value, tick, source: "scout".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
}

/// The world's answer to each outstanding intent: done.
fn settle(k: &mut AnimusKernel, tick: i64) {
    for i in k.intents.values().filter(|i| !i.status.is_terminal()).map(|i| i.intent_id.clone()).collect::<Vec<_>>() {
        k.apply_outcome(ActionOutcome { intent_id: i.clone(), outcome_id: format!("done:{i}"), status: IntentStatus::Committed, completion_tick: tick, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
    }
}

fn rejections(k: &AnimusKernel, who: &str) -> Vec<(String, Option<Value>)> {
    k.filter_events(Some(who), Some(event::PLAN_REJECTED)).iter().map(|e| (e.reason_code.clone(), e.detail.get("step").cloned())).collect()
}

/// AN-02.T3: "Invalid or stale bindings do not mutate the world." The keeper calms restless places nobody guards,
/// and plans to calm two, one after the other. Once the first is done the keeper learns a guard now stands at the
/// second. That is a condition of the binding, not a precondition of the action, so the plan does not rest on it and
/// stays valid; the step bound to the guarded place is checked as it is about to go out, and no intent for it is
/// made. plan.rejected names the step and why, and the keeper decides again.
#[test]
fn a_step_whose_target_is_no_longer_what_it_was_bound_for_is_not_sent() {
    let mut k = AnimusKernel::new(KernelConfig::new("stale", 4));
    k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
    let calm = action(
        "action:calm",
        GoapState::from([("{target}.restless".into(), true.into())]),
        GoapState::from([("{target}.restless".into(), false.into())]),
        &[],
        vec![ActionParam { name: "target".into(), believed: "restless".into(), equals: Some(true.into()), rank_by: None, also: vec![("guarded".into(), false.into())] }],
    );
    k.actions = vec![calm];
    k.goals = vec![goal("goal:quiet", GoapState::from([("place:a.restless".into(), false.into()), ("place:b.restless".into(), false.into())]))];
    tell(&mut k, "agent:1", "place:a", "restless", true.into(), 0);
    tell(&mut k, "agent:1", "place:b", "restless", true.into(), 0);
    tell(&mut k, "agent:1", "place:a", "guarded", false.into(), 0);
    tell(&mut k, "agent:1", "place:b", "guarded", false.into(), 0);
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["action:calm?target=place:a", "action:calm?target=place:b"]);
    let first = k.take_dispatched();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].parameters.get("target"), Some(&"place:a".into()));
    settle(&mut k, 1);
    // A guard now stands at place b, and the keeper hears of it before its next step goes out.
    tell(&mut k, "agent:1", "place:b", "guarded", true.into(), 1);
    k.step(2, 10).unwrap();
    let sent = k.take_dispatched();
    assert!(sent.iter().all(|i| i.parameters.get("target") != Some(&"place:b".into())), "nothing went out for place b: {sent:?}");
    assert!(
        rejections(&k, "agent:1").contains(&("UNBELIEVED_BINDING".to_string(), Some("action:calm?target=place:b".into()))),
        "{:?}",
        rejections(&k, "agent:1")
    );
    assert!(k.intents.values().all(|i| i.parameters.get("target") != Some(&"place:b".into())), "and no intent was made for it");
}

fn grant_event(sequence: u64, event_type: &str, subjects: &[&str], action: &str) -> Event {
    Event {
        event_id: format!("tiny:ev:{sequence}"),
        source: "tiny:world".into(),
        sequence,
        tick: 1,
        event_type: event_type.into(),
        actor_id: None,
        subject_ids: subjects.iter().map(|s| s.to_string()).collect(),
        payload: Value::map([("id", "grant:1".into()), ("action", action.into()), ("effect", "allow".into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: nexus::provider::PUBLIC_POLICY.into(),
        schema_version: 1,
    }
}

/// AN-09.T2: "The runtime does not execute a stale or unauthorized interaction." The trader plans to fetch goods and
/// then sell them, which the world lets it do. The world revokes the grant while the goods are fetched: the sale is
/// never sent, plan.rejected says MISSING_CAPABILITY for that step, and the trader, deciding again, finds no plan.
#[test]
fn a_capability_the_world_revokes_after_planning_stops_the_step_that_needs_it() {
    let mut k = AnimusKernel::new(KernelConfig::new("revoked", 4));
    let mut a = AgentRecord::new("agent:a", "trader");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.actions = vec![
        action("action:fetch", GoapState::new(), GoapState::from([("goods.fetched".into(), true.into())]), &[], vec![]),
        action("action:sell", GoapState::from([("goods.fetched".into(), true.into())]), GoapState::from([("goods.sold".into(), true.into())]), &["trade"], vec![]),
    ];
    k.goals = vec![goal("goal:sell", GoapState::from([("goods.sold".into(), true.into())]))];
    DecisionCollector::observe_events(&mut k, &[grant_event(1, world::AUTHORITY_GRANTED, &["person:a"], "trade").into()]).unwrap();
    assert!(k.agents["agent:a"].capabilities.contains("trade"));
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.plans["agent:a"].steps, vec!["action:fetch", "action:sell"]);
    assert_eq!(k.take_dispatched().iter().map(|i| i.action_type.clone()).collect::<Vec<_>>(), vec!["action:fetch"]);
    settle(&mut k, 1);
    DecisionCollector::observe_events(&mut k, &[grant_event(2, world::AUTHORITY_REVOKED, &["grant:1", "person:a"], "trade").into()]).unwrap();
    assert!(!k.agents["agent:a"].capabilities.contains("trade"), "the world ended the grant");
    for t in 2..5 {
        k.step(t, 10).unwrap();
        assert!(k.take_dispatched().iter().all(|i| i.action_type != "action:sell"), "no sale goes out at tick {t}");
    }
    assert!(k.intents.values().all(|i| i.action_type != "action:sell"));
    assert!(rejections(&k, "agent:a").contains(&("MISSING_CAPABILITY".to_string(), Some("action:sell".into()))), "{:?}", rejections(&k, "agent:a"));
}

// ------------------------------------------------------------------------------------------- asking as the actor

/// A world whose cellar only those granted `secret:cellar` may know of; it remembers who asked.
#[derive(Clone, Default)]
struct Cellar(Arc<Mutex<Vec<Observer>>>);

impl Provider for Cellar {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:cellar", "tiny_cellar", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), animus::world_provider::topology::LOCATIONS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&Frontier>, query: &Value, o: &Observer) -> Result<ProjectionPage> {
        let mut items = vec![];
        if query.get("kind").and_then(Value::as_str) == Some("location") {
            self.0.lock().unwrap().push(o.clone());
            if query.get("location").and_then(Value::as_str) == Some("cellar") && o.may_read("secret:cellar") {
                items.push(Value::map([("id", "cellar".into()), ("affordances", Value::List(vec!["example:hide".into()]))]));
            }
        }
        Ok(ProjectionPage { frontier: self.get_frontier("world")?, items })
    }
    fn read_events(&self, _scope: &str, _after: Cursor, through: Option<Cursor>, _filter: &nexus::EventFilter, _o: &Observer, _limit: usize) -> Result<nexus::provider::EventPage> {
        Ok(nexus::provider::EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("world")? })
    }
}

/// AN-02.T3: "Grounding does not expose hidden facts." The kernel is registered with the world under an unrestricted
/// observer, yet an actor's question goes out under the actor's own observer: the actor the host granted
/// `secret:cellar` learns what the cellar offers and can bind a hiding action to it; the other learns nothing, holds
/// no belief about the cellar and has no candidate for the action.
#[test]
fn an_actor_asks_the_world_as_itself_and_grounds_only_on_what_it_may_read() {
    let world = Cellar::default();
    let mut k = AnimusKernel::new(KernelConfig::new("hidden", 4));
    for id in ["agent:told", "agent:not"] {
        k.create_agent(AgentRecord::new(id, "thief")).unwrap();
    }
    k.set_agent_observer_policies("agent:told", BTreeSet::from(["secret:cellar".to_string()])).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    let told = k.ask_location("tiny:cellar", "agent:told", "cellar").unwrap();
    let not = k.ask_location("tiny:cellar", "agent:not", "cellar").unwrap();
    assert_eq!(told.get("affordances"), Some(&Value::List(vec!["example:hide".into()])));
    assert_eq!(not, Value::Null, "the cellar is hidden from it");
    let askers: Vec<(String, bool)> = world.0.lock().unwrap().iter().map(|o| (o.id.clone(), o.unrestricted)).collect();
    assert_eq!(askers, vec![("agent:told".to_string(), false), ("agent:not".to_string(), false)], "each asked as itself, never as the kernel");
    k.start().unwrap();
    k.step(1, 10).unwrap();
    let hide = action(
        "action:hide",
        GoapState::new(),
        GoapState::from([("hidden".into(), true.into())]),
        &[],
        vec![ActionParam { name: "place".into(), believed: "offers".into(), equals: Some(Value::List(vec!["example:hide".into()])), rank_by: None, also: vec![] }],
    );
    assert_eq!(hide.ground(&k.beliefs["agent:told"]).iter().map(|g| g.id.clone()).collect::<Vec<_>>(), vec!["action:hide?place=cellar"]);
    assert!(hide.ground(&k.beliefs["agent:not"]).is_empty(), "no candidate from a fact it may not read");
    assert_eq!(k.beliefs["agent:not"].get("cellar", "offers"), &Value::Unknown);
}

// ---------------------------------------------------------------------------- two representations of a place

/// A world of positions: things lie at points and a place is a disc around its centre. What a place offers is not
/// stored anywhere; it is what the things inside the disc afford (an anvil smithing, a stall trade). The graph world
/// stores a list of affordances on each node instead.
#[derive(Clone, Default)]
struct Plane(Arc<Mutex<PlaneInner>>);

#[derive(Default)]
struct PlaneInner {
    things: Vec<(&'static str, i64, i64)>,
    places: BTreeMap<&'static str, (i64, i64, i64)>,
    asked: Vec<String>,
}

impl Provider for Plane {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:plane", "tiny_plane", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), animus::world_provider::topology::LOCATIONS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&Frontier>, query: &Value, _o: &Observer) -> Result<ProjectionPage> {
        let mut inner = self.0.lock().unwrap();
        let mut items = vec![];
        if query.get("kind").and_then(Value::as_str) == Some("location") {
            let name = query.get("location").and_then(Value::as_str).unwrap_or("").to_string();
            inner.asked.push(name.clone());
            if let Some(&(cx, cy, r)) = inner.places.get(name.as_str()) {
                let mut offers: Vec<Value> = inner
                    .things
                    .iter()
                    .filter(|(_, x, y)| (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r)
                    .map(|(thing, _, _)| match *thing {
                        "anvil" => "example:smith",
                        _ => "example:trade",
                    })
                    .map(Value::from)
                    .collect();
                offers.sort();
                offers.dedup();
                items.push(Value::map([("id", name.as_str().into()), ("affordances", Value::List(offers))]));
            }
        }
        Ok(ProjectionPage { frontier: self.get_frontier("world")?, items })
    }
    fn read_events(&self, _scope: &str, _after: Cursor, through: Option<Cursor>, _filter: &nexus::EventFilter, _o: &Observer, _limit: usize) -> Result<nexus::provider::EventPage> {
        Ok(nexus::provider::EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("world")? })
    }
}

fn smith_kernel(name: &str) -> AnimusKernel {
    let mut cfg = KernelConfig::new(name, 1);
    cfg.discover_locations = true;
    let mut k = AnimusKernel::new(cfg);
    let mut smith = AgentRecord::new("agent:1", "smith");
    smith.location = Some("forge".into());
    k.create_agent(smith).unwrap();
    k.goals = vec![goal("goal:work", GoapState::from([("agent.working".into(), true.into())]))];
    let smith_work = Value::List(vec!["example:smith".into()]);
    k.actions = vec![action(
        "action:work",
        GoapState::from([("{place}.offers".into(), smith_work.clone())]),
        GoapState::from([("agent.working".into(), true.into())]),
        &[],
        vec![ActionParam { name: "place".into(), believed: "offers".into(), equals: Some(smith_work), rank_by: None, also: vec![] }],
    )];
    k
}

/// AN-09.T3: "Equivalent interaction semantics work with two different environment representations." The same smith,
/// goal and action definition run once against the reference graph world (a node listing its affordances) and once
/// against a world of positions (a place is a disc, its offers are what the things inside it afford). Nobody asks on
/// the smith's behalf: the kernel's tick asks each world what the smith's present place offers, as the smith, and
/// the smith works there in both, with the same intent. Asked once: a place the smith has a belief about is not asked
/// about again.
#[test]
fn the_tick_discovers_the_same_interaction_in_two_representations_of_a_place() {
    let mut graph_world = ReferenceGraphWorld::new("world");
    let mut forge = Location::new("forge");
    forge.affordances = vec!["example:smith".into()];
    graph_world.set_location(forge, None);
    let mut graph = smith_kernel("graph");
    graph.register_provider(Box::new(graph_world)).unwrap();

    let plane = Plane::default();
    {
        let mut inner = plane.0.lock().unwrap();
        inner.things = vec![("anvil", 2, 1), ("stall", 40, 40)];
        inner.places.insert("forge", (0, 0, 5));
        inner.places.insert("market", (40, 41, 5));
    }
    let mut physical = smith_kernel("physical");
    physical.register_nexus_provider(Box::new(plane.clone()), Observer::unrestricted("animus")).unwrap();

    let mut sent = vec![];
    for k in [&mut graph, &mut physical] {
        k.start().unwrap();
        assert!(k.beliefs.get("agent:1").map_or(true, |b| b.get("forge", "offers") == &Value::Unknown), "nothing known before the tick");
        k.step(1, 10).unwrap();
        k.step(2, 10).unwrap();
        assert_eq!(k.beliefs["agent:1"].get("forge", "offers"), &Value::List(vec!["example:smith".into()]));
        let out = k.take_dispatched();
        assert_eq!(out.len(), 1, "{out:?}");
        sent.push((out[0].action_type.clone(), out[0].parameters.clone()));
    }
    assert_eq!(sent[0], sent[1], "the same intent from both representations");
    assert_eq!(sent[0], ("action:work".to_string(), Value::map([("place", "forge".into())])));
    assert_eq!(plane.0.lock().unwrap().asked, vec!["forge"], "the tick asked about where the smith is, once");
}

/// AN-02.T2: "The selected instance retains its target and parameters through planning, dispatch, outcome processing
/// and restoration." One definition, two bindings: the plan names both, the first intent carries its target and keeps
/// it after the world's outcome, the kernel saved after that outcome restores into a fresh kernel with the plan and
/// its bindings, and the restored kernel sends the second binding, exactly as the saved one does.
#[test]
fn a_binding_survives_planning_dispatch_outcome_and_restoration() {
    let build = || {
        let mut k = AnimusKernel::new(KernelConfig::new("binding", 4));
        k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
        k.actions = vec![action(
            "action:calm",
            GoapState::from([("{target}.restless".into(), true.into())]),
            GoapState::from([("{target}.restless".into(), false.into())]),
            &[],
            vec![ActionParam { name: "target".into(), believed: "restless".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
        )];
        k.goals = vec![goal("goal:quiet", GoapState::from([("place:a.restless".into(), false.into()), ("place:b.restless".into(), false.into())]))];
        k
    };
    let mut k = build();
    tell(&mut k, "agent:1", "place:a", "restless", true.into(), 0);
    tell(&mut k, "agent:1", "place:b", "restless", true.into(), 0);
    k.start().unwrap();
    k.step(1, 10).unwrap();
    let steps = vec!["action:calm?target=place:a".to_string(), "action:calm?target=place:b".to_string()];
    assert_eq!(k.plans["agent:1"].steps, steps, "planning: both bindings, from one definition");
    let first = k.take_dispatched();
    assert_eq!(first.len(), 1);
    let first_id = first[0].intent_id.clone();
    assert_eq!(first[0].parameters, Value::map([("target", "place:a".into())]), "dispatch");
    settle(&mut k, 1);
    assert_eq!(k.intents[&first_id].status, IntentStatus::Committed);
    assert_eq!(k.intents[&first_id].parameters, Value::map([("target", "place:a".into())]), "outcome processing keeps the binding");

    let mut restored = build();
    restored.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(restored.state_hash(), k.state_hash());
    assert_eq!(restored.plans["agent:1"].steps, steps, "restoration");
    assert_eq!(restored.intents[&first_id].parameters, Value::map([("target", "place:a".into())]));
    restored.start().unwrap();
    for kernel in [&mut k, &mut restored] {
        kernel.step(2, 10).unwrap();
    }
    let (live, again) = (k.take_dispatched(), restored.take_dispatched());
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].parameters, Value::map([("target", "place:b".into())]), "the restored kernel sends the second binding");
    assert_eq!((live[0].action_type.clone(), live[0].parameters.clone(), live[0].intent_id.clone()), (again[0].action_type.clone(), again[0].parameters.clone(), again[0].intent_id.clone()));
}
