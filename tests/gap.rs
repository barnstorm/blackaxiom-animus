//! A gap in a provider's event stream resynchronizes the affected scope (spec 6.3, 18; V-016), and an observation
//! that does not fit the queue is carried forward, never dropped, on either path and wherever the kernel makes it
//! (spec 13; V-021).

use animus::beliefs::{Observation, PerceptionRecipients, PerceptionRule, PerceptionSource};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::ActivePlan;
use animus::types::AgentRecord;
use animus::vocabulary::event;
use animus::world_provider::{ProviderInfo, WorldSnapshot, WorldProvider};
use nexus::provider::{EventPage, ProjectionPage, PUBLIC_POLICY, WITNESSED};
use nexus::{DecisionCollector, ErrorCode, Event, Fact, Frontier, NexusError, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// A host's feed under its own sequence numbers: it commits what it is told to, can lose an event (a sequence
/// nothing committed) and answers a snapshot of what it is told to hold.
#[derive(Clone, Default)]
struct Feed(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    events: Vec<Event>,
    facts: Vec<Fact>,
    snapshot_cursor: u64,
    /// What the feed answers to a query, by the query's `kind`.
    answers: BTreeMap<String, Value>,
}

impl Feed {
    fn commit(&self, sequence: u64, subject: &str, payload: Value, witnesses: Option<Vec<&str>>) {
        // A witnessed event names its witnesses in its payload, under `witnesses` (NEXUS's rule, `may_see`).
        let payload = match witnesses {
            Some(ref names) => {
                let mut fields = payload.as_map().cloned().unwrap_or_default();
                fields.insert("witnesses".into(), Value::List(names.iter().map(|n| Value::from(*n)).collect()));
                Value::Map(fields)
            }
            None => payload,
        };
        self.0.lock().unwrap().events.push(Event {
            event_id: format!("provider:world:event:{sequence}"),
            source: "provider:world".into(),
            sequence,
            tick: 1,
            event_type: "thing.changed".into(),
            actor_id: None,
            subject_ids: vec![subject.into()],
            payload,
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: witnesses.map_or_else(|| PUBLIC_POLICY.to_string(), |_| WITNESSED.to_string()),
            schema_version: 1,
        });
    }

    /// What the feed answers to a query of this kind.
    fn answers(&self, kind: &str, value: Value) {
        self.0.lock().unwrap().answers.insert(kind.into(), value);
    }

    /// What the feed answers to `snapshot`: these facts, as of `cursor`.
    fn snapshot_is(&self, cursor: u64, facts: Vec<Fact>) {
        let mut f = self.0.lock().unwrap();
        f.snapshot_cursor = cursor;
        f.facts = facts;
    }
}

impl WorldProvider for Feed {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "provider:world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        let f = self.0.lock().unwrap();
        Ok(WorldSnapshot { revision: "r1".into(), cursor: f.snapshot_cursor, watermark: 1000, facts: f.facts.clone() })
    }
    fn watermark(&self) -> Tick {
        1000
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        let f = self.0.lock().unwrap();
        Ok(f.events.iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }
    fn query(&self, query: &Value) -> Result<Value> {
        Ok(query.get("kind").and_then(Value::as_str).and_then(|kind| self.0.lock().unwrap().answers.get(kind).cloned()).unwrap_or(Value::Null))
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "read only"))
    }
    fn status(&self, command_id: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::UnknownReference, command_id))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}

fn cursor_of(k: &AnimusKernel) -> i64 {
    k.canonical_state().get("provider_cursors").and_then(|c| c.get("provider:world")).and_then(Value::as_int).unwrap_or(-1)
}

fn held(k: &AnimusKernel, agent: &str, key: &str) -> Value {
    let (subject, predicate) = key.rsplit_once('.').unwrap();
    k.beliefs[agent].get(subject, predicate).clone()
}

