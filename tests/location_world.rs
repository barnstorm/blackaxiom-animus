//! An actor's location follows its individual (ANIMUS AUTH-005; spec 5.3 step 2, 15).
//!
//! `AgentRecord.location` is a projection when a world is present: written from the world's committed
//! `individual.arrived` (what `core:relocate_individual` commits), and taken up from the individual's record
//! (`place_id`, asked as `SharedQuery::EntityAttr`) when an actor with no location of its own is taken up
//! beside the stream: at registration, at creation and at a restore. This is the engine-side piece of what
//! `blackaxiom-link` did for an actor's whereabout ("its record follows its individual"). An actor's own
//! whereabout is not information it may lack: the projection is applied before visibility sorts observations
//! (5.3, steps 2 and 3), so an arrival others cannot see still moves the actor. Nothing is guessed: an arrival
//! that does not say where writes nothing. An abstract domain without arrivals runs without position (AN-V042).

use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::AgentRecord;
use animus::vocabulary::{event, world};
use nexus::ownership::family;
use nexus::provider::{ProjectionPage, PUBLIC_POLICY, WITNESSED};
use nexus::{cap, Cursor, ErrorCode, Event, Frontier, Intent, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, SharedQuery, Status, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// A world that is neither EDICT nor the reference world, reached only through `nexus::Provider`. It keeps
/// where each individual is (the `place_id` of its record) and commits `individual.arrived` in EDICT's shape
/// when the test lets it.
#[derive(Clone, Default)]
struct Places(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    events: Vec<Event>,
    /// individual -> where it is.
    places: BTreeMap<String, String>,
    /// Every shared query asked, in order.
    asked: Vec<Value>,
}

impl Places {
    fn frontier(&self) -> Frontier {
        let inner = self.0.lock().unwrap();
        Frontier { revision: Revision(format!("r{}", inner.events.len())), cursor: inner.events.len() as u64, tick: 1_000_000 }
    }

    fn push_event(&self, event_type: &str, subjects: Vec<&str>, payload: Value, visibility: &str) {
        let mut inner = self.0.lock().unwrap();
        let seq = inner.events.len() as u64 + 1;
        inner.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick: 1,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: subjects.into_iter().map(str::to_string).collect(),
            payload,
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: visibility.into(),
            schema_version: 1,
        });
    }

    /// The world holds where an individual is, before any kernel knew: no event is committed.
    fn place(&self, individual: &str, place: &str) {
        self.0.lock().unwrap().places.insert(individual.into(), place.into());
    }

    /// The world moves an individual and commits `individual.arrived`, as `core:relocate_individual` does:
    /// the individual and the place are the subjects, the payload holds `individual` and `place`.
    fn arrive(&self, individual: &str, place: &str, visibility: &str) {
        self.place(individual, place);
        self.push_event(
            world::INDIVIDUAL_ARRIVED,
            vec![individual, place],
            Value::map([("individual", individual.into()), ("place", place.into())]),
            visibility,
        );
    }

    /// An arrival that does not say where: nothing may be guessed from it.
    fn arrive_unsaid(&self, individual: &str) {
        self.push_event(world::INDIVIDUAL_ARRIVED, vec![individual], Value::map([("individual", individual.into())]), PUBLIC_POLICY);
    }

    fn asked(&self) -> Vec<Value> {
        self.0.lock().unwrap().asked.clone()
    }
}

impl Provider for Places {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        let query = SharedQuery::try_from_value(q)?.expect("a shared query");
        self.0.lock().unwrap().asked.push(q.clone());
        let items = match query {
            SharedQuery::EntityAttr { entity_id, key } if key == world::PLACE_ATTR => {
                self.0.lock().unwrap().places.get(&entity_id).map(|p| Value::map([("value", p.as_str().into())])).into_iter().collect()
            }
            _ => Vec::new(),
        };
        Ok(ProjectionPage { frontier: self.frontier(), items })
    }
    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        let (events, next_cursor) = {
            let inner = self.0.lock().unwrap();
            (
                inner.events.iter().filter(|e| e.sequence > after).take(limit).filter(|e| o.may_read(&e.visibility) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect(),
                inner.events.len() as u64,
            )
        };
        Ok(nexus::provider::EventPage { events, next_cursor, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        Ok(Receipt::rejected(&intent.operation_id, &nexus::NexusError::new(ErrorCode::Unsupported, "not taken")))
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        Ok(Receipt::new(operation_id, Status::Queued))
    }
}

/// A kernel with three actors: `agent:a` is `person:a` in the world and has no location of its own; `agent:b`
/// has no world entity; `agent:c` is `person:c` and was authored at `authored`.
fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("places", 1));
    let mut a = AgentRecord::new("agent:a", "traveller");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.create_agent(AgentRecord::new("agent:b", "traveller")).unwrap();
    let mut c = AgentRecord::new("agent:c", "traveller");
    c.world_entity = Some(RecordRef::new("tiny:world", "person", "c").unwrap());
    c.location = Some("authored".into());
    k.create_agent(c).unwrap();
    k
}

fn with_world() -> (Places, AnimusKernel) {
    let world = Places::default();
    let mut k = kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    (world, k)
}

fn location(k: &AnimusKernel, id: &str) -> Option<String> {
    k.agents[id].location.clone()
}

