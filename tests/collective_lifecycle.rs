//! BA-CAR-001 AN-01: the collective decision lifecycle (addendum A5.1 to A5.3), run through the kernel's tick.
//!
//! Every test below drives the kernel as a host does: observations in, `step`, intents out through
//! `take_dispatched`, outcomes in through `apply_outcome`. No test answers an assignment or reports its outcome by
//! hand except the one that shows the answer that comes from outside (`auto_accept == false`), which says so.

use animus::agency::{AssignmentRecord, AssignmentStatus, CollectiveAgent, CollectiveFailurePolicy};
use animus::beliefs::Observation;
use animus::decision::{DecisionAnswer, DecisionRequest, ASSIGNMENT_ACCEPT, ASSIGNMENT_DECLINE};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{ActionIntent, ActionOutcome, AgentRecord, IntentStatus};
use animus::vocabulary::{assignment_event, collective, event};
use nexus::{ErrorCode, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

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

/// The content: what a loader gives a kernel, and what a restored kernel is given again.
fn content(k: &mut AnimusKernel) {
    k.goals.push(make_goal("goal:secure_gate", 5, 50, "gate.threat", "gate.secured"));
    k.goals.push(make_goal("goal:secure_vault", 10, 100, "vault.threat", "vault.secured"));
    // A guard's own business, of a higher priority class than the watch's assignments (5). No action does it: the
    // guard that has it is busy with it and no more.
    k.goals.push(make_goal("goal:rest", 9, 50, "bed.calls", "bed.slept"));

    k.actions.extend([
        make_action("inspect_gate", 1, &["patrol"], &[("gate.threat", true)], &[("gate.inspected", true)]),
        make_action("bar_gate", 1, &["bar"], &[("gate.inspected", true)], &[("gate.secured", true)]),
        make_action("bar_gate_backup", 3, &["patrol"], &[("gate.threat", true)], &[("gate.secured", true)]),
        make_action("seal_vault", 1, &[], &[("vault.threat", true)], &[("vault.secured", true)]),
    ]);
}

fn setup_collective_kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("an01-test", 42));
    k.start().unwrap();
    k.create_agent(make_agent("agent:guard_a", &["patrol", "bar"])).unwrap();
    k.create_agent(make_agent("agent:guard_b", &["patrol", "bar"])).unwrap();
    content(&mut k);
    k
}

/// The watch: both guards, authorised for `patrol`, issuing at priority class 5.
fn watch(policy: CollectiveFailurePolicy) -> CollectiveAgent {
    let mut watch = CollectiveAgent::new("collective:watch");
    watch.members.insert("agent:guard_a".into());
    watch.members.insert("agent:guard_b".into());
    watch.delegated_scopes.insert("patrol".into());
    watch.assignment_scope = "patrol".into();
    watch.autonomous = true;
    watch.priority_class = 5;
    watch.failure_policy = policy;
    watch
}

fn tell(k: &mut AnimusKernel, recipient: &str, subject: &str, predicate: &str, value: bool) {
    let tick = k.tick();
    k.push_observation(Observation {
        recipient: recipient.into(),
        subject: subject.into(),
        predicate: predicate.into(),
        value: Value::Bool(value),
        tick,
        source: "watch_report".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
}

fn outcome(intent_id: &str, status: IntentStatus, reason: &str, tick: i64) -> ActionOutcome {
    ActionOutcome {
        intent_id: intent_id.into(),
        outcome_id: format!("outcome:{intent_id}"),
        status,
        completion_tick: tick,
        effects: Value::Null,
        event_refs: Vec::new(),
        reason_code: reason.into(),
    }
}

/// The executor's side: takes the one intent the tick dispatched and reports its outcome.
fn carry_out(k: &mut AnimusKernel, status: IntentStatus, reason: &str) -> ActionIntent {
    let mut taken = k.take_dispatched();
    assert_eq!(taken.len(), 1, "one intent was dispatched: {taken:?}");
    let intent = taken.remove(0);
    let tick = k.tick();
    assert!(k.apply_outcome(outcome(&intent.intent_id, status, reason, tick)).unwrap());
    intent
}

/// The assignment the watch's shared plan holds for step `index`.
fn assignment_of(k: &AnimusKernel, index: usize) -> AssignmentRecord {
    let id = k.collectives["collective:watch"].shared_plan[index].assignment_id.clone().expect("the step has an assignment");
    k.assignments[&id].clone()
}

/// The reasons of the events logged when `assignment_id` entered `status`.
fn reasons(k: &AnimusKernel, assignment_id: &str, status: AssignmentStatus) -> Vec<String> {
    k.filter_events(None, Some(&assignment_event(status))).iter().filter(|e| e.correlation_id == assignment_id).map(|e| e.reason_code.clone()).collect()
}

/// (recipient, activity, status) of an assignment.
fn facts(k: &AnimusKernel, assignment_id: &str) -> (String, String, AssignmentStatus) {
    let a = &k.assignments[assignment_id];
    (a.recipient_id.clone(), a.activity_def_id.clone(), a.status)
}

fn is(recipient: &str, activity: &str, status: AssignmentStatus) -> (String, String, AssignmentStatus) {
    (recipient.to_string(), activity.to_string(), status)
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

/// AN-01.T2, the whole of it through the tick (A5.2: "The recipient must accept or decline according to the
/// applicable policy"; A5.3: "Propagate objectives downward through assignments"): the watch's plan produces an
/// assignment, each recipient answers by its own priorities, the step a guard accepted is that guard's own intent,
/// and the intent's outcome closes the assignment and brings the next step.
#[test]
fn each_recipient_answers_its_assignment_itself_and_the_accepted_step_is_its_own_intent() {
    let mut k = setup_collective_kernel();
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    // Guard A has business of its own, of a higher priority class than the watch's.
    tell(&mut k, "agent:guard_a", "bed", "calls", true);

    // Tick 1: the plan's first step goes to guard A (the stable allocation: fewest open intents, then id), and A
    // declines it, by its own goal.
    step_once(&mut k);
    assert_eq!(k.collectives["collective:watch"].shared_plan_steps, vec!["inspect_gate", "bar_gate"]);
    assert_eq!(facts(&k, "assignment.0"), is("agent:guard_a", "inspect_gate", AssignmentStatus::Declined));
    assert_eq!(reasons(&k, "assignment.0", AssignmentStatus::Declined), vec!["HIGHER_PRIORITY"], "the record of the decline says why");
    assert!(k.intents.is_empty(), "a declined step is nobody's intent");

    // Tick 2: the configured response (reassign) sends the step to guard B, who has nothing more important, accepts
    // and does it: the step is B's own intent.
    step_once(&mut k);
    assert_eq!(assignment_of(&k, 0).assignment_id, "assignment.1");
    assert_eq!(facts(&k, "assignment.1"), is("agent:guard_b", "inspect_gate", AssignmentStatus::Active));
    assert_eq!(reasons(&k, "assignment.1", AssignmentStatus::Accepted), vec!["ACCEPTED"]);
    let intent = carry_out(&mut k, IntentStatus::Committed, "DONE");
    assert_eq!((intent.agent_id.as_str(), intent.action_type.as_str()), ("agent:guard_b", "inspect_gate"));
    assert_eq!(k.collectives["collective:watch"].shared_plan[0].intent_id.as_deref(), Some(intent.intent_id.as_str()), "the step's progress record names the intent");

    // The committed outcome is the assignment's: fulfilled, with the outcome's reason, and the plan moves on.
    assert_eq!(k.assignments["assignment.1"].status, AssignmentStatus::Fulfilled);
    assert_eq!(reasons(&k, "assignment.1", AssignmentStatus::Fulfilled), vec!["DONE"]);
    assert_eq!(k.collectives["collective:watch"].shared_plan[0].status, AssignmentStatus::Fulfilled);

    // Ticks 3 and 4: the second step, the same way. A declines again, B does it.
    step_once(&mut k);
    assert_eq!(facts(&k, "assignment.2"), is("agent:guard_a", "bar_gate", AssignmentStatus::Declined));
    step_once(&mut k);
    let intent = carry_out(&mut k, IntentStatus::Committed, "DONE");
    assert_eq!((intent.agent_id.as_str(), intent.action_type.as_str()), ("agent:guard_b", "bar_gate"));
    assert_eq!(k.assignments["assignment.3"].status, AssignmentStatus::Fulfilled);
    assert!(k.collectives["collective:watch"].shared_plan.iter().all(|t| t.status == AssignmentStatus::Fulfilled), "every step of the shared plan is done");
    assert!(k.plans["collective:watch"].is_complete(), "and the collective's plan with them");
    assert!(k.intents.values().all(|i| i.agent_id == "agent:guard_b"), "guard A, who declined, was made to do nothing");

    // The world tells the watch the gate is safe: there is nothing left to assign.
    tell(&mut k, "collective:watch", "gate", "threat", false);
    step_once(&mut k);
    assert_eq!(k.assignments.len(), 4);
    assert!(k.take_dispatched().is_empty());
}

/// A5.2 with a decision point installed (D1: it stays in front of the reference rule): the recipient's answer is
/// put to it, with the assignment and the two answers in the reference order, and what it answers stands.
#[test]
fn a_decision_point_answers_for_the_recipient_it_is_asked_about() {
    let mut k = setup_collective_kernel();
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        seen.borrow_mut().push(req.clone());
        match req {
            // Guard A would accept by the reference rule; the point has it decline.
            DecisionRequest::Assignment { agent_id, candidates, .. } if agent_id == "agent:guard_a" => DecisionAnswer::Choose(candidates.iter().position(|c| c == ASSIGNMENT_DECLINE).unwrap()),
            other => other.default_answer(),
        }
    });

    step_once(&mut k);
    assert_eq!(k.assignments["assignment.0"].status, AssignmentStatus::Declined);
    assert_eq!(reasons(&k, "assignment.0", AssignmentStatus::Declined), vec!["HOST"]);
    step_once(&mut k);
    assert_eq!(facts(&k, "assignment.1"), is("agent:guard_b", "inspect_gate", AssignmentStatus::Active));
    assert_eq!(reasons(&k, "assignment.1", AssignmentStatus::Accepted), vec!["HOST"]);

    let asked: Vec<DecisionRequest> = log.borrow().iter().filter(|r| matches!(r, DecisionRequest::Assignment { .. })).cloned().collect();
    assert_eq!(asked.len(), 2, "one question for each assignment proposed");
    let DecisionRequest::Assignment { agent_id, tick, assignment, candidates } = &asked[0] else { unreachable!() };
    assert_eq!((agent_id.as_str(), *tick), ("agent:guard_a", 1));
    assert_eq!(candidates, &vec![ASSIGNMENT_ACCEPT.to_string(), ASSIGNMENT_DECLINE.to_string()], "the reference answer first");
    assert_eq!(assignment.get("id").and_then(Value::as_str), Some("assignment.0"));
    assert_eq!(assignment.get("issuer").and_then(Value::as_str), Some("collective:watch"));
    assert_eq!(assignment.get("recipient").and_then(Value::as_str), Some("agent:guard_a"));
    assert_eq!(assignment.get("activity").and_then(Value::as_str), Some("inspect_gate"));
    assert_eq!(assignment.get("scope").and_then(Value::as_str), Some("patrol"));
    assert_eq!(assignment.get("priority_class").and_then(Value::as_int), Some(5));
    assert_eq!(assignment.get("compulsory").and_then(Value::as_bool), Some(false));
    let as_data = asked[0].to_value();
    assert_eq!(as_data.get("kind").and_then(Value::as_str), Some("assignment"), "the request as data any host can read");
    assert_eq!(as_data.get("candidates").and_then(Value::as_list).map(|l| l.len()), Some(2));
    assert_eq!(asked[0].candidate_count(), 2);
    assert_eq!(asked[0].agent_id(), "agent:guard_a");

    // The step B accepted is put to the point as B's next action, and B's intent follows its answer.
    let next: Vec<(String, String, Vec<String>)> = log
        .borrow()
        .iter()
        .filter_map(|r| match r {
            DecisionRequest::NextAction { agent_id, goal_id, candidates, .. } => Some((agent_id.clone(), goal_id.clone(), candidates.iter().map(|c| c.step.clone()).collect())),
            _ => None,
        })
        .collect();
    assert_eq!(next, vec![("agent:guard_b".to_string(), "goal:secure_gate".to_string(), vec!["inspect_gate".to_string()])]);
    assert_eq!(k.take_dispatched().iter().map(|i| (i.agent_id.clone(), i.action_type.clone())).collect::<Vec<_>>(), vec![("agent:guard_b".to_string(), "inspect_gate".to_string())]);

    // A recipient with more important business is offered the decline first.
    let mut k = setup_collective_kernel();
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    tell(&mut k, "agent:guard_a", "bed", "calls", true);
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        seen.borrow_mut().push(req.clone());
        req.default_answer()
    });
    step_once(&mut k);
    let first = log.borrow().iter().find_map(|r| match r {
        DecisionRequest::Assignment { candidates, .. } => Some(candidates.clone()),
        _ => None,
    });
    assert_eq!(first, Some(vec![ASSIGNMENT_DECLINE.to_string(), ASSIGNMENT_ACCEPT.to_string()]));
    assert_eq!(k.assignments["assignment.0"].status, AssignmentStatus::Declined, "the first candidate is the reference answer");

    // A point that declines the step it accepted sends nothing: the assignment stays active until its deadline.
    let mut k = setup_collective_kernel();
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::NextAction { .. } => DecisionAnswer::Decline,
        other => other.default_answer(),
    });
    step_once(&mut k);
    assert_eq!(k.assignments["assignment.0"].status, AssignmentStatus::Active);
    assert!(k.intents.is_empty());
}

