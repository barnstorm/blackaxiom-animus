//! What an actor is told again teaches it nothing (spec 10.3: "On a relevant fact change, mark the plan for
//! validation"; spec 13: observation delivery is a decision event; addendum A9: "Coalesce equivalent wake-up requests
//! while preserving required observations and outcomes"). An observation that leaves the value, the confidence and
//! the standing of a belief as they were is remembered, and is put to the world that owns beliefs as before, but it
//! does not bring the actor's decision forward. Neither does the world's echo of a belief the actor already holds.
//! News does: a belief formed, a value replaced, a confidence moved.
#![allow(dead_code, unused_imports)]
use animus::beliefs::{InferenceRule, Observation, PerceptionRecipients, PerceptionRule, PerceptionSource};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::{AgentRecord, DeploymentMode};
use animus::vocabulary::{event, world};
use animus::world_provider::ReferenceGraphWorld;
use nexus::ownership::family;
use nexus::provider::{event_readable, ProjectionPage, PUBLIC_POLICY};
use nexus::{cap, Advance, Composition, Cursor, DecisionCollector, ErrorCode, Event, Frontier, Intent, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, SharedQuery, Slots, Status, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// One belief as the world keeps it: the record `core:set_belief` writes, in EDICT's shape.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    id: String,
    holder: String,
    subject: String,
    predicate: String,
    value: Value,
    confidence: i64,
    sources: Vec<String>,
}

impl Record {
    fn to_value(&self) -> Value {
        Value::map([
            ("id", self.id.as_str().into()),
            ("holder", self.holder.as_str().into()),
            ("subject", self.subject.as_str().into()),
            ("predicate", self.predicate.as_str().into()),
            ("value", self.value.clone()),
            ("confidence", self.confidence.into()),
            ("sources", Value::List(self.sources.iter().map(|s| s.as_str().into()).collect())),
        ])
    }
}

/// A world that is neither EDICT nor the reference world, reached only through `nexus::Provider`. It owns
/// beliefs (it declares the `agent.beliefs` family): it takes `core:set_belief` into a map, combines the
/// confidence as EDICT does (a new source corroborates, a known one does not), answers `SharedQuery::Beliefs`
/// to the holder's belief policy or an unrestricted observer, and commits `belief.updated` on advance.
#[derive(Clone, Default)]
struct BeliefWorld(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    tick: Tick,
    events: Vec<Event>,
    /// belief id -> the record.
    beliefs: BTreeMap<String, Record>,
    receipts: BTreeMap<String, Receipt>,
    /// `(command id, parameters)` of every `core:set_belief` taken, in order.
    submitted: Vec<(String, Value)>,
    /// Taken but not committed; committed on advance.
    pending: Vec<(String, Value)>,
    /// Refuse every `core:set_belief` (a refused request leaves the local belief as it is).
    refuse: bool,
    /// Declare the beliefs family (else the world owns facts only, and nothing is put to it).
    owns_beliefs: bool,
}

impl BeliefWorld {
    fn new() -> Self {
        BeliefWorld(Arc::new(Mutex::new(Inner { owns_beliefs: true, ..Inner::default() })))
    }

    /// A world of the same kind that declares no beliefs family.
    fn without_beliefs() -> Self {
        BeliefWorld::default()
    }

    fn frontier(&self) -> Frontier {
        let inner = self.0.lock().unwrap();
        Frontier { revision: Revision(format!("r{}", inner.events.len())), cursor: inner.events.len() as u64, tick: 1_000_000 }
    }