fn sources_of(k: &AnimusKernel, agent: &str, key: &str) -> BTreeSet<String> {
    let (subject, predicate) = key.rsplit_once('.').unwrap();
    k.beliefs[agent].beliefs.get(&(subject.to_string(), predicate.to_string())).map(|b| b.sources.clone()).unwrap_or_default()
}

fn plan_on(dependency: &str) -> ActivePlan {
    ActivePlan { goal_id: "goal:go".into(), steps: vec![format!("go?to={dependency}")], next_step: 0, cost: 1, dependencies: BTreeSet::from([dependency.to_string()]), valid: true }
}

fn believe(k: &mut AnimusKernel, agent: &str, key: &str, value: Value) {
    let (subject, predicate) = key.rsplit_once('.').unwrap();
    k.beliefs.get_mut(agent).unwrap().observe(Observation {
        recipient: agent.into(),
        subject: subject.into(),
        predicate: predicate.into(),
        value,
        tick: 0,
        source: "setup".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    });
}

/// A sensor that notes every event: `counter.news` is the event's `note`.
fn news_rule() -> PerceptionRule {
    PerceptionRule {
        id: "perception:news".into(),
        event_type: "*".into(),
        subject: PerceptionSource::Literal("counter".into()),
        predicate: PerceptionSource::Literal("news".into()),
        value: PerceptionSource::Payload("note".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: vec![],
    }
}

/// A public event number `n` that the news sensor notes.
fn news_event(n: u64) -> Event {
    Event {
        event_id: format!("edict:ev:{n}"),
        source: "edict:world".into(),
        sequence: n,
        tick: 1,
        event_type: "probe:seen".into(),
        actor_id: None,
        subject_ids: vec![format!("s{n}")],
        payload: Value::map([("note", (n as i64).into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: PUBLIC_POLICY.into(),
        schema_version: 1,
    }
}

/// A world with nothing in it, for the composition path.
struct NoWorld;

impl Provider for NoWorld {
    fn describe(&self) -> ServiceDescriptor {
        ServiceDescriptor::new("nowhere:world", "nothing", "1")
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&Frontier>, _q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        Ok(ProjectionPage { frontier: self.get_frontier("w")?, items: vec![] })
    }
    fn read_events(&self, _scope: &str, _after: nexus::Cursor, through: Option<nexus::Cursor>, _f: &nexus::EventFilter, _o: &Observer, _l: usize) -> Result<EventPage> {
        Ok(EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("w")? })
    }
}

/// Spec 13: "Carry deferred work forward. Record backlog and oldest-event age." A page of committed events larger
/// than the observation queue is carried forward on the own-provider path too, in order, and nothing is dropped
/// (V-021: the queue keeps its bound; what does not fit is work waiting, refused by nobody). The backlog and the
/// age of the oldest carried event are reported with the tick's diagnostics.
#[test]
fn a_refused_observation_is_carried_forward_on_the_own_provider_path() {
    let mut cfg = KernelConfig::new("overflow", 1);
    cfg.max_queue_depth = 100;
    let mut k = AnimusKernel::new(cfg);
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.perception_rules = vec![news_rule()];
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    for i in 1..=256u64 {
        feed.commit(i, "x", Value::map([("note", (i as i64).into())]), None);
    }
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(100), "as many as the queue holds were perceived this tick");
    assert_eq!(k.backpressure_rejections, 0, "nothing was refused");
    assert_eq!(k.deferred_events(), 156, "the rest is carried");
    let backlog = k.inspect();
    assert_eq!((backlog.deferred_events, backlog.deferred_observations), (156, 0));
    assert_eq!(backlog.oldest_deferred_age, Some(0));
    assert_eq!(cursor_of(&k), 256, "the cursor is past the page: the provider is not asked for it again");
    k.step(2, 10).unwrap();
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(200));
    assert_eq!(k.inspect().deferred_events, 56);
    assert_eq!(k.inspect().oldest_deferred_age, Some(1), "the oldest carried event is one tick old");
    k.step(3, 10).unwrap();
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(256), "the last event of the page was perceived, not dropped");
    assert_eq!((k.deferred_events(), k.deferred_observations()), (0, 0));
    assert_eq!(k.backpressure_rejections, 0, "still nothing refused");
    // In order and complete: memory keeps the newest 64, and they are the last 64.
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes.iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, (193..=256).collect::<Vec<i64>>());
}

