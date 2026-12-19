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
//! equals the saved one after a transition. Schema 3 adds the decision journal (head and kept events), the accepted
//! result ledger (decision_records, A12), the receipts of the kernel's belief and goal puts (idempotency records) and
//! the goal evaluations the intent explanations cite; the journal and the evaluations stay out of the state hash
//! (kernel::UNHASHED). The inventory test checks the classes as well as their presence: whatever the contract's
//! journal reads, what A12 lists, and every sequence counter and idempotency record is saved, and what is left as a
//! trace is only written. Still not carried, by class: InstanceState (the lifecycle of this instance:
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
    k.profiles.insert("p:trader".into(), trader());
    decide(&mut k);
    configure(&mut k);
    k
}

/// The decision profile of the content: agent:5's goal stage goes to the host's provider `host:pick` (addendum A6.1),
/// whose answers the kernel records in its accepted result ledger (A12).
fn decide(k: &mut AnimusKernel) {
    let profile = animus::content::DecisionProfile {
        id: "profile:pick".into(),
        agent: Some("agent:5".into()),
        goal: Some(animus::content::StageSetting { provider: "host:pick".into(), budget: 10, version: None }),
        ..Default::default()
    };
    k.decision_profiles.insert(profile.id.clone(), profile);
}

/// A host goal stage: the first candidate.
struct Pick;

