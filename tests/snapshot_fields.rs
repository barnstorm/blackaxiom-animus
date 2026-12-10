//! Every field a kernel keeps across a save is in its snapshot, set to something that is not its default (spec 17:
//! "A kernel snapshot must contain the configuration hash, schema versions, logical tick, agent records, beliefs,
//! goals, plans, scheduled events, random stream state, authority map, provider cursors, execution epochs,
//! reservations, and outstanding operation identifiers"; addendum A12: "Extend the base checkpoint with activities,
//! routines and recurrence cursors, assignment ledgers, collective records, adaptation keys ... Save content and
//! provider hashes"; V-015), and a snapshot of schema 1 still loads under schema 2 (spec 17: "Support schema
//! migration functions. Apply migrations in version order. Test migrations against archived snapshots.").
//!
//! This file owns the snapshot's field inventory. The rows that came into the snapshot with schema 2, each set to a
//! non-default value below: fidelity.cohorts; collectives, with a registered collective's delegated scopes;
//! adaptation estimates and applied keys; the authority map; profile overrides; the five ActivityInstance fields
//! goal_refs, commitment_refs, active_intent_ids, reservation_refs and interruption_cause; ActionIntent
//! expected_revisions and reservations; the content block (package id, version and hash); the configuration hash;
//! and the guards on next_intent_seq and next_assignment_seq. nexus_receipts came in with schema 1, late
//! (tests/snapshot.rs). Added under schema 2 without a version change, each written only when it is set, so a save
//! made before them loads with none: the reservations block (active_reservations as NEXUS 13 states each one, with
//! the world that granted it; resource_capacities; scope_capacities; next_reservation_seq, guarded like the other
//! counters) and the temporal block (goal_temporal_constraints, agent_goal_temporal_constraints), both in the
//! hashed state (tests/reservations.rs runs a restored kernel on beside the saved one); and a shared plan step's
//! intent_id (tests/collective_lifecycle.rs). fidelity.transitions is history, not state (spec 12.2 step 9 publishes each transition as a
//! kernel event, and nothing reads the list back): its count left the hashed state, so a restored kernel's state hash
//! equals the saved one after a transition. Still not carried, by ruling or by class: the decision journal (spec 19
//! diagnostics; its place in a snapshot is Bill's ruling, task 563); InstanceState (the lifecycle of this instance:
//! a loaded kernel is started again by its host); external_authorized_tick (the external clock's grant, which the
//! host gives again). AgentRecord.active_intents, which nothing wrote, is gone: an actor's open intents are the
//! journal's (`open_intent_counts`). journal_closed (the tick each closed intent was closed at and by which outcome,
//! kept beside the hashed state) came in with the retention rule (tests/journal.rs).

use animus::beliefs::Observation;
use animus::content::AgentPackage;
use animus::kernel::{AnimusKernel, HeldReservation, KernelConfig};
use animus::motivation::TemporalConstraint;
use animus::types::{ActionIntent, ActionOutcome, AgentLifecycle, AgentRecord, FidelityProfile, IntentStatus};
use animus::world_provider::{ProviderInfo, WorldProvider, WorldSnapshot};
use animus::{ActivityStatus, AdaptationRule, AggregateCohort, AssignmentRecord, AssignmentStatus, CollectiveAgent, CollectiveDef, DEFAULT_EXECUTOR};
use nexus::provider::PUBLIC_POLICY;
use nexus::{json, ErrorCode, Event, Intent, NexusError, Provider, Receipt, Result, Status, Tick, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

const FORAGING: &str = r#"{
  "format": "animus.agent_package", "format_version": 1,
  "package_id": "test:foraging", "version": "0.1.0", "seed": 7,
  "need_rules": [{"need": "hunger", "rate_per_tick": 15, "threshold": 400}],
  "goals": [{"id": "acquire_food", "priority_class": 10, "urgency": 500, "preference": 100, "expected_benefit": 300,
             "estimated_cost": 50, "risk": 20, "desired_state": {"agent.has_food": true}, "min_commitment_ticks": 5,
             "need_trigger": {"need": "hunger", "min": 400}}],
  "actions": [
    {"id": "travel_to_market", "preconditions": {"route:settlement>market.open": true}, "predicted_effects": {"agent.at_market": true},
     "cost": 2, "duration_ticks": 2, "required_capabilities": ["travel"]},
    {"id": "trade_at_market", "preconditions": {"agent.at_market": true, "market.has_food": true}, "predicted_effects": {"agent.has_food": true},
     "cost": 1, "duration_ticks": 1, "required_capabilities": ["trade"], "required_reservations": ["market.food"], "interruptible": false},
    {"id": "forage_in_forest", "preconditions": {"forest.has_food": true}, "predicted_effects": {"agent.has_food": true},
     "cost": 5, "duration_ticks": 3, "required_capabilities": ["gather"]}
  ],
  "inference_rules": [],
  "agents": [
    {"id": "agent:1", "archetype": "villager", "location": "settlement", "needs": {"hunger": 380}, "capabilities": ["travel", "trade", "gather"],
     "beliefs": [{"subject": "route:settlement>market", "predicate": "open", "value": true},
                 {"subject": "market", "predicate": "has_food", "value": true},
                 {"subject": "forest", "predicate": "has_food", "value": true}]},
    {"id": "agent:2", "archetype": "villager", "location": "settlement", "needs": {"hunger": 380}, "capabilities": ["travel", "trade", "gather"],
     "beliefs": [{"subject": "route:settlement>market", "predicate": "open", "value": true},
                 {"subject": "market", "predicate": "has_food", "value": true},
                 {"subject": "forest", "predicate": "has_food", "value": true}]}
  ]
}"#;