/// One committed event that teaches more actors than the queue holds: every one of them learns it, and nothing
/// is refused or lost (spec 13; V-021).
#[test]
fn one_event_to_more_agents_than_the_queue_holds_loses_nothing() {
    let mut cfg = KernelConfig::new("crowd", 1);
    cfg.max_queue_depth = 4;
    let mut k = AnimusKernel::new(cfg);
    for i in 0..6 {
        k.create_agent(AgentRecord::new(&format!("agent:{i}"), "watcher")).unwrap();
    }
    k.perception_rules = vec![news_rule()];
    k.start().unwrap();
    DecisionCollector::observe_events(&mut k, &[news_event(7)]).unwrap();
    assert_eq!(k.backpressure_rejections, 0, "nothing was refused");
    assert_eq!(k.deferred_observations(), 2, "what did not fit waits as carried work");
    assert_eq!(k.inspect().deferred_observations, 2);
    DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &NoWorld, &Observer::unrestricted("animus"), 10_000).unwrap();
    let told: Vec<String> = k.agents.keys().filter(|id| held(&k, id, "counter.news") != Value::Unknown).cloned().collect();
    assert_eq!(told.len(), 6, "every actor learned it: {told:?}");
    assert_eq!(held(&k, "agent:5", "counter.news"), Value::Int(7));
    assert_eq!((k.backpressure_rejections, k.deferred_observations()), (0, 0));
}

/// An observation the kernel itself makes for an actor (what a world answered to a query on the actor's behalf)
/// that does not fit the queue is carried, not dropped; carried observations are saved with the snapshot, as
/// carried events are (spec 13, 17).
#[test]
fn an_observation_the_kernel_itself_makes_that_does_not_fit_is_carried_and_saved() {
    let cfg = |id: &str| {
        let mut cfg = KernelConfig::new(id, 1);
        cfg.max_queue_depth = 1;
        cfg
    };
    let mut k = AnimusKernel::new(cfg("tell"));
    k.create_agent(AgentRecord::new("agent:a", "smith")).unwrap();
    let feed = Feed::default();
    feed.answers("location", Value::map([("id", "place:forge".into()), ("affordances", Value::List(vec!["example:smith".into()])), ("capacity", 3.into())]));
    k.register_provider(Box::new(feed.clone())).unwrap();
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "well".into(), predicate: "dry".into(), value: true.into(), tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    let answer = k.ask_location("provider:world", "agent:a", "place:forge").unwrap();
    assert!(answer.get("affordances").is_some());
    assert_eq!(k.backpressure_rejections, 0, "nothing was refused");
    assert_eq!(k.deferred_observations(), 2, "the place's offers and capacity wait for the queue");
    assert_eq!(k.inspect().oldest_deferred_age, Some(0));

    // Saved with the snapshot, and delivered after a restore.
    let mut r = AnimusKernel::new(cfg("tell"));
    r.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(r.deferred_observations(), 2, "carried observations are saved with the snapshot");
    r.start().unwrap();
    r.step(1, 100).unwrap();
    assert_eq!(held(&r, "agent:a", "well.dry"), Value::Bool(true));
    assert_eq!(held(&r, "agent:a", "place:forge.offers"), Value::List(vec!["example:smith".into()]));
    assert_eq!(held(&r, "agent:a", "place:forge.capacity"), Value::Int(3));
    assert_eq!(r.deferred_observations(), 0);
    assert_eq!(r.backpressure_rejections, 0);
}