impl animus::decision::DecisionProvider for Pick {
    fn name(&self) -> &str {
        "host:pick"
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> Result<animus::decision::GoalResult> {
        Ok(request.candidates.first().map_or(animus::decision::GoalResult::None, |c| animus::decision::GoalResult::Selected(c.goal_id.clone())))
    }
    fn plan(&mut self, _request: &animus::decision::PlanRequest) -> Result<animus::decision::PlanOutcome> {
        Err(NexusError::new(ErrorCode::Unsupported, "goals only"))
    }
}

/// The profile the fixture's run-time override names: content, loaded with the rest.
fn trader() -> animus::ArchetypeProfile {
    animus::ArchetypeProfile { id: "p:trader".into(), goals: vec!["acquire_food".into()], actions: vec!["travel_to_market".into(), "trade_at_market".into(), "forage_in_forest".into()] }
}

/// A configuration that is not the default anywhere it can be without changing how the clock is read.
fn configure(k: &mut AnimusKernel) {
    k.cfg.max_agents = 50;
    k.cfg.max_planning_expansions = 500;
    k.cfg.max_outstanding_requests = 77;
    k.cfg.max_queue_depth = 2;
    k.cfg.catch_up = false;
    k.cfg.min_fidelity_residence_ticks = 4;
    k.cfg.goal_hysteresis = 33;
    k.cfg.failure_cooldown_ticks = 7;
    k.cfg.journal_retention_ticks = Some(500);
    k.set_action_retry_policy("travel_to_market", animus::motivation::RetryPolicy { max_retries: 5, backoff_ticks: 7 });
    k.set_goal_retry_policy("acquire_food", animus::motivation::RetryPolicy { max_retries: 5, backoff_ticks: 2 });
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
    /// The feed's head and its revision there, which an intent grounded on its facts names (spec 4.3).
    fn head(&self) -> Option<(u64, String)> {
        let f = self.0.lock().unwrap();
        let head = f.events.back().map_or(f.cursor, |e| e.sequence.max(f.cursor));
        Some((head, format!("r{head}")))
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
    let out = ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status, completion_tick: k.tick(), effects: Value::Null, event_refs: vec![], reason_code: if committed { "OK" } else { "REFUSED" }.into() }
        .with_consumed_resources(BTreeMap::from([("effort".to_string(), 1)]))
        .unwrap();
    k.apply_outcome(out).unwrap();
}

/// The fixture's handed-over intent committed, reported by the executor that took it, under its own name and epoch
/// (an outcome that names nobody is refused for a handed-over intent: AN-10.T3).
fn hand_reported(k: &mut AnimusKernel) {
    let epoch = k.fidelity.leases.current("agent:1").unwrap().epoch;
    let done = ActionOutcome { intent_id: "intent:hand".into(), outcome_id: "outcome:intent:hand".into(), status: IntentStatus::Committed, completion_tick: k.tick(), effects: Value::Null, event_refs: vec![], reason_code: "OK".into() };
    assert!(k.apply_outcome_from(done, "executor:hand", epoch).unwrap());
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
    guild.members.insert("agent:5".into());
    guild.members.insert("agent:6".into());
    guild.delegated_scopes.insert("harvest".into());
    guild.compulsory_scopes.insert("harvest".into());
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
    k.profiles.insert("p:trader".into(), trader());
    k.profile_overrides.insert("agent:3".into(), "p:trader".into());
    k.fidelity.cohorts.insert("cohort:1".into(), AggregateCohort::contract("cohort:1", &[("person:1".to_string(), BTreeMap::from([("food".into(), 7)]), vec!["obl:1".into()])]).unwrap());
    // A routine (its first occurrence falls due at tick 2) and an activity started by hand, interrupted for urgent work.
    k.register_routine(animus::RoutineDef::new("routine:patrol", "agent:4", "patrol", 3, 2)).unwrap();
    // The configuration the saved kernel runs under: the same one the kernel it is restored into loads with; and the
    // decision profile with the host's provider it names.
    decide(&mut k);
    k.register_decision_provider("host:pick", Box::new(Pick)).unwrap();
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
    assert!(k.beliefs["agent:1"].get("site:b", "ordered_to") == Value::Bool(true), "the order reached agent:1");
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
    // A cooldown, a pending cancellation, and observation demand (`propose_assignment("assignment.7")` already lifted
    // `next_assignment_seq` to 8 before tick 4 issued `assignment.8..=10`).
    k.collective_cooldowns.insert(("guild:1".into(), "field:2".into()), 9);
    // A cancellation asked of an executor and not yet taken.
    k.cancel_requests.insert("intent.9".into(), "SUSPENDED".into());
    k.set_observation_demand("agent:1", 800).unwrap();
    // A check cancelled before it falls due, and an offer on the table (AN-07).
    let later = k.schedule_event(50, 0, "check", "agent:4");
    assert!(k.cancel_scheduled(later));
    let offer = animus::agency::ProposalRecord::new("proposal.1", "agent:1", "agent:3", Value::map([("give", "food".into())]), 4, "fixture/proposal.1");
    k.negotiations.proposals.insert("proposal.1".into(), offer);
    k.negotiations.next_proposal_seq = 1;
    // A host's word waiting in its lane, offered while the transaction is prepared.
    tell(&mut k, "agent:3", "well", "dry", true.into());
    // The world's answers to a belief put and a goal put the kernel made for agent:1 (NEXUS §9): idempotency records.
    let belief_put = "fixture:belief:agent:1:market:has_food:3".to_string();
    k.belief_receipts.insert(belief_put.clone(), Receipt::new(&belief_put, Status::Completed));
    k.belief_receipt_order.push_back(belief_put.into());
    let goal_put = "fixture:goal:agent:1:acquire_food:set:3".to_string();
    k.goal_receipts.insert(goal_put.clone(), Receipt::new(&goal_put, Status::Accepted));
    k.goal_receipt_order.push_back(goal_put.into());
    assert!(!k.decision_records().is_empty(), "the host's provider answered agent:5's goal stage and the ledger holds it");
    assert!(!k.goal_choices("agent:1").is_empty(), "the actors' goal evaluations are kept");
    // A hand-over at a barrier moves agent:1's open intent to a new lease (NEXUS 13), whose outcome must then name
    // its reporter (AN-10.T3).
    let lease = k.fidelity.leases.current("agent:1").unwrap().clone();
    let handoff = nexus::HandoffRequest {
        actor_id: "agent:1".into(),
        operation_id: "fixture:handoff:1".into(),
        from_executor: lease.holder.clone(),
        to_executor: "executor:hand".into(),
        revoked_epoch: lease.epoch,
        granted_epoch: lease.epoch + 1,
        checkpoint_version: 1,
        checkpoint: nexus::ActivityHandoff::execution_checkpoint(&k, "agent:1").unwrap(),
        resource_claims: Vec::new(),
    };
    let moved = nexus::ActivityHandoff::hand_off(&mut k, &handoff).unwrap();
    assert!(moved.details.get("intents").and_then(Value::as_list).is_some_and(|l| l.contains(&"intent:hand".into())), "{:?}", moved.details);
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
    assert_eq!(r.cancel_requests, k.cancel_requests);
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
    // a new id's place. The kernel that saved it held intent.1, intent.2 and intent:hand, assignment.0 to 2, manual
    // assignment.7 (which lifted next_assignment_seq to 8), and assignment.8 to 10; its counters are written as 1
    // and 0. With agent:1's hand-made intent committed and its new order revoked, it forages and is sent again at
    // tick 5: the new ids continue past the highest the snapshot holds.
    let Value::Map(mut top) = snapshot.clone() else { unreachable!() };
    {
        let Some(Value::Map(m)) = top.get_mut("body") else { unreachable!() };
        m.insert("next_intent_seq".into(), 1.into());
        let Some(Value::Map(life)) = m.get_mut("life") else { unreachable!() };
        life.insert("next_assignment_seq".into(), 0.into());
    }
    let checksum = json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
    let mut c = loaded();
    c.restore_snapshot(&Value::Map(top)).unwrap();
    // The collective definition is content: loaded again, as a package would.
    c.collective_defs.push(company());
    assert_eq!(c.state_hash(), k.state_hash(), "a counter is not part of the state");
    let saved_intents: BTreeSet<String> = c.intents.keys().cloned().collect();
    let saved_assignments: BTreeSet<String> = c.assignments.keys().cloned().collect();
    hand_reported(&mut c);
    c.update_assignment_status("assignment.8", AssignmentStatus::Revoked).unwrap();
    c.step(5, 100).unwrap();
    assert_eq!(c.intents["intent.1"].status, IntentStatus::Failed, "no new intent took intent.1's place");
    assert!(saved_intents.iter().all(|id| c.intents.contains_key(id)), "every saved intent is still there");
    let fresh: Vec<String> = c.intents.keys().filter(|id| !saved_intents.contains(*id)).cloned().collect();
    assert_eq!(fresh, vec!["intent.3".to_string()], "and the new intent has the next id of its own");
    assert_eq!(c.assignments["assignment.0"].status, AssignmentStatus::Revoked, "no new assignment took assignment.0's place");
    assert!(saved_assignments.iter().all(|id| c.assignments.contains_key(id)), "every saved assignment is still there");
    let fresh: Vec<String> = c.assignments.keys().filter(|id| !saved_assignments.contains(*id)).cloned().collect();
    assert_eq!(fresh, vec!["assignment.11".to_string()], "and the new assignment has the next id of its own, past assignment.10");

    // From a sound snapshot, the restored kernel goes on as the saved one: the same next ids, the same state hash.
    let mut r2 = loaded();
    r2.restore_snapshot(&snapshot).unwrap();
    r2.collective_defs.push(company());
    // The host registers its decision provider again, as it does after any load.
    r2.register_decision_provider("host:pick", Box::new(Pick)).unwrap();
    for x in [&mut k, &mut r2] {
        hand_reported(x);
        x.update_assignment_status("assignment.8", AssignmentStatus::Revoked).unwrap();
    }
    for tick in [5, 7, 9] {
        k.step(tick, 100).unwrap();
        r2.step(tick, 100).unwrap();
    }
    assert!(r2.intents.contains_key("intent.3") && r2.assignments.contains_key("assignment.11"), "k: {:?} {:?}", k.intents.keys().collect::<Vec<_>>(), k.assignments.keys().collect::<Vec<_>>());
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
    Value::Map(BTreeMap::from([("body".into(), body.clone()), ("checksum".into(), json::hash(&body).into())]).into())
}

#[test]
fn a_version_1_snapshot_still_loads_under_schema_3_and_a_later_one_is_refused() {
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
    // Version 1 wrote no decision journal: the kernel starts one, empty, at the head it had (a new kernel's 0).
    assert_eq!(nexus::Provider::get_frontier(&k, nexus::journal::DECISION).unwrap().cursor, 0);
    assert!(k.event_log.is_empty());
    // It is saved again as schema 3, and that round-trips: the migrated kernel's hash is the one a kernel of this
    // schema computes (version 1 hashed the transition count, and this one does not).
    let again = k.export_snapshot();
    assert_eq!(body(&again).get("schema_version"), Some(&Value::Int(3)));
    assert_eq!(body(&again).get("journal"), Some(&Value::map([("head", 0.into()), ("events", Value::List(vec![]))])));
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

    // A snapshot of schema 2 (before the decision journal) restored into a kernel whose journal has run on: the head
    // stays where this kernel had it and the journal is empty from there, so no sequence is issued twice.
    let mut running = AnimusKernel::new(KernelConfig::new("archived", 99));
    for n in 0..5 {
        running.record_event("agent:a", "test.noted", &format!("n{n}"), "OK");
    }
    let mut v2_body = body(&again);
    if let Value::Map(m) = &mut v2_body {
        m.remove("journal");
        m.insert("schema_version".into(), 2.into());
    }
    let v2 = Value::map([("checksum", json::hash(&v2_body).into()), ("body", v2_body)]);
    running.restore_snapshot(&v2).unwrap();
    assert_eq!(nexus::Provider::get_frontier(&running, nexus::journal::DECISION).unwrap().cursor, 5, "the head is not rewound");
    assert!(running.event_log.is_empty(), "the events of the state replaced go with it");
    running.record_event("agent:a", "test.noted", "after", "OK");
    let page = nexus::Provider::read_events(&running, nexus::journal::DECISION, 5, None, &nexus::EventFilter::any(), &nexus::Observer::unrestricted("reader"), 10).unwrap();
    assert_eq!(page.events.iter().map(|e| e.event_id.as_str()).collect::<Vec<_>>(), vec!["animus:ev:6"]);

    // A later schema is refused with the kernel as it was.
    let later = archived(&ARCHIVED_V1.replace("\"schema_version\": 1", "\"schema_version\": 4"));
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

/// Rewrites one record of a snapshot's body and seals it again with a matching checksum: damage the checksum cannot see.
fn damaged(snapshot: &Value, damage: impl FnOnce(&mut Value)) -> Value {
    let mut body = body(snapshot);
    damage(&mut body);
    let checksum = json::hash(&body);
    Value::map([("body", body), ("checksum", checksum.as_str().into())])
}

/// The value at a path of `/`-separated keys and list indexes, to be rewritten.
fn at<'a>(v: &'a mut Value, path: &str) -> &'a mut Value {
    path.split('/').filter(|p| !p.is_empty()).fold(v, |v, key| match v {
        Value::Map(m) => m.get_mut(key).unwrap_or_else(|| panic!("no {key} in {path}")),
        Value::List(l) => &mut l[key.parse::<usize>().unwrap()],
        _ => panic!("{path} runs past a leaf at {key}"),
    })
}

