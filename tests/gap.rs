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
    answers: BTreeMap<nexus::Text, Value>,
}

impl Feed {
    fn commit(&self, sequence: u64, subject: &str, payload: Value, witnesses: Option<Vec<&str>>) {
        // A witnessed event names its witnesses in its payload, under `witnesses` (NEXUS's rule, `may_see`).
        let payload = match witnesses {
            Some(ref names) => {
                let mut fields = payload.as_map().cloned().unwrap_or_default();
                fields.insert("witnesses".into(), Value::List(names.iter().map(|n| Value::from(*n)).collect()));
                Value::Map(fields.into())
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
    k.beliefs[agent].belief(subject, predicate).map(|b| b.sources.clone()).unwrap_or_default()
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
        repeat: Default::default(),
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
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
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
    DecisionCollector::observe_events(&mut k, &[news_event(7).into()]).unwrap();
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
    assert_eq!(k.deferred_observations(), 1, "what the queue of one has no room for waits (the host's observation waits in its own lane)");
    assert_eq!(k.inspect().oldest_deferred_age, Some(0));

    // Saved with the snapshot, and delivered after a restore.
    let mut r = AnimusKernel::new(cfg("tell"));
    r.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(r.deferred_observations(), 1, "carried observations are saved with the snapshot");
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

    // agent:b has an intent out on its plan, not yet handed to an executor.
    let waiting = k
        .submit_intent(animus::types::ActionIntent {
            intent_id: "intent.b".into(),
            agent_id: "agent:b".into(),
            action_type: "go".into(),
            parameters: Value::map([("to", "gate.open".into())]),
            requested_tick: 1,
            deadline_tick: Some(50),
            expected_revisions: BTreeMap::new(),
            idempotency_key: "gap/intent.b".into(),
            execution_epoch: 1,
            status: animus::types::IntentStatus::Dispatched,
            executor_id: animus::DEFAULT_EXECUTOR.into(),
            progress: 0,
            reservations: vec![],
        })
        .unwrap();

    // Sequence 3 is lost. The provider's snapshot at cursor 3 says the gate and the door are shut, where person:b is,
    // and how deep the river is.
    feed.commit(2, "lantern", Value::map([("open", true.into())]), Some(vec!["agent:a"]));
    feed.commit(4, "bell", Value::map([("open", true.into())]), None);
    feed.snapshot_is(
        3,
        vec![
            Fact::new("gate", "open", false.into(), 1, "r1", "world.gates"),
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

    // The replacement snapshot reached the beliefs this world gave, and the projection it concerns, and nothing else.
    for id in ["agent:a", "agent:b", "agent:c"] {
        assert_eq!(held(&k, id, "gate.open"), Value::Bool(false), "{id}: the snapshot's fact replaces what the world told it before the gap");
        assert_eq!(sources_of(&k, id, "gate.open"), BTreeSet::from(["snapshot:provider:world".to_string()]), "named as the snapshot's word");
    }
    assert_eq!(held(&k, "agent:a", "door.open"), Value::Bool(true), "a belief from elsewhere is not overwritten by a fact the world never told it (V-005)");
    assert_eq!(sources_of(&k, "agent:a", "door.open"), BTreeSet::from(["setup".to_string()]));
    assert_eq!(held(&k, "agent:b", "door.open"), Value::Unknown, "an actor with no belief about the door is taught nothing (V-005)");
    assert_eq!(held(&k, "agent:c", "river.deep"), Value::Unknown, "a fact reaches only the beliefs it concerns");
    assert_eq!(k.agents["agent:b"].location.as_deref(), Some("place:yard"), "the place the snapshot holds for the actor's individual is its projection");
    assert_eq!(held(&k, "agent:a", "lantern.open"), Value::Bool(true), "a belief from an event the snapshot says nothing of stands");

    // Operations that depend on affected facts are suspended: a plan resting on a belief whose source is the gapped
    // provider is invalid and the actor wakes, and its intent that no executor has yet is cancelled; a plan on nothing
    // of that provider's stands.
    assert!(!k.plans["agent:b"].valid, "a plan resting on a belief learned from the gapped provider is suspended");
    assert!(k.agents["agent:b"].next_decision_tick <= 2, "and the actor wakes");
    assert_eq!(k.intents[&waiting].status, animus::types::IntentStatus::Cancelled, "its waiting intent is cancelled");
    assert_eq!(k.filter_events(Some("agent:b"), Some(event::INTENT_CANCELLED)).len(), 1);
    assert!(k.plans["agent:a"].valid, "a plan resting on a belief from elsewhere is not suspended (agent:a wakes for the lantern it saw)");
    assert!(k.plans["agent:c"].valid, "a plan resting on nothing of the gapped provider is not suspended (agent:c wakes for the gate it is told of)");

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

/// The last note the actor received (its newest episode): what was delivered last, whatever the belief reconciled to.
fn last_note(k: &AnimusKernel, agent: &str) -> i64 {
    k.beliefs[agent].episodes().last().and_then(|e| e.value.as_int()).unwrap()
}

fn told(k: &mut AnimusKernel, agent: &str, note: i64, tick: i64) -> Result<()> {
    k.push_observation(Observation { recipient: agent.into(), subject: "counter".into(), predicate: "news".into(), value: note.into(), tick, source: "host".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null })
}

/// Spec 13: "Carry deferred work forward. Record backlog and oldest-event age. Apply aging or a fair queue to prevent
/// starvation." Spec 6.3: "Detect missing sequences within each ordered stream." The host's observations and the world's
/// carried work are two streams, each delivered in its own order, and neither holds the other back: an observation a host
/// offers while committed events wait is taken into its lane and delivered at the next step, after the carried work of
/// that pass, and the world's events go on being delivered beside it. Before, the host's observation was refused for as
/// long as anything was carried, so a world that kept the kernel busy kept the host out for good (BA-CAR-001 AN-08.T2).
#[test]
fn a_host_observation_waits_in_its_own_lane_and_neither_stream_starves() {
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

    // Six events wait. The host's word is taken all the same, and delivered at the next step after that pass's events.
    told(&mut k, "agent:a", 999, 1).unwrap();
    k.step(2, 10).unwrap();
    assert_eq!((last_note(&k, "agent:a"), k.deferred_events()), (999, 2), "the host's word is delivered at the next step, after that pass's events");
    told(&mut k, "agent:a", 1000, 2).unwrap();
    k.step(3, 10).unwrap();
    assert_eq!((k.deferred_events(), k.deferred_observations()), (0, 0), "and the world's events went on all the same");
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, (1..=8).chain([999, 9, 10, 1000]).collect::<Vec<i64>>(), "each stream in its own order");
    assert_eq!(k.backpressure_rejections, 0);

    // The lane holds max_queue_depth: the fifth offer before a step is refused with backpressure, and nothing taken is lost.
    for n in 0..4 {
        told(&mut k, "agent:a", 2000 + n, 3).unwrap();
    }
    assert_eq!(told(&mut k, "agent:a", 3000, 3).unwrap_err().code, ErrorCode::WorkLimitReached);
    assert_eq!(k.backpressure_rejections, 1);
    k.step(4, 10).unwrap();
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes[notes.len() - 4..], [2000, 2001, 2002, 2003]);
}

/// A carried event that needs the whole queue is not starved by a host that offers an observation every tick, and the
/// host is not starved by it either (spec 13: "Apply aging or a fair queue to prevent starvation").
#[test]
fn carried_work_and_a_host_that_keeps_offering_both_advance() {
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
    for tick in 2..=4 {
        told(&mut k, "agent:a", 100 + tick, tick - 1).unwrap();
        k.step(tick, 10).unwrap();
        assert_eq!(last_note(&k, "agent:a"), 100 + tick, "the host's word is delivered at the step after it");
        if tick == 2 {
            assert_eq!((held(&k, "agent:b", "counter.news"), k.deferred_events()), (Value::Int(2), 0), "the carried event was delivered at the next tick");
        }
    }
    assert_eq!(k.backpressure_rejections, 0, "the host was never held back");
    assert_eq!(held(&k, "agent:b", "counter.news"), Value::Int(2));
}

/// The lane's bound is on what is offered to the kernel (spec 18: "Reject new work when a hard limit is reached"). A
/// bound of 0 counts as 1, as the delivery queue's does: one observation a host offers waits, a second before the next
/// step is refused, and nothing is refused for good. What the kernel has already taken (a committed event of a world it
/// reads) is not new work and is never refused: it is carried and delivered in order, one event's worth a tick.
#[test]
fn a_queue_bound_of_zero_takes_one_host_observation_a_step_and_carries_the_kernels_own_in_order() {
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
    for tick in 1..=3 {
        told(&mut k, "agent:a", 900 + tick, tick - 1).unwrap();
        assert_eq!(told(&mut k, "agent:a", 999, tick - 1).unwrap_err().code, ErrorCode::WorkLimitReached, "a second before the step is refused");
        k.step(tick, 10).unwrap();
        assert_eq!((last_note(&k, "agent:a"), k.deferred_events()), (900 + tick, 3 - tick as usize));
    }
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, [1, 901, 2, 902, 3, 903]);
    assert_eq!(k.backpressure_rejections, 3, "one refusal a step, and nothing of the kernel's own");
}

/// Spec 15: "Do not discard committed outcomes"; addendum A11 discards a failed tick's provisional decision state, not
/// what the kernel accepted from a host. An observation a host offers while a decision transaction is prepared, and
/// that the kernel took, is still waiting after the world aborts the transaction. Before, the abort put the observation
/// queue back as the cycle found it, and the accepted observation was gone (BA-CAR-001 AN-08.T2).
#[test]
fn an_observation_accepted_while_a_transaction_is_prepared_survives_its_abort() {
    let mut k = AnimusKernel::new(KernelConfig::new("tx", 1));
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.start().unwrap();
    told(&mut k, "agent:a", 1, 0).unwrap();
    k.prepare_provisional("tx:1").unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(1), "the cycle delivered what waited before it");
    told(&mut k, "agent:a", 2, 1).unwrap();
    k.abort_provisional("tx:1").unwrap();
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Unknown, "the aborted cycle's delivery is undone");
    k.step(1, 10).unwrap();
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, [1, 2], "both observations the kernel took are delivered, in order");
}

