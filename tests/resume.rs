//! A kernel restored from its snapshot and attached again to its world goes on exactly where it left off. The
//! cursor it had committed for the provider is part of the snapshot (spec 17) and is the one it resumes after
//! (spec 6.3): attaching the provider again must not replace it with a fresh feed's cursor, or the kernel takes
//! the events the feed still holds for a gap in the stream and perceives them a tick late.

use animus::beliefs::{PerceptionRecipients, PerceptionRule, PerceptionSource};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::AgentRecord;
use animus::world_provider::{ProviderInfo, WorldSnapshot, WorldProvider};
use nexus::provider::PUBLIC_POLICY;
use nexus::{ErrorCode, Event, NexusError, Receipt, Result, Tick, Value};
use std::collections::VecDeque;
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
