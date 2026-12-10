//! Action parameters are grounded from the agent's own beliefs (spec 10.1, 10.2), and the dispatched intent carries
//! the chosen binding as its parameters.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::split_grounded;
use animus::vocabulary::event;
use nexus::Value;
use animus::GoapState;
use std::collections::BTreeSet;

fn s(x: &str) -> Value {
    x.into()
}

fn believe(k: &mut AnimusKernel, subject: &str, predicate: &str, value: Value) {
    k.push_observation(Observation { recipient: "agent:1".into(), subject: subject.into(), predicate: predicate.into(), value, tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
}

fn calm_action() -> AgentActionDef {
    AgentActionDef {
        id: "action:calm".into(),
        preconditions: GoapState::from([("{target}.restless".into(), true.into())]),
        predicted_effects: GoapState::from([("{target}.restless".into(), false.into()), ("last_calmed".into(), s("{target}"))]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "restless".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    }
}

#[test]
fn the_planner_grounds_a_target_from_beliefs_and_the_intent_carries_it() {
    let mut k = AnimusKernel::new(KernelConfig::new("params", 9));
    k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
    k.goals.push(GoalDef {
        id: "goal:calm_b".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("place:b.restless".into(), false.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
    eligibility: Default::default(),
    terms: vec![],
    });
    k.actions = vec![calm_action()];
    believe(&mut k, "place:a", "restless", true.into());
    believe(&mut k, "place:b", "restless", true.into());
    believe(&mut k, "place:c", "restless", false.into());
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["action:calm?target=place:b"]);
    let sent = k.take_dispatched();
    assert_eq!(sent[0].action_type, "action:calm");
    assert_eq!(sent[0].parameters, Value::map([("target", s("place:b"))]));
}

#[test]
fn candidates_come_only_from_matching_beliefs_in_canonical_order() {
    let mut k = AnimusKernel::new(KernelConfig::new("params2", 9));
    k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
    believe(&mut k, "place:z", "restless", true.into());
    believe(&mut k, "place:a", "restless", true.into());
    believe(&mut k, "place:m", "restless", false.into());
    k.start().unwrap();
    k.step(1, 10).unwrap();
    let grounded = calm_action().ground(&k.beliefs["agent:1"]);
    let ids: Vec<&str> = grounded.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(ids, vec!["action:calm?target=place:a", "action:calm?target=place:z"]);
    assert_eq!(grounded[0].effects.get("last_calmed"), Some(&s("place:a")), "text values are substituted too");
    assert_eq!(split_grounded(ids[1]), ("action:calm".to_string(), Value::map([("target", s("place:z"))])));
    assert_eq!(split_grounded("action:plain"), ("action:plain".to_string(), Value::Map(Default::default())));
}

/// An action with one ranked parameter whose effects name the bound target: the states it reaches differ in
/// `last_calmed` alone, so a search that cannot reach its goal is soon done.
fn take_action() -> AgentActionDef {
    AgentActionDef {
        id: "action:take".into(),
        preconditions: GoapState::from([("{target}.restless".into(), true.into())]),
        predicted_effects: GoapState::from([("last_calmed".into(), s("{target}")), ("town.quiet".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "restless".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    }
}

fn goal_for(id: &str, fact: &str, value: Value) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([(fact.to_string(), value)]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: Default::default(),
        terms: vec![],
    }
}

/// Spec 10.2: "Support a bounded search with limits for node expansions, plan length, candidates per action, and
/// memory. Return BUDGET_EXHAUSTED when the search reaches a limit." A parameter with more matching beliefs than
/// the limit yields its first candidates in ranked order and no more, the plan is made from those, and a kernel
/// event names the action and says the limit was reached (spec 19).
#[test]
fn the_candidate_limit_is_reported_when_reached() {
    let mut k = AnimusKernel::new(KernelConfig::new("params3", 9));
    k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
    let mut take = take_action();
    take.parameters[0].rank_by = Some("unrest".into());
    k.actions = vec![take];
    // 65 matching beliefs for the one parameter. Their canonical order is the reverse of their rank, so which 64
    // are taken says which order was used.
    for i in 0..65 {
        let place = format!("place:p{i:02}");
        believe(&mut k, &place, "restless", true.into());
        believe(&mut k, &place, "unrest", i.into());
    }
    k.start().unwrap();
    // A goal only the 65th by rank can serve: the candidate is past the limit, so there is no plan ...
    k.goals = vec![goal_for("goal:p00", "last_calmed", s("place:p00"))];
    k.step(1, 10).unwrap();
    assert!(!k.plans.contains_key("agent:1"), "place:p00 was cut at the limit: {:?}", k.plans.get("agent:1"));
    assert!(k.intents.is_empty());
    // ... and the kernel says so: the event names the action and the limit it reached.
    let reported: Vec<(String, String)> = k.filter_events(Some("agent:1"), Some(event::PLAN_GROUNDED)).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect();
    assert_eq!(reported, vec![("action:take".to_string(), "BUDGET_EXHAUSTED".to_string())], "a limit reached is reported, not dropped in silence");
    // The 64th by rank is within the limit: it is planned for.
    k.goals = vec![goal_for("goal:p01", "last_calmed", s("place:p01"))];
    k.step(2, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["action:take?target=place:p01"]);
    let sent = k.take_dispatched();
    assert_eq!(sent[0].parameters.get("target"), Some(&s("place:p01")));
    // A goal any candidate can serve takes the first by rank, not the first by name.
    k.apply_outcome(animus::ActionOutcome { executor_id: None, execution_epoch: None, intent_id: sent[0].intent_id.clone(), outcome_id: "o:1".into(), status: animus::IntentStatus::Committed, completion_tick: 2, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
    k.goals = vec![goal_for("goal:any", "town.quiet", true.into())];
    k.step(3, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["action:take?target=place:p64"], "the highest unrest first");
    assert_eq!(animus::motivation::MAX_GROUNDINGS_PER_ACTION, 64);
}

#[test]
fn parameters_survive_the_package_format() {
    let a = calm_action();
    assert_eq!(AgentActionDef::from_value(&a.to_value()).unwrap(), a);
}