/// Spec 18: "Set finite limits for agents, facts, queue entries ... Reject new work when a hard limit is reached"; spec
/// 13: "Record backlog". The committed events the kernel has read and not perceived are bounded (`max_carried_events`):
/// at the limit it reads no further, the events stay in the world's journal, and each refused read is reported. Nothing
/// is lost, and every event is delivered in order. Before, a page of up to 256 events was read whatever was already
/// carried, so carried work grew without bound (BA-CAR-001 AN-08.T2).
#[test]
fn carried_events_stop_at_their_limit_and_nothing_is_lost() {
    let mut cfg = KernelConfig::new("bounded", 1);
    cfg.max_queue_depth = 1;
    cfg.max_carried_events = 3;
    let mut k = AnimusKernel::new(cfg);
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.perception_rules = vec![news_rule()];
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    for i in 1..=12u64 {
        feed.commit(i, "x", Value::map([("note", (i as i64).into())]), None);
    }
    k.start().unwrap();
    for tick in 1..=12 {
        k.step(tick, 10).unwrap();
        assert!(k.deferred_events() <= 3, "tick {tick}: {} carried", k.deferred_events());
    }
    let notes: Vec<i64> = k.beliefs["agent:a"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
    assert_eq!(notes, (1..=12).collect::<Vec<i64>>(), "every event, in order");
    assert_eq!(cursor_of(&k), 12);

    // On the composition path: the journal handed over at B4 is taken up to the limit; at the limit nothing is taken,
    // the cursor stays, and the refusal is reported.
    let mut cfg = KernelConfig::new("bounded:nexus", 1);
    cfg.max_queue_depth = 1;
    cfg.max_carried_events = 3;
    let mut k = AnimusKernel::new(cfg);
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.perception_rules = vec![news_rule()];
    k.start().unwrap();
    let page: Vec<Event> = (1..=10).map(news_event).collect();
    DecisionCollector::observe_events(&mut k, &page.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
    assert_eq!(k.deferred_events(), 2, "three taken, one perceived");
    DecisionCollector::observe_events(&mut k, &page.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
    assert_eq!(k.deferred_events(), 3, "one more, to the limit");
    DecisionCollector::observe_events(&mut k, &page.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
    assert_eq!(k.deferred_events(), 3, "none past it");
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("nexus")).and_then(Value::as_int), Some(4), "the cursor stays at the last event taken");
    assert_eq!(k.filter_events(Some("edict:world"), Some(event::OBSERVATION_BACKLOG)).len(), 1, "the refusal is reported");
}

/// A world whose journal holds `0` events, read a page at a time.
struct BusyWorld(u64);

impl Provider for BusyWorld {
    fn describe(&self) -> ServiceDescriptor {
        ServiceDescriptor::new("edict:world", "facts", "1")
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision(format!("r{}", self.0)), cursor: self.0, tick: 0 })
    }
    fn query_at(&self, _f: Option<&Frontier>, _q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        Ok(ProjectionPage { frontier: self.get_frontier("w")?, items: vec![] })
    }
    fn read_events(&self, _scope: &str, after: nexus::Cursor, _through: Option<nexus::Cursor>, _f: &nexus::EventFilter, _o: &Observer, limit: usize) -> Result<EventPage> {
        let last = self.0.min(after + limit as u64);
        Ok(EventPage { events: (after + 1..=last).map(news_event).map(Into::into).collect(), next_cursor: last, frontier: self.get_frontier("w")? })
    }
}

/// Spec 13: "Expose separate budgets for ... event processing". How much there is to perceive grows with the actors
/// there are to act and to see it. With one pass of the queue a tick, an instance past some size fell behind for good:
/// its actors decided from a world many ticks old, and stopped living. Told to catch up, a tick delivers all its worlds
/// have committed, by either feed, in order, with no more waiting than the queue and the carried limit hold; a kernel
/// made from a package does so unless its host says otherwise.
#[test]
fn a_kernel_told_to_catch_up_perceives_in_one_tick_all_its_world_did() {
    let crowd = |catch_up: bool| {
        let mut cfg = KernelConfig::new("busy", 1);
        cfg.max_queue_depth = 4;
        cfg.max_carried_events = 300;
        cfg.catch_up = catch_up;
        let mut k = AnimusKernel::new(cfg);
        for i in 0..6 {
            k.create_agent(AgentRecord::new(&format!("agent:{i}"), "watcher")).unwrap();
        }
        k.perception_rules = vec![news_rule()];
        k
    };
    let newest = |k: &AnimusKernel| -> Vec<Value> { k.agents.keys().map(|id| held(k, id, "counter.news")).collect() };
    let in_order = |k: &AnimusKernel| {
        let notes: Vec<i64> = k.beliefs["agent:5"].episodes().iter().map(|e| e.value.as_int().unwrap()).collect();
        assert_eq!(notes, (937..=1000).collect::<Vec<i64>>(), "every event, in order");
        assert_eq!((k.backpressure_rejections, k.deferred_events(), k.deferred_observations()), (0, 0, 0));
        assert_eq!(k.filter_events(None, Some(event::OBSERVATION_BACKLOG)).len(), 0);
    };

    // A world behind the NEXUS contract.
    let observer = Observer::unrestricted("animus");
    let mut k = crowd(true);
    k.start().unwrap();
    DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &BusyWorld(1000), &observer, 100).unwrap();
    assert_eq!(newest(&k), vec![Value::Int(1000); 6]);
    in_order(&k);
    let mut k = crowd(false);
    k.start().unwrap();
    DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &BusyWorld(1000), &observer, 100).unwrap();
    assert!(k.deferred_events() > 200, "one pass: {} carried", k.deferred_events());

    // A provider of the kernel's own.
    let mut k = crowd(true);
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    for i in 1..=1000u64 {
        feed.commit(i, "x", Value::map([("note", (i as i64).into())]), None);
    }
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(newest(&k), vec![Value::Int(1000); 6]);
    assert_eq!(cursor_of(&k), 1000);
    in_order(&k);
}

/// A world behind the NEXUS contract that holds facts, and whose journal can answer that the kernel's cursor is past
/// its head (`STALE_CURSOR`) or that the history after it is gone.
struct FactWorld {
    facts: Vec<Fact>,
    read: Option<ErrorCode>,
    answers: bool,
}

impl Provider for FactWorld {
    fn describe(&self) -> ServiceDescriptor {
        ServiceDescriptor::new("edict:world", "facts", "1")
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r9".into()), cursor: 40, tick: 9 })
    }
    fn query_at(&self, _f: Option<&Frontier>, _q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        if !self.answers {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, "down"));
        }
        Ok(ProjectionPage { frontier: self.get_frontier("w")?, items: self.facts.iter().map(Fact::to_value).collect() })
    }
    fn read_events(&self, _scope: &str, _after: nexus::Cursor, through: Option<nexus::Cursor>, _f: &nexus::EventFilter, _o: &Observer, _l: usize) -> Result<EventPage> {
        match self.read {
            Some(code) => Err(NexusError::new(code, "the cursor does not continue")),
            None => Ok(EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("w")? }),
        }
    }
}

/// NEXUS §10: "Suspend dependent processing on an unresolved gap. Recover by replay or compatible snapshot and
/// cursor"; spec 6.3. The kernel answers the composition's `resynchronize` itself: the world's facts at the frontier
/// replace the beliefs that world gave its actors, a plan resting on them is suspended, and the journal is read on from
/// the frontier's cursor; a world that cannot answer leaves the gap unresolved (an error). The same happens when, at
/// B2, the world says the kernel's cursor is past its head (`STALE_CURSOR`), as when it says its history is gone. Before,
/// the kernel took the contract's default, which acknowledged the gap and reconciled nothing, and a `STALE_CURSOR` at B2
/// was dropped (BA-CAR-001 AN-08.T3).
#[test]
fn the_kernel_resynchronizes_from_the_world_behind_the_contract() {
    let observer = Observer::unrestricted("animus");
    let learned = |k: &mut AnimusKernel| {
        for id in ["agent:a", "agent:b"] {
            k.create_agent(AgentRecord::new(id, "watcher")).unwrap();
        }
        k.start().unwrap();
        // agent:a learned the gate from the world's journal; agent:b believes it from a rumour.
        k.beliefs.get_mut("agent:a").unwrap().observe(Observation { recipient: "agent:a".into(), subject: "gate".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "edict:world".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
        believe(k, "agent:b", "gate.open", true.into());
        k.plans.insert("agent:a".into(), plan_on("gate.open"));
        k.plans.insert("agent:b".into(), plan_on("gate.open"));
    };
    let shut = vec![Fact::new("gate", "open", false.into(), 9, "r9", "world.gates")];

    let mut k = AnimusKernel::new(KernelConfig::new("resync", 1));
    learned(&mut k);
    let world = FactWorld { facts: shut.clone(), read: None, answers: true };
    let frontier = world.get_frontier("w").unwrap();
    DecisionCollector::resynchronize(&mut k, &world, &observer, &frontier).unwrap();
    assert!(!k.plans["agent:a"].valid, "the plan resting on what the world told is suspended at once");
    k.step(1, 10).unwrap();
    assert_eq!(held(&k, "agent:a", "gate.open"), Value::Bool(false), "the world's fact replaces what it told the actor");
    assert!(!k.plans["agent:a"].valid, "and the plan resting on it is suspended");
    assert_eq!(held(&k, "agent:b", "gate.open"), Value::Bool(true), "a rumour is not corrected by what the actor may not see");
    assert!(k.plans["agent:b"].valid);
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("nexus")).and_then(Value::as_int), Some(40), "read on from the frontier");
    assert_eq!(k.filter_events(Some("edict:world"), Some(event::PROVIDER_RESYNCHRONIZED)).len(), 1);

    // A world that cannot answer leaves the gap unresolved.
    let mut k = AnimusKernel::new(KernelConfig::new("resync:down", 1));
    learned(&mut k);
    let down = FactWorld { facts: shut.clone(), read: None, answers: false };
    assert!(DecisionCollector::resynchronize(&mut k, &down, &observer, &frontier).is_err());
    assert_eq!(held(&k, "agent:a", "gate.open"), Value::Bool(true));

    // At B2: a cursor past the world's head, and a history that is gone, are both resynchronized.
    for code in [ErrorCode::StaleCursor, ErrorCode::HistoryGap] {
        let mut k = AnimusKernel::new(KernelConfig::new("resync:b2", 1));
        learned(&mut k);
        let world = FactWorld { facts: shut.clone(), read: Some(code), answers: true };
        DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &world, &observer, 100).unwrap();
        assert_eq!(held(&k, "agent:a", "gate.open"), Value::Bool(false), "{code:?}");
        assert_eq!(k.resync_count, 1, "{code:?}");
    }
}

