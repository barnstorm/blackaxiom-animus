//! Use of episodic memory and of summaries of dealings with others (spec 8; addendum A8; AUTH-005; rule 3).
//!
//! Episodic memory is read: it goes to the decision point with each candidate, and it is saved and restored.
//! A relationship summary is a projection of what the world committed about the actor's own relationships: it is
//! written from committed events and changed only by asking the world through the provider contract (addendum
//! A8: the world owns relationships). Nothing here adds up or scores anything.

use animus::beliefs::Observation;
use animus::decision::{DecisionAnswer, DecisionRequest};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef, UtilityInput, UtilityTerm};
use animus::types::{AgentRecord, DeploymentMode};
use animus::vocabulary::world;
use animus::world_provider::{ProviderInfo, WorldSnapshot, WorldProvider};
use animus::GoapState;
use nexus::ownership::family;
use nexus::provider::{ProjectionPage, PUBLIC_POLICY, WITNESSED};
use nexus::{cap, Cursor, ErrorCode, Event, Frontier, Intent, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, SharedQuery, Status, Tick, Value};

/// The visibility NEXUS gives an event by who may see it: a change everyone may see is `public`; one only some
/// may see is `witnessed` and names them under `witnesses` (NEXUS §8).
fn visibility_of(visible_to: &Option<BTreeSet<String>>) -> String {
    match visible_to {
        None => PUBLIC_POLICY.to_string(),
        Some(_) => WITNESSED.to_string(),
    }
}

/// The event's payload as a witnessed event carries it: the given fields, and `witnesses` when only some may see it.
fn payload_of(fields: Value, visible_to: &Option<BTreeSet<String>>) -> Value {
    match visible_to {
        None => fields,
        Some(recipients) => {
            let mut m = fields.as_map().cloned().unwrap_or_default();
            m.insert("witnesses".into(), Value::List(recipients.iter().map(|r| Value::from(r.as_str())).collect()));
            Value::Map(m.into())
        }
    }
}
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn goal() -> GoalDef {
    let mut g = GoalDef {
        id: "goal:trade".into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent.stocked".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    };
    g.terms = vec![UtilityTerm { input: UtilityInput::Belief("merchant:1.worth".into()), weight: 1000 }];
    g
}

fn action() -> AgentActionDef {
    AgentActionDef {
        id: "trade".into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([("agent.stocked".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "worth".into(), equals: None, rank_by: None, also: vec![] }],
    }
}

/// A kernel with two traders: `agent:a` is `person:a` in the world, `agent:b` has no world entity of its own.
fn trade_kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("memory", 1));
    k.goals = vec![goal()];
    k.actions = vec![action()];
    let mut a = AgentRecord::new("agent:a", "trader");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.create_agent(AgentRecord::new("agent:b", "trader")).unwrap();
    k
}

fn dealt(recipient: &str, subject: &str, predicate: &str, value: Value, tick: Tick) -> Observation {
    Observation {
        recipient: recipient.into(),
        subject: subject.into(),
        predicate: predicate.into(),
        value,
        tick,
        source: "world".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::map([("event_type", "deal.settled".into()), ("rule", "perception:deal".into())]),
    }
}

/// What a cited belief or a remembered episode is about: its subject.
fn cited(values: &[Value]) -> Vec<String> {
    values.iter().filter_map(|v| v.get("subject").or_else(|| v.get("belief")).and_then(Value::as_str).map(str::to_string)).collect()
}

// ---------------------------------------------------------------------------------------- a world reached by contract

/// A world that is neither EDICT nor the reference world, reached only through `nexus::Provider`. It owns
/// relationships: it answers the shared relationship query, takes the world's own `core:set_dimension`, and
/// commits `relationship.dimension_changed` when the test lets it.
#[derive(Clone, Default)]
struct Dealings(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    events: Vec<Event>,
    /// `(from, to, dimension) -> value`: what the world holds.
    dimensions: BTreeMap<(String, String, String), i64>,
    /// Relationship updates taken but not yet committed.
    pending: Vec<(String, String, String, i64)>,
    submitted: Vec<(String, Value)>,
}

impl Dealings {
    fn frontier(&self) -> Frontier {
        let inner = self.0.lock().unwrap();
        Frontier { revision: Revision(format!("r{}", inner.dimensions.len())), cursor: inner.events.len() as u64, tick: 1_000_000 }
    }

