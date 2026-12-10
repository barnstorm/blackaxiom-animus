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

#[test]
fn beliefs_fade_by_content_rule_and_a_forgotten_fact_invalidates_the_plan() {
    use animus::beliefs::BeliefDecayRule;
    let mut pkg = foraging();
    let rule = |id: &str, predicate: &str, archetype: Option<&str>, per_tick: i64, forget_at: i64| BeliefDecayRule {
        id: id.into(),
        predicate: predicate.into(),
        archetype: archetype.map(str::to_string),
        per_tick,
        forget_at,
    };
    // Everything fades slowly; what the market holds is forgotten fast; where the forest is never fades.
    pkg.belief_decay = vec![rule("slow", "*", None, 10, 0), rule("stock", "has_food", None, 300, 200), rule("route", "open", None, 0, 0)];
    pkg.agents.truncate(1);
    pkg.agents[0].beliefs.retain(|b| b.subject != "forest");
    assert!(pkg.validate().iter().all(|i| !i.error), "{:?}", pkg.validate());

    // The rule set is part of the package: it round-trips and changes the hash.
    let again = AgentPackage::from_value(&json::parse(&json::encode(&pkg.to_value())).unwrap()).unwrap();
    assert_eq!(again, pkg);
    assert_ne!(pkg.package_hash(), foraging().package_hash());

    let mut kernel = pkg.instantiate().unwrap();
    // Believed from tick 0, so one tick has passed.
    kernel.step(1, 100).unwrap();
    assert_eq!(kernel.beliefs["agent:1"].confidence("market", "has_food"), 700);
    kernel.step(2, 100).unwrap();
    assert_eq!(kernel.beliefs["agent:1"].confidence("market", "has_food"), 400);
    assert_eq!(kernel.plans["agent:1"].steps, vec!["travel_to_market", "trade_at_market"]);
    kernel.step(3, 100).unwrap();
    // 1000 -> 700 -> 400 -> 100, at or below the floor of 200: forgotten, never fabricated back.
    assert_eq!(kernel.beliefs["agent:1"].get("market", "has_food"), &Value::Unknown);
    // The route belief is exempt (per_tick 0 beats the wildcard), and the plan that needed the stock is void.
    assert_eq!(kernel.beliefs["agent:1"].confidence("route:settlement>market", "open"), 1000);
    assert!(kernel.plans.get("agent:1").map_or(true, |p| !p.valid || p.steps != vec!["travel_to_market", "trade_at_market"]));

    // Being told again restores it.
    kernel
        .push_observation(Observation {
            recipient: "agent:1".into(),
            subject: "market".into(),
            predicate: "has_food".into(),
            value: true.into(),
            tick: 3,
            source: "neighbour".into(),
            confidence: 600,
            expiry_tick: None,
            evidence: Value::Null,
        })
        .unwrap();
    kernel.step(4, 100).unwrap();
    assert_eq!(kernel.beliefs["agent:1"].confidence("market", "has_food"), 300);

    // An archetype's own rule beats the general one for the same predicate.
    let rules = vec![rule("stock", "has_food", None, 300, 200), rule("hoarder", "has_food", Some("villager"), 1, 0)];
    assert_eq!(BeliefDecayRule::select(&rules, "villager", "has_food").unwrap().id, "hoarder");
    assert_eq!(BeliefDecayRule::select(&rules, "guard", "has_food").unwrap().id, "stock");
    assert!(BeliefDecayRule::select(&rules, "guard", "open").is_none());

    // Bad rates are errors.
    let mut bad = foraging();
    bad.belief_decay = vec![rule("x", "*", None, -1, 0)];
    assert!(bad.validate().iter().any(|i| i.error && i.path == "belief_decay/x"));
}

#[test]
fn a_snapshot_restores_what_an_agent_can_do_and_whether_it_still_lives() {
    let mut kernel = foraging().instantiate().unwrap();
    kernel.agents.get_mut("agent:1").unwrap().preferences.insert("thrift".into(), 3);
    kernel.agents.get_mut("agent:1").unwrap().memberships.insert("guild".into());
    kernel.retire_agent("agent:2").unwrap();
    kernel.step(2, 100).unwrap();

    // A kernel that loaded the same content (a restore validates the content it was taken with), given the snapshot,
    // holds the same agents: capabilities, memberships, preferences, lifecycle.
    let mut other = foraging().instantiate().unwrap();
    other.restore_snapshot(&kernel.export_snapshot()).unwrap();
    assert_eq!(other.agents["agent:1"], kernel.agents["agent:1"]);
    assert_eq!(other.agents["agent:2"].lifecycle, animus::types::AgentLifecycle::Retired);
    assert_eq!(other.state_hash(), kernel.state_hash());
    // A retired id is still never reused after a load.
    assert!(other.create_agent(animus::types::AgentRecord::new("agent:2", "villager")).is_err());
}
