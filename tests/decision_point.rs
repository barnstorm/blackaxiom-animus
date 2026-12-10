//! The decision point (AN-V033, AN-V034; addendum AN-A002, A6; NEXUS AUTH-005; AGENTS.md rule 3).
//!
//! The kernel's choices are messages: a host callback or any decision provider answers them; without one, the
//! reference mechanisms' order stands (the fixed-order default). The kernel steps with the answer either way.

use animus::beliefs::Observation;
use animus::decision::{DecisionAnswer, DecisionRequest};
use animus::kernel::{AnimusKernel, KernelConfig};
use nexus::{DecisionCollector, InterventionClass, InterventionDecision, NarrativeRequest};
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
        DecisionRequest::Narrative { .. } | DecisionRequest::Assignment { .. } | DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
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
            DecisionRequest::Narrative { .. } | DecisionRequest::Assignment { .. } | DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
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

// ------------------------------------------------------------------------- an exhausted planning budget (spec 18, 19)

/// A goal reached in two steps, so a plan has a step left after the first was committed.
fn two_step_kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("budget", 1));
    k.goals = vec![goal("goal:hunt", "quarry.caught")];
    let go = action("action:go", "quarry.at");
    let mut hunt = action("action:hunt", "quarry.caught");
    hunt.preconditions = GoapState::from([("quarry.at".into(), true.into())]);
    hunt.cost = 1;
    k.actions = vec![go, hunt];
    k.create_agent(AgentRecord::new("agent:a", "hunter")).unwrap();
    k.start().unwrap();
    k
}

/// Spec 18: "Planner budget exhausted | Defer or use a declared fallback goal."; spec 19: "Implement structured
/// events for ... plan rejection"; spec 10.2: "Return BUDGET_EXHAUSTED when the search reaches a limit." When the
/// search runs out of its budget the actor keeps the plan it had, no new plan and no intent, and one kernel event
/// names the goal and says why there is no plan.
#[test]
fn an_exhausted_planning_budget_is_recorded_and_the_actor_keeps_its_plan() {
    let mut k = two_step_kernel();
    k.step(1, 100).unwrap();
    assert_eq!(k.plans["agent:a"].steps, vec!["action:go", "action:hunt"]);
    let sent = k.take_dispatched();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].action_type, "action:go");
    k.apply_outcome(animus::ActionOutcome { executor_id: None, execution_epoch: None, intent_id: sent[0].intent_id.clone(), outcome_id: "outcome:go".into(), status: animus::IntentStatus::Committed, completion_tick: 1, effects: nexus::Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
    assert_eq!(k.plans["agent:a"].next_step, 1, "the hunt is still to do");

    // The actor learns it is not at the quarry: the hunt's precondition is a dependency of the plan, so the plan is
    // marked for validation (spec 10.3), and a search of one expansion cannot remake a two-step plan.
    let previous = k.plans["agent:a"].clone();
    k.cfg.max_planning_expansions = 1;
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "quarry".into(), predicate: "at".into(), value: false.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.step(2, 100).unwrap();
    assert!(!k.plans["agent:a"].valid, "marked for validation");
    assert_eq!(k.plans["agent:a"].steps, previous.steps, "the actor keeps its plan: nothing replaced it");
    assert_eq!((k.plans["agent:a"].next_step, k.plans["agent:a"].cost, k.plans["agent:a"].goal_id.as_str()), (previous.next_step, previous.cost, previous.goal_id.as_str()));
    assert!(k.take_dispatched().is_empty(), "and issues nothing on a budget that ran out");
    let rejected: Vec<(String, String)> = k.filter_events(Some("agent:a"), Some(event::PLAN_REJECTED)).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect();
    assert_eq!(rejected, vec![("goal:hunt".to_string(), "BUDGET_EXHAUSTED".to_string())], "the exhausted budget is recorded, in ANIMUS's own words");
    assert_eq!(k.filter_events(Some("agent:a"), Some(event::PLAN_GENERATED)).len(), 1, "no second plan was generated");

    // With its budget back, the next decision plans again and goes.
    k.cfg.max_planning_expansions = 100;
    k.step(3, 100).unwrap();
    assert_eq!(k.plans["agent:a"].steps, vec!["action:go", "action:hunt"], "planned again");
    assert!(k.plans["agent:a"].valid);
    assert_eq!(k.take_dispatched()[0].action_type, "action:go");
}

// ------------------------------------------------------------------------- narrative requests (NEXUS §14, AUTH-003, AUTH-004)

/// A narrative request that names an actor: a motivation request the narrative asks for.
fn deliver(actor: &str) -> NarrativeRequest {
    NarrativeRequest {
        request_id: "req:deliver".into(),
        class: InterventionClass::RequestMotivation,
        graph_id: "graph:1".into(),
        occurrence_id: "occ:1".into(),
        role_id: Some("role:courier".into()),
        actor_id: Some(actor.into()),
        action_type: "example:deliver".into(),
        parameters: nexus::Value::map([("note", "news".into())]),
        expiry_tick: None,
        correlation_id: "corr:1".into(),
    }
}

/// NEXUS §14 (AUTH-003, AUTH-004): a narrative request naming one of the kernel's actors is asked of the actor's
/// decision authority through the one point the host already holds (rule 3: no second answer shape), as a
/// `Narrative` request carrying the narrative's request as data. `Choose` accepts it and `Decline` refuses it
/// with `DECLINED`; the kernel logs the ask and its answer under the actor.
#[test]
fn a_narrative_request_naming_an_actor_is_put_to_the_point_and_its_answer_is_the_decision() {
    // Accepted: the point is asked once, with the request as data, and the kernel answers Accept.
    let mut k = kernel();
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        seen.borrow_mut().push(req.clone());
        match req {
            DecisionRequest::Narrative { .. } => DecisionAnswer::Choose(0),
            _ => DecisionAnswer::Choose(0),
        }
    });
    let before = k.tick();
    assert_eq!(DecisionCollector::narrative_request(&mut k, &deliver("agent:a")).unwrap(), InterventionDecision::Accept);
    {
        let log = log.borrow();
        assert_eq!(log.len(), 1, "the point is asked once, for the narrative request alone");
        let DecisionRequest::Narrative { agent_id, tick, request } = &log[0] else { unreachable!("a narrative request, not a goal or action choice") };
        assert_eq!(agent_id, "agent:a", "the actor as the kernel holds it");
        assert_eq!(*tick, before);
        assert_eq!(request.get("request_id").and_then(nexus::Value::as_str), Some("req:deliver"), "the narrative's request as it came");
        assert_eq!(request.get("class").and_then(nexus::Value::as_str), Some("request_motivation"));
        assert_eq!(request.get("action_type").and_then(nexus::Value::as_str), Some("example:deliver"));
        assert_eq!(request.get("parameters").and_then(|p| p.get("note")).and_then(nexus::Value::as_str), Some("news"));
        let v = log[0].to_value();
        assert_eq!(v.get("kind").and_then(nexus::Value::as_str), Some("narrative"));
        assert_eq!(v.get("agent_id").and_then(nexus::Value::as_str), Some("agent:a"));
        assert_eq!(v.get("request"), Some(request), "the request is carried as data, unchanged");
        assert_eq!(log[0].default_answer(), DecisionAnswer::Decline, "with nobody answering, the request is refused (rule 3)");
    }
    let logged = k.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST));
    assert_eq!(logged.iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str())).collect::<Vec<_>>(), vec![("req:deliver", "accepted")], "the ask and its answer are logged under the actor");

    // Declined: the kernel refuses with DECLINED, and logs the refusal.
    let mut k = kernel();
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::Narrative { .. } => DecisionAnswer::Decline,
        _ => DecisionAnswer::Choose(0),
    });
    assert_eq!(DecisionCollector::narrative_request(&mut k, &deliver("agent:a")).unwrap(), InterventionDecision::Refuse { reason: "DECLINED".into() });
    assert_eq!(k.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST))[0].reason_code, "declined");

    // The actor may be named as the world knows it: by its world entity.
    let mut k = kernel();
    k.agents.get_mut("agent:a").unwrap().world_entity = Some(nexus::RecordRef::new("world", "person", "a").unwrap());
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::Narrative { .. } => DecisionAnswer::Choose(0),
        _ => DecisionAnswer::Choose(0),
    });
    assert_eq!(DecisionCollector::narrative_request(&mut k, &deliver("person:a")).unwrap(), InterventionDecision::Accept);
    assert_eq!(k.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST))[0].reason_code, "accepted", "logged under the agent, not under the world's name for it");
}