/// Spec 6.3: "Detect missing sequences within each ordered stream. On a gap, suspend operations that depend on
/// affected facts and request a replacement snapshot." Spec 18: "Provider event gap | Resynchronize the affected
/// scope." V-016.
///
/// The stream holds 1, 2 and 4; 3 is lost. The contiguous events before the gap are perceived; the snapshot the
/// provider answers replaces what the actors held from it (each fact reaches the beliefs and the projection it
/// concerns, named as the snapshot's word, and teaches nobody else); a plan resting on a belief whose source is
/// the gapped provider is suspended and the actor wakes, while a plan on nothing of that provider's stands; one
/// kernel event records the resynchronization with the old and the new cursor; the stream resumes strictly after
/// the snapshot's cursor, so 4 comes back on the next poll as the next contiguous event.
#[test]
fn a_gap_resynchronizes_the_affected_scope() {
    let mut k = AnimusKernel::new(KernelConfig::new("gap", 1));
    for id in ["agent:a", "agent:b", "agent:c"] {
        k.create_agent(AgentRecord::new(id, "resident")).unwrap();
    }
    // agent:b is a world individual that was last seen at another place.
    k.agents.get_mut("agent:b").unwrap().world_entity = Some(RecordRef::new("provider:world", "person", "b").unwrap());
    k.agents.get_mut("agent:b").unwrap().location = Some("place:old".into());
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();

    // Tick 1: sequence 1 arrives whole; every actor learns the gate is open from the provider.
    feed.commit(1, "gate", Value::map([("open", true.into())]), None);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    for id in ["agent:a", "agent:b", "agent:c"] {
        assert_eq!(held(&k, id, "gate.open"), Value::Bool(true));
    }
    // What each holds before the gap: a plan on the gate it learned from the provider (b), one on a door it was
    // told of at setup (a), one on a well no provider spoke of (c).
    believe(&mut k, "agent:a", "door.open", true.into());
    believe(&mut k, "agent:c", "well.dry", true.into());
    k.plans.insert("agent:a".into(), plan_on("door.open"));
    k.plans.insert("agent:b".into(), plan_on("gate.open"));
    k.plans.insert("agent:c".into(), plan_on("well.dry"));
    for a in k.agents.values_mut() {
        a.next_decision_tick = 99;
    }

    // Sequence 3 is lost. The provider's snapshot at cursor 3 says the door is shut, where person:b is, and how
    // deep the river is; it says nothing of the gate.
    feed.commit(2, "lantern", Value::map([("open", true.into())]), Some(vec!["agent:a"]));
    feed.commit(4, "bell", Value::map([("open", true.into())]), None);
    feed.snapshot_is(
        3,
        vec![
            Fact::new("door", "open", false.into(), 1, "r1", "world.doors"),
            Fact::new("person:b", animus::vocabulary::world::PLACE_ATTR, "place:yard".into(), 1, "r1", "world.people"),
            Fact::new("river", "deep", true.into(), 1, "r1", "world.waters"),
        ],
    );
    let logged = k.event_log.len();
    k.step(2, 100).unwrap();

    // The contiguous event before the gap was perceived, by the one it names.
    assert_eq!(held(&k, "agent:a", "lantern.open"), Value::Bool(true), "the event before the gap is perceived");
    assert!(sources_of(&k, "agent:a", "lantern.open").contains("provider:world"));
    assert_eq!(held(&k, "agent:b", "lantern.open"), Value::Unknown, "a witnessed event still reaches only its witnesses");

    // The replacement snapshot reached the beliefs and the projection it concerns, and nobody else.
    assert_eq!(held(&k, "agent:a", "door.open"), Value::Bool(false), "the snapshot's fact replaces the stale belief");
    assert_eq!(sources_of(&k, "agent:a", "door.open"), BTreeSet::from(["snapshot:provider:world".to_string()]), "named as the snapshot's word");
    assert_eq!(held(&k, "agent:b", "door.open"), Value::Unknown, "an actor with no belief about the door is taught nothing (V-005)");
    assert_eq!(held(&k, "agent:c", "river.deep"), Value::Unknown, "a fact reaches only the beliefs it concerns");
    assert_eq!(k.agents["agent:b"].location.as_deref(), Some("place:yard"), "the place the snapshot holds for the actor's individual is its projection");
    assert_eq!(held(&k, "agent:b", "gate.open"), Value::Bool(true), "a belief the snapshot said nothing of stands");

    // Operations that depend on affected facts are suspended: a plan resting on a belief whose source is the
    // gapped provider is invalid and the actor wakes; a plan on nothing of that provider's stands.
    assert!(!k.plans["agent:a"].valid, "a plan resting on a changed fact is invalid, as a changed fact does today");
    assert!(!k.plans["agent:b"].valid, "a plan resting on a belief learned from the gapped provider is suspended though the value stands");
    assert!(k.agents["agent:b"].next_decision_tick <= 2, "and the actor wakes");
    assert!(k.plans["agent:c"].valid, "a plan resting on nothing of the gapped provider is not suspended");
    assert_eq!(k.agents["agent:c"].next_decision_tick, 99, "and that actor is not woken");

    // One kernel event records the resynchronization, with the old and the new cursor.
    let resyncs: Vec<_> = k.filter_events(None, Some(event::PROVIDER_RESYNCHRONIZED)).into_iter().cloned().collect();
    assert_eq!(resyncs.len(), 1, "one event for the resynchronization: {:?}", k.event_log.iter().skip(logged).collect::<Vec<_>>());
    assert_eq!((resyncs[0].entity.as_str(), resyncs[0].correlation_id.as_str(), resyncs[0].reason_code.as_str()), ("provider:world", "1->3", "HISTORY_GAP"));
    assert_eq!(k.resync_count, 1);
    assert_eq!(cursor_of(&k), 3, "the cursor is the snapshot's");

    // The stream resumes strictly after the snapshot's cursor: 4 is the next contiguous event, no second gap.
    assert_eq!(held(&k, "agent:a", "bell.open"), Value::Unknown, "the event after the gap was not perceived ahead of the snapshot");
    k.step(3, 100).unwrap();
    assert_eq!(held(&k, "agent:c", "bell.open"), Value::Bool(true));
    assert_eq!(cursor_of(&k), 4);
    assert_eq!(k.resync_count, 1, "and nothing was taken for a second gap");
}

