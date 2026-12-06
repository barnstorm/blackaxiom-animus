//! A gap in a provider's event stream resynchronizes the affected scope (spec 6.3, 18; V-016), and an observation
//! that does not fit the queue is carried forward, never dropped (spec 13; V-021).

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::ActivePlan;
use animus::types::AgentRecord;
use animus::vocabulary::event;
use animus::world_provider::{ProviderInfo, WorldSnapshot, WorldProvider};
use nexus::provider::{PUBLIC_POLICY, WITNESSED};
use nexus::{ErrorCode, Event, Fact, NexusError, Receipt, RecordRef, Result, Tick, Value};
use std::collections::BTreeSet;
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
    fn query(&self, _query: &Value) -> Result<Value> {
        Ok(Value::Null)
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
}
