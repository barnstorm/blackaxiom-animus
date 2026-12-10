//! ANIMUS Addendum 01 acceptance tests covering AN-V023 through AN-V044.

use animus::agency::*;
use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{AgentRecord, IntentStatus};
use animus::world_provider::{ReferenceGraphWorld, WorldProvider};
use nexus::{ErrorCode, Status, Value};
use animus::{GoapState, UtilityCandidate, UtilityEvaluator};
use std::collections::{BTreeMap, BTreeSet};

fn s(x: &str) -> Value {
    x.into()
}

/// AN-V023, AN-V024, AN-V025: Persistent activity survives replanning and save/restore;
/// urgent interruption suspends routine without repeating completed work; recurrence across restore creates each occurrence once.
#[test]
fn an_v023_v024_v025_activities_interrupt_resume_and_recurrence() {
    let mut k = AnimusKernel::new(KernelConfig::new("act_test", 1));
    k.create_agent(AgentRecord::new("agent:1", "worker")).unwrap();
    k.start().unwrap();

    // AN-V023: Persistent activity preserves ID & confirmed progress across replanning & save/restore
    let mut act = ActivityInstance::new("activity.shift.1", "demo:work_shift", "agent:1", 8, 1);
    act.conflict_scope = "labor".into();
    k.start_activity(act).unwrap();
    k.activities.get_mut("activity.shift.1").unwrap().record_confirmed_progress(3).unwrap();
    k.activities.get_mut("activity.shift.1").unwrap().active_plan_id = Some("plan.v2".into());

    // AN-V024: Urgent work interrupts active activity, preserving confirmed_units = 3
    let suspended = k.interrupt_for_urgent("agent:1", "labor", "FIRE_ALARM").unwrap();
    assert_eq!(suspended, vec!["activity.shift.1".to_string()]);
    assert_eq!(k.activities["activity.shift.1"].status, ActivityStatus::Suspended);
    assert_eq!(k.activities["activity.shift.1"].confirmed_units, 3);

    // Save & restore preserves activity ID, status, and confirmed progress
    let snap = k.export_snapshot();
    let mut r = AnimusKernel::new(KernelConfig::new("act_test", 1));
    r.restore_snapshot(&snap).unwrap();
    assert_eq!(r.activities["activity.shift.1"].confirmed_units, 3);
    assert_eq!(r.activities["activity.shift.1"].status, ActivityStatus::Suspended);

    // Resume and finish remaining 5 units (3 + 5 = 8 -> Completed, never repeating first 3 units)
    r.resume_activity("activity.shift.1").unwrap();
    r.activities.get_mut("activity.shift.1").unwrap().record_confirmed_progress(5).unwrap();
    assert_eq!(r.activities["activity.shift.1"].status, ActivityStatus::Completed);

    // AN-V025: Routine recurrence across save/restore creates each due occurrence exactly once
    let mut rk = AnimusKernel::new(KernelConfig::new("rec_test", 1));
    rk.create_agent(AgentRecord::new("agent:1", "guard")).unwrap();
    let mut routine = RoutineDef::new("routine:patrol", "agent:1", "demo:patrol", 5, 2);
    routine.max_overlap = 10;
    rk.register_routine(routine).unwrap();
    rk.start().unwrap();
    rk.step(2, 10).unwrap();
    assert_eq!(rk.routines["routine:patrol"].created_keys.len(), 1);

    let rsnap = rk.export_snapshot();
    let mut rk2 = AnimusKernel::new(KernelConfig::new("rec_test", 1));
    rk2.restore_snapshot(&rsnap).unwrap();
    rk2.start().unwrap();
    rk2.step(7, 10).unwrap();
    // Only occurrence #1 (tick 2) and #2 (tick 7) exist — no duplicate for #1
    assert_eq!(rk2.routines["routine:patrol"].created_keys.len(), 2);
    assert!(rk2.routines["routine:patrol"].created_keys.contains("routine:patrol:1"));
    assert!(rk2.routines["routine:patrol"].created_keys.contains("routine:patrol:2"));
}

