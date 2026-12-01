//! Action parameters are grounded from the agent's own beliefs (spec 10.1, 10.2), and the dispatched intent carries
//! the chosen binding as its parameters.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::split_grounded;
use nexus::Value;
use oracle::algorithms::GoapState;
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

#[test]
fn parameters_survive_the_package_format() {
    let a = calm_action();
    assert_eq!(AgentActionDef::from_value(&a.to_value()).unwrap(), a);
}
