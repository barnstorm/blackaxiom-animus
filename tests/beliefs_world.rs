//! Persistent beliefs are the world's when a world is present (NEXUS §7; addendum A3, A11; AUTH-005).
//!
//! A world that declares the `agent.beliefs` family in its descriptor owns every actor's persistent beliefs, and
//! the kernel's belief store is then a projection. It asks the world to change a belief (`core:set_belief`
//! through the provider contract: `AnimusKernel::request_belief_update`, and the kernel's own request when an
//! observation or an inference forms or confirms one), rewrites the belief from the world's committed
//! `belief.updated`, and takes the beliefs up from the world's answer to `SharedQuery::Beliefs` when a snapshot
//! is restored beside the stream (spec 6.3). Who an event may reach is decided per actor (I-06): its own
//! `belief:<entity>` policy and whatever policies the host granted it. Without such a world (the reference graph
//! world, no world at all) the belief store is the kernel's own, as it always was.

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
#[test]
fn a_scoped_event_reaches_only_the_actor_holding_its_policy() {
    let world = BeliefWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("scoped", 1));
    for (id, entity) in [("agent:a", "a"), ("agent:b", "b"), ("agent:c", "c")] {
        k.create_agent(actor(id, entity)).unwrap();
    }
    k.set_agent_observer_policies("agent:b", BTreeSet::from(["guild:inner".to_string()])).unwrap();
    k.perception_rules = vec![note_rule()];
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    world.publish("example:note", vec!["person:a"], Value::map([("text", "own".into())]), &world::belief_policy("person:a"));
    world.publish("example:note", vec!["person:g"], Value::map([("text", "for the guild".into())]), "guild:inner");
    world.publish("example:note", vec!["person:x"], Value::map([("text", "out loud".into())]), PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();

    let note = |agent: &str, subject: &str| k.beliefs[agent].get(subject, "note").clone();
    assert_eq!(note("agent:a", "person:a"), "own".into(), "its own belief policy is the actor's");
    assert_eq!(note("agent:b", "person:a"), Value::Unknown, "and nobody else's");
    assert_eq!(note("agent:c", "person:a"), Value::Unknown);
    assert_eq!(note("agent:b", "person:g"), "for the guild".into(), "a policy the host granted the actor");
    assert_eq!(note("agent:a", "person:g"), Value::Unknown, "not an actor it was not granted to");
    assert_eq!(note("agent:c", "person:g"), Value::Unknown);
    assert!(k.beliefs["agent:c"].episodes().iter().all(|e| e.subject == "person:x"), "the ungranted actor's sensors never ran for either scoped event (I-06)");
    for agent in ["agent:a", "agent:b", "agent:c"] {
        assert_eq!(note(agent, "person:x"), "out loud".into(), "a public event still reaches {agent}");
    }
}