    fn push_event(&self, event_type: &str, subjects: Vec<&str>, payload: Value, visibility: &str) {
        let mut inner = self.0.lock().unwrap();
        let (seq, tick) = (inner.events.len() as u64 + 1, inner.tick);
        inner.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: subjects.into_iter().map(str::to_string).collect(),
            payload,
            cause_event_ids: Vec::new(),
            correlation_id: None,
            visibility: visibility.into(),
            schema_version: 1,
        });
    }

    /// The world publishes an event the kernel's perception rules may turn into observations.
    fn publish(&self, event_type: &str, subjects: Vec<&str>, payload: Value, visibility: &str) {
        self.push_event(event_type, subjects, payload, visibility);
    }

    /// A belief the world held before the kernel knew: the record is written, no event is committed.
    fn seed(&self, holder: &str, subject: &str, predicate: &str, value: Value, confidence: i64, sources: &[&str]) {
        let mut inner = self.0.lock().unwrap();
        let id = format!("belief:{holder}:{subject}:{predicate}");
        inner.beliefs.insert(
            id.clone(),
            Record { id, holder: holder.into(), subject: subject.into(), predicate: predicate.into(), value, confidence, sources: sources.iter().map(|s| s.to_string()).collect() },
        );
    }

    /// A world rule revises what the holder believes, as EDICT's `mode: revise` does, and commits it.
    fn revise(&self, holder: &str, subject: &str, predicate: &str, value: Value, confidence: i64, sources: &[&str]) {
        self.seed(holder, subject, predicate, value, confidence, sources);
        let record = self.0.lock().unwrap().beliefs[&format!("belief:{holder}:{subject}:{predicate}")].clone();
        self.push_event(world::BELIEF_UPDATED, vec![&record.holder, &record.subject], record.to_value(), &world::belief_policy(&record.holder));
    }

    /// Commits every `core:set_belief` taken since the last commit, as `advance_to` does.
    fn commit(&self) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().pending);
        for (_command_id, p) in pending {
            let (holder, conf) = (p.get("holder").and_then(Value::as_str).unwrap_or("").to_string(), p.get("confidence").and_then(Value::as_int).unwrap_or(0));
            let source = p.get("source").and_then(Value::as_str).unwrap_or("self").to_string();
            let proposition = p.get("proposition").cloned().unwrap_or(Value::Null);
            let (subject, predicate) = (proposition.get("subject").and_then(Value::as_str).unwrap_or("").to_string(), proposition.get("predicate").and_then(Value::as_str).unwrap_or("").to_string());
            let id = format!("belief:{holder}:{subject}:{predicate}");
            let (record, new) = {
                let mut inner = self.0.lock().unwrap();
                match inner.beliefs.get_mut(&id) {
                    Some(b) => {
                        b.value = proposition.get("value").cloned().unwrap_or(Value::Null);
                        let known = b.sources.contains(&source);
                        let combined = if known { b.confidence.max(conf) } else { (b.confidence + (1000 - b.confidence) * conf / 1000).clamp(0, 1000) };
                        if !known {
                            b.sources.push(source);
                        }
                        b.confidence = combined;
                        (b.clone(), combined)
                    }
                    None => {
                        let record = Record { id: id.clone(), holder: holder.clone(), subject: subject.clone(), predicate: predicate.clone(), value: proposition.get("value").cloned().unwrap_or(Value::Null), confidence: conf, sources: vec![source] };
                        inner.beliefs.insert(id.clone(), record.clone());
                        (record, conf)
                    }
                }
            };
            let mut payload = record.to_value().as_map().cloned().unwrap_or_default();
            payload.insert("confidence".into(), new.into());
            self.push_event(world::BELIEF_UPDATED, vec![&record.holder, &record.subject], Value::Map(payload.into()), &world::belief_policy(&record.holder));
        }
    }

    fn submitted(&self) -> Vec<(String, Value)> {
        self.0.lock().unwrap().submitted.clone()
    }

    fn refuse(&self) {
        self.0.lock().unwrap().refuse = true;
    }

    fn accept(&self) {
        self.0.lock().unwrap().refuse = false;
    }

    fn records(&self) -> Vec<Record> {
        self.0.lock().unwrap().beliefs.values().cloned().collect()
    }

    fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().events.clone()
    }

    /// The world commits an event as the test wrote it.
    fn push(&self, event: Event) {
        self.0.lock().unwrap().events.push(event);
    }
}

impl Advance for BeliefWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.0.lock().unwrap().tick = target;
        self.commit();
        Ok(Frontier { tick: target, ..self.frontier() })
    }
}