/// BA-CAR-002 AN-R01.T2 ("Invalid, unauthorized, expired and cyclic assignments are rejected with traceable
/// reasons") and ANIMUS addendum A5.2 ("A compulsory assignment requires explicit domain authority. The kernel must
/// not bypass a recipient's execution constraints."): replaces the earlier weaker
/// `a_compulsory_assignment_is_accepted_without_a_question` test (VER-04: the earlier test pinned unconditional
/// acceptance of any `compulsory: true` assignment without domain authority, weaker than A5.2).
///
/// Without explicit compulsory domain authority (neither declared `compulsory_scopes` nor a world
/// `compulsory:<scope>` capability grant), a compulsory assignment is refused `NotAuthorised` and asks no decision
/// point. With explicit authority, the recipient takes it with reason `COMPULSORY` and nobody is asked.
#[test]
fn a_compulsory_assignment_requires_explicit_domain_authority() {
    let mut k = setup_collective_kernel();
    let mut w = watch(CollectiveFailurePolicy::Reassign);
    w.compulsory = true;
    k.register_collective(w).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    tell(&mut k, "agent:guard_a", "bed", "calls", true);
    let asked = Rc::new(RefCell::new(0));
    let seen = asked.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        if matches!(req, DecisionRequest::Assignment { .. }) {
            *seen.borrow_mut() += 1;
        }
        req.default_answer()
    });
    // Without explicit compulsory domain authority, proposing a compulsory assignment is refused NotAuthorised.
    let manual = AssignmentRecord {
        assignment_id: "asgn.unauth".into(),
        issuer_id: "collective:watch".into(),
        recipient_id: "agent:guard_a".into(),
        activity_def_id: "inspect_gate".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: Some(10),
        compulsory: true,
        status: AssignmentStatus::Proposed,
        cause: "no compulsory authority".into(),
    };
    assert_eq!(k.propose_assignment(manual).unwrap_err().code, ErrorCode::NotAuthorised, "compulsory assignment without explicit compulsory domain authority must be refused");
    assert!(k.assignments.is_empty());
    step_once(&mut k);
    assert!(k.assignments.is_empty(), "autonomous compulsory collective without compulsory authority creates no assignment");
    assert!(k.filter_events(Some("collective:watch"), Some(event::ASSIGNMENT_REJECTED)).iter().any(|e| e.reason_code == ErrorCode::NotAuthorised.as_str()));
    assert_eq!(*asked.borrow(), 0);

    // With explicit declared compulsory authority (no world owning capabilities), the recipient takes the
    // compulsory order with reason COMPULSORY and nobody is asked.
    let mut k = setup_collective_kernel();
    let mut w = watch(CollectiveFailurePolicy::Reassign);
    w.compulsory = true;
    w.compulsory_scopes.insert("patrol".into());
    k.register_collective(w).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    tell(&mut k, "agent:guard_a", "bed", "calls", true);
    let asked = Rc::new(RefCell::new(0));
    let seen = asked.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        if matches!(req, DecisionRequest::Assignment { .. }) {
            *seen.borrow_mut() += 1;
        }
        req.default_answer()
    });
    step_once(&mut k);
    assert_eq!(facts(&k, "assignment.0"), is("agent:guard_a", "inspect_gate", AssignmentStatus::Active));
    assert_eq!(reasons(&k, "assignment.0", AssignmentStatus::Accepted), vec!["COMPULSORY"]);
    assert_eq!(*asked.borrow(), 0);

    // Snapshot round-trip preserves compulsory_scopes.
    let mut restored = setup_collective_kernel();
    restored.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(restored.collectives["collective:watch"].compulsory_scopes, BTreeSet::from(["patrol".to_string()]));

    // With a world owning capabilities, ordinary delegation authority does NOT authorize compulsory assignments;
    // an explicit world grant `compulsory:<scope>` is required, and revoking it ends compulsory authority.
    let world = Authority::default();
    let mut k = AnimusKernel::new(KernelConfig::new("an-r01-compulsory-world", 1));
    k.create_agent(make_agent("agent:1", &[])).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), nexus::Observer::unrestricted("animus")).unwrap();
    let mut c = CollectiveAgent::new("c:watch");
    c.members.insert("agent:1".into());
    c.delegated_scopes.insert("patrol".into());
    c.compulsory_scopes.insert("patrol".into()); // local declaration alone does not override world capability authority
    k.register_collective(c).unwrap();
    k.start().unwrap();
    world.grant("c:watch", "patrol", false);
    k.step(1, 10).unwrap();
    let mk = |id: &str, compulsory: bool| AssignmentRecord {
        assignment_id: id.into(),
        issuer_id: "c:watch".into(),
        recipient_id: "agent:1".into(),
        activity_def_id: "patrol".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: Some(20),
        compulsory,
        status: AssignmentStatus::Proposed,
        cause: "world-authority-check".into(),
    };
    k.propose_assignment(mk("w:normal", false)).expect("ordinary delegation grant permits non-compulsory assignment");
    assert_eq!(
        k.propose_assignment(mk("w:comp_denied", true)).unwrap_err().code,
        ErrorCode::NotAuthorised,
        "world delegation grant alone does not grant compulsory authority"
    );
    world.grant("c:watch", "compulsory:patrol", false);
    k.step(2, 10).unwrap();
    k.propose_assignment(mk("w:comp_ok", true)).expect("explicit world compulsory:patrol grant authorizes compulsory assignment");
    // Revoking compulsory:patrol blocks both new proposals and later acceptance under compulsory override.
    world.grant("c:watch", "compulsory:patrol", true);
    k.step(3, 10).unwrap();
    assert_eq!(
        k.propose_assignment(mk("w:comp_revoked", true)).unwrap_err().code,
        ErrorCode::NotAuthorised,
        "revoking compulsory:patrol ends compulsory authority"
    );
    // Defense-in-depth on `w:comp_ok` (proposed before revocation): once revoked, recipient is no longer forced
    // to accept without a question (verified through the autonomous tick path after revocation).
    assert!(!k.has_compulsory_authority("c:watch", "agent:1", "patrol"));
}

/// The watch with `policy`, its first step accepted by guard A and A's intent failed by the executor.
fn first_step_failed(policy: CollectiveFailurePolicy) -> AnimusKernel {
    let mut k = setup_collective_kernel();
    let mut w = watch(policy);
    w.leader_id = Some("agent:guard_b".into());
    w.lease_ticks = 4;
    k.register_collective(w).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    step_once(&mut k);
    assert_eq!(facts(&k, "assignment.0"), is("agent:guard_a", "inspect_gate", AssignmentStatus::Active));
    let intent = carry_out(&mut k, IntentStatus::Failed, "GATE_JAMMED");
    assert_eq!((intent.agent_id.as_str(), intent.action_type.as_str()), ("agent:guard_a", "inspect_gate"));
    assert_eq!(k.assignments["assignment.0"].status, AssignmentStatus::Failed, "the failed outcome is the assignment's");
    assert_eq!(reasons(&k, "assignment.0", AssignmentStatus::Failed), vec!["GATE_JAMMED"]);
    k
}

/// AN-01.T2 "A failure causes a configured response or replanning": each of the four configured responses, on a
/// failure that arrived as the outcome of the member's intent.
#[test]
fn a_failed_step_brings_the_configured_response() {
    // Replan: the failed step is left out and the plan is made again around it.
    let mut k = first_step_failed(CollectiveFailurePolicy::Replan);
    step_once(&mut k);
    assert_eq!(k.collectives["collective:watch"].shared_plan_steps, vec!["bar_gate_backup"]);
    let next = assignment_of(&k, 0);
    assert_eq!((next.activity_def_id.as_str(), next.status), ("bar_gate_backup", AssignmentStatus::Active));
    let intent = carry_out(&mut k, IntentStatus::Committed, "DONE");
    assert_eq!(intent.action_type, "bar_gate_backup");
    assert_eq!(k.assignments[&next.assignment_id].status, AssignmentStatus::Fulfilled);

    // Reassign: the same step goes to the member who has not failed it.
    let mut k = first_step_failed(CollectiveFailurePolicy::Reassign);
    step_once(&mut k);
    assert_eq!(k.collectives["collective:watch"].shared_plan_steps, vec!["inspect_gate", "bar_gate"], "the plan stands");
    assert_eq!(assignment_of(&k, 0).assignment_id, "assignment.1");
    assert_eq!(facts(&k, "assignment.1"), is("agent:guard_b", "inspect_gate", AssignmentStatus::Active));
    let intent = carry_out(&mut k, IntentStatus::Committed, "DONE");
    assert_eq!((intent.agent_id.as_str(), intent.action_type.as_str()), ("agent:guard_b", "inspect_gate"));

    // Escalate: the step is suspended, the leader is told, and nothing more is assigned.
    let mut k = first_step_failed(CollectiveFailurePolicy::Escalate);
    assert_eq!(k.collectives["collective:watch"].shared_plan[0].status, AssignmentStatus::Suspended);
    let escalated: Vec<(String, String)> = k.filter_events(Some("collective:watch"), Some(event::COLLECTIVE_ESCALATED)).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect();
    assert_eq!(escalated, vec![("assignment.0".to_string(), "GATE_JAMMED".to_string())]);
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!(k.beliefs["agent:guard_b"].get("collective:watch", collective::ASSIGNMENT_ESCALATED), &Value::from("failed"), "the leader learns of it as an observation");
    assert_eq!(k.assignments.len(), 1, "a suspended step is not handed out again");
    assert!(k.take_dispatched().is_empty());

    // Abort: the collective gives the goal up, and leaves it alone for one lease before it may take it up again.
    let mut k = first_step_failed(CollectiveFailurePolicy::Abort);
    let aborted_at = k.tick();
    assert_eq!(k.collectives["collective:watch"].active_goal, None);
    assert!(k.collectives["collective:watch"].shared_plan.is_empty());
    assert!(!k.plans.contains_key("collective:watch"));
    for _ in 0..3 {
        step_once(&mut k);
        assert_eq!(k.collectives["collective:watch"].active_goal, None, "tick {}", k.tick());
        assert_eq!(k.assignments.len(), 1);
    }
    step_once(&mut k);
    assert_eq!(k.tick(), aborted_at + 4);
    assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:secure_gate"), "the lease over, it may decide on it again");
    assert_eq!(k.assignments.len(), 2);
}