/// The policies the host grants an actor are its record's (`AgentRecord::observer_policies`), set with
/// `set_agent_observer_policies` or given to `agent.create` (the contract and the C ABI); saved in the snapshot;
/// absent in a snapshot from before, which loads with none.
#[test]
fn observer_policies_are_granted_by_the_host_and_saved_with_the_agent() {
    let mut k = AnimusKernel::new(KernelConfig::new("policies", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    assert!(k.agents["agent:a"].observer_policies.is_empty());
    let granted = BTreeSet::from(["guild:inner".to_string(), "order:secret".to_string()]);
    k.set_agent_observer_policies("agent:a", granted.clone()).unwrap();
    assert_eq!(k.agents["agent:a"].observer_policies, granted);
    assert_eq!(k.set_agent_observer_policies("agent:nobody", BTreeSet::new()).unwrap_err().code, ErrorCode::UnknownReference);

    // `agent.create` takes an optional `observer_policies` list, through the contract and through the C ABI.
    let create = |operation_id: &str, agent_id: &str, policies: Option<Vec<&str>>| {
        let mut parameters = BTreeMap::from([("agent_id".into(), agent_id.into()), ("archetype".into(), "trader".into())]);
        if let Some(p) = policies {
            parameters.insert("observer_policies".into(), Value::List(p.into_iter().map(Value::from).collect()));
        }
        Intent { operation_id: operation_id.into(), issuer_id: "host".into(), actor_ref: None, action_type: "agent.create".into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::Map(parameters.into()) }
    };
    assert_eq!(Provider::submit(&mut k, &create("op:create", "agent:n", Some(vec!["guild:inner"]))).unwrap().status, Status::Completed);
    assert_eq!(k.agents["agent:n"].observer_policies, BTreeSet::from(["guild:inner".to_string()]));
    assert_eq!(Provider::submit(&mut k, &create("op:create:plain", "agent:plain", None)).unwrap().status, Status::Completed);
    assert!(k.agents["agent:plain"].observer_policies.is_empty());
    unsafe {
        use animus::abi::{al_buffer_free, al_create, al_poll, al_receive, AlBuffer, AlInstance, AlView, AL_OK};
        let cfg = br#"{"id":"policies:abi","seed":1}"#;
        let mut inst: *mut AlInstance = std::ptr::null_mut();
        assert_eq!(al_create(AlView { data: cfg.as_ptr(), len: cfg.len() }, &mut inst), AL_OK);
        let msg = br#"{"type":"agent.create","agent_id":"agent:abi","archetype":"trader","observer_policies":["guild:inner","order:secret"]}"#;
        assert_eq!(al_receive(inst, AlView { data: msg.as_ptr(), len: msg.len() }), AL_OK);
        let mut polled = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_poll(inst, &mut polled), AL_OK);
        al_buffer_free(polled);
        let kernel = &(*inst).kernel;
        assert_eq!(kernel.agents["agent:abi"].observer_policies, granted);
    }

    // Saved with the agent, and restored.
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("policies", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(restored.agents["agent:a"].observer_policies, granted);
    assert_eq!(restored.state_hash(), k.state_hash());

    // A snapshot from before the field loads with none, and what it restores writes none back.
    let Value::Map(mut top) = k.export_snapshot() else { unreachable!() };
    let written = top.get("body").unwrap().get("state").unwrap().clone();
    {
        let Value::Map(body) = top.get_mut("body").unwrap() else { unreachable!() };
        let Value::Map(state) = body.get_mut("state").unwrap() else { unreachable!() };
        let Value::Map(agents) = state.get_mut("agents").unwrap() else { unreachable!() };
        for id in ["agent:a", "agent:n"] {
            let Value::Map(a) = agents.get_mut(id).unwrap() else { unreachable!() };
            a.remove("observer_policies");
        }
    }
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
    let mut old = AnimusKernel::new(KernelConfig::new("policies", 1));
    old.restore_snapshot(&Value::Map(top)).unwrap();
    for id in ["agent:a", "agent:n"] {
        assert!(old.agents[id].observer_policies.is_empty(), "{id}: a snapshot from before grants nothing");
        assert!(old.agents[id].to_value().get("observer_policies").is_none(), "{id}: and none is written back");
    }
    assert_ne!(nexus::json::hash(&written), old.state_hash(), "a granted policy is part of the state");
}

// ------------------------------------------------------------- the world is asked (NEXUS §7, §9)

/// The id under which the kernel puts an actor's belief to the world at `tick`: one a replay resubmits, so the
/// world answers from its receipts.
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
/// §7, §9). An observation the store keeps nothing from (a weaker conflicting value) puts nothing.
#[test]
fn an_observation_is_put_to_the_world_as_the_actors_belief_and_kept_locally() {
    let (world, mut k) = with_world("observed");
    k.perception_rules.push(stock_rule(700));
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into(), "kept locally");
    let command = belief_command("observed", "agent:a", "market:1", "stock", 1);
    assert_eq!(world.submitted(), vec![(command.clone(), belief_request("person:a", "market:1", "stock", 120.into(), 700, "tiny:world", "example:stock"))]);
    assert_eq!(k.belief_receipts[&command].status, Status::Accepted, "the world's answer is recorded");

    // A weaker conflicting observation changes nothing the actor believes, so nothing is put.
    let mut hearsay = stock_rule(100);
    hearsay.id = "example:hearsay".into();
    hearsay.event_type = "example:hearsay".into();
    k.perception_rules.push(hearsay);
    let (event_type, subjects, payload) = stock_event();
    world.publish("example:hearsay", subjects, Value::map([("market", "market:1".into()), ("amount", 99.into())]), PUBLIC_POLICY);
    k.step(2, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into());
    assert_eq!(world.submitted().len(), 1, "nothing is put for what the actor did not come to believe");
    let _ = (event_type, payload);
}

/// A refused request leaves the local belief as it is, records the receipt, and is not asked again in the same
/// tick. The next observation of the same belief is asked under its own id.
#[test]
fn a_refused_request_leaves_the_local_belief_as_it_is_and_is_not_retried_in_the_tick() {
    let (world, mut k) = with_world("refused");
    k.perception_rules.push(stock_rule(700));
    world.refuse();
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects.clone(), payload.clone(), PUBLIC_POLICY);
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into(), "the local belief stands");
    assert_eq!(world.submitted().len(), 1, "the same belief in the same tick is asked once");
    assert_eq!(k.belief_receipts[&belief_command("refused", "agent:a", "market:1", "stock", 1)].status, Status::Rejected);
    world.accept();
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.step(2, 100).unwrap();
    assert_eq!(k.belief_receipts[&belief_command("refused", "agent:a", "market:1", "stock", 2)].status, Status::Accepted);
}