fn told(k: &mut AnimusKernel, agent: &str, note: i64, tick: i64) -> Result<()> {
    k.push_observation(Observation { recipient: agent.into(), subject: "counter".into(), predicate: "news".into(), value: note.into(), tick, source: "host".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null })
}

/// Spec 13: "Carry deferred work forward. Record backlog and oldest-event age. Apply aging or a fair queue to
/// prevent starvation." Spec 6.3: "Detect missing sequences within each ordered stream." Work the kernel carries is
/// older than anything offered to it afterwards, and is delivered first: while committed events or observations
/// wait, an observation a host offers is refused with the queue's backpressure (V-021), as it is when the queue is
/// full, and is taken once the backlog is gone. Before, the queue had room between ticks while events still
/// waited, so the host's observation was delivered ahead of them.
#[test]
fn a_host_observation_offered_while_work_is_carried_waits_its_turn() {
    let mut cfg = KernelConfig::new("order", 1);
    cfg.max_queue_depth = 4;
    let mut k = AnimusKernel::new(cfg);
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.perception_rules = vec![news_rule()];
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    for i in 1..=10u64 {
        feed.commit(i, "x", Value::map([("note", (i as i64).into())]), None);
    }
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!((held(&k, "agent:a", "counter.news"), k.deferred_events()), (Value::Int(4), 6));

    // Six events wait. The host's word is newer than all of them: it is not taken ahead of them.
    assert_eq!(told(&mut k, "agent:a", 999, 1).unwrap_err().code, ErrorCode::WorkLimitReached);
    assert_eq!(k.backpressure_rejections, 1);
    k.step(2, 10).unwrap();
    assert_eq!((held(&k, "agent:a", "counter.news"), k.deferred_events()), (Value::Int(8), 2), "the tick delivered carried work alone");
    assert_eq!(told(&mut k, "agent:a", 999, 2).unwrap_err().code, ErrorCode::WorkLimitReached);
    k.step(3, 10).unwrap();
    assert_eq!((held(&k, "agent:a", "counter.news"), k.deferred_events(), k.deferred_observations()), (Value::Int(10), 0, 0));
    // Nothing waits: the host's observation is taken, and is the last thing the actor learns.
    told(&mut k, "agent:a", 999, 3).unwrap();
    k.step(4, 10).unwrap();
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(999));
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes.iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, (1..=10).chain([999]).collect::<Vec<i64>>(), "in the order it happened");
    assert_eq!(k.backpressure_rejections, 2);
}