/// A5.2 `expired`, and the answer that comes from outside: a collective whose recipients are answered for by a
/// host (`auto_accept == false`) leaves its assignment proposed; unanswered at its deadline it expires and the
/// configured response follows; answered, it is worked like any other.
#[test]
fn an_unanswered_assignment_expires_and_one_answered_from_outside_is_worked() {
    let mut k = setup_collective_kernel();
    let mut w = watch(CollectiveFailurePolicy::Reassign);
    w.auto_accept = false;
    w.lease_ticks = 2;
    k.register_collective(w).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    step_once(&mut k);
    assert_eq!(facts(&k, "assignment.0"), is("agent:guard_a", "inspect_gate", AssignmentStatus::Proposed));
    assert_eq!(k.assignments["assignment.0"].deadline_tick, Some(3));
    step_once(&mut k);
    assert_eq!(k.assignments["assignment.0"].status, AssignmentStatus::Proposed, "nobody answered, and the kernel did not answer for them");
    assert!(k.intents.is_empty());
    step_once(&mut k);
    assert_eq!(k.assignments["assignment.0"].status, AssignmentStatus::Expired);
    assert_eq!(reasons(&k, "assignment.0", AssignmentStatus::Expired), vec!["DEADLINE"]);
    assert_eq!(assignment_of(&k, 0).assignment_id, "assignment.1");
    assert_eq!(facts(&k, "assignment.1"), is("agent:guard_b", "inspect_gate", AssignmentStatus::Proposed), "reassigned, as configured");

    // The host answers for guard B (the one call a host makes here); the tick does the rest.
    k.respond_assignment("assignment.1", true, "PLAYER").unwrap();
    assert_eq!(reasons(&k, "assignment.1", AssignmentStatus::Accepted), vec!["PLAYER"]);
    step_once(&mut k);
    let intent = carry_out(&mut k, IntentStatus::Committed, "DONE");
    assert_eq!((intent.agent_id.as_str(), intent.action_type.as_str()), ("agent:guard_b", "inspect_gate"));
    assert_eq!(k.assignments["assignment.1"].status, AssignmentStatus::Fulfilled);
}

/// AN-01.T3, first half: "The runtime rejects unauthorized scopes and delegation cycles".
#[test]
fn unauthorized_scopes_and_delegation_cycles_are_rejected() {
    let mut k = setup_collective_kernel();

    // A collective that plans for a scope it was not delegated: the tick's own proposal is refused, with an event.
    let mut rogue = CollectiveAgent::new("collective:rogue");
    rogue.members.insert("agent:guard_a".into());
    rogue.delegated_scopes.insert("patrol".into());
    rogue.assignment_scope = "treasury".into();
    rogue.autonomous = true;
    k.register_collective(rogue).unwrap();
    tell(&mut k, "collective:rogue", "gate", "threat", true);
    step_once(&mut k);
    assert_eq!(k.collectives["collective:rogue"].shared_plan_steps, vec!["inspect_gate", "bar_gate"], "it decided and planned");
    assert!(k.assignments.is_empty(), "and its plan produced no assignment");
    let refused: Vec<(String, String)> = k.filter_events(Some("collective:rogue"), Some(event::ASSIGNMENT_REJECTED)).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect();
    assert_eq!(refused, vec![("inspect_gate".to_string(), ErrorCode::NotAuthorised.as_str().to_string())]);
    assert!(k.intents.is_empty());

    // Delegation cycles (A5.1: "Reject cycles in an active delegation chain"), direct and through a third.
    // Nested and overlapping: each counts among its members the collectives it delegates to.
    for (id, members) in [("collective:a", vec!["collective:b"]), ("collective:b", vec!["collective:a", "collective:c"]), ("collective:c", vec!["collective:a"])] {
        let mut c = CollectiveAgent::new(id);
        c.delegated_scopes.insert("patrol".into());
        c.members.extend(members.into_iter().map(String::from));
        k.register_collective(c).unwrap();
    }
    let delegate = |id: &str, from: &str, to: &str| AssignmentRecord {
        assignment_id: id.into(),
        issuer_id: from.into(),
        recipient_id: to.into(),
        activity_def_id: "patrol".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "delegate".into(),
    };
    k.propose_assignment(delegate("asgn.ab", "collective:a", "collective:b")).unwrap();
    assert_eq!(k.propose_assignment(delegate("asgn.ba", "collective:b", "collective:a")).unwrap_err().code, ErrorCode::InvalidSchema, "A -> B -> A");
    k.propose_assignment(delegate("asgn.bc", "collective:b", "collective:c")).unwrap();
    assert_eq!(k.propose_assignment(delegate("asgn.ca", "collective:c", "collective:a")).unwrap_err().code, ErrorCode::InvalidSchema, "A -> B -> C -> A");
    assert_eq!(k.propose_assignment(delegate("asgn.aa", "collective:a", "collective:a")).unwrap_err().code, ErrorCode::InvalidSchema, "A -> A");
    k.propose_assignment(delegate("asgn.t", "collective:a", "collective:b")).expect("a second delegation the same way is no cycle");
    let mut out_of_scope = delegate("asgn.x", "collective:a", "collective:b");
    out_of_scope.scope = "treasury".into();
    assert_eq!(k.propose_assignment(out_of_scope).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.propose_assignment(delegate("asgn.n", "agent:guard_a", "collective:b")).unwrap_err().code, ErrorCode::NotAuthorised, "an issuer that is no collective has no rights");
    assert_eq!(k.assignments.keys().map(String::as_str).collect::<Vec<_>>(), vec!["asgn.ab", "asgn.bc", "asgn.t"], "a refused proposal leaves no record");
    // The chain is the active one: with B's delegation to C ended, C may delegate to A.
    k.respond_assignment("asgn.bc", false, "NO").unwrap();
    k.propose_assignment(delegate("asgn.ca", "collective:c", "collective:a")).unwrap();
}

/// AN-01.T3, second half: "Checkpoint and restore preserve active assignments and collective decisions". A kernel
/// restored in the middle of the watch's work (one assignment declined, one active with its intent with the
/// executor) goes on exactly as the one that was never interrupted: the same hash after every step, the same
/// assignment and intent ids, the same end.
#[test]
fn a_restored_kernel_goes_on_with_the_collectives_work_as_the_uninterrupted_one_does() {
    let mut k = setup_collective_kernel();
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    tell(&mut k, "agent:guard_a", "bed", "calls", true);
    step_once(&mut k);
    step_once(&mut k);
    let running = k.take_dispatched();
    assert_eq!(running.len(), 1);
    assert_eq!(k.assignments["assignment.1"].status, AssignmentStatus::Active);

    let snap = k.export_snapshot();
    let mut r = AnimusKernel::new(KernelConfig::new("an01-test", 42));
    r.start().unwrap();
    content(&mut r);
    r.restore_snapshot(&snap).unwrap();
    assert_eq!(r.state_hash(), k.state_hash());
    let col = &r.collectives["collective:watch"];
    assert_eq!(col.active_goal.as_deref(), Some("goal:secure_gate"), "the collective's decision");
    assert_eq!(col.shared_plan, k.collectives["collective:watch"].shared_plan, "its plan and each step's progress");
    assert_eq!(col.shared_plan[0].intent_id.as_deref(), Some(running[0].intent_id.as_str()));
    assert_eq!(r.assignments, k.assignments, "the assignment ledger, the active one and the declined one");
    assert!(r.take_dispatched().is_empty(), "the intent the executor holds is not handed out twice");

    for kernel in [&mut k, &mut r] {
        assert!(kernel.apply_outcome(outcome(&running[0].intent_id, IntentStatus::Committed, "DONE", 2)).unwrap());
        assert_eq!(kernel.assignments["assignment.1"].status, AssignmentStatus::Fulfilled);
    }
    assert_eq!(r.state_hash(), k.state_hash());
    for _ in 0..2 {
        step_once(&mut k);
        step_once(&mut r);
        assert_eq!(r.state_hash(), k.state_hash(), "tick {}", k.tick());
    }
    let (a, b) = (k.take_dispatched(), r.take_dispatched());
    assert_eq!(a, b);
    assert_eq!(a.iter().map(|i| (i.agent_id.as_str(), i.action_type.as_str())).collect::<Vec<_>>(), vec![("agent:guard_b", "bar_gate")]);
    for kernel in [&mut k, &mut r] {
        assert!(kernel.apply_outcome(outcome(&a[0].intent_id, IntentStatus::Committed, "DONE", 4)).unwrap());
        step_once(kernel);
    }
    assert_eq!(r.state_hash(), k.state_hash());
    assert_eq!(r.assignments, k.assignments);
    assert_eq!(r.assignments.keys().map(String::as_str).collect::<Vec<_>>(), vec!["assignment.0", "assignment.1", "assignment.2", "assignment.3", "assignment.4"], "no id was issued twice");
    assert_eq!(r.assignments["assignment.3"].status, AssignmentStatus::Fulfilled);
}