impl Provider for BeliefWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = if self.0.lock().unwrap().owns_beliefs { vec![family::BELIEFS.into(), family::FACTS.into()] } else { vec![family::FACTS.into()] };
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
        match SharedQuery::try_from_value(q)?.expect("a shared query") {
            // The holder's belief policy scopes the answer: another holder's observer reads nothing.
            SharedQuery::Beliefs { holder, subject } => Ok(ProjectionPage {
                frontier: self.frontier(),
                items: if o.may_read(&world::belief_policy(&holder)) {
                    self.0.lock().unwrap().beliefs.values().filter(|b| b.holder == holder && subject.as_deref().map_or(true, |s| b.subject == s)).map(Record::to_value).collect()
                } else {
                    Vec::new()
                },
            }),
            _ => Ok(ProjectionPage { frontier: self.frontier(), items: vec![] }),
        }
    }
    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        let (events, next_cursor) = {
            let inner = self.0.lock().unwrap();
            (inner.events.iter().filter(|e| e.sequence > after).take(limit).filter(|e| event_readable(e, o) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect(), inner.events.len() as u64)
        };
        Ok(nexus::provider::EventPage { events, next_cursor, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        let mut inner = self.0.lock().unwrap();
        inner.submitted.push((intent.operation_id.clone(), intent.parameters.clone()));
        let rejected = |code: ErrorCode, message: &str| Receipt::rejected(&intent.operation_id, &nexus::NexusError::new(code, message));
        if intent.action_type == world::SET_BELIEFS {
            let taken = intent.parameters.get("beliefs").and_then(Value::as_list).map_or(false, |l| !l.is_empty()) && intent.parameters.get("holder").and_then(Value::as_str).map_or(false, |h| !h.is_empty());
            return Ok(if taken { Receipt::new(&intent.operation_id, Status::Accepted) } else { rejected(ErrorCode::InvalidSchema, "a batch of beliefs names its holder and at least one belief") });
        }
        if intent.action_type != world::SET_BELIEF {
            return Ok(rejected(ErrorCode::Unsupported, "not taken"));
        }
        // A replay resubmits the same id: the world answers from its receipts (NEXUS §9).
        if let Some(prev) = inner.receipts.get(&intent.operation_id) {
            return Ok(prev.clone());
        }
        let receipt = if inner.refuse {
            rejected(ErrorCode::NotAuthorised, "refused")
        } else if intent.parameters.get("holder").and_then(Value::as_str).unwrap_or("").is_empty() || intent.parameters.get("proposition").and_then(Value::as_map).is_none() || intent.parameters.get("confidence").and_then(Value::as_int).is_none() {
            rejected(ErrorCode::InvalidSchema, "a belief names its holder, its proposition and its confidence")
        } else {
            inner.pending.push((intent.operation_id.clone(), intent.parameters.clone()));
            Receipt::new(&intent.operation_id, Status::Accepted)
        };
        inner.receipts.insert(intent.operation_id.clone(), receipt.clone());
        Ok(receipt)
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.0.lock().unwrap().receipts.get(operation_id).cloned().ok_or_else(|| nexus::NexusError::new(ErrorCode::UnknownReference, operation_id))
    }
}

/// An actor that is `person:<entity>` in the world.
fn actor(id: &str, entity: &str) -> AgentRecord {
    let mut a = AgentRecord::new(id, "trader");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", entity).unwrap());
    a
}

/// A kernel with one actor (`agent:a`, `person:a` in the world) beside the beliefs world.
fn with_world(id: &str) -> (BeliefWorld, AnimusKernel) {
    let world = BeliefWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new(id, 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    (world, k)
}

/// Teaches every actor that may see an `example:stock` event how much `market` holds (`amount`), at `confidence`.
fn stock_rule(confidence: i64) -> PerceptionRule {
    PerceptionRule {
        id: "example:stock".into(),
        event_type: "example:stock".into(),
        subject: PerceptionSource::Payload("market".into()),
        predicate: PerceptionSource::Literal("stock".into()),
        value: PerceptionSource::Payload("amount".into()),
        confidence,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: Vec::new(),
        repeat: Default::default(),
    }
}

/// Teaches every actor that may see an `example:note` event the `text` about the event's subject, as `note`.
fn note_rule() -> PerceptionRule {
    PerceptionRule {
        id: "example:note".into(),
        event_type: "example:note".into(),
        subject: PerceptionSource::EventSubject,
        predicate: PerceptionSource::Literal("note".into()),
        value: PerceptionSource::Payload("text".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: Vec::new(),
        repeat: Default::default(),
    }
}

fn stock_event() -> (String, Vec<&'static str>, Value) {
    ("example:stock".into(), vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", 120.into())]))
}

// ------------------------------------------------------------------ who an event may reach (I-06)

/// A `belief:<entity>`-scoped event reaches only that actor; an event under a policy the host granted reaches
/// only the actor it was granted to; and an actor holding neither never has its perception rules run for the
/// event, so a hidden value never reaches its decision inputs (I-06, V-005). An agent's observer used to hold no
/// policy at all, so nothing under any policy but `public` and `witnessed` reached it.
fn belief_command(instance: &str, agent: &str, subject: &str, predicate: &str, tick: Tick) -> String {
    format!("{instance}:belief:{agent}:{subject}:{predicate}:{tick}")
}

fn proposition(subject: &str, predicate: &str, value: Value) -> Value {
    Value::map([("subject", subject.into()), ("predicate", predicate.into()), ("value", value)])
}

fn belief_request(holder: &str, subject: &str, predicate: &str, value: Value, confidence: i64, source: &str, channel: &str) -> Value {
    Value::map([
        ("holder", holder.into()),
        ("proposition", proposition(subject, predicate, value)),
        ("confidence", confidence.into()),
        ("source", source.into()),
        ("channel", channel.into()),
    ])
}

/// An observation drained for an actor that has a world entity is put to the world as the actor's own belief
/// (`core:set_belief`: the holder, the proposition, the confidence it was observed at, the observation's source
/// and the perception rule as the channel). The kernel keeps the belief locally: it is the projection (NEXUS
fn held(k: &AnimusKernel, subject: &str, predicate: &str) -> animus::Belief {
    k.beliefs["agent:a"].beliefs[&(subject.to_string(), predicate.to_string())].clone()
}

fn publish_stock(world: &BeliefWorld, amount: i64) {
    world.publish("example:stock", vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", amount.into())]), PUBLIC_POLICY);
}

/// Puts the actor's next decision far off, as a long decision interval would, so that a test can see what brings it forward.
fn decide_at(k: &mut AnimusKernel, tick: Tick) {
    k.agent_mut("agent:a").unwrap().next_decision_tick = tick;
}

fn next_decision(k: &AnimusKernel) -> Tick {
    k.agents["agent:a"].next_decision_tick
}

/// The same value seen again: the belief's tick follows the sighting and the world is told again, as before; the
/// decision is not brought forward. A new value brings it forward.
#[test]
fn what_is_seen_again_is_remembered_and_brings_no_decision() {
    let (world, mut k) = with_world("again");
    k.perception_rules.push(stock_rule(700));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").value, held(&k, "market:1", "stock").updated_tick), (120.into(), 1));
    assert_eq!(world.submitted().len(), 1);

    decide_at(&mut k, 50);
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").value, held(&k, "market:1", "stock").updated_tick), (120.into(), 2), "the sighting is remembered");
    assert_eq!(world.submitted().len(), 2, "and put to the world under its own id");
    assert_eq!(next_decision(&k), 50, "nothing new: the decision waits for its time");

    publish_stock(&world, 90);
    k.step(3, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock").value, 90.into());
    assert!(next_decision(&k) < 50, "a new value is news");
}

/// The world commits the belief the actor offered and says so: that is the actor's own belief coming back, and
/// brings no decision. A belief the world revises does.
#[test]
fn the_worlds_echo_of_what_the_actor_holds_brings_no_decision() {
    let (world, mut k) = with_world("echo");
    k.perception_rules.push(stock_rule(700));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let offered = held(&k, "market:1", "stock");
    world.commit();
    decide_at(&mut k, 50);
    k.step(2, 100).unwrap();
    let echoed = held(&k, "market:1", "stock");
    assert_eq!((echoed.value.clone(), echoed.confidence, echoed.inferred), (offered.value.clone(), offered.confidence, offered.inferred), "the world committed what was offered");
    assert_eq!(next_decision(&k), 50, "the actor's own belief coming back is not news");

    world.revise("person:a", "market:1", "stock", 60.into(), 900, &["ledger"]);
    k.step(3, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock").value, 60.into());
    assert!(next_decision(&k) < 50, "what the world revises is news");
}

/// The same value from someone else makes the actor surer: its confidence moves, and that is news.
#[test]
fn the_same_value_from_another_source_is_news() {
    let (world, mut k) = with_world("surer");
    k.perception_rules.push(stock_rule(700));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let first = held(&k, "market:1", "stock").confidence;
    decide_at(&mut k, 50);
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "market:1".into(), predicate: "stock".into(), value: 120.into(), tick: 2, source: "a friend".into(), confidence: 600, expiry_tick: None, evidence: Value::Null }).unwrap();
    k.step(2, 100).unwrap();
    assert!(held(&k, "market:1", "stock").confidence > first, "two sources are surer than one");
    assert!(next_decision(&k) < 50, "being surer is news");
}

/// An observation the store does not take (weaker than what is held, and saying otherwise) is not news.
#[test]
fn a_weaker_contradiction_is_not_taken_and_brings_no_decision() {
    let (world, mut k) = with_world("weaker");
    k.perception_rules.push(stock_rule(700));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    decide_at(&mut k, 50);
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "market:1".into(), predicate: "stock".into(), value: 5.into(), tick: 2, source: "a liar".into(), confidence: 100, expiry_tick: None, evidence: Value::Null }).unwrap();
    k.step(2, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock").value, 120.into(), "the surer belief stands");
    assert_eq!(next_decision(&k), 50);
}
