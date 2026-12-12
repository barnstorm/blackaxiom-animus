//! A kernel restored from its snapshot and attached again to its world goes on exactly where it left off. The
//! cursor it had committed for the provider is part of the snapshot (spec 17) and is the one it resumes after
//! (spec 6.3): attaching the provider again must not replace it with a fresh feed's cursor, or the kernel takes
//! the events the feed still holds for a gap in the stream and perceives them a tick late.

use animus::beliefs::{Observation, PerceptionRecipients, PerceptionRule, PerceptionSource};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::{AgentRecord, FidelityProfile};
use animus::CollectiveDef;
use animus::world_provider::{ProviderInfo, WorldSnapshot, WorldProvider};
use nexus::provider::PUBLIC_POLICY;
use nexus::{ErrorCode, Event, NexusError, Receipt, Result, Tick, Value};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

/// A world that feeds events under its own sequence numbers, as a host's adapter does: it keeps what the kernel
/// has not read yet and reports the cursor just before its first unread event. A checkpoint between ticks saves
/// what is still unread, and a resumed feed carries the same numbers on.
#[derive(Clone, Default)]
struct Feed(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    events: VecDeque<Event>,
    next_seq: u64,
    watermark: Tick,
}

impl Feed {
    fn new(watermark: Tick) -> Self {
        Feed(Arc::new(Mutex::new(Inner { events: VecDeque::new(), next_seq: 1, watermark })))
    }

    /// The world commits an event: it goes to the feed under the next sequence number.
    fn commit(&self, event_type: &str, subject: &str, payload: Value, tick: Tick) {
        let mut f = self.0.lock().unwrap();
        let sequence = f.next_seq;
        f.next_seq += 1;
        f.events.push_back(Event {
            event_id: format!("provider:world:event:{sequence}"),
            source: "provider:world".into(),
            sequence,
            tick,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: vec![subject.into()],
            payload,
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: PUBLIC_POLICY.into(),
            schema_version: 1,
        });
        f.watermark = tick;
    }

    /// What a host saves with the kernel between ticks: the unread events, the next sequence number, the watermark.
    fn checkpoint(&self) -> (Vec<Event>, u64, Tick) {
        let f = self.0.lock().unwrap();
        (f.events.iter().cloned().collect(), f.next_seq, f.watermark)
    }

    fn restore(&self, (events, next_seq, watermark): (Vec<Event>, u64, Tick)) {
        let mut f = self.0.lock().unwrap();
        f.events = events.into();
        f.next_seq = next_seq;
        f.watermark = watermark;
    }
}

impl WorldProvider for Feed {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "provider:world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        let f = self.0.lock().unwrap();
        Ok(WorldSnapshot {
            revision: f.watermark.to_string(),
            cursor: f.events.front().map_or(f.next_seq - 1, |e| e.sequence - 1),
            watermark: f.watermark,
            facts: vec![],
        })
    }
    fn watermark(&self) -> Tick {
        self.0.lock().unwrap().watermark
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        let mut f = self.0.lock().unwrap();
        while f.events.front().map_or(false, |e| e.sequence <= after_cursor) {
            f.events.pop_front();
        }
        Ok(f.events.iter().take(limit).cloned().collect())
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

fn raid_perception() -> PerceptionRule {
    PerceptionRule {
        id: "perception:raid".into(),
        event_type: "example:raid".into(),
        subject: PerceptionSource::Payload("place".into()),
        predicate: PerceptionSource::Literal("raided_by".into()),
        value: PerceptionSource::Payload("leader".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: vec![],
    }
}

fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("resume", 7));
    k.create_agent(AgentRecord::new("agent:a", "resident")).unwrap();
    k.perception_rules = vec![raid_perception()];
    k
}

fn raids(bs: &animus::beliefs::BeliefStore) -> Vec<(String, Tick)> {
    bs.episodes.iter().map(|e| (e.value.as_str().unwrap_or("").to_string(), e.tick)).collect()
}

#[test]
fn a_restored_kernel_resumes_its_providers_stream_after_the_cursor_it_committed() {
    // The world and the kernel start together; the kernel perceives each event the tick after the world commits it.
    let feed = Feed::new(0);
    let mut k = kernel();
    k.register_provider(Box::new(feed.clone())).unwrap();
    k.start().unwrap();
    for (tick, leader) in [(1, "voss"), (2, "hale")] {
        k.step(tick, 100).unwrap();
        feed.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", leader.into())]), tick);
    }
    assert_eq!(raids(&k.beliefs["agent:a"]), vec![("voss".to_string(), 1)], "the first raid was read; the second is committed and unread");
    // Between ticks: save both. The host's checkpoint of the feed holds what lies after the kernel's cursor.
    let _ = feed.poll_events(1, 256).unwrap();
    let snapshot = k.export_snapshot();
    let saved_feed = feed.checkpoint();
    assert_eq!(saved_feed.0.len(), 1, "the second raid is still unread");
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("provider:world")).and_then(Value::as_int), Some(1), "the kernel committed a cursor past the first raid");

    // Load: a fresh kernel from the snapshot, then the world attached again (an empty feed, as a host's adapter
    // builds it) and the unread events put back under their own numbers, as the host saved them.
    let feed2 = Feed::new(0);
    let mut k2 = kernel();
    k2.restore_snapshot(&snapshot).unwrap();
    k2.register_provider(Box::new(feed2.clone())).unwrap();
    feed2.restore(saved_feed);
    k2.start().unwrap();
    assert_eq!(
        k2.canonical_state().get("provider_cursors").and_then(|c| c.get("provider:world")).and_then(Value::as_int),
        Some(1),
        "attaching the provider again leaves the committed cursor where the snapshot had it"
    );

    // Both go on identically: a step, a third raid committed, a step.
    for (kx, fx) in [(&mut k, &feed), (&mut k2, &feed2)] {
        kx.step(3, 100).unwrap();
        fx.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", "pike".into())]), 3);
        kx.step(4, 100).unwrap();
    }
    assert_eq!(k2.tick(), k.tick());
    assert_eq!(
        raids(&k2.beliefs["agent:a"]),
        raids(&k.beliefs["agent:a"]),
        "the same events, perceived at the same ticks"
    );
    assert_eq!(raids(&k.beliefs["agent:a"]), vec![("voss".to_string(), 1), ("hale".to_string(), 2), ("pike".to_string(), 3)]);
    assert_eq!(k2.resync_count, k.resync_count, "nothing was taken for a gap in the stream");
    assert_eq!(k2.canonical_state().get("beliefs"), k.canonical_state().get("beliefs"), "beliefs, memory included, are the same");
    assert_eq!(k2.state_hash(), k.state_hash());
}


