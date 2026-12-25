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
    assert!(AgentPackage::from_value(&Value::Map(m.into())).unwrap_err().message.contains("hash mismatch"));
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
    assert!(a.cfg.catch_up, "a kernel made from a package perceives each tick all its world did");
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
    assert_eq!(issues(|p| p.goals[0].desired_state = [("agent.is_rich".into(), Value::Bool(true))].into()), vec![(false, "goals/acquire_food/desired_state".to_string())]);
    assert_eq!(issues(|p| { p.actions[2].required_capabilities.insert("climb".into()); }), vec![(false, "actions/forage_in_forest/required_capabilities".to_string())]);
    assert_eq!(issues(|p| { p.actions[2].preconditions.insert("forest.is_safe".into(), true.into()); }), vec![(false, "actions/forage_in_forest/preconditions".to_string())]);

    // Two definitions with one identifier.
    assert!(issues(|p| { let dup = p.actions[0].clone(); p.actions.push(dup); }).contains(&(true, "actions/travel_to_market".to_string())));
}

/// A goal is pursued only while its eligibility holds (spec 9.2), and eligibility is read from the agent's beliefs:
/// an unknown belief does not satisfy it. A condition that nothing can make true and no agent starts out believing
/// leaves the goal ineligible for good, and the agent idle with nothing said. It is warned at the goal's
/// eligibility, as an action's precondition is; whatever can supply the belief silences it.
#[test]
fn a_goal_that_waits_on_a_belief_nothing_supplies_is_warned_at_its_eligibility() {
    use animus::content::{perception_from_value, InitialBelief};
    use animus::InferenceRule;
    let waits = |p: &mut AgentPackage| {
        p.goals[0].eligibility.insert("agent.is_awake".into(), true.into());
    };
    let at = vec![(false, "goals/acquire_food/eligibility".to_string())];
    assert_eq!(issues(waits), at);
    let mut pkg = foraging();
    waits(&mut pkg);
    let said = pkg.validate();
    assert_eq!(said[0].message, "nothing makes agent.is_awake = true and no agent starts out believing it; the goal is pursued only after an agent is told so");
    // Dead content, not a fault: the package still starts, and a host may tell the agent so.
    assert!(pkg.instantiate().is_ok());

    // An agent that starts out believing it: a fact about the agent itself is held of the subject `agent`.
    let believes = |value: bool| move |p: &mut AgentPackage| {
        waits(p);
        p.agents[0].beliefs.push(InitialBelief { subject: "agent".into(), predicate: "is_awake".into(), value: value.into(), confidence: 1000 });
    };
    assert_eq!(issues(believes(true)), vec![]);
    assert_eq!(issues(believes(false)), at, "believing otherwise is not believing it");

    // A sensor that teaches it of the agent itself (the literal subject `agent`), with that value or one taken from
    // the event; a sensor that teaches another value, or teaches it of something else, does not supply it.
    let senses = |subject: &'static str, value: &'static str| move |p: &mut AgentPackage| {
        waits(p);
        let rule = format!(r#"{{"id": "perception:woken", "event_type": "test:woken", "subject": {subject}, "predicate": {{"value": "is_awake"}}, "value": {value}, "recipients": {{"payload": "who"}}}}"#);
        p.perception_rules.push(perception_from_value(&json::parse(&rule).unwrap()).unwrap());
    };
    assert_eq!(issues(senses(r#"{"value": "agent"}"#, r#"{"value": true}"#)), vec![]);
    assert_eq!(issues(senses(r#"{"value": "agent"}"#, r#"{"payload": "awake"}"#)), vec![]);
    assert_eq!(issues(senses(r#"{"value": "agent"}"#, r#"{"value": false}"#)), at);
    assert_eq!(issues(senses(r#"{"value": "agent"}"#, r#"{"value": "true"}"#)), at, "the text is not the truth value");
    assert_eq!(issues(senses(r#"{"value": "forest"}"#, r#"{"value": true}"#)), at);

    // An action that predicts it, or a rule that infers it.
    assert_eq!(issues(|p| { waits(p); p.actions[2].predicted_effects.insert("agent.is_awake".into(), true.into()); }), vec![]);
    let infers = |p: &mut AgentPackage| {
        waits(p);
        p.inference_rules.push(InferenceRule::from_value(&json::parse(r#"{"id": "fed_means_awake", "premises": [{"subject": "agent", "predicate": "has_food", "value": true}],
            "output": {"subject": "agent", "predicate": "is_awake", "value": true}, "confidence_factor": 900}"#).unwrap()).unwrap());
    };
    assert_eq!(issues(infers), vec![]);

    // The conditions the reference content already meets say nothing: where the agent is is supplied by the kernel.
    assert_eq!(issues(|p| { p.goals[0].eligibility.insert("agent.location".into(), "settlement".into()); }), vec![]);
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
        interval_ticks: 1,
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
    assert_eq!(kernel.beliefs["agent:1"].get("market", "has_food"), Value::Unknown);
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

/// tw 407 (ANIMUS §10.1 action executors and retry_policy; ARC-007): action definitions carry `executors`
/// allow-lists and bounded `retry_policy` through JSON content, refuse dispatch under unauthorized executors,
/// support multiple permitted executors, enforce backoff + max_retries exhaustion, and persist retry state.
#[test]
fn action_executors_and_retry_policy_round_trip_and_govern_dispatch() {
    use animus::motivation::RetryPolicy;
    use animus::types::{ActionIntent, ActionOutcome, FidelityProfile, IntentStatus};
    use animus::vocabulary::event;

    let mut pkg = foraging();
    // Single-action, single-agent variant so every dispatch exercises forage_in_forest cleanly.
    pkg.agents.retain(|a| a.id == "agent:1");
    pkg.agents[0].needs.insert("hunger".into(), 400);
    pkg.actions.retain(|a| a.id == "forage_in_forest");
    pkg.action_executors.insert("forage_in_forest".into(), vec!["executor:abstract".into(), "executor:embodied".into()]);
    pkg.action_retry_policies.insert("forage_in_forest".into(), RetryPolicy { max_retries: 2, backoff_ticks: 2 });
    assert!(pkg.validate().iter().all(|i| !i.error), "{:?}", pkg.validate());

    // Round-trips directly on actions[] in JSON package representation.
    let encoded = pkg.to_value();
    let forage_json = encoded
        .get("actions")
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .find(|a| a.get("id").and_then(Value::as_str) == Some("forage_in_forest"))
        .unwrap();
    assert!(forage_json.get("executors").is_some(), "executors serialized on action definition");
    assert!(forage_json.get("retry_policy").is_some(), "retry_policy serialized on action definition");
    let decoded = AgentPackage::from_value(&encoded).unwrap();
    assert_eq!(decoded.action_executors, pkg.action_executors);
    assert_eq!(decoded.action_retry_policies, pkg.action_retry_policies);

    let mut k = decoded.instantiate().unwrap();
    // agent:1 starts on executor:default, which is NOT in forage_in_forest's executors allow-list.
    k.step(1, 100).unwrap();
    assert!(k.take_dispatched().is_empty(), "unlisted executor:default must not dispatch forage_in_forest");
    assert!(
        k.filter_events(Some("agent:1"), Some(event::PLAN_REJECTED)).iter().any(|e| e.reason_code == "UNSUPPORTED_EXECUTOR"),
        "disallowed executor must record UNSUPPORTED_EXECUTOR"
    );
    // Manual submit_intent with disallowed executor is also refused with NotAuthorised.
    let bad_intent = ActionIntent {
        intent_id: "intent:bad-exec".into(),
        agent_id: "agent:1".into(),
        action_type: "forage_in_forest".into(),
        parameters: Value::Map(std::collections::BTreeMap::new().into()),
        requested_tick: 1,
        deadline_tick: None,
        expected_revisions: std::collections::BTreeMap::new(),
        idempotency_key: "k/bad-exec".into(),
        execution_epoch: 1,
        status: IntentStatus::Proposed,
        executor_id: "executor:default".into(),
        progress: 0,
        reservations: vec![],
    };
    assert_eq!(k.submit_intent(bad_intent).unwrap_err().code, nexus::ErrorCode::NotAuthorised);

    // Grant first allowed executor (executor:abstract): dispatch succeeds!
    k.fidelity.grant_lease("agent:1", "executor:abstract");
    k.step(2, 100).unwrap();
    let d1 = k.take_dispatched();
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].executor_id, "executor:abstract");
    // Failure #1 -> backoff of 2 ticks (cooling until tick 4), retry count = 1.
    k.apply_outcome(ActionOutcome {
        intent_id: d1[0].intent_id.clone(),
        outcome_id: "o1".into(),
        status: IntentStatus::Failed,
        completion_tick: 2,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "FAIL1".into(),
    })
    .unwrap();
    k.step(3, 100).unwrap();
    assert!(k.take_dispatched().is_empty(), "still in retry backoff at tick 3");

    // Grant second allowed executor (ARC-007: multiple executors per action type): dispatch succeeds at tick 4!
    let a1 = k.agents.get_mut("agent:1").unwrap();
    k.fidelity.transition(a1, FidelityProfile::Embodied, "executor:embodied", 3, 0, None, vec![], true).unwrap();
    k.step(4, 100).unwrap();
    let d2 = k.take_dispatched();
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].executor_id, "executor:embodied");
    // Failure #2 reaches max_retries (2): exhausted and survives snapshot save/restore!
    k.apply_outcome(ActionOutcome {
        intent_id: d2[0].intent_id.clone(),
        outcome_id: "o2".into(),
        status: IntentStatus::Failed,
        completion_tick: 4,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "FAIL2".into(),
    })
    .unwrap();
    assert!(
        k.filter_events(Some("agent:1"), Some(event::ACTION_COOLDOWN)).iter().any(|e| e.reason_code == "RETRY_EXHAUSTED"),
        "exhausting max_retries must record RETRY_EXHAUSTED"
    );
    let snap = k.export_snapshot();
    let mut restored = decoded.instantiate().unwrap();
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.state_hash(), k.state_hash());
    for tick in 5..=12 {
        restored.step(tick, 100).unwrap();
        assert!(restored.take_dispatched().is_empty(), "exhausted action must not retry past max_retries at tick {tick}");
    }
}
