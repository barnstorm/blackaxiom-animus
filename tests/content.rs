//! Agent content as data: a package loads into a kernel with no host code and behaves like hand-built content.

use animus::beliefs::Observation;
use animus::content::{AgentPackage, PACKAGE_FORMAT};
use nexus::{json, Value};

const FORAGING: &str = r#"{
  "format": "animus.agent_package", "format_version": 1,
  "package_id": "test:foraging", "version": "0.1.0", "seed": 7,
  "need_rules": [{"need": "hunger", "rate_per_tick": 15, "threshold": 400}],
  "goals": [{"id": "acquire_food", "priority_class": 10, "urgency": 500, "preference": 100, "expected_benefit": 300,
             "estimated_cost": 50, "risk": 20, "desired_state": {"agent.has_food": true}, "min_commitment_ticks": 5,
             "need_trigger": {"need": "hunger", "min": 400}}],
  "actions": [
    {"id": "travel_to_market", "preconditions": {"route:settlement>market.open": true}, "predicted_effects": {"agent.at_market": true},
     "cost": 2, "duration_ticks": 2, "required_capabilities": ["travel"]},
    {"id": "trade_at_market", "preconditions": {"agent.at_market": true, "market.has_food": true}, "predicted_effects": {"agent.has_food": true},
     "cost": 1, "duration_ticks": 1, "required_capabilities": ["trade"], "required_reservations": ["market.food"], "interruptible": false},
    {"id": "forage_in_forest", "preconditions": {"forest.has_food": true}, "predicted_effects": {"agent.has_food": true},
     "cost": 5, "duration_ticks": 3, "required_capabilities": ["gather"]}
  ],
  "inference_rules": [
    {"id": "market_shut_means_no_food", "premises": [{"subject": "market", "predicate": "open", "value": false}],
     "output": {"subject": "market", "predicate": "has_food", "value": false}, "confidence_factor": 900}
  ],
  "agents": [
    {"id": "agent:1", "archetype": "villager", "location": "settlement", "needs": {"hunger": 380}, "capabilities": ["travel", "trade", "gather"],
     "beliefs": [{"subject": "route:settlement>market", "predicate": "open", "value": true},
                 {"subject": "market", "predicate": "has_food", "value": true},
                 {"subject": "forest", "predicate": "has_food", "value": true}]},
    {"id": "agent:2", "archetype": "villager", "location": "settlement", "needs": {"hunger": 380}, "capabilities": ["travel", "trade", "gather"],
     "beliefs": [{"subject": "route:settlement>market", "predicate": "open", "value": true},
                 {"subject": "market", "predicate": "has_food", "value": true},
                 {"subject": "forest", "predicate": "has_food", "value": true}]}
  ]
}"#;

fn foraging() -> AgentPackage {
    AgentPackage::from_value(&json::parse(FORAGING).unwrap()).unwrap()
}

#[test]
fn package_round_trips_and_rejects_tampering() {
    let pkg = foraging();
    let v = pkg.to_value();
    assert_eq!(v.get("format"), Some(&Value::from(PACKAGE_FORMAT)));
    let again = AgentPackage::from_value(&json::parse(&json::encode(&v)).unwrap()).unwrap();
    assert_eq!(again, pkg);
    assert_eq!(again.package_hash(), pkg.package_hash());

    let mut m = v.as_map().cloned().unwrap();
    m.insert("seed".into(), 8.into());
    assert!(AgentPackage::from_value(&Value::Map(m)).unwrap_err().message.contains("hash mismatch"));
    assert!(AgentPackage::from_value(&Value::map([("format", "something.else".into())])).is_err());
}

#[test]
fn loaded_content_plans_from_beliefs_like_hand_built_content() {
    let pkg = foraging();
    assert!(pkg.validate().is_empty(), "{:?}", pkg.validate());
    let mut kernel = pkg.instantiate().unwrap();
    // Hunger starts at 380 and rises 15 a tick: the goal becomes eligible at tick 2, and the cheaper market plan wins.
    kernel.step(1, 100).unwrap();
    assert!(kernel.plans.is_empty());
    kernel.step(2, 100).unwrap();
    assert_eq!(kernel.agents["agent:1"].current_goal.as_deref(), Some("acquire_food"));
    assert_eq!(kernel.plans["agent:1"].steps, vec!["travel_to_market", "trade_at_market"]);

    // Only agent:1 learns the route closed. It replans; agent:2 keeps the plan its beliefs still support.
    kernel
        .push_observation(Observation {
            recipient: "agent:1".into(),
            subject: "route:settlement>market".into(),
            predicate: "open".into(),
            value: false.into(),
            tick: 2,
            source: "scout".into(),
            confidence: 1000,
            expiry_tick: None, evidence: nexus::Value::Null
        })
        .unwrap();
    kernel.step(3, 100).unwrap();
    assert_eq!(kernel.plans["agent:1"].steps, vec!["forage_in_forest"]);
    assert_eq!(kernel.plans["agent:2"].steps, vec!["travel_to_market", "trade_at_market"]);

    // The same package always produces the same kernel state.
    let mut a = pkg.instantiate().unwrap();
    let mut b = foraging().instantiate().unwrap();
    a.step(5, 100).unwrap();
    b.step(5, 100).unwrap();
    assert_eq!(a.state_hash(), b.state_hash());
}

fn issues(edit: impl Fn(&mut AgentPackage)) -> Vec<(bool, String)> {
    let mut pkg = foraging();
    edit(&mut pkg);
    pkg.validate().into_iter().map(|i| (i.error, i.path)).collect()
}

#[test]
fn validation_names_the_definition_and_separates_errors_from_dead_content() {
    // A goal triggered by a need nobody has can never become eligible: an error, and the kernel refuses the package.
    let found = issues(|p| p.goals[0].need_trigger = Some(("thirst".into(), 400)));
    assert_eq!(found, vec![(true, "goals/acquire_food/need_trigger".to_string())]);
    let mut broken = foraging();
    broken.goals[0].need_trigger = Some(("thirst".into(), 400));
    assert!(broken.instantiate().is_err());

    // A negative cost breaks cheapest-plan search.
    assert!(issues(|p| p.actions[0].cost = -1).contains(&(true, "actions/travel_to_market".to_string())));

    // Content that loads but cannot take effect is a warning, at the part that causes it.
    assert_eq!(issues(|p| p.goals[0].desired_state = [("agent.is_rich".to_string(), Value::Bool(true))].into()), vec![(false, "goals/acquire_food/desired_state".to_string())]);
    assert_eq!(issues(|p| { p.actions[2].required_capabilities.insert("climb".into()); }), vec![(false, "actions/forage_in_forest/required_capabilities".to_string())]);
    assert_eq!(issues(|p| { p.actions[2].preconditions.insert("forest.is_safe".into(), true.into()); }), vec![(false, "actions/forage_in_forest/preconditions".to_string())]);

    // Two definitions with one identifier.
    assert!(issues(|p| { let dup = p.actions[0].clone(); p.actions.push(dup); }).contains(&(true, "actions/travel_to_market".to_string())));
}