/// BA-CAR-001 AN-11.T3: "Unsupported or corrupt snapshots fail without partial restoration." A record damaged anywhere
/// (a field of the wrong type, a name the kernel does not know, an entry missing what it needs) is refused, and the
/// kernel it was offered to is as it was; before, each of these was dropped or read as a default and the rest loaded.
#[test]
fn a_damaged_record_anywhere_is_refused_with_the_kernel_unchanged() {
    let k = fixture();
    let snapshot = k.export_snapshot();
    let damages: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
        ("a lease's epoch is text", Box::new(|b| *at(b, "state/fidelity/leases/0/epoch") = "two".into())),
        ("an agent's lifecycle is a name the kernel does not know", Box::new(|b| *at(b, "state/agents/agent:2/lifecycle") = "zombie".into())),
        ("a need is text", Box::new(|b| *at(b, "state/agents/agent:1/needs/hunger") = "hungry".into())),
        ("a capability is a number", Box::new(|b| *at(b, "state/agents/agent:3/capabilities/0") = 7.into())),
        ("a belief has no subject", Box::new(|b| {
            let Value::Map(m) = at(b, "state/beliefs/agent:1/beliefs/0") else { panic!() };
            m.remove("subject");
        })),
        ("a queued observation has no recipient", Box::new(|b| {
            let Value::Map(m) = at(b, "observation_queue/0") else { panic!() };
            m.remove("recipient");
        })),
        ("a scheduled event's due tick is text", Box::new(|b| *at(b, "scheduled_events/0/due_tick") = "soon".into())),
        ("a cooldown has no step", Box::new(|b| {
            let Value::Map(m) = at(b, "failure_cooldowns/0") else { panic!() };
            m.remove("step");
        })),
        ("a held reservation has no resource", Box::new(|b| {
            let Value::Map(m) = at(b, "state/reservations/held/0") else { panic!() };
            m.remove("resource");
        })),
        ("a collective's member is a number", Box::new(|b| *at(b, "state/collectives/guild:1/members/0") = 1.into())),
        ("an applied outcome is a number", Box::new(|b| *at(b, "applied_outcomes/0") = 3.into())),
        ("an applied outcome hash is a number", Box::new(|b| {
            let Value::Map(m) = at(b, "applied_outcome_hashes") else { panic!() };
            let key = m.keys().next().unwrap().clone();
            m.insert(key, 7.into());
        })),
        ("an applied outcome hash names no applied outcome", Box::new(|b| {
            let Value::Map(m) = at(b, "applied_outcome_hashes") else { panic!() };
            m.insert("outcome:orphan".into(), "deadbeef".into());
        })),
        ("a consumed resource amount is negative", Box::new(|b| {
            let Value::Map(m) = at(b, "outcome_consumed_resources") else { panic!() };
            let key = m.keys().next().unwrap().clone();
            m.insert(key, Value::map([("effort", (-2).into())]));
        })),
        ("a plan input revision is a number", Box::new(|b| {
            let Value::Map(m) = at(b, "plan_input_revisions") else { panic!() };
            let key = m.keys().next().unwrap().clone();
            m.insert(key, 42.into());
        })),
        ("an action retry count is negative", Box::new(|b| *at(b, "action_retry_counts/0/count") = (-1).into())),
        ("a goal retry state attempts is negative", Box::new(|b| *at(b, "goal_retry_state/0/attempts") = (-1).into())),
        ("a cancelled token is text", Box::new(|b| *at(b, "cancelled_tokens/0") = "x".into())),
        ("a request names a profile the kernel does not know", Box::new(|b| *at(b, "life/requests/agent:3/profile") = "ghostly".into())),
        ("a provider cursor is text", Box::new(|b| *at(b, "state/provider_cursors/prov:a") = "far".into())),
        ("an assignment's status is unknown", Box::new(|b| *at(b, "state/assignments/0/status") = "maybe".into())),
        // AN-10.T4: a cohort's policy decides whether its members' holdings may be redistributed; one the snapshot
        // does not name, or names as nothing the kernel knows, is not read as either.
        ("a cohort names no policy", Box::new(|b| {
            let Value::Map(m) = at(b, "state/fidelity/cohorts/cohort:1") else { panic!() };
            m.remove("policy");
        })),
        ("a cohort's policy is unknown", Box::new(|b| *at(b, "state/fidelity/cohorts/cohort:1/policy") = "averaged".into())),
        // AN-10.T3: a handed-over intent's outcome must name its reporter; a marker for no intent, or one that is not
        // a name, is not read as either.
        ("a handed-over marker names no intent", Box::new(|b| *at(b, "handed_over/0") = "intent:nobody".into())),
        ("a handed-over marker is a number", Box::new(|b| *at(b, "handed_over/0") = 4.into())),
    ];
    for (what, damage) in damages {
        let mut r = loaded();
        let before = r.export_snapshot();
        let err = r.restore_snapshot(&damaged(&snapshot, |b| damage(b))).expect_err(what);
        assert_eq!(err.code, ErrorCode::InvalidSchema, "{what}: {err:?}");
        assert_eq!(r.export_snapshot(), before, "{what}: the kernel is as it was");
    }
    // The snapshot itself, undamaged, loads.
    loaded().restore_snapshot(&snapshot).unwrap();
}

