//! A rule may say that being told again is nothing (`repeat: ignore`; addendum A9: "Coalesce equivalent wake-up
//! requests while preserving required observations and outcomes"). An observation of such a rule that tells an actor
//! what it already holds, exactly as it holds it, is dropped whole: no episode, no write to the belief, no wake,
//! nothing put to the world. Where a world owns beliefs and the actor's are put to it, that holds only once the world
//! holds the belief too (`Belief::placed`), so a belief the world refused or has not answered for is put again as it
//! always was. A rule that does not say so behaves as before (`nothing_new.rs`).
#![allow(dead_code, unused_imports)]
use animus::beliefs::{InferenceRule, Observation, PerceptionRecipients, PerceptionRule, PerceptionSource, Repeat};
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

fn ignoring(mut rule: PerceptionRule) -> PerceptionRule {
    rule.repeat = Repeat::Ignore;
    rule
}

fn episodes(k: &AnimusKernel) -> usize {
    k.beliefs["agent:a"].episodes.len()
}

/// Where no world owns beliefs, a repeat leaves no trace: the belief keeps its tick and its evidence, nothing is
/// remembered, and no decision is brought forward. A new value is news as ever.
#[test]
fn a_repeat_a_rule_ignores_leaves_no_trace() {
    let world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("alone", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    k.perception_rules.push(ignoring(stock_rule(700)));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let (first, remembered) = (held(&k, "market:1", "stock"), episodes(&k));
    assert_eq!((first.value.clone(), first.updated_tick, remembered), (120.into(), 1, 1));

    decide_at(&mut k, 50);
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock"), first, "the belief is as it was, its tick and evidence too");
    assert_eq!((episodes(&k), next_decision(&k)), (remembered, 50), "nothing is remembered and no decision is brought forward");

    publish_stock(&world, 90);
    k.step(3, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").value, episodes(&k)), (90.into(), remembered + 1));
    assert!(next_decision(&k) < 50, "a new value is news");
}

/// The same rule without the word behaves as it always did: the sighting is remembered and the belief's tick follows.
#[test]
fn a_rule_that_does_not_say_so_remembers_every_repeat() {
    let world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("alone", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    k.perception_rules.push(stock_rule(700));
    assert_eq!(k.perception_rules[0].repeat, Repeat::Remember);
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").updated_tick, episodes(&k)), (2, 2));
}

/// Where a world owns beliefs, a repeat is nothing once that world has taken the belief: nothing is put, written
/// or remembered. The world's own word about the belief, when it comes, leaves that so.
#[test]
fn a_repeat_is_ignored_once_the_world_holds_the_belief() {
    let (world, mut k) = with_world("held");
    k.perception_rules.push(ignoring(stock_rule(700)));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let placed = held(&k, "market:1", "stock");
    assert!(placed.placed && world.submitted().len() == 1, "the world took the put");
    let remembered = episodes(&k);

    decide_at(&mut k, 50);
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock"), placed);
    assert_eq!((world.submitted().len(), episodes(&k), next_decision(&k)), (1, remembered, 50), "nothing is put, remembered or decided");

    world.commit();
    k.step(3, 100).unwrap();
    assert!(held(&k, "market:1", "stock").placed, "the world's word leaves it the world's");
    publish_stock(&world, 120);
    k.step(4, 100).unwrap();
    assert_eq!((world.submitted().len(), episodes(&k)), (1, remembered));

    publish_stock(&world, 90);
    k.step(5, 100).unwrap();
    let changed = held(&k, "market:1", "stock");
    assert_eq!((changed.value.clone(), changed.placed, world.submitted().len()), (90.into(), true, 2), "a new value is put, and taken");
}

/// Through the composition the put is an intent and the world's answer comes back later: a repeat is nothing while
/// the world has not refused, and a refusal makes every belief of the actor its own again.
#[test]
fn through_the_composition_a_refusal_comes_back_and_the_belief_is_put_again() {
    let mut world = BeliefWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("composed", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.perception_rules.push(ignoring(stock_rule(700)));
    k.start().unwrap();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:composed".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:r", &slots, &[&world]).unwrap();
    let coord = Observer::unrestricted("coord");
    world.refuse();
    publish_stock(&world, 120);
    comp.step_tick(&mut world, Some(&mut k), None, &coord, 1, 100).unwrap();
    assert_eq!(k.belief_receipts[&belief_command("composed", "agent:a", "market:1", "stock", 1)].status, Status::Rejected);
    assert!(!held(&k, "market:1", "stock").placed, "refused: the actor's alone");
    publish_stock(&world, 120);
    comp.step_tick(&mut world, Some(&mut k), None, &coord, 2, 100).unwrap();
    assert_eq!(world.submitted().len(), 2, "put again by the next telling");

    world.accept();
    publish_stock(&world, 120);
    comp.step_tick(&mut world, Some(&mut k), None, &coord, 3, 100).unwrap();
    assert!(held(&k, "market:1", "stock").placed && world.submitted().len() == 3);
    publish_stock(&world, 120);
    comp.step_tick(&mut world, Some(&mut k), None, &coord, 4, 100).unwrap();
    assert_eq!(world.submitted().len(), 3, "the world holds it: a repeat is nothing");
}

/// A belief the world refused is put again by the next telling, as it is without the word; once the world has taken
/// it and said so, a repeat is nothing.
#[test]
fn a_belief_the_world_refused_is_put_again_by_the_next_telling() {
    let (world, mut k) = with_world("refused");
    k.perception_rules.push(ignoring(stock_rule(700)));
    world.refuse();
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.belief_receipts[&belief_command("refused", "agent:a", "market:1", "stock", 1)].status, Status::Rejected);
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert_eq!(world.submitted().len(), 2, "the world does not hold it: it is put again");
    assert_eq!(k.belief_receipts[&belief_command("refused", "agent:a", "market:1", "stock", 2)].status, Status::Rejected);

    assert!(!held(&k, "market:1", "stock").placed);

    world.accept();
    publish_stock(&world, 120);
    k.step(3, 100).unwrap();
    assert_eq!(k.belief_receipts[&belief_command("refused", "agent:a", "market:1", "stock", 3)].status, Status::Accepted);
    assert!(held(&k, "market:1", "stock").placed);
    publish_stock(&world, 120);
    k.step(4, 100).unwrap();
    assert_eq!(world.submitted().len(), 3, "now the world holds it, and it is not put again");
}

/// An actor that is nobody in the world has nothing put for it, so the world is not waited for.
#[test]
fn an_actor_with_no_world_entity_ignores_a_repeat_without_the_world() {
    let world = BeliefWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("nobody", 1));
    k.create_agent(AgentRecord::new("agent:a", "trader")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    k.perception_rules.push(ignoring(stock_rule(700)));
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let first = held(&k, "market:1", "stock");
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock"), world.submitted().len()), (first, 0));
}

/// Being told the same by a rule that is surer moves the confidence: that is not a repeat. Being told it less surely is.
#[test]
fn what_makes_the_actor_surer_is_not_a_repeat() {
    let world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("surer", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    let again = |id: &str, event_type: &str, confidence: i64| {
        let mut rule = ignoring(stock_rule(confidence));
        (rule.id, rule.event_type) = (id.into(), event_type.into());
        rule
    };
    k.perception_rules.extend([ignoring(stock_rule(700)), again("example:count", "example:count", 900), again("example:glance", "example:glance", 300)]);
    let seen = |event_type: &str| world.publish(event_type, vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", 120.into())]), PUBLIC_POLICY);
    seen("example:stock");
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock").confidence, 700);
    seen("example:glance");
    k.step(2, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").confidence, held(&k, "market:1", "stock").updated_tick), (700, 1), "less sure, the same value: a repeat");
    seen("example:count");
    k.step(3, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").confidence, held(&k, "market:1", "stock").updated_tick), (900, 3), "surer: taken in");
}

/// An observation that expires moves the expiry each time it is made, so it is never a repeat.
#[test]
fn an_observation_that_expires_is_never_a_repeat() {
    let world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("expires", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    let mut rule = ignoring(stock_rule(700));
    rule.expires_after = Some(5);
    k.perception_rules.push(rule);
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let first = held(&k, "market:1", "stock").expiry_tick;
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    assert!(held(&k, "market:1", "stock").expiry_tick > first, "the belief lives on from the later sighting");
}

/// What the host tells an actor comes from no rule, and is never ignored.
#[test]
fn what_no_rule_made_is_never_ignored() {
    let world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("host", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    k.perception_rules.push(ignoring(stock_rule(700)));
    k.start().unwrap();
    for tick in 1..=2 {
        k.push_observation(Observation { recipient: "agent:a".into(), subject: "market:1".into(), predicate: "stock".into(), value: 120.into(), tick, source: "host".into(), confidence: 700, expiry_tick: None, evidence: Value::Null }).unwrap();
        k.step(tick, 100).unwrap();
    }
    assert_eq!((held(&k, "market:1", "stock").updated_tick, episodes(&k)), (2, 2));
}

/// That the world holds a belief is saved with the belief, and only when it does: a store no world has answered for
/// is saved as it always was.
#[test]
fn that_the_world_holds_a_belief_is_saved_with_it() {
    let (world, mut k) = with_world("saved");
    k.perception_rules.push(ignoring(stock_rule(700)));
    world.refuse();
    publish_stock(&world, 120);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let before = k.beliefs["agent:a"].to_value();
    assert!(nexus::json::encode(&before).contains("\"stock\"") && !nexus::json::encode(&before).contains("placed"), "not the world's: nothing more is saved");
    world.accept();
    publish_stock(&world, 120);
    k.step(2, 100).unwrap();
    let saved = k.beliefs["agent:a"].to_value();
    assert!(nexus::json::encode(&saved).contains("\"placed\":true"));
    let back = animus::BeliefStore::from_value(&saved);
    assert_eq!(back.beliefs[&("market:1".to_string(), "stock".to_string())], held(&k, "market:1", "stock"));
}

/// The word is part of the rule as a package says it: absent means remember, and a package without it reads and
/// writes as before.
#[test]
fn a_package_says_ignore_and_says_nothing_otherwise() {
    use animus::content::{perception_from_value, perception_to_value};
    let plain = perception_to_value(&stock_rule(700));
    assert!(plain.get("repeat").is_none(), "the default is not written, so a package without it keeps its hash");
    assert_eq!(perception_from_value(&plain).unwrap().repeat, Repeat::Remember);
    let said = perception_to_value(&ignoring(stock_rule(700)));
    assert_eq!(said.get("repeat").and_then(Value::as_str), Some("ignore"));
    assert_eq!(perception_from_value(&said).unwrap(), ignoring(stock_rule(700)));
    let with = |word: Value| {
        let mut v = plain.clone();
        if let Value::Map(m) = &mut v {
            m.insert("repeat".into(), word);
        }
        perception_from_value(&v)
    };
    assert_eq!(with("remember".into()).unwrap().repeat, Repeat::Remember);
    assert_eq!(with("sometimes".into()).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(with(true.into()).unwrap_err().code, ErrorCode::InvalidSchema);
}