/// AN-V026, AN-V041, AN-V042, AN-V044: 1000-tick autonomous continuity, 10000-tick long-duration load
/// within backlog limits, nonspatial operation, and standalone execution.
#[test]
fn an_v026_v041_v042_v044_continuity_long_duration_and_nonspatial() {
    let mut cfg = KernelConfig::new("nonspatial_long", 7);
    cfg.max_agents = 10;
    let mut k = AnimusKernel::new(cfg);
    // AN-V042: Agents have NO location/position/embodiment records
    let a = AgentRecord::new("agent:abstract", "broker");
    assert!(a.location.is_none());
    k.create_agent(a).unwrap();
    let mut routine = RoutineDef::new("routine:audit", "agent:abstract", "demo:audit", 100, 100);
    routine.max_overlap = 200;
    k.register_routine(routine).unwrap();
    k.start().unwrap();

    // AN-V026: 1000 logical ticks of recurring autonomous activity without player input
    k.step(1000, 1000).unwrap();
    assert_eq!(k.tick(), 1000);
    assert_eq!(k.routines["routine:audit"].created_keys.len(), 10);

    // AN-V041: 10000 ticks sustained without unbounded backlog
    for chunk in 1..=9 {
        k.step(1000 + chunk * 1000, 1000).unwrap();
    }
    assert_eq!(k.tick(), 10_000);
    assert_eq!(k.routines["routine:audit"].created_keys.len(), 100);
    assert_eq!(k.backpressure_rejections, 0);
}