fn foraging() -> AgentPackage {
    AgentPackage::from_value(&json::parse(FORAGING).unwrap()).unwrap()
}

/// The same content, loaded again, under the same configuration as the kernel that was saved: what a host builds
/// before it hands the snapshot over.
fn loaded() -> AnimusKernel {
    let mut k = foraging().instantiate().unwrap();
    configure(&mut k);
    k
}

/// A configuration that is not the default anywhere it can be without changing how the clock is read.
fn configure(k: &mut AnimusKernel) {
    k.cfg.max_agents = 50;
    k.cfg.max_planning_expansions = 500;
    k.cfg.max_outstanding_requests = 77;
    k.cfg.max_queue_depth = 2;
    k.cfg.min_fidelity_residence_ticks = 4;
    k.cfg.goal_hysteresis = 33;
    k.cfg.failure_cooldown_ticks = 7;
}

/// A world that owns a scope and feeds events under its own sequence numbers, past the cursor it reports: attaching
/// it registers the scope and takes the cursor.
#[derive(Clone, Default)]
struct Feed(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    cursor: u64,
    events: VecDeque<Event>,
}

impl Feed {
    fn new(cursor: u64) -> Self {
        Feed(Arc::new(Mutex::new(Inner { cursor, events: VecDeque::new() })))
    }

    fn commit(&self, event: Event) {
        self.0.lock().unwrap().events.push_back(event);
    }
}

impl WorldProvider for Feed {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "prov:a".into(), read_only: true, supports_cancel: false, authority_scopes: vec!["scope:x".into()] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "r0".into(), cursor: self.0.lock().unwrap().cursor, watermark: 1000, facts: vec![] })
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

fn tell(k: &mut AnimusKernel, agent: &str, subject: &str, predicate: &str, value: Value) {
    k.push_observation(Observation { recipient: agent.into(), subject: subject.into(), predicate: predicate.into(), value, tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null })
        .unwrap();
}

