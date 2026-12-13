//! AN-R02.T3 / A9: decision budget and overdue work through the host's normal step path.
use animus::decision::{DecisionAnswer, DecisionRequest};
use animus::{AgentRecord, AnimusKernel};
use nexus::{json, Value};
use std::{cell::RefCell, rc::Rc};

type Calls = Rc<RefCell<Vec<(i64, String)>>>;

fn kernel() -> (AnimusKernel, Calls) {
    let package = animus::content::AgentPackage::from_value(&json::parse(r#"{
        "format":"animus.agent_package","format_version":1,"package_id":"test:scheduler","version":"1",
        "goals":[{"id":"test:goal","urgency":10,"desired_state":{"agent.ready":true}}]
    }"#).unwrap()).unwrap();
    let mut k = package.instantiate().unwrap();
    for id in ["c", "b", "a"] {
        k.create_agent(AgentRecord::new(id, "test")).unwrap();
    }
    let calls = Rc::new(RefCell::new(Vec::new()));
    let observed = calls.clone();
    k.set_decision_point(move |request: &DecisionRequest| {
        if let DecisionRequest::SelectGoal { agent_id, tick, .. } = request {
            observed.borrow_mut().push((*tick, agent_id.clone()));
        }
        DecisionAnswer::Decline
    });
    (k, calls)
}

#[test]
fn bounded_work_shows_progress_for_every_agent_and_no_starvation() {
    let (mut live, calls) = kernel();
    assert_eq!(live.step(1, 1).unwrap(), 1);
    assert_eq!(&*calls.borrow(), &[(1, "a".into())], "one unit may evaluate only one due agent");
    for id in ["b", "c"] {
        let events = live.filter_events(Some(id), Some("decision.deferred"));
        assert_eq!(events.len(), 1, "{id} was due, ran out of budget, and must be reported");
        assert_eq!(events[0].reason_code, "BUDGET_EXHAUSTED");
        assert_eq!(events[0].detail.get("due_tick"), Some(&Value::Int(0)));
    }
    let first = live.inspect();
    assert_eq!(first.decision_work_spent, 1);
    assert_eq!(first.oldest_due_decision_tick, Some(0));
    assert_eq!(first.missed_decision_windows, 2);
    assert!(first.decision_starvation_risk);

    let (mut restored, restored_calls) = kernel();
    restored.restore_snapshot(&live.export_snapshot()).unwrap();
    for tick in 2..=7 {
        for k in [&mut live, &mut restored] {
            k.step(tick, 1).unwrap();
        }
        assert_eq!(live.export_snapshot(), restored.export_snapshot());
    }
    let expected: Vec<_> = (1..=7).zip(["a", "b", "c", "a", "b", "c", "a"].map(str::to_string)).collect();
    assert_eq!(&*calls.borrow(), &expected);
    assert_eq!(&*restored_calls.borrow(), &expected[1..]);
    live.step(8, 3).unwrap();
    let recovered = live.inspect();
    assert_eq!(recovered.decision_work_spent, 3);
    assert_eq!(recovered.missed_decision_windows, 0);
    assert_eq!(recovered.oldest_due_decision_tick, None);
    assert!(!recovered.decision_starvation_risk);
}

#[test]
fn a_multitick_step_cannot_spend_the_decision_budget_again_on_each_tick() {
    let (mut k, calls) = kernel();
    assert_eq!(k.step(2, 2).unwrap(), 2, "maintenance and logical time still progress");
    assert_eq!(&*calls.borrow(), &[(1, "a".into()), (1, "b".into())]);
    let inspect = k.inspect();
    assert_eq!(inspect.decision_work_spent, 2);
    assert_eq!(inspect.oldest_due_decision_tick, Some(0));
    assert_eq!(inspect.missed_decision_windows, 3);
    k.step(3, 1).unwrap();
    assert_eq!(calls.borrow().last(), Some(&(3, "c".into())), "oldest missed work gets the first unit of the new budget");
}
