//! BA-CAR-001 AN-02.T3: "Invalid or stale bindings do not mutate the world." Spec 4.3: "Use optimistic concurrency
//! for ordinary operations. Include expected revisions in commands. On a conflict, return the current revision and a
//! conflict code. Re-read the necessary facts. Revalidate the action. Replan only when necessary"; spec 11.1 puts
//! `expected_revisions` in the intent envelope; spec 18: "Revision conflict | Refresh facts and revalidate".
//!
//! The kernel names, in each intent of a plan step, the revision of every world the step's facts came from, as it last
//! read that world (`nexus::Intent::expected_revisions`, by the world's instance id). The world here is not EDICT and
//! not ANIMUS's reference world: it compares the revision it is expected at with its own, as the contract says a
//! provider does, and refuses a stale command with `RevisionConflict`, changing nothing.

use animus::beliefs::{PerceptionRecipients, PerceptionRule, PerceptionSource};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::nexus_world::NexusWorld;
use animus::types::{ActionIntent, ActionOutcome, AgentRecord, IntentStatus};
use animus::vocabulary::event;
use animus::GoapState;
use nexus::provider::{EventPage, ProjectionPage};
use nexus::{cap, Cursor, DecisionCollector, ErrorCode, Event, Frontier, Intent, NexusError, Observer, Provider, Receipt, Result, Revision, ServiceDescriptor, SharedQuery, Status, Tick, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

const WORLD: &str = "keep:world";

/// A world of facts with one revision for its whole state, moved by every change it commits.
#[derive(Default)]
struct KeepInner {
    rev: u64,
    tick: Tick,
    facts: BTreeMap<(String, String), Value>,
    events: Vec<Event>,
    refused: Vec<String>,
    done: Vec<String>,
}

impl KeepInner {
    fn revision(&self) -> String {
        format!("r{}", self.rev)
    }
    fn frontier(&self) -> Frontier {
        Frontier { revision: Revision(self.revision()), cursor: self.events.len() as u64, tick: self.tick }
    }
    /// Commits a change to one fact: the revision moves and the journal says so, publicly.
    fn set(&mut self, subject: &str, predicate: &str, value: Value) {
        self.rev += 1;
        self.facts.insert((subject.into(), predicate.into()), value.clone());
        let seq = self.events.len() as u64 + 1;
        self.events.push(Event {
            event_id: format!("keep:ev:{seq}"),
            source: WORLD.into(),
            sequence: seq,
            tick: self.tick,
            event_type: "keep.changed".into(),
            actor_id: Some(subject.into()),
            subject_ids: vec![],
            payload: Value::map([("predicate", predicate.into()), ("value", value)]),
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }
    /// What the world does with a command: a stale one is refused with nothing changed; `action:calm` quiets its target.
    fn take(&mut self, intent: &Intent) -> Receipt {
        if let Some(expected) = intent.expected_revisions.get(WORLD) {
            if expected != &self.revision() {
                self.refused.push(intent.operation_id.clone());
                let e = NexusError::new(ErrorCode::RevisionConflict, format!("expected {expected}, the world is at {}", self.revision()));
                let mut r = Receipt::rejected(&intent.operation_id, &e);
                r.authority_revision = Some(self.revision());
                return r;
            }
        }
        if intent.action_type == "action:calm" {
            let target = intent.parameters.get("target").and_then(Value::as_str).unwrap().to_string();
            self.set(&target, "restless", false.into());
        }
        self.done.push(intent.operation_id.clone());
        Receipt::new(&intent.operation_id, Status::Completed)
    }
}

#[derive(Clone, Default)]
struct Keep(Rc<RefCell<KeepInner>>);

impl Provider for Keep {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(WORLD, "keep_world", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.0.borrow().frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        let w = self.0.borrow();
        let items = match SharedQuery::try_from_value(q)? {
            Some(SharedQuery::Facts { subject, predicate }) => w
                .facts
                .iter()
                .filter(|((s, p), _)| subject.as_deref().map_or(true, |x| x == s) && predicate.as_deref().map_or(true, |x| x == p))
                .map(|((s, p), v)| nexus::Fact::new(s, p, v.clone(), w.tick, &w.revision(), WORLD).to_value())
                .collect(),
            _ => vec![],
        };
        Ok(ProjectionPage { frontier: w.frontier(), items })
    }
    fn read_events(&self, _scope: &str, after: Cursor, _through: Option<Cursor>, _filter: &nexus::EventFilter, _o: &Observer, limit: usize) -> Result<EventPage> {
        let w = self.0.borrow();
        let events: Vec<Event> = w.events.iter().filter(|e| e.sequence > after).take(limit).cloned().collect();
        let next_cursor = events.last().map_or(after.max(0), |e| e.sequence);
        Ok(EventPage { events: events.into_iter().map(Into::into).collect(), next_cursor, frontier: w.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        Ok(self.0.borrow_mut().take(intent))
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

/// A keeper that calms one restless place nobody guards: one action definition, bound to a place it believes in.
fn keeper(name: &str) -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new(name, 4));
    k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
    // What the keeper learns from the world's journal: the fact an event names, for whoever may see it.
    k.perception_rules.push(PerceptionRule {
        id: "perception:keep".into(),
        event_type: "keep.changed".into(),
        subject: PerceptionSource::EventSubject,
        predicate: PerceptionSource::Payload("predicate".into()),
        value: PerceptionSource::Payload("value".into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: vec![],
        repeat: Default::default(),
    });
    k.actions = vec![AgentActionDef {
        id: "action:calm".into(),
        preconditions: GoapState::from([("{target}.restless".into(), true.into())]),
        predicted_effects: GoapState::from([("{target}.restless".into(), false.into()), ("agent:1.calmed".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "restless".into(), equals: Some(true.into()), rank_by: None, also: vec![("guarded".into(), false.into())] }],
    }];
    k.goals = vec![GoalDef {
        id: "goal:calm".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent:1.calmed".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }];
    k
}

/// An empty world whose journal is complete through tick 100: a kernel that waits on its watermark may step to there.
fn empty_world() -> Keep {
    let w = Keep::default();
    w.0.borrow_mut().tick = 100;
    w
}

/// Two restless places, neither guarded: four committed changes, revision r4.
fn populate(w: &Keep) {
    let mut i = w.0.borrow_mut();
    for place in ["place:a", "place:b"] {
        i.set(place, "restless", true.into());
        i.set(place, "guarded", false.into());
    }
}

fn world() -> Keep {
    let w = empty_world();
    populate(&w);
    w
}

fn facts(w: &Keep) -> (String, BTreeMap<(String, String), Value>, usize) {
    let i = w.0.borrow();
    (i.revision(), i.facts.clone(), i.events.len())
}

/// The intent an executor submits for the kernel's intent: the envelope as spec 11.1 gives it.
fn command(i: &ActionIntent) -> Intent {
    Intent {
        operation_id: i.intent_id.clone(),
        issuer_id: "executor:keep".into(),
        actor_ref: Some(i.agent_id.clone()),
        action_type: i.action_type.clone(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: i.expected_revisions.clone(),
        execution_epoch: Some(i.execution_epoch),
        parameters: i.parameters.clone(),
    }
}

fn rejections(k: &AnimusKernel) -> Vec<(String, Option<Value>)> {
    k.filter_events(Some("agent:1"), Some(event::PLAN_REJECTED)).iter().map(|e| (e.reason_code.clone(), e.detail.get("step").cloned())).collect()
}

/// Through the composition's contract (NEXUS §11): the kernel reads the world at B2 and returns its intent naming the
/// revision it read; the world moves (a guard arrives at the place) before the intent is submitted; the world refuses
/// it (`RevisionConflict`) and nothing in the world changes. The receipt reaches the kernel; the step does not cool
/// down. At the next collection the keeper re-reads the world, the bound step no longer holds (the place is guarded),
/// and it replans to the other place, under the revision it now read, which the world takes.
#[test]
fn a_step_grounded_on_a_world_that_moved_is_refused_by_the_world_and_the_actor_replans() {
    let w = world();
    let mut k = keeper("rev:composition");
    k.start().unwrap();
    let observer = Observer::unrestricted("animus");

    let intents = DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &w, &observer, 100).unwrap();
    DecisionCollector::commit_decisions(&mut k, "tx:1").unwrap();
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].parameters.get("target"), Some(&"place:a".into()));
    assert_eq!(intents[0].expected_revisions, BTreeMap::from([(WORLD.to_string(), "r4".to_string())]), "the intent names the revision its binding was grounded on");
    assert_eq!(k.intents[&intents[0].operation_id].expected_revisions, intents[0].expected_revisions, "and the kernel's journal holds it");

    // Before the step runs, a guard arrives at place a: the world's revision moves.
    w.0.borrow_mut().set("place:a", "guarded", true.into());
    let before = facts(&w);
    let mut world_side = w.clone();
    let receipt = world_side.submit(&intents[0]).unwrap();
    assert_eq!((receipt.status, receipt.code), (Status::Rejected, Some(ErrorCode::RevisionConflict)));
    assert_eq!(facts(&w), before, "the stale binding changed nothing in the world");
    assert_eq!(w.0.borrow().facts[&("place:a".to_string(), "restless".to_string())], Value::Bool(true));

    DecisionCollector::apply_outcome(&mut k, &receipt).unwrap();
    let id = &intents[0].operation_id;
    assert_eq!(k.intents[id].status, IntentStatus::Rejected);
    assert!(k.filter_events(Some("agent:1"), Some(event::ACTION_COOLDOWN)).is_empty(), "a revision conflict is not a refusal of the step: no cooldown");

    // The next collection re-reads the world and revalidates the step before anything goes out.
    let mut sent: Vec<Intent> = Vec::new();
    for tick in 2..=4 {
        let tx = format!("tx:{tick}");
        sent = DecisionCollector::collect_decisions(&mut k, &tx, tick, &w, &observer, 100).unwrap();
        DecisionCollector::commit_decisions(&mut k, &tx).unwrap();
        if !sent.is_empty() {
            break;
        }
    }
    assert_eq!(k.beliefs["agent:1"].get("place:a", "guarded"), &Value::Bool(true), "the keeper re-read the world");
    assert!(rejections(&k).contains(&("UNBELIEVED_BINDING".to_string(), Some("action:calm?target=place:a".into()))), "the stale binding was revalidated and dropped: {:?}", rejections(&k));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].parameters.get("target"), Some(&"place:b".into()), "the keeper replanned to the place it may still calm");
    assert_eq!(sent[0].expected_revisions, BTreeMap::from([(WORLD.to_string(), "r5".to_string())]), "under the revision it now read");
    let receipt = world_side.submit(&sent[0]).unwrap();
    assert_eq!(receipt.status, Status::Completed);
    assert_eq!(w.0.borrow().facts[&("place:b".to_string(), "restless".to_string())], Value::Bool(false));
    assert_eq!(w.0.borrow().facts[&("place:a".to_string(), "restless".to_string())], Value::Bool(true), "place a was never touched");
    assert_eq!(w.0.borrow().refused, vec![id.clone()]);
}

/// A kernel with a world of its own (`NexusWorld`), whose intents an executor carries out: the intent the kernel
/// dispatches names the revision of the world it polled. The world moves on something the step does not rest on before
/// the executor submits it: the world refuses it with nothing changed, the executor reports the refusal, and the keeper
/// re-reads, revalidates and sends the same step again under the new revision, without replanning (spec 4.3: "Replan
/// only when necessary"). A step that rests on nothing a world said names no revision.
#[test]
fn a_kernel_with_its_own_world_revalidates_after_a_conflict_and_sends_the_same_step_again() {
    let w = empty_world();
    let mut k = keeper("rev:own");
    // The kernel reads a world it registers from the world's head on (spec 6.3); what the world commits after reaches it.
    k.register_provider(Box::new(NexusWorld::new(Box::new(w.clone()), Observer::unrestricted("animus")))).unwrap();
    populate(&w);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let first = k.take_dispatched();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].parameters.get("target"), Some(&"place:a".into()));
    assert_eq!(first[0].expected_revisions, BTreeMap::from([(WORLD.to_string(), "r4".to_string())]));
    let plan_before = k.plans["agent:1"].clone();

    // Something the step does not rest on changes: the whole world's revision moves all the same.
    w.0.borrow_mut().set("place:c", "restless", false.into());
    let before = facts(&w);
    let mut world_side = w.clone();
    let receipt = world_side.submit(&command(&first[0])).unwrap();
    assert_eq!((receipt.status, receipt.code), (Status::Rejected, Some(ErrorCode::RevisionConflict)));
    assert_eq!(facts(&w), before, "nothing changed in the world");
    let reason = receipt.code.unwrap().as_str().to_string();
    assert!(k.apply_outcome(ActionOutcome { intent_id: first[0].intent_id.clone(), outcome_id: "refused:1".into(), status: IntentStatus::Rejected, completion_tick: 1, effects: Value::Null, event_refs: vec![], reason_code: reason }).unwrap());
    assert!(k.plans["agent:1"].valid, "the plan stands until the step is revalidated");

    k.step(2, 100).unwrap();
    let again = k.take_dispatched();
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!((again[0].action_type.as_str(), again[0].parameters.get("target")), ("action:calm", Some(&"place:a".into())), "the same step, revalidated");
    assert_ne!(again[0].intent_id, first[0].intent_id, "a new intent: the refused one is closed");
    assert_eq!(again[0].expected_revisions, BTreeMap::from([(WORLD.to_string(), "r5".to_string())]), "under the revision the kernel re-read");
    assert_eq!(k.plans["agent:1"].steps, plan_before.steps, "no replanning was needed");
    assert!(rejections(&k).is_empty(), "{:?}", rejections(&k));
    assert_eq!(world_side.submit(&command(&again[0])).unwrap().status, Status::Completed);
    assert_eq!(w.0.borrow().facts[&("place:a".to_string(), "restless".to_string())], Value::Bool(false));

    // A keeper told by a scout, not by any world, names no world's revision.
    let mut told = keeper("rev:told");
    for (subject, predicate, value) in [("place:a", "restless", true), ("place:a", "guarded", false)] {
        told.push_observation(animus::beliefs::Observation { recipient: "agent:1".into(), subject: subject.into(), predicate: predicate.into(), value: value.into(), tick: 0, source: "scout".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    }
    told.start().unwrap();
    told.step(1, 100).unwrap();
    let out = told.take_dispatched();
    assert_eq!(out.len(), 1);
    assert!(out[0].expected_revisions.is_empty(), "{:?}", out[0].expected_revisions);
}

/// The revision is read at each decision point, not saved: a snapshot holds none, so the route by which a kernel's
/// events came (read at B2, or handed over at B4) leaves no trace in its state, and a restored kernel names the
/// revision it reads at its next collection, which here is a world that moved while the kernel was saved.
#[test]
fn a_restored_kernel_names_the_revision_it_reads_after_the_load() {
    let w = world();
    let mut k = keeper("rev:save");
    k.start().unwrap();
    let observer = Observer::unrestricted("animus");
    // The saved kernel has no goal loaded, so it reads the world and decides nothing; the restored one loads the goal.
    k.goals.clear();
    assert!(DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &w, &observer, 100).unwrap().is_empty());
    DecisionCollector::commit_decisions(&mut k, "tx:1").unwrap();
    let snap = k.export_snapshot();
    let body = snap.get("body").unwrap();
    assert!(body.get("provider_revisions").is_none() && body.get("pending_revisions").is_none(), "nothing of the revisions read is saved");

    let mut r = keeper("rev:save");
    r.restore_snapshot(&snap).unwrap();
    assert_eq!(r.beliefs["agent:1"].get("place:a", "restless"), &Value::Bool(true), "the beliefs the world gave are restored");
    r.start().unwrap();
    // While the kernel was saved, the world moved on something the step does not rest on.
    w.0.borrow_mut().set("place:c", "restless", false.into());
    let sent = DecisionCollector::collect_decisions(&mut r, "tx:2", 2, &w, &observer, 100).unwrap();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].expected_revisions, BTreeMap::from([(WORLD.to_string(), "r5".to_string())]), "the revision read after the load");
    assert_eq!(w.clone().submit(&sent[0]).unwrap().status, Status::Completed);
}

/// What the kernel read but could not yet perceive (its observation queue had no room, spec 13) is not yet in its
/// actors' beliefs, so the world's revision at that head is not what they were grounded on, and no revision the kernel
/// could name is the one its beliefs hold: a step resting on that world's facts waits. Once the carried events are
/// perceived, the step goes out naming the revision read.
#[test]
fn a_revision_read_while_events_are_carried_waits_until_they_are_perceived() {
    let w = world();
    let mut k = keeper("rev:carried");
    k.cfg.max_queue_depth = 1;
    k.start().unwrap();
    let observer = Observer::unrestricted("animus");
    let mut tick = 1;
    let mut carried_seen = false;
    let mut sent: Vec<Intent> = Vec::new();
    while sent.is_empty() && tick <= 10 {
        let tx = format!("tx:{tick}");
        sent = DecisionCollector::collect_decisions(&mut k, &tx, tick, &w, &observer, 100).unwrap();
        DecisionCollector::commit_decisions(&mut k, &tx).unwrap();
        if k.deferred_events() > 0 {
            carried_seen = true;
            assert!(sent.is_empty(), "no step resting on the world goes out while its events are carried: {sent:?}");
        }
        tick += 1;
    }
    assert!(carried_seen, "the queue bound made the kernel carry events");
    assert_eq!(k.deferred_events(), 0);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].expected_revisions, BTreeMap::from([(WORLD.to_string(), "r4".to_string())]));
}

