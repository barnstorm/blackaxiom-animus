//! Context-dependent goal evaluation (BA-CAR-001 AN-03; spec 9.2: "Compute utility from normalized inputs ... Use the
//! agent's beliefs for estimated benefit and risk ... Select the highest-priority eligible goal. Within a priority class,
//! select the highest utility ... Use hysteresis, minimum commitment duration, and failure cooldowns to prevent repeated
//! goal switching"). A goal's utility terms read the subject's permitted context (its beliefs, needs and preferences)
//! through the reference evaluator; a goal's definition is never rewritten to change what it is worth.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef, UtilityInput, UtilityTerm};
use animus::types::AgentRecord;
use animus::vocabulary::event;
use animus::GoapState;
use nexus::Value;
use std::collections::BTreeSet;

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
        min_commitment_ticks: 0,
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

/// Hunting is worth what the subject believes the quarry is worth, and more to an aggressive one; guarding is worth more
/// to a cautious one and when the subject believes raiders are near.
fn kernel(hysteresis: i64) -> AnimusKernel {
    let mut cfg = KernelConfig::new("context", 3);
    cfg.goal_hysteresis = hysteresis;
    let mut k = AnimusKernel::new(cfg);
    let mut hunt = goal("goal:hunt", "quarry.caught");
    hunt.terms = vec![
        UtilityTerm { input: UtilityInput::Belief("quarry.worth".into()), weight: 1000 },
        UtilityTerm { input: UtilityInput::Preference("aggression".into()), weight: 1000 },
    ];
    let mut guard = goal("goal:guard", "home.safe");
    guard.terms = vec![
        UtilityTerm { input: UtilityInput::Belief("raiders.near".into()), weight: 1000 },
        UtilityTerm { input: UtilityInput::Preference("caution".into()), weight: 1000 },
    ];
    k.goals = vec![hunt, guard];
    k.actions = vec![action("action:hunt", "quarry.caught"), action("action:guard", "home.safe")];
    k
}

