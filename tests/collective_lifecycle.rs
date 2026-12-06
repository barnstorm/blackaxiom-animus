//! BA-CAR-001 AN-01: Collective decision lifecycle (addendum A5.1-A5.3).

use animus::agency::{AssignmentRecord, AssignmentStatus, CollectiveAgent, CollectiveFailurePolicy};
use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use nexus::{ErrorCode, Value};
use std::collections::{BTreeMap, BTreeSet};

fn step_once(k: &mut AnimusKernel) {
    let next = k.tick() + 1;
    k.step(next, 100).unwrap();
}

fn make_agent(id: &str, caps: &[&str]) -> AgentRecord {
    let mut a = AgentRecord::new(id, "guard");
    for c in caps {
        a.capabilities.insert((*c).into());
    }
    a
}

fn make_goal(id: &str, priority_class: i64, urgency: i64, elig_key: &str, desired_key: &str) -> GoalDef {
    let mut eligibility = BTreeMap::new();
    eligibility.insert(elig_key.into(), Value::Bool(true));
    let mut desired_state = BTreeMap::new();
    desired_state.insert(desired_key.into(), Value::Bool(true));
    GoalDef {
        id: id.into(),
        priority_class,
        urgency,
        preference: 0,
        obligation: 0,
        expected_benefit: 50,
        estimated_cost: 0,
        risk: 0,
        desired_state,
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility,
        terms: Vec::new(),
    }
}

fn make_action(id: &str, cost: i64, caps: &[&str], pre: &[(&str, bool)], eff: &[(&str, bool)]) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: pre.iter().map(|(k, v)| ((*k).into(), Value::Bool(*v))).collect(),
        predicted_effects: eff.iter().map(|(k, v)| ((*k).into(), Value::Bool(*v))).collect(),
        cost,
        duration_ticks: 1,
        required_capabilities: caps.iter().map(|c| (*c).into()).collect::<BTreeSet<_>>(),
        required_reservations: Vec::new(),
        interruptible: true,
        parameters: Vec::new(),
    }
}

fn setup_collective_kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("an01-test", 42));
    k.start().unwrap();
    k.create_agent(make_agent("agent:guard_a", &["patrol", "bar"])).unwrap();
    k.create_agent(make_agent("agent:guard_b", &["patrol", "bar"])).unwrap();

    k.goals.push(make_goal("goal:secure_gate", 5, 50, "gate.threat", "gate.secured"));
    k.goals.push(make_goal("goal:secure_vault", 10, 100, "vault.threat", "vault.secured"));

    k.actions.extend([
        make_action("inspect_gate", 1, &["patrol"], &[("gate.threat", true)], &[("gate.inspected", true)]),
        make_action("bar_gate", 1, &["bar"], &[("gate.inspected", true)], &[("gate.secured", true)]),
        make_action("bar_gate_backup", 3, &["patrol"], &[("gate.threat", true)], &[("gate.secured", true)]),
        make_action("seal_vault", 1, &[], &[("vault.threat", true)], &[("vault.secured", true)]),
    ]);
    k
}