    fn relationship_event(&self, from: &str, to: &str, dimension: &str, value: i64) {
        let mut inner = self.0.lock().unwrap();
        let seq = inner.events.len() as u64 + 1;
        // The shape the world's event has (EDICT's `relationship.dimension_changed`): the two parties are the
        // subjects, the dimension and the value the payload.
        inner.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick: 1,
            event_type: world::RELATIONSHIP_DIMENSION_CHANGED.into(),
            actor_id: None,
            subject_ids: vec![from.into(), to.into()],
            payload: Value::map([("dimension", dimension.into()), ("value", value.into())]),
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }

    /// Commits every relationship update taken since the last commit.
    fn commit(&self) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().pending);
        for (from, to, dimension, value) in pending {
            self.0.lock().unwrap().dimensions.insert((from.clone(), to.clone(), dimension.clone()), value);
            self.relationship_event(&from, &to, &dimension, value);
        }
    }

    fn submitted(&self) -> Vec<(String, Value)> {
        self.0.lock().unwrap().submitted.clone()
    }
}

impl Provider for Dealings {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![family::RELATIONSHIPS.into(), family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        let items = {
            let inner = self.0.lock().unwrap();
            match SharedQuery::try_from_value(q)?.expect("a shared query") {
                SharedQuery::Relationship { from, to, dimension } => {
                    inner.dimensions.get(&(from, to, dimension)).map(|v| vec![Value::map([("value", (*v).into())])]).unwrap_or_default()
                }
                _ => Vec::new(),
            }
        };
        Ok(ProjectionPage { frontier: self.frontier(), items })
    }
    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        let (events, next_cursor) = {
            let inner = self.0.lock().unwrap();
            (inner.events.iter().filter(|e| e.sequence > after).take(limit).filter(|e| o.may_read(&e.visibility) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect(), inner.events.len() as u64)
        };
        Ok(nexus::provider::EventPage { events, next_cursor, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        let mut inner = self.0.lock().unwrap();
        inner.submitted.push((intent.action_type.clone(), intent.parameters.clone()));
        if intent.action_type == world::SET_DIMENSION {
            let s = |k: &str| intent.parameters.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let value = intent.parameters.get("value").and_then(Value::as_int).unwrap_or(0);
            inner.pending.push((s("from"), s("to"), s("dimension"), value));
            Ok(Receipt::new(&intent.operation_id, Status::Queued))
        } else {
            Ok(Receipt::rejected(&intent.operation_id, &nexus::NexusError::new(ErrorCode::Unsupported, "not taken")))
        }
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        Ok(Receipt::new(operation_id, Status::Queued))
    }
}

// --------------------------------------------------------------------------------------------- memory is kept

#[test]
fn episodic_memory_is_saved_and_restored_and_stays_bounded() {
    let mut k = trade_kernel();
    for i in 0..70 {
        k.push_observation(dealt("agent:a", &format!("stall:{i}"), "open", true.into(), 0)).unwrap();
    }
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let episodes = &k.beliefs["agent:a"].episodes();
    assert_eq!(episodes.len(), 64, "episodic memory is bounded");
    assert_eq!(episodes.first().unwrap().subject, "stall:6", "the oldest are dropped first");
    assert_eq!(episodes.last().unwrap().subject, "stall:69");
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("memory", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(restored.beliefs["agent:a"].episodes(), k.beliefs["agent:a"].episodes(), "memory is in the snapshot");
    assert_eq!(restored.beliefs["agent:b"].episode_count(), 0);
    assert_eq!(restored.state_hash(), k.state_hash(), "memory is part of the canonical state");
}

#[test]
fn a_snapshot_written_before_memory_was_saved_still_loads() {
    let mut k = trade_kernel();
    k.push_observation(dealt("agent:a", "merchant:1", "worth", 400.into(), 0)).unwrap();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].episode_count(), 1);
    let Value::Map(mut top) = k.export_snapshot() else { unreachable!() };
    {
        let Value::Map(body) = top.get_mut("body").unwrap() else { unreachable!() };
        let Value::Map(state) = body.get_mut("state").unwrap() else { unreachable!() };
        let Value::Map(beliefs) = state.get_mut("beliefs").unwrap() else { unreachable!() };
        for store in beliefs.values_mut() {
            let Value::Map(m) = store else { unreachable!() };
            m.remove("episodes");
        }
    }
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
    let mut old = AnimusKernel::new(KernelConfig::new("memory", 1));
    old.restore_snapshot(&Value::Map(top)).unwrap();
    assert_eq!(old.beliefs["agent:a"].episode_count(), 0, "a snapshot from before has no memory, and loads");
    assert_eq!(old.beliefs["agent:a"].get("merchant:1", "worth"), 400.into(), "its beliefs are intact");
}

// -------------------------------------------------------------------------- relationship summaries are a projection

#[test]
fn relationship_summaries_follow_what_the_world_commits_about_the_actor() {
    let world = Dealings::default();
    let mut k = trade_kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    // The world commits: a's trust in merchant:1, the merchant's fear of a, a stranger's trust, and b's trust.
    world.relationship_event("person:a", "merchant:1", "trust", 700);
    world.relationship_event("merchant:1", "person:a", "fear", 100);
    world.relationship_event("person:x", "merchant:1", "trust", 500);
    world.relationship_event("agent:b", "merchant:1", "trust", 50);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:1.trust"), Some(&700), "the actor's own dimension, as the world committed it");
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:1.fear"), None, "what others feel about the actor is not its summary");
    assert_eq!(k.beliefs["agent:a"].relationships.len(), 1, "a stranger's relationship is nobody's summary here");
    assert_eq!(k.beliefs["agent:b"].relationships.get("merchant:1.trust"), Some(&50), "an actor with no world entity is its own entity");
    // The projection follows a later change, and nothing else moves it.
    world.relationship_event("person:a", "merchant:1", "trust", 300);
    k.step(2, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:1.trust"), Some(&300));
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("memory", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(restored.beliefs["agent:a"].relationships, k.beliefs["agent:a"].relationships, "summaries are durable");
}

/// A provider that only reports the events a test hands it.
struct Events(Vec<Event>);

impl WorldProvider for Events {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![family::RELATIONSHIPS.into()] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "0".into(), cursor: 0, watermark: 1_000_000, facts: vec![] })
    }
    fn watermark(&self) -> Tick {
        1_000_000
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        Ok(self.0.iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }
    fn query(&self, _query: &Value) -> Result<Value> {
        Ok(Value::Null)
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> Result<Receipt> {
        Err(nexus::NexusError::new(ErrorCode::Unsupported, "read only"))
    }
    fn status(&self, command_id: &str) -> Result<Receipt> {
        Err(nexus::NexusError::new(ErrorCode::UnknownReference, command_id))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(Events(self.0.clone()))
    }
}

#[test]
fn a_dealing_the_actor_may_not_see_does_not_touch_its_summary() {
    let mut k = trade_kernel();
    let change = |sequence: u64, from: &str, to: &str, visible_to: Option<BTreeSet<String>>| Event {
        event_id: format!("world:event:{sequence}"),
        source: "world".into(),
        sequence,
        tick: 1,
        event_type: world::RELATIONSHIP_DIMENSION_CHANGED.into(),
        actor_id: None,
        subject_ids: vec![from.into(), to.into()],
        payload: payload_of(Value::map([("dimension", "grudge".into()), ("value", 900.into())]), &visible_to),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: visibility_of(&visible_to),
        schema_version: 1,
    };
    let events = vec![
        change(1, "person:a", "merchant:2", Some(BTreeSet::from(["merchant:2".to_string()]))),
        change(2, "person:a", "merchant:3", None),
    ];
    k.register_provider(Box::new(Events(events))).unwrap();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:2.grudge"), None, "a concealed dealing is not the actor's to learn from (A8)");
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:3.grudge"), Some(&900), "a public one is");
}

// ---------------------------------------------------------------- the world is asked, and the summary follows

#[test]
fn a_relationship_update_is_asked_of_the_world_and_the_summary_follows_its_commit() {
    let world = Dealings::default();
    let mut k = trade_kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    let r = k.request_relationship_update("tiny:world", "agent:a", "merchant:1", "trust", 900, "op:rel:1").unwrap();
    assert_eq!(r.status, Status::Queued);
    assert_eq!(
        world.submitted(),
        vec![(
            world::SET_DIMENSION.into(),
            Value::map([("from", "person:a".into()), ("to", "merchant:1".into()), ("dimension", "trust".into()), ("value", 900.into())])
        )],
        "the world's own action, with the actor's world entity"
    );
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:1.trust"), None, "a request is not a local copy: the summary waits for the world");
    world.commit();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:a"].relationships.get("merchant:1.trust"), Some(&900), "and follows the commit");

    // An actor with no world entity asks under its own id.
    k.request_relationship_update("tiny:world", "agent:b", "merchant:1", "trust", 100, "op:rel:2").unwrap();
    assert_eq!(world.submitted()[1].1.get("from"), Some(&"agent:b".into()));

    // Unknown provider or actor: refused. Observation mode: no state-changing command leaves (V-003).
    assert_eq!(k.request_relationship_update("nowhere", "agent:a", "merchant:1", "trust", 1, "op:x").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_relationship_update("tiny:world", "agent:nobody", "merchant:1", "trust", 1, "op:y").unwrap_err().code, ErrorCode::UnknownReference);
    k.cfg.deployment_mode = DeploymentMode::Observation;
    assert_eq!(k.request_relationship_update("tiny:world", "agent:a", "merchant:1", "trust", 1, "op:z").unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(world.submitted().len(), 2);
}

// --------------------------------------------------------------------- memory and summaries inform the choice

#[test]
fn memory_and_summaries_go_to_the_decision_point_with_the_candidates() {
    let world = Dealings::default();
    let mut k = trade_kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    world.relationship_event("person:a", "merchant:1", "trust", 700);
    k.push_observation(dealt("agent:a", "merchant:1", "worth", 400.into(), 0)).unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        log.borrow_mut().push(req.clone());
        req.default_answer()
    });
    k.start().unwrap();
    k.step(1, 100).unwrap();

    let log = seen.borrow();
    let summaries: BTreeMap<String, i64> = BTreeMap::from([("merchant:1.trust".to_string(), 700)]);
    let select = log.iter().find_map(|r| match r {
        DecisionRequest::SelectGoal { agent_id, candidates, relationships, .. } if agent_id == "agent:a" => Some((candidates.clone(), relationships.clone())),
        _ => None,
    });
    let (candidates, relationships) = select.expect("the goal choice was put to the point");
    assert_eq!(relationships, summaries, "what the actor knows of its dealings goes with the choice");
    assert_eq!(candidates[0].goal_id, "goal:trade");
    assert_eq!(cited(&candidates[0].beliefs), vec!["merchant:1.worth"], "the belief the goal rests on");
    assert_eq!(cited(&candidates[0].memory), vec!["merchant:1"], "and what the actor remembers behind it");
    assert_eq!(candidates[0].memory[0].get("evidence").and_then(|e| e.get("event_type")), Some(&"deal.settled".into()), "memory keeps where it came from");
    assert_eq!(candidates[0].memory[0].get("source"), Some(&"world".into()));

    let next = log.iter().find_map(|r| match r {
        DecisionRequest::NextAction { agent_id, candidates, relationships, .. } if agent_id == "agent:a" => Some((candidates.clone(), relationships.clone())),
        _ => None,
    });
    let (candidates, relationships) = next.expect("the action choice was put to the point");
    assert_eq!(relationships, summaries);
    assert_eq!(candidates[0].step, "trade?target=merchant:1");
    assert_eq!(cited(&candidates[0].beliefs), vec!["merchant:1.worth"], "what the actor believes of the step's target");
    assert_eq!(cited(&candidates[0].memory), vec!["merchant:1"], "and what it remembers of it");
    // As data for a host that reads none of the kernel's types.
    let v = log.iter().find(|r| matches!(r, DecisionRequest::NextAction { .. })).unwrap().to_value();
    let first = &v.get("candidates").and_then(Value::as_list).unwrap()[0];
    assert_eq!(first.get("step").and_then(Value::as_str), Some("trade?target=merchant:1"));
    assert_eq!(first.get("memory").and_then(Value::as_list).map(|l| l.len()), Some(1));
    assert_eq!(v.get("relationships").and_then(|r| r.get("merchant:1.trust")).and_then(Value::as_int), Some(700));
}

/// A host that decides by memory: it takes the first goal none of whose cited beliefs rests on a rumour. The
/// kernel steps with the answer; it computes nothing.
#[test]
fn a_host_answers_from_memory_and_the_kernel_steps_with_it() {
    let mut k = trade_kernel();
    let mut rumour = goal();
    rumour.id = "goal:rumour".into();
    rumour.terms = vec![UtilityTerm { input: UtilityInput::Belief("market:2.worth".into()), weight: 2000 }];
    k.goals.push(rumour);
    k.push_observation(dealt("agent:a", "merchant:1", "worth", 400.into(), 0)).unwrap();
    let mut hearsay = Observation { recipient: "agent:a".into(), subject: "market:2".into(), predicate: "worth".into(), value: 900.into(), tick: 0, source: "gossip".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null };
    hearsay.evidence = Value::map([("event_type", "rumour".into())]);
    k.push_observation(hearsay).unwrap();
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::SelectGoal { candidates, .. } => {
            let i = candidates.iter().position(|c| c.memory.iter().all(|m| m.get("evidence").and_then(|e| e.get("event_type")) != Some(&"rumour".into())));
            i.map_or(DecisionAnswer::Decline, DecisionAnswer::Choose)
        }
        DecisionRequest::NextAction { .. } => DecisionAnswer::Choose(0),
        DecisionRequest::Narrative { .. } | DecisionRequest::Assignment { .. } | DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
    });
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:trade"), "the goal resting on what was seen, not the one resting on rumour");
    assert!(k.filter_events(None, Some(animus::vocabulary::event::GOAL_SELECTED)).iter().any(|e| e.reason_code == "HOST"));
}