/// BA-CAR-001 AN-11.T4: "Immutable dependencies are validated or reattached explicitly"; AN-04.T3: "Profile identity and
/// version survive restoration"; addendum A12, "Save content and provider hashes". A snapshot is restored only into a
/// kernel that loaded the content, the decision profiles and the configuration it was taken under; anything else is
/// `IncompatibleVersion` with the kernel unchanged. Before, none of the three was compared and a snapshot loaded into any
/// kernel at all. An override naming a profile the kernel has not loaded is refused too, and at run time such an
/// override gives the actor nothing to choose (it failed open: every goal and action).
#[test]
fn a_snapshot_is_refused_by_a_kernel_with_other_content_profiles_or_configuration() {
    let k = fixture();
    let snapshot = k.export_snapshot();
    let refused = |r: &mut AnimusKernel, what: &str| {
        let before = r.export_snapshot();
        assert_eq!(r.restore_snapshot(&snapshot).unwrap_err().code, ErrorCode::IncompatibleVersion, "{what}");
        assert_eq!(r.export_snapshot(), before, "{what}: unchanged");
    };
    // Another configuration.
    let mut r = loaded();
    r.cfg.max_outstanding_requests = 78;
    refused(&mut r, "another configuration");
    // Another version of the content.
    let mut r = loaded();
    r.content.as_mut().unwrap().version = "0.2.0".into();
    refused(&mut r, "another content version");
    // No content at all.
    let mut r = loaded();
    r.content = None;
    refused(&mut r, "no content");
    // The profile the override names, not loaded.
    let mut r = loaded();
    r.profiles.clear();
    refused(&mut r, "the override's profile is missing");
    // A kernel that loaded what the snapshot was taken under takes it.
    let mut r = loaded();
    r.restore_snapshot(&snapshot).unwrap();
    // At run time an override to a profile that is not there gives nothing to choose, where it gave everything.
    r.profile_overrides.insert("agent:4".into(), "p:gone".into());
    let (goals, actions) = r.profile_for("agent:4");
    assert!(goals.is_empty() && actions.is_empty(), "fails closed");
}

