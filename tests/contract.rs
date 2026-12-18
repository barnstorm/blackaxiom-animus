//! ANIMUS speaking NEXUS's contract: any `nexus::Provider` as the kernel's world (ARC-005, I-02), shared
//! family scopes (NEXUS §7), a `submit` that does something real, and `Advance`, `Checkpoint` and
//! `DecisionCollector` for the contract-only composition.

use animus::world_provider::WorldProvider;
use animus::{AnimusKernel, KernelConfig, ReferenceGraphWorld};
use nexus::ownership::family;
use nexus::provider::{ProjectionPage, PUBLIC_POLICY, WITNESSED};
use nexus::{cap, Advance, Checkpoint, Composition, Cursor, DecisionCollector, ErrorCode, Event, Frontier, Intent, NarrativeRunner, NexusError, Observer, Provider, Receipt, Result, Revision, ServiceDescriptor, SharedQuery, Slots, Status, Tick, Value};
use std::collections::BTreeSet;

/// A small world that is not EDICT and not ANIMUS's reference world.
struct TinyWorld {
    tick: Tick,
    rev: u64,
    events: Vec<Event>,
    facts: Vec<nexus::Fact>,
    submitted: Vec<String>,
    /// Every intent the world was given, as it came.
    intents: Vec<Intent>,
    /// An intent the world commits inside each `advance_to`, as a world resolving work in its tick does: the
    /// journal grows between B2 and B4.
    commits_on_advance: Option<Intent>,
    /// A world that keeps only its recent history (NEXUS §20): a read after a cursor before this is `HISTORY_GAP`.
    /// Settable after the world is handed to a kernel, which owns it from then on: a test keeps its own handle.
    compact_before: std::rc::Rc<std::cell::Cell<Option<Cursor>>>,
    /// While set, what the world commits is restricted: only an observer holding that policy may read it (I-06).
    restricted: std::rc::Rc<std::cell::Cell<bool>>,
}

impl TinyWorld {
    fn new() -> Self {
        TinyWorld { tick: 0, rev: 0, events: Vec::new(), facts: Vec::new(), submitted: Vec::new(), intents: Vec::new(), commits_on_advance: None, compact_before: std::rc::Rc::new(std::cell::Cell::new(None)), restricted: std::rc::Rc::new(std::cell::Cell::new(false)) }
    }
    fn frontier(&self) -> Frontier {
        Frontier { revision: Revision(format!("r{}", self.rev)), cursor: self.events.len() as u64, tick: self.tick }
    }
}

impl Provider for TinyWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        match SharedQuery::try_from_value(q)?.expect("shared query") {
            SharedQuery::Facts { subject, predicate } => Ok(ProjectionPage {
                frontier: self.frontier(),
                items: self.facts.iter().filter(|f| subject.as_deref().map_or(true, |s| f.subject == s) && predicate.as_deref().map_or(true, |p| f.predicate == p)).map(nexus::Fact::to_value).collect(),
            }),
            _ => Ok(ProjectionPage { frontier: self.frontier(), items: vec![] }),
        }
    }
    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        let gone = self.compact_before.get().unwrap_or(0);
        if after < gone {
            return Err(NexusError::new(ErrorCode::HistoryGap, format!("history before {gone} is gone")));
        }
        let events = self.events.iter().filter(|e| e.sequence > after).take(limit).filter(|e| o.may_read(&e.visibility) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect();
        Ok(nexus::provider::EventPage { events, next_cursor: self.events.len() as u64, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.rev += 1;
        self.intents.push(intent.clone());
        let seq = (self.events.len() + 1) as u64;
        self.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick: self.tick,
            event_type: format!("{}.", intent.action_type),
            actor_id: intent.actor_ref.clone(),
            subject_ids: vec![],
            payload: intent.parameters.clone(),
            cause_event_ids: vec![],
            correlation_id: Some(intent.operation_id.clone()),
            visibility: if self.restricted.get() { "restricted".to_string() } else { nexus::provider::PUBLIC_POLICY.to_string() },
            schema_version: 1,
        });
        self.submitted.push(intent.action_type.clone());
        Ok(Receipt::new(&intent.operation_id, Status::Queued))
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

impl Advance for TinyWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        if let Some(i) = self.commits_on_advance.clone() {
            let _ = self.submit(&i);
        }
        self.tick = target;
        self.rev += 1;
        Ok(self.frontier())
    }
}

fn running_kernel(id: &str) -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new(id, 1));
    k.start().unwrap();
    k
}

/// NEXUS §10: "Suspend dependent processing on an unresolved gap. Recover by replay or compatible snapshot and
/// cursor"; §20: a world reports `HISTORY_GAP`. When the world's journal can no longer be read after the kernel's
/// cursor, the collection resynchronizes the scope as a detected gap does (spec 6.3, 18; V-016): the world's facts
/// reach the beliefs they concern and nobody else, a plan resting on a belief learned from that world is suspended
/// and the actor wakes, the cursor becomes the world's frontier, one kernel event records the old and the new
/// cursor, and nothing of the lost events is guessed. The stream then goes on after that cursor.
#[test]
fn a_history_gap_from_the_world_resynchronizes_the_scope() {
    use animus::beliefs::Observation;
    use animus::motivation::ActivePlan;
    use animus::types::AgentRecord;
    use std::collections::BTreeSet;
    let plan_on = |dependency: &str| ActivePlan { goal_id: "goal:go".into(), steps: vec![format!("go?to={dependency}")], next_step: 0, cost: 1, dependencies: BTreeSet::from([dependency.to_string()]), valid: true };
    let mut k = running_kernel("gap");
    for id in ["agent:a", "agent:b"] {
        k.create_agent(AgentRecord::new(id, "trader")).unwrap();
    }
    let observer = Observer::unrestricted("animus");
    let mut world = TinyWorld::new();
    let state = |op: &str, subject: &str| Intent { operation_id: op.into(), issuer_id: "tiny:world".into(), actor_ref: Some(subject.into()), action_type: "example:state".into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::map([("open", true.into())]) };
    // The first collection perceives the world's first event: the bridge is open, learned from the world.
    world.submit(&state("op:1", "bridge")).unwrap();
    DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &world, &observer, 100).unwrap();
    // The world's tick stood: each collection here is committed, as the composition commits it.
    DecisionCollector::commit_decisions(&mut k, "tx:1").unwrap();
    assert_eq!(k.beliefs["agent:b"].get("bridge", "open"), &Value::Bool(true));
    assert_eq!(k.beliefs["agent:b"].beliefs.get(&("bridge".to_string(), "open".to_string())).unwrap().sources, BTreeSet::from(["tiny:world".to_string()]));
    // agent:a learned from the world that the market is open (the world's word, which a resynchronization may correct;
    // a belief from elsewhere it may not, V-005); each plans on what it holds.
    k.beliefs.get_mut("agent:a").unwrap().observe(Observation { recipient: "agent:a".into(), subject: "market:1".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "tiny:world".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
    k.plans.insert("agent:a".into(), plan_on("market:1.open"));
    k.plans.insert("agent:b".into(), plan_on("bridge.open"));
    for a in k.agents.values_mut() {
        a.next_decision_tick = 99;
    }

    // The world keeps only its recent history: event 2 is committed and what lies before it is gone. Its facts
    // say the market is shut, and say nothing of the bridge.
    world.submit(&state("op:2", "quay")).unwrap();
    world.compact_before.set(Some(2));
    world.facts.push(nexus::Fact::new("market:1", "open", false.into(), 2, "r2", "tiny:world"));
    let before = k.event_log.len();
    DecisionCollector::collect_decisions(&mut k, "tx:2", 2, &world, &observer, 100).unwrap();
    DecisionCollector::commit_decisions(&mut k, "tx:2").unwrap();

    assert_eq!(k.beliefs["agent:a"].get("market:1", "open"), &Value::Bool(false), "the world's fact replaced the stale belief");
    assert_eq!(k.beliefs["agent:a"].beliefs.get(&("market:1".to_string(), "open".to_string())).unwrap().sources, BTreeSet::from(["snapshot:tiny:world".to_string()]));
    assert_eq!(k.beliefs["agent:b"].get("market:1", "open"), &Value::Unknown, "a fact reaches only the beliefs it concerns (V-005)");
    assert_eq!(k.beliefs["agent:b"].get("bridge", "open"), &Value::Bool(true), "the lost event is not guessed: what the world's facts do not say stands");
    assert_eq!(k.beliefs["agent:b"].get("quay", "open"), &Value::Unknown, "the event the journal can no longer serve was not perceived either");
    assert!(!k.plans["agent:a"].valid, "a plan resting on a changed fact is invalid");
    assert!(!k.plans["agent:b"].valid, "a plan resting on a belief learned from the world is suspended though the value stands");
    assert!(k.agents["agent:b"].next_decision_tick <= 2, "and the actor wakes");
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("nexus")).and_then(Value::as_int), Some(2), "the cursor is the world's frontier");
    let resyncs: Vec<_> = k.filter_events(None, Some(animus::vocabulary::event::PROVIDER_RESYNCHRONIZED)).into_iter().cloned().collect();
    assert_eq!(resyncs.len(), 1, "one event for the resynchronization: {:?}", k.event_log.iter().skip(before).collect::<Vec<_>>());
    assert_eq!((resyncs[0].entity.as_str(), resyncs[0].correlation_id.as_str(), resyncs[0].reason_code.as_str()), ("tiny:world", "1->2", "HISTORY_GAP"));
    assert_eq!(k.resync_count, 1);
    assert_eq!(k.backpressure_rejections, 0);

    // The stream goes on strictly after that cursor.
    world.submit(&state("op:3", "tower")).unwrap();
    DecisionCollector::collect_decisions(&mut k, "tx:3", 3, &world, &observer, 100).unwrap();
    assert_eq!(k.beliefs["agent:b"].get("tower", "open"), &Value::Bool(true));
    assert_eq!(k.resync_count, 1, "no second gap");
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("nexus")).and_then(Value::as_int), Some(3));
}


