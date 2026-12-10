//! Dispatched intents leave the kernel once, through `take_dispatched`, and an agent issues no other intent while
//! one has an unknown outcome (spec 11, 16). Covers the re-dispatch defect reported as tw 182.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
use nexus::Value;
use animus::GoapState;
use std::collections::BTreeSet;

fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("handoff", 3));
    let mut a = AgentRecord::new("agent:1", "worker");
    a.capabilities = BTreeSet::from(["work".into()]);
    k.create_agent(a).unwrap();
    k.goals.push(GoalDef {
        id: "goal:done".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("job.done".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
    eligibility: Default::default(),
    terms: vec![],
    });
    let step = |id: &str, pre: &str, post: &str| AgentActionDef {
        id: id.into(),
        preconditions: GoapState::from([(pre.to_string(), true.into())]),
        predicted_effects: GoapState::from([(post.to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::from(["work".into()]),
        required_reservations: vec![],
        parameters: vec![],
        interruptible: true,
    };
    k.actions = vec![step("action:prepare", "job.open", "job.ready"), step("action:finish", "job.ready", "job.done")];
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "job".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.start().unwrap();
    k
}

fn commit(k: &mut AnimusKernel, intent_id: &str) {
    k.apply_outcome(ActionOutcome { executor_id: None, execution_epoch: None,
        intent_id: intent_id.into(),
        outcome_id: format!("outcome:{intent_id}"),
        status: IntentStatus::Committed,
        completion_tick: k.tick(),
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "OK".into(),
    })
    .unwrap();
}

#[test]
fn one_outstanding_intent_per_agent_and_each_is_handed_over_once() {
    let mut k = kernel();
    k.step(1, 10).unwrap();
    let first = k.take_dispatched();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].action_type, "action:prepare");
    assert!(k.take_dispatched().is_empty(), "an intent is handed over once");
    // While its outcome is unknown, later ticks issue nothing (tw 182: previously a new intent every tick).
    k.step(4, 10).unwrap();
    assert!(k.take_dispatched().is_empty());
    assert_eq!(k.outstanding_intents().len(), 1);
    // Once the outcome is in, the plan moves on to its next step.
    commit(&mut k, &first[0].intent_id);
    k.step(5, 10).unwrap();
    let second = k.take_dispatched();
    assert_eq!(second.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), vec!["action:finish"]);
}

#[test]
fn an_overdue_intent_is_reconciled_not_resent() {
    let mut k = kernel();
    k.step(1, 10).unwrap();
    let first = k.take_dispatched();
    let deadline = first[0].deadline_tick.expect("intents carry a deadline");
    k.step(deadline + 1, 1000).unwrap();
    assert_eq!(k.intents[&first[0].intent_id].status, IntentStatus::Reconciling);
    assert!(k.take_dispatched().is_empty(), "no blind re-dispatch of an operation with an unknown result");
    assert!(k.event_log.iter().any(|e| e.event_type == "intent.timeout"));
}