/// Addendum A11: "Commit or abort provisional state according to the world's durable transaction decision"; A12:
/// "provisional transaction status". A kernel saved while a transaction is prepared is restored still able to go either
/// way: the world's abort takes the restored kernel back to the state the cycle found, exactly as it takes back the
/// kernel that was saved; its commit keeps the cycle's work. Before, a restored kernel kept no state to go back to and
/// an abort kept everything the cycle did.
#[test]
fn a_transaction_prepared_when_saved_can_still_be_aborted_or_committed_after_restore() {
    let mut k = fixture();
    k.commit_provisional("tx:1").unwrap();
    // A cycle in a transaction: an agent is created, observations are delivered, plans are made and intents go out.
    k.prepare_provisional("tx:2").unwrap();
    let created = Provider::submit(&mut k, &Intent { operation_id: "op:create:7".into(), issuer_id: "host".into(), actor_ref: None, action_type: animus::vocabulary::message::AGENT_CREATE.into(), schema_version: 1, effective_tick: None, expected_revisions: Default::default(), execution_epoch: None, parameters: Value::map([("agent_id", "agent:7".into()), ("archetype", "villager".into())]) }).unwrap();
    assert_eq!(created.status, Status::Completed);
    k.step(6, 100).unwrap();
    let snapshot = k.export_snapshot();
    assert!(body(&snapshot).get("provisional_before").and_then(|p| p.get("body")).is_some(), "the state before the transaction is saved");
    let mut r = loaded();
    r.restore_snapshot(&snapshot).unwrap();
    assert_eq!(r.state_hash(), k.state_hash());
    // Committed: the cycle's work stays.
    let mut c = loaded();
    c.restore_snapshot(&snapshot).unwrap();
    c.commit_provisional("tx:2").unwrap();
    assert!(c.agents.contains_key("agent:7"), "the agent created in the transaction stays when it commits");
    assert_eq!(c.tick(), 6);
    // Aborted: both go back to the same state, which is not the state they were in.
    let prepared = k.state_hash();
    k.abort_provisional("tx:2").unwrap();
    r.abort_provisional("tx:2").unwrap();
    assert_ne!(k.state_hash(), prepared, "the abort undid something");
    assert!(!r.agents.contains_key("agent:7"), "the agent created in the transaction is gone");
    assert_eq!(r.tick(), 4);
    assert_eq!(r.state_hash(), k.state_hash(), "the restored kernel aborts to where the saved one does");
    assert!(r.provisional_tx.is_empty());
}