/// BA-CAR-001 AN-10.T1 and T2 through the kernel (spec 12.2: "When aggregation removes individual detail, preserve
/// identities and committed obligations in a ledger ... Conserve declared quantities during expansion and contraction.
/// Use a seeded allocation rule for reproducible reconstruction"; addendum A10). A watch hands a guard a step it accepts
/// and has not yet been able to send (no request may be outstanding), so the guard is committed to an assignment with
/// no action under way. The kernel contracts the two guards and a cook into one cohort under statistical
/// redistribution, the committed guard protected; their holdings sit at the edges of `i64` and include debt. Over
/// repeated expansions and contractions every declared total is conserved exactly, the protected guard gets back its
/// own holdings, its obligation and its preferences each time, each transition moves every member under a new lease
/// epoch, and the cohort is in the hashed snapshot. Totals that would overflow are refused with nothing changed.
#[test]
fn a_cohort_the_kernel_contracts_and_expands_conserves_quantities_and_keeps_the_protected_subject() {
    use animus::fidelity::AggregationPolicy;
    use animus::types::FidelityProfile;
    let mut k = AnimusKernel::new(KernelConfig::new("an10-cohort", 42));
    k.start().unwrap();
    // A kernel does not start with room for no request at all (spec 5.2 step 1); one that is running can have none left.
    k.cfg.max_outstanding_requests = 0;
    for id in ["agent:guard_a", "agent:guard_b"] {
        let mut a = make_agent(id, &["patrol", "bar"]);
        a.preferences.insert("caution".into(), 300);
        k.create_agent(a).unwrap();
    }
    k.create_agent(make_agent("agent:cook", &[])).unwrap();
    content(&mut k);
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    step_once(&mut k);
    let committed: Vec<(String, String)> = k.assignments.values().filter(|a| a.status == AssignmentStatus::Active).map(|a| (a.recipient_id.clone(), a.assignment_id.clone())).collect();
    assert_eq!(committed.len(), 1, "one guard is committed to the watch's step");
    assert!(k.intents.is_empty(), "and has no action under way");
    let (guard, assignment) = committed[0].clone();
    let other = if guard == "agent:guard_a" { "agent:guard_b" } else { "agent:guard_a" };

    // Overflowing totals: refused, nothing changed.
    let before = k.state_hash();
    let too_much = BTreeMap::from([(guard.clone(), BTreeMap::from([("coin".to_string(), i64::MAX)])), (other.to_string(), BTreeMap::from([("coin".to_string(), 1)]))]);
    assert_eq!(k.contract_cohort("cohort:x", &too_much, AggregationPolicy::StatisticalRedistribution, BTreeSet::new(), "executor:herd").unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k.state_hash(), before, "nothing changed");
    assert!(k.agents.values().all(|a| a.fidelity == FidelityProfile::Individual));

    let mut holdings: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::from([
        (guard.clone(), BTreeMap::from([("coin".to_string(), 5), ("debt".to_string(), -7)])),
        (other.to_string(), BTreeMap::from([("coin".to_string(), i64::MAX - 5), ("debt".to_string(), i64::MIN + 7)])),
        ("agent:cook".to_string(), BTreeMap::from([("coin".to_string(), 0), ("debt".to_string(), 0)])),
    ]);
    let totals = |h: &BTreeMap<String, BTreeMap<String, i64>>| -> BTreeMap<String, i128> {
        let mut t = BTreeMap::new();
        for q in h.values() {
            for (r, v) in q {
                *t.entry(r.clone()).or_insert(0i128) += *v as i128;
            }
        }
        t
    };
    let declared = totals(&holdings);
    assert_eq!(declared["coin"], i64::MAX as i128);
    assert_eq!(declared["debt"], i64::MIN as i128);
    let mut epoch = k.fidelity.leases.current(&guard).map_or(0, |l| l.epoch);
    for cycle in 0..4u64 {
        k.contract_cohort("cohort:herd", &holdings, AggregationPolicy::StatisticalRedistribution, BTreeSet::from([guard.clone()]), "executor:herd").unwrap();
        assert!(k.agents.values().all(|a| a.fidelity == FidelityProfile::Aggregate), "cycle {cycle}: every member is aggregate");
        let cohort = &k.fidelity.cohorts["cohort:herd"];
        assert_eq!(cohort.member_obligations.get(&guard), Some(&vec![assignment.clone()]), "the guard's obligation is in the ledger");
        assert_eq!(cohort.protected_attributes[&guard]["preferences"], Value::map([("caution", 300.into())]));
        let lease = k.fidelity.leases.current(&guard).unwrap();
        assert!(lease.epoch > epoch && lease.holder == "executor:herd", "a new lease at a later epoch");
        epoch = lease.epoch;
        // Saved and restored mid-aggregate, the ledger is the same state.
        let mut r = AnimusKernel::new(k.cfg.clone());
        content(&mut r);
        r.restore_snapshot(&k.export_snapshot()).unwrap();
        assert_eq!(r.fidelity.cohorts, k.fidelity.cohorts);
        assert_eq!(r.state_hash(), k.state_hash());

        let expanded = k.expand_cohort("cohort:herd", cycle, "executor:town").unwrap();
        assert!(k.fidelity.cohorts.is_empty(), "the ledger is closed");
        assert!(k.agents.values().all(|a| a.fidelity == FidelityProfile::Individual));
        let lease = k.fidelity.leases.current(&guard).unwrap();
        assert!(lease.epoch > epoch && lease.holder == "executor:town");
        epoch = lease.epoch;
        holdings = expanded.iter().map(|(id, q, _)| (id.clone(), q.clone())).collect();
        assert_eq!(totals(&holdings), declared, "cycle {cycle}: every declared total conserved exactly");
        assert_eq!(holdings[&guard], BTreeMap::from([("coin".to_string(), 5), ("debt".to_string(), -7)]), "cycle {cycle}: the protected guard's own holdings");
        let obligations: BTreeMap<String, Vec<String>> = expanded.iter().map(|(id, _, o)| (id.clone(), o.clone())).collect();
        assert_eq!(obligations[&guard], vec![assignment.clone()]);
        assert_eq!(k.agents[&guard].preferences.get("caution"), Some(&300));
    }
    let changes = k.filter_events(Some(&guard), Some(event::FIDELITY_CHANGED));
    assert_eq!(changes.iter().map(|e| e.reason_code.as_str()).collect::<Vec<_>>(), ["contracted", "expanded"].repeat(4));
}

// ------------------------------------------------------------------- the collective decides as an actor does

/// A host goal stage that takes the last eligible candidate (the reference takes the first), and remembers whom it
/// was asked about.
struct LastEligible(Rc<RefCell<Vec<String>>>);