/// A public event every active agent is told of (the reference `open` sensor): `subject` is open or not.
fn door(sequence: u64, subject: &str, open: bool) -> Event {
    Event {
        event_id: format!("prov:a:event:{sequence}"),
        source: "prov:a".into(),
        sequence,
        tick: 4,
        event_type: "example:door".into(),
        actor_id: None,
        subject_ids: vec![subject.into()],
        payload: Value::map([("open", open.into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: PUBLIC_POLICY.into(),
        schema_version: 1,
    }
}

const COMPANY: &str = r#"{
  "id": "collective:company", "group": "guild", "speaks_for": "agent:1",
  "targets": {"believed": "unrest", "equals": true}, "score": [{"belief": "notice", "weight": 10}],
  "per_target": 1, "max_active": 3, "assigns": "ordered_to", "lease_ticks": 6, "interval": 1, "priority_class": 12
}"#;

fn company() -> CollectiveDef {
    CollectiveDef::from_value(&json::parse(COMPANY).unwrap()).unwrap()
}

fn outcome(k: &mut AnimusKernel, intent_id: &str, committed: bool) {
    let status = if committed { IntentStatus::Committed } else { IntentStatus::Failed };
    k.apply_outcome(ActionOutcome { executor_id: None, execution_epoch: None, intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status, completion_tick: k.tick(), effects: Value::Null, event_refs: vec![], reason_code: if committed { "OK" } else { "REFUSED" }.into() })
        .unwrap();
}

/// A kernel in which every persistent field holds something that is not its default.
fn fixture() -> AnimusKernel {
    let mut k = foraging().instantiate().unwrap();
    for (id, caps) in [("agent:3", &["travel", "trade", "gather"][..]), ("agent:4", &["trade"][..]), ("agent:5", &["trade"][..])] {
        let mut a = AgentRecord::new(id, "villager");
        a.needs.insert("hunger".into(), 380);
        a.location = Some("settlement".into());
        for c in caps {
            a.capabilities.insert((*c).into());
        }
        a.memberships.insert("guild".into());
        k.create_agent(a).unwrap();
        tell(&mut k, id, "forest", "has_food", true.into());
    }
    {
        let a = k.agents.get_mut("agent:1").unwrap();
        a.world_entity = Some(nexus::RecordRef::new("edict:demo", "individual", "person:1").unwrap());
        a.preferences.insert("thrift".into(), 3);
        a.memberships.insert("guild".into());
        a.observer_policies.insert("witness:guild".into());
        a.ended_goals.insert("goal:ended".into());
        a.needs.insert("thirst".into(), 200);
    }
    k.agents.get_mut("agent:4").unwrap().fidelity_pinned = true;
    k.retire_agent("agent:2").unwrap();
    k.beliefs.get_mut("agent:1").unwrap().relationships.insert("agent:3.trust".into(), 5);
    // A hand-registered collective with a delegated scope, beside the content collective of the package.
    let mut guild = CollectiveAgent::new("guild:1");
    guild.members.insert("agent:1".into());
    guild.members.insert("agent:3".into());
    guild.delegated_scopes.insert("harvest".into());
    guild.collective_goals.push("goal:harvest".into());
    guild.shared_plan_steps.push("go?to=field".into());
    guild.revision = 4;
    k.register_collective(guild).unwrap();
    k.collective_defs.push(company());
    for (site, unrest, notice) in [("site:a", true, 3), ("site:b", true, 8), ("site:c", false, 9), ("site:d", true, 1)] {
        tell(&mut k, "agent:1", site, "unrest", unrest.into());
        tell(&mut k, "agent:1", site, "notice", notice.into());
    }
    // Adaptation: one rule, one piece of evidence applied once.
    k.adaptation.register_rule(AdaptationRule { rule_id: "trust".into(), target_field: "trust:guild:2".into(), min_value: 0, max_value: 1000, learning_rate: 500 });
    assert_eq!(k.adaptation.adapt("trust", "agent:1", "ev:1", 1000, true).unwrap(), Some(750));
    // A run-time profile override and a cohort ledger (the authority map is filled by the world's registration).
    k.profiles.insert("p:trader".into(), animus::ArchetypeProfile { id: "p:trader".into(), goals: vec!["acquire_food".into()], actions: vec!["travel_to_market".into(), "trade_at_market".into(), "forage_in_forest".into()] });
    k.profile_overrides.insert("agent:3".into(), "p:trader".into());
    k.fidelity.cohorts.insert("cohort:1".into(), AggregateCohort::contract("cohort:1", &[("person:1".to_string(), BTreeMap::from([("food".into(), 7)]), vec!["obl:1".into()])]));
    // A routine (its first occurrence falls due at tick 2) and an activity started by hand, interrupted for urgent work.
    k.register_routine(animus::RoutineDef::new("routine:patrol", "agent:4", "patrol", 3, 2)).unwrap();
    // The configuration the saved kernel runs under: the same one the kernel it is restored into loads with.
    configure(&mut k);
    // A world with a scope and a cursor.
    let feed = Feed::new(41);
    k.register_provider(Box::new(feed.clone())).unwrap();
    // Three ticks: needs grow, the goal is taken up, plans are made, intents go out, the collective gives its orders,
    // the routine's occurrence falls due, and the journal records it all.
    k.step(3, 100).unwrap();
    let sent = k.take_dispatched();
    assert!(sent.iter().any(|i| i.agent_id == "agent:1" && i.action_type == "travel_to_market"), "agent:1 sets out for the market");
    assert!(sent.iter().any(|i| i.agent_id == "agent:3"), "agent:3 forages");
    let mine = sent.iter().find(|i| i.agent_id == "agent:1").unwrap().intent_id.clone();
    outcome(&mut k, &mine, false);
    assert_eq!(k.intents[&mine].status, IntentStatus::Failed);
    // The routine's occurrence, given the fields a save used to lose, then interrupted for urgent work (A4.5).
    let act = k.activities.get_mut("activity.1").unwrap();
    act.goal_refs = vec!["goal:9".into()];
    act.commitment_refs = vec!["commitment.3".into()];
    act.active_intent_ids = vec!["intent.773".into()];
    act.reservation_refs = vec!["res:1".into()];
    k.interrupt_for_urgent("agent:4", "routine", "patrol_reorder").unwrap();
    assert_eq!(k.activities["activity.1"].interruption_cause.as_deref(), Some("patrol_reorder"));
    assert_eq!(k.assignments.len(), 3, "the collective sent all three members somewhere");
    assert!(k.beliefs["agent:1"].get("site:b", "ordered_to") == &Value::Bool(true), "the order reached agent:1");
    // A fidelity transition at a safe point (agent:5 has nothing out), one applied at once (agent:1's intent
    // failed, so it is at one), and a request waiting for a safe point (agent:3 has an intent out).
    assert!(k.request_fidelity("agent:5", FidelityProfile::Embodied, Some("executor:host")).unwrap().is_some(), "a transition at a safe point");
    assert!(k.request_fidelity("agent:1", FidelityProfile::EventBased, None).unwrap().is_some(), "agent:1 is at a safe point: applied at once");
    assert_eq!(k.request_fidelity("agent:3", FidelityProfile::EventBased, None).unwrap(), None, "agent:3 has an intent out: the request waits");
    // An intent by hand with the two fields the snapshot used to lose.
    let epoch = k.fidelity.leases.current("agent:1").unwrap().epoch;
    let mut i9 = ActionIntent {
        intent_id: "intent:hand".into(),
        agent_id: "agent:1".into(),
        action_type: "trade_at_market".into(),
        parameters: Value::map([("target", "market".into())]),
        requested_tick: 3,
        deadline_tick: Some(900),
        expected_revisions: BTreeMap::from([("world.inventory".to_string(), "r932".to_string())]),
        idempotency_key: "fixture/intent:hand".into(),
        execution_epoch: epoch,
        status: IntentStatus::Dispatched,
        executor_id: DEFAULT_EXECUTOR.into(),
        progress: 250,
        reservations: vec!["source.stock".into()],
    };
    k.submit_intent(i9.clone()).unwrap();
    i9.status = IntentStatus::Running;
    k.intents.insert("intent:hand".into(), i9);
    // Agent:1 is not at a safe point again: a request waits, and the agent is given back before its safe point.
    assert_eq!(k.request_fidelity("agent:1", FidelityProfile::Aggregate, None).unwrap(), None);
    assert_eq!(k.withdraw_fidelity_request("agent:1").unwrap(), None, "given back before its safe point");
    // An assignment by hand from the registered collective, and its target.
    let asg = AssignmentRecord {
        assignment_id: "assignment.7".into(),
        issuer_id: "guild:1".into(),
        recipient_id: "agent:5".into(),
        activity_def_id: "work".into(),
        scope: "harvest".into(),
        priority_class: 5,
        deadline_tick: Some(20),
        compulsory: true,
        status: AssignmentStatus::Proposed,
        cause: "fixture".into(),
    };
    assert!(k.propose_assignment(asg).is_ok(), "the registered collective holds the scope");
    k.update_assignment_status("assignment.7", AssignmentStatus::Accepted).unwrap();
    k.update_assignment_status("assignment.7", AssignmentStatus::Active).unwrap();
    k.assignment_targets.insert("assignment.7".into(), "field:9".into());
    // Every order of the first round is revoked, so the next round sends the three members again: two orders fit
    // the queue of two, the third is carried.
    for id in ["assignment.0", "assignment.1", "assignment.2"] {
        k.update_assignment_status(id, AssignmentStatus::Revoked).unwrap();
    }
    // The scheduler, a transaction, a receipt.
    let _kept = k.schedule_event(10, 1, "decision", "agent:1");
    let gone = k.schedule_event(4, 0, "check", "agent:3");
    assert!(k.cancel_scheduled(gone));
    k.prepare_provisional("tx:1").unwrap();
    let created = Provider::submit(&mut k, &Intent { operation_id: "op:create".into(), issuer_id: "host".into(), actor_ref: None, action_type: animus::vocabulary::message::AGENT_CREATE.into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::map([("agent_id", "agent:6".into()), ("archetype", "villager".into())]) }).unwrap();
    assert_eq!(created.status, Status::Completed);
    // Two events the world commits past the kernel's cursor: the first teaches more agents than the queue holds
    // (carried as observations), the second waits behind them (carried whole), and then the collective's third
    // order is carried too (spec 13).
    feed.commit(door(42, "door:north", true));
    feed.commit(door(43, "door:south", false));
    k.step(4, 100).unwrap();
    assert_eq!((k.deferred_events(), k.deferred_observations()), (1, 1), "work is carried: {} events, {} observations", k.deferred_events(), k.deferred_observations());
    assert_eq!(k.assignments.len(), 7, "three revoked, three new, one by hand");
    // Reservations (spec 17): limits of the kernel's own, one held for the intent an executor has, the temporal
    // constraints of a goal and of one agent's goal.
    k.resource_capacities.insert("market.food".into(), 3);
    k.scope_capacities.insert("harvest".into(), 2);
    k.active_reservations.insert(
        "fields/res.6".into(),
        HeldReservation {
            reservation: nexus::Reservation { reservation_id: "fields/res.6".into(), intent_id: "intent:hand".into(), owner: "agent:5".into(), resource: "market.food".into(), quantity: 1, expiry_tick: Some(30), lease_epoch: 2 },
            provider: Some("prov:a".into()),
        },
    );
    k.next_reservation_seq = 7;
    k.set_goal_temporal("acquire_food", TemporalConstraint { earliest_tick: Some(2), deadline_tick: Some(90) });
    k.set_agent_goal_temporal("agent:1", "acquire_food", TemporalConstraint { earliest_tick: None, deadline_tick: Some(70) });
    // A cooldown, the counter past every id it holds, and observation demand.
    k.collective_cooldowns.insert(("guild:1".into(), "field:2".into()), 9);
    k.next_assignment_seq = 8;
    k.set_observation_demand("agent:1", 800).unwrap();
    k
}

fn body(snapshot: &Value) -> Value {
    snapshot.get("body").cloned().unwrap()
}

#[test]
fn a_fixture_with_every_persistent_field_set_restores_equivalent() {
    let mut k = fixture();
    assert_eq!(k.tick(), 4);
    assert_eq!(k.agents["agent:2"].lifecycle, AgentLifecycle::Retired);
    assert!(!k.fidelity.transitions.is_empty(), "a fidelity transition happened before the save");
    assert_eq!(k.fidelity.leases.current("agent:5").unwrap().epoch, 2);
    let snapshot = k.export_snapshot();
    let saved = body(&snapshot);

    // Into an empty kernel with the same content and configuration loaded.
    let mut r = loaded();
    r.restore_snapshot(&snapshot).unwrap();

    // Field by field.
    assert_eq!(r.tick(), k.tick());
    assert_eq!(r.agents, k.agents, "agent records, every field");
    assert_eq!(r.beliefs, k.beliefs, "beliefs, memory and relationship summaries");
    assert_eq!(r.plans, k.plans);
    assert_eq!(r.activities, k.activities, "activities: goal_refs, commitment_refs, active_intent_ids, reservation_refs and interruption_cause included");
    assert_eq!(r.routines, k.routines);
    assert_eq!(r.collectives, k.collectives, "the registered collective and the content collective, with their delegated scopes");
    assert_eq!(r.intents, k.intents, "intents: expected_revisions and reservations included");
    assert_eq!(r.fidelity.leases.current("agent:5"), k.fidelity.leases.current("agent:5"), "execution epochs");
    assert_eq!(r.fidelity.cohorts, k.fidelity.cohorts, "the cohort ledger");
    assert_eq!(r.active_reservations, k.active_reservations, "reservations, each with its intent, owner, quantity, expiry, lease epoch and granting world");
    assert_eq!(r.active_reservations.len(), 1);
    assert_eq!(r.next_reservation_seq, 7, "the counter its reservation ids come from");
    assert_eq!((&r.resource_capacities, &r.scope_capacities), (&k.resource_capacities, &k.scope_capacities));
    assert_eq!((&r.goal_temporal_constraints, &r.agent_goal_temporal_constraints), (&k.goal_temporal_constraints, &k.agent_goal_temporal_constraints));
    assert_eq!((r.goal_temporal_constraints.len(), r.agent_goal_temporal_constraints.len()), (1, 1));
    assert_eq!(r.adaptation.estimates, k.adaptation.estimates);
    assert_eq!(r.adaptation.applied_keys, k.adaptation.applied_keys);
    assert_eq!(r.assignments, k.assignments);
    assert_eq!(r.assignment_targets, k.assignment_targets);
    assert_eq!(r.next_assignment_seq, k.next_assignment_seq);
    assert_eq!(r.collective_cooldowns, k.collective_cooldowns);
    assert_eq!(r.observation_demand, k.observation_demand);
    assert_eq!(r.fidelity_requests, k.fidelity_requests, "a request waiting for a safe point");
    assert_eq!(r.fidelity_released, k.fidelity_released, "an agent given back before its safe point");
    assert_eq!(r.provisional_tx, k.provisional_tx);
    assert_eq!(r.intent_basis, k.intent_basis);
    assert_eq!(r.failure_cooldowns, k.failure_cooldowns);
    // What only the snapshot shows, key by key: applied_outcomes, next_intent_seq, intent_steps, scheduled_events,
    // cancelled_tokens, next_sched_token, next_activity_seq, observation_queue, deferred_events, deferred_sources,
    // deferred_observations, nexus_receipts, life, and the blocks of schema 2.
    let again = body(&r.export_snapshot());
    for (key, was) in saved.as_map().unwrap() {
        assert_eq!(again.get(key), Some(was), "{key}");
    }
    for key in ["authority_map", "profile_overrides", "content", "configuration_hash", "nexus_receipts"] {
        assert!(saved.get(key).map_or(false, |v| *v != Value::Null && *v != Value::Map(Default::default())), "the snapshot keeps {key}");
    }
    assert_eq!(saved.get("content").and_then(|c| c.get("package_id").cloned()), Some("test:foraging".into()));
    assert_eq!(saved.get("content").and_then(|c| c.get("hash").cloned()), Some(foraging().package_hash().into()));
    assert_eq!(saved.get("content").and_then(|c| c.get("version").cloned()), Some("0.1.0".into()));
    let fidelity = |s: &Value| s.get("state").and_then(|st| st.get("fidelity")).cloned().unwrap();
    assert_eq!(fidelity(&saved).get("cohorts").and_then(Value::as_map).map(|m| m.len()), Some(1), "the cohort ledger is in the hashed state");
    assert!(fidelity(&saved).get("transition_count").is_none(), "the transition count is not state");
    assert_eq!(k.state_hash(), r.state_hash(), "the state hash is the saved one's, transition or not");
    assert_eq!(k.export_snapshot(), r.export_snapshot(), "and the restored kernel saves the snapshot it was restored from");

    // What the carried fields mean in behaviour.
    assert_eq!(r.register_authority("scope:x", "prov:b").unwrap_err().code, ErrorCode::DuplicateConflict, "a second owner for a saved scope is refused (AUTH-001)");
    r.register_provider(Box::new(Feed::new(99))).unwrap();
    assert_eq!(r.canonical_state().get("provider_cursors").and_then(|c| c.get("prov:a")).and_then(Value::as_int), Some(43), "and the same owner attaches again, at the saved cursor");
    let asg = AssignmentRecord {
        assignment_id: "assignment.99".into(),
        issuer_id: "guild:1".into(),
        recipient_id: "agent:6".into(),
        activity_def_id: "work".into(),
        scope: "harvest".into(),
        priority_class: 5,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "after the restore".into(),
    };
    assert_eq!(r.propose_assignment(asg).unwrap(), "assignment.99", "an assignment the registered collective issues after the restore is authorised");
    // The rule is content and is loaded again, as a package would; the estimate and the applied key come from the snapshot.
    r.adaptation.register_rule(AdaptationRule { rule_id: "trust".into(), target_field: "trust:guild:2".into(), min_value: 0, max_value: 1000, learning_rate: 500 });
    assert_eq!(r.adaptation.adapt("trust", "agent:1", "ev:1", 1000, true).unwrap(), None, "the same evidence is not applied twice (AN-V032)");
    assert_eq!(r.adaptation.estimate("agent:1", "trust:guild:2"), Some(750));
    assert_eq!(r.profile_for("agent:3").0.iter().map(|g| g.id.clone()).collect::<Vec<_>>(), vec!["acquire_food".to_string()], "the run-time override holds after the restore");

    // Ids are never reused (spec 7.2): a snapshot whose counters fell below the ids it holds gives nothing it holds
    // a new id's place. The kernel that saved it held intent.1, intent.2 and intent:hand and assignment.0 to 5 and
    // assignment.7; its counters are written as 1 and 0. With agent:1's hand-made intent committed and its new
    // order revoked, it forages and is sent again at tick 5: the new ids continue past the highest the snapshot holds.
    let Value::Map(mut top) = snapshot.clone() else { unreachable!() };
    {
        let Some(Value::Map(m)) = top.get_mut("body") else { unreachable!() };
        m.insert("next_intent_seq".into(), 1.into());
        let Some(Value::Map(life)) = m.get_mut("life") else { unreachable!() };
        life.insert("next_assignment_seq".into(), 0.into());
    }
    top.insert("checksum".into(), json::hash(top.get("body").unwrap()).into());
    let mut c = loaded();
    c.restore_snapshot(&Value::Map(top)).unwrap();
    // The collective definition is content: loaded again, as a package would.
    c.collective_defs.push(company());
    assert_eq!(c.state_hash(), k.state_hash(), "a counter is not part of the state");
    let saved_intents: BTreeSet<String> = c.intents.keys().cloned().collect();
    let saved_assignments: BTreeSet<String> = c.assignments.keys().cloned().collect();
    outcome(&mut c, "intent:hand", true);
    c.update_assignment_status("assignment.3", AssignmentStatus::Revoked).unwrap();
    c.step(5, 100).unwrap();
    assert_eq!(c.intents["intent.1"].status, IntentStatus::Failed, "no new intent took intent.1's place");
    assert!(saved_intents.iter().all(|id| c.intents.contains_key(id)), "every saved intent is still there");
    let fresh: Vec<String> = c.intents.keys().filter(|id| !saved_intents.contains(*id)).cloned().collect();
    assert_eq!(fresh, vec!["intent.3".to_string()], "and the new intent has the next id of its own");
    assert_eq!(c.assignments["assignment.0"].status, AssignmentStatus::Revoked, "no new assignment took assignment.0's place");
    assert!(saved_assignments.iter().all(|id| c.assignments.contains_key(id)), "every saved assignment is still there");
    let fresh: Vec<String> = c.assignments.keys().filter(|id| !saved_assignments.contains(*id)).cloned().collect();
    assert_eq!(fresh, vec!["assignment.8".to_string()], "and the new assignment has the next id of its own, past assignment.7");

    // From a sound snapshot, the restored kernel goes on as the saved one: the same next ids, the same state hash.
    let mut r2 = loaded();
    r2.restore_snapshot(&snapshot).unwrap();
    r2.collective_defs.push(company());
    for x in [&mut k, &mut r2] {
        outcome(x, "intent:hand", true);
        x.update_assignment_status("assignment.3", AssignmentStatus::Revoked).unwrap();
    }
    for tick in [5, 7, 9] {
        k.step(tick, 100).unwrap();
        r2.step(tick, 100).unwrap();
    }
    assert!(r2.intents.contains_key("intent.3") && r2.assignments.contains_key("assignment.8"), "k: {:?} {:?}", k.intents.keys().collect::<Vec<_>>(), k.assignments.keys().collect::<Vec<_>>());
    assert_eq!(r2.state_hash(), k.state_hash(), "and the two go on as one");
}

/// A snapshot of schema 1 as a kernel of that version wrote it: no cohort list, no collectives, no adaptation, no
/// authority map, no profile overrides, no content block, no configuration hash, no receipts, intents without
/// expected revisions or reservations, activities with thirteen fields, and `transition_count` in the fidelity block.
const ARCHIVED_V1: &str = r#"{
  "schema_version": 1,
  "state": {"instance_id": "archived", "seed": 3, "tick": 9,
    "agents": {"agent:a": {"agent_id": "agent:a", "archetype": "trader", "location": "yard", "needs": {"hunger": 300},
                           "capabilities": ["trade"], "preferences": {"thrift": 2}, "memberships": ["guild"],
                           "current_goal": "goal:work", "goal_since_tick": 4, "fidelity": "individual", "fidelity_since_tick": 2,
                           "next_decision_tick": 11}},
    "beliefs": {}, "plans": {},
    "activities": {"activity.1": {"activity_id": "activity.1", "definition_id": "work", "subject_id": "agent:a",
                                  "status": "active", "created_tick": 4, "required_units": 3, "next_wake_tick": 6, "revision": 2}},
    "routines": {},
    "intents": {"intent.1": {"intent_id": "intent.1", "agent_id": "agent:a", "action_type": "act:work",
                             "parameters": {"target": "yard"}, "requested_tick": 5, "deadline_tick": 90,
                             "idempotency_key": "archived/intent.1", "execution_epoch": 2, "status": "running",
                             "executor_id": "executor:host", "progress": 300}},
    "provider_cursors": {"prov:world": 41},
    "fidelity": {"leases": [{"agent_id": "agent:a", "executor_id": "executor:host", "epoch": 2, "active": true}],
                 "transition_count": 3}},
  "applied_outcomes": ["outcome:intent.0"], "next_intent_seq": 5,
  "failure_cooldowns": [{"agent": "agent:a", "step": "act:work?target=yard", "until": 20}],
  "intent_steps": {"intent.1": "act:work?target=yard"}, "intent_basis": [], "provisional_tx": {"tx:old": 8},
  "scheduled_events": [{"token": 3, "due_tick": 12, "priority": 1, "kind": "decision", "target": "agent:a", "cancelled": false}],
  "cancelled_tokens": [2], "next_sched_token": 4, "next_activity_seq": 2,
  "observation_queue": [], "deferred_events": [], "deferred_sources": [], "deferred_observations": [],
  "life": {"demand": {"agent:a": 900}, "requests": {"agent:a": {"profile": "embodied", "executor": "executor:host"}},
           "released": ["agent:a"],
           "assignments": [{"id": "assignment.0", "issuer": "guild:1", "recipient": "agent:a", "activity": "work",
                            "scope": "harvest", "priority_class": 5, "deadline_tick": null, "compulsory": false,
                            "status": "active", "cause": "archived", "target": "field:1"}],
           "next_assignment_seq": 1,
           "cooldowns": [{"collective": "guild:1", "target": "field:2", "until": 14}]}
}"#;

fn archived(text: &str) -> Value {
    let body = json::parse(text).unwrap();
    Value::Map(BTreeMap::from([("body".into(), body.clone()), ("checksum".into(), json::hash(&body).into())]))
}

#[test]
fn a_version_1_snapshot_still_loads_under_schema_2_and_a_later_one_is_refused() {
    let snap = archived(ARCHIVED_V1);
    let mut k = AnimusKernel::new(KernelConfig::new("archived", 99));
    k.restore_snapshot(&snap).unwrap();
    // Everything version 1 wrote comes back.
    assert_eq!(k.tick(), 9);
    assert_eq!(k.agents["agent:a"].preferences.get("thrift"), Some(&2));
    assert_eq!(k.agents["agent:a"].fidelity_since_tick, 2);
    assert_eq!(k.fidelity.leases.current("agent:a"), Some(&nexus::Lease { scope: "agent:a".into(), holder: "executor:host".into(), epoch: 2, active: true }));
    let i = &k.intents["intent.1"];
    assert_eq!((i.status, i.progress, i.execution_epoch), (IntentStatus::Running, 300, 2));
    assert!(i.expected_revisions.is_empty() && i.reservations.is_empty(), "the two fields version 1 did not carry come back empty");
    let a = &k.activities["activity.1"];
    assert_eq!((a.status, a.revision), (ActivityStatus::Active, 2));
    assert!(a.goal_refs.is_empty() && a.interruption_cause.is_none(), "the five fields version 1 did not carry come back empty");
    assert_eq!(k.canonical_state().get("provider_cursors").and_then(|c| c.get("prov:world")).and_then(Value::as_int), Some(41));
    assert_eq!(k.observation_demand.get("agent:a"), Some(&900));
    assert_eq!(k.fidelity_requests.get("agent:a"), Some(&(FidelityProfile::Embodied, "executor:host".to_string())));
    assert_eq!(k.fidelity_released.iter().collect::<Vec<_>>(), vec!["agent:a"]);
    assert_eq!(k.assignments.len(), 1);
    assert_eq!(k.assignment_targets.get("assignment.0"), Some(&"field:1".to_string()));
    assert_eq!(k.next_assignment_seq, 1);
    assert_eq!(k.collective_cooldowns.get(&("guild:1".to_string(), "field:2".to_string())), Some(&14));
    assert_eq!(k.provisional_tx.get("tx:old"), Some(&8));
    assert!(k.collectives.is_empty() && k.fidelity.cohorts.is_empty() && k.adaptation.estimates.is_empty(), "what version 1 did not save comes back empty");
    // It is saved again as schema 2, and that round-trips: the migrated kernel's hash is the one a kernel of this
    // schema computes (version 1 hashed the transition count, and this one does not).
    let again = k.export_snapshot();
    assert_eq!(body(&again).get("schema_version"), Some(&Value::Int(2)));
    let mut twice = AnimusKernel::new(KernelConfig::new("archived", 99));
    twice.restore_snapshot(&again).unwrap();
    assert_eq!(twice.state_hash(), k.state_hash());
    assert_eq!(twice.export_snapshot(), again);
    assert_eq!(twice.schedule_event(1, 0, "check", "agent:a"), 4, "the token counter continues past the saved queue");
    assert_eq!(Provider::status(&twice, "intent.1").unwrap().status, Status::Running, "still in the state it was saved in");

    // A snapshot of schema 0 (before the applied outcomes and the intent counter were saved) loads with them empty.
    let v0 = archived(&ARCHIVED_V1.replace("\"schema_version\": 1", "\"schema_version\": 0").replace("\"applied_outcomes\": [\"outcome:intent.0\"], \"next_intent_seq\": 5,", ""));
    let mut old = AnimusKernel::new(KernelConfig::new("archived", 99));
    old.restore_snapshot(&v0).unwrap();
    assert_eq!(old.tick(), 9);
    assert_eq!(old.export_snapshot().get("body").and_then(|b| b.get("next_intent_seq").and_then(Value::as_int)), Some(2), "the counter starts past the ids the snapshot holds");

    // A later schema is refused with the kernel as it was.
    let later = archived(&ARCHIVED_V1.replace("\"schema_version\": 1", "\"schema_version\": 3"));
    let before = old.export_snapshot();
    assert_eq!(old.restore_snapshot(&later).unwrap_err().code, ErrorCode::IncompatibleVersion);
    assert_eq!(old.export_snapshot(), before);
}

/// NX-03.T2, spec 17 and 7.2: a session saved before its first assignment loads to the same run. A fresh kernel's
/// assignment counter is 0, so the first assignment is `assignment.0`; a snapshot that holds no `assignment.N`
/// restores the counter it saved, and the guard (the counter is never below an id the snapshot holds) applies only
/// when it holds one.
#[test]
fn a_snapshot_taken_before_any_assignment_restores_the_counter_at_zero() {
    // With nothing of the life block to save.
    let fresh = loaded();
    assert_eq!(fresh.next_assignment_seq, 0, "a fresh kernel starts its assignments at 0");
    let mut r = loaded();
    r.restore_snapshot(&fresh.export_snapshot()).unwrap();
    assert_eq!(r.next_assignment_seq, 0, "no assignment.N in the snapshot: the counter is the saved one");

    // With the life block written (a host's observation demand) and still no assignment.
    let mut k = loaded();
    for id in ["agent:1", "agent:2"] {
        k.agents.get_mut(id).unwrap().memberships.insert("guild".into());
    }
    k.collective_defs.push(company());
    k.set_observation_demand("agent:1", 800).unwrap();
    k.step(1, 100).unwrap();
    assert!(k.assignments.is_empty(), "the collective believes in no target yet");
    let snapshot = k.export_snapshot();
    assert_eq!(body(&snapshot).get("life").and_then(|l| l.get("next_assignment_seq")).and_then(Value::as_int), Some(0), "the life block is written, with the counter at 0");
    let mut r = loaded();
    r.restore_snapshot(&snapshot).unwrap();
    r.collective_defs.push(company());
    assert_eq!(r.next_assignment_seq, 0, "the life block holds no assignment.N: the counter is the saved one");

    // The restored session and the uninterrupted one go on as one: the first assignment is assignment.0 in both.
    for x in [&mut k, &mut r] {
        tell(x, "agent:1", "site:a", "unrest", true.into());
        tell(x, "agent:1", "site:a", "notice", 3.into());
        x.step(2, 100).unwrap();
    }
    assert_eq!(k.assignments.keys().collect::<Vec<_>>(), vec!["assignment.0"], "the uninterrupted session's first assignment");
    assert_eq!(r.assignments.keys().collect::<Vec<_>>(), vec!["assignment.0"], "the loaded session's first assignment is the same one");
    assert_eq!(r.state_hash(), k.state_hash());
    assert_eq!(r.export_snapshot(), k.export_snapshot(), "and the two save the same snapshot");
}