/// BA-CAR-001 AN-11.T1, T2: what a restore did not carry. An actor's bound on memory is saved (a collective's store had
/// 0 before a restore and 64 after it, so the two runs forgot differently); the leases and cohort ledgers of the state
/// being replaced go with it when the snapshot holds none; the proposals an Observation deployment emitted survive.
#[test]
fn memory_bounds_proposals_leases_and_cohorts_restore_as_saved() {
    let roomy = || {
        let mut k = loaded();
        k.cfg.max_queue_depth = 16;
        k
    };
    let mut k = roomy();
    k.beliefs.get_mut("agent:1").unwrap().max_episodes = 3;
    let mut guild = CollectiveAgent::new("guild:1");
    guild.members.insert("agent:1".into());
    k.register_collective(guild).unwrap();
    tell(&mut k, "guild:1", "site:a", "unrest", true.into());
    k.observation_proposals.push(ActionIntent {
        intent_id: "intent.40".into(),
        agent_id: "agent:1".into(),
        action_type: "forage_in_forest".into(),
        parameters: Value::Null,
        requested_tick: 0,
        deadline_tick: Some(100),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "x/intent.40".into(),
        execution_epoch: 1,
        status: IntentStatus::Proposed,
        executor_id: DEFAULT_EXECUTOR.into(),
        progress: 0,
        reservations: vec![],
    });
    k.step(1, 100).unwrap();
    let snapshot = k.export_snapshot();
    let mut r = roomy();
    // State the restored kernel had of its own, which the snapshot does not hold.
    r.fidelity.cohorts.insert("cohort:old".into(), AggregateCohort::contract("cohort:old", &[("person:9".to_string(), BTreeMap::from([("food".into(), 1)]), vec![])]).unwrap());
    r.request_fidelity("agent:2", FidelityProfile::Embodied, Some("executor:host")).unwrap();
    assert!(r.fidelity.leases.current("agent:2").is_some());
    r.restore_snapshot(&snapshot).unwrap();
    assert_eq!(r.beliefs["agent:1"].max_episodes, 3);
    assert_eq!(r.beliefs["guild:1"], k.beliefs["guild:1"], "the collective's store, bound included");
    assert_eq!(r.observation_proposals, k.observation_proposals);
    assert!(r.fidelity.cohorts.is_empty(), "a cohort the snapshot does not hold is gone");
    assert_eq!(r.fidelity.leases.current("agent:2"), k.fidelity.leases.current("agent:2"), "and so is a lease");
    // The two forget alike from here.
    for x in [&mut k, &mut r] {
        for n in 0..5 {
            tell(x, "agent:1", "site:b", "notice", n.into());
        }
        x.step(2, 100).unwrap();
    }
    assert_eq!(r.beliefs["agent:1"].episodes(), k.beliefs["agent:1"].episodes());
    assert_eq!(r.state_hash(), k.state_hash());
}