/// Without a decision point nobody takes the request up (rule 3: the fixed default is refusal), and an actor the
/// kernel does not hold is refused without asking anyone. Each refusal is logged.
#[test]
fn a_narrative_request_is_refused_with_no_decision_point_or_for_an_actor_the_kernel_does_not_hold() {
    let mut k = kernel();
    assert_eq!(DecisionCollector::narrative_request(&mut k, &deliver("agent:a")).unwrap(), InterventionDecision::Refuse { reason: "NO_DECISION_HANDLER".into() });
    let logged = k.filter_events(Some("agent:a"), Some(event::NARRATIVE_REQUEST));
    assert_eq!(logged.iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str())).collect::<Vec<_>>(), vec![("req:deliver", "refused")]);

    let asked = Rc::new(RefCell::new(0));
    let count = asked.clone();
    let mut k = kernel();
    k.set_decision_point(move |_: &DecisionRequest| {
        *count.borrow_mut() += 1;
        DecisionAnswer::Choose(0)
    });
    assert_eq!(DecisionCollector::narrative_request(&mut k, &deliver("agent:nobody")).unwrap(), InterventionDecision::Refuse { reason: "UNKNOWN_ACTOR".into() });
    assert_eq!(*asked.borrow(), 0, "nobody is asked for an actor the kernel does not hold");
    let logged = k.filter_events(Some("agent:nobody"), Some(event::NARRATIVE_REQUEST));
    assert_eq!(logged.iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str())).collect::<Vec<_>>(), vec![("req:deliver", "refused")], "the refusal is logged under the name the narrative used");
}