impl animus::decision::DecisionProvider for LastEligible {
    fn name(&self) -> &str {
        "host"
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> nexus::Result<animus::decision::GoalResult> {
        self.0.borrow_mut().push(request.agent_id.clone());
        Ok(request.candidates.iter().filter(|c| c.eligible).last().map_or(animus::decision::GoalResult::None, |c| animus::decision::GoalResult::Selected(c.goal_id.clone())))
    }
    fn plan(&mut self, _request: &animus::decision::PlanRequest) -> nexus::Result<animus::decision::PlanOutcome> {
        Err(nexus::NexusError::new(ErrorCode::Unsupported, "goals only"))
    }
}

/// AN-01.T1 (A5: "A collective agent must use the same lifecycle, observation, decision, intent, and outcome
/// interfaces as an individual agent"; A5.1: "Do not infer that membership grants access to private beliefs").
/// The watch decides on what it is told, not on what its leader privately believes: told nothing, it chooses nothing,
/// though its leader believes the gate is threatened; once the leader reports it, it plans. A decision profile naming
/// the watch puts its goal stage to the host's provider, which picks the gate where the reference would pick the
/// vault, and the decision point in front of the stage is asked about the watch as it is about an actor.
#[test]
fn a_collective_decides_on_what_it_is_told_through_its_own_profile_and_the_decision_point() {
    let mut k = setup_collective_kernel();
    let mut w = watch(CollectiveFailurePolicy::Replan);
    w.leader_id = Some("agent:guard_b".into());
    k.register_collective(w).unwrap();
    tell(&mut k, "agent:guard_b", "gate", "threat", true);
    step_once(&mut k);
    assert_eq!(k.collectives["collective:watch"].active_goal, None, "the leader's private belief is not the watch's");
    assert!(k.assignments.is_empty());
    // The leader reports it to the watch: an observation addressed to the collective.
    tell(&mut k, "collective:watch", "gate", "threat", true);
    step_once(&mut k);
    assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:secure_gate"));
    assert_eq!(k.collectives["collective:watch"].shared_plan_steps, vec!["inspect_gate", "bar_gate"]);

    // Its own decision profile and the decision point.
    let mut k = setup_collective_kernel();
    k.register_collective(watch(CollectiveFailurePolicy::Replan)).unwrap();
    let asked = Rc::new(RefCell::new(Vec::new()));
    k.register_decision_provider("host", Box::new(LastEligible(asked.clone()))).unwrap();
    k.decision_profiles.insert(
        "profile:watch".into(),
        animus::content::DecisionProfile { id: "profile:watch".into(), agent: Some("collective:watch".into()), goal: Some(animus::content::StageSetting { provider: "host".into(), budget: 10, version: None }), ..Default::default() },
    );
    let pointed = Rc::new(RefCell::new(Vec::new()));
    let seen = pointed.clone();
    k.set_decision_point(move |r: &DecisionRequest| {
        if let DecisionRequest::SelectGoal { agent_id, .. } = r {
            seen.borrow_mut().push(agent_id.clone());
        }
        DecisionAnswer::Choose(0)
    });
    tell(&mut k, "collective:watch", "gate", "threat", true);
    tell(&mut k, "collective:watch", "vault", "threat", true);
    step_once(&mut k);
    assert_eq!(asked.borrow().as_slice(), ["collective:watch"], "the watch's goal stage went to its profile's provider");
    assert!(pointed.borrow().contains(&"collective:watch".to_string()), "and the decision point was asked about the watch");
    assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:secure_gate"), "the provider's choice, not the reference's vault");
    let selected = k.filter_events(Some("collective:watch"), Some(event::GOAL_SELECTED));
    assert_eq!(selected.last().map(|e| e.reason_code.as_str()), Some("HOST"));
}

/// AN-01.T2 (A5.2: "The kernel must not bypass a recipient's execution constraints"). Guard A's profile offers it only
/// barring the gate. The stable allocation would give the inspection to A (no open intents, first by id); it goes to
/// B, whose profile offers it, and B does it as one of its own actions.
#[test]
fn a_step_is_assigned_only_to_a_member_whose_own_profile_offers_it() {
    let mut k = AnimusKernel::new(KernelConfig::new("an01-profile", 42));
    k.start().unwrap();
    let mut a = make_agent("agent:guard_a", &["patrol", "bar"]);
    a.archetype = "sentry".into();
    k.create_agent(a).unwrap();
    k.create_agent(make_agent("agent:guard_b", &["patrol", "bar"])).unwrap();
    content(&mut k);
    k.profiles.insert("sentry".into(), animus::motivation::ArchetypeProfile { id: "sentry".into(), goals: vec![], actions: vec!["bar_gate".into()] });
    k.register_collective(watch(CollectiveFailurePolicy::Reassign)).unwrap();
    tell(&mut k, "collective:watch", "gate", "threat", true);
    step_once(&mut k);
    assert_eq!(facts(&k, "assignment.0"), is("agent:guard_b", "inspect_gate", AssignmentStatus::Active));
    let sent = k.take_dispatched();
    assert_eq!(sent.iter().map(|i| (i.agent_id.as_str(), i.action_type.as_str())).collect::<Vec<_>>(), vec![("agent:guard_b", "inspect_gate")]);
}

/// A world that owns capabilities and commits the grants the test gives it.
#[derive(Clone, Default)]
struct Authority(Rc<RefCell<Vec<nexus::Event>>>);

impl Authority {
    fn grant(&self, subject: &str, action: &str, revoked: bool) {
        let mut events = self.0.borrow_mut();
        let sequence = events.len() as u64 + 1;
        let (event_type, subjects) = if revoked { (animus::vocabulary::world::AUTHORITY_REVOKED, vec!["grant:w".to_string(), subject.to_string()]) } else { (animus::vocabulary::world::AUTHORITY_GRANTED, vec![subject.to_string()]) };
        events.push(nexus::Event {
            event_id: format!("authority:ev:{sequence}"),
            source: "authority:world".into(),
            sequence,
            tick: 1,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: subjects,
            payload: Value::map([("id", "grant:w".into()), ("action", action.into()), ("effect", "allow".into())]),
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }
}

impl nexus::Provider for Authority {
    fn describe(&self) -> nexus::ServiceDescriptor {
        let mut d = nexus::ServiceDescriptor::new("authority:world", "authority", "1");
        d.authority_scopes = vec![nexus::ownership::family::CAPABILITIES.into()];
        d.capabilities = BTreeSet::from([nexus::cap::STATE_QUERY.into(), nexus::cap::HISTORY_READ.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> nexus::Result<nexus::Frontier> {
        Ok(nexus::Frontier { revision: nexus::Revision(format!("r{}", self.0.borrow().len())), cursor: self.0.borrow().len() as u64, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&nexus::Frontier>, _q: &Value, _o: &nexus::Observer) -> nexus::Result<nexus::provider::ProjectionPage> {
        Ok(nexus::provider::ProjectionPage { frontier: self.get_frontier("world")?, items: vec![] })
    }
    fn read_events(&self, _scope: &str, after: nexus::Cursor, _through: Option<nexus::Cursor>, _filter: &nexus::EventFilter, _o: &nexus::Observer, limit: usize) -> nexus::Result<nexus::provider::EventPage> {
        let events: Vec<nexus::Event> = self.0.borrow().iter().filter(|e| e.sequence > after).take(limit).cloned().collect();
        Ok(nexus::provider::EventPage { events: events.into_iter().map(Into::into).collect(), next_cursor: self.0.borrow().len() as u64, frontier: self.get_frontier("world")? })
    }
}

/// AN-01.T3 (A5.1: "Support nested collectives ... Reject cycles in an active delegation chain ... Apply finite depth
/// and fan-out limits to recursive delegation"; A5.2: "The registered group or world authority must validate the
/// issuer's rights"). An assignment to someone who is not the issuer's member is refused. A chain of nested
/// collectives stops at the depth limit, and an issuer at its fan-out limit assigns no more. With a world that owns
/// capabilities, the scope a collective declared for itself is not authority: only what the world grants it (a revoked
/// grant ends it), or the registered group the scope names, for a recipient held as that group's member.
#[test]
fn delegation_needs_membership_stays_within_its_limits_and_a_world_authority_validates_the_scope() {
    let delegate = |id: &str, from: &str, to: &str| AssignmentRecord {
        assignment_id: id.into(),
        issuer_id: from.into(),
        recipient_id: to.into(),
        activity_def_id: "patrol".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "delegate".into(),
    };
    let collective = |id: &str, members: &[&str]| {
        let mut c = CollectiveAgent::new(id);
        c.delegated_scopes.insert("patrol".into());
        c.members.extend(members.iter().map(|m| m.to_string()));
        c
    };

    // Membership, depth and fan-out.
    let mut cfg = KernelConfig::new("an01-limits", 1);
    cfg.max_delegation_depth = 2;
    cfg.max_delegation_fanout = 2;
    let mut k = AnimusKernel::new(cfg);
    k.start().unwrap();
    for id in ["agent:1", "agent:2", "agent:3", "agent:4"] {
        k.create_agent(make_agent(id, &[])).unwrap();
    }
    k.register_collective(collective("c:top", &["c:mid", "agent:1", "agent:2"])).unwrap();
    k.register_collective(collective("c:mid", &["c:low"])).unwrap();
    k.register_collective(collective("c:low", &["agent:3"])).unwrap();
    assert_eq!(k.propose_assignment(delegate("x:stranger", "c:low", "agent:4")).unwrap_err().code, ErrorCode::NotAuthorised, "agent:4 is not the low watch's member");
    k.propose_assignment(delegate("x:1", "c:top", "c:mid")).unwrap();
    k.propose_assignment(delegate("x:2", "c:mid", "c:low")).unwrap();
    assert_eq!(k.propose_assignment(delegate("x:3", "c:low", "agent:3")).unwrap_err().code, ErrorCode::WorkLimitReached, "a chain of three exceeds the depth of two");
    k.propose_assignment(delegate("x:4", "c:top", "agent:1")).unwrap();
    assert_eq!(k.propose_assignment(delegate("x:5", "c:top", "agent:2")).unwrap_err().code, ErrorCode::WorkLimitReached, "the top already has two open");
    assert!(!k.assignments.contains_key("x:3") && !k.assignments.contains_key("x:5") && !k.assignments.contains_key("x:stranger"));

    // A world that owns capabilities is the authority for the scope.
    let world = Authority::default();
    let mut k = AnimusKernel::new(KernelConfig::new("an01-authority", 1));
    k.create_agent(make_agent("agent:1", &[])).unwrap();
    let mut sworn = make_agent("agent:2", &[]);
    sworn.memberships.insert("watchmen".into());
    k.create_agent(sworn).unwrap();
    k.register_nexus_provider(Box::new(world.clone()), nexus::Observer::unrestricted("animus")).unwrap();
    k.register_collective(collective("c:watch", &["agent:1"])).unwrap();
    // The registered group is an authority too: a collective formed over the watchmen delegates within the group to a
    // recipient held as its member, and not to one who is not.
    let mut guild = collective("c:guild", &["agent:1", "agent:2"]);
    guild.delegated_scopes = BTreeSet::from(["watchmen".to_string()]);
    k.register_collective(guild).unwrap();
    let within = |id: &str, to: &str| AssignmentRecord { scope: "watchmen".into(), ..delegate(id, "c:guild", to) };
    k.propose_assignment(within("g:1", "agent:2")).expect("a member of the group the scope names");
    assert_eq!(k.propose_assignment(within("g:2", "agent:1")).unwrap_err().code, ErrorCode::NotAuthorised, "agent:1 is not one of the watchmen");
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.propose_assignment(delegate("w:1", "c:watch", "agent:1")).unwrap_err().code, ErrorCode::NotAuthorised, "a scope the collective declared for itself is not the world's grant");
    world.grant("c:watch", "patrol", false);
    k.step(2, 10).unwrap();
    assert_eq!(k.collectives["c:watch"].granted_scopes, BTreeSet::from(["patrol".to_string()]));
    k.propose_assignment(delegate("w:2", "c:watch", "agent:1")).unwrap();
    world.grant("c:watch", "patrol", true);
    k.step(3, 10).unwrap();
    assert_eq!(k.propose_assignment(delegate("w:3", "c:watch", "agent:1")).unwrap_err().code, ErrorCode::NotAuthorised, "and the revoked grant ends it");
    // The grant is the collective's state: saved and restored with it.
    let mut r = AnimusKernel::new(KernelConfig::new("an01-authority", 1));
    r.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(r.collectives, k.collectives);
}

/// BA-CAR-001 SYS-06 and spec 12.1 (the aggregate profile's decision representation is "Cohort or group"): a subject
/// contracted into a cohort does not decide as an individual. Three reserves who would each seal the vault on their
/// own are contracted; for as long as they are aggregate none of them selects a goal, plans or sends an intent, a
/// collective offers them no work (a proposal naming one is refused), the fidelity policy does not move one out of
/// its cohort and a host's request for one is refused, while an individual beside them, who believes the same,
/// decides and sends its work. Once the cohort is expanded, each of them decides at once and sends its own work.
/// Before, the decision loop did not look at the profile, so a cohort's members went on deciding and sending work
/// as individuals while their quantities sat in the cohort's account.
#[test]
fn an_aggregate_member_decides_only_as_its_cohort_and_for_itself_again_after_expansion() {
    use animus::fidelity::AggregationPolicy;
    use animus::types::FidelityProfile;
    let mut k = AnimusKernel::new(KernelConfig::new("sys06-aggregate", 42));
    k.start().unwrap();
    let reserves = ["agent:r1", "agent:r2", "agent:r3"];
    for id in reserves.iter().chain(["agent:free"].iter()) {
        k.create_agent(make_agent(id, &["patrol", "bar"])).unwrap();
    }
    content(&mut k);
    // The policy holds everyone individual: were it to reach a cohort's member, it would move it out of the cohort.
    k.fidelity_policy = Some(animus::life::FidelityPolicy::default());
    let mut watch = CollectiveAgent::new("collective:reserve");
    for id in reserves {
        watch.members.insert(id.into());
    }
    watch.delegated_scopes.insert("patrol".into());
    watch.compulsory_scopes.insert("patrol".into());
    watch.assignment_scope = "patrol".into();
    k.register_collective(watch).unwrap();
    let holdings: BTreeMap<String, BTreeMap<String, i64>> = reserves.iter().map(|id| (id.to_string(), BTreeMap::from([("coin".to_string(), 10)]))).collect();
    k.contract_cohort("cohort:reserve", &holdings, AggregationPolicy::ExactPreservation, BTreeSet::new(), "executor:herd").unwrap();
    for id in reserves.iter().chain(["agent:free"].iter()) {
        tell(&mut k, id, "vault", "threat", true);
    }
    let mut sent = Vec::new();
    for _ in 0..3 {
        step_once(&mut k);
        sent.extend(k.take_dispatched());
    }
    for id in reserves {
        assert_eq!(k.agents[id].fidelity, FidelityProfile::Aggregate, "{id} is still aggregate: the policy did not move it out of its cohort");
        assert!(k.agents[id].current_goal.is_none(), "{id} selected no goal");
        assert!(!k.plans.contains_key(id), "{id} made no plan");
        assert!(sent.iter().all(|i| i.agent_id != id), "{id} sent nothing");
        assert!(k.filter_events(Some(id), Some(event::GOAL_SELECTED)).is_empty() && k.filter_events(Some(id), Some(event::PLAN_GENERATED)).is_empty(), "{id} journaled no decision");
    }
    assert_eq!(sent.iter().filter(|i| i.agent_id == "agent:free").map(|i| i.action_type.as_str()).collect::<Vec<_>>(), vec!["seal_vault"], "the individual beside them decides and sends its work");
    // No work is offered to a cohort's member, and a host may not move one out of its cohort alone.
    let offer = AssignmentRecord {
        assignment_id: "assignment.host".into(),
        issuer_id: "collective:reserve".into(),
        recipient_id: "agent:r1".into(),
        activity_def_id: "patrol".into(),
        scope: "patrol".into(),
        priority_class: 5,
        deadline_tick: None,
        compulsory: true,
        status: AssignmentStatus::Proposed,
        cause: "test".into(),
    };
    assert_eq!(k.propose_assignment(offer).unwrap_err().code, ErrorCode::PreconditionFailed);
    assert!(k.assignments.is_empty());
    assert_eq!(k.request_fidelity("agent:r2", FidelityProfile::Individual, None).unwrap_err().code, ErrorCode::PreconditionFailed);
    assert_eq!(k.agents["agent:r2"].fidelity, FidelityProfile::Aggregate);

    // Expanded, each decides for itself at once and sends its own work.
    k.expand_cohort("cohort:reserve", 0, "executor:town").unwrap();
    step_once(&mut k);
    let after = k.take_dispatched();
    for id in reserves {
        assert_eq!(k.agents[id].fidelity, FidelityProfile::Individual);
        assert_eq!(k.agents[id].current_goal.as_deref(), Some("goal:secure_vault"), "{id} decides again");
        assert_eq!(after.iter().filter(|i| i.agent_id == id).map(|i| i.action_type.as_str()).collect::<Vec<_>>(), vec!["seal_vault"], "{id} sends its own work");
    }
}

/// BA-CAR-001 SYS-06 and GEN-05; spec 12.2: "If conversion fails, preserve the checkpoint and restore the previous
/// profile with a new lease or suspend the operation". A contraction the world refuses at its next commit is undone in
/// the agency even inside the minimum residence, which an expansion respects: `revert_contraction` gives each member
/// back the profile and the executor it had before the contraction, under a new lease epoch, pinned or not, with one
/// fidelity.changed event (reason `reverted`), and closes the ledger; the members decide for themselves again. What
/// it needs survives a save: a kernel restored while the cohort is aggregate reverts it the same way. A revert that
/// cannot be done (an unknown cohort, a ledger whose member is not aggregate) changes nothing. Before, the only way
/// back was `expand_cohort`, which refuses inside the minimum residence, so with a residence of 2 ticks or more a
/// refused contraction left the members aggregate while the world kept their quantities in their own accounts.
#[test]
fn a_refused_contraction_is_reverted_inside_the_minimum_residence_to_the_previous_profiles_under_new_leases() {
    use animus::fidelity::AggregationPolicy;
    use animus::types::FidelityProfile;
    let mut cfg = KernelConfig::new("sys06-revert", 42);
    cfg.min_fidelity_residence_ticks = 5;
    let mut k = AnimusKernel::new(cfg);
    k.start().unwrap();
    let reserves = ["agent:r1", "agent:r2", "agent:r3"];
    for id in reserves {
        k.create_agent(make_agent(id, &["patrol"])).unwrap();
    }
    content(&mut k);
    step_once(&mut k);
    // agent:r1 is held embodied by the host's scene before the contraction.
    k.request_fidelity("agent:r1", FidelityProfile::Embodied, Some("executor:scene")).unwrap().unwrap();
    while k.tick() < 7 {
        step_once(&mut k);
    }
    let before: BTreeMap<String, (FidelityProfile, String, u64)> = reserves
        .iter()
        .map(|id| {
            let lease = k.fidelity.leases.current(id).unwrap();
            (id.to_string(), (k.agents[*id].fidelity, lease.holder.clone(), lease.epoch))
        })
        .collect();
    assert_eq!(before["agent:r1"].0, FidelityProfile::Embodied);
    let holdings: BTreeMap<String, BTreeMap<String, i64>> = reserves.iter().map(|id| (id.to_string(), BTreeMap::from([("coin".to_string(), 10)]))).collect();
    k.contract_cohort("cohort:reserve", &holdings, AggregationPolicy::StatisticalRedistribution, BTreeSet::new(), "executor:herd").unwrap();
    let aggregate_epoch: BTreeMap<String, u64> = reserves.iter().map(|id| (id.to_string(), k.fidelity.leases.current(id).unwrap().epoch)).collect();
    // The world answers at its next commit, a tick on, and refuses: the quantities stayed in the members' own accounts.
    step_once(&mut k);
    k.agents.get_mut("agent:r3").unwrap().fidelity_pinned = true;
    let hash = k.state_hash();
    assert_eq!(k.expand_cohort("cohort:reserve", 0, "executor:town").unwrap_err().code, ErrorCode::PreconditionFailed, "an expansion respects the minimum residence");
    assert_eq!(k.state_hash(), hash);

    // Saved while aggregate, restored into a new kernel: the ledger keeps what the revert gives back.
    let mut r = AnimusKernel::new(k.cfg.clone());
    content(&mut r);
    r.restore_snapshot(&k.export_snapshot()).unwrap();
    r.start().unwrap();
    assert_eq!(r.fidelity.cohorts, k.fidelity.cohorts);

    for kx in [&mut k, &mut r] {
        // Refusals change nothing.
        let hash = kx.state_hash();
        assert_eq!(kx.revert_contraction("cohort:nobody").unwrap_err().code, ErrorCode::UnknownReference);
        assert_eq!(kx.state_hash(), hash);

        let reverted = kx.revert_contraction("cohort:reserve").unwrap();
        assert_eq!(reverted, reserves.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(kx.fidelity.cohorts.is_empty(), "the ledger is closed");
        for id in reserves {
            let lease = kx.fidelity.leases.current(id).unwrap();
            assert_eq!(kx.agents[id].fidelity, before[id].0, "{id} has its previous profile");
            assert_eq!(lease.holder, before[id].1, "{id} is carried out by its previous executor");
            assert!(lease.epoch > aggregate_epoch[id], "{id} under a new lease");
            assert!(lease.active);
            assert_eq!(kx.cohort_of(id), None);
            let changes: Vec<(String, String)> = kx.filter_events(Some(id), Some(event::FIDELITY_CHANGED)).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect();
            assert_eq!(changes.last(), Some(&("cohort:reserve".to_string(), "reverted".to_string())));
        }
        // Individual again, each decides for itself and sends its own work.
        for id in reserves {
            tell(kx, id, "vault", "threat", true);
        }
        step_once(kx);
        let sent = kx.take_dispatched();
        for id in reserves {
            assert_eq!(sent.iter().filter(|i| i.agent_id == id).map(|i| i.action_type.as_str()).collect::<Vec<_>>(), vec!["seal_vault"], "{id}");
        }
    }

    // A ledger whose member is not aggregate (it changed profile some other way) is not reverted, and nothing changes.
    k.fidelity.cohorts.insert("cohort:odd".into(), animus::fidelity::AggregateCohort::contract("cohort:odd", &[("agent:r2".to_string(), BTreeMap::new(), vec![])]).unwrap());
    let hash = k.state_hash();
    assert_eq!(k.revert_contraction("cohort:odd").unwrap_err().code, ErrorCode::PreconditionFailed);
    assert_eq!(k.state_hash(), hash);
}

struct VersionedCollectiveProvider {
    name: String,
    version: String,
    calls: Rc<RefCell<Vec<(String, &'static str, String, u64)>>>,
    pick: String,
    plan_steps: Vec<String>,
}

impl animus::decision::DecisionProvider for VersionedCollectiveProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn version(&self) -> &str {
        &self.version
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> nexus::Result<animus::decision::GoalResult> {
        self.calls.borrow_mut().push((self.name.clone(), "goal", request.agent_id.clone(), request.budget));
        Ok(animus::decision::GoalResult::Selected(self.pick.clone()))
    }
    fn plan(&mut self, request: &animus::decision::PlanRequest) -> nexus::Result<animus::decision::PlanOutcome> {
        self.calls.borrow_mut().push((self.name.clone(), "plan", request.agent_id.clone(), request.budget));
        let plan = animus::ActivePlan { goal_id: request.goal.id.clone(), steps: self.plan_steps.clone(), next_step: 0, cost: 2, dependencies: Default::default(), valid: true };
        Ok(animus::decision::PlanOutcome { work: Some(1), ..animus::decision::PlanOutcome::planned(plan) })
    }
}

/// BA-CAR-001 AN-04.T2 ("Two subjects can use different approved decision providers and budgets in one session"),
/// addendum A5 ("A collective agent must use the same lifecycle, observation, decision, intent, and outcome interfaces
/// as an individual agent") and A6.1 ("Reject an incompatible required stage").
///
/// An autonomous collective enforces both PROVIDER_UNKNOWN and PROVIDER_VERSION across its goal and plan stages before
/// calling either provider, so an unapproved version or missing plan provider leaves active_goal, shared_plan,
/// assignments and decision_records untouched (GEN-05) while another subject with an approved provider advances in the
/// same session; restoring a checkpoint taken after refusal and supplying the approved provider matches the
/// uninterrupted run hash for hash (GEN-04).
#[test]
fn an_autonomous_collective_enforces_approved_provider_names_and_versions() {
    use animus::content::{DecisionProfile, StageSetting};
    use animus::decision::REFERENCE_PROVIDER;

    let stage_events = |k: &AnimusKernel, subject: &str, kind: &str| -> Vec<(String, String, Option<String>)> {
        k.filter_events(Some(subject), Some(kind))
            .iter()
            .map(|e| (e.correlation_id.clone(), e.reason_code.clone(), e.provider.clone()))
            .collect()
    };

    // 1. Two autonomous collectives in one session: watch pins host:decider v2 (only v1 registered -> refused);
    // reserve uses approved host:approved v1 with its own budget -> decides, plans and assigns.
    let calls = Rc::new(RefCell::new(Vec::new()));
    let setup = |calls: &Rc<RefCell<Vec<(String, &'static str, String, u64)>>>, decider_ver: &str| -> AnimusKernel {
        let mut k = AnimusKernel::new(KernelConfig::new("an04-collectives", 42));
        k.start().unwrap();
        k.create_agent(make_agent("agent:guard_a", &["patrol", "bar"])).unwrap();
        k.create_agent(make_agent("agent:guard_b", &["patrol", "bar"])).unwrap();
        k.create_agent(make_agent("agent:guard_c", &["patrol"])).unwrap();
        content(&mut k);
        k.register_collective(watch(CollectiveFailurePolicy::Replan)).unwrap();
        let mut reserve = CollectiveAgent::new("collective:reserve");
        reserve.members = BTreeSet::from(["agent:guard_c".into()]);
        reserve.delegated_scopes = BTreeSet::from(["scope:reserve".into()]);
        reserve.collective_goals = vec!["goal:secure_vault".into()];
        reserve.assignment_scope = "scope:reserve".into();
        reserve.autonomous = true;
        reserve.lease_ticks = 5;
        k.register_collective(reserve).unwrap();
        k.decision_profiles.insert(
            "profile:watch".into(),
            DecisionProfile {
                id: "profile:watch".into(),
                agent: Some("collective:watch".into()),
                goal: Some(StageSetting { provider: "host:decider".into(), budget: 15, version: Some("2".into()) }),
                plan: Some(StageSetting { provider: "host:decider".into(), budget: 25, version: Some("2".into()) }),
                ..Default::default()
            },
        );
        k.decision_profiles.insert(
            "profile:reserve".into(),
            DecisionProfile {
                id: "profile:reserve".into(),
                agent: Some("collective:reserve".into()),
                goal: Some(StageSetting { provider: "host:approved".into(), budget: 7, version: Some("1".into()) }),
                ..Default::default()
            },
        );
        k.register_decision_provider(
            "host:decider",
            Box::new(VersionedCollectiveProvider {
                name: "host:decider".into(),
                version: decider_ver.into(),
                calls: calls.clone(),
                pick: "goal:secure_gate".into(),
                plan_steps: vec!["inspect_gate".into(), "bar_gate".into()],
            }),
        )
        .unwrap();
        k.register_decision_provider(
            "host:approved",
            Box::new(VersionedCollectiveProvider {
                name: "host:approved".into(),
                version: "1".into(),
                calls: calls.clone(),
                pick: "goal:secure_vault".into(),
                plan_steps: vec!["seal_vault".into()],
            }),
        )
        .unwrap();
        k
    };

    let mut k = setup(&calls, "1");
    let rev_before = k.collectives["collective:watch"].revision;
    tell(&mut k, "collective:watch", "gate", "threat", true);
    tell(&mut k, "collective:reserve", "vault", "threat", true);
    step_once(&mut k);

    assert_eq!(
        stage_events(&k, "collective:watch", event::GOAL_REJECTED),
        vec![("profile:watch".into(), "PROVIDER_VERSION".into(), Some("host:decider".into()))],
        "watch is refused with PROVIDER_VERSION when only v1 is registered for a v2-pinned stage"
    );
    assert!(calls.borrow().iter().all(|(_, _, who, _)| who != "collective:watch"), "unapproved provider must never be called for watch");
    assert!(k.decision_records().iter().all(|r| r.agent_id != "collective:watch"), "no decision record written for refused watch");
    assert_eq!(k.collectives["collective:watch"].active_goal, None, "active_goal untouched on refusal");
    assert!(k.collectives["collective:watch"].shared_plan.is_empty(), "shared_plan untouched on refusal");
    assert_eq!(k.collectives["collective:watch"].revision, rev_before, "collective revision untouched on refusal");
    assert!(k.assignments.values().all(|a| a.issuer_id != "collective:watch"), "no assignments issued by refused watch");

    // Meanwhile collective:reserve used its own approved provider and budget in the same session.
    assert_eq!(k.collectives["collective:reserve"].active_goal.as_deref(), Some("goal:secure_vault"));
    assert_eq!(k.collectives["collective:reserve"].shared_plan_steps, vec!["seal_vault"]);
    assert!(calls.borrow().contains(&("host:approved".into(), "goal", "collective:reserve".into(), 7)));
    assert_eq!(k.assignments.values().filter(|a| a.issuer_id == "collective:reserve").count(), 1);

    // 2. Restore the post-refusal checkpoint into a kernel with approved v2 registered: watch now decides, plans and
    // assigns using its approved provider and per-stage budgets (GEN-04).
    let snap = k.export_snapshot();
    let v2_calls = Rc::new(RefCell::new(Vec::new()));
    let mut k2 = setup(&v2_calls, "2");
    k2.restore_snapshot(&snap).unwrap();
    assert_eq!(k2.state_hash(), k.state_hash(), "restored kernel matches saved state hash before stepping");
    step_once(&mut k2);

    assert_eq!(k2.collectives["collective:watch"].active_goal.as_deref(), Some("goal:secure_gate"));
    assert_eq!(k2.collectives["collective:watch"].shared_plan_steps, vec!["inspect_gate", "bar_gate"]);
    assert_eq!(k2.assignments.values().filter(|a| a.issuer_id == "collective:watch").count(), 1);
    assert!(v2_calls.borrow().contains(&("host:decider".into(), "goal", "collective:watch".into(), 15)));
    assert!(v2_calls.borrow().contains(&("host:decider".into(), "plan", "collective:watch".into(), 25)));
    assert!(k2.decision_records().iter().any(|rec| rec.agent_id == "collective:watch" && rec.provider_version == "2"));

    // Checkpoint/restore parity with approved provider: restored twin equals uninterrupted kernel hash for hash (GEN-04).
    let mid_snap = k2.export_snapshot();
    let twin_calls = Rc::new(RefCell::new(Vec::new()));
    let mut twin = setup(&twin_calls, "2");
    twin.restore_snapshot(&mid_snap).unwrap();
    assert_eq!(twin.state_hash(), k2.state_hash());
    step_once(&mut k2);
    step_once(&mut twin);
    assert_eq!(twin.state_hash(), k2.state_hash(), "restored and uninterrupted kernels match hash for hash");
    assert_eq!(twin.collectives["collective:watch"], k2.collectives["collective:watch"]);
    assert_eq!(twin.decision_records(), k2.decision_records());

    // 3. Restoring that active collective into a kernel whose provider is unapproved (v1) refuses without mutating
    // existing active_goal, shared_plan, revision or decision_records (GEN-05).
    let down_calls = Rc::new(RefCell::new(Vec::new()));
    let mut down = setup(&down_calls, "1");
    down.restore_snapshot(&mid_snap).unwrap();
    let goal_before = down.collectives["collective:watch"].active_goal.clone();
    let plan_before = down.collectives["collective:watch"].shared_plan.clone();
    let rev_before = down.collectives["collective:watch"].revision;
    let watch_records_before = down.decision_records().iter().filter(|r| r.agent_id == "collective:watch").count();
    step_once(&mut down);
    assert_eq!(stage_events(&down, "collective:watch", event::GOAL_REJECTED).last(), Some(&("profile:watch".into(), "PROVIDER_VERSION".into(), Some("host:decider".into()))));
    assert!(down_calls.borrow().iter().all(|(_, _, who, _)| who != "collective:watch"), "downgraded provider was not invoked");
    assert_eq!(down.decision_records().iter().filter(|r| r.agent_id == "collective:watch").count(), watch_records_before, "no new record for watch");
    assert_eq!(down.collectives["collective:watch"].active_goal, goal_before);
    assert_eq!(down.collectives["collective:watch"].shared_plan, plan_before);
    assert_eq!(down.collectives["collective:watch"].revision, rev_before);

    // 4. Archetype-bound profile ("collective"): approved goal provider + unapproved plan version fails BEFORE goal_stage.
    let calls4 = Rc::new(RefCell::new(Vec::new()));
    let mut k4 = setup_collective_kernel();
    k4.register_collective(watch(CollectiveFailurePolicy::Replan)).unwrap();
    k4.register_decision_provider(
        "host:goal",
        Box::new(VersionedCollectiveProvider { name: "host:goal".into(), version: "1".into(), calls: calls4.clone(), pick: "goal:secure_gate".into(), plan_steps: vec![] }),
    )
    .unwrap();
    k4.register_decision_provider(
        "host:plan",
        Box::new(VersionedCollectiveProvider { name: "host:plan".into(), version: "1".into(), calls: calls4.clone(), pick: "goal:secure_gate".into(), plan_steps: vec!["inspect_gate".into(), "bar_gate".into()] }),
    )
    .unwrap();
    k4.decision_profiles.insert(
        "profile:col_arch".into(),
        DecisionProfile {
            id: "profile:col_arch".into(),
            archetype: Some("collective".into()),
            goal: Some(StageSetting { provider: "host:goal".into(), budget: 10, version: Some("1".into()) }),
            plan: Some(StageSetting { provider: "host:plan".into(), budget: 10, version: Some("2".into()) }),
            ..Default::default()
        },
    );
    tell(&mut k4, "collective:watch", "gate", "threat", true);
    let rev4 = k4.collectives["collective:watch"].revision;
    step_once(&mut k4);
    assert_eq!(
        stage_events(&k4, "collective:watch", event::GOAL_REJECTED),
        vec![("profile:col_arch".into(), "PROVIDER_VERSION".into(), Some("host:plan".into()))]
    );
    assert!(calls4.borrow().is_empty(), "plan version mismatch must stop before goal_stage is called");
    assert!(k4.decision_records().is_empty());
    assert_eq!(k4.collectives["collective:watch"].active_goal, None, "active_goal must not be mutated before plan check");
    assert_eq!(k4.collectives["collective:watch"].revision, rev4);

    // 5. Unregistered plan provider fails up-front with PROVIDER_UNKNOWN before mutating active_goal.
    k4.decision_profiles.get_mut("profile:col_arch").unwrap().plan = Some(StageSetting { provider: "host:missing_plan".into(), budget: 10, version: None });
    step_once(&mut k4);
    assert_eq!(
        stage_events(&k4, "collective:watch", event::GOAL_REJECTED).last(),
        Some(&("profile:col_arch".into(), "PROVIDER_UNKNOWN".into(), Some("host:missing_plan".into())))
    );
    assert!(calls4.borrow().is_empty(), "missing plan provider must stop before goal_stage is called");
    assert!(k4.decision_records().is_empty());
    assert_eq!(k4.collectives["collective:watch"].active_goal, None);
    assert_eq!(k4.collectives["collective:watch"].revision, rev4);

    // 6. Unregistered goal provider fails with PROVIDER_UNKNOWN.
    k4.decision_profiles.get_mut("profile:col_arch").unwrap().goal = Some(StageSetting { provider: "host:missing_goal".into(), budget: 10, version: None });
    k4.decision_profiles.get_mut("profile:col_arch").unwrap().plan = None;
    step_once(&mut k4);
    assert_eq!(
        stage_events(&k4, "collective:watch", event::GOAL_REJECTED).last(),
        Some(&("profile:col_arch".into(), "PROVIDER_UNKNOWN".into(), Some("host:missing_goal".into())))
    );
    assert_eq!(k4.collectives["collective:watch"].active_goal, None);

    // 7. Reference provider pinned to an unapproved version fails with PROVIDER_VERSION on either stage.
    k4.decision_profiles.get_mut("profile:col_arch").unwrap().goal = Some(StageSetting { provider: REFERENCE_PROVIDER.into(), budget: 10, version: Some("99".into()) });
    k4.decision_profiles.get_mut("profile:col_arch").unwrap().plan = None;
    step_once(&mut k4);
    assert_eq!(
        stage_events(&k4, "collective:watch", event::GOAL_REJECTED).last(),
        Some(&("profile:col_arch".into(), "PROVIDER_VERSION".into(), Some(REFERENCE_PROVIDER.into())))
    );
    assert_eq!(k4.collectives["collective:watch"].active_goal, None);

    k4.decision_profiles.get_mut("profile:col_arch").unwrap().goal = Some(StageSetting { provider: "host:goal".into(), budget: 10, version: Some("1".into()) });
    k4.decision_profiles.get_mut("profile:col_arch").unwrap().plan = Some(StageSetting { provider: REFERENCE_PROVIDER.into(), budget: 10, version: Some("99".into()) });
    step_once(&mut k4);
    assert_eq!(
        stage_events(&k4, "collective:watch", event::GOAL_REJECTED).last(),
        Some(&("profile:col_arch".into(), "PROVIDER_VERSION".into(), Some(REFERENCE_PROVIDER.into())))
    );
    assert!(calls4.borrow().is_empty(), "reference plan version mismatch must stop before goal_stage");
    assert_eq!(k4.collectives["collective:watch"].active_goal, None);
}

/// BA-CAR-001 AN-04.T1 ("A subject cannot select a goal excluded by its profile, even when the need threshold is
/// met"), AN-01.T1, addendum A5 ("A collective agent must use the same lifecycle, observation, decision, intent, and
/// outcome interfaces as an individual agent") and A6.1 ("Resolve each archetype to a profile; permit per-agent,
/// per-group, and per-fidelity overrides"), GEN-04, GEN-05 and GEN-06 (pins `README.md:119-120`).
///
/// `AnimusKernel::profile_for` resolves a registered collective through `profile_overrides` first (failing closed on
/// an unknown override) and otherwise through the `"collective"` `ArchetypeProfile` in `self.profiles`, matching
/// `decision_profile_for`. An autonomous collective with empty (or broader) `collective_goals` therefore cannot
/// select goals or plan with actions excluded by its `"collective"` profile.
#[test]
fn an_autonomous_collective_resolves_its_collective_archetype_profile_and_overrides() {
    use animus::content::{DecisionProfile, StageSetting};
    use animus::decision::{DecisionProvider, GoalRequest, GoalResult, PlanOutcome, PlanRequest};
    use animus::motivation::ArchetypeProfile;

    struct RecordingGoalProvider {
        seen: Rc<RefCell<Vec<(String, Vec<String>)>>>,
    }
    impl DecisionProvider for RecordingGoalProvider {
        fn name(&self) -> &str {
            "host:rec"
        }
        fn select_goal(&mut self, request: &GoalRequest) -> nexus::Result<GoalResult> {
            let ids: Vec<String> = request.candidates.iter().map(|c| c.goal_id.clone()).collect();
            self.seen.borrow_mut().push((request.agent_id.clone(), ids));
            Ok(request.candidates.iter().filter(|c| c.eligible).max_by_key(|c| c.utility).map_or(GoalResult::None, |c| GoalResult::Selected(c.goal_id.clone())))
        }
        fn plan(&mut self, _request: &PlanRequest) -> nexus::Result<PlanOutcome> {
            Err(nexus::NexusError::new(ErrorCode::Unsupported, "goal only"))
        }
    }

    let build = |with_collective_profile: bool, seen: Option<Rc<RefCell<Vec<(String, Vec<String>)>>>>| -> AnimusKernel {
        let mut k = AnimusKernel::new(KernelConfig::new("col-profile", 19));
        k.start().unwrap();
        k.create_agent(make_agent("agent:guard_a", &["patrol", "eat"])).unwrap();
        k.create_agent(make_agent("agent:guard_b", &["patrol", "eat"])).unwrap();
        k.goals.push(make_goal("goal:guard", 5, 200, "gate.threat", "gate.secured"));
        // High-priority, high-urgency goal that would always win if not excluded by the `"collective"` profile.
        k.goals.push(make_goal("goal:eat", 10, 9000, "food.ready", "belly.full"));
        k.actions.extend([
            // Cheaper shortcut action excluded by the `"collective"` profile; proves action filtering too.
            make_action("action:shortcut", 1, &["patrol"], &[("gate.threat", true)], &[("gate.secured", true)]),
            make_action("action:guard", 5, &["patrol"], &[("gate.threat", true)], &[("gate.secured", true)]),
            make_action("action:eat", 1, &["eat"], &[("food.ready", true)], &[("belly.full", true)]),
        ]);
        if with_collective_profile {
            k.profiles.insert(
                "collective".into(),
                ArchetypeProfile { id: "collective".into(), goals: vec!["goal:guard".into()], actions: vec!["action:guard".into()] },
            );
        }
        k.profiles.insert(
            "profile:foragers".into(),
            ArchetypeProfile { id: "profile:foragers".into(), goals: vec!["goal:eat".into()], actions: vec!["action:eat".into()] },
        );
        if let Some(seen) = seen {
            k.decision_profiles.insert(
                "dp:collective".into(),
                DecisionProfile {
                    id: "dp:collective".into(),
                    archetype: Some("collective".into()),
                    goal: Some(StageSetting { provider: "host:rec".into(), budget: 10, version: None }),
                    ..Default::default()
                },
            );
            k.register_decision_provider("host:rec", Box::new(RecordingGoalProvider { seen })).unwrap();
        }
        k
    };

    let mk_col = |id: &str, scope: &str, goals: Vec<&str>| -> CollectiveAgent {
        let mut c = CollectiveAgent::new(id);
        c.members.insert("agent:guard_a".into());
        c.members.insert("agent:guard_b".into());
        c.delegated_scopes.insert(scope.into());
        c.assignment_scope = scope.into();
        c.collective_goals = goals.into_iter().map(str::to_string).collect();
        c.autonomous = true;
        c.priority_class = 5;
        c
    };

    // 1. ArchetypeProfile `"collective"` + DecisionProfile(archetype: "collective") both resolve for an autonomous
    // collective with empty `collective_goals`, excluding high-urgency `goal:eat` and cheaper `action:shortcut`.
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut k = build(true, Some(seen.clone()));
    k.register_collective(mk_col("collective:watch", "patrol", vec![])).unwrap();
    // Non-empty `collective_goals` mentioning an excluded goal still intersects with `"collective"` and excludes it.
    k.register_collective(mk_col("collective:strict", "patrol", vec!["goal:eat", "goal:guard"])).unwrap();
    // Per-collective override takes precedence over `"collective"`.
    k.register_collective(mk_col("collective:foragers", "forage", vec![])).unwrap();
    k.profile_overrides.insert("collective:foragers".into(), "profile:foragers".into());
    // Unknown per-collective override fails closed (neither `"collective"` nor full catalogue).
    k.register_collective(mk_col("collective:broken", "patrol", vec![])).unwrap();
    k.profile_overrides.insert("collective:broken".into(), "profile:missing".into());

    let goal_ids = |k: &AnimusKernel, id: &str| -> Vec<String> { k.profile_for(id).0.into_iter().map(|g| g.id).collect() };
    let action_ids = |k: &AnimusKernel, id: &str| -> Vec<String> { k.profile_for(id).1.into_iter().map(|a| a.id).collect() };

    assert_eq!(goal_ids(&k, "collective:watch"), vec!["goal:guard".to_string()], "collective resolves archetype `collective` goals");
    assert_eq!(action_ids(&k, "collective:watch"), vec!["action:guard".to_string()], "collective resolves archetype `collective` actions");
    assert_eq!(goal_ids(&k, "collective:foragers"), vec!["goal:eat".to_string()], "per-collective override beats `collective`");
    assert_eq!(action_ids(&k, "collective:foragers"), vec!["action:eat".to_string()]);
    assert!(goal_ids(&k, "collective:broken").is_empty() && action_ids(&k, "collective:broken").is_empty(), "unknown collective override fails closed");
    // Individual agent of archetype `guard` is unaffected by `"collective"` profile.
    assert_eq!(goal_ids(&k, "agent:guard_a"), vec!["goal:guard".to_string(), "goal:eat".to_string()]);

    for cid in ["collective:watch", "collective:strict", "collective:foragers", "collective:broken"] {
        tell(&mut k, cid, "gate", "threat", true);
        tell(&mut k, cid, "food", "ready", true);
    }
    step_once(&mut k);

    assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:guard"), "watch selects allowed goal:guard, never excluded goal:eat");
    assert_eq!(k.collectives["collective:watch"].shared_plan_steps, vec!["action:guard".to_string()], "watch plans only allowed action:guard, never excluded cheaper action:shortcut");
    assert!(k.filter_events(Some("collective:watch"), None).iter().all(|e| e.correlation_id != "goal:eat"), "watch events never name excluded goal:eat");

    assert_eq!(k.collectives["collective:strict"].active_goal.as_deref(), Some("goal:guard"), "explicit collective_goals cannot bypass profile exclusion");
    assert_eq!(k.collectives["collective:strict"].shared_plan_steps, vec!["action:guard".to_string()]);

    assert_eq!(k.collectives["collective:foragers"].active_goal.as_deref(), Some("goal:eat"), "per-collective override admits goal:eat");
    assert_eq!(k.collectives["collective:foragers"].shared_plan_steps, vec!["action:eat".to_string()]);

    assert_eq!(k.collectives["collective:broken"].active_goal, None, "unknown override selects nothing (GEN-05)");
    assert!(k.collectives["collective:broken"].shared_plan.is_empty());
    assert!(k.assignments.values().all(|a| a.issuer_id != "collective:broken"), "unknown override issues no assignments");

    // DecisionProfile(archetype: "collective") received ONLY the profile-filtered candidates for each collective.
    let seen_map: BTreeMap<String, Vec<String>> = seen.borrow().iter().cloned().collect();
    assert_eq!(seen_map.get("collective:watch"), Some(&vec!["goal:guard".to_string()]));
    assert_eq!(seen_map.get("collective:strict"), Some(&vec!["goal:guard".to_string()]));
    assert_eq!(seen_map.get("collective:foragers"), Some(&vec!["goal:eat".to_string()]));
    assert!(!seen_map.contains_key("collective:broken"), "failed-closed collective never invokes decision provider");

    // 2. Checkpoint/restore parity (GEN-04, AN-04.T3) and refusal when override profile is missing on restore (GEN-05).
    let mut k_save = build(true, None);
    k_save.register_collective(mk_col("collective:watch", "patrol", vec![])).unwrap();
    k_save.register_collective(mk_col("collective:foragers", "forage", vec![])).unwrap();
    k_save.profile_overrides.insert("collective:foragers".into(), "profile:foragers".into());
    for cid in ["collective:watch", "collective:foragers"] {
        tell(&mut k_save, cid, "gate", "threat", true);
        tell(&mut k_save, cid, "food", "ready", true);
    }
    let snap = k_save.export_snapshot();
    let mut k_restored = build(true, None);
    k_restored.restore_snapshot(&snap).unwrap();
    assert_eq!(k_restored.state_hash(), k_save.state_hash(), "restored kernel matches state hash immediately");
    assert_eq!(goal_ids(&k_restored, "collective:watch"), vec!["goal:guard".to_string()]);
    assert_eq!(goal_ids(&k_restored, "collective:foragers"), vec!["goal:eat".to_string()]);
    step_once(&mut k_save);
    step_once(&mut k_restored);
    assert_eq!(k_restored.state_hash(), k_save.state_hash(), "restored and uninterrupted collectives match hash after stepping");
    assert_eq!(k_restored.collectives["collective:watch"].active_goal.as_deref(), Some("goal:guard"));
    assert_eq!(k_restored.collectives["collective:foragers"].active_goal.as_deref(), Some("goal:eat"));

    // Restoring into a kernel missing the collective's override profile fails with IncompatibleVersion without mutation.
    let mut k_missing = build(true, None);
    k_missing.profiles.remove("profile:foragers");
    let before = k_missing.state_hash();
    assert_eq!(k_missing.restore_snapshot(&snap).unwrap_err().code, ErrorCode::IncompatibleVersion);
    assert_eq!(k_missing.state_hash(), before);

    // 3. Without a `"collective"` profile loaded, a collective with no override falls back to all registered goals/actions.
    let mut k_plain = build(false, None);
    k_plain.register_collective(mk_col("collective:watch", "patrol", vec![])).unwrap();
    assert_eq!(goal_ids(&k_plain, "collective:watch"), vec!["goal:guard".to_string(), "goal:eat".to_string()]);
    tell(&mut k_plain, "collective:watch", "gate", "threat", true);
    tell(&mut k_plain, "collective:watch", "food", "ready", true);
    step_once(&mut k_plain);
    assert_eq!(k_plain.collectives["collective:watch"].active_goal.as_deref(), Some("goal:eat"));
}

/// BA-CAR-002 AN-R01.T2 ("Invalid, unauthorized, expired and cyclic assignments are rejected with traceable reasons")
/// and ANIMUS addendum A5.2: an assignment proposed with a deadline at or before the current tick is refused at
/// proposal with `PreconditionFailed`, leaves `assignments` and `next_assignment_seq` unchanged, logs
/// `assignment.rejected` with reason `DEADLINE`, and asks no decision point; accepting an assignment whose deadline
/// has already passed is likewise refused and transitions it to `Expired`.
#[test]
fn an_expired_assignment_is_refused_with_its_reason_and_changes_nothing() {
    let mut k = setup_collective_kernel();
    let mut w = watch(CollectiveFailurePolicy::Reassign);
    w.autonomous = false;
    k.register_collective(w).unwrap();
    k.step(5, 100).unwrap();
    assert_eq!(k.tick(), 5);

    let asked = Rc::new(RefCell::new(0));
    let seen = asked.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        if matches!(req, DecisionRequest::Assignment { .. }) {
            *seen.borrow_mut() += 1;
        }
        req.default_answer()
    });

    let seq_before = k.next_assignment_seq;
    for (id, dl) in [("assignment.10", 5), ("assignment.11", 3)] {
        let rec = AssignmentRecord {
            assignment_id: id.into(),
            issuer_id: "collective:watch".into(),
            recipient_id: "agent:guard_a".into(),
            activity_def_id: "inspect_gate".into(),
            scope: "patrol".into(),
            priority_class: 1,
            deadline_tick: Some(dl),
            compulsory: false,
            status: AssignmentStatus::Proposed,
            cause: "past deadline".into(),
        };
        let err = k.propose_assignment(rec).unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed, "deadline {dl} at tick 5 must be refused");
        assert!(!k.assignments.contains_key(id), "{id} must not be stored");
        assert_eq!(k.next_assignment_seq, seq_before, "failed proposal must not lift next_assignment_seq");
        assert!(
            k.filter_events(Some("collective:watch"), Some(event::ASSIGNMENT_REJECTED))
                .iter()
                .any(|e| e.correlation_id == id && e.reason_code == "DEADLINE"),
            "assignment.rejected with DEADLINE expected for {id}"
        );
    }
    assert!(k.assignments.is_empty());
    assert_eq!(*asked.borrow(), 0, "no decision point may be asked for an expired proposal");

    // A future deadline is accepted at proposal, but cannot be accepted once the clock reaches its deadline.
    let valid = AssignmentRecord {
        assignment_id: "assignment.12".into(),
        issuer_id: "collective:watch".into(),
        recipient_id: "agent:guard_a".into(),
        activity_def_id: "inspect_gate".into(),
        scope: "patrol".into(),
        priority_class: 1,
        deadline_tick: Some(6),
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "future deadline".into(),
    };
    k.propose_assignment(valid).unwrap();
    k.step(6, 100).unwrap();
    assert_eq!(k.assignments["assignment.12"].status, AssignmentStatus::Expired, "an overdue proposed assignment expires when the tick reaches its deadline");
    assert_eq!(
        k.respond_assignment("assignment.12", true, "LATE").unwrap_err().code,
        ErrorCode::InvalidTransition,
        "an expired assignment cannot be accepted"
    );
}