/// A kernel that joins a world at tick 1 steps to the collection's boundary in one call, so its first plan is made at
/// tick 1; the intent goes to the world effective at the boundary it executes at (addendum A11: for the next permitted
/// boundary). EDICT refuses an intent whose effective tick is not after its own, which is how a first collection lost
/// its intents under the session.
#[test]
fn an_intent_of_a_catch_up_collection_is_effective_at_the_collection_tick() {
    use animus::beliefs::Observation;
    use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
    use animus::types::AgentRecord;
    use animus::GoapState;
    use std::collections::BTreeSet;
    let mut k = AnimusKernel::new(KernelConfig::new("catchup", 11));
    k.create_agent(AgentRecord::new("agent:a", "soldier")).unwrap();
    k.goals.push(GoalDef {
        id: "goal:obey".into(),
        priority_class: 5,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent.marched".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::default(),
        terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "action:march".into(),
        preconditions: [("{target}.ordered_to".into(), true.into())].into(),
        predicted_effects: GoapState::from([("agent.marched".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "ordered_to".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    });
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "site:north".into(), predicate: "ordered_to".into(), value: true.into(), tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    k.start().unwrap();
    assert_eq!(k.tick(), 0, "the kernel joins at 0; the world is at 1 after its setup");
    let world = TinyWorld::new();
    let intents = DecisionCollector::collect_decisions(&mut k, "tx:1", 2, &world, &Observer::unrestricted("animus"), 100).unwrap();
    assert!(!intents.is_empty(), "the first plan dispatches an intent");
    assert!(intents.iter().all(|i| i.effective_tick == Some(2)), "effective at the boundary it executes at: {:?}", intents.iter().map(|i| i.effective_tick).collect::<Vec<_>>());
    assert!(k.intents.values().any(|i| i.requested_tick == 1), "the plan itself was made at tick 1, and the kernel's record keeps that");
}

/// The same for a kernel with a world of its own wrapped in `NexusWorld`: when the world's journal answers
/// `HISTORY_GAP` to the kernel's poll, the scope is resynchronized from the world's snapshot and the provider is
/// not held as failed (V-017 is for a world that cannot answer at all).
#[test]
fn a_history_gap_answered_to_a_kernel_with_its_own_world_resynchronizes_too() {
    use animus::beliefs::Observation;
    use animus::motivation::ActivePlan;
    use animus::types::AgentRecord;
    let mut world = TinyWorld::new();
    let compact = std::rc::Rc::clone(&world.compact_before);
    world.tick = 10; // the kernel's strict watermark (spec 6.3) is the world's tick
    world.facts.push(nexus::Fact::new("market:1", "open", false.into(), 1, "r1", "tiny:world"));
    world.submit(&Intent { operation_id: "op:1".into(), issuer_id: "tiny:world".into(), actor_ref: Some("bridge".into()), action_type: "example:state".into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::map([("open", true.into())]) }).unwrap();
    let mut k = running_kernel("own");
    k.create_agent(AgentRecord::new("agent:a", "trader")).unwrap();
    k.register_nexus_provider(Box::new(world), Observer::unrestricted("animus")).unwrap();
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("tiny:world")).and_then(Value::as_int), Some(1), "the kernel starts after the world's frontier, from the snapshot");
    // What the world told agent:a of the market (the world's word, which a resynchronization corrects).
    k.beliefs.get_mut("agent:a").unwrap().observe(Observation { recipient: "agent:a".into(), subject: "market:1".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "tiny:world".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
    k.plans.insert("agent:a".into(), ActivePlan { goal_id: "goal:go".into(), steps: vec!["go?to=market:1".into()], next_step: 0, cost: 1, dependencies: ["market:1.open".to_string()].into(), valid: true });

    // The world commits a second event and keeps only its history from there.
    k.provider_mut("tiny:world").unwrap().submit("op:2", "example:state", &Value::map([("open", true.into())])).unwrap();
    compact.set(Some(2));
    k.step(1, 100).unwrap();

    assert!(k.inspect().failed_providers.is_empty(), "a world that answers HISTORY_GAP answered; it is not a failed provider");
    assert_eq!(k.beliefs["agent:a"].get("market:1", "open"), &Value::Bool(false));
    assert_eq!(k.beliefs["agent:a"].beliefs.get(&("market:1".to_string(), "open".to_string())).unwrap().sources, BTreeSet::from(["snapshot:tiny:world".to_string()]));
    assert!(!k.plans["agent:a"].valid);
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("tiny:world")).and_then(Value::as_int), Some(2), "the cursor is the snapshot's");
    let resyncs: Vec<_> = k.filter_events(None, Some(animus::vocabulary::event::PROVIDER_RESYNCHRONIZED)).into_iter().cloned().collect();
    assert_eq!(resyncs.len(), 1);
    assert_eq!((resyncs[0].entity.as_str(), resyncs[0].correlation_id.as_str(), resyncs[0].reason_code.as_str()), ("tiny:world", "1->2", "HISTORY_GAP"));
    assert_eq!(k.resync_count, 1);
    // The poll goes on after that cursor.
    k.step(2, 100).unwrap();
    assert_eq!(k.resync_count, 1);
    assert!(k.inspect().failed_providers.is_empty());
}


/// NEXUS §10: "a filtered stream shall expose a next cursor even when intervening events are not visible"; I-16:
/// "Invisible events do not cause false gaps." A kernel with a world of its own, wrapped in `NexusWorld`, reads
/// the world's journal through its observer: the kernel's cursor follows the page's next cursor, past what the
/// observer may not read, and a sequence the observer may not read is not taken for a gap. A world that keeps
/// the cursor contract says itself when its history is gone (`HISTORY_GAP`); the kernel reads missing sequences
/// only on a feed that gives no page cursor of its own.
#[test]
fn a_filtered_streams_cursor_follows_its_page_and_invisible_events_are_not_gaps() {
    use animus::{PerceptionRecipients, PerceptionRule, PerceptionSource};
    use animus::types::AgentRecord;
    let mut world = TinyWorld::new();
    world.tick = 10;
    let restricted = std::rc::Rc::clone(&world.restricted);
    let mut k = running_kernel("filtered");
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    // Every event says of its `place` whether it is `open`.
    k.perception_rules.push(PerceptionRule {
        id: "perception:place_open".into(),
        event_type: "*".into(),
        subject: PerceptionSource::Payload("place".into()),
        predicate: PerceptionSource::Literal("open".into()),
        value: PerceptionSource::Payload("open".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: vec![],
        repeat: Default::default(),
    });
    // The kernel's observer may read public events only.
    k.register_nexus_provider(Box::new(world), Observer::scoped("animus", &[])).unwrap();
    let cursor = |k: &AnimusKernel| k.canonical_state().get("provider_cursors").and_then(|c| c.get("tiny:world")).and_then(Value::as_int);
    let commit = |k: &mut AnimusKernel, op: &str, place: &str| k.provider_mut("tiny:world").unwrap().submit(op, "example:state", &Value::map([("place", place.into()), ("open", true.into())])).unwrap();

    // 1 is public, 2 and 3 are not, 4 is again, and 5 and 6 are not: invisible events between visible ones and at the tail.
    commit(&mut k, "op:1", "bridge");
    restricted.set(true);
    commit(&mut k, "op:2", "quay");
    commit(&mut k, "op:3", "gate");
    restricted.set(false);
    commit(&mut k, "op:4", "tower");
    restricted.set(true);
    commit(&mut k, "op:5", "wall");
    commit(&mut k, "op:6", "door");
    restricted.set(false);
    k.step(1, 100).unwrap();

    assert_eq!(k.beliefs["agent:a"].get("bridge", "open"), &Value::Bool(true));
    assert_eq!(k.beliefs["agent:a"].get("tower", "open"), &Value::Bool(true), "the visible event after invisible ones was perceived");
    for hidden in ["quay", "gate", "wall", "door"] {
        assert_eq!(k.beliefs["agent:a"].get(hidden, "open"), &Value::Unknown, "{hidden} is not the observer's to read");
    }
    assert_eq!(cursor(&k), Some(6), "the cursor is the page's next cursor, past what the observer may not read");
    assert_eq!(k.resync_count, 0, "invisible events are not taken for a gap");
    assert!(k.filter_events(None, Some(animus::vocabulary::event::PROVIDER_RESYNCHRONIZED)).is_empty());

    // The next poll asks after it: a new public event is perceived once, and nothing older is read again.
    commit(&mut k, "op:7", "bell");
    k.step(2, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("bell", "open"), &Value::Bool(true));
    assert_eq!(cursor(&k), Some(7));
    assert_eq!(k.resync_count, 0);
    assert_eq!(k.beliefs["agent:a"].episodes.iter().filter(|e| e.subject == "bridge").count(), 1, "perceived once");
}


/// The kernel's decision journal is kept with bounded retention (spec 19) and read through the contract (NEXUS
/// §8, §10, §20), which answers `HISTORY_GAP` when a cursor is behind what retention keeps and `STALE_CURSOR` when
/// it is beyond the head. Once the bound is reached the journal's cursor still counts every event recorded: the
/// frontier goes on, the same entry keeps its id and its sequence, a reader at the frontier receives what was
/// recorded since, and a cursor into what was dropped, or past the head, is refused rather than answered with other
/// entries under those numbers.
#[test]
fn the_decision_journal_keeps_a_monotone_cursor_when_it_is_full() {
    let mut k = running_kernel("journal");
    k.max_event_log = 8;
    let read = |k: &AnimusKernel, after: Cursor, limit: usize| {
        Provider::read_events(k, nexus::journal::DECISION, after, None, &nexus::EventFilter::any(), &Observer::unrestricted("reader"), limit)
            .map(|p| (p.events.iter().map(|e| (e.sequence, e.event_id.clone(), e.correlation_id.clone().unwrap_or_default())).collect::<Vec<_>>(), p.next_cursor))
    };
    for i in 0..8 {
        k.record_event("agent:a", "goal.selected", &format!("g{i}"), "UTILITY");
    }
    let f1 = Provider::get_frontier(&k, "animus").unwrap().cursor;
    assert_eq!(f1, 8);
    let (before, next) = read(&k, 5, 100).unwrap();
    assert_eq!(next, 8);
    assert_eq!(before, [(6, "animus:ev:6".to_string(), "g5".to_string()), (7, "animus:ev:7".to_string(), "g6".to_string()), (8, "animus:ev:8".to_string(), "g7".to_string())]);

    // Three more: the first three fall off the bound.
    for i in 8..11 {
        k.record_event("agent:c", "plan.generated", &format!("p{i}"), "GOAP");
    }
    assert_eq!(k.event_log.len(), 8, "the bound holds");
    let f2 = Provider::get_frontier(&k, "animus").unwrap().cursor;
    assert_eq!(f2, 11, "the frontier counts every event recorded, past what the bound keeps");
    assert_eq!(Advance::advance_to(&mut k, 9, 100).unwrap().cursor, f2, "and so does the frontier an advance returns");
    assert_eq!(read(&k, f1, 100).unwrap(), ([9, 10, 11].map(|n| (n as u64, format!("animus:ev:{n}"), format!("p{}", n - 1))).into(), 11), "a reader at the old frontier receives the new events");
    assert_eq!(read(&k, 5, 100).unwrap().0[..3], before[..], "the same entries keep their ids and sequences");
    let (page, next) = read(&k, f1, 2).unwrap();
    assert_eq!((page.len(), next), (2, 10), "the limit is honoured and the cursor moves past it");
    assert_eq!(read(&k, 3, 100).unwrap().0[0].0, 4, "the oldest kept entry is read from its own cursor");
    // NEXUS §10, §20 / BA-CAR-002 NX-R01.T1: a cursor behind what retention keeps is a history gap (HISTORY_GAP),
    // distinct from a cursor beyond the head (STALE_CURSOR).
    assert_eq!(read(&k, 2, 100).unwrap_err().code, ErrorCode::HistoryGap, "a cursor into what the bound dropped is a retention HistoryGap, not answered with other entries");
    assert_eq!(read(&k, f2 + 1, 100).unwrap_err().code, ErrorCode::StaleCursor, "and one past the head, as before");
}


/// A page larger than the observation queue is perceived over the next collections, in order, and nothing the world
/// committed is dropped (spec 13: deferred work is carried forward). Under the session the first B4 page of a large
/// world was its whole setup journal, and the bounded queue's refusal lost the tail of it.
#[test]
fn a_page_larger_than_the_observation_queue_is_carried_forward_and_nothing_is_dropped() {
    use animus::types::AgentRecord;
    use animus::{PerceptionRecipients, PerceptionRule, PerceptionSource};
    let mut k = AnimusKernel::new(KernelConfig::new("page", 1));
    k.create_agent(AgentRecord::new("agent:a", "watcher")).unwrap();
    k.perception_rules.push(PerceptionRule {
        id: "perception:probe".into(),
        event_type: "probe:seen".into(),
        subject: PerceptionSource::Payload("who".into()),
        predicate: PerceptionSource::Literal(Value::from("seen")),
        value: PerceptionSource::Literal(Value::Bool(true)),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Payload("witnesses".into()),
        expires_after: None,
        evidence_fields: vec![],
        repeat: Default::default(),
    });
    k.start().unwrap();
    let events: Vec<Event> = (1..=3000)
        .map(|n| Event {
            event_id: format!("edict:ev:{n}"),
            source: "edict:world".into(),
            sequence: n,
            tick: 1,
            event_type: "probe:seen".into(),
            actor_id: None,
            subject_ids: vec![format!("s{n}")],
            payload: Value::map([("who", format!("s{n}").into()), ("witnesses", Value::List(vec![Value::from("agent:a")]))]),
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        })
        .collect();
    DecisionCollector::observe_events(&mut k, &events.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
    assert_eq!(k.backpressure_rejections, 0, "nothing was refused");
    assert!(k.deferred_events() > 0, "more than the queue holds: {} carried", k.deferred_events());
    let state = Provider::query_at(&k, None, &Value::map([("kind", "state".into())]), &Observer::unrestricted("animus")).unwrap().items[0].clone();
    assert_eq!(state.get("provider_cursors").and_then(|c| c.get("nexus")).and_then(Value::as_int), Some(3000), "the cursor is past them all: the composition will not send them again");
    let world = TinyWorld::new();
    let observer = Observer::unrestricted("animus");
    let mut collections = 0;
    while k.deferred_events() > 0 {
        collections += 1;
        assert!(collections < 20, "carried forward over a few collections, not forever");
        let _ = DecisionCollector::collect_decisions(&mut k, &format!("tx:{collections}"), 1 + collections as Tick, &world, &observer, 10_000).unwrap();
        DecisionCollector::commit_decisions(&mut k, &format!("tx:{collections}")).unwrap();
    }
    assert_eq!(k.backpressure_rejections, 0, "still nothing refused");
    assert_eq!(k.beliefs["agent:a"].get("s3000", "seen").clone(), Value::Bool(true), "the last event of the page was perceived, not dropped");
}

#[test]
fn committed_world_events_address_the_bound_actor_after_restore() {
    use animus::{AgentRecord, PerceptionRecipients, PerceptionRule, PerceptionSource};

    let mut kernel = running_kernel("bindings");
    for (actor, entity) in [("agent:listener", "listener"), ("agent:bystander", "bystander")] {
        let mut record = AgentRecord::new(actor, "default");
        record.world_entity = Some(nexus::RecordRef::new("tiny:world", "person", entity).unwrap());
        kernel.create_agent(record).unwrap();
    }
    let checkpoint = Checkpoint::export_checkpoint(&kernel).unwrap();
    let mut restored = running_kernel("bindings");
    Checkpoint::restore_checkpoint(&mut restored, &checkpoint).unwrap();
    for (field, predicate) in [("agents.recipient", "heard"), ("agents.actor", "spoke")] {
        restored.perception_rules.push(PerceptionRule {
            id: format!("example:{predicate}"),
            event_type: "example:message.".into(),
            subject: PerceptionSource::EventSubject,
            predicate: PerceptionSource::Literal(predicate.into()),
            value: PerceptionSource::Payload("message".into()),
            confidence: 1000,
            confidence_from: None,
            recipients: PerceptionRecipients::Payload(field.into()),
            expires_after: None,
            evidence_fields: Vec::new(),
            repeat: Default::default(),
        });
    }

    let mut world = TinyWorld::new();
    world.submit(&Intent {
        operation_id: "example:send".into(),
        issuer_id: "tiny:world".into(),
        actor_ref: Some("person:bystander".into()),
        action_type: "example:message".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([("recipient", "person:listener".into()), ("message", "news".into())]),
    }).unwrap();
    world.events[0].subject_ids.push("person:listener".into());
    let page = world.read_events(nexus::journal::WORLD, 0, None, &nexus::EventFilter::any(), &Observer::unrestricted("example:observer"), 10).unwrap();
    DecisionCollector::observe_events(&mut restored, &page.events).unwrap();
    restored.step(1, 100).unwrap();

    assert_eq!(restored.beliefs["agent:listener"].get("person:listener", "heard"), &"news".into());
    assert_eq!(restored.beliefs["agent:bystander"].get("person:listener", "spoke"), &"news".into());
    assert_eq!(restored.beliefs["agent:bystander"].get("person:listener", "heard"), &Value::Unknown);
    assert!(world.events[0].payload.get("agents").is_none());

    // Learning the local actor's identity must not grant access to a restricted event. It is a new committed
    // event (sequence 2), not the one already delivered: each is applied once per scope (NEXUS §10).
    world.events[0].sequence = 2;
    world.events[0].visibility = "restricted".into();
    world.events[0].payload = Value::map([("recipient", "person:listener".into()), ("message", "private".into())]);
    DecisionCollector::observe_events(&mut restored, &world.events.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
    restored.step(2, 100).unwrap();
    assert_eq!(restored.beliefs["agent:listener"].get("person:listener", "heard"), &"news".into());
}

#[test]
fn a_kernel_takes_any_nexus_provider_as_its_world_and_declares_family_scopes() {
    let desc = running_kernel("k1").describe();
    for s in [family::MOTIVATION, family::PLANS, family::ACTIVITIES, family::WORKING_MEMORY] {
        assert!(desc.authority_scopes.contains(&s.to_string()), "{s} missing from {:?}", desc.authority_scopes);
    }
    assert!(desc.authority_scopes.iter().all(|s| !s.starts_with("animus:")), "instance-prefixed scopes hide overlaps");

    let mut world = TinyWorld::new();
    world.facts.push(nexus::Fact::new("market:1", "open", true.into(), 0, "r0", "tiny:world"));
    let mut k = running_kernel("k2");
    k.register_nexus_provider(Box::new(world), Observer::unrestricted("animus")).unwrap();

    // The kernel reads the world through its own trait, and so through the shared query shapes.
    let snap = k.provider_mut("tiny:world").unwrap().snapshot().unwrap();
    assert_eq!(snap.facts.len(), 1);
    assert_eq!(snap.facts[0].subject, "market:1");
    assert_eq!(snap.watermark, 0);
    let events = k.provider_mut("tiny:world").unwrap().poll_events(0, 10).unwrap();
    assert!(events.is_empty());

    // And submits through it.
    let r = k.provider_mut("tiny:world").unwrap().submit("op:1", "core:emit", &Value::map([("event_type", "example:x".into())])).unwrap();
    assert_eq!(r.status, Status::Queued);
    let events = k.provider_mut("tiny:world").unwrap().poll_events(0, 10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "core:emit.");
    assert_eq!(events[0].visibility, PUBLIC_POLICY, "a public NEXUS event reaches every agent");
}

#[test]
fn submit_creates_an_agent_or_takes_an_actors_intent_and_refuses_the_rest() {
    let mut k = running_kernel("k3");
    let ping = Intent { operation_id: "op:ping".into(), issuer_id: "host".into(), actor_ref: None, action_type: "animus:ping".into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::map([("k", 1.into())]) };
    let r = Provider::submit(&mut k, &ping).unwrap();
    assert_eq!(r.status, Status::Rejected);
    assert_eq!(r.code, Some(ErrorCode::Unsupported), "nothing is accepted and then dropped");

    let create = Intent { operation_id: "op:create".into(), issuer_id: "host".into(), actor_ref: None, action_type: "agent.create".into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::map([("agent_id", "agent:new".into()), ("archetype", "trader".into())]) };
    let r = Provider::submit(&mut k, &create).unwrap();
    assert_eq!(r.status, Status::Completed, "{r:?}");
    assert!(k.agents.contains_key("agent:new"), "the receipt says what happened");
    assert_eq!(Provider::status(&k, "op:create").unwrap().status, Status::Completed);
    // The same operation again is the same receipt.
    assert_eq!(Provider::submit(&mut k, &create).unwrap(), r);
}

#[test]
fn advance_and_checkpoint_round_trip_and_the_kernel_sits_in_a_composition() {
    let mut k = running_kernel("k4");
    let f = Advance::advance_to(&mut k, 3, 100).unwrap();
    assert_eq!(f.tick, 3);
    let h = Checkpoint::state_hash(&k);
    let cp = Checkpoint::export_checkpoint(&k).unwrap();
    Advance::advance_to(&mut k, 5, 100).unwrap();
    Checkpoint::restore_checkpoint(&mut k, &cp).unwrap();
    assert_eq!(Checkpoint::state_hash(&k), h);

    // A kernel with no world of its own is driven by the composition: it decides at B2, the world commits at
    // B3, it observes at B4, and the provisional cycle commits only after the world's tick succeeds.
    let mut world = TinyWorld::new();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:k4".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:animus", &slots, &[&world]).unwrap();
    comp.register_decision_controller("agent:x", "animus:k4").unwrap();
    let obs = Observer::unrestricted("coord");
    let rep = comp.step_tick(&mut world, Some(&mut k), None, &obs, 4, 100).unwrap();
    assert_eq!(rep.tick, 4);
    assert_eq!(k.tick(), 4);
    // A failed world tick aborts the provisional decision state and leaves the kernel where it was.
    // The kernel keeps its own provisional record now (D1 (a)): committing a transaction that was never prepared is refused.
    assert_eq!(DecisionCollector::commit_decisions(&mut k, "none").unwrap_err().code, ErrorCode::UnknownReference);
}

// ---------------------------------------------------------------- one event type (AGENTS.md rule 2)

/// ANIMUS has no world-event type of its own: the kernel reads its world through `nexus::Event`, and the
/// adapter hands the provider's page through unchanged. No second reading of the visibility, no key injected.
#[test]
fn nexus_world_passes_events_through_unchanged() {
    let original = Event {
        event_id: "tiny:ev:7".into(),
        source: "tiny:world".into(),
        sequence: 7,
        tick: 3,
        event_type: "example:dealing".into(),
        actor_id: Some("person:a".into()),
        subject_ids: vec!["person:a".into(), "person:b".into()],
        payload: Value::map([("witnesses", Value::List(vec!["person:c".into()])), ("amount", 3.into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: WITNESSED.into(),
        schema_version: 1,
    };
    let mut world = TinyWorld::new();
    world.events.push(original.clone());
    let mut k = running_kernel("passthrough");
    k.register_nexus_provider(Box::new(world), Observer::unrestricted("animus")).unwrap();
    let events = k.provider_mut("tiny:world").unwrap().poll_events(0, 10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0], original, "the provider's event, as it was");
    assert_eq!(events[0].event_id, "tiny:ev:7");
    assert_eq!(events[0].subject_ids, vec!["person:a", "person:b"]);
    assert_eq!(events[0].actor_id.as_deref(), Some("person:a"));
    assert_eq!(events[0].visibility, WITNESSED);
    assert_eq!(events[0].witnesses(), vec!["person:c"]);
    assert!(events[0].payload.get("subjects").is_none(), "no `subjects` key is injected: the parties are the event's own subject_ids");
}

/// V-005 through the contract: which agents a committed event may reach is NEXUS's one rule (`event_readable`),
/// applied to each agent by its id or by its world entity. A witnessed event reaches the agents it lists under
/// `witnesses` and nobody else: not a third agent, nor a party to the event that was not a witness. A public
/// event reaches everyone.
#[test]
fn a_witnessed_event_reaches_only_its_witnesses_through_the_contract() {
    use animus::{AgentRecord, PerceptionRecipients, PerceptionRule, PerceptionSource};

    let mut kernel = running_kernel("witnessed");
    for (actor, entity) in [("agent:x", "x"), ("agent:y", "y"), ("agent:z", "z")] {
        let mut record = AgentRecord::new(actor, "default");
        record.world_entity = Some(nexus::RecordRef::new("tiny:world", "party", entity).unwrap());
        kernel.create_agent(record).unwrap();
    }
    kernel.perception_rules.push(PerceptionRule {
        id: "example:note".into(),
        event_type: "example:note".into(),
        subject: PerceptionSource::EventSubject,
        predicate: PerceptionSource::Payload("kind".into()),
        value: PerceptionSource::Payload("note".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: Vec::new(),
        repeat: Default::default(),
    });
    // The witnesses name the agents as the world knows them: their entities `party:x`, `party:y`.
    let note = |sequence: u64, visibility: &str, witnesses: &[&str], kind: &str, text: &str| Event {
        event_id: format!("tiny:ev:{sequence}"),
        source: "tiny:world".into(),
        sequence,
        tick: 0,
        event_type: "example:note".into(),
        actor_id: None,
        subject_ids: vec!["party:x".into()],
        payload: Value::map([
            ("kind", kind.into()),
            ("note", text.into()),
            ("witnesses", Value::List(witnesses.iter().map(|w| Value::from(format!("party:{w}"))).collect())),
        ]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: visibility.into(),
        schema_version: 1,
    };
    let events = vec![
        note(1, WITNESSED, &["x", "y"], "seen", "between them"),
        note(2, WITNESSED, &["y"], "private", "y alone saw"),
        note(3, PUBLIC_POLICY, &[], "public", "out loud"),
    ];
    DecisionCollector::observe_events(&mut kernel, &events.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();
    kernel.step(1, 100).unwrap();

    let heard = |agent: &str, kind: &str| kernel.beliefs[agent].get("party:x", kind).clone();
    assert_eq!(heard("agent:x", "seen"), "between them".into(), "x is a witness");
    assert_eq!(heard("agent:y", "seen"), "between them".into(), "y is a witness");
    assert_eq!(heard("agent:z", "seen"), Value::Unknown, "z was not there");
    assert_eq!(heard("agent:y", "private"), "y alone saw".into());
    assert_eq!(heard("agent:x", "private"), Value::Unknown, "a party to the event that was not a witness does not learn of it (V-005)");
    assert_eq!(heard("agent:z", "private"), Value::Unknown);
    for agent in ["agent:x", "agent:y", "agent:z"] {
        assert_eq!(heard(agent, "public"), "out loud".into(), "a public event reaches {agent}");
    }
}

/// The reference world publishes a change not everyone may see as a `witnessed` NEXUS event: the recipients it
/// was given are the event's `witnesses`, and the event's id and source are the world's own.
#[test]
fn reference_world_restricted_events_are_witnessed_nexus_events() {
    let mut world = ReferenceGraphWorld::new("world");
    world.add_route("settlement", "market", 2, true);
    world.set_route_open("settlement", "market", false, Some(BTreeSet::from(["agent:1".to_string(), "agent:2".to_string()])));
    let events = world.poll_events(0, 10).unwrap();
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert_eq!(e.visibility, WITNESSED);
    assert_eq!(e.witnesses(), vec!["agent:1", "agent:2"], "the recipients it was given, sorted");
    assert_eq!(e.event_id, "world:event:1");
    assert_eq!(e.source, "world");
    assert_eq!(e.sequence, 1);
    assert_eq!(e.subject_ids, vec!["route:settlement>market"]);
    assert_eq!(e.payload.get("from"), Some(&Value::from("settlement")));
    assert_eq!(e.payload.get("to"), Some(&Value::from("market")));
    assert_eq!(e.payload.get("open"), Some(&Value::from(false)));
    // And what everyone may see is public, and names no witnesses.
    world.set_route_open("settlement", "market", true, None);
    let e = &world.poll_events(1, 10).unwrap()[0];
    assert_eq!(e.visibility, PUBLIC_POLICY);
    assert!(e.witnesses().is_empty());
}
// ---------------------------------------------------------------- committed events, once per scope (NEXUS §10)

/// NEXUS §10: each committed event is applied once per consumer scope. A kernel with no world of its own reads the
/// world's journal at B2 through its own cursor (the phase view carries the journal up to the phase) and the
/// composition hands it the journal page again at B4. Only what lies after the kernel's cursor is new at B4: the
/// events B2 already carried are not perceived twice, and the kernel's cursor ends where the composition's is.
#[test]
fn committed_events_reach_the_kernel_once_per_scope_through_the_composition() {
    use animus::{AgentRecord, PerceptionRecipients, PerceptionRule, PerceptionSource};

    let mut kernel = running_kernel("once");
    let mut record = AgentRecord::new("agent:reader", "default");
    record.world_entity = Some(nexus::RecordRef::new("tiny:world", "person", "reader").unwrap());
    kernel.create_agent(record).unwrap();
    // The agent remembers every event it may see: one episode per event.
    kernel.perception_rules.push(PerceptionRule {
        id: "example:news".into(),
        event_type: "*".into(),
        subject: PerceptionSource::EventSubject,
        predicate: PerceptionSource::Literal("news".into()),
        value: PerceptionSource::Payload("note".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: Vec::new(),
        repeat: Default::default(),
    });
    let news = |op: &str, note: &str| Intent {
        operation_id: op.into(),
        issuer_id: "tiny:world".into(),
        actor_ref: Some("person:reader".into()),
        action_type: "example:news".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([("note", note.into())]),
    };
    // One event is committed before the tick, so the view at B2 already returns it; the world commits a second
    // inside its advance at B3, so the page at B4 holds both.
    let mut world = TinyWorld::new();
    world.submit(&news("example:news:1", "first")).unwrap();
    world.commits_on_advance = Some(news("example:news:2", "second"));
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:once".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:once", &slots, &[&world]).unwrap();
    let obs = Observer::unrestricted("coord");
    let rep = comp.step_tick(&mut world, Some(&mut kernel), None, &obs, 1, 100).unwrap();
    assert_eq!(rep.world_events.iter().map(|e| e.sequence).collect::<Vec<_>>(), vec![1, 2], "the composition's page at B4 carries the whole journal, as before");

    // What B4 perceived waits in the queue for the kernel's next cycle (spec 5.3, steps 3 and 4).
    kernel.step(2, 100).unwrap();
    let episodes: Vec<&str> = kernel.beliefs["agent:reader"].episodes.iter().map(|o| o.value.as_str().expect("text")).collect();
    assert_eq!(episodes, vec!["first", "second"], "each committed event is perceived once: the first at B2, the second at B4");

    // The kernel's cursor for the composition's world is where the composition's own is (its checkpoint, and the
    // frontier the tick report published), and nothing is left unread.
    let cursor = |k: &AnimusKernel| k.export_snapshot().get("body").and_then(|b| b.get("state")).and_then(|s| s.get("provider_cursors")).and_then(|c| c.get("nexus")).and_then(Value::as_int).expect("the kernel keeps a cursor for the composition's world");
    let at = cursor(&kernel);
    assert_eq!(Some(at), comp.checkpoint().get("payload").and_then(|p| p.get("world_cursor")).and_then(Value::as_int), "the kernel's cursor is the composition's");
    assert_eq!(Some(at), rep.world_frontier.as_ref().map(|f| f.cursor as i64), "and the frontier the tick report published");
    assert!(world.read_events(nexus::journal::WORLD, at as u64, None, &nexus::EventFilter::any(), &obs, 10).unwrap().events.is_empty(), "the next read after the kernel's cursor is empty");
}
// ---------------------------------------------------------------- narrative requests (NEXUS §14, AUTH-003, AUTH-004)

/// A narrative with one request for the world, naming an actor the world knows.
struct TinyNarrative {
    requests: Vec<Value>,
    inputs: Vec<(String, String, Value)>,
}

impl NarrativeRunner for TinyNarrative {
    fn run_epoch(&mut self, _world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Value> {
        Ok(Value::Null)
    }
    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }
    fn submit_narrative_input(&mut self, operation_id: &str, input_type: &str, payload: Value) -> Result<Receipt> {
        self.inputs.push((operation_id.into(), input_type.into(), payload));
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

fn deliver_request() -> Vec<Value> {
    vec![Value::map([
        ("request_id", "req:deliver".into()),
        ("target_adapter", "world".into()),
        ("graph_id", "graph:1".into()),
        ("actor_id", "person:a".into()),
        ("action_type", "example:deliver".into()),
        ("parameters", Value::map([("note", "news".into())])),
    ])]
}

fn routing(report: &nexus::TickReport, request_id: &str) -> Value {
    report.routed_requests.iter().find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id)).map(|r| r.get("outcome").cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null)
}

/// NEXUS §14 end to end: a narrative request naming one of the kernel's actors is a motivation request. At B6
/// the composition asks the kernel; the kernel puts it to the actor's decision point, the host's callback, and
/// the world receives it as an intent only because the callback accepted. When the callback declines, the world
/// is sent nothing and the narrative is told its request failed, as a `core:record_task_result`.
#[test]
fn a_narrative_request_naming_an_actor_reaches_the_world_only_when_the_actors_point_accepts() {
    use animus::vocabulary::event;
    use animus::{AgentRecord, DecisionAnswer, DecisionRequest};

    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:narrative".into()), narrative: Some("narrative:1".into()), ..Slots::default() };
    let obs = Observer::unrestricted("coord");
    // A kernel holding one actor the world knows as `person:a`, whose choices go to `answer`.
    fn kernel_with(answer: impl animus::DecisionPoint + 'static) -> AnimusKernel {
        let mut kernel = running_kernel("narrative");
        let mut record = AgentRecord::new("agent:a", "default");
        record.world_entity = Some(nexus::RecordRef::new("tiny:world", "person", "a").unwrap());
        kernel.create_agent(record).unwrap();
        kernel.set_decision_point(answer);
        kernel
    }
    let accepting = |req: &DecisionRequest| match req {
        DecisionRequest::Narrative { .. } => DecisionAnswer::Choose(0),
        _ => DecisionAnswer::Choose(0),
    };
    let declining = |req: &DecisionRequest| match req {
        DecisionRequest::Narrative { .. } => DecisionAnswer::Decline,
        _ => DecisionAnswer::Choose(0),
    };

    // Accepted: the request becomes an intent the world receives, under the actor's reference.
    let mut kernel = kernel_with(accepting);
    let mut world = TinyWorld::new();
    let mut comp = Composition::new("sess:narrative", &slots, &[&world]).unwrap();
    let mut narrative = TinyNarrative { requests: deliver_request(), inputs: Vec::new() };
    let rep = comp.step_tick(&mut world, Some(&mut kernel), Some(&mut narrative), &obs, 1, 100).unwrap();
    assert_eq!(world.submitted, vec!["example:deliver".to_string()], "the world receives the request as an intent because the actor's point accepted");
    let deliver = &world.intents[0];
    assert_eq!((deliver.actor_ref.as_deref(), deliver.issuer_id.as_str()), (Some("person:a"), "sess:narrative:narrative"));
    assert_eq!(routing(&rep, "req:deliver"), "queued".into());
    // It is told the request was sent (OMEN 16.2: `dispatched`) and not how it ended: the final receipt comes at a later B4.
    let told: Vec<(&str, &str)> = narrative.inputs.iter().map(|(op, ty, _)| (op.as_str(), ty.as_str())).collect();
    assert_eq!(told, vec![("sess:narrative:request:req:deliver:dispatched", nexus::contract::INPUT_RECORD_REQUEST_DISPATCHED)]);
    let logged = kernel.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST));
    assert_eq!(logged.iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str())).collect::<Vec<_>>(), vec![("req:deliver", "accepted")]);

    // Declined: the world is sent nothing, and the narrative is told its request failed, and why.
    let mut kernel = kernel_with(declining);
    let mut world = TinyWorld::new();
    let mut comp = Composition::new("sess:narrative", &slots, &[&world]).unwrap();
    let mut narrative = TinyNarrative { requests: deliver_request(), inputs: Vec::new() };
    let rep = comp.step_tick(&mut world, Some(&mut kernel), Some(&mut narrative), &obs, 1, 100).unwrap();
    assert!(world.submitted.is_empty(), "a declined request never reaches the world");
    assert_eq!(routing(&rep, "req:deliver"), "refused:DECLINED".into());
    let told = narrative.inputs.iter().find(|(op, _, _)| op == "sess:narrative:request:req:deliver:result").expect("the narrative is told the outcome");
    assert_eq!(told.1, "core:record_task_result");
    assert_eq!(told.2.get("status").and_then(Value::as_str), Some("failed"));
    assert_eq!(told.2.get("result").and_then(|r| r.get("code")).and_then(Value::as_str), Some("DECLINED"));
    let logged = kernel.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST));
    assert_eq!(logged.iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str())).collect::<Vec<_>>(), vec![("req:deliver", "declined")]);

    // With no point to ask, nobody takes the request up: the kernel refuses it, and the narrative is told that too.
    let mut kernel = running_kernel("narrative");
    let mut record = AgentRecord::new("agent:a", "default");
    record.world_entity = Some(nexus::RecordRef::new("tiny:world", "person", "a").unwrap());
    kernel.create_agent(record).unwrap();
    let mut world = TinyWorld::new();
    let mut comp = Composition::new("sess:narrative", &slots, &[&world]).unwrap();
    let mut narrative = TinyNarrative { requests: deliver_request(), inputs: Vec::new() };
    let rep = comp.step_tick(&mut world, Some(&mut kernel), Some(&mut narrative), &obs, 1, 100).unwrap();
    assert!(world.submitted.is_empty());
    assert_eq!(routing(&rep, "req:deliver"), "refused:NO_DECISION_HANDLER".into());
    let told = narrative.inputs.iter().find(|(op, _, _)| op == "sess:narrative:request:req:deliver:result").expect("the narrative is told the outcome");
    assert_eq!(told.2.get("result").and_then(|r| r.get("code")).and_then(Value::as_str), Some("NO_DECISION_HANDLER"));
    assert_eq!(kernel.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST))[0].reason_code, "refused");
}

