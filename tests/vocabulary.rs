//! ANIMUS's part of the one shared vocabulary (NEXUS specification 15; authoring guidance section 6).
//!
//! The kernel's own names are a vocabulary.

use animus::content::AgentPackage;
use animus::{builtin_vocabulary, VOCABULARY_OWNER};
use nexus::{json, SymbolKind, Value, Vocabulary};

/// The specification's reference scenario (section 21) as a package, with a watch that takes orders.
const REFERENCE: &str = r#"{
  "format": "animus.agent_package", "format_version": 1,
  "package_id": "test:reference", "version": "0.1.0", "seed": 7,
  "need_rules": [{"need": "hunger", "rate_per_tick": 15, "threshold": 400}],
  "goals": [
    {"id": "acquire_food", "priority_class": 10, "urgency": 500, "preference": 100, "expected_benefit": 300,
     "estimated_cost": 50, "risk": 20, "desired_state": {"agent.has_food": true}, "min_commitment_ticks": 5,
     "need_trigger": {"need": "hunger", "min": 400}},
    {"id": "keep_watch", "priority_class": 20, "urgency": 300, "desired_state": {"agent.reported": true},
     "eligibility": {"agent.on_duty": true},
     "terms": [{"input": {"belief": "settlement.threat"}, "weight": 500}, {"input": {"preference": "caution"}, "weight": 200},
               {"input": {"need": "hunger"}, "weight": -100}]}
  ],
  "actions": [
    {"id": "travel_to_market", "preconditions": {"route:settlement>market.open": true}, "predicted_effects": {"agent.at_market": true},
     "cost": 2, "duration_ticks": 2, "required_capabilities": ["travel"]},
    {"id": "trade_at_market", "preconditions": {"agent.at_market": true, "market.has_food": true}, "predicted_effects": {"agent.has_food": true},
     "cost": 1, "duration_ticks": 1, "required_capabilities": ["trade"], "required_reservations": ["market.food"], "interruptible": false},
    {"id": "forage_in_forest", "preconditions": {"forest.has_food": true}, "predicted_effects": {"agent.has_food": true},
     "cost": 5, "duration_ticks": 3, "required_capabilities": ["gather"]},
    {"id": "patrol", "preconditions": {"{target}.ordered_to": true}, "predicted_effects": {"agent.reported": true},
     "cost": 1, "duration_ticks": 2, "required_capabilities": ["bear_arms"],
     "parameters": [{"name": "target", "believed": "ordered_to", "equals": true, "rank_by": "distance",
                     "also": {"offers": "patrol", "at": "$location"}}]}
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
    {"id": "agent:captain", "archetype": "guard", "location": "settlement", "capabilities": ["bear_arms"],
     "preferences": {"caution": 600},
     "beliefs": [{"subject": "agent", "predicate": "on_duty", "value": true},
                 {"subject": "gate", "predicate": "trouble", "value": true},
                 {"subject": "gate", "predicate": "size", "value": 3}]},
    {"id": "agent:guard1", "archetype": "guard", "location": "settlement", "capabilities": ["bear_arms"],
     "memberships": ["group:watch"],
     "beliefs": [{"subject": "agent", "predicate": "on_duty", "value": true},
                 {"subject": "gate", "predicate": "offers", "value": "patrol"},
                 {"subject": "gate", "predicate": "at", "value": "settlement"}]}
  ],
  "profiles": [{"id": "guard", "goals": ["keep_watch"], "actions": ["patrol"]}],
  "perception_rules": [
    {"id": "perception:route_closed", "event_type": "route.status_changed", "subject": {"event_subject": true},
     "predicate": {"value": "passable"}, "value": {"payload": "open"}, "evidence_fields": ["from", "to"]},
    {"id": "perception:anything_named", "event_type": "*", "subject": {"event_subject": true},
     "predicate": {"payload": "what"}, "value": {"payload": "how"}}
  ],
  "action_failure_cooldowns": {"trade_at_market": 8},
  "belief_decay": [
    {"id": "stock", "predicate": "has_food", "per_tick": 5, "forget_at": 100},
    {"id": "rest", "predicate": "*", "archetype": "guard", "per_tick": 1}
  ],
  "collectives": [
    {"id": "collective:watch", "group": "group:watch", "speaks_for": "agent:captain",
     "targets": {"believed": "trouble", "equals": true}, "score": [{"belief": "size", "weight": 2}],
     "per_target": 1, "max_active": 2, "assigns": "ordered_to", "capabilities": ["bear_arms"],
     "lease_ticks": 6, "interval": 1, "priority_class": 20}
  ]
}"#;

fn reference_value() -> Value {
    json::parse(REFERENCE).unwrap()
}

fn reference() -> AgentPackage {
    AgentPackage::from_value(&reference_value()).unwrap()
}

use SymbolKind::{Action, Event, Predicate};

// ------------------------------------------------------------------------------------------ the kernel's names