/// A belief update is asked of the world through the provider contract (`request_belief_update`, addendum A11):
/// nothing is copied into the kernel's own store, which changes only when the world commits. An unknown world or
/// actor is refused.
#[test]
fn a_belief_update_is_asked_of_the_world_and_nothing_is_copied_locally() {
    let (world, mut k) = with_world("asked");
    let r = k.request_belief_update("tiny:world", "agent:a", "market:1", "stock", 90.into(), 600, "rumour", "hearsay", "op:b:1").unwrap();
    assert_eq!(r.status, Status::Accepted);
    assert_eq!(world.submitted(), vec![("op:b:1".to_string(), belief_request("person:a", "market:1", "stock", 90.into(), 600, "rumour", "hearsay"))]);
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), Value::Unknown, "a request is not a local copy");
    assert_eq!(k.request_belief_update("nowhere", "agent:a", "market:1", "stock", 90.into(), 600, "rumour", "hearsay", "op:x").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_belief_update("tiny:world", "agent:nobody", "market:1", "stock", 90.into(), 600, "rumour", "hearsay", "op:y").unwrap_err().code, ErrorCode::UnknownReference);
}

/// A world that does not declare the beliefs family (the reference graph world, a world of facts) is asked
/// nothing: the belief store is the kernel's own, as it always was.
#[test]
fn with_a_world_that_owns_no_beliefs_nothing_is_put_to_it() {
    let world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("facts", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    k.perception_rules.push(stock_rule(700));
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into());
    assert!(world.submitted().is_empty());
    assert!(k.belief_receipts.is_empty());

    // The reference graph world, read-only here: anything put to it would come back refused and be recorded.
    let mut reference = ReferenceGraphWorld::new("world");
    reference.read_only = true;
    reference.add_route("settlement", "market", 2, true);
    let mut k = AnimusKernel::new(KernelConfig::new("reference", 1));
    let mut a = AgentRecord::new("agent:a", "trader");
    a.world_entity = Some(RecordRef::new("world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.register_provider(Box::new(reference)).unwrap();
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "route:settlement>market".into(), predicate: "open".into(), value: false.into(), tick: 1, source: "world".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("route:settlement>market", "open").clone(), false.into(), "the belief is formed as before");
    assert!(k.belief_receipts.is_empty(), "nothing was put to a world that owns no beliefs");
}

/// Observation mode issues no belief update, neither the kernel's own request nor a host's (V-003). The actor
/// still learns.
#[test]
fn observation_mode_issues_no_belief_update() {
    let (world, mut k) = with_world("watching");
    k.cfg.deployment_mode = DeploymentMode::Observation;
    k.perception_rules.push(stock_rule(700));
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into(), "the actor still learns");
    assert!(world.submitted().is_empty());
    assert!(k.belief_receipts.is_empty(), "nothing was issued, so nothing came back");
    assert_eq!(k.request_belief_update("tiny:world", "agent:a", "market:1", "stock", 90.into(), 600, "rumour", "hearsay", "op:x").unwrap_err().code, ErrorCode::NotAuthorised);
    assert!(world.submitted().is_empty());
}

/// A belief an inference rule forms is put to the world with the rule as its source and `inference` as the
/// channel (addendum A6.2: inference proposes belief updates with provenance). The same rule firing again on
/// the same evidence changes nothing, and puts nothing.
#[test]
fn an_inferred_belief_is_put_to_the_world_with_the_rule_as_its_source() {
    let (world, mut k) = with_world("inferred");
    k.perception_rules.push(stock_rule(1000));
    k.inference_rules.push(InferenceRule {
        id: "infer:cheap".into(),
        premises: vec![("market:1".into(), "stock".into(), 120.into())],
        output_subject: "market:1".into(),
        output_predicate: "cheap".into(),
        output_value: true.into(),
        confidence_factor: 800,
    });
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].get("market:1", "cheap").clone(), true.into());
    // The observation and the inference are one actor's beliefs of one step: one command, one event (NEXUS 16),
    // each entry what the single command would carry.
    let entry = |subject: &str, predicate: &str, value: Value, confidence: i64, source: &str, channel: &str| {
        let mut r = belief_request("person:a", subject, predicate, value, confidence, source, channel);
        if let Value::Map(m) = &mut r {
            m.remove("holder");
        }
        r
    };
    assert_eq!(
        world.submitted(),
        vec![(
            "inferred:beliefs:agent:a:1".to_string(),
            Value::map([("holder", s("person:a")), ("beliefs", Value::List(vec![entry("market:1", "stock", 120.into(), 1000, "tiny:world", "example:stock"), entry("market:1", "cheap", true.into(), 800, "infer:cheap", "inference")]))])
        )]
    );
    assert_eq!(k.belief_receipts["inferred:beliefs:agent:a:1"].status, Status::Accepted, "the batch's receipt is recorded under its id");
    k.step(2, 100).unwrap();
    assert_eq!(world.submitted().len(), 1, "the same inference on the same evidence puts nothing");
}