/// AN-V027, AN-V028, AN-V029: Disruption replanning, behavioral diversity from distinct preferences, and resource contention.
#[test]
fn an_v027_v028_v029_disruption_diversity_and_contention() {
    // AN-V027: Informed agent revises plan on supplier disruption
    let mut k = AnimusKernel::new(KernelConfig::new("disrupt", 1));
    let mut a = AgentRecord::new("agent:1", "buyer");
    a.capabilities = BTreeSet::from(["buy".into()]);
    k.create_agent(a).unwrap();
    k.goals.push(GoalDef {
        id: "get_grain".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("has_grain".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
    eligibility: Default::default(),
    terms: vec![],
    });
    k.actions = vec![
        AgentActionDef {
            id: "buy_sup1".into(),
            preconditions: GoapState::from([("sup1.open".into(), true.into())]),
            predicted_effects: GoapState::from([("has_grain".into(), true.into())]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["buy".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
        AgentActionDef {
            id: "buy_sup2".into(),
            preconditions: GoapState::from([("sup2.open".into(), true.into())]),
            predicted_effects: GoapState::from([("has_grain".into(), true.into())]),
            cost: 3,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["buy".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
    ];
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "sup1".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "sup2".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["buy_sup1"]);
    // Disruption: sup1 closes
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "sup1".into(), predicate: "open".into(), value: false.into(), tick: 1, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.step(2, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["buy_sup2"]);

    // AN-V028: Two agents with different preferences choose different eligible actions
    let mut eval_a = UtilityEvaluator::default();
    eval_a.weights.insert("safety".into(), 3);
    eval_a.weights.insert("profit".into(), 1);
    let mut eval_b = UtilityEvaluator::default();
    eval_b.weights.insert("safety".into(), 1);
    eval_b.weights.insert("profit".into(), 3);
    let cands = vec![
        UtilityCandidate { id: "safe_route".into(), eligible: true, factors: BTreeMap::from([("safety".into(), 400), ("profit".into(), 100)]), payload: Value::Null },
        UtilityCandidate { id: "risky_route".into(), eligible: true, factors: BTreeMap::from([("safety".into(), 100), ("profit".into(), 400)]), payload: Value::Null },
    ];
    assert_eq!(eval_a.evaluate(&cands, 10).ranked[0].0, "safe_route");
    assert_eq!(eval_b.evaluate(&cands, 10).ranked[0].0, "risky_route");

    // AN-V029: Resource contention cannot overdraw finite stock
    let mut w = ReferenceGraphWorld::new("market_w");
    w.set_stock("depot", "ore", 5);
    assert_eq!(w.submit("o1", "consume_stock", &Value::map([("location", s("depot")), ("resource", s("ore")), ("amount", 3.into())])).unwrap().status, Status::Completed);
    assert_eq!(w.submit("o2", "consume_stock", &Value::map([("location", s("depot")), ("resource", s("ore")), ("amount", 3.into())])).unwrap().status, Status::Rejected);
    assert_eq!(w.available_stock("depot", "ore"), 2);
}

/// AN-V030, AN-V031, AN-V032: Collective agency, delegation safety (unauthorized & cyclic rejection), and bounded idempotent social adaptation.
#[test]
fn an_v030_v031_v032_collectives_delegation_safety_and_adaptation() {
    let mut k = AnimusKernel::new(KernelConfig::new("coll", 1));
    let mut guild = CollectiveAgent::new("guild:1");
    guild.members.insert("agent:1".into());
    // A nested collective, which counts its parent among its members (A5.1: "A membership graph need not be a tree").
    guild.members.insert("guild:2".into());
    guild.delegated_scopes.insert("harvest".into());
    k.register_collective(guild).unwrap();

    let mut sub_guild = CollectiveAgent::new("guild:2");
    sub_guild.delegated_scopes.insert("harvest".into());
    sub_guild.members.insert("guild:1".into());
    k.register_collective(sub_guild).unwrap();

    // AN-V030: Authorized collective assigns task and receives outcome
    let a1 = AssignmentRecord {
        assignment_id: "asg:1".into(),
        issuer_id: "guild:1".into(),
        recipient_id: "guild:2".into(),
        activity_def_id: "demo:harvest".into(),
        scope: "harvest".into(),
        priority_class: 10,
        deadline_tick: Some(50),
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "shortage".into(),
    };
    k.propose_assignment(a1).unwrap();
    k.update_assignment_status("asg:1", AssignmentStatus::Accepted).unwrap();
    k.update_assignment_status("asg:1", AssignmentStatus::Active).unwrap();

    // AN-V031: Cyclic delegation (guild:2 -> guild:1 while guild:1 -> guild:2 is active) rejected!
    let cyclic = AssignmentRecord {
        assignment_id: "asg:cyc".into(),
        issuer_id: "guild:2".into(),
        recipient_id: "guild:1".into(),
        activity_def_id: "demo:harvest".into(),
        scope: "harvest".into(),
        priority_class: 10,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "loop".into(),
    };
    assert_eq!(k.propose_assignment(cyclic).unwrap_err().code, ErrorCode::InvalidSchema);

    // AN-V031: Unauthorized scope rejected
    let unauth = AssignmentRecord {
        assignment_id: "asg:bad".into(),
        issuer_id: "guild:1".into(),
        recipient_id: "agent:1".into(),
        activity_def_id: "demo:war".into(),
        scope: "military".into(),
        priority_class: 10,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "unauth".into(),
    };
    assert_eq!(k.propose_assignment(unauth).unwrap_err().code, ErrorCode::NotAuthorised);

    // Complete original assignment
    k.update_assignment_status("asg:1", AssignmentStatus::Fulfilled).unwrap();
    assert_eq!(k.assignments["asg:1"].status, AssignmentStatus::Fulfilled);

    // AN-V032: Social adaptation — bounded, idempotent, rejects concealed evidence
    k.adaptation.register_rule(AdaptationRule {
        rule_id: "trust_update".into(),
        target_field: "trust:guild:2".into(),
        min_value: 0,
        max_value: 1000,
        learning_rate: 500,
    });
    // Concealed evidence rejected
    assert_eq!(k.adaptation.adapt("trust_update", "agent:1", "ev:secret", 1000, false).unwrap_err().code, ErrorCode::NotAuthorised);
    // Permitted evidence updates from default 500 -> 750
    let v1 = k.adaptation.adapt("trust_update", "agent:1", "ev:1", 1000, true).unwrap();
    assert_eq!(v1, Some(750));
    // Duplicate source key is ignored (idempotent)
    assert_eq!(k.adaptation.adapt("trust_update", "agent:1", "ev:1", 1000, true).unwrap(), None);
    assert_eq!(k.adaptation.estimate("agent:1", "trust:guild:2"), Some(750));
}

/// AN-V033, AN-V034, AN-V035, AN-V036, AN-V037, AN-V038, AN-V039, AN-V040, AN-V043:
/// Native callback, external provider, mixed profile, controller transfer, budget exhaustion,
/// model isolation, same-tick provisional abort, fidelity calibration, and recorded replay.
#[test]
fn an_v033_to_v043_providers_transfer_calibration_provisional_and_replay() {
    let mut k = AnimusKernel::new(KernelConfig::new("prov_test", 11));
    k.create_agent(AgentRecord::new("agent:1", "pilot")).unwrap();
    let act = ActivityInstance::new("act:1", "demo:mission", "agent:1", 10, 1);
    k.start_activity(act).unwrap();
    k.activities.get_mut("act:1").unwrap().record_confirmed_progress(4).unwrap();

    // AN-V033, AN-V034, AN-V035 (native callback, external provider, mixed profile) are proven at the decision
    // point: tests/decision_point.rs (decision D1 (a), 2026-12-02). AN-V036, AN-V037, AN-V038 (controller
    // transfer, budget exhaustion, hypothetical isolation) are ORACLE runtime requirements and are proven in
    // blackaxiom-oracle/tests/oracle_acceptance.rs; ANIMUS no longer holds an ORACLE runtime.
    // AN-V039: Same-tick provisional abort discards provisional activity/adaptation state cleanly
    k.prepare_provisional("tick:5").unwrap();
    k.activities.get_mut("act:1").unwrap().record_confirmed_progress(2).unwrap();
    assert_eq!(k.activities["act:1"].confirmed_units, 6);
    k.abort_provisional("tick:5").unwrap();
    assert_eq!(k.activities["act:1"].confirmed_units, 4); // rolled back!

    // AN-V040: Fidelity calibration fixture verifies exact invariants & statistical tolerance
    let fix = CalibrationFixture { action_class: "trade".into(), max_duration_delta: 2, max_success_rate_delta: 50 };
    let abs_sample = CalibrationSample { duration_ticks: 10, conserved_resources: BTreeMap::from([("food".into(), 100)]), obligations_fulfilled: 5, success_rate_permille: 820 };
    let emb_ok = CalibrationSample { duration_ticks: 11, conserved_resources: BTreeMap::from([("food".into(), 100)]), obligations_fulfilled: 5, success_rate_permille: 800 };
    let emb_bad = CalibrationSample { duration_ticks: 11, conserved_resources: BTreeMap::from([("food".into(), 99)]), obligations_fulfilled: 5, success_rate_permille: 800 };
    assert!(fix.verify(&abs_sample, &emb_ok).passed);
    assert!(!fix.verify(&abs_sample, &emb_bad).passed);

    // AN-V043 (recorded replay with no live dispatch) is an ORACLE recorded-provider requirement and is proven in
    // blackaxiom-oracle/tests/oracle_acceptance.rs; the kernel's own save/restore replay is covered by the
    // acceptance suite (animus_100pct_..._full_restore).
}

/// AN-V039: "Failed world tick discards provisional decision state and random draws." (addendum A11: "Commit or
/// abort provisional state according to the world's durable transaction decision"; NEXUS §11: "Commit the
/// associated A-Life decision state only when PWSE commits the tick; otherwise discard or restore it"). A decision
/// cycle changes the tick, the actors (their goal, their needs, when they next decide), their plans and beliefs,
/// the event log and the rest of what a step touches; an abort puts every one of them back as it was before the
/// cycle, so the next tick decides from the same state.
#[test]
fn an_v039_an_abort_restores_what_the_cycle_changed() {
    let mut k = AnimusKernel::new(KernelConfig::new("abort_test", 5));
    k.need_rules.push(animus::motivation::NeedRule { need: "hunger".into(), rate_per_tick: 7, threshold: 900 });
    k.goals.push(GoalDef {
        id: "goal:open".into(),
        priority_class: 1, urgency: 500, preference: 0, obligation: 0, expected_benefit: 0, estimated_cost: 0, risk: 0,
        desired_state: GoapState::from([("door.open".into(), true.into())]), min_commitment_ticks: 1, interruptible: true, need_trigger: None,
        eligibility: GoapState::new(), terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "action:open".into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([("door.open".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    });
    k.create_agent(AgentRecord::new("agent:1", "porter")).unwrap();
    k.start().unwrap();
    // An observation waiting for the cycle: a belief the cycle forms.
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "door".into(), predicate: "closed".into(), value: true.into(), tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();

    // The whole state hash before the transaction: what the abort returns to, transaction status included.
    let hash = k.state_hash();
    k.prepare_provisional("tx:1").unwrap();
    let (agents, plans, beliefs, tick, cooldowns, assignments) = (k.agents.clone(), k.plans.clone(), k.beliefs.clone(), k.tick(), k.failure_cooldowns.clone(), k.assignments.clone());
    let log: Vec<_> = k.event_log.iter().cloned().collect();
    let state = k.canonical_state();

    // The cycle: one tick, in which a goal is selected, a plan is made, a need advances, the waiting belief is
    // formed, the tick moves, events are logged and an intent is dispatched and handed over.
    k.step(1, 100).unwrap();
    let handed = k.take_dispatched();
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].status, IntentStatus::Running);
    assert_eq!(k.tick(), tick + 1);
    assert_eq!(k.agents["agent:1"].current_goal.as_deref(), Some("goal:open"));
    assert_eq!(k.plans["agent:1"].steps, vec!["action:open"]);
    assert_eq!((k.agents["agent:1"].needs.get("hunger"), agents["agent:1"].needs.get("hunger")), (Some(&7), None), "the need advanced");
    assert_eq!(k.beliefs["agent:1"].get("door", "closed"), &true.into(), "the waiting belief was formed");
    assert!(k.event_log.len() > log.len(), "the cycle logged its decisions");
    assert_eq!(k.intents.len(), 1, "the intent is in the journal");
    let reached = k.state_hash();
    // What else the provisional window may change, as an order or a refusal applied inside it would.
    k.failure_cooldowns.insert(("agent:1".into(), "action:open".into()), 9);
    k.assignments.insert("asg:1".into(), AssignmentRecord {
        assignment_id: "asg:1".into(), issuer_id: "guild:1".into(), recipient_id: "agent:1".into(), activity_def_id: "demo:work".into(), scope: "yard".into(),
        priority_class: 1, deadline_tick: Some(5), compulsory: false, status: AssignmentStatus::Proposed, cause: "test".into(),
    });

    // The world's tick failed: the cycle is aborted.
    k.abort_provisional("tx:1").unwrap();
    assert_eq!(k.tick(), tick, "the tick is back");
    assert_eq!(k.agents, agents, "the actors are as they were: goal, needs, next decision");
    assert_eq!(k.plans, plans, "no plan of the aborted cycle stands");
    assert_eq!(k.beliefs, beliefs, "no belief of the aborted cycle stands");
    assert_eq!(k.failure_cooldowns, cooldowns);
    assert_eq!(k.assignments, assignments);
    assert_eq!(k.event_log.iter().cloned().collect::<Vec<_>>(), log, "the aborted cycle left no events");
    assert!(k.intents.is_empty(), "and dispatched nothing: the intent went with it");
    assert!(k.provisional_tx.is_empty(), "the transaction is closed");
    assert_eq!(k.canonical_state(), state, "the state is the one before the cycle, to the hash");
    assert_eq!(k.state_hash(), hash);

    // The observation the aborted cycle consumed is still waiting: the next tick, in the same transaction again,
    // decides as that one did.
    k.prepare_provisional("tx:1").unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.beliefs["agent:1"].get("door", "closed"), &true.into(), "the waiting belief is formed now");
    assert_eq!(k.plans["agent:1"].steps, vec!["action:open"]);
    assert_eq!(k.take_dispatched().len(), 1);
    assert_eq!(k.state_hash(), reached, "tick for tick, the same state the aborted cycle reached: nothing of it leaks into the next");
}
