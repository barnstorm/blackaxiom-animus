//! The decision point (AN-V033, AN-V034; addendum AN-A002, A6; NEXUS AUTH-005; AGENTS.md rule 3).
//!
//! The kernel's choices are messages: a host callback or any decision provider answers them; without one, the
//! reference mechanisms' order stands (the fixed-order default). The kernel steps with the answer either way.

use animus::beliefs::Observation;
use animus::decision::{DecisionAnswer, DecisionRequest};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef, UtilityInput, UtilityTerm};
use animus::types::AgentRecord;
use animus::vocabulary::event;
use animus::GoapState;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

fn goal(id: &str, fact: &str) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([(fact.to_string(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }
}

fn action(id: &str, fact: &str) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([(fact.to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    }
}

fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("decision", 1));
    let mut hunt = goal("goal:hunt", "quarry.caught");
    hunt.terms = vec![UtilityTerm { input: UtilityInput::Preference("aggression".into()), weight: 1000 }];
    let mut guard = goal("goal:guard", "home.safe");
    guard.terms = vec![UtilityTerm { input: UtilityInput::Preference("caution".into()), weight: 1000 }];
    k.goals = vec![hunt, guard];
    k.actions = vec![action("action:hunt", "quarry.caught"), action("action:guard", "home.safe")];
    let mut a = AgentRecord::new("agent:a", "default");
    a.preferences.insert("aggression".into(), 800);
    a.preferences.insert("caution".into(), 200);
    k.create_agent(a).unwrap();
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "quarry".into(), predicate: "worth".into(), value: 400.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.start().unwrap();
    k
}

#[test]
fn an_v033_a_host_callback_answers_the_choice_and_the_kernel_steps_with_it() {
    // Without a decision point the reference order stands: the hunt has the higher utility for this agent.
    let mut k = kernel();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:hunt"));
    assert!(k.filter_events(None, Some(event::GOAL_SELECTED)).iter().any(|e| e.reason_code == "UTILITY"));
    assert!(k.intents.values().any(|i| i.action_type == "action:hunt"));

    // A host callback picks the other candidate: the kernel records the goal under the host's name and acts on it.
    let mut k = kernel();
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::SelectGoal { candidates, .. } => DecisionAnswer::Choose(candidates.len() - 1),
        DecisionRequest::NextAction { .. } => DecisionAnswer::Choose(0),
    });
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"));
    assert!(k.filter_events(None, Some(event::GOAL_SELECTED)).iter().any(|e| e.reason_code == "HOST"));
    assert!(k.intents.values().any(|i| i.action_type == "action:guard"), "the intent follows the host's choice");
    assert!(k.intents.values().all(|i| i.action_type != "action:hunt"));
}

#[test]
fn a_declined_action_sends_nothing_and_taking_the_point_away_restores_the_reference_behaviour() {
    let mut k = kernel();
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        seen.borrow_mut().push(req.clone());
        match req {
            DecisionRequest::SelectGoal { .. } => DecisionAnswer::Choose(0),
            DecisionRequest::NextAction { .. } => DecisionAnswer::Decline,
        }
    });
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:hunt"), "the goal was taken from the point");
    assert!(k.intents.is_empty(), "a declined action is not dispatched");
    let log = log.borrow();
    let select = log.iter().find(|r| matches!(r, DecisionRequest::SelectGoal { .. })).expect("the goal choice was put");
    let DecisionRequest::SelectGoal { candidates, current_goal, agent_id, .. } = select else { unreachable!() };
    assert_eq!(agent_id, "agent:a");
    assert_eq!(current_goal.as_deref(), None, "the request says what the agent pursues now");
    assert_eq!(candidates.iter().map(|c| c.goal_id.as_str()).collect::<Vec<_>>(), vec!["goal:hunt", "goal:guard"], "the reference order is the default order");
    assert!(candidates[0].utility > candidates[1].utility);
    let next = log.iter().find(|r| matches!(r, DecisionRequest::NextAction { .. })).expect("the action choice was put");
    let DecisionRequest::NextAction { goal_id, candidates, .. } = next else { unreachable!() };
    assert_eq!(goal_id, "goal:hunt");
    assert_eq!(candidates.first().map(|c| c.step.as_str()), Some("action:hunt"));
    drop(log);

    assert!(k.take_decision_point().is_some());
    k.step(2, 100).unwrap();
    assert!(k.intents.values().any(|i| i.action_type == "action:hunt"), "with no decision point the reference order stands");
}

#[test]
fn the_request_is_data_and_its_default_is_the_fixed_order() {
    let two = DecisionRequest::SelectGoal { agent_id: "agent:a".into(), tick: 3, current_goal: None, candidates: vec![
        animus::decision::GoalCandidate { goal_id: "goal:hunt".into(), utility: 900, eligible: true, terms: Vec::new(), beliefs: Vec::new(), memory: Vec::new() },
        animus::decision::GoalCandidate { goal_id: "goal:guard".into(), utility: 300, eligible: true, terms: Vec::new(), beliefs: Vec::new(), memory: Vec::new() },
    ], relationships: BTreeMap::new() };
    assert_eq!(two.default_answer(), DecisionAnswer::Choose(0));
    let none = DecisionRequest::NextAction { agent_id: "agent:a".into(), tick: 3, goal_id: "goal:hunt".into(), candidates: vec![], relationships: BTreeMap::new() };
    assert_eq!(none.default_answer(), DecisionAnswer::Decline);
    // A host reads the request as data, with no kernel types.
    let v = two.to_value();
    assert_eq!(v.get("kind").and_then(nexus::Value::as_str), Some("select_goal"));
    assert_eq!(v.get("candidates").and_then(nexus::Value::as_list).map(|l| l.len()), Some(2));
}