/// A carried event that needs the whole queue is not starved by a host that offers an observation every tick
/// (spec 13: "Apply aging or a fair queue to prevent starvation"). Before, the host's observation took a place in
/// the empty queue between ticks, the carried event no longer fitted, and it waited for as long as the host kept
/// talking.
#[test]
fn carried_work_is_not_starved_by_a_host_that_keeps_offering() {
    let mut cfg = KernelConfig::new("starve", 1);
    cfg.max_queue_depth = 2;
    let mut k = AnimusKernel::new(cfg);
    for id in ["agent:a", "agent:b"] {
        k.create_agent(AgentRecord::new(id, "watcher")).unwrap();
    }
    k.perception_rules = vec![news_rule()];
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    // Each event teaches both actors: one event fills the queue.
    feed.commit(1, "x", Value::map([("note", 1.into())]), None);
    feed.commit(2, "x", Value::map([("note", 2.into())]), None);
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!((held(&k, "agent:b", "counter.news"), k.deferred_events()), (Value::Int(1), 1));
    let mut refused = 0;
    for tick in 2..=4 {
        if told(&mut k, "agent:a", 100 + tick, tick - 1).is_err() {
            refused += 1;
        }
        k.step(tick, 10).unwrap();
        if tick == 2 {
            assert_eq!((held(&k, "agent:b", "counter.news"), k.deferred_events()), (Value::Int(2), 0), "the carried event was delivered at the next tick");
        }
    }
    assert_eq!(refused, 1, "the host was held back once, while the event waited");
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(104));
    assert_eq!(held(&k, "agent:b", "counter.news"), Value::Int(2));
}

/// The queue's bound is on what is offered to the kernel (spec 18: "Reject new work when a hard limit is
/// reached"). With a bound of 0 every observation a host offers is refused. What the kernel has already taken (a
/// committed event of a world it reads) is not new work and is never refused: it is carried and delivered in
/// order, one event's worth a tick, and nothing is lost.
#[test]
fn a_queue_bound_of_zero_refuses_what_a_host_offers_and_carries_the_kernels_own_in_order() {
    let mut cfg = KernelConfig::new("zero", 1);
    cfg.max_queue_depth = 0;
    let mut k = AnimusKernel::new(cfg);
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.perception_rules = vec![news_rule()];
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    for i in 1..=3u64 {
        feed.commit(i, "x", Value::map([("note", (i as i64).into())]), None);
    }
    k.start().unwrap();
    assert_eq!(told(&mut k, "agent:a", 999, 0).unwrap_err().code, ErrorCode::WorkLimitReached);
    for tick in 1..=3 {
        k.step(tick, 10).unwrap();
        assert_eq!((held(&k, "agent:a", "counter.news"), k.deferred_events()), (Value::Int(tick), 3 - tick as usize));
        assert_eq!(told(&mut k, "agent:a", 999, tick).unwrap_err().code, ErrorCode::WorkLimitReached, "refused with nothing waiting too: the bound is 0");
    }
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes.iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, [1, 2, 3]);
    assert_eq!(k.backpressure_rejections, 4, "the host's four offers, and nothing of the kernel's own");
}