#[test]
fn a_collective_selects_a_goal_and_produces_a_plan_from_permitted_observations() {
    let mut k = setup_collective_kernel();

    let mut watch = CollectiveAgent::new("collective:watch");
    watch.members.insert("agent:guard_a".into());
    watch.members.insert("agent:guard_b".into());
    watch.delegated_scopes.insert("patrol".into());
    watch.assignment_scope = "patrol".into();
    watch.autonomous = true;
    watch.auto_accept = false;
    k.register_collective(watch).unwrap();

    // Private belief held only by a member must NOT be read by the collective (A5.1).
    k.push_observation(Observation {
        recipient: "agent:guard_a".into(),
        subject: "vault".into(),
        predicate: "threat".into(),
        value: Value::Bool(true),
        tick: 1,
        source: "private_sensor".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();

    // Permitted observation delivered to the collective itself.
    k.push_observation(Observation {
        recipient: "collective:watch".into(),
        subject: "gate".into(),
        predicate: "threat".into(),
        value: Value::Bool(true),
        tick: 1,
        source: "watch_report".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();

    // No domain-specific decision controller installed: reference utility + reference GOAP.
    step_once(&mut k);

    let col = &k.collectives["collective:watch"];
    assert_eq!(col.active_goal.as_deref(), Some("goal:secure_gate"), "collective selects goal from permitted observations, ignoring private member beliefs");
    assert_eq!(col.shared_plan_steps, vec!["inspect_gate", "bar_gate"], "collective produces a shared multi-step plan");
    assert_eq!(col.shared_plan.len(), 2);
    assert!(k.plans.contains_key("collective:watch"), "collective plan stored in kernel plans");
}

#[test]
fn a_collective_plan_produces_assignments_and_failure_triggers_replanning() {
    let mut k = setup_collective_kernel();

    // Case 1: Reassign policy on recipient decline.
    let mut watch = CollectiveAgent::new("collective:watch");
    watch.members.insert("agent:guard_a".into());
    watch.members.insert("agent:guard_b".into());
    watch.delegated_scopes.insert("patrol".into());
    watch.assignment_scope = "patrol".into();
    watch.autonomous = true;
    watch.auto_accept = false;
    watch.failure_policy = CollectiveFailurePolicy::Reassign;
    k.register_collective(watch).unwrap();

    k.push_observation(Observation {
        recipient: "collective:watch".into(),
        subject: "gate".into(),
        predicate: "threat".into(),
        value: Value::Bool(true),
        tick: 1,
        source: "watch_report".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();

    step_once(&mut k);

    let first_id = k.collectives["collective:watch"].shared_plan[0]
        .assignment_id
        .clone()
        .expect("valid plan step produces an assignment");
    let first_assignee = k.assignments[&first_id].recipient_id.clone();
    assert_eq!(k.assignments[&first_id].status, AssignmentStatus::Proposed);

    // First recipient declines: Reassign policy clears and assigns to the other member on next tick.
    k.respond_assignment(&first_id, false, "BUSY").unwrap();
    assert_eq!(k.assignments[&first_id].status, AssignmentStatus::Declined);

    step_once(&mut k);
    let second_id = k.collectives["collective:watch"].shared_plan[0]
        .assignment_id
        .clone()
        .expect("declined task reassigned to another member");
    assert_ne!(second_id, first_id);
    assert_ne!(k.assignments[&second_id].recipient_id, first_assignee);

    // Second recipient accepts, then reports failure under Replan policy.
    k.respond_assignment(&second_id, true, "ACCEPTED").unwrap();
    assert_eq!(k.assignments[&second_id].status, AssignmentStatus::Active);

    k.collectives.get_mut("collective:watch").unwrap().failure_policy = CollectiveFailurePolicy::Replan;
    k.report_assignment_outcome(&second_id, false, "GATE_JAMMED").unwrap();
    assert_eq!(k.assignments[&second_id].status, AssignmentStatus::Failed);

    // Next tick replans around the failed step `inspect_gate` -> selects `bar_gate_backup`.
    step_once(&mut k);
    let col = &k.collectives["collective:watch"];
    assert_eq!(col.shared_plan_steps, vec!["bar_gate_backup"], "failure triggers replanning around the failed step");
    assert!(col.shared_plan[0].assignment_id.is_some());
}

#[test]
fn unauthorized_scopes_cycles_and_restore_preserve_collective_decisions() {
    let mut k = setup_collective_kernel();

    // Unauthorized scope: collective lacks "treasury" in delegated_scopes.
    let mut rogue = CollectiveAgent::new("collective:rogue");
    rogue.members.insert("agent:guard_a".into());
    rogue.delegated_scopes.insert("patrol".into());
    rogue.assignment_scope = "treasury".into();
    rogue.autonomous = true;
    k.register_collective(rogue).unwrap();

    k.push_observation(Observation {
        recipient: "collective:rogue".into(),
        subject: "gate".into(),
        predicate: "threat".into(),
        value: Value::Bool(true),
        tick: 1,
        source: "watch_report".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();

    step_once(&mut k);
    assert!(
        k.assignments.values().all(|a| a.issuer_id != "collective:rogue"),
        "unauthorized scope produces no assignment"
    );

    // Delegation cycle rejection (A -> B -> A).
    let mut col_a = CollectiveAgent::new("collective:a");
    col_a.delegated_scopes.insert("patrol".into());
    let mut col_b = CollectiveAgent::new("collective:b");
    col_b.delegated_scopes.insert("patrol".into());
    k.register_collective(col_a).unwrap();
    k.register_collective(col_b).unwrap();

    let a_to_b = AssignmentRecord {
        assignment_id: "asgn.cycle.1".into(),
        issuer_id: "collective:a".into(),
        recipient_id: "collective:b".into(),
        activity_def_id: "patrol".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "delegate".into(),
    };
    k.propose_assignment(a_to_b).unwrap();

    let b_to_a = AssignmentRecord {
        assignment_id: "asgn.cycle.2".into(),
        issuer_id: "collective:b".into(),
        recipient_id: "collective:a".into(),
        activity_def_id: "patrol".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "cycle".into(),
    };
    let err = k.propose_assignment(b_to_a).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema, "delegation cycle must be rejected");

    // Authorized collective: checkpoint & restore preserves active goal, shared plan, and active assignments.
    let mut watch = CollectiveAgent::new("collective:watch");
    watch.members.insert("agent:guard_a".into());
    watch.members.insert("agent:guard_b".into());
    watch.delegated_scopes.insert("patrol".into());
    watch.assignment_scope = "patrol".into();
    watch.autonomous = true;
    k.register_collective(watch).unwrap();

    k.push_observation(Observation {
        recipient: "collective:watch".into(),
        subject: "gate".into(),
        predicate: "threat".into(),
        value: Value::Bool(true),
        tick: 2,
        source: "watch_report".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();

    step_once(&mut k);
    let before_hash = k.state_hash();
    let snap = k.export_snapshot();

    let mut restored = AnimusKernel::new(KernelConfig::new("an01-test", 42));
    restored.restore_snapshot(&snap).unwrap();

    assert_eq!(restored.state_hash(), before_hash, "state hash preserved across restore");
    let col = &restored.collectives["collective:watch"];
    assert_eq!(col.active_goal.as_deref(), Some("goal:secure_gate"));
    assert_eq!(col.shared_plan_steps, vec!["inspect_gate", "bar_gate"]);
    assert_eq!(col.shared_plan.len(), 2);
    let asgn_id = col.shared_plan[0].assignment_id.as_ref().expect("active assignment preserved");
    assert_eq!(restored.assignments[asgn_id].status, AssignmentStatus::Active);
}