// ----------------------------------------------- the world's committed belief is the actor's (A11)

fn held(k: &AnimusKernel, subject: &str, predicate: &str) -> animus::Belief {
    k.beliefs["agent:a"].belief(subject, predicate).unwrap().clone()
}

/// What the world commits about the holder rewrites the actor's belief (addendum A11): the value, the confidence
/// the world combined (850: a rumour at 500 corroborated by the actor's own sighting at 700), the sources, the
/// tick, and not inferred. The actor's own store does not move before the world commits. A belief the actor
/// never observed is taken up as the world has it; another holder's is not the actor's; one the actor may not
/// see, or that does not say what the belief now is, writes nothing.
#[test]
fn the_worlds_committed_belief_rewrites_the_actors_confidence_and_sources() {
    let (mut world, mut k) = with_world("corroborated");
    k.perception_rules.push(stock_rule(700));
    // The world already holds the belief, heard of at 500 from a rumour.
    world.seed("person:a", "market:1", "stock", 120.into(), 500, &["rumour"]);
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").confidence, held(&k, "market:1", "stock").sources.clone()), (700, BTreeSet::from(["tiny:world".to_string()])), "before the world speaks, the actor's own sighting");
    k.agents.get_mut("agent:a").unwrap().next_decision_tick = 50;

    // The world commits: the sighting corroborates the rumour to 850, and says so under the holder's policy.
    Advance::advance_to(&mut world, 1, 100).unwrap();
    assert_eq!(world.records()[0].confidence, 850);
    // The committed event, after the public one the actor saw.
    let committed = world.events();
    assert_eq!(committed[0].visibility, PUBLIC_POLICY);
    assert_eq!((committed[1].event_type.as_str(), committed[1].visibility.as_str(), committed[1].subject_ids.clone()), (world::BELIEF_UPDATED, world::belief_policy("person:a").as_str(), vec!["person:a".to_string(), "market:1".to_string()]));
    k.step(2, 100).unwrap();
    let b = held(&k, "market:1", "stock");
    assert_eq!(b.value, 120.into());
    assert_eq!(b.confidence, 850, "the world's word is final (A11)");
    assert_eq!(b.sources, BTreeSet::from(["rumour".to_string(), "tiny:world".to_string()]));
    assert_eq!((b.updated_tick, b.inferred), (1, false));
    assert!(k.filter_events(Some("agent:a"), Some(event::BELIEF_PROJECTED)).iter().any(|e| e.correlation_id == "market:1.stock" && e.reason_code == "CONFIRMED"), "the projection is logged (spec 19): the value held, the word is the world's");
    assert!(k.agents["agent:a"].next_decision_tick < 50, "a changed belief is a decision event (spec 13)");

    // A belief the actor never observed, which a world rule revises for the holder at tick 3: taken up as the
    // world has it, with the world's tick.
    Advance::advance_to(&mut world, 3, 100).unwrap();
    world.revise("person:a", "market:2", "stock", 50.into(), 900, &["ledger"]);
    k.step(3, 100).unwrap();
    let b = held(&k, "market:2", "stock");
    assert_eq!((b.value, b.confidence, b.sources, b.updated_tick), (50.into(), 900, BTreeSet::from(["ledger".to_string()]), 3));
    assert!(k.filter_events(Some("agent:a"), Some(event::BELIEF_PROJECTED)).iter().any(|e| e.correlation_id == "market:2.stock" && e.reason_code == "CHANGED"));

    // Another holder's belief is not this actor's.
    world.revise("person:z", "market:3", "stock", 7.into(), 100, &["gossip"]);
    k.step(4, 100).unwrap();
    assert!(k.beliefs["agent:a"].get("market:3", "stock").clone() == Value::Unknown);

    // One the actor may not see writes nothing: the same content under a policy nobody granted.
    let mut sealed = world.events().last().unwrap().clone();
    sealed.event_id = "tiny:ev:sealed".into();
    sealed.sequence = world.events().len() as u64 + 1;
    sealed.tick = 5;
    sealed.subject_ids = vec!["person:a".into(), "market:1".into()];
    sealed.payload = Value::map([("id", "belief:person:a:market:1:stock".into()), ("holder", "person:a".into()), ("subject", "market:1".into()), ("predicate", "stock".into()), ("value", 1.into()), ("confidence", 100.into()), ("sources", Value::List(vec!["sealed".into()]))]);
    sealed.visibility = "sealed".into();
    let mut silent = sealed.clone();
    world.push(sealed);
    k.step(5, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").value.clone(), held(&k, "market:1", "stock").confidence), (120.into(), 850));

    // One that does not say what the belief now is writes nothing.
    silent.event_id = "tiny:ev:silent".into();
    silent.sequence = world.events().len() as u64 + 1;
    silent.tick = 6;
    silent.visibility = world::belief_policy("person:a");
    silent.payload = Value::map([("id", "belief:person:a:market:1:stock".into()), ("holder", "person:a".into()), ("subject", "market:1".into()), ("predicate", "stock".into())]);
    world.push(silent);
    k.step(6, 100).unwrap();
    assert_eq!((held(&k, "market:1", "stock").value.clone(), held(&k, "market:1", "stock").confidence), (120.into(), 850));
}

/// In the same-tick profile, without a world of its own, the projection is written from the events the
/// composition delivers at B4, as the other projections are.
#[test]
fn in_the_same_tick_profile_the_projection_is_written_from_the_delivered_events() {
    let mut k = AnimusKernel::new(KernelConfig::new("same_tick", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    assert!(k.provider_mut("tiny:world").is_none(), "no world of its own");
    let ev = Event {
        event_id: "edict:ev:1".into(),
        source: "edict:world".into(),
        sequence: 1,
        tick: 1,
        event_type: world::BELIEF_UPDATED.into(),
        actor_id: None,
        subject_ids: vec!["person:a".into(), "market:1".into()],
        payload: Value::map([("id", "belief:person:a:market:1:stock".into()), ("holder", "person:a".into()), ("subject", "market:1".into()), ("predicate", "stock".into()), ("value", 40.into()), ("confidence", 650.into()), ("fact", "market:1".into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: world::belief_policy("person:a"),
        schema_version: 1,
    };
    DecisionCollector::observe_events(&mut k, &[ev.into()]).unwrap();
    assert_eq!(held(&k, "market:1", "stock").confidence, 650);
    // The payload of EDICT today carries no sources: the actor keeps what it had, and the rest is the world's.
    assert!(held(&k, "market:1", "stock").sources.is_empty());
}


// ------------------------------------------------------ the snapshot beside the stream (spec 6.3)

/// A kernel restored beside a world that already holds its actors' beliefs takes them up from the world's answer
/// to `SharedQuery::Beliefs` (spec 6.3: the snapshot beside the stream): when the world is registered after the
/// restore, when the restore follows the registration, and when an actor is created while such a world is
/// registered. The stream then resumes after the cursor the snapshot committed. The answer is the holder's belief
/// policy's: where the kernel's observer may not read it, nothing is written. A belief the actor holds that the
/// world does not list stays, and a world that owns no beliefs is asked nothing.
#[test]
fn a_kernel_restored_beside_its_world_takes_up_the_beliefs_the_world_holds() {
    let mut k = AnimusKernel::new(KernelConfig::new("beside", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.create_agent(AgentRecord::new("agent:own", "trader")).unwrap();
    let snapshot = k.export_snapshot();
    let world = BeliefWorld::new();
    world.seed("person:a", "market:1", "stock", 120.into(), 900, &["ledger"]);
    world.seed("person:a", "market:1", "open", true.into(), 1000, &["ledger", "watch"]);
    world.seed("person:z", "market:1", "stock", 99.into(), 100, &["gossip"]);

    // Restored first, then the world registered.
    let mut restored = AnimusKernel::new(KernelConfig::new("beside", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert!(restored.beliefs["agent:a"].is_empty());
    restored.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    let b = held(&restored, "market:1", "stock");
    assert_eq!((b.value, b.confidence, b.sources.clone(), b.inferred, b.updated_tick), (120.into(), 900, BTreeSet::from(["ledger".to_string()]), false, 0));
    assert_eq!(held(&restored, "market:1", "open").value, true.into());
    assert!(restored.beliefs["agent:own"].is_empty(), "an actor with no world entity has no beliefs in the world");

    // Registered first, then restored: the same, and the stream then resumes where the snapshot left it.
    let mut other = AnimusKernel::new(KernelConfig::new("beside", 1));
    other.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    other.restore_snapshot(&snapshot).unwrap();
    assert_eq!(other.beliefs["agent:a"].len(), 2);
    world.revise("person:a", "market:1", "stock", 130.into(), 950, &["ledger"]);
    other.start().unwrap();
    other.step(1, 100).unwrap();
    assert_eq!((held(&other, "market:1", "stock").value, held(&other, "market:1", "stock").confidence), (130.into(), 950), "what the world commits after the snapshot reaches the actor");

    // An actor created while such a world is registered takes up its beliefs too.
    other.create_agent(actor("agent:late", "z")).unwrap();
    assert_eq!(other.beliefs["agent:late"].get("market:1", "stock").clone(), 99.into());

    // A belief the actor holds that the world does not list stays: the world said nothing about it.
    let mut keeps = AnimusKernel::new(KernelConfig::new("beside", 1));
    keeps.restore_snapshot(&snapshot).unwrap();
    keeps.beliefs.get_mut("agent:a").unwrap().observe(Observation { recipient: "agent:a".into(), subject: "market:9".into(), predicate: "stock".into(), value: 1.into(), tick: 0, source: "self".into(), confidence: 500, expiry_tick: None, evidence: Value::Null });
    keeps.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    assert_eq!(keeps.beliefs["agent:a"].get("market:9", "stock").clone(), 1.into());
    assert_eq!(keeps.beliefs["agent:a"].len(), 3);

    // Where the kernel's observer may not read the holder's beliefs, the answer is empty and nothing is written.
    let mut blind = AnimusKernel::new(KernelConfig::new("beside", 1));
    blind.restore_snapshot(&snapshot).unwrap();
    blind.register_nexus_provider(Box::new(world.clone()), Observer::scoped("animus", &[PUBLIC_POLICY])).unwrap();
    assert!(blind.beliefs["agent:a"].is_empty());

    // A world that owns no beliefs is asked nothing.
    let mut facts = AnimusKernel::new(KernelConfig::new("beside", 1));
    facts.restore_snapshot(&snapshot).unwrap();
    facts.register_nexus_provider(Box::new(BeliefWorld::without_beliefs()), Observer::unrestricted("animus")).unwrap();
    assert!(facts.beliefs["agent:a"].is_empty());
}


/// In the composition profile (no world of the kernel's own: the composition drives it as a DecisionCollector) the
/// write path goes through the composition too. The families the world declares at B2 tell the kernel that the
/// world owns beliefs; each belief an actor forms or confirms is returned as an intent for B3, and the world's
/// receipt, handed back by the composition, is recorded (NEXUS §7, §9, §11).
#[test]
fn through_the_composition_the_world_declared_at_b2_receives_the_actors_beliefs_as_intents_at_b3() {
    let mut world = BeliefWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("composed", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.perception_rules.push(stock_rule(700));
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:composed".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:1", &slots, &[&world]).unwrap();
    let report = comp.step_tick(&mut world, Some(&mut k), None, &Observer::unrestricted("coord"), 1, 100).unwrap();
    let command = belief_command("composed", "agent:a", "market:1", "stock", 1);
    assert_eq!(world.submitted(), vec![(command.clone(), belief_request("person:a", "market:1", "stock", 120.into(), 700, "tiny:world", "example:stock"))], "the put reached the world at B3 as an intent");
    assert!(report.submitted_receipts.iter().any(|r| r.operation_id == command), "{:?}", report.submitted_receipts);
    assert_eq!(k.belief_receipts[&command].status, Status::Accepted, "the composition handed the world's receipt back");
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into(), "kept locally");
    // A world that owns no beliefs is put nothing (the kernel holds no provider of its own, so nothing is its own to put).
    let mut world = BeliefWorld::without_beliefs();
    let mut k = AnimusKernel::new(KernelConfig::new("composed2", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.perception_rules.push(stock_rule(700));
    let (event_type, subjects, payload) = stock_event();
    world.publish(&event_type, subjects, payload, PUBLIC_POLICY);
    k.start().unwrap();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:composed2".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:2", &slots, &[&world]).unwrap();
    comp.step_tick(&mut world, Some(&mut k), None, &Observer::unrestricted("coord"), 1, 100).unwrap();
    assert!(world.submitted().is_empty(), "nothing is put to a world that owns no beliefs");
    assert_eq!(k.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into(), "the actor still believes it");
}

/// The beliefs an actor forms in one step go to the world as one command, and what the world commits for them
/// comes back as one event (NEXUS 16: bulk, not a record at a time): two perception rules form two beliefs in one
/// tick, the world takes one `core:set_beliefs`, and its `beliefs.updated` rewrites both.
#[test]
fn beliefs_an_actor_forms_in_one_step_are_put_as_one_command_and_come_back_as_one_event() {
    let (world, mut k) = with_world("batched");
    k.perception_rules.push(stock_rule(700));
    let mut price = stock_rule(600);
    price.id = "example:price".into();
    price.event_type = "example:price".into();
    price.predicate = PerceptionSource::Literal("price".into());
    price.value = PerceptionSource::Payload("amount".into());
    k.perception_rules.push(price);
    world.publish("example:stock", vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", 120.into())]), PUBLIC_POLICY);
    world.publish("example:price", vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", 9.into())]), PUBLIC_POLICY);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let submitted = world.submitted();
    assert_eq!(submitted.len(), 1, "one command for the actor's two beliefs: {submitted:?}");
    assert_eq!(submitted[0].0, "batched:beliefs:agent:a:1");
    assert_eq!(submitted[0].1.get("holder").and_then(Value::as_str), Some("person:a"));
    let beliefs = submitted[0].1.get("beliefs").and_then(Value::as_list).unwrap();
    assert_eq!(beliefs.len(), 2);
    assert_eq!(k.belief_receipts["batched:beliefs:agent:a:1"].status, Status::Accepted);
    // The world's one event for both rewrites both (A11).
    let entry = |predicate: &str, value: Value| Value::map([("id", s(&format!("belief:person:a:market:1:{predicate}"))), ("holder", s("person:a")), ("subject", s("market:1")), ("predicate", s(predicate)), ("value", value), ("confidence", 900.into()), ("sources", Value::List(vec![s("tiny:world")]))]);
    world.publish("beliefs.updated", vec!["person:a"], Value::map([("holder", s("person:a")), ("beliefs", Value::List(vec![entry("stock", 120.into()), entry("price", 9.into())]))]), "belief:person:a");
    k.step(2, 100).unwrap();
    assert_eq!(held(&k, "market:1", "stock").confidence, 900);
    assert_eq!(held(&k, "market:1", "price").confidence, 900);
    assert_eq!(held(&k, "market:1", "price").value, 9.into());
}

/// Through the composition too: two beliefs formed in one collection leave as one `core:set_beliefs` intent at B3.
#[test]
fn through_the_composition_two_beliefs_of_one_actor_are_one_intent() {
    let mut world = BeliefWorld::new();
    let mut k = AnimusKernel::new(KernelConfig::new("batchedc", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.perception_rules.push(stock_rule(700));
    let mut price = stock_rule(600);
    price.id = "example:price".into();
    price.event_type = "example:price".into();
    price.predicate = PerceptionSource::Literal("price".into());
    k.perception_rules.push(price);
    world.publish("example:stock", vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", 120.into())]), PUBLIC_POLICY);
    world.publish("example:price", vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", 9.into())]), PUBLIC_POLICY);
    k.start().unwrap();
    let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:batchedc".into()), ..Slots::default() };
    let mut comp = Composition::new("sess:b", &slots, &[&world]).unwrap();
    comp.step_tick(&mut world, Some(&mut k), None, &Observer::unrestricted("coord"), 1, 100).unwrap();
    let submitted = world.submitted();
    assert_eq!(submitted.len(), 1, "{submitted:?}");
    assert_eq!(submitted[0].0, "batchedc:beliefs:agent:a:1");
    assert_eq!(k.belief_receipts["batchedc:beliefs:agent:a:1"].status, Status::Accepted);
}

fn estimate_rule() -> animus::LearningRule {
    animus::LearningRule::from_value(&nexus::json::parse(r#"{
        "id":"example:estimate", "event_type":"example:result", "subject":{"event_subject":true},
        "predicate":{"value":"estimate"}, "value":{"payload":"success"}, "recipients":{"payload":"to"},
        "rate":500, "initial":0
    }"#).unwrap()).unwrap()
}

#[test]
fn a_mixed_batch_keeps_the_first_ordinary_offer_and_final_estimate_in_place() {
    let (world, mut k) = with_world("mixed");
    k.perception_rules.push(stock_rule(700));
    k.learning_rules.push(estimate_rule());
    for (amount, success) in [(120_i64, true), (90, false)] {
        world.publish("example:stock", vec!["market:1"], Value::map([("market", "market:1".into()), ("amount", amount.into())]), PUBLIC_POLICY);
        world.publish("example:result", vec!["service:1"], Value::map([("success", success.into()), ("to", Value::List(vec!["agent:a".into()]))]), PUBLIC_POLICY);
    }
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let submitted = world.submitted();
    assert_eq!(submitted.len(), 1);
    let entries = submitted[0].1.get("beliefs").and_then(Value::as_list).unwrap();
    let values: Vec<_> = entries.iter().map(|e| e.get("proposition").unwrap().get("value").unwrap()).collect();
    assert_eq!(values, [&Value::Int(120), &Value::Int(250)]);
}

/// AN-V032 at the world boundary. Equal payloads can describe different experiences.
/// A fresh stream position carrying the same event id is a redelivery.
#[test]
fn the_world_gets_the_estimate_after_each_distinct_experience_once() {
    for (ids, expected) in [([1, 1, 1], 500), ([1, 2, 1], 750)] {
        let mut world = BeliefWorld::new();
        let mut k = AnimusKernel::new(KernelConfig::new("lessons", 1));
        k.create_agent(actor("agent:a", "a")).unwrap();
        k.learning_rules.push(estimate_rule());
        for id in ids {
            let payload = Value::map([("success", true.into()), ("to", Value::List(vec!["agent:a".into()]))]);
            world.publish("example:result", vec!["service:1"], payload, PUBLIC_POLICY);
            world.0.lock().unwrap().events.last_mut().unwrap().event_id = format!("tiny:ev:{id}");
        }
        k.start().unwrap();
        let slots = Slots { clock: "host:clock".into(), world: Some("tiny:world".into()), agency: Some("animus:lessons".into()), ..Slots::default() };
        let mut comp = Composition::new("sess:learning", &slots, &[&world]).unwrap();
        for tick in 1..=2 {
            comp.step_tick(&mut world, Some(&mut k), None, &Observer::unrestricted("coord"), tick, 100).unwrap();
            assert_eq!(k.beliefs["agent:a"].get("service:1", "estimate").clone(), expected.into(), "{ids:?} at {tick}");
        }
        assert_eq!(world.submitted().len(), 1);
        assert_eq!(world.records()[0].value, expected.into());
    }
}

fn s(x: &str) -> Value {
    x.into()
}

#[test]
fn typed_batch_obeys_holder_visibility_and_preserves_unknown_and_confidence() {
    let mut k = AnimusKernel::new(KernelConfig::new("typed", 1));
    k.create_agent(actor("agent:a", "a")).unwrap();
    k.create_agent(actor("agent:b", "b")).unwrap();
    k.start().unwrap();
    let wire = nexus::Wire::open(nexus::Labels::default());
    k.join(&wire);
    let mut event = Event {
        event_id: "commit:1".into(), event_type: world::BELIEFS_UPDATED.into(),
        sequence: 1, tick: 1, actor_id: None, subject_ids: vec!["person:a".into()],
        source: "tiny:world".into(), cause_event_ids: vec![], correlation_id: None,
        schema_version: 1, visibility: "belief:person:b".into(),
        payload: Value::map([
            ("holder", "person:a".into()),
            ("beliefs", Value::List(vec![Value::map([
                ("subject", "market:1".into()), ("predicate", "stock".into()),
                ("value", Value::Unknown), ("confidence", 1200.into()),
                ("sources", Value::List(vec!["eye".into()])),
            ])])),
        ]),
    };
    let msg = wire.event(&event);
    let field = wire.labels().find("beliefs").unwrap();
    assert!(wire.schemas(|s| msg.field(field, s).rows().is_some()));
    k.observe_typed(&[nexus::Shared::new(msg)], &wire).unwrap();
    assert!(k.beliefs["agent:a"].belief("market:1", "stock").is_none());
    event.sequence += 1;
    event.event_id = "commit:2".into();
    event.visibility = "belief:person:a".into();
    k.observe_typed(&[nexus::Shared::new(wire.event(&event))], &wire).unwrap();
    let belief = held(&k, "market:1", "stock");
    assert_eq!(belief.value, Value::Unknown);
    assert_eq!(belief.confidence, 1000);
    assert_eq!(belief.sources, BTreeSet::from(["eye".to_owned()]));
    assert!(k.beliefs["agent:b"].belief("market:1", "stock").is_none());
}