/// BA-CAR-001 AN-11.T4: "The field inventory and round-trip tests cover all state identified as behaviorally relevant."
/// The inventory (`animus::kernel::STATE_INVENTORY`) names every field of the kernel and how it survives a save; this
/// test holds it to the struct as written, so a field added without a class fails here, and holds every persistent
/// field to the fixture's snapshot: each is written, not empty, at its path, read back the same, and in the state hash.
#[test]
fn the_state_inventory_names_every_field_and_every_persistent_one_is_saved_and_hashed() {
    let source = include_str!("../src/kernel.rs");
    let start = source.find("\npub struct AnimusKernel {").expect("the struct");
    let fields: BTreeSet<String> = source[start..]
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with('}'))
        .filter_map(|l| {
            let l = l.trim_start();
            let l = l.strip_prefix("pub ").unwrap_or(l);
            (!l.starts_with("//") && l.contains(':')).then(|| l.split(':').next().unwrap().trim().to_string())
        })
        .filter(|f| f.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        .collect();
    let inventory: BTreeMap<&str, &str> = animus::kernel::STATE_INVENTORY.iter().copied().collect();
    let listed: BTreeSet<String> = inventory.keys().map(|k| k.to_string()).collect();
    assert_eq!(fields, listed, "every field of AnimusKernel is in the inventory, and nothing else");
    // A field's own documentation says what the inventory says (GEN-06): a persistent field's doc comment does not
    // call it unsaved, outside the snapshot or a diagnostic trace, and a trace's does not call it saved.
    let mut doc = String::new();
    for line in source[start..].lines().skip(1).take_while(|l| !l.starts_with('}')) {
        let t = line.trim_start();
        if let Some(text) = t.strip_prefix("///") {
            doc.push_str(text);
            doc.push(' ');
            continue;
        }
        let field = t.strip_prefix("pub ").unwrap_or(t).split(':').next().unwrap_or("").trim();
        if let Some(class) = inventory.get(field) {
            let said = doc.to_lowercase();
            if class.starts_with("snapshot:/") {
                for denial in ["not saved", "not in the snapshot", "diagnostic only", "is a run's trace", "starts it empty", "not part of the canonical state"] {
                    assert!(!said.contains(denial), "{field} is {class}, but its documentation says {denial:?}: {doc}");
                }
            } else if *class == "diagnostic" {
                assert!(!said.contains("is saved") && !said.contains("in the snapshot"), "{field} is a trace, but its documentation says it is saved: {doc}");
            }
        }
        doc.clear();
    }
    for class in inventory.values() {
        assert!(class.starts_with("snapshot:/") || ["content", "configuration", "host", "rebuilt", "transient", "diagnostic"].contains(class), "{class}");
    }
    // The classes are right, not only present (BA-CAR-001 AN-11.T4: "cover all state identified as behaviorally
    // relevant"). What the kernel serves on the NEXUS contract as its decision journal and frontier is state: every
    // field `read_events` and `get_frontier` read is saved, or is an immutable dependency a restore validates.
    let kept = |class: &str| class.starts_with("snapshot:/") || class == "content" || class == "configuration";
    let provider_impl = &source[source.find("impl nexus::Provider for AnimusKernel").expect("the contract")..];
    for name in ["fn get_frontier(", "fn read_events("] {
        let body = &provider_impl[provider_impl.find(name).expect(name)..];
        let body = &body[..body.find("\n    fn ").unwrap_or(body.len())];
        let read: BTreeSet<&str> = body.split("self.").skip(1).map(|r| r.split(|c: char| !(c.is_ascii_lowercase() || c == '_')).next().unwrap()).filter(|f| inventory.contains_key(f)).collect();
        assert!(read.contains("journal_seq"), "{name} reads the journal head");
        for f in read {
            assert!(kept(inventory[f]), "{name} reads {f}, classed {}: the contract would answer differently after a restore", inventory[f]);
        }
    }
    // What addendum A12 says a checkpoint holds, by the fields that hold it in this kernel: each is saved, or is content
    // a restore validates (the decision profiles and their versions, `check_dependencies`).
    let a12: &[(&str, &[&str])] = &[
        ("activities", &["activities"]),
        ("routines and recurrence cursors", &["routines"]),
        ("assignment ledgers", &["assignments", "assignment_targets", "next_assignment_seq"]),
        ("collective records", &["collectives"]),
        ("adaptation keys", &["adaptation"]),
        ("controller scopes and epochs", &["fidelity", "authority_map", "profile_overrides"]),
        ("provider versions", &["decision_records", "decision_profiles"]),
        ("decision profiles", &["decision_profiles", "profile_overrides"]),
        ("continuations", &["plans", "intent_steps", "intents"]),
        ("accepted result ledger", &["decision_records"]),
        ("random stream counters", &["cfg", "tick"]),
        ("provisional transaction status", &["provisional_tx", "provisional_backup", "host_offered_in_tx"]),
    ];
    for (item, fields) in a12 {
        for f in *fields {
            assert!(kept(inventory[f]), "A12 {item}: {f} is classed {}", inventory[f]);
        }
    }
    // Spec 17 and AN-11's correction: sequence counters and idempotency records are state.
    for f in ["journal_seq", "next_intent_seq", "next_sched_token", "next_activity_seq", "next_assignment_seq", "next_reservation_seq", "applied_outcomes", "nexus_receipts", "belief_receipts", "goal_receipts"] {
        assert!(inventory[f].starts_with("snapshot:/"), "{f} is classed {}", inventory[f]);
    }
    // What is left as a trace is named here, so a field is moved there only on purpose: counters and lists the kernel
    // writes and never decides by (spec 19).
    let traces: BTreeSet<&str> = inventory.iter().filter(|(_, c)| **c == "diagnostic").map(|(f, _)| *f).collect();
    assert_eq!(traces, BTreeSet::from(["executed_scheduled", "resync_count", "backpressure_rejections", "decision_work_spent"]));
    for f in &traces {
        let reads = source.matches(&format!("self.{f}")).count();
        let writes = source.matches(&format!("self.{f}.push(")).count() + source.matches(&format!("self.{f} += 1")).count() + source.matches(&format!("{f}: self.{f}")).count() + source.matches(&format!("self.{f} = 0")).count() + source.matches(&format!("self.{f} += due.len()")).count();
        assert_eq!(reads, writes, "{f} is only written (or reported by inspect), never read to decide");
    }

    let mut k = fixture();
    k.observation_proposals.push(ActionIntent {
        intent_id: "intent.40".into(),
        agent_id: "agent:1".into(),
        action_type: "forage_in_forest".into(),
        parameters: Value::Null,
        requested_tick: 0,
        deadline_tick: None,
        expected_revisions: BTreeMap::new(),
        idempotency_key: "x/intent.40".into(),
        execution_epoch: 1,
        status: IntentStatus::Proposed,
        executor_id: DEFAULT_EXECUTOR.into(),
        progress: 0,
        reservations: vec![],
    });
    let snapshot = k.export_snapshot();
    let saved = body(&snapshot);
    let mut r = loaded();
    r.restore_snapshot(&snapshot).unwrap();
    let again = body(&r.export_snapshot());
    for (field, class) in &inventory {
        let Some(path) = class.strip_prefix("snapshot:") else { continue };
        let mut here = saved.clone();
        let value = at(&mut here, path).clone();
        let empty = matches!(&value, Value::Null) || value == Value::Map(Default::default()) || value == Value::List(vec![]) || value == Value::Int(0);
        assert!(!empty, "{field}: the fixture's snapshot holds something at {path}");
        let mut there = again.clone();
        assert_eq!(at(&mut there, path), &value, "{field}: read back the same");
        // And in the state hash: the same kernel with that part of its snapshot changed hashes differently.
        let unhashed = |v: &mut Value| animus::kernel::strip_unhashed(v);
        if !animus::kernel::UNHASHED.iter().any(|key| path == format!("/{key}") || path.starts_with(&format!("/{key}/"))) {
            let mut changed = saved.clone();
            *at(&mut changed, path) = Value::from("changed");
            let mut changed_m = changed.clone();
            unhashed(&mut changed_m);
            let mut plain = saved.clone();
            unhashed(&mut plain);
            assert_eq!(k.state_hash(), json::hash(&plain), "the state hash is the hash of the snapshot without the explanations");
            assert_ne!(json::hash(&changed_m), k.state_hash(), "{field} is in the state hash");
        }
    }
}