/// BA-CAR-002 NX-R01.T1 ("All advertised providers pass applicable journal, request, submission, status, cancellation,
/// checkpoint and observer conformance"); NEXUS §6, §8, §9, §10, §11, §18, §20, I-06, I-08, I-16, I-17, I-22.
/// Exercises every reusable check in `nexus::conformance` against `AnimusKernel`: submission, stale cursor, non-vacuous
/// filtered cursor, scope/through, observer-scoped `query_at` across all query kinds (`agents`, `activities`, `state`)
/// for outsider, peer-agent, and policy-granted observers, withdrawal (`WITHDRAW_REASON`), terminal receipt immutability
/// under `cancel`, `HistoryGap` on journal retention gaps, and checkpoint export/restore/tamper rejection.
#[test]
fn nx_r01_t1_provider_passes_full_nexus_conformance_including_observer_cancel_checkpoint_and_history_gap() {
    use animus::agency::ActivityInstance;
    use animus::beliefs::Observation;
    use animus::motivation::AgentActionDef;
    use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
    use nexus::conformance::{
        check_checkpoint_contract, check_checkpoint_restore_after, check_filtered_cursor, check_observer_query,
        check_scope_and_through, check_stale_cursor, check_submission_contract, check_withdrawal,
    };

    let mut k = running_kernel("conf");
    k.create_agent(AgentRecord::new("agent:alice", "scout")).unwrap();
    k.create_agent(AgentRecord::new("agent:bob", "merchant")).unwrap();
    k.actions.push(AgentActionDef {
        id: "action:work".into(),
        preconditions: Default::default(),
        predicted_effects: Default::default(),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    });
    k.beliefs.get_mut("agent:alice").unwrap().observe(Observation {
        recipient: "agent:alice".into(),
        subject: "secret".into(),
        predicate: "code".into(),
        value: "alice_secret_code".into(),
        tick: 0,
        source: "private".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    });
    k.beliefs.get_mut("agent:bob").unwrap().observe(Observation {
        recipient: "agent:bob".into(),
        subject: "vault".into(),
        predicate: "pin".into(),
        value: "bob_secret_vault".into(),
        tick: 0,
        source: "private".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    });
    k.start_activity(ActivityInstance::new("activity.alice_secret", "def:watch", "agent:alice", 3, 0)).unwrap();
    k.start_activity(ActivityInstance::new("activity.bob_secret", "def:trade", "agent:bob", 4, 0)).unwrap();
    k.record_event("agent:alice", animus::vocabulary::event::GOAL_SELECTED, "goal:alice", "UTILITY");
    k.record_event("agent:bob", animus::vocabulary::event::GOAL_SELECTED, "goal:bob", "UTILITY");

    let privileged = Observer::unrestricted("inspector");
    let outsider = Observer::scoped("outsider", &[]);
    let alice_obs = Observer::scoped("agent:alice", &[]);
    let alice_policy = Observer::scoped("watcher", &["belief:agent:alice"]);

    // 1. Observer-scoped query_at conformance across every query kind (outsider and peer isolation).
    for (query, marker) in [
        (Value::map([("kind", "agents".into())]), "agent:bob"),
        (Value::map([("kind", "activities".into())]), "activity.bob_secret"),
        (Value::map([("kind", "state".into())]), "bob_secret_vault"),
    ] {
        check_observer_query(&k, nexus::journal::DECISION, &query, &outsider, &privileged, marker).unwrap();
        check_observer_query(&k, nexus::journal::DECISION, &query, &alice_obs, &privileged, marker).unwrap();
        check_observer_query(&k, nexus::journal::DECISION, &query, &alice_policy, &privileged, marker).unwrap();
    }
    // Verify Alice and a policy-granted watcher still see Alice's own data while Bob's stays hidden.
    for obs in [&alice_obs, &alice_policy] {
        let agents_json = nexus::json::encode(&Value::List(Provider::query_at(&k, None, &Value::map([("kind", "agents".into())]), obs).unwrap().items));
        assert!(agents_json.contains("agent:alice") && !agents_json.contains("agent:bob"), "{agents_json}");
        let acts_json = nexus::json::encode(&Value::List(Provider::query_at(&k, None, &Value::map([("kind", "activities".into())]), obs).unwrap().items));
        assert!(acts_json.contains("activity.alice_secret") && !acts_json.contains("activity.bob_secret"), "{acts_json}");
        let state_json = nexus::json::encode(&Value::List(Provider::query_at(&k, None, &Value::map([("kind", "state".into())]), obs).unwrap().items));
        assert!(state_json.contains("alice_secret_code") && !state_json.contains("bob_secret_vault"), "{state_json}");
    }
    // Outsider gets NotAuthorised for full state query and empty projections for agents/activities.
    assert_eq!(Provider::query_at(&k, None, &Value::map([("kind", "state".into())]), &outsider).unwrap_err().code, ErrorCode::NotAuthorised);
    assert!(Provider::query_at(&k, None, &Value::map([("kind", "agents".into())]), &outsider).unwrap().items.is_empty());
    assert!(Provider::query_at(&k, None, &Value::map([("kind", "activities".into())]), &outsider).unwrap().items.is_empty());

    // 2. Submission, status, stale cursor, non-vacuous filtered cursor, and scope/through conformance.
    let create_intent = Intent {
        operation_id: "op:create:carol".into(),
        issuer_id: "host:test".into(),
        actor_ref: None,
        action_type: animus::vocabulary::message::AGENT_CREATE.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([("agent_id", "agent:carol".into()), ("archetype", "scout".into())]),
    };
    check_submission_contract(&mut k, nexus::journal::DECISION, &create_intent).unwrap();
    check_stale_cursor(&k, nexus::journal::DECISION).unwrap();
    // Non-vacuous filtered cursor: privileged sees alice's scoped decision event; outsider does not, cursor advances.
    let priv_events = Provider::read_events(&k, nexus::journal::DECISION, 0, None, &nexus::EventFilter::any(), &privileged, 100).unwrap();
    assert!(priv_events.events.iter().any(|e| e.visibility == "belief:agent:alice"), "fixture must have restricted agent events");
    check_filtered_cursor(&k, nexus::journal::DECISION, "belief:agent:alice").unwrap();
    check_scope_and_through(&k, nexus::journal::DECISION).unwrap();

    // 3. Cancellation and withdrawal conformance (`WITHDRAW_REASON` + terminal receipt immutability).
    let queued_work = Intent {
        operation_id: "op:work:withdraw".into(),
        issuer_id: "host:test".into(),
        actor_ref: Some("agent:alice".into()),
        action_type: "action:work".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: Some(1),
        parameters: Value::map([("site", "mill".into())]),
    };
    check_withdrawal(&mut k, &queued_work).unwrap();

    // Ordinary cancel transitions a queued operation to Cancelled and refuses a second cancel without overwriting.
    let queued_cancel = Intent { operation_id: "op:work:cancel".into(), ..queued_work.clone() };
    assert_eq!(Provider::submit(&mut k, &queued_cancel).unwrap().status, Status::Accepted);
    let cancelled = Provider::cancel(&mut k, "op:work:cancel", "operator stopped").unwrap();
    assert_eq!((cancelled.status, cancelled.message.as_str()), (Status::Cancelled, "operator stopped"));
    assert_eq!(Provider::status(&k, "op:work:cancel").unwrap().status, Status::Cancelled);
    let h_after_cancel = Checkpoint::state_hash(&k);
    assert_eq!(Provider::cancel(&mut k, "op:work:cancel", "overwrite").unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(Provider::cancel(&mut k, "op:work:cancel", nexus::contract::WITHDRAW_REASON).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(Provider::status(&k, "op:work:cancel").unwrap().message, "operator stopped");
    assert_eq!(Checkpoint::state_hash(&k), h_after_cancel);

    // Terminal receipts (Completed agent.create, Rejected unsupported, Committed intent) are never overwritten.
    assert_eq!(Provider::cancel(&mut k, "op:create:carol", "too late").unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(Provider::cancel(&mut k, "op:create:carol", nexus::contract::WITHDRAW_REASON).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(Provider::status(&k, "op:create:carol").unwrap().status, Status::Completed);

    let unsupported = Intent { operation_id: "op:bad".into(), action_type: "animus:unknown".into(), ..create_intent.clone() };
    assert_eq!(Provider::submit(&mut k, &unsupported).unwrap().status, Status::Rejected);
    assert_eq!(Provider::cancel(&mut k, "op:bad", "too late").unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(Provider::status(&k, "op:bad").unwrap().status, Status::Rejected);

    let committed_op = Intent { operation_id: "op:work:done".into(), ..queued_work.clone() };
    assert_eq!(Provider::submit(&mut k, &committed_op).unwrap().status, Status::Accepted);
    k.apply_outcome(ActionOutcome {
        intent_id: "op:work:done".into(),
        outcome_id: "out:work:done".into(),
        status: IntentStatus::Committed,
        completion_tick: 0,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "OK".into(),
    })
    .unwrap();
    assert_eq!(Provider::cancel(&mut k, "op:work:done", "too late").unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(Provider::status(&k, "op:work:done").unwrap().status, Status::Completed);
    assert_eq!(Provider::cancel(&mut k, "op:never_existed", "none").unwrap_err().code, ErrorCode::UnknownReference);

    // 4. Checkpoint contract and post-mutation recovery conformance.
    check_checkpoint_contract(&mut k, nexus::journal::DECISION).unwrap();
    check_checkpoint_restore_after(&mut k, nexus::journal::DECISION, |k| {
        Advance::advance_to(k, k.tick() + 1, 100).map(|_| ()).map_err(|e| e.to_string())
    })
    .unwrap();

    // 5. HistoryGap on journal retention gap (after < first_kept), distinct from StaleCursor (after > head).
    k.max_event_log = 4;
    for i in 0..8 {
        k.record_event("agent:alice", animus::vocabulary::event::GOAL_SELECTED, &format!("g:{i}"), "UTILITY");
    }
    let head = Provider::get_frontier(&k, nexus::journal::DECISION).unwrap().cursor;
    let first_kept = head - 4;
    assert!(first_kept >= 4);
    assert_eq!(
        Provider::read_events(&k, nexus::journal::DECISION, 0, None, &nexus::EventFilter::any(), &privileged, 10).unwrap_err().code,
        ErrorCode::HistoryGap
    );
    assert_eq!(
        Provider::read_events(&k, nexus::journal::DECISION, first_kept - 1, None, &nexus::EventFilter::any(), &privileged, 10).unwrap_err().code,
        ErrorCode::HistoryGap
    );
    let kept_page = Provider::read_events(&k, nexus::journal::DECISION, first_kept, None, &nexus::EventFilter::any(), &privileged, 10).unwrap();
    assert_eq!(kept_page.events.len(), 4);
    assert_eq!(kept_page.events[0].sequence, first_kept + 1);
    assert_eq!(
        Provider::read_events(&k, nexus::journal::DECISION, head + 1, None, &nexus::EventFilter::any(), &privileged, 10).unwrap_err().code,
        ErrorCode::StaleCursor
    );
}

/// BA-CAR-002 NX-R01.T3 ("Each committed event and result retains required causal and correlation references across
/// parts"); NEXUS §10 ("Each event shall identify its source journal, sequence, event ID, effective tick, schema,
/// visibility, correlation ID, and causal references ... Use causal references, not a fabricated global sequence, to
/// connect them. Reject unverified cause references and cycles"), §20. Proves `AnimusKernel::read_events` populates
/// `cause_event_ids` across world projections, observation-driven goal selection and planning, outcome cooldowns,
/// narrative requests, and `Provider::submit` commands, preserves them across snapshots, and rejects cyclic/forward
/// or malformed causal references on restore.
#[test]
fn nx_r01_t3_committed_decision_journal_events_retain_causal_event_ids_across_parts_and_restore() {
    use animus::beliefs::{InferenceRule, PerceptionRecipients, PerceptionRule, PerceptionSource};
    use animus::motivation::{AgentActionDef, GoalDef};
    use animus::types::AgentRecord;
    use animus::GoapState;
    use std::collections::BTreeMap;

    let mut k = running_kernel("causal");
    let mut alice = AgentRecord::new("agent:alice", "scout");
    alice.world_entity = Some(nexus::RecordRef::new("tiny:world", "person", "alice").unwrap());
    k.create_agent(alice).unwrap();

    // Perception rule turning a world alert into a belief, plus an inference rule deriving a second belief.
    k.perception_rules.push(PerceptionRule {
        id: "perception:alert".into(),
        event_type: "world:alert".into(),
        subject: PerceptionSource::Payload("site".into()),
        predicate: PerceptionSource::Literal("alert".into()),
        value: PerceptionSource::Literal(true.into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: vec![],
        repeat: Default::default(),
    });
    k.inference_rules.push(InferenceRule {
        id: "infer:urgent".into(),
        premises: vec![("site:gate".into(), "alert".into(), true.into())],
        output_subject: "site:gate".into(),
        output_predicate: "needs_scout".into(),
        output_value: true.into(),
        confidence_factor: 1000,
    });
    k.goals.push(GoalDef {
        id: "goal:respond".into(),
        priority_class: 5,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("site:gate.checked".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::from([("site:gate.needs_scout".into(), true.into())]),
        terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "action:check_gate".into(),
        preconditions: GoapState::from([("site:gate.needs_scout".into(), true.into())]),
        predicted_effects: GoapState::from([("site:gate.checked".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::from(["scout".into()]),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    });

    // 1. World projections carry their originating world event_id in cause_event_ids.
    let ev = |seq: u64, etype: &str, subjects: Vec<&str>, payload: Value| Event {
        event_id: format!("world:ev:{seq}"),
        source: "tiny:world".into(),
        sequence: seq,
        tick: 1,
        event_type: etype.into(),
        actor_id: None,
        subject_ids: subjects.into_iter().map(str::to_string).collect(),
        payload,
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    let world_events = vec![
        ev(1, "individual.arrived", vec!["person:alice"], Value::map([("individual", "person:alice".into()), ("place", "place:hall".into())])),
        ev(2, "relationship.dimension_changed", vec!["person:alice", "person:bob"], Value::map([("dimension", "trust".into()), ("value", 600.into())])),
        ev(3, "membership.started", vec!["guild:watch", "person:alice"], Value::map([])),
        ev(4, "authority.granted", vec!["person:alice"], Value::map([("action", "scout".into()), ("effect", "allow".into())])),
        ev(5, "belief.updated", vec!["person:alice", "weather"], Value::map([("holder", "person:alice".into()), ("subject", "weather".into()), ("predicate", "clear".into()), ("value", true.into()), ("confidence", 900.into())])),
        ev(6, "goal.set", vec!["person:alice"], Value::map([("individual", "person:alice".into()), ("name", "goal:unknown_demo".into())])),
        ev(7, "world:alert", vec!["site:gate"], Value::map([("site", "site:gate".into())])),
    ];
    DecisionCollector::observe_events(&mut k, &world_events.iter().cloned().map(Into::into).collect::<Vec<_>>()).unwrap();

    // 2. Step to evaluate observation -> inference -> goal.selected -> plan.generated -> intent dispatch.
    k.step(1, 100).unwrap();
    let dispatched = k.take_dispatched();
    assert_eq!(dispatched.len(), 1);
    let intent_id = dispatched[0].intent_id.clone();

    // 3. Failed world receipt causes action.cooldown citing the committed world event_refs.
    let mut fail_receipt = Receipt::new(&intent_id, Status::Failed);
    fail_receipt.code = Some(ErrorCode::PreconditionFailed);
    fail_receipt.event_refs = vec!["world:ev:8".into()];
    DecisionCollector::apply_outcome(&mut k, &fail_receipt).unwrap();

    // 4. Narrative request carries its causation_refs onto the narrative.request journal event.
    let nreq = nexus::NarrativeRequest {
        request_id: "req:causal:1".into(),
        class: nexus::InterventionClass::RequestMotivation,
        graph_id: "graph:watch".into(),
        occurrence_id: "occ:1".into(),
        role_id: Some("scout".into()),
        actor_id: Some("agent:alice".into()),
        action_type: "action:check_gate".into(),
        parameters: Value::Map(BTreeMap::new().into()),
        expiry_tick: Some(10),
        correlation_id: "corr:watch:1".into(),
    }
    .with_causation(vec!["world:ev:9".into(), "coord:ev:1".into()]);
    let _ = DecisionCollector::narrative_request(&mut k, &nreq).unwrap();

    // 5. Provider::submit carries Intent causation_refs onto agent.created.
    let create = Intent {
        operation_id: "op:promote:bob".into(),
        issuer_id: "host:test".into(),
        actor_ref: None,
        action_type: animus::vocabulary::message::AGENT_CREATE.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([("agent_id", "agent:bob".into()), ("archetype", "scout".into())]),
    }
    .with_causation(vec!["world:ev:10".into()]);
    assert_eq!(Provider::submit(&mut k, &create).unwrap().status, Status::Completed);

    let obs = Observer::unrestricted("inspector");
    let page = Provider::read_events(&k, nexus::journal::DECISION, 0, None, &nexus::EventFilter::any(), &obs, 500).unwrap();
    let find = |etype: &str| page.events.iter().find(|e| e.event_type == etype).unwrap_or_else(|| panic!("missing {etype} in {:?}", page.events.iter().map(|e| &e.event_type).collect::<Vec<_>>()));

    assert_eq!(find("location.projected").cause_event_ids, vec!["world:ev:1".to_string()]);
    assert_eq!(find("relationship.summarized").cause_event_ids, vec!["world:ev:2".to_string()]);
    assert_eq!(find("membership.projected").cause_event_ids, vec!["world:ev:3".to_string()]);
    assert_eq!(find("capability.projected").cause_event_ids, vec!["world:ev:4".to_string()]);
    assert_eq!(find("belief.projected").cause_event_ids, vec!["world:ev:5".to_string()]);
    assert_eq!(find("goal.unknown").cause_event_ids, vec!["world:ev:6".to_string()]);

    let goal_ev = find("goal.selected");
    assert!(goal_ev.cause_event_ids.contains(&"world:ev:7".to_string()), "goal.selected must cite triggering world event: {:?}", goal_ev.cause_event_ids);
    let plan_ev = find("plan.generated");
    assert!(plan_ev.cause_event_ids.contains(&goal_ev.event_id), "plan.generated must cite goal.selected ({}): {:?}", goal_ev.event_id, plan_ev.cause_event_ids);
    assert!(plan_ev.cause_event_ids.contains(&"world:ev:7".to_string()), "plan.generated must cite dependency world event: {:?}", plan_ev.cause_event_ids);

    let intent_causes = k.intent_cause_event_ids(&intent_id);
    assert!(intent_causes.contains(&plan_ev.event_id) && intent_causes.contains(&"world:ev:7".to_string()), "intent causes: {intent_causes:?}");

    let cooldown_ev = find("action.cooldown");
    assert!(cooldown_ev.cause_event_ids.contains(&"world:ev:8".to_string()), "action.cooldown must cite outcome event_refs: {:?}", cooldown_ev.cause_event_ids);

    let nar_ev = find("narrative.request");
    assert_eq!(nar_ev.cause_event_ids, vec!["world:ev:9".to_string(), "coord:ev:1".to_string()]);

    let created_ev = find("agent.created");
    assert_eq!(created_ev.cause_event_ids, vec!["world:ev:10".to_string()]);

    // Acyclicity: no decision-journal event cites itself or a later decision-journal sequence.
    for e in &page.events {
        for c in &e.cause_event_ids {
            if let Some(n) = c.strip_prefix("animus:ev:").and_then(|s| s.parse::<u64>().ok()) {
                assert!(n < e.sequence, "event {} cites non-prior decision event {}", e.event_id, c);
            }
        }
    }

    // Snapshot persistence preserves cause_event_ids identically across restore.
    let snap = k.export_snapshot();
    let mut restored = running_kernel("causal");
    restored.restore_snapshot(&snap).unwrap();
    let r_page = Provider::read_events(&restored, nexus::journal::DECISION, 0, None, &nexus::EventFilter::any(), &obs, 500).unwrap();
    assert_eq!(r_page.events, page.events, "cause_event_ids survive snapshot/restore unchanged");

    // A tampered snapshot introducing a self-cycle or forward decision-journal cause reference is refused atomically.
    let mut bad_body = snap.get("body").cloned().unwrap();
    if let Value::Map(m) = &mut bad_body {
        if let Some(Value::Map(j)) = m.get_mut("journal") {
            if let Some(Value::List(evs)) = j.get_mut("events") {
                if let Some(Value::Map(first)) = evs.get_mut(0) {
                    first.insert("cause_event_ids".into(), Value::List(vec!["animus:ev:1".into()]));
                }
            }
        }
    }
    let bad_snap = Value::map([("checksum", nexus::json::hash(&bad_body).into()), ("body", bad_body)]);
    let before = restored.state_hash();
    assert_eq!(restored.restore_snapshot(&bad_snap).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(restored.state_hash(), before);
}




