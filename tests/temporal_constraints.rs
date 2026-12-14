//! BA-CAR-001 AN-06.T1 & T3: Temporal feasibility, reservations, and temporal reevaluation.

use animus::agency::ActivityInstance;
use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef, TemporalConstraint};
use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
use nexus::{ErrorCode, Value};
use std::collections::{BTreeMap, BTreeSet};

fn step_once(k: &mut AnimusKernel) {
    let next = k.tick() + 1;
    k.step(next, 100).unwrap();
}

fn make_goal(id: &str, desired_key: &str) -> GoalDef {
    let mut desired_state = BTreeMap::new();
    desired_state.insert(desired_key.into(), Value::Bool(true));
    GoalDef {
        id: id.into(),
        priority_class: 10,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 50,
        estimated_cost: 0,
        risk: 0,
        desired_state,
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::new(),
        terms: Vec::new(),
    }
}

fn make_action(id: &str, cost: i64, duration_ticks: i64, reservations: &[&str], eff: &str) -> AgentActionDef {
    let mut predicted_effects = BTreeMap::new();
    predicted_effects.insert(eff.into(), Value::Bool(true));
    AgentActionDef {
        id: id.into(),
        preconditions: BTreeMap::new(),
        predicted_effects,
        cost,
        duration_ticks,
        required_capabilities: BTreeSet::new(),
        required_reservations: reservations.iter().map(|s| (*s).into()).collect(),
        interruptible: true,
        parameters: Vec::new(),
    }
}

#[test]
fn the_decision_pipeline_rejects_an_action_sequence_that_misses_a_deadline_or_window() {
    let mut k = AnimusKernel::new(KernelConfig::new("an06-t1", 1));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:a", "worker")).unwrap();
    k.goals.push(make_goal("goal:deliver", "pkg.delivered"));

    // Cheap but slow action (cost 1, duration 20) vs costlier but fast action (cost 5, duration 4).
    k.actions.push(make_action("deliver_slow", 1, 20, &[], "pkg.delivered"));
    k.actions.push(make_action("deliver_fast", 5, 4, &[], "pkg.delivered"));

    // Deadline at tick 10: at tick 1, deliver_slow finishes at 21 (> 10), deliver_fast finishes at 5 (<= 10).
    k.set_goal_temporal(
        "goal:deliver",
        TemporalConstraint { earliest_tick: Some(1), deadline_tick: Some(10) },
    );

    step_once(&mut k);

    let plan = k.plans.get("agent:a").expect("feasible fast alternative selected");
    assert_eq!(plan.steps, vec!["deliver_fast"], "slow sequence rejected; feasible alternative selected");

    // Now tighten deadline to tick 3 (from tick 2, even deliver_fast takes 4 -> finishes at 6 > 3): infeasible!
    k.plans.remove("agent:a");
    k.intents.clear();
    k.set_goal_temporal(
        "goal:deliver",
        TemporalConstraint { earliest_tick: Some(2), deadline_tick: Some(3) },
    );
    k.agents.get_mut("agent:a").unwrap().next_decision_tick = 2;

    step_once(&mut k);

    assert!(!k.plans.contains_key("agent:a"), "infeasible sequence must not produce a plan");
    assert!(
        k.event_log.iter().any(|e| e.event_type == "plan.rejected" && e.reason_code == "INFEASIBLE_TEMPORAL"),
        "pipeline logs INFEASIBLE_TEMPORAL when no sequence fits the window/deadline"
    );
}

