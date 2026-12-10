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
    k.apply_outcome(ActionOutcome { executor_id: None, execution_epoch: None,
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
    k.agents.get_mut("agent:smith1").unwrap().next_decision_tick = 2;
    k.agents.get_mut("agent:smith2").unwrap().next_decision_tick = 2;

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
    // Simulate a long decision interval so the agent would NOT decide again on tick 2 unless woken by temporal change.
    k.agents.get_mut("agent:runner").unwrap().next_decision_tick = 50;
    k.intents.clear();

    // Deadline moves earlier to tick 5: route_scenic (duration 10) can no longer finish in time!
    k.report_temporal_change(
        "goal:deliver",
        TemporalConstraint { earliest_tick: Some(1), deadline_tick: Some(5) },
    );
    assert!(!k.plans["agent:runner"].valid, "temporal dependency change invalidates affected plan");
    assert!(k.agents["agent:runner"].next_decision_tick <= k.tick() + 1, "affected agent woken for immediate reevaluation");

    step_once(&mut k);
    assert_eq!(
        k.plans["agent:runner"].steps,
        vec!["route_express"],
        "reevaluation selects the route that meets the tightened deadline"
    );
}