#[test]
fn an_actor_follows_its_individuals_arrival() {
    let (world, mut k) = with_world();
    // The world commits: a's individual arrives at the square, and so does a stranger's.
    world.arrive("person:a", "square", PUBLIC_POLICY);
    world.arrive("person:x", "square", PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(location(&k, "agent:a").as_deref(), Some("square"), "the actor is where the world put its individual");
    assert_eq!(location(&k, "agent:b"), None, "a stranger's arrival moves nobody else");
    assert_eq!(location(&k, "agent:c").as_deref(), Some("authored"), "and touches no other actor");
    let logged = k.filter_events(Some("agent:a"), Some(event::LOCATION_PROJECTED));
    assert!(logged.iter().any(|e| e.correlation_id == "square" && e.reason_code == "COMMITTED"), "the projection is logged (spec 19)");
    assert!(k.filter_events(Some("agent:b"), Some(event::LOCATION_PROJECTED)).is_empty());
    // It follows the next arrival.
    world.arrive("person:a", "gate", PUBLIC_POLICY);
    k.step(2, 100).unwrap();
    assert_eq!(location(&k, "agent:a").as_deref(), Some("gate"), "and follows the next arrival");
    // In the snapshot, as it always was.
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("places", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(location(&restored, "agent:a").as_deref(), Some("gate"), "durable");
    assert_eq!(restored.state_hash(), k.state_hash());
}

#[test]
fn an_actor_follows_its_own_arrival_whatever_others_may_see_and_nothing_is_guessed() {
    let (world, mut k) = with_world();
    // Only person:z may see the arrival. An actor's own whereabout is not information it may lack: 5.3 applies
    // events to the projections (step 2) before it sorts observations by visibility (step 3).
    let mut payload = Value::map([("individual", "person:a".into()), ("place", "harbour".into())]).as_map().cloned().unwrap();
    payload.insert("witnesses".into(), Value::List(vec!["person:z".into()]));
    world.place("person:a", "harbour");
    world.push_event(world::INDIVIDUAL_ARRIVED, vec!["person:a", "harbour"], Value::Map(payload.into()), WITNESSED);
    // An arrival that does not say where: nothing is written.
    world.arrive_unsaid("person:c");
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(location(&k, "agent:a").as_deref(), Some("harbour"), "moved, though it is no witness of its own arrival");
    assert_eq!(location(&k, "agent:c").as_deref(), Some("authored"), "an arrival with no place changes nothing");
    assert!(k.filter_events(Some("agent:c"), Some(event::LOCATION_PROJECTED)).is_empty(), "and logs nothing");
}

/// In the composition profile (no world of the kernel's own) an actor with a world entity and no location of its own
/// takes up the place the world holds its individual at through the contract, at its first collection (B2); an
/// authored location is kept and an actor with no world entity is asked nothing.
#[test]
fn in_the_composition_profile_an_actor_takes_up_its_place_at_the_first_collection() {
    let world = Places::default();
    world.place("person:a", "tavern");
    world.place("person:c", "square");
    let mut k = kernel();
    assert!(k.provider_mut("nexus").is_none(), "no world of its own: the composition hands the world over at B2");
    k.start().unwrap();
    let _ = nexus::DecisionCollector::collect_decisions(&mut k, "tx:1", 2, &world, &nexus::Observer::unrestricted("animus"), 100).unwrap();
    assert_eq!(location(&k, "agent:a").as_deref(), Some("tavern"), "taken up through the contract world at the first collection");
    assert_eq!(location(&k, "agent:c").as_deref(), Some("authored"), "an authored location is kept");
    assert_eq!(location(&k, "agent:b"), None, "an actor with no world entity is asked nothing");
    assert!(world.asked().iter().any(|q| q.get("entity_id").and_then(Value::as_str) == Some("person:a")), "asked as the shared query: {:?}", world.asked());
}

#[test]
fn an_actor_with_no_location_of_its_own_starts_where_its_individual_is() {
    let world = Places::default();
    world.place("person:a", "tavern");
    world.place("person:c", "square");
    let mut k = kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    assert_eq!(location(&k, "agent:a").as_deref(), Some("tavern"), "taken up from the individual's record at registration");
    assert_eq!(location(&k, "agent:c").as_deref(), Some("authored"), "a location the actor was authored with is kept: the world said nothing about a change");
    assert_eq!(location(&k, "agent:b"), None, "an actor with no world entity is asked nothing");
    let asked = world.asked();
    assert!(!asked.iter().any(|q| q.get("entity_id").and_then(Value::as_str) == Some("agent:b")));
    assert!(
        asked.iter().any(|q| q.get("entity_id").and_then(Value::as_str) == Some("person:a") && q.get("key").and_then(Value::as_str) == Some(world::PLACE_ATTR)),
        "asked as the shared query, with the record's own attribute"
    );

    // Created while the world is registered.
    world.place("person:d", "mill");
    let mut d = AgentRecord::new("agent:d", "traveller");
    d.world_entity = Some(RecordRef::new("tiny:world", "person", "d").unwrap());
    k.create_agent(d).unwrap();
    assert_eq!(location(&k, "agent:d").as_deref(), Some("mill"), "taken up at creation");

    // Restored beside the stream: an actor that had none when saved takes up where the world now holds its
    // individual; what the snapshot held stays.
    let mut e = AgentRecord::new("agent:e", "traveller");
    e.world_entity = Some(RecordRef::new("tiny:world", "person", "e").unwrap());
    k.create_agent(e).unwrap();
    assert_eq!(location(&k, "agent:e"), None, "the world has no place for it yet");
    let snapshot = k.export_snapshot();
    world.place("person:e", "dock");
    let mut restored = AnimusKernel::new(KernelConfig::new("places", 1));
    restored.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(location(&restored, "agent:e").as_deref(), Some("dock"), "taken up at the restore");
    assert_eq!(location(&restored, "agent:a").as_deref(), Some("tavern"), "and what the snapshot held stays");
}