#[test]
fn concurrent_activities_respect_shared_resource_and_execution_constraints() {
    let mut k = AnimusKernel::new(KernelConfig::new("an06-t3a", 2));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:smith1", "smith")).unwrap();
    k.create_agent(AgentRecord::new("agent:smith2", "smith")).unwrap();

    // Shared resource "forge.anvil" has capacity 1.
    k.resource_capacities.insert("forge.anvil".into(), 1);
    // Shared execution conflict scope "forge_floor" has max 1 concurrent active activity.
    k.scope_capacities.insert("forge_floor".into(), 1);

    k.goals.push(make_goal("goal:forge", "blade.forged"));
    k.actions.push(make_action("hammer_blade", 1, 5, &["forge.anvil"], "blade.forged"));

    step_once(&mut k);

    // Only ONE of the two smiths may hold the single-capacity anvil reservation and dispatch an intent.
    let active_intents: Vec<_> = k.intents.values().filter(|i| !i.status.is_terminal()).collect();
    assert_eq!(active_intents.len(), 1, "shared resource capacity 1 prevents concurrent over-allocation");
    assert_eq!(active_intents[0].reservations.len(), 1, "dispatched intent records its reservation");
    assert!(
        k.event_log.iter().any(|e| e.event_type == "reservation.conflict"),
        "second agent logs reservation.conflict instead of exceeding shared resource limit"
    );

    // Once the first smith's intent completes, the reservation is released and the second smith can proceed.
    let first_intent_id = active_intents[0].intent_id.clone();
    let first_agent = active_intents[0].agent_id.clone();
    k.apply_outcome(ActionOutcome {
        intent_id: first_intent_id,
        outcome_id: "out.1".into(),
        status: IntentStatus::Committed,
        completion_tick: 1,
        effects: Value::Null,
        event_refs: Vec::new(),
        reason_code: "OK".into(),
    })
    .unwrap();
    // Mark first smith's goal already met so only second smith needs the anvil next tick.
    k.push_observation(Observation {
        recipient: first_agent,
        subject: "blade".into(),
        predicate: "forged".into(),
        value: Value::Bool(true),
        tick: 2,
        source: "world".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    step_once(&mut k);
    let second_intents: Vec<_> = k.intents.values().filter(|i| !i.status.is_terminal()).collect();
    assert_eq!(second_intents.len(), 1, "released reservation allows second agent to proceed");

    // Execution scope constraint: second concurrent activity in "forge_floor" is rejected.
    let mut act1 = ActivityInstance::new("act.1", "forge_shift", "agent:smith1", 4, 2);
    act1.conflict_scope = "forge_floor".into();
    k.start_activity(act1).unwrap();

    let mut act2 = ActivityInstance::new("act.2", "forge_shift", "agent:smith2", 4, 2);
    act2.conflict_scope = "forge_floor".into();
    let err = k.start_activity(act2).unwrap_err();
    assert_eq!(err.code, ErrorCode::WorkLimitReached, "concurrent activity cannot exceed execution scope capacity");

    // A routine's occurrence is bound by the same scope: while act.1 holds the floor, the second smith's routine
    // creates nothing and says why.
    let mut shift = animus::agency::RoutineDef::new("routine:shift", "agent:smith2", "forge_shift", 1, k.tick() + 1);
    shift.conflict_scope = "forge_floor".into();
    k.register_routine(shift).unwrap();
    step_once(&mut k);
    assert_eq!(k.activities.values().filter(|a| a.conflict_scope == "forge_floor" && !a.status.is_terminal()).count(), 1, "the floor holds one");
    assert!(k.event_log.iter().any(|e| e.event_type == "routine.occurrence_created" && e.reason_code == "SCOPE_FULL"));
}

#[test]
fn a_change_in_a_temporal_dependency_causes_reevaluation() {
    let mut k = AnimusKernel::new(KernelConfig::new("an06-t3b", 3));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:runner", "courier")).unwrap();

    k.goals.push(make_goal("goal:deliver", "pkg.delivered"));
    // Cheap slow route (cost 1, duration 10) vs costlier fast route (cost 4, duration 2).
    k.actions.push(make_action("route_scenic", 1, 10, &[], "pkg.delivered"));
    k.actions.push(make_action("route_express", 4, 2, &[], "pkg.delivered"));

    // Initial generous deadline: tick 20 -> chooses cheaper route_scenic.
    k.set_goal_temporal(
        "goal:deliver",
        TemporalConstraint { earliest_tick: Some(1), deadline_tick: Some(20) },
    );

    step_once(&mut k);
    assert_eq!(k.plans["agent:runner"].steps, vec!["route_scenic"]);
    let scenic = k.take_dispatched();
    assert_eq!(scenic.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["route_scenic"], "sent under the generous deadline");

    // Deadline moves earlier to tick 5: route_scenic (duration 10) can no longer finish in time!
    k.report_temporal_change(
        "goal:deliver",
        TemporalConstraint { earliest_tick: Some(1), deadline_tick: Some(5) },
    );
    assert!(!k.plans["agent:runner"].valid, "temporal dependency change invalidates affected plan");
    // The scenic run the courier's executor has under way cannot finish by tick 5: the executor is asked to stop it,
    // not left to run it, and answers.
    assert_eq!(k.take_cancellations(), vec![(scenic[0].intent_id.clone(), "WINDOW_CHANGED".to_string())]);
    assert!(k.event_log.iter().any(|e| e.event_type == "intent.cancelled" && e.correlation_id == scenic[0].intent_id && e.reason_code == "WINDOW_CHANGED_REQUESTED"));
    k.apply_outcome(ActionOutcome { intent_id: scenic[0].intent_id.clone(), outcome_id: "scenic:stopped".into(), status: IntentStatus::Cancelled, completion_tick: 1, effects: Value::Null, event_refs: Vec::new(), reason_code: "STOPPED".into() }).unwrap();
    assert!(k.agents["agent:runner"].next_decision_tick <= k.tick() + 1, "affected agent woken for immediate reevaluation");

    step_once(&mut k);
    assert_eq!(
        k.plans["agent:runner"].steps,
        vec!["route_express"],
        "reevaluation selects the route that meets the tightened deadline"
    );
}

fn chained(id: &str, pre: Option<&str>, eff: &str, reservations: &[&str]) -> AgentActionDef {
    let mut a = make_action(id, 1, 1, reservations, eff);
    if let Some(p) = pre {
        a.preconditions.insert(p.into(), Value::Bool(true));
    }
    a
}

fn report(k: &mut AnimusKernel, intent_id: &str, status: IntentStatus) {
    let tick = k.tick();
    k.apply_outcome(ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("{intent_id}:{}", status.as_str()), status, completion_tick: tick, effects: Value::Null, event_refs: Vec::new(), reason_code: "OK".into() }).unwrap();
}

/// AN-06.T1: "The decision pipeline rejects an action sequence that cannot meet a required deadline or execution
/// window." A window that opens later than now holds the step until it opens: nothing is sent at ticks 1 to 4, and
/// the delivery goes out at 5. A collective's goal is held to its deadline as an actor's is: no shared plan can finish
/// in time, so plan.rejected says INFEASIBLE_TEMPORAL and nobody is assigned anything (before, the collective's
/// search was given no window and the haul was assigned).
#[test]
fn nothing_is_sent_before_the_window_opens_and_a_collective_plan_must_meet_its_deadline() {
    let mut k = AnimusKernel::new(KernelConfig::new("an06-window", 3));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:runner", "courier")).unwrap();
    k.goals.push(make_goal("goal:deliver", "pkg.delivered"));
    k.actions.push(make_action("route_express", 1, 2, &[], "pkg.delivered"));
    k.set_goal_temporal("goal:deliver", TemporalConstraint { earliest_tick: Some(5), deadline_tick: Some(20) });
    for tick in 1..5 {
        step_once(&mut k);
        assert!(k.take_dispatched().is_empty(), "tick {tick}: the window is not open");
    }
    step_once(&mut k);
    let sent = k.take_dispatched();
    assert_eq!(sent.iter().map(|i| (i.action_type.as_str(), i.requested_tick)).collect::<Vec<_>>(), [("route_express", 5)], "sent as the window opens");

    let mut k = AnimusKernel::new(KernelConfig::new("an06-collective", 3));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:hauler", "hauler")).unwrap();
    k.goals.push(make_goal("goal:stock", "store.stocked"));
    k.actions.push(make_action("haul_slowly", 1, 10, &[], "store.stocked"));
    let mut crew = animus::agency::CollectiveAgent::new("collective:crew");
    crew.members.insert("agent:hauler".into());
    crew.delegated_scopes.insert("*".into());
    crew.autonomous = true;
    k.register_collective(crew).unwrap();
    k.set_agent_goal_temporal("collective:crew", "goal:stock", TemporalConstraint { earliest_tick: None, deadline_tick: Some(5) });
    step_once(&mut k);
    assert!(k.event_log.iter().any(|e| e.entity == "collective:crew" && e.event_type == "plan.rejected" && e.reason_code == "INFEASIBLE_TEMPORAL"), "the ten-tick haul cannot meet tick 5");
    assert!(k.assignments.is_empty() && k.collectives["collective:crew"].shared_plan.is_empty());
}

/// AN-06.T2: "An interrupted activity resumes from confirmed progress without repeating committed work." The crafter's
/// activity for its goal is three units, one per committed step of a chained plan (cut, shape, polish; shaping holds
/// the bench). The kernel holds each intent and reservation the activity sends. Urgent work interrupts it while the
/// shaping has been sent and not taken: the shaping is cancelled and its bench released, the activity is suspended,
/// and nothing is sent while it is. Resumed, the shaping goes out again, not the cut. The second interruption finds
/// the shaping under way: its executor is asked to stop it, and the activity waits, suspending, until the outcome
/// comes; the executor had finished it, and that counts. Resumed once more,
/// the polish completes it, each step committed exactly once.
#[test]
fn an_interrupted_activity_resumes_from_its_confirmed_progress_without_repeating_committed_work() {
    let mut k = AnimusKernel::new(KernelConfig::new("an06-resume", 3));
    k.start().unwrap();
    k.create_agent(AgentRecord::new("agent:crafter", "crafter")).unwrap();
    k.resource_capacities.insert("bench".into(), 1);
    k.goals.push(make_goal("goal:craft", "blade.polished"));
    k.actions.extend([chained("cut", None, "blade.cut", &[]), chained("shape", Some("blade.cut"), "blade.shaped", &["bench"]), chained("polish", Some("blade.shaped"), "blade.polished", &[])]);
    let mut work = ActivityInstance::new("activity.craft", "craft", "agent:crafter", 3, 0);
    work.goal_refs = vec!["goal:craft".into()];
    work.conflict_scope = "workshop".into();
    k.start_activity(work).unwrap();
    let mut committed: Vec<String> = Vec::new();
    let act = |k: &AnimusKernel| k.activities["activity.craft"].clone();

    step_once(&mut k);
    let cut = k.take_dispatched();
    assert_eq!(cut.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["cut"]);
    assert_eq!(act(&k).active_intent_ids, vec![cut[0].intent_id.clone()], "the kernel holds the activity's intent");
    report(&mut k, &cut[0].intent_id, IntentStatus::Committed);
    committed.push("cut".into());
    assert_eq!((act(&k).confirmed_units, act(&k).active_intent_ids.len()), (1, 0), "confirmed from the outcome");

    step_once(&mut k);
    // Sent, and not yet taken by the crafter's executor.
    let shape: Vec<_> = k.intents.values().filter(|i| i.status == IntentStatus::Dispatched).cloned().collect();
    assert_eq!(shape.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["shape"]);
    assert_eq!(act(&k).reservation_refs, shape[0].reservations, "and the reservation it holds");
    assert!(!shape[0].reservations.is_empty());
    assert_eq!(k.interrupt_for_urgent("agent:crafter", "workshop", "FIRE").unwrap(), vec!["activity.craft".to_string()]);
    assert_eq!(k.intents[&shape[0].intent_id].status, IntentStatus::Cancelled, "the shaping nobody had taken is cancelled");
    assert!(k.take_dispatched().is_empty(), "and never reaches the executor");
    assert_eq!(act(&k).status, animus::agency::ActivityStatus::Suspended);
    assert!(act(&k).reservation_refs.is_empty() && act(&k).active_intent_ids.is_empty(), "its bench is released");
    assert_eq!(act(&k).confirmed_units, 1, "progress kept");
    for _ in 0..2 {
        step_once(&mut k);
        assert!(k.take_dispatched().is_empty(), "nothing is sent while the activity is suspended");
    }

    k.resume_activity("activity.craft").unwrap();
    step_once(&mut k);
    let again = k.take_dispatched();
    assert_eq!(again.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["shape"], "it picks up at the shaping, not the cut");
    k.interrupt_for_urgent("agent:crafter", "workshop", "FLOOD").unwrap();
    assert_eq!(act(&k).status, animus::agency::ActivityStatus::Suspending, "the shaping under way is waited for");
    assert_eq!(k.take_cancellations(), vec![(again[0].intent_id.clone(), "SUSPENDED".to_string())], "its executor is asked to stop");
    assert_eq!(k.intents[&again[0].intent_id].status, IntentStatus::Running);
    report(&mut k, &again[0].intent_id, IntentStatus::Committed);
    committed.push("shape".into());
    assert_eq!((act(&k).status, act(&k).confirmed_units), (animus::agency::ActivityStatus::Suspended, 2), "its outcome counts, then the activity is suspended");

    k.resume_activity("activity.craft").unwrap();
    step_once(&mut k);
    let polish = k.take_dispatched();
    assert_eq!(polish.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["polish"]);
    report(&mut k, &polish[0].intent_id, IntentStatus::Committed);
    committed.push("polish".into());
    assert_eq!((act(&k).status, act(&k).confirmed_units), (animus::agency::ActivityStatus::Completed, 3));
    let done: Vec<String> = k.intents.values().filter(|i| i.status == IntentStatus::Committed).map(|i| i.action_type.clone()).collect();
    assert_eq!(done, committed, "each step committed exactly once");
}