/// A company that sends its two watchmen where its captain believes there is unrest (A5).
const WATCH: &str = r#"{
  "id": "collective:watch", "group": "watch", "speaks_for": "agent:a",
  "targets": {"believed": "unrest", "equals": true}, "score": [{"belief": "notice", "weight": 10}],
  "per_target": 1, "max_active": 2, "assigns": "ordered_to", "lease_ticks": 6, "interval": 1, "priority_class": 5
}"#;

fn watch() -> CollectiveDef {
    CollectiveDef::from_value(&nexus::json::parse(WATCH).unwrap()).unwrap()
}

fn trust_rule() -> animus::AdaptationRule {
    animus::AdaptationRule { rule_id: "trust".into(), target_field: "trust:agent:c".into(), min_value: 0, max_value: 1000, learning_rate: 500 }
}

fn tell(k: &mut AnimusKernel, agent: &str, subject: &str, predicate: &str, value: Value) {
    k.push_observation(Observation { recipient: agent.into(), subject: subject.into(), predicate: predicate.into(), value, tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null })
        .unwrap();
}

/// A resident who hears of raids, two watchmen who muster where they believe they were ordered and whom the
/// company sends, and what the captain believes of two sites. The collective definition, the goal, the action and
/// the adaptation rule are content, and are loaded again into a kernel that is restored.
fn company() -> AnimusKernel {
    let mut k = kernel();
    for id in ["agent:b", "agent:c"] {
        let mut a = AgentRecord::new(id, "watchman");
        a.memberships.insert("watch".into());
        k.create_agent(a).unwrap();
    }
    k.goals.push(animus::GoalDef {
        id: "goal:muster".into(),
        priority_class: 5,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: animus::GoapState::from([("agent.mustered".to_string(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: animus::GoapState::default(),
        terms: vec![],
    });
    k.actions.push(animus::AgentActionDef {
        id: "action:muster".into(),
        preconditions: [("{target}.ordered_to".to_string(), true.into())].into(),
        predicted_effects: animus::GoapState::from([("agent.mustered".to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![animus::ActionParam { name: "target".into(), believed: "ordered_to".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    });
    k.collective_defs.push(watch());
    for (site, notice) in [("site:x", 5), ("site:y", 9)] {
        tell(&mut k, "agent:a", site, "unrest", true.into());
        tell(&mut k, "agent:a", site, "notice", notice.into());
    }
    k.adaptation.register_rule(trust_rule());
    k
}

/// The raids the resident heard of, and when (its told beliefs of the two sites are not raids).
fn raids_of(k: &AnimusKernel) -> Vec<(String, Tick)> {
    k.beliefs["agent:a"].episodes.iter().filter(|e| e.predicate == "raided_by").map(|e| (e.value.as_str().unwrap_or("").to_string(), e.tick)).collect()
}

/// The decision events of the ticks after a restore, as the kernel's journal holds them.
fn events_after(k: &AnimusKernel, tick: Tick) -> Vec<(Tick, String, String, String, String)> {
    k.filter_events(None, None).iter().filter(|e| e.tick > tick).map(|e| (e.tick, e.entity.clone(), e.event_type.clone(), e.correlation_id.clone(), e.reason_code.clone())).collect()
}

/// A restored kernel goes on as the uninterrupted one after a fidelity change, a collective round and an adaptation
/// before the save (spec 17; V-015; A12: "collective records, adaptation keys ... controller scopes and epochs"): the
/// next ticks' events are perceived at the same ticks and the same decisions are journaled, and the state hash is
/// the saved one's and stays equal as both go on. A transition used to be counted in the hashed state but not saved,
/// so a restore after a fidelity change never hashed equal.
#[test]
fn a_restored_kernel_goes_on_as_the_uninterrupted_one_after_a_fidelity_change_and_a_collective_round() {
    let feed = Feed::new(0);
    let mut k = company();
    k.register_provider(Box::new(feed.clone())).unwrap();
    k.start().unwrap();
    for (tick, leader) in [(1, "voss"), (2, "hale")] {
        k.step(tick, 100).unwrap();
        feed.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", leader.into())]), tick);
    }
    // A collective round has sent both watchmen (their orders wait in the queue for the next tick), and one piece
    // of evidence has moved the captain's estimate.
    assert_eq!(k.tick(), 1);
    assert_eq!(k.collectives.len(), 1, "the round registered the collective");
    assert_eq!(k.assignments.len(), 2);
    assert_eq!(k.assignments["assignment.0"].recipient_id, "agent:b", "the round sent agent:b where the captain believes the unrest is worst");
    assert_eq!(k.adaptation.adapt("trust", "agent:a", "ev:1", 1000, true).unwrap(), Some(750));
    // A fidelity change at a safe point: agent:b has nothing out.
    assert!(k.request_fidelity("agent:b", FidelityProfile::Embodied, Some("executor:host")).unwrap().is_some(), "a transition before the save");
    assert_eq!(k.fidelity.leases.current("agent:b").unwrap().epoch, 2);

    // Between ticks: save both.
    let _ = feed.poll_events(1, 256).unwrap();
    let snapshot = k.export_snapshot();
    let saved_feed = feed.checkpoint();
    // Load: the same content, the snapshot, then the world attached again with what lies after the kernel's cursor.
    let feed2 = Feed::new(0);
    let mut k2 = company();
    k2.restore_snapshot(&snapshot).unwrap();
    k2.register_provider(Box::new(feed2.clone())).unwrap();
    feed2.restore(saved_feed);
    k2.start().unwrap();
    assert_eq!(k2.state_hash(), k.state_hash(), "a restored kernel hashes as the saved one, fidelity change, collective round and adaptation included");
    assert_eq!(k2.collectives, k.collectives);
    assert_eq!(k2.adaptation.estimates, k.adaptation.estimates);
    assert_eq!((k2.agents["agent:b"].fidelity, k2.fidelity.leases.current("agent:b").cloned()), (FidelityProfile::Embodied, k.fidelity.leases.current("agent:b").cloned()));

    // Both go on identically: a step (the orders reach the watchmen, who decide), a third raid, a step, a fourth,
    // a step.
    for (kx, fx) in [(&mut k, &feed), (&mut k2, &feed2)] {
        kx.step(3, 100).unwrap();
        fx.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", "pike".into())]), 3);
        kx.step(4, 100).unwrap();
        fx.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", "nash".into())]), 4);
        kx.step(5, 100).unwrap();
    }
    assert_eq!(k2.tick(), k.tick());
    assert_eq!(k2.tick(), 4);
    assert_eq!(raids_of(&k2), raids_of(&k), "the same events, perceived at the same ticks");
    assert_eq!(raids_of(&k), vec![("voss".to_string(), 1), ("hale".to_string(), 2), ("pike".to_string(), 3), ("nash".to_string(), 4)]);
    assert_eq!(k2.beliefs["agent:b"].get("site:y", "ordered_to"), &Value::Bool(true), "the order reached the watchman after the restore as before it");
    assert_eq!(events_after(&k2, 1), events_after(&k, 1), "the same decision events in the ticks after the restore");
    assert!(events_after(&k2, 1).iter().any(|e| e.2 == "plan.generated"), "the watchmen planned on their orders: {:?}", events_after(&k2, 1));
    let dispatched = |k: &AnimusKernel| k.intents.values().map(|i| (i.intent_id.clone(), i.agent_id.clone(), i.parameters.clone())).collect::<Vec<_>>();
    assert_eq!(dispatched(&k2), dispatched(&k), "the same intents under the same ids");
    assert_eq!(k2.resync_count, k.resync_count, "nothing was taken for a gap in the stream");
    assert_eq!(k2.adaptation.adapt("trust", "agent:a", "ev:1", 1000, true).unwrap(), None, "the evidence before the save is not applied again");
    assert_eq!(k2.canonical_state().get("beliefs"), k.canonical_state().get("beliefs"), "beliefs, memory included, are the same");
    assert_eq!(k2.state_hash(), k.state_hash());
}

/// The kernel's decision journal as a reader of the contract sees it (NEXUS §8, §10): each event's id, sequence, tick,
/// type, subject and payload, read from `after` to the head.
fn journal_from(k: &AnimusKernel, after: u64) -> Vec<(String, u64, Tick, String, Option<String>, Value)> {
    nexus::Provider::read_events(k, nexus::journal::DECISION, after, None, &nexus::EventFilter::any(), &nexus::Observer::unrestricted("reader"), 100_000)
        .unwrap()
        .events
        .into_iter()
        .map(|e| (e.event_id, e.sequence, e.tick, e.event_type, e.actor_id, e.payload))
        .collect()
}

fn journal_head(k: &AnimusKernel) -> u64 {
    nexus::Provider::get_frontier(k, nexus::journal::DECISION).unwrap().cursor
}

/// BA-CAR-001 AN-11.T2 ("A restored session and an uninterrupted session produce equivalent future decisions,
/// committed outcomes and event order under identical inputs"), SYS-08 and AN-11's correction ("Include required
/// runtime state, sequence counters"): a kernel restored into a new instance, as a host's load does, continues its
/// decision journal. Its frontier's cursor is the saved kernel's; a reader's cursor from before the save still reads
/// the same events under the same ids and sequences (NEXUS §18: "A provider checkpoint shall contain the history
/// consumed by each dependent engine"); and the events after the save are numbered from the saved head on, as the
/// uninterrupted kernel numbers them, never again from `animus:ev:1` (NEXUS §10: "Do not rewrite prior events").
#[test]
fn a_restored_kernel_continues_its_decision_journal_under_the_same_ids_and_sequences() {
    let feed = Feed::new(0);
    let mut k = company();
    k.register_provider(Box::new(feed.clone())).unwrap();
    k.start().unwrap();
    for (tick, leader) in [(1, "voss"), (2, "hale")] {
        k.step(tick, 100).unwrap();
        feed.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", leader.into())]), tick);
    }
    let saved_head = journal_head(&k);
    assert!(saved_head >= 3, "the ticks before the save journaled decisions: {saved_head}");
    let before_save = journal_from(&k, 0);
    assert_eq!(before_save.len() as u64, saved_head);

    let _ = feed.poll_events(1, 256).unwrap();
    let snapshot = k.export_snapshot();
    let saved_feed = feed.checkpoint();
    let feed2 = Feed::new(0);
    let mut k2 = company();
    k2.restore_snapshot(&snapshot).unwrap();
    k2.register_provider(Box::new(feed2.clone())).unwrap();
    feed2.restore(saved_feed);
    k2.start().unwrap();

    assert_eq!(journal_head(&k2), saved_head, "the restored kernel's frontier is at the saved head");
    assert_eq!(journal_from(&k2, 0), before_save, "a reader from before the save reads the same events, ids and sequences");
    assert_eq!(journal_from(&k2, saved_head - 1), journal_from(&k, saved_head - 1), "a cursor one short of the head reads the last event");
    assert!(journal_from(&k2, saved_head).is_empty(), "a reader at the saved head has nothing new yet");

    for (kx, fx) in [(&mut k, &feed), (&mut k2, &feed2)] {
        kx.step(3, 100).unwrap();
        fx.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", "pike".into())]), 3);
        kx.step(4, 100).unwrap();
        fx.commit("example:raid", "place:square", Value::map([("place", "place:square".into()), ("leader", "nash".into())]), 4);
        kx.step(5, 100).unwrap();
    }
    assert!(journal_head(&k) > saved_head, "the ticks after the save journaled decisions");
    assert_eq!(journal_head(&k2), journal_head(&k), "the same head after the same inputs");
    let after = journal_from(&k2, saved_head);
    assert_eq!(after, journal_from(&k, saved_head), "the events after the save: same ids, sequences, ticks, types and payloads");
    assert_eq!(after[0].0, format!("animus:ev:{}", saved_head + 1), "numbered on from the saved head");
    assert_eq!(after[0].1, saved_head + 1);
    let sequences: Vec<u64> = journal_from(&k2, 0).iter().map(|e| e.1).collect();
    assert_eq!(sequences, (1..=journal_head(&k2)).collect::<Vec<_>>(), "one journal, each sequence once, in order");
    assert_eq!(journal_from(&k2, 0), journal_from(&k, 0), "the whole journal is the uninterrupted kernel's");
    // And again across a second save: the restored kernel saves its journal as it holds it.
    let mut k3 = company();
    k3.restore_snapshot(&k2.export_snapshot()).unwrap();
    assert_eq!(journal_from(&k3, 0), journal_from(&k, 0));
}

/// BA-CAR-001 AN-11.T2 ("A restored session and an uninterrupted session produce equivalent future decisions,
/// committed outcomes and event order under identical inputs"), spec 7.2 ("Do not reuse an identifier within a
/// simulation instance"), GEN-04 and GEN-05.
///
/// Restoring a snapshot lifts `next_activity_seq` from the highest numeric `activity.<n>` suffix held in the snapshot
/// (not `activities.len() + 1`). Host-named activities (`activity.watch`, `custom:patrol`, `activity.watch2`) therefore
/// do not bump `next_activity_seq`, preserving immediate `state_hash()` equality and producing identical routine
/// activity IDs (`activity.1`, `activity.2`, ...) in restored and uninterrupted runs; conversely, a snapshot holding
/// `activity.5` with a lowered or absent `next_activity_seq` lifts to 6 so `activity.5` is never overwritten.
#[test]
fn restored_activity_sequence_matches_uninterrupted_and_never_reuses_numeric_ids() {
    use animus::agency::{ActivityInstance, RoutineDef};
    use nexus::json;

    let make = || {
        let mut k = AnimusKernel::new(KernelConfig::new("act-seq", 7));
        k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
        k.start().unwrap();
        k
    };
    let resign = |mut snap: Value, edit: &dyn Fn(&mut std::collections::BTreeMap<String, Value>)| -> Value {
        let mut body = snap.get("body").unwrap().as_map().unwrap().clone();
        edit(&mut body);
        let body = Value::Map(body);
        let checksum = json::hash(&body);
        snap = Value::map([("body", body), ("checksum", checksum.as_str().into())]);
        snap
    };

    // 1. Host-named activities (non-numeric `activity.*` and custom prefix) + due recurring routine: restored kernel
    // matches uninterrupted state_hash() immediately and emits identical routine activity IDs (`activity.1`, `activity.2`).
    let mut k = make();
    k.start_activity(ActivityInstance::new("activity.watch", "def:watch", "agent:g", 4, 0)).unwrap();
    k.start_activity(ActivityInstance::new("custom:patrol", "def:patrol", "agent:g", 4, 0)).unwrap();
    k.start_activity(ActivityInstance::new("activity.watch2", "def:watch", "agent:g", 4, 0)).unwrap();
    let mut routine = RoutineDef::new("routine:shift", "def:shift", "agent:g", 2, 2);
    routine.max_overlap = 4;
    k.register_routine(routine).unwrap();
    k.step(1, 100).unwrap();

    let snap = k.export_snapshot();
    let mut k2 = make();
    k2.restore_snapshot(&snap).unwrap();
    assert_eq!(k2.state_hash(), k.state_hash(), "host-named activities must not bump next_activity_seq on restore");

    for tick in [2, 3, 4] {
        k.step(tick, 100).unwrap();
        k2.step(tick, 100).unwrap();
        assert_eq!(k2.state_hash(), k.state_hash(), "tick {tick}: state_hash matches uninterrupted kernel");
        assert_eq!(k2.activities, k.activities, "tick {tick}: identical activity records");
    }
    assert!(k.activities.contains_key("activity.1") && k2.activities.contains_key("activity.1"), "both created activity.1");
    assert!(k.activities.contains_key("activity.2") && k2.activities.contains_key("activity.2"), "both created activity.2");
    assert!(!k2.activities.contains_key("activity.4"), "restored kernel must not skip ids past host-named activities");

    // Second save/restore mixing host-named and numeric activities: counter stays at 3 (not bumped to 6).
    let snap2 = k.export_snapshot();
    let mut k3 = make();
    k3.restore_snapshot(&snap2).unwrap();
    assert_eq!(k3.state_hash(), k.state_hash());
    k.step(6, 100).unwrap();
    k3.step(6, 100).unwrap();
    assert!(k.activities.contains_key("activity.3") && k3.activities.contains_key("activity.3"));
    assert_eq!(k3.state_hash(), k.state_hash());

    // 2. Snapshot holding a single numeric `activity.5` with lowered `next_activity_seq: 1` lifts to 6 so `activity.5`
    // is never reused or overwritten (spec 7.2).
    let mut k_five = make();
    k_five.start_activity(ActivityInstance::new("activity.5", "def:watch", "agent:g", 4, 0)).unwrap();
    let mut r_five = RoutineDef::new("routine:shift", "def:shift", "agent:g", 1, 1);
    r_five.max_overlap = 10;
    k_five.register_routine(r_five).unwrap();
    let lowered = resign(k_five.export_snapshot(), &|body| {
        body.insert("next_activity_seq".into(), 1.into());
    });
    let mut k_low = make();
    k_low.restore_snapshot(&lowered).unwrap();
    assert_eq!(k_low.export_snapshot().get("body").and_then(|b| b.get("next_activity_seq")).and_then(Value::as_int), Some(6));
    k_low.step(1, 100).unwrap();
    assert!(k_low.activities.contains_key("activity.5"), "existing activity.5 preserved");
    assert!(k_low.activities.contains_key("activity.6"), "routine creates activity.6 past highest numeric suffix");
    assert!(!k_low.activities.contains_key("activity.2"), "must not lift only to len()+1");

    // 3. Schema-1 snapshot (omitting `next_activity_seq`) holding `activity.5` also lifts to 6.
    let v1_missing_seq = resign(k_five.export_snapshot(), &|body| {
        body.insert("schema_version".into(), 1.into());
        body.remove("next_activity_seq");
        body.remove("journal");
        body.remove("decision_records");
        body.remove("put_receipts");
        body.remove("goal_choices");
    });
    let mut k_v1 = make();
    k_v1.restore_snapshot(&v1_missing_seq).unwrap();
    assert_eq!(k_v1.export_snapshot().get("body").and_then(|b| b.get("next_activity_seq")).and_then(Value::as_int), Some(6));
    k_v1.step(1, 100).unwrap();
    assert!(k_v1.activities.contains_key("activity.6"));

    // 4. Saved `next_activity_seq: 10` above highest present `activity.5` is preserved (never lowered to 6).
    let high_seq = resign(k_five.export_snapshot(), &|body| {
        body.insert("next_activity_seq".into(), 10.into());
    });
    let mut k_high = make();
    k_high.restore_snapshot(&high_seq).unwrap();
    assert_eq!(k_high.export_snapshot().get("body").and_then(|b| b.get("next_activity_seq")).and_then(Value::as_int), Some(10));
    k_high.step(1, 100).unwrap();
    assert!(k_high.activities.contains_key("activity.10"));

    // 5. Damaged non-integer `next_activity_seq` is refused without mutating target kernel (GEN-05).
    let damaged = resign(k_five.export_snapshot(), &|body| {
        body.insert("next_activity_seq".into(), "not-a-number".into());
    });
    let mut k_target = make();
    let before_hash = k_target.state_hash();
    assert_eq!(k_target.restore_snapshot(&damaged).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k_target.state_hash(), before_hash, "damaged snapshot must not partially mutate kernel");
}

/// BA-CAR-001 AN-11.T2 ("A restored session and an uninterrupted session produce equivalent future decisions,
/// committed outcomes and event order under identical inputs"), spec 7.2 ("Do not reuse an identifier within a
/// simulation instance"), GEN-04 and GEN-05.
///
/// Host-facing registration methods that accept caller-supplied IDs (`start_activity`, `submit_intent`, NEXUS
/// `Provider::submit`, and `propose_assignment`) lift their sequence counters past numeric suffixes (`activity.<n>`,
/// `intent.<n>`, `assignment.<n>`) identically to `Restored::read` / `parse_life`, and `start_activity` and
/// `propose_assignment` refuse duplicate IDs with `DuplicateConflict` without mutating state. An unmodified snapshot
/// therefore matches the uninterrupted kernel in `state_hash()` immediately and produces identical next IDs and
/// future states without ever overwriting existing records.
#[test]
fn live_registration_with_numeric_ids_matches_restored_counters_and_forbids_reuse() {
    use animus::agency::{ActivityInstance, AssignmentRecord, AssignmentStatus, CollectiveAgent, RoutineDef};
    use animus::motivation::{AgentActionDef, GoalDef};
    use animus::types::{ActionIntent, DeploymentMode, IntentStatus};
    use nexus::{Intent, Provider};
    use std::collections::BTreeMap;

    // 1. `start_activity`: numeric `"activity.5"` and `"activity.1"`, unmodified save/restore parity, no overwrite,
    // duplicate refusal (`DuplicateConflict`), and failed validation leaves `next_activity_seq` unchanged.
    for (id, expected_next) in [("activity.5", "activity.6"), ("activity.1", "activity.2")] {
        let make = || {
            let mut k = AnimusKernel::new(KernelConfig::new("live-act", 11));
            k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
            k.start().unwrap();
            k
        };
        let mut k = make();
        k.start_activity(ActivityInstance::new(id, "def:watch", "agent:g", 4, 0)).unwrap();
        let mut routine = RoutineDef::new("routine:shift", "def:shift", "agent:g", 1, 1);
        routine.max_overlap = 10;
        k.register_routine(routine).unwrap();

        // Duplicate `activity_id` is refused without mutating state or logging an event (GEN-05).
        let hash_before_dup = k.state_hash();
        let events_before_dup = k.event_log.len();
        assert_eq!(
            k.start_activity(ActivityInstance::new(id, "def:other", "agent:g", 9, 0)).unwrap_err().code,
            ErrorCode::DuplicateConflict,
            "duplicate activity_id {id} refused"
        );
        assert_eq!(k.state_hash(), hash_before_dup);
        assert_eq!(k.event_log.len(), events_before_dup);
        assert_eq!(k.activities[id].definition_id, "def:watch", "existing activity preserved");

        // Unmodified snapshot restores to identical state_hash() immediately, and stepping creates expected_next.
        let snap = k.export_snapshot();
        let mut k2 = make();
        k2.restore_snapshot(&snap).unwrap();
        assert_eq!(k2.state_hash(), k.state_hash(), "{id}: unmodified restore matches uninterrupted state_hash immediately");

        k.step(1, 100).unwrap();
        k2.step(1, 100).unwrap();
        assert!(k.activities.contains_key(id) && k2.activities.contains_key(id), "{id} preserved (never overwritten)");
        assert_eq!(k.activities[id].definition_id, "def:watch", "{id} definition untouched");
        assert!(k.activities.contains_key(expected_next) && k2.activities.contains_key(expected_next), "both created {expected_next}");
        assert_eq!(k2.activities, k.activities);
        assert_eq!(k2.state_hash(), k.state_hash(), "{id}: uninterrupted and restored match hash after stepping");
    }

    // Failed `start_activity("activity.99")` (conflict scope full) does NOT lift `next_activity_seq`.
    {
        let mut k = AnimusKernel::new(KernelConfig::new("live-act-fail", 11));
        k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
        k.scope_capacities.insert("post".into(), 0);
        k.start().unwrap();
        let mut blocked = ActivityInstance::new("activity.99", "def:watch", "agent:g", 4, 0);
        blocked.conflict_scope = "post".into();
        let before = k.state_hash();
        assert_eq!(k.start_activity(blocked).unwrap_err().code, ErrorCode::WorkLimitReached);
        assert_eq!(k.state_hash(), before, "failed start_activity does not advance next_activity_seq");
        let mut routine = RoutineDef::new("routine:shift", "def:shift", "agent:g", 1, 1);
        routine.max_overlap = 4;
        k.register_routine(routine).unwrap();
        k.step(1, 100).unwrap();
        assert!(k.activities.contains_key("activity.1") && !k.activities.contains_key("activity.100"));
    }

    // 2. `submit_intent` (and NEXUS `Provider::submit`): numeric `"intent.5"` and `"intent.1"`, unmodified save/restore
    // parity, planned dispatch creates `"intent.6"` / `"intent.2"` without overwriting, and refused submissions do not
    // advance `next_intent_seq`.
    let make_planner = || {
        let mut k = AnimusKernel::new(KernelConfig::new("live-int", 13));
        k.goals.push(GoalDef {
            id: "goal:work".into(),
            priority_class: 5,
            urgency: 100,
            preference: 0,
            obligation: 0,
            expected_benefit: 50,
            estimated_cost: 0,
            risk: 0,
            desired_state: BTreeMap::from([("job.done".to_string(), Value::Bool(true))]),
            min_commitment_ticks: 0,
            interruptible: true,
            need_trigger: None,
            eligibility: BTreeMap::new(),
            terms: vec![],
        });
        k.actions.push(AgentActionDef {
            id: "action:work".into(),
            preconditions: BTreeMap::new(),
            predicted_effects: BTreeMap::from([("job.done".to_string(), Value::Bool(true))]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        });
        k.create_agent(AgentRecord::new("agent:a", "worker")).unwrap();
        k.create_agent(AgentRecord::new("agent:b", "worker")).unwrap();
        k.start().unwrap();
        k
    };
    let manual_intent = |id: &str, agent: &str, epoch: u64| ActionIntent {
        intent_id: id.into(),
        agent_id: agent.into(),
        action_type: "action:manual".into(),
        parameters: Value::Null,
        requested_tick: 0,
        deadline_tick: Some(50),
        expected_revisions: BTreeMap::new(),
        idempotency_key: format!("live-int/{id}"),
        execution_epoch: epoch,
        status: IntentStatus::Dispatched,
        executor_id: animus::DEFAULT_EXECUTOR.into(),
        progress: 0,
        reservations: vec![],
    };

    for (id, expected_next) in [("intent.5", "intent.6"), ("intent.1", "intent.2")] {
        let mut k = make_planner();
        // Submit on agent:b so agent:a is free to plan and dispatch its own intent on tick 1.
        k.submit_intent(manual_intent(id, "agent:b", 1)).unwrap();
        let snap = k.export_snapshot();
        let mut k2 = make_planner();
        k2.restore_snapshot(&snap).unwrap();
        assert_eq!(k2.state_hash(), k.state_hash(), "{id}: unmodified restore matches uninterrupted state_hash immediately");

        k.step(1, 100).unwrap();
        k2.step(1, 100).unwrap();
        assert_eq!(k.intents[id].action_type, "action:manual", "{id} preserved (never overwritten)");
        assert_eq!(k2.intents[id].action_type, "action:manual");
        assert!(k.intents.contains_key(expected_next) && k2.intents.contains_key(expected_next), "both dispatched {expected_next}");
        assert_eq!(k.intents[expected_next].action_type, "action:work");
        assert_eq!(k2.intents, k.intents);
        assert_eq!(k2.state_hash(), k.state_hash(), "{id}: uninterrupted and restored match hash after stepping");
    }

    // NEXUS contract `Provider::submit` with numeric `operation_id = "intent.5"` lifts `next_intent_seq` to 6 too.
    {
        let mut k = make_planner();
        let receipt = Provider::submit(
            &mut k,
            &Intent {
                operation_id: "intent.5".into(),
                issuer_id: "host".into(),
                actor_ref: Some("agent:b".into()),
                action_type: "action:work".into(),
                schema_version: 1,
                effective_tick: Some(0),
                expected_revisions: BTreeMap::new(),
                execution_epoch: Some(1),
                parameters: Value::Null,
            },
        )
        .unwrap();
        assert_eq!(receipt.status, nexus::Status::Accepted);
        let snap = k.export_snapshot();
        let mut k2 = make_planner();
        k2.restore_snapshot(&snap).unwrap();
        assert_eq!(k2.state_hash(), k.state_hash(), "Provider::submit(\"intent.5\") matches restore immediately");
        k.step(1, 100).unwrap();
        k2.step(1, 100).unwrap();
        assert!(k.intents.contains_key("intent.5") && k.intents.contains_key("intent.6"));
        assert_eq!(k2.state_hash(), k.state_hash());
    }

    // Refused `submit_intent("intent.99")` (stale epoch or Observation mode) does NOT lift `next_intent_seq`.
    {
        let mut k = make_planner();
        let _ = k.fidelity.leases.grant("agent:b", animus::DEFAULT_EXECUTOR);
        let before = k.state_hash();
        assert_eq!(k.submit_intent(manual_intent("intent.99", "agent:b", 0)).unwrap_err().code, ErrorCode::NotAuthorised);
        assert_eq!(k.state_hash(), before, "stale-epoch submit_intent does not lift next_intent_seq");
        k.step(1, 100).unwrap();
        assert!(k.intents.contains_key("intent.1") && !k.intents.contains_key("intent.100"));

        let mut cfg = KernelConfig::new("live-int-obs", 13);
        cfg.deployment_mode = DeploymentMode::Observation;
        let mut k_obs = AnimusKernel::new(cfg);
        k_obs.create_agent(AgentRecord::new("agent:b", "worker")).unwrap();
        k_obs.start().unwrap();
        assert_eq!(k_obs.submit_intent(manual_intent("intent.99", "agent:b", 1)).unwrap_err().code, ErrorCode::NotAuthorised);
        assert_eq!(
            k_obs.export_snapshot().get("body").and_then(|b| b.get("next_intent_seq")).and_then(Value::as_int),
            Some(1),
            "observation refusal does not lift next_intent_seq"
        );
    }

    // 3. `propose_assignment`: numeric `"assignment.5"` and `"assignment.0"`, unmodified save/restore parity,
    // both autonomous collective (`run_autonomous_collectives`) and content collective (`run_collectives`) issue
    // `"assignment.6"` / `"assignment.1"` without overwriting, duplicate refusal (`DuplicateConflict`), and failed
    // validation leaves `next_assignment_seq` unchanged.
    let make_collective_kernel = || {
        let mut k = AnimusKernel::new(KernelConfig::new("live-asgn", 17));
        let mut a = AgentRecord::new("agent:a", "guard");
        a.capabilities.insert("patrol".into());
        a.memberships.insert("watch".into());
        let mut b = AgentRecord::new("agent:b", "guard");
        b.capabilities.insert("patrol".into());
        b.memberships.insert("watch".into());
        k.create_agent(a).unwrap();
        k.create_agent(b).unwrap();
        k.goals.push(GoalDef {
            id: "goal:patrol".into(),
            priority_class: 5,
            urgency: 100,
            preference: 0,
            obligation: 0,
            expected_benefit: 50,
            estimated_cost: 0,
            risk: 0,
            desired_state: BTreeMap::from([("gate.safe".to_string(), Value::Bool(true))]),
            min_commitment_ticks: 0,
            interruptible: true,
            need_trigger: None,
            eligibility: BTreeMap::from([("gate.threat".to_string(), Value::Bool(true))]),
            terms: vec![],
        });
        k.actions.push(AgentActionDef {
            id: "action:patrol".into(),
            preconditions: BTreeMap::from([("gate.threat".to_string(), Value::Bool(true))]),
            predicted_effects: BTreeMap::from([("gate.safe".to_string(), Value::Bool(true))]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["patrol".to_string()]),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        });
        let mut col = CollectiveAgent::new("collective:watch");
        col.members.insert("agent:a".into());
        col.members.insert("agent:b".into());
        col.delegated_scopes.insert("patrol".into());
        col.assignment_scope = "patrol".into();
        col.autonomous = true;
        col.priority_class = 5;
        k.register_collective(col).unwrap();
        k.start().unwrap();
        k
    };
    let manual_asgn = |id: &str, scope: &str| AssignmentRecord {
        assignment_id: id.into(),
        issuer_id: "collective:watch".into(),
        recipient_id: "agent:b".into(),
        activity_def_id: "manual_post".into(),
        scope: scope.into(),
        priority_class: 5,
        deadline_tick: Some(50),
        compulsory: true,
        status: AssignmentStatus::Proposed,
        cause: "manual".into(),
    };

    for (id, expected_next) in [("assignment.5", "assignment.6"), ("assignment.0", "assignment.1")] {
        let mut k = make_collective_kernel();
        k.propose_assignment(manual_asgn(id, "patrol")).unwrap();

        // Duplicate `assignment_id` is refused with DuplicateConflict and no state mutation (GEN-05).
        let hash_before_dup = k.state_hash();
        let events_before_dup = k.event_log.len();
        assert_eq!(
            k.propose_assignment(manual_asgn(id, "patrol")).unwrap_err().code,
            ErrorCode::DuplicateConflict,
            "duplicate assignment_id {id} refused"
        );
        assert_eq!(k.state_hash(), hash_before_dup);
        assert_eq!(k.event_log.len(), events_before_dup);
        assert_eq!(k.assignments[id].activity_def_id, "manual_post");

        // Trigger the autonomous collective to issue a new assignment on tick 1.
        tell(&mut k, "collective:watch", "gate", "threat", Value::Bool(true));

        let snap = k.export_snapshot();
        let mut k2 = make_collective_kernel();
        k2.restore_snapshot(&snap).unwrap();
        assert_eq!(k2.state_hash(), k.state_hash(), "{id}: unmodified restore matches uninterrupted state_hash immediately");

        k.step(1, 100).unwrap();
        k2.step(1, 100).unwrap();
        assert_eq!(k.assignments[id].activity_def_id, "manual_post", "{id} preserved (never overwritten)");
        assert!(k.assignments.contains_key(expected_next) && k2.assignments.contains_key(expected_next), "both issued {expected_next}");
        assert_eq!(k2.assignments, k.assignments);
        assert_eq!(k2.next_assignment_seq, k.next_assignment_seq);
        assert_eq!(k2.state_hash(), k.state_hash(), "{id}: uninterrupted and restored match hash after stepping");
    }

    // Content collective (`CollectiveDef` / `run_collectives`) also continues past `"assignment.5"` with matching hash.
    {
        let make_content = || {
            let mut k = AnimusKernel::new(KernelConfig::new("live-asgn-def", 17));
            for id in ["agent:a", "agent:b"] {
                let mut a = AgentRecord::new(id, "guard");
                a.memberships.insert("watch".into());
                k.create_agent(a).unwrap();
            }
            let mut col = CollectiveAgent::new("collective:watch");
            col.members.insert("agent:a".into());
            col.members.insert("agent:b".into());
            col.delegated_scopes.insert("patrol".into());
            col.delegated_scopes.insert("watch".into());
            k.register_collective(col).unwrap();
            k.collective_defs.push(watch());
            k.start().unwrap();
            k
        };
        let mut k = make_content();
        k.propose_assignment(manual_asgn("assignment.5", "patrol")).unwrap();
        tell(&mut k, "agent:a", "site:north", "unrest", Value::Bool(true));
        tell(&mut k, "agent:a", "site:north", "notice", 10.into());
        let snap = k.export_snapshot();
        let mut k2 = make_content();
        k2.restore_snapshot(&snap).unwrap();
        assert_eq!(k2.state_hash(), k.state_hash());
        k.step(1, 100).unwrap();
        k2.step(1, 100).unwrap();
        assert!(k.assignments.contains_key("assignment.5") && k.assignments.contains_key("assignment.6"));
        assert_eq!(k2.state_hash(), k.state_hash());
    }

    // Failed `propose_assignment("assignment.99")` (unauthorized scope) does NOT lift `next_assignment_seq`.
    {
        let mut k = make_collective_kernel();
        let before = k.state_hash();
        assert_eq!(k.propose_assignment(manual_asgn("assignment.99", "unauthorised_scope")).unwrap_err().code, ErrorCode::NotAuthorised);
        assert_eq!(k.next_assignment_seq, 0, "failed propose_assignment does not lift next_assignment_seq");
        assert_eq!(k.state_hash(), before);
    }
}