/// An actor's own action a host submits through the provider contract (`Provider::submit`, spec 11.1: the intent
/// envelope carries `expected_revisions`) keeps the revisions the host names: the kernel's journal holds them, and the
/// intent the composition collects and the one an executor is handed (`take_dispatched`, which `al_step` writes for
/// `al_poll`) carry them on. The world moves before the intent reaches it and refuses the stale binding with
/// `RevisionConflict`, changing nothing. A submission that names no revision carries none, and the world takes it.
#[test]
fn an_intent_a_host_submits_keeps_the_revisions_it_names_and_the_world_refuses_it_when_stale() {
    let w = world();
    let mut k = keeper("rev:submitted");
    // The kernel decides nothing of its own here: every intent that leaves it is the host's submission.
    k.goals.clear();
    k.start().unwrap();
    let observer = Observer::unrestricted("animus");
    let named = BTreeMap::from([(WORLD.to_string(), "r4".to_string())]);
    let calm = |op: &str, revisions: BTreeMap<String, String>| Intent {
        operation_id: op.into(),
        issuer_id: "host".into(),
        actor_ref: Some("agent:1".into()),
        action_type: "action:calm".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: revisions,
        execution_epoch: Some(1), // under the actor's lease (spec 12.2)
        parameters: Value::map([("target", "place:a".into())]),
    };

    let r = Provider::submit(&mut k, &calm("op:host:calm", named.clone())).unwrap();
    assert_eq!(r.status, Status::Accepted, "{r:?}");
    assert_eq!(k.intents["op:host:calm"].expected_revisions, named, "the kernel's journal intent holds the revisions the host named");

    let intents = DecisionCollector::collect_decisions(&mut k, "tx:1", 1, &w, &observer, 100).unwrap();
    DecisionCollector::commit_decisions(&mut k, "tx:1").unwrap();
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].operation_id, "op:host:calm");
    assert_eq!(intents[0].expected_revisions, named, "the collected intent carries them to the world");

    // Before the intent reaches the world, a guard arrives at place a: the world moves to r5.
    w.0.borrow_mut().set("place:a", "guarded", true.into());
    let before = facts(&w);
    assert_eq!(before.0, "r5");
    let mut world_side = w.clone();
    let receipt = world_side.submit(&intents[0]).unwrap();
    assert_eq!((receipt.status, receipt.code), (Status::Rejected, Some(ErrorCode::RevisionConflict)));
    assert_eq!(facts(&w), before, "the stale binding changed nothing in the world");
    assert_eq!(w.0.borrow().facts[&("place:a".to_string(), "restless".to_string())], Value::Bool(true));
    DecisionCollector::apply_outcome(&mut k, &receipt).unwrap();
    assert_eq!(k.intents["op:host:calm"].status, IntentStatus::Rejected);

    // A submission that names no revision carries none, and a world that is not asked for one takes it.
    let r = Provider::submit(&mut k, &calm("op:host:calm:2", BTreeMap::new())).unwrap();
    assert_eq!(r.status, Status::Accepted, "{r:?}");
    assert!(k.intents["op:host:calm:2"].expected_revisions.is_empty());
    let intents = DecisionCollector::collect_decisions(&mut k, "tx:2", 2, &w, &observer, 100).unwrap();
    DecisionCollector::commit_decisions(&mut k, "tx:2").unwrap();
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert!(intents[0].expected_revisions.is_empty(), "{:?}", intents[0].expected_revisions);
    assert_eq!(world_side.submit(&intents[0]).unwrap().status, Status::Completed);
    assert_eq!(w.0.borrow().facts[&("place:a".to_string(), "restless".to_string())], Value::Bool(false));

    // An executor's path: the intent handed out by take_dispatched, and the message al_step writes of it, carry them too.
    let mut e = keeper("rev:submitted:executor");
    e.goals.clear();
    e.start().unwrap();
    assert_eq!(Provider::submit(&mut e, &calm("op:host:calm:x", named.clone())).unwrap().status, Status::Accepted);
    let handed = e.take_dispatched();
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert_eq!(handed[0].expected_revisions, named);
    assert_eq!(handed[0].to_value().get("expected_revisions"), Some(&Value::map([(WORLD, "r4".into())])));
    let receipt = world_side.submit(&command(&handed[0])).unwrap();
    assert_eq!((receipt.status, receipt.code), (Status::Rejected, Some(ErrorCode::RevisionConflict)), "the world is at r6 now");
}