fn tell(k: &mut AnimusKernel, who: &str, key: &str, value: i64, tick: i64) {
    let (subject, predicate) = key.rsplit_once('.').unwrap();
    k.push_observation(Observation { recipient: who.into(), subject: subject.into(), predicate: predicate.into(), value: value.into(), tick, source: "scout".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
}

fn utility_of(k: &AnimusKernel, who: &str, goal: &str) -> i64 {
    k.goal_choices[who].iter().find(|b| b.goal_id == goal).unwrap().utility
}

/// AN-03.T1: "A change to a permitted fact changes the utility of a goal without a change to its definition." The
/// subject learns that the quarry is worth more: the hunt's utility moves with it and the subject turns to hunting; the
/// goal definitions are the ones it started with.
#[test]
fn a_change_to_a_believed_fact_changes_a_goals_utility_and_the_choice() {
    let mut k = kernel(0);
    k.create_agent(AgentRecord::new("agent:a", "hunter")).unwrap();
    let definitions = k.goals.clone();
    k.start().unwrap();
    tell(&mut k, "agent:a", "quarry.worth", 50, 0);
    tell(&mut k, "agent:a", "raiders.near", 300, 0);
    k.step(1, 10).unwrap();
    assert_eq!(utility_of(&k, "agent:a", "goal:hunt"), 150);
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"));
    tell(&mut k, "agent:a", "quarry.worth", 900, 1);
    k.step(2, 10).unwrap();
    assert_eq!(utility_of(&k, "agent:a", "goal:hunt"), 1000, "the hunt is worth what the quarry now is");
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:hunt"));
    assert_eq!(k.goals, definitions, "no definition changed");
}

/// AN-03.T2: "Two subjects with different preferences can select different goals from equivalent facts." Two subjects
/// told the same two facts by the same source, one aggressive and one cautious, choose differently.
#[test]
fn equal_facts_and_different_preferences_give_different_goals() {
    let mut k = kernel(0);
    for (id, pref) in [("agent:bold", "aggression"), ("agent:wary", "caution")] {
        let mut a = AgentRecord::new(id, "villager");
        a.preferences.insert(pref.into(), 500);
        k.create_agent(a).unwrap();
    }
    k.start().unwrap();
    for id in ["agent:bold", "agent:wary"] {
        tell(&mut k, id, "quarry.worth", 200, 0);
        tell(&mut k, id, "raiders.near", 200, 0);
    }
    k.step(1, 10).unwrap();
    let held = |id: &str| k.beliefs[id].beliefs.values().map(|b| (b.subject.clone(), b.predicate.clone(), b.value.clone())).collect::<Vec<_>>();
    assert_eq!(held("agent:bold"), held("agent:wary"), "the facts each holds are the same");
    assert_eq!(k.agents["agent:bold"].current_goal.as_deref(), Some("goal:hunt"));
    assert_eq!(k.agents["agent:wary"].current_goal.as_deref(), Some("goal:guard"));
}

/// AN-03.T3: "Existing commitment, hysteresis and priority rules remain effective. The trace identifies the evaluated
/// terms and input references." With utility moved by what the subject believes: a rival goal better by less than the
/// hysteresis does not take over; one better by more does, but not while the current goal is inside its minimum
/// commitment; and a goal of a higher priority class wins whatever the context terms say. Each goal.selected event
/// carries the selected goal's utility, every term with its contribution, and the beliefs it read with their sources.
#[test]
fn commitment_hysteresis_and_priority_hold_and_the_trace_names_terms_and_inputs() {
    // Hysteresis 200.
    let mut k = kernel(200);
    k.create_agent(AgentRecord::new("agent:a", "hunter")).unwrap();
    k.start().unwrap();
    tell(&mut k, "agent:a", "raiders.near", 500, 0);
    tell(&mut k, "agent:a", "quarry.worth", 100, 0);
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"));
    tell(&mut k, "agent:a", "quarry.worth", 550, 1);
    k.step(2, 10).unwrap();
    assert_eq!((utility_of(&k, "agent:a", "goal:hunt"), utility_of(&k, "agent:a", "goal:guard")), (650, 600));
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"), "better by 50, inside the hysteresis of 200");
    tell(&mut k, "agent:a", "quarry.worth", 900, 2);
    k.step(3, 10).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:hunt"), "better by 400: it switches");

    // Minimum commitment: the current goal holds for its commitment however much better the rival becomes.
    let mut k = kernel(0);
    for g in k.goals.iter_mut() {
        g.min_commitment_ticks = 5;
    }
    k.create_agent(AgentRecord::new("agent:a", "hunter")).unwrap();
    k.start().unwrap();
    tell(&mut k, "agent:a", "raiders.near", 500, 0);
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"));
    tell(&mut k, "agent:a", "quarry.worth", 5000, 1);
    k.step(3, 10).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"), "committed for 5 ticks");
    k.step(6, 10).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:hunt"), "and free after them");

    // Priority: a goal of a higher class wins whatever the context terms make the other worth.
    let mut k = kernel(0);
    k.goals[1].priority_class = 5;
    k.create_agent(AgentRecord::new("agent:a", "hunter")).unwrap();
    k.start().unwrap();
    tell(&mut k, "agent:a", "quarry.worth", 9000, 0);
    k.step(1, 10).unwrap();
    assert!(utility_of(&k, "agent:a", "goal:hunt") > utility_of(&k, "agent:a", "goal:guard"));
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:guard"), "the higher class wins");

    // The trace: what the selection rested on.
    let mut k = kernel(0);
    let mut a = AgentRecord::new("agent:a", "hunter");
    a.preferences.insert("aggression".into(), 40);
    k.create_agent(a).unwrap();
    k.start().unwrap();
    tell(&mut k, "agent:a", "quarry.worth", 700, 0);
    k.step(1, 10).unwrap();
    let selected = k.filter_events(Some("agent:a"), Some(event::GOAL_SELECTED));
    assert_eq!(selected.len(), 1);
    let detail = &selected[0].detail;
    assert_eq!(detail.get("utility"), Some(&Value::Int(840)));
    let terms: Vec<(String, Value)> = detail.get("terms").and_then(Value::as_list).unwrap().iter().map(|t| (t.get("term").and_then(Value::as_str).unwrap().to_string(), t.get("contribution").cloned().unwrap())).collect();
    assert!(terms.contains(&("belief:quarry.worth".to_string(), Value::Int(700))), "{terms:?}");
    assert!(terms.contains(&("preference:aggression".to_string(), Value::Int(40))), "{terms:?}");
    let inputs = detail.get("inputs").and_then(Value::as_list).unwrap();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].get("belief").and_then(Value::as_str), Some("quarry.worth"));
    assert_eq!(inputs[0].get("sources"), Some(&Value::List(vec!["scout".into()])), "the input names where the belief came from");
}