/// BA-CAR-001 AN-08.T4: "Unrelated subjects and providers continue according to the failure-isolation contract" (spec
/// 18: "Provider unavailable | Suspend affected operations; retain independent work"; V-017). While one world fails,
/// an actor whose decisions rest on nothing of it goes on deciding and dispatching, and the other world's events still
/// reach the actors.
#[test]
fn unrelated_subjects_decide_and_dispatch_while_a_provider_fails() {
    use animus::motivation::{AgentActionDef, GoalDef};
    let mut k = AnimusKernel::new(KernelConfig::new("isolation", 1));
    let feed = Feed::default();
    k.register_provider(Box::new(feed.clone())).unwrap();
    let mut broken = animus::world_provider::ReferenceGraphWorld::new("w_bad");
    broken.unavailable = true;
    k.register_provider(Box::new(broken)).unwrap();
    k.perception_rules = vec![news_rule()];
    k.goals.push(GoalDef {
        id: "goal:rest".into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: BTreeMap::from([("agent:a.rested".into(), Value::Bool(true))]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::new(),
        terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "action:rest".into(),
        preconditions: BTreeMap::new(),
        predicted_effects: BTreeMap::from([("agent:a.rested".into(), Value::Bool(true))]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    });
    k.create_agent(AgentRecord::new("agent:a", "sleeper")).unwrap();
    k.start().unwrap();
    feed.commit(1, "x", Value::map([("note", 5.into())]), None);
    k.step(1, 10).unwrap();
    assert!(k.inspect().failed_providers.contains(&"w_bad".to_string()), "the failed world is isolated");
    assert_eq!(held(&k, "agent:a", "counter.news"), Value::Int(5), "the other world's events still arrive");
    let sent = k.take_dispatched();
    assert_eq!(sent.iter().map(|i| (i.agent_id.as_str(), i.action_type.as_str())).collect::<Vec<_>>(), [("agent:a", "action:rest")], "and the actor decides and dispatches");
}

/// Configurable world provider supporting custom id, sequence gaps, explicit HistoryGap errors, and queries.
#[derive(Clone)]
struct GapFeed {
    id: String,
    inner: Arc<Mutex<GapFeedInner>>,
}

#[derive(Default)]
struct GapFeedInner {
    events: Vec<Event>,
    facts: Vec<Fact>,
    snapshot_cursor: u64,
    answers: BTreeMap<nexus::Text, Value>,
    history_gap: bool,
}

impl GapFeed {
    fn new(id: &str) -> Self {
        GapFeed { id: id.into(), inner: Arc::new(Mutex::new(GapFeedInner::default())) }
    }
    fn commit(&self, sequence: u64, subject: &str, payload: Value, witnesses: Option<Vec<&str>>) {
        let payload = match witnesses {
            Some(ref names) => {
                let mut fields = payload.as_map().cloned().unwrap_or_default();
                fields.insert("witnesses".into(), Value::List(names.iter().map(|n| Value::from(*n)).collect()));
                Value::Map(fields.into())
            }
            None => payload,
        };
        self.inner.lock().unwrap().events.push(Event {
            event_id: format!("{}:event:{sequence}", self.id),
            source: self.id.clone(),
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
    fn answers(&self, kind: &str, value: Value) {
        self.inner.lock().unwrap().answers.insert(kind.into(), value);
    }
    fn snapshot_is(&self, cursor: u64, facts: Vec<Fact>) {
        let mut f = self.inner.lock().unwrap();
        f.snapshot_cursor = cursor;
        f.facts = facts;
    }
    fn set_history_gap(&self, gap: bool) {
        self.inner.lock().unwrap().history_gap = gap;
    }
    fn snapshot_clone(&self) -> GapFeed {
        let g = self.inner.lock().unwrap();
        GapFeed {
            id: self.id.clone(),
            inner: Arc::new(Mutex::new(GapFeedInner {
                events: g.events.clone(),
                facts: g.facts.clone(),
                snapshot_cursor: g.snapshot_cursor,
                answers: g.answers.clone(),
                history_gap: g.history_gap,
            })),
        }
    }
}

impl WorldProvider for GapFeed {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: self.id.clone(), read_only: true, supports_cancel: false, authority_scopes: vec![] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        let f = self.inner.lock().unwrap();
        Ok(WorldSnapshot { revision: format!("r{}", f.snapshot_cursor), cursor: f.snapshot_cursor, watermark: 1000, facts: f.facts.clone() })
    }
    fn watermark(&self) -> Tick {
        1000
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        let f = self.inner.lock().unwrap();
        if f.history_gap {
            return Err(NexusError::new(ErrorCode::HistoryGap, "history compacted"));
        }
        Ok(f.events.iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }
    fn query(&self, query: &Value) -> Result<Value> {
        Ok(query.get("kind").and_then(Value::as_str).and_then(|kind| self.inner.lock().unwrap().answers.get(kind).cloned()).unwrap_or(Value::Null))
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

/// BA-CAR-001 AN-08.T3 ("A simulated event gap produces the correct permitted belief state after resynchronization.
/// Stale beliefs and dependent plans are reconciled."), spec 6.3 ("On a gap, suspend operations that depend on
/// affected facts and request a replacement snapshot"), V-005, V-016, V-017, GEN-04 and GEN-05.
///
/// Resynchronization normalises both `snapshot:<pid>` (left as sole source after a first gap replaces a conflicting
/// belief) and `query:<pid>` (created by `ask_location` / `ask_route`) against `pid` in both fact refresh and
/// dependent-plan invalidation / waiting-intent cancellation, without touching beliefs or plans sourced from another
/// provider or the host, and without teaching uninformed actors.
#[test]
fn resynchronize_reconciles_snapshot_and_query_sourced_beliefs_and_plans() {
    use animus::types::{ActionIntent, IntentStatus};

    let submit_waiting = |k: &mut AnimusKernel, id: &str, agent: &str, to: &str| {
        k.submit_intent(ActionIntent {
            intent_id: id.into(),
            agent_id: agent.into(),
            action_type: "go".into(),
            parameters: Value::map([("to", to.into())]),
            requested_tick: k.tick(),
            deadline_tick: Some(50),
            expected_revisions: BTreeMap::new(),
            idempotency_key: format!("gap/{id}"),
            execution_epoch: 1,
            status: IntentStatus::Dispatched,
            executor_id: animus::DEFAULT_EXECUTOR.into(),
            progress: 0,
            reservations: vec![],
        })
        .unwrap()
    };

    // 1. Second gap on a belief whose sole source is `snapshot:provider:world`: both refresh (when value flips)
    // and invalidation/cancellation (even when value stays equal) must fire; other providers and host beliefs stand.
    let world = GapFeed::new("provider:world");
    let other = GapFeed::new("provider:other");
    let mut k = AnimusKernel::new(KernelConfig::new("gap-second", 1));
    for id in ["agent:a", "agent:same", "agent:other", "agent:host", "agent:uninformed"] {
        k.create_agent(AgentRecord::new(id, "resident")).unwrap();
    }
    k.register_provider(Box::new(world.clone())).unwrap();
    k.register_provider(Box::new(other.clone())).unwrap();
    k.start().unwrap();

    // Tick 1: initial beliefs from each provider; uninformed sees neither.
    world.commit(1, "gate", Value::map([("open", false.into())]), Some(vec!["agent:a", "agent:same"]));
    other.commit(1, "bridge", Value::map([("open", true.into())]), Some(vec!["agent:other"]));
    k.step(1, 100).unwrap();
    assert_eq!(sources_of(&k, "agent:a", "gate.open"), BTreeSet::from(["provider:world".to_string()]));

    // Tick 2 (Gap #1 on both providers): snapshot replaces conflicting values so sole source is `snapshot:<pid>`.
    world.commit(3, "bell", Value::map([("open", true.into())]), None);
    world.snapshot_is(2, vec![Fact::new("gate", "open", true.into(), 2, "r2", "world.gates")]);
    other.commit(3, "chime", Value::map([("open", true.into())]), None);
    other.snapshot_is(2, vec![Fact::new("bridge", "open", false.into(), 2, "r2", "other.bridges")]);
    k.step(2, 100).unwrap();

    assert_eq!(held(&k, "agent:a", "gate.open"), Value::Bool(true));
    assert_eq!(sources_of(&k, "agent:a", "gate.open"), BTreeSet::from(["snapshot:provider:world".to_string()]));
    assert_eq!(sources_of(&k, "agent:same", "gate.open"), BTreeSet::from(["snapshot:provider:world".to_string()]));
    assert_eq!(sources_of(&k, "agent:other", "bridge.open"), BTreeSet::from(["snapshot:provider:other".to_string()]));
    assert_eq!(held(&k, "agent:uninformed", "gate.open"), Value::Unknown);

    // Install plans + waiting Dispatched intents resting on the snapshot-reconciled beliefs and on a host belief.
    believe(&mut k, "agent:host", "gate.open", true.into());
    k.plans.insert("agent:a".into(), plan_on("gate.open"));
    k.plans.insert("agent:same".into(), plan_on("gate.open"));
    k.plans.insert("agent:other".into(), plan_on("bridge.open"));
    k.plans.insert("agent:host".into(), plan_on("gate.open"));
    for a in k.agents.values_mut() {
        a.next_decision_tick = 99;
    }
    let intent_a = submit_waiting(&mut k, "intent.a", "agent:a", "gate.open");
    // Attach a held reservation to intent.a so cancellation on gap #2 proves reservation release too.
    k.active_reservations.insert(
        "gap-second/res.1".into(),
        animus::kernel::HeldReservation {
            reservation: nexus::Reservation {
                reservation_id: "gap-second/res.1".into(),
                intent_id: intent_a.clone(),
                owner: "agent:a".into(),
                resource: "gate.pass".into(),
                quantity: 1,
                expiry_tick: Some(50),
                lease_epoch: 1,
            },
            provider: None,
        },
    );
    k.next_reservation_seq = 2;
    k.intents.get_mut(&intent_a).unwrap().reservations.push("gap-second/res.1".into());
    let intent_other = submit_waiting(&mut k, "intent.other", "agent:other", "bridge.open");
    let intent_host = submit_waiting(&mut k, "intent.host", "agent:host", "gate.open");

    // Checkpoint before Gap #2 (GEN-04).
    let snap_before_gap2 = k.export_snapshot();
    let world_r = world.snapshot_clone();
    let other_r = other.snapshot_clone();
    let mut kr = AnimusKernel::new(KernelConfig::new("gap-second", 1));
    kr.restore_snapshot(&snap_before_gap2).unwrap();
    kr.register_provider(Box::new(world_r.clone())).unwrap();
    kr.register_provider(Box::new(other_r.clone())).unwrap();
    kr.start().unwrap();
    assert_eq!(kr.state_hash(), k.state_hash());

    // Tick 3 (Gap #2 on provider:world only): seq 4 lost, seq 5 present, snapshot omits gate.open altogether (so
    // plan invalidation and intent cancellation cannot rely on a fact-change observation and must come from resynchronize).
    for w in [&world, &world_r] {
        w.commit(5, "horn", Value::map([("open", true.into())]), None);
        w.snapshot_is(4, vec![]);
    }
    k.step(3, 100).unwrap();
    kr.step(3, 100).unwrap();

    for kx in [&k, &kr] {
        assert!(!kx.plans["agent:a"].valid, "second gap must invalidate plan resting on snapshot:<pid> belief");
        assert!(!kx.plans["agent:same"].valid, "omitted fact on second gap still invalidates plan resting on snapshot:<pid>");
        assert!(kx.agents["agent:a"].next_decision_tick <= 3, "agent:a woken on second gap");
        assert_eq!(kx.intents[&intent_a].status, IntentStatus::Cancelled, "waiting Dispatched intent on snapshot:<pid> cancelled");
        assert!(kx.active_reservations.is_empty(), "cancellation on second gap releases held reservations");
        assert_eq!(kx.filter_events(Some("agent:a"), Some(event::INTENT_CANCELLED)).last().map(|e| e.reason_code.as_str()), Some("HISTORY_GAP"));
        // Unrelated provider (`snapshot:provider:other`) and host (`setup`) beliefs/plans/intents are untouched (GEN-05).
        assert!(kx.plans["agent:other"].valid, "snapshot from another provider stays valid");
        assert_eq!(kx.intents[&intent_other].status, IntentStatus::Dispatched);
        assert!(kx.plans["agent:host"].valid, "host-sourced belief stays valid");
        assert_eq!(kx.intents[&intent_host].status, IntentStatus::Dispatched);
        assert_eq!(held(kx, "agent:uninformed", "gate.open"), Value::Unknown, "uninformed actor learns nothing (V-005)");
    }
    assert_eq!(kr.state_hash(), k.state_hash(), "restored twin matches uninterrupted kernel hash after second gap (GEN-04)");

    // 2. Query-sourced beliefs (`query:<pid>` via `ask_location` and `ask_route`): refreshed from snapshot AND
    // dependent plans invalidated + waiting intents cancelled on a HistoryGap error; other provider untouched.
    let qworld = GapFeed::new("provider:world");
    let qother = GapFeed::new("provider:other");
    qworld.answers("location", Value::map([("access", "open".into()), ("capacity", 5.into())]));
    qworld.answers("route", Value::map([("duration", 4.into()), ("risk", 1.into())]));
    qother.answers("location", Value::map([("access", "open".into())]));

    let mut kq = AnimusKernel::new(KernelConfig::new("gap-query", 1));
    for id in ["agent:loc", "agent:route", "agent:other", "agent:uninformed"] {
        kq.create_agent(AgentRecord::new(id, "resident")).unwrap();
    }
    kq.register_provider(Box::new(qworld.clone())).unwrap();
    kq.register_provider(Box::new(qother.clone())).unwrap();
    kq.start().unwrap();

    kq.ask_location("provider:world", "agent:loc", "place:market").unwrap();
    kq.ask_route("provider:world", "agent:route", "place:home", "place:market").unwrap();
    kq.ask_location("provider:other", "agent:other", "place:market").unwrap();
    kq.step(1, 100).unwrap();

    assert_eq!(held(&kq, "agent:loc", "place:market.access"), Value::from("open"));
    assert_eq!(sources_of(&kq, "agent:loc", "place:market.access"), BTreeSet::from(["query:provider:world".to_string()]));
    assert_eq!(sources_of(&kq, "agent:route", "place:market.route"), BTreeSet::from(["query:provider:world".to_string()]));
    assert_eq!(sources_of(&kq, "agent:other", "place:market.access"), BTreeSet::from(["query:provider:other".to_string()]));
    assert_eq!(held(&kq, "agent:uninformed", "place:market.access"), Value::Unknown);

    kq.plans.insert("agent:loc".into(), plan_on("place:market.access"));
    kq.plans.insert("agent:route".into(), plan_on("place:market.route"));
    kq.plans.insert("agent:other".into(), plan_on("place:market.access"));
    for a in kq.agents.values_mut() {
        a.next_decision_tick = 99;
    }
    let iq_loc = submit_waiting(&mut kq, "intent.loc", "agent:loc", "place:market.access");
    let iq_route = submit_waiting(&mut kq, "intent.route", "agent:route", "place:market.route");
    let iq_other = submit_waiting(&mut kq, "intent.other", "agent:other", "place:market.access");

    // Checkpoint before query-source gap (GEN-04).
    let qsnap = kq.export_snapshot();
    let qworld_r = qworld.snapshot_clone();
    let qother_r = qother.snapshot_clone();
    let mut kqr = AnimusKernel::new(KernelConfig::new("gap-query", 1));
    kqr.restore_snapshot(&qsnap).unwrap();
    kqr.register_provider(Box::new(qworld_r.clone())).unwrap();
    kqr.register_provider(Box::new(qother_r.clone())).unwrap();
    kqr.start().unwrap();
    assert_eq!(kqr.state_hash(), kq.state_hash());

    // Trigger ErrorCode::HistoryGap on provider:world with snapshot closing place:market.access.
    for w in [&qworld, &qworld_r] {
        w.set_history_gap(true);
        w.snapshot_is(10, vec![Fact::new("place:market", "access", "closed".into(), 2, "r10", "world.places")]);
    }
    kq.step(2, 100).unwrap();
    kqr.step(2, 100).unwrap();

    for kx in [&kq, &kqr] {
        assert_eq!(held(kx, "agent:loc", "place:market.access"), Value::from("closed"), "query:<pid> belief must be refreshed from snapshot");
        assert_eq!(sources_of(kx, "agent:loc", "place:market.access"), BTreeSet::from(["snapshot:provider:world".to_string()]));
        assert!(!kx.plans["agent:loc"].valid, "plan resting on ask_location query:<pid> belief must be invalidated");
        assert_eq!(kx.intents[&iq_loc].status, IntentStatus::Cancelled, "waiting intent on ask_location belief cancelled");
        assert!(kx.agents["agent:loc"].next_decision_tick <= 2);

        assert!(!kx.plans["agent:route"].valid, "plan resting on ask_route query:<pid> belief must be invalidated");
        assert_eq!(kx.intents[&iq_route].status, IntentStatus::Cancelled, "waiting intent on ask_route belief cancelled");
        assert!(kx.agents["agent:route"].next_decision_tick <= 2);

        assert_eq!(held(kx, "agent:other", "place:market.access"), Value::from("open"), "query from another provider is untouched");
        assert_eq!(sources_of(kx, "agent:other", "place:market.access"), BTreeSet::from(["query:provider:other".to_string()]));
        assert!(kx.plans["agent:other"].valid);
        assert_eq!(kx.intents[&iq_other].status, IntentStatus::Dispatched);

        assert_eq!(held(kx, "agent:uninformed", "place:market.access"), Value::Unknown, "uninformed actor stays unknown (V-005)");
    }
    assert_eq!(kqr.state_hash(), kq.state_hash(), "restored twin matches uninterrupted kernel hash after query-source gap (GEN-04)");

    // 3. NEXUS contract path (`DecisionCollector::resynchronize`): second gap on `snapshot:edict:world` also
    // refreshes and invalidates plans and cancels waiting Dispatched intents.
    let observer = Observer::unrestricted("animus");
    let mut knx = AnimusKernel::new(KernelConfig::new("gap-nexus-second", 1));
    knx.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    knx.start().unwrap();
    knx.beliefs.get_mut("agent:a").unwrap().observe(Observation {
        recipient: "agent:a".into(),
        subject: "gate".into(),
        predicate: "open".into(),
        value: true.into(),
        tick: 0,
        source: "edict:world".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    });
    let w1 = FactWorld { facts: vec![Fact::new("gate", "open", false.into(), 9, "r9", "world.gates")], read: None, answers: true };
    let f1 = w1.get_frontier("w").unwrap();
    DecisionCollector::resynchronize(&mut knx, &w1, &observer, &f1).unwrap();
    knx.step(1, 10).unwrap();
    assert_eq!(sources_of(&knx, "agent:a", "gate.open"), BTreeSet::from(["snapshot:edict:world".to_string()]));

    knx.plans.insert("agent:a".into(), plan_on("gate.open"));
    let inx = submit_waiting(&mut knx, "intent.nx", "agent:a", "gate.open");
    let w2 = FactWorld { facts: vec![Fact::new("gate", "open", true.into(), 10, "r10", "world.gates")], read: None, answers: true };
    DecisionCollector::resynchronize(&mut knx, &w2, &observer, &f1).unwrap();
    assert!(!knx.plans["agent:a"].valid, "contract resynchronize invalidates plan on snapshot:<pid>");
    assert_eq!(knx.intents[&inx].status, IntentStatus::Cancelled, "contract resynchronize cancels waiting intent on snapshot:<pid>");
    knx.step(2, 10).unwrap();
    assert_eq!(held(&knx, "agent:a", "gate.open"), Value::Bool(true));
}

/// BA-CAR-001 AN-08.T3 ("A simulated event gap produces the correct permitted belief state after resynchronization.
/// Stale beliefs and dependent plans are reconciled."), spec 6.3 ("On a gap, suspend operations that depend on
/// affected facts and request a replacement snapshot"), V-005, V-016, V-017, GEN-04 and GEN-05.
///
/// Resynchronization includes recipients that hold a fact from the gapped provider only through pending observations
/// in `observation_queue` or `deferred_observations` (from contiguous pre-gap events `before`, from `ask_location` /
/// `ask_route` queries queued before the gap step, or from `observe_events` on the contract path), replaces
/// contradicted queued facts before they are believed (or put to a beliefs-owning world), invalidates plans and
/// cancels waiting intents resting on those queued facts, drains pre-gap `deferred_events` from the gapped provider
/// so they cannot overwrite the snapshot on a later tick, and handles multi-source beliefs (`{"setup", <pid>}`) and
/// a third sequential gap without touching other providers or uninformed actors.
#[test]
fn resynchronize_reconciles_pending_pre_gap_and_query_observations() {
    use animus::types::{ActionIntent, IntentStatus};

    let submit_waiting = |k: &mut AnimusKernel, id: &str, agent: &str, to: &str| {
        k.submit_intent(ActionIntent {
            intent_id: id.into(),
            agent_id: agent.into(),
            action_type: "go".into(),
            parameters: Value::map([("to", to.into())]),
            requested_tick: k.tick(),
            deadline_tick: Some(50),
            expected_revisions: BTreeMap::new(),
            idempotency_key: format!("gap-pending/{id}"),
            execution_epoch: 1,
            status: IntentStatus::Dispatched,
            executor_id: animus::DEFAULT_EXECUTOR.into(),
            progress: 0,
            reservations: vec![],
        })
        .unwrap()
    };

    // 1. Contiguous pre-gap event `seq=2` (`before`) teaches `agent:a` a new fact `lantern.open = true` that lost
    // event `seq=3` flips to `false` (snapshot at cursor 3 holds `lantern.open = false`), confirms `lamp.open = true`,
    // and omits `torch.open = true`; unwitnessed `agent:b` learns none of them (V-005).
    let world = GapFeed::new("provider:world");
    let mut k = AnimusKernel::new(KernelConfig::new("gap-before", 1));
    for id in ["agent:a", "agent:b"] {
        k.create_agent(AgentRecord::new(id, "resident")).unwrap();
    }
    k.register_provider(Box::new(world.clone())).unwrap();
    k.start().unwrap();

    world.commit(1, "gate", Value::map([("open", true.into())]), None);
    k.step(1, 100).unwrap();
    assert_eq!(cursor_of(&k), 1);

    // Pre-gap contiguous events: seq=2 (lantern=true, contradicted by snapshot), seq=3 (lamp=true, confirmed),
    // seq=4 (torch=true, omitted by snapshot); seq=5 is lost; seq=6 triggers gap.
    world.commit(2, "lantern", Value::map([("open", true.into())]), Some(vec!["agent:a"]));
    world.commit(3, "lamp", Value::map([("open", true.into())]), Some(vec!["agent:a"]));
    world.commit(4, "torch", Value::map([("open", true.into())]), Some(vec!["agent:a"]));
    world.commit(6, "bell", Value::map([("open", true.into())]), None);
    world.snapshot_is(
        5,
        vec![
            Fact::new("lantern", "open", false.into(), 2, "r5", "world.lights"),
            Fact::new("lamp", "open", true.into(), 2, "r5", "world.lights"),
        ],
    );
    k.step(2, 100).unwrap();

    assert_eq!(held(&k, "agent:a", "lantern.open"), Value::Bool(false), "contradicted pre-gap fact is corrected to snapshot value");
    assert_eq!(sources_of(&k, "agent:a", "lantern.open"), BTreeSet::from(["snapshot:provider:world".to_string()]));
    let lantern_episodes_all = k.beliefs["agent:a"].episodes();
    let lantern_episodes: Vec<&Value> = lantern_episodes_all
        .iter()
        .filter(|e| e.subject == "lantern" && e.predicate == "open")
        .map(|e| &e.value)
        .collect();
    assert_eq!(lantern_episodes, vec![&Value::Bool(false)], "contradicted queued observation is corrected before it is believed");
    assert_eq!(held(&k, "agent:a", "lamp.open"), Value::Bool(true), "confirmed pre-gap fact stands");
    assert_eq!(held(&k, "agent:a", "torch.open"), Value::Bool(true), "omitted pre-gap fact stands");
    assert_eq!(held(&k, "agent:b", "lantern.open"), Value::Unknown, "unwitnessed actor learns nothing from snapshot (V-005)");
    assert_eq!(held(&k, "agent:b", "lamp.open"), Value::Unknown);
    assert_eq!(held(&k, "agent:b", "torch.open"), Value::Unknown);

    // 2. `ask_location` and `ask_route` queue `query:<pid>` observations right BEFORE a step that hits HistoryGap
    // (using max_queue_depth = 1 so observations sit in BOTH `observation_queue` and `deferred_observations`).
    let qworld = GapFeed::new("provider:world");
    let qother = GapFeed::new("provider:other");
    qworld.answers("location", Value::map([("access", "open".into()), ("capacity", 5.into())]));
    qworld.answers("route", Value::map([("duration", 4.into()), ("risk", 1.into())]));
    qother.answers("location", Value::map([("access", "open".into())]));

    let mut cfg = KernelConfig::new("gap-pending-query", 1);
    cfg.max_queue_depth = 1;
    let mut kq = AnimusKernel::new(cfg.clone());
    for id in ["agent:loc", "agent:route", "agent:other", "agent:uninformed"] {
        kq.create_agent(AgentRecord::new(id, "resident")).unwrap();
    }
    kq.register_provider(Box::new(qworld.clone())).unwrap();
    kq.register_provider(Box::new(qother.clone())).unwrap();
    kq.start().unwrap();

    // Queue query observations WITHOUT stepping yet, so they remain pending in observation_queue / deferred_observations.
    kq.ask_location("provider:world", "agent:loc", "place:market").unwrap();
    kq.ask_route("provider:world", "agent:route", "place:home", "place:market").unwrap();
    kq.ask_location("provider:other", "agent:other", "place:market").unwrap();
    assert!(kq.deferred_observations() >= 2, "pending query observations spill into deferred_observations");
    assert_eq!(held(&kq, "agent:loc", "place:market.access"), Value::Unknown, "not believed yet");

    // Plans and waiting Dispatched intents depending on the queued query facts.
    kq.plans.insert("agent:loc".into(), plan_on("place:market.access"));
    kq.plans.insert("agent:route".into(), plan_on("place:market.route"));
    kq.plans.insert("agent:other".into(), plan_on("place:market.access"));
    for a in kq.agents.values_mut() {
        a.next_decision_tick = 99;
    }
    let iloc = submit_waiting(&mut kq, "intent.q.loc", "agent:loc", "place:market.access");
    let iroute = submit_waiting(&mut kq, "intent.q.route", "agent:route", "place:market.route");
    let iother = submit_waiting(&mut kq, "intent.q.other", "agent:other", "place:market.access");

    // Checkpoint before the gap step (GEN-04).
    let qsnap = kq.export_snapshot();
    let qworld_r = qworld.snapshot_clone();
    let qother_r = qother.snapshot_clone();
    let mut kqr = AnimusKernel::new(cfg);
    kqr.restore_snapshot(&qsnap).unwrap();
    kqr.register_provider(Box::new(qworld_r.clone())).unwrap();
    kqr.register_provider(Box::new(qother_r.clone())).unwrap();
    kqr.start().unwrap();
    assert_eq!(kqr.state_hash(), kq.state_hash());

    // Immediately hit HistoryGap on provider:world; snapshot closes place:market.access and omits place:market.route.
    for w in [&qworld, &qworld_r] {
        w.set_history_gap(true);
        w.snapshot_is(10, vec![Fact::new("place:market", "access", "closed".into(), 1, "r10", "world.places")]);
    }
    kq.step(1, 100).unwrap();
    kqr.step(1, 100).unwrap();

    for kx in [&kq, &kqr] {
        assert_eq!(held(kx, "agent:loc", "place:market.access"), Value::from("closed"), "pending query:<pid> observation refreshed from snapshot");
        assert_eq!(sources_of(kx, "agent:loc", "place:market.access"), BTreeSet::from(["snapshot:provider:world".to_string()]));
        let access_eps_all = kx.beliefs["agent:loc"].episodes();
        let access_eps: Vec<&Value> = access_eps_all
            .iter()
            .filter(|e| e.subject == "place:market" && e.predicate == "access")
            .map(|e| &e.value)
            .collect();
        assert_eq!(access_eps, vec![&Value::from("closed")], "stale queued query:<pid> value was never believed");
        assert!(!kx.plans["agent:loc"].valid, "plan resting on pending query:<pid> observation invalidated");
        assert_eq!(kx.intents[&iloc].status, IntentStatus::Cancelled, "waiting intent resting on pending query:<pid> cancelled");

        assert!(!kx.plans["agent:route"].valid, "plan resting on pending query:<pid> route invalidated even when omitted from snapshot");
        assert_eq!(kx.intents[&iroute].status, IntentStatus::Cancelled, "waiting intent resting on pending query:<pid> route cancelled");
        assert!(kx.agents["agent:route"].next_decision_tick <= 1);

        assert_eq!(held(kx, "agent:other", "place:market.access"), Value::from("open"), "other provider pending query untouched (V-017)");
        assert_eq!(sources_of(kx, "agent:other", "place:market.access"), BTreeSet::from(["query:provider:other".to_string()]));
        assert_eq!(kx.intents[&iother].status, IntentStatus::Dispatched, "other provider waiting intent is not cancelled by provider:world gap");
        assert!(kx.filter_events(Some("agent:other"), Some(event::INTENT_CANCELLED)).is_empty());

        assert_eq!(held(kx, "agent:uninformed", "place:market.access"), Value::Unknown, "uninformed actor stays Unknown (V-005)");
    }
    assert_eq!(kqr.state_hash(), kq.state_hash(), "restored twin matches uninterrupted kernel hash (GEN-04)");

    // 3. Beliefs-owning world (`agent.beliefs`): a queued pre-gap observation contradicted by the snapshot puts ONLY
    // the corrected snapshot value to the world (never the stale pre-gap value blocking `offer_belief`).
    #[derive(Clone)]
    struct BeliefsGapWorld {
        feed: GapFeed,
        puts: Arc<Mutex<Vec<(String, Value)>>>,
    }
    impl WorldProvider for BeliefsGapWorld {
        fn describe(&self) -> ProviderInfo {
            ProviderInfo {
                id: self.feed.id.clone(),
                read_only: false,
                supports_cancel: false,
                authority_scopes: vec![nexus::ownership::family::BELIEFS.into()],
            }
        }
        fn snapshot(&self) -> Result<WorldSnapshot> {
            self.feed.snapshot()
        }
        fn watermark(&self) -> Tick {
            self.feed.watermark()
        }
        fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
            self.feed.poll_events(after_cursor, limit)
        }
        fn query(&self, query: &Value) -> Result<Value> {
            self.feed.query(query)
        }
        fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
            Ok(true)
        }
        fn submit(&mut self, command_id: &str, command_type: &str, params: &Value) -> Result<Receipt> {
            self.puts.lock().unwrap().push((command_type.to_string(), params.clone()));
            Ok(Receipt::new(command_id, nexus::Status::Completed))
        }
        fn status(&self, command_id: &str) -> Result<Receipt> {
            Ok(Receipt::new(command_id, nexus::Status::Completed))
        }
        fn boxed_clone(&self) -> Box<dyn WorldProvider> {
            Box::new(self.clone())
        }
    }
    let bw = BeliefsGapWorld { feed: GapFeed::new("provider:world"), puts: Arc::new(Mutex::new(Vec::new())) };
    let mut kb = AnimusKernel::new(KernelConfig::new("gap-beliefs-world", 1));
    let mut aa = AgentRecord::new("agent:a", "resident");
    aa.world_entity = Some(RecordRef::new("provider:world", "person", "a").unwrap());
    kb.create_agent(aa).unwrap();
    kb.register_provider(Box::new(bw.clone())).unwrap();
    kb.start().unwrap();
    bw.feed.commit(1, "lantern", Value::map([("open", true.into())]), Some(vec!["agent:a"]));
    bw.feed.commit(3, "bell", Value::map([("open", true.into())]), None);
    bw.feed.snapshot_is(2, vec![Fact::new("lantern", "open", false.into(), 1, "r2", "world.lights")]);
    kb.step(1, 100).unwrap();
    assert_eq!(held(&kb, "agent:a", "lantern.open"), Value::Bool(false));
    let puts = bw.puts.lock().unwrap();
    assert_eq!(puts.len(), 1, "exactly one belief put for the reconciled fact");
    assert_eq!(puts[0].1.get("proposition").and_then(|p| p.get("value")), Some(&Value::Bool(false)), "beliefs-owning world receives corrected snapshot value, not stale pre-gap value");
    assert_eq!(puts[0].1.get("source"), Some(&Value::from("snapshot:provider:world")));

    // 4. Third sequential gap AND multi-source belief `{"setup", "provider:world"}`.
    let w3 = GapFeed::new("provider:world");
    let mut k3 = AnimusKernel::new(KernelConfig::new("gap-third-multi", 1));
    for id in ["agent:multi", "agent:setup_only", "agent:uninformed"] {
        k3.create_agent(AgentRecord::new(id, "resident")).unwrap();
    }
    k3.register_provider(Box::new(w3.clone())).unwrap();
    k3.start().unwrap();

    // Multi-source belief: setup + provider:world agree on gate.open = true; setup_only has only {"setup"}.
    believe(&mut k3, "agent:multi", "gate.open", true.into());
    believe(&mut k3, "agent:setup_only", "gate.open", true.into());
    w3.commit(1, "gate", Value::map([("open", true.into())]), Some(vec!["agent:multi"]));
    k3.step(1, 100).unwrap();
    assert_eq!(sources_of(&k3, "agent:multi", "gate.open"), BTreeSet::from(["provider:world".to_string(), "setup".to_string()]));
    assert_eq!(sources_of(&k3, "agent:setup_only", "gate.open"), BTreeSet::from(["setup".to_string()]));

    // Gap #1: flips multi-source belief to false; setup_only untouched.
    k3.plans.insert("agent:multi".into(), plan_on("gate.open"));
    k3.plans.insert("agent:setup_only".into(), plan_on("gate.open"));
    let im1 = submit_waiting(&mut k3, "intent.m.1", "agent:multi", "gate.open");
    let is1 = submit_waiting(&mut k3, "intent.s.1", "agent:setup_only", "gate.open");
    w3.commit(3, "bell", Value::map([("open", true.into())]), None);
    w3.snapshot_is(2, vec![Fact::new("gate", "open", false.into(), 2, "r2", "world.gates")]);
    k3.step(2, 100).unwrap();
    assert_eq!(held(&k3, "agent:multi", "gate.open"), Value::Bool(false), "multi-source belief refreshed on gap #1");
    assert_eq!(sources_of(&k3, "agent:multi", "gate.open"), BTreeSet::from(["snapshot:provider:world".to_string()]));
    assert!(!k3.plans["agent:multi"].valid);
    assert_eq!(k3.intents[&im1].status, IntentStatus::Cancelled);
    assert_eq!(held(&k3, "agent:setup_only", "gate.open"), Value::Bool(true), "setup-only belief untouched");
    assert!(k3.plans["agent:setup_only"].valid);
    assert_eq!(k3.intents[&is1].status, IntentStatus::Dispatched);

    // Gap #2: flips back to true.
    w3.commit(5, "horn", Value::map([("open", true.into())]), None);
    w3.snapshot_is(4, vec![Fact::new("gate", "open", true.into(), 3, "r4", "world.gates")]);
    k3.step(3, 100).unwrap();
    assert_eq!(held(&k3, "agent:multi", "gate.open"), Value::Bool(true));
    assert_eq!(sources_of(&k3, "agent:multi", "gate.open"), BTreeSet::from(["snapshot:provider:world".to_string()]));

    // Corroborate the snapshot-sourced belief with a normal `provider:world` event so `sources` holds BOTH
    // `"provider:world"` and `"snapshot:provider:world"` simultaneously before Gap #3.
    w3.commit(5, "gate", Value::map([("open", true.into())]), Some(vec!["agent:multi"]));
    k3.step(4, 100).unwrap();
    assert_eq!(
        sources_of(&k3, "agent:multi", "gate.open"),
        BTreeSet::from(["provider:world".to_string(), "snapshot:provider:world".to_string()]),
        "belief holds both provider and snapshot sources before Gap #3"
    );

    // Gap #3: flips to false again, invalidating plan and cancelling waiting intent on a belief holding both sources.
    k3.plans.insert("agent:multi".into(), plan_on("gate.open"));
    let im3 = submit_waiting(&mut k3, "intent.m.3", "agent:multi", "gate.open");
    w3.commit(7, "drum", Value::map([("open", true.into())]), None);
    w3.snapshot_is(6, vec![Fact::new("gate", "open", false.into(), 5, "r6", "world.gates")]);
    k3.step(5, 100).unwrap();
    assert_eq!(held(&k3, "agent:multi", "gate.open"), Value::Bool(false), "third sequential gap refreshes dual-source belief");
    assert!(!k3.plans["agent:multi"].valid, "third sequential gap invalidates dependent plan");
    assert_eq!(k3.intents[&im3].status, IntentStatus::Cancelled, "third sequential gap cancels waiting intent");
    assert_eq!(held(&k3, "agent:uninformed", "gate.open"), Value::Unknown);

    // 5. NEXUS contract path: `observe_events` queues a pending observation, then `DecisionCollector::resynchronize`
    // fires before `step` drains it -> contradicted pending observation is corrected before being believed and its
    // dependent plan/intent are invalidated/cancelled.
    let observer = Observer::unrestricted("animus");
    let mut knx = AnimusKernel::new(KernelConfig::new("gap-nexus-pending", 1));
    for id in ["agent:a", "agent:b"] {
        knx.create_agent(AgentRecord::new(id, "watcher")).unwrap();
    }
    knx.start().unwrap();
    let ev = Event {
        event_id: "edict:world:event:1".into(),
        source: "edict:world".into(),
        sequence: 1,
        tick: 1,
        event_type: "thing.changed".into(),
        actor_id: None,
        subject_ids: vec!["lantern".into()],
        payload: Value::map([("open", true.into()), ("witnesses", Value::List(vec!["agent:a".into()]))]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: WITNESSED.into(),
        schema_version: 1,
    };
    DecisionCollector::observe_events(&mut knx, &[ev.into()]).unwrap();
    assert_eq!(held(&knx, "agent:a", "lantern.open"), Value::Unknown, "queued, not drained yet");
    knx.plans.insert("agent:a".into(), plan_on("lantern.open"));
    let inx = submit_waiting(&mut knx, "intent.nx.pending", "agent:a", "lantern.open");
    let wf = FactWorld { facts: vec![Fact::new("lantern", "open", false.into(), 9, "r9", "world.lights")], read: None, answers: true };
    let ff = wf.get_frontier("w").unwrap();
    DecisionCollector::resynchronize(&mut knx, &wf, &observer, &ff).unwrap();
    assert!(!knx.plans["agent:a"].valid, "contract resynchronize invalidates plan resting on pending observation");
    assert_eq!(knx.intents[&inx].status, IntentStatus::Cancelled);
    knx.step(1, 10).unwrap();
    assert_eq!(held(&knx, "agent:a", "lantern.open"), Value::Bool(false), "contract resynchronize corrects pending observation before it is believed");
    assert_eq!(held(&knx, "agent:b", "lantern.open"), Value::Unknown, "unwitnessed actor stays Unknown (V-005)");

    // 6. Own-provider `deferred_events` from the gapped provider do not replay stale pre-gap values on a later tick,
    // while another provider's `deferred_events` genuinely remain in `deferred_events` across the gap step and deliver
    // untouched on subsequent ticks (V-017). `"provider:zother"` sorts after `"provider:world"` in `BTreeMap`, so its
    // 3 events stay carried in `deferred_events` when `"provider:world"` polls and hits the gap on tick 2.
    let dworld = GapFeed::new("provider:world");
    let dother = GapFeed::new("provider:zother");
    let mut dcfg = KernelConfig::new("gap-deferred-events", 1);
    dcfg.max_queue_depth = 1;
    let mut kd = AnimusKernel::new(dcfg);
    kd.create_agent(AgentRecord::new("agent:a", "resident")).unwrap();
    kd.register_provider(Box::new(dworld.clone())).unwrap();
    kd.register_provider(Box::new(dother.clone())).unwrap();
    kd.start().unwrap();
    // Tick 1: commit 3 events on dworld (gate fills queue; lantern and torch carried) and 3 on dother (all carried).
    dworld.commit(1, "gate", Value::map([("open", true.into())]), None);
    dworld.commit(2, "lantern", Value::map([("open", true.into())]), None);
    dworld.commit(3, "torch", Value::map([("open", true.into())]), None);
    dother.commit(1, "bridge", Value::map([("open", true.into())]), None);
    dother.commit(2, "tower", Value::map([("open", true.into())]), None);
    dother.commit(3, "pier", Value::map([("open", true.into())]), None);
    kd.step(1, 100).unwrap();
    assert_eq!(kd.deferred_events(), 5, "2 from provider:world and 3 from provider:zother carried after tick 1");
    // Tick 2: `perceive_deferred` moves lantern into queue, leaving torch (provider:world) + bridge/tower/pier
    // (provider:zother) in `deferred_events`; then dworld hits gap (seq 4 lost, seq 5 present) with snapshot setting
    // lantern.open = false and omitting torch.
    dworld.commit(5, "bell", Value::map([("open", true.into())]), None);
    dworld.snapshot_is(4, vec![Fact::new("lantern", "open", false.into(), 2, "r4", "world.lights")]);
    kd.step(2, 100).unwrap();
    assert_eq!(kd.deferred_events(), 3, "provider:zother's 3 carried events remain in deferred_events across provider:world's gap (V-017)");
    assert_eq!(held(&kd, "agent:a", "lantern.open"), Value::Bool(false), "snapshot corrects lantern.open = false");
    assert_eq!(sources_of(&kd, "agent:a", "lantern.open"), BTreeSet::from(["snapshot:provider:world".to_string()]));
    assert_eq!(held(&kd, "agent:a", "torch.open"), Value::Bool(true), "committed pre-gap carried event omitted from snapshot survives");
    assert_eq!(held(&kd, "agent:a", "bridge.open"), Value::Unknown, "provider:zother's carried events were not drained by provider:world's resynchronize");
    // Step further to drain every remaining deferred event from provider:zother plus post-gap bell (seq 5 > cursor 4);
    // stale pre-gap lantern.open never returns.
    kd.step(3, 100).unwrap();
    kd.step(4, 100).unwrap();
    kd.step(5, 100).unwrap();
    kd.step(6, 100).unwrap();
    assert_eq!(kd.deferred_events(), 0);
    assert_eq!(held(&kd, "agent:a", "lantern.open"), Value::Bool(false), "stale deferred pre-gap event never overwrites snapshot");
    assert_eq!(held(&kd, "agent:a", "bridge.open"), Value::Bool(true), "other provider's deferred events still delivered (V-017)");
    assert_eq!(held(&kd, "agent:a", "tower.open"), Value::Bool(true), "other provider's deferred events still delivered (V-017)");
    assert_eq!(held(&kd, "agent:a", "pier.open"), Value::Bool(true), "other provider's deferred events still delivered (V-017)");
    assert_eq!(held(&kd, "agent:a", "bell.open"), Value::Bool(true), "post-gap stream resumes strictly after snapshot cursor");
}

/// BA-CAR-001 AN-08.T3, spec 6.3, V-005, V-016, V-017, GEN-04, GEN-05:
/// On the NEXUS contract path (`providers.is_empty()`, `DecisionCollector::resynchronize` and
/// `DecisionCollector::collect_decisions` hitting `HistoryGap` / `StaleCursor`) with `max_queue_depth = 1`:
/// (1) committed pre-gap events already accepted by `observe_events` and carried in `deferred_events` are NOT wiped
/// by `resynchronize_with` — they are perceived through `nexus_view` (matching `perceive_deferred`, so perception
/// rules reading `payload.agents.*` fire), reconciled against the replacement snapshot (contradicted facts replaced
/// before being believed, omitted facts preserved, unwitnessed actors kept `Value::Unknown`), and their dependent
/// plans/waiting intents are invalidated/cancelled;
/// (2) carried events from a second source (`edict:other`) stay untouched in `deferred_events` across resynchronization
/// and deliver on a subsequent tick (V-017);
/// (3) a restored twin holding the same carried `deferred_events` produces identical beliefs and `state_hash()` across
/// resynchronization and subsequent ticks (GEN-04), and a provisional abort restores `deferred_events` untouched (GEN-05).
#[test]
fn contract_resynchronize_preserves_and_reconciles_deferred_events_with_nexus_view() {
    use animus::types::{ActionIntent, IntentStatus};

    let observer = Observer::unrestricted("animus");
    let make_contract_kernel = |id: &str| {
        let mut cfg = KernelConfig::new(id, 9);
        cfg.max_queue_depth = 1;
        let mut k = AnimusKernel::new(cfg);
        let mut aa = AgentRecord::new("agent:a", "watcher");
        aa.world_entity = Some(RecordRef::new("edict:world", "person", "a").unwrap());
        let mut ab = AgentRecord::new("agent:b", "watcher");
        ab.world_entity = Some(RecordRef::new("edict:world", "person", "b").unwrap());
        k.create_agent(aa).unwrap();
        k.create_agent(ab).unwrap();
        // A perception rule reading `agents.recipient`, which exists ONLY when `nexus_view` transforms a composition event.
        k.perception_rules.push(PerceptionRule {
            id: "perception:dispatch".into(),
            event_type: "dispatch.note".into(),
            subject: PerceptionSource::EventSubject,
            predicate: PerceptionSource::Literal("note".into()),
            value: PerceptionSource::Payload("text".into()),
            confidence: 1000,
            confidence_from: None,
            recipients: PerceptionRecipients::Payload("agents.recipient".into()),
            expires_after: None,
            evidence_fields: vec![],
            repeat: Default::default(),
        });
        k.start().unwrap();
        k
    };
    let witnessed_ev = |source: &str, seq: u64, subject: &str, open: bool, witnesses: &[&str]| Event {
        event_id: format!("{source}:event:{seq}"),
        source: source.into(),
        sequence: seq,
        tick: 1,
        event_type: "thing.changed".into(),
        actor_id: None,
        subject_ids: vec![subject.into()],
        payload: Value::map([
            ("open", open.into()),
            ("witnesses", Value::List(witnesses.iter().map(|w| Value::from(*w)).collect())),
        ]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: WITNESSED.into(),
        schema_version: 1,
    };
    let dispatch_note_ev = |seq: u64, entity: &str, text: &str| Event {
        event_id: format!("edict:world:event:{seq}"),
        source: "edict:world".into(),
        sequence: seq,
        tick: 1,
        event_type: "dispatch.note".into(),
        actor_id: None,
        subject_ids: vec![entity.into()],
        payload: Value::map([("recipient", entity.into()), ("text", text.into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    let pre_gap_batch = || {
        vec![
            witnessed_ev("edict:world", 1, "gate", true, &["agent:a"]),      // fills observation_queue (depth = 1)
            witnessed_ev("edict:world", 2, "lantern", true, &["agent:a"]),   // carried in deferred_events (contradicted by snapshot)
            witnessed_ev("edict:world", 3, "torch", true, &["agent:a"]),     // carried in deferred_events (omitted from snapshot)
            dispatch_note_ev(4, "person:a", "rumor"),                        // carried in deferred_events (needs nexus_view; contradicted)
            witnessed_ev("edict:other", 5, "tower", true, &["agent:a"]),     // second source carried in deferred_events (must survive!)
        ]
    };
    let submit_waiting = |k: &mut AnimusKernel, id: &str, agent: &str| {
        let epoch = k.fidelity.leases.current(agent).map_or(1, |l| l.epoch);
        k.submit_intent(ActionIntent {
            intent_id: id.into(),
            agent_id: agent.into(),
            action_type: "act:wait".into(),
            parameters: Value::Null,
            requested_tick: 0,
            deadline_tick: Some(50),
            expected_revisions: BTreeMap::new(),
            idempotency_key: format!("gap-nx/{id}"),
            execution_epoch: epoch,
            status: IntentStatus::Dispatched,
            executor_id: animus::DEFAULT_EXECUTOR.into(),
            progress: 0,
            reservations: vec![],
        })
        .unwrap()
    };
    let snapshot_facts = || {
        vec![
            Fact::new("lantern", "open", false.into(), 9, "r9", "world.lights"),
            Fact::new("person:a", "note", "official".into(), 9, "r9", "world.notes"),
        ]
    };

    // (a) Direct `DecisionCollector::resynchronize` path (both live and restored twins).
    {
        let mut k = make_contract_kernel("gap-nx-direct");
        DecisionCollector::observe_events(&mut k, &pre_gap_batch().iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
        assert_eq!(k.deferred_events(), 4, "ev1 fills queue; ev2..ev5 carried in deferred_events");
        assert_eq!(held(&k, "agent:a", "lantern.open"), Value::Unknown);

        // Save/restore while carried events sit in `deferred_events` to verify restored-path parity too.
        let snap = k.export_snapshot();
        let mut kr = make_contract_kernel("gap-nx-direct");
        kr.restore_snapshot(&snap).unwrap();
        assert_eq!(kr.state_hash(), k.state_hash());

        for kx in [&mut k, &mut kr] {
            kx.plans.insert("agent:a".into(), plan_on("person:a.note"));
            submit_waiting(kx, "intent.nx.note", "agent:a");
        }

        let wf = FactWorld { facts: snapshot_facts(), read: None, answers: true };
        let ff = wf.get_frontier("world").unwrap();
        DecisionCollector::resynchronize(&mut k, &wf, &observer, &ff).unwrap();
        DecisionCollector::resynchronize(&mut kr, &wf, &observer, &ff).unwrap();

        for kx in [&k, &kr] {
            assert_eq!(kx.deferred_events(), 1, "only edict:other's carried event survives resynchronize (V-017)");
            assert!(!kx.plans["agent:a"].valid, "plan resting on deferred nexus_view fact invalidated");
            assert_eq!(kx.intents["intent.nx.note"].status, IntentStatus::Cancelled, "waiting intent cancelled");
        }
        assert_eq!(kr.state_hash(), k.state_hash());

        // Tick 1 drains gate, torch, snapshot:lantern and snapshot:person:a.note while edict:other's tower stays carried.
        k.step(1, 100).unwrap();
        kr.step(1, 100).unwrap();
        for kx in [&k, &kr] {
            assert_eq!(held(kx, "agent:a", "gate.open"), Value::Bool(true));
            assert_eq!(held(kx, "agent:a", "lantern.open"), Value::Bool(false), "carried pre-gap lantern corrected to snapshot false");
            assert_eq!(sources_of(kx, "agent:a", "lantern.open"), BTreeSet::from(["snapshot:edict:world".to_string()]));
            let lantern_eps_all = kx.beliefs["agent:a"].episodes();
            let lantern_eps: Vec<&Value> = lantern_eps_all
                .iter()
                .filter(|e| e.subject == "lantern" && e.predicate == "open")
                .map(|e| &e.value)
                .collect();
            assert_eq!(lantern_eps, vec![&Value::Bool(false)], "contradicted pre-gap lantern.open = true was never believed");
            assert_eq!(held(kx, "agent:a", "torch.open"), Value::Bool(true), "committed pre-gap carried event omitted from snapshot survives");
            assert_eq!(sources_of(kx, "agent:a", "torch.open"), BTreeSet::from(["edict:world".to_string()]));
            assert_eq!(
                held(kx, "agent:a", "person:a.note"),
                Value::from("official"),
                "deferred composition event perceived via nexus_view and reconciled to snapshot value"
            );
            assert_eq!(sources_of(kx, "agent:a", "person:a.note"), BTreeSet::from(["snapshot:edict:world".to_string()]));
            let note_eps_all = kx.beliefs["agent:a"].episodes();
            let note_eps: Vec<&Value> = note_eps_all
                .iter()
                .filter(|e| e.subject == "person:a" && e.predicate == "note")
                .map(|e| &e.value)
                .collect();
            assert_eq!(note_eps, vec![&Value::from("official")], "stale pre-gap rumor was never believed");
            // Unwitnessed agent:b learns nothing from any of the events or snapshot facts (V-005).
            assert_eq!(held(kx, "agent:b", "lantern.open"), Value::Unknown);
            assert_eq!(held(kx, "agent:b", "torch.open"), Value::Unknown);
            assert_eq!(held(kx, "agent:b", "person:a.note"), Value::Unknown);
            // Second source's carried event was NOT drained by resynchronize; it waits for the next tick.
            assert_eq!(kx.deferred_events(), 1);
            assert_eq!(held(kx, "agent:a", "tower.open"), Value::Unknown);
        }
        assert_eq!(kr.state_hash(), k.state_hash());

        // Tick 2 delivers edict:other's carried event untouched (V-017).
        k.step(2, 100).unwrap();
        kr.step(2, 100).unwrap();
        for kx in [&k, &kr] {
            assert_eq!(kx.deferred_events(), 0);
            assert_eq!(held(kx, "agent:a", "tower.open"), Value::Bool(true), "second source's carried event delivers on subsequent tick");
            assert_eq!(sources_of(kx, "agent:a", "tower.open"), BTreeSet::from(["edict:other".to_string()]));
            assert_eq!(held(kx, "agent:a", "lantern.open"), Value::Bool(false));
        }
        assert_eq!(kr.state_hash(), k.state_hash());
    }

    // (b) `DecisionCollector::collect_decisions` hitting `HistoryGap` and `StaleCursor` under `max_queue_depth = 1`
    // (including provisional abort restoring `deferred_events` untouched before committing, and verifying that
    // `note_revision` scopes its deferred-events check to the gapped world so `edict:other`'s carried event does not
    // block `edict:world`'s replanned intent from naming `expected_revisions = {"edict:world": "r9"}`).
    for gap_code in [ErrorCode::HistoryGap, ErrorCode::StaleCursor] {
        use animus::motivation::{AgentActionDef, GoalDef};
        let mut k = make_contract_kernel(&format!("gap-nx-collect-{}", gap_code.as_str()));
        k.goals.push(GoalDef {
            id: "goal:relight".into(),
            priority_class: 5,
            urgency: 100,
            preference: 0,
            obligation: 0,
            expected_benefit: 50,
            estimated_cost: 0,
            risk: 0,
            desired_state: BTreeMap::from([("lantern.relighted".into(), Value::Bool(true))]),
            min_commitment_ticks: 0,
            interruptible: true,
            need_trigger: None,
            eligibility: BTreeMap::from([("lantern.open".into(), Value::Bool(false))]),
            terms: vec![],
        });
        k.actions.push(AgentActionDef {
            id: "action:relight".into(),
            preconditions: BTreeMap::from([("lantern.open".into(), Value::Bool(false))]),
            predicted_effects: BTreeMap::from([("lantern.relighted".into(), Value::Bool(true))]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        });
        DecisionCollector::observe_events(&mut k, &pre_gap_batch().iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
        assert_eq!(k.deferred_events(), 4);
        k.plans.insert("agent:a".into(), plan_on("lantern.open"));
        submit_waiting(&mut k, "intent.nx.col", "agent:a");
        let before_hash = k.state_hash();

        let gap_world = FactWorld { facts: snapshot_facts(), read: Some(gap_code), answers: true };

        // Provisional abort discards resynchronize effects and restores all 4 deferred events untouched (GEN-05).
        DecisionCollector::collect_decisions(&mut k, "tx:abort", 1, &gap_world, &observer, 100).unwrap();
        DecisionCollector::abort_decisions(&mut k, "tx:abort").unwrap();
        assert_eq!(k.deferred_events(), 4, "abort restores carried deferred_events");
        assert_eq!(k.state_hash(), before_hash, "abort leaves kernel unchanged");

        // Committed collection hitting HistoryGap / StaleCursor reconciles pre-gap deferred events via nexus_view,
        // preserves edict:other's carried event, and dispatches agent:a's replanned intent under frontier revision r9.
        let collected = DecisionCollector::collect_decisions(&mut k, "tx:commit", 1, &gap_world, &observer, 100).unwrap();
        DecisionCollector::commit_decisions(&mut k, "tx:commit").unwrap();
        assert_eq!(k.intents["intent.nx.col"].status, IntentStatus::Cancelled);
        assert_eq!(collected.len(), 1, "agent:a replans and dispatches after gap without being blocked by edict:other's carried event");
        assert_eq!(collected[0].action_type, "action:relight");
        assert_eq!(
            collected[0].expected_revisions,
            BTreeMap::from([("edict:world".to_string(), "r9".to_string())]),
            "note_revision scopes deferred-event check to edict:world (V-017)"
        );
        assert_eq!(held(&k, "agent:a", "lantern.open"), Value::Bool(false));
        assert_eq!(sources_of(&k, "agent:a", "lantern.open"), BTreeSet::from(["snapshot:edict:world".to_string()]));
        assert_eq!(held(&k, "agent:a", "torch.open"), Value::Bool(true));
        assert_eq!(held(&k, "agent:a", "person:a.note"), Value::from("official"));
        assert_eq!(sources_of(&k, "agent:a", "person:a.note"), BTreeSet::from(["snapshot:edict:world".to_string()]));
        assert_eq!(held(&k, "agent:b", "lantern.open"), Value::Unknown);
        assert_eq!(held(&k, "agent:b", "torch.open"), Value::Unknown);
        assert_eq!(held(&k, "agent:b", "person:a.note"), Value::Unknown);
        assert_eq!(k.deferred_events(), 1, "edict:other's carried event survives collect_decisions gap");
        assert_eq!(held(&k, "agent:a", "tower.open"), Value::Unknown);

        // Next tick delivers edict:other's carried event.
        k.step(2, 100).unwrap();
        assert_eq!(k.deferred_events(), 0);
        assert_eq!(held(&k, "agent:a", "tower.open"), Value::Bool(true));
        assert_eq!(sources_of(&k, "agent:a", "tower.open"), BTreeSet::from(["edict:other".to_string()]));
    }
}

/// tw 412 (ANIMUS §6.1 "If it does not provide subscriptions, the kernel must use snapshot polling and mark
/// observation freshness accordingly", §6.3 "When bounded-staleness synchronization is enabled, enforce the
/// configured maximum age per fact class"): tests subscribe filtering on ReferenceGraphWorld, automatic
/// snapshot polling fallback with freshness metadata, and SyncMode::BoundedStaleness enforcement per fact class.
#[test]
fn polling_provider_marks_freshness_and_enforces_bounded_staleness() {
    use animus::types::SyncMode;
    use animus::world_provider::{ProviderInfo, ReferenceGraphWorld, WorldProvider, WorldSnapshot};

    // 1. WorldProvider::subscribe filters ordered stream strictly after start_cursor.
    let mut rw = ReferenceGraphWorld::new("world:sub");
    rw.add_route("a", "b", 1, true);
    rw.set_route_open("a", "b", false, None);
    rw.set_stock("a", "grain", 10);
    rw.submit("cmd:p1", animus::world_provider::command::PRODUCE_STOCK, &Value::map([("location", "a".into()), ("resource", "grain".into()), ("amount", 5.into())])).unwrap();
    let filter = nexus::EventFilter::of_type("resource.produced");
    let sub_events = rw.subscribe(&filter, 0).unwrap();
    assert_eq!(sub_events.len(), 1);
    assert_eq!(sub_events[0].event_type, "resource.produced");
    assert!(rw.subscribe(&filter, sub_events[0].sequence).unwrap().is_empty());

    // 2. A read-only provider without subscribe capability triggers snapshot polling with freshness marking.
    #[derive(Clone)]
    struct PollingOnlyWorld {
        snap: Arc<Mutex<WorldSnapshot>>,
    }
    impl WorldProvider for PollingOnlyWorld {
        fn describe(&self) -> ProviderInfo {
            ProviderInfo { id: "poll:world".into(), read_only: true, supports_cancel: false, authority_scopes: vec!["poll.facts".into()] }
        }
        fn supports_subscribe(&self) -> bool { false }
        fn snapshot(&self) -> Result<WorldSnapshot> { Ok(self.snap.lock().unwrap().clone()) }
        fn watermark(&self) -> Tick { self.snap.lock().unwrap().watermark }
        fn poll_events(&self, _after: u64, _limit: usize) -> Result<Vec<Event>> {
            panic!("kernel must not call poll_events on a provider that does not support subscribe")
        }
        fn query(&self, _q: &Value) -> Result<Value> { Ok(Value::Null) }
        fn validate(&self, _c: &str, _p: &Value) -> Result<bool> { Ok(false) }
        fn submit(&mut self, _id: &str, _c: &str, _p: &Value) -> Result<Receipt> {
            Err(NexusError::new(ErrorCode::NotAuthorised, "read-only"))
        }
        fn status(&self, _id: &str) -> Result<Receipt> {
            Err(NexusError::new(ErrorCode::UnknownReference, "none"))
        }
        fn cancel(&mut self, _id: &str, _r: &str) -> Result<Receipt> {
            Err(NexusError::new(ErrorCode::Unsupported, "none"))
        }
        fn boxed_clone(&self) -> Box<dyn WorldProvider> { Box::new(self.clone()) }
    }

    let snap_state = Arc::new(Mutex::new(WorldSnapshot {
        revision: "r1".into(),
        cursor: 0,
        watermark: 5,
        facts: vec![
            Fact::new("market", "price", 10.into(), 1, "r1", "poll.facts"),
            Fact::new("weather", "clear", true.into(), 1, "r1", "poll.facts"),
        ],
    }));
    let mut cfg = KernelConfig::new("bounded-stale", 1);
    // Bounded staleness: default max age 5 ticks, stricter per-fact-class bound of 2 ticks for "price".
    cfg.sync_mode = SyncMode::BoundedStaleness(5);
    cfg.fact_staleness_bounds.insert("price".into(), 2);
    let mut k = AnimusKernel::new(cfg);
    k.register_provider(Box::new(PollingOnlyWorld { snap: snap_state.clone() })).unwrap();
    k.create_agent(AgentRecord::new("agent:a", "merchant")).unwrap();
    k.start().unwrap();

    // Tick 2: age of facts (effective_tick=1) is 1 <= 2 -> snapshot-polled and marked fresh (stale=false).
    k.step(2, 10).unwrap();
    let price_belief = k.beliefs["agent:a"].belief("market", "price").expect("polled price belief");
    assert_eq!(price_belief.value, Value::Int(10));
    assert_eq!(price_belief.evidence.get("freshness").and_then(Value::as_str), Some("snapshot_polled"));
    assert_eq!(price_belief.evidence.get("stale").and_then(Value::as_bool), Some(false));
    assert_eq!(price_belief.evidence.get("effective_tick").and_then(Value::as_int), Some(1));

    // Attach a plan depending on market.price.
    k.plans.insert("agent:a".into(), plan_on("market.price"));
    assert!(k.plans["agent:a"].valid);

    // Tick 4: age of market.price (effective_tick=1) is 3 > per-class bound 2 (while weather.clear is 3 <= default 5).
    k.step(4, 10).unwrap();
    let price_belief = k.beliefs["agent:a"].belief("market", "price").unwrap();
    let weather_belief = k.beliefs["agent:a"].belief("weather", "clear").unwrap();
    assert_eq!(price_belief.evidence.get("stale").and_then(Value::as_bool), Some(true), "price exceeds its 2-tick class bound");
    assert_eq!(weather_belief.evidence.get("stale").and_then(Value::as_bool), Some(false), "weather stays within default 5-tick bound");
    assert!(!k.plans["agent:a"].valid, "plan depending on stale fact class must be invalidated");
    assert!(
        !k.filter_events(Some("agent:a"), Some(event::OBSERVATION_STALE)).is_empty(),
        "stale fact must emit observation.stale"
    );

    // BoundedStaleness clamps advance to watermark + max_age (5 + 5 = 10): requesting tick 20 stops at tick 10!
    let reached = k.step(20, 50).unwrap();
    assert_eq!(reached, 10, "BoundedStaleness(5) with watermark=5 must not advance past tick 10");
}