#[test]
fn the_kernels_own_names_are_a_vocabulary_that_round_trips() {
    let v = builtin_vocabulary();
    let version = env!("CARGO_PKG_VERSION");
    assert!(v.symbols().all(|s| s.owner == VOCABULARY_OWNER && s.version == version), "every built-in is animus:core at the crate version");
    assert_eq!(VOCABULARY_OWNER, "animus:core");
    assert!(v.unresolved_in_definitions().is_empty(), "{:?}", v.unresolved_in_definitions());

    // What the kernel writes to its event log, which another part reads through the provider contract.
    for event in [
        "activity.started",
        "activity.suspended",
        "activity.resumed",
        "routine.occurrence_created",
        "assignment.proposed",
        "assignment.accepted",
        "assignment.declined",
        "assignment.active",
        "assignment.suspended",
        "assignment.fulfilled",
        "assignment.failed",
        "assignment.revoked",
        "assignment.expired",
        "intent.timeout",
        "goal.selected",
        "plan.generated",
        "action.cooldown",
        "fidelity.changed",
        // What `al_poll` returns after an `agent.create`.
        "agent.created",
    ] {
        assert!(v.contains(Event, event), "event {event} is missing");
    }
    assert_eq!(v.of_kind(Event).count(), 19);
    let selected = v.get(Event, "goal.selected").unwrap();
    assert_eq!(selected.definition.get("correlation").and_then(Value::as_str), Some("goal"));
    let fields: Vec<&str> = selected.definition.get("fields").and_then(Value::as_list).unwrap().iter().filter_map(|f| f.get("name").and_then(Value::as_str)).collect();
    assert_eq!(fields, ["reason"]);

    // What `al_receive` accepts.
    let create = v.get(Action, "agent.create").unwrap();
    let parameters: Vec<&str> = create.definition.get("parameters").and_then(Value::as_list).unwrap().iter().filter_map(|p| p.get("name").and_then(Value::as_str)).collect();
    assert_eq!(parameters, ["agent_id", "archetype"]);
    assert_eq!(v.of_kind(Action).count(), 1);

    // The facts the kernel itself supplies or teaches: where the agent is, the reference sensor's `open`, and
    // the three an opportunity is described by.
    let predicates: Vec<&str> = v.of_kind(Predicate).map(|s| s.id.as_str()).collect();
    assert_eq!(predicates, ["at", "available", "location", "offers", "open"]);
    assert_eq!(v.get(Predicate, "open").unwrap().definition.get("sensor").and_then(|s| s.get("id")).and_then(Value::as_str), Some("perception:reference_open"));

    // The kernel defines no name of the other kinds, and none is invented for it.
    assert_eq!(v.len(), 19 + 1 + 5);

    // A symbol file is plain JSON: it survives being written and read back, unchanged.
    let file = v.to_file(VOCABULARY_OWNER, version);
    let text = json::encode(&file);
    let mut again = Vocabulary::new();
    again.add_file(&json::parse(&text).unwrap()).unwrap();
    assert_eq!(again.hash(), v.hash());
    assert_eq!(json::encode(&again.to_file(VOCABULARY_OWNER, version)), text);
    assert_eq!(again.local(VOCABULARY_OWNER).count(), v.len(), "ANIMUS owns every one of them");
}

#[test]
fn every_event_a_running_kernel_logs_is_in_the_vocabulary() {
    let v = builtin_vocabulary();
    let mut kernel = reference().instantiate().unwrap();
    kernel.schedule_event(2, 0, "wake", "agent:1");
    for tick in 1..=12 {
        kernel.step(tick, 100).unwrap();
        // Every intent is refused, so plans, cooldowns and the endings of assignments are all logged.
        for intent in kernel.take_dispatched() {
            kernel
                .apply_outcome(animus::ActionOutcome {
                    intent_id: intent.intent_id.clone(),
                    outcome_id: format!("outcome:{}", intent.intent_id),
                    status: animus::IntentStatus::Failed,
                    completion_tick: tick,
                    effects: Value::Null,
                    event_refs: vec![],
                    reason_code: "REFUSED".into(),
                })
                .unwrap();
        }
    }
    let logged: std::collections::BTreeSet<&str> = kernel.event_log.iter().map(|e| e.event_type.as_str()).collect();
    for expected in ["goal.selected", "plan.generated", "action.cooldown", "assignment.proposed", "assignment.active", "assignment.failed", "scheduled.wake"] {
        assert!(logged.contains(expected), "the run was meant to log {expected}: {logged:?}");
    }
    // `scheduled.<kind>` takes its second half from whoever scheduled the event, so it is not a fixed name.
    let unknown: Vec<&&str> = logged.iter().filter(|t| !t.starts_with("scheduled.") && !v.contains(Event, t)).collect();
    assert!(unknown.is_empty(), "logged but not in the vocabulary: {unknown:?}");
}
