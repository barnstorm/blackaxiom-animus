//! ANIMUS's part of the one shared vocabulary (NEXUS specification 15; authoring guidance section 6).
//!
//! The kernel's own names are a vocabulary. An agent package lists every shared name it uses, and can be
//! checked against a vocabulary when it is loaded. Without a vocabulary it loads as it always did.
//!
//! The reference graph world stands in the world slot, so its names are a vocabulary of their own.

use animus::content::AgentPackage;
use animus::world_provider::{Location, ReferenceGraphWorld, WorldProvider};
use animus::{builtin_vocabulary, reference_world_vocabulary, REFERENCE_WORLD_OWNER, TOPOLOGY_OWNER, VOCABULARY_OWNER};
use nexus::{json, ErrorCode, Reference, Symbol, SymbolKind, Value, Vocabulary};

/// The specification's reference scenario (section 21) as a package, with a watch that takes orders, so that
/// every section of the format that can name a shared symbol does.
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

use SymbolKind::{Action, Capability, Event, Predicate};

/// Every use of a shared name in the reference package, in the order the package lists its sections.
/// `open`, `offers` and `at` are the kernel's own names; the rest are the package's.
const USES: &[(SymbolKind, &str, &str)] = &[
    (Predicate, "has_food", "goals/acquire_food"),
    (Predicate, "reported", "goals/keep_watch"),
    (Predicate, "on_duty", "goals/keep_watch"),
    (Predicate, "threat", "goals/keep_watch"),
    (Action, "travel_to_market", "actions/travel_to_market"),
    (Predicate, "open", "actions/travel_to_market"),
    (Predicate, "at_market", "actions/travel_to_market"),
    (Capability, "travel", "actions/travel_to_market"),
    (Action, "trade_at_market", "actions/trade_at_market"),
    (Predicate, "at_market", "actions/trade_at_market"),
    (Predicate, "has_food", "actions/trade_at_market"),
    (Capability, "trade", "actions/trade_at_market"),
    (Action, "forage_in_forest", "actions/forage_in_forest"),
    (Predicate, "has_food", "actions/forage_in_forest"),
    (Capability, "gather", "actions/forage_in_forest"),
    (Action, "patrol", "actions/patrol"),
    (Predicate, "ordered_to", "actions/patrol"),
    (Predicate, "distance", "actions/patrol"),
    (Predicate, "at", "actions/patrol"),
    (Predicate, "offers", "actions/patrol"),
    (Predicate, "reported", "actions/patrol"),
    (Capability, "bear_arms", "actions/patrol"),
    (Predicate, "open", "inference_rules/market_shut_means_no_food"),
    (Predicate, "has_food", "inference_rules/market_shut_means_no_food"),
    (Capability, "gather", "agents/agent:1"),
    (Capability, "trade", "agents/agent:1"),
    (Capability, "travel", "agents/agent:1"),
    (Predicate, "open", "agents/agent:1"),
    (Predicate, "has_food", "agents/agent:1"),
    (Capability, "bear_arms", "agents/agent:captain"),
    (Predicate, "on_duty", "agents/agent:captain"),
    (Predicate, "trouble", "agents/agent:captain"),
    (Predicate, "size", "agents/agent:captain"),
    (Capability, "bear_arms", "agents/agent:guard1"),
    (Predicate, "on_duty", "agents/agent:guard1"),
    (Predicate, "offers", "agents/agent:guard1"),
    (Predicate, "at", "agents/agent:guard1"),
    (Action, "patrol", "profiles/guard"),
    (Event, "route.status_changed", "perception_rules/perception:route_closed"),
    (Predicate, "passable", "perception_rules/perception:route_closed"),
    (Action, "trade_at_market", "action_failure_cooldowns/trade_at_market"),
    (Predicate, "has_food", "belief_decay/stock"),
    (Predicate, "trouble", "collectives/collective:watch"),
    (Predicate, "size", "collectives/collective:watch"),
    (Predicate, "ordered_to", "collectives/collective:watch"),
    (Capability, "bear_arms", "collectives/collective:watch"),
];

/// The names the reference package brings with it: what a project would declare for it.
const OWN: &[(SymbolKind, &str)] = &[
    (Predicate, "has_food"),
    (Predicate, "reported"),
    (Predicate, "on_duty"),
    (Predicate, "threat"),
    (Predicate, "at_market"),
    (Predicate, "ordered_to"),
    (Predicate, "distance"),
    (Predicate, "passable"),
    (Predicate, "trouble"),
    (Predicate, "size"),
    (Action, "travel_to_market"),
    (Action, "trade_at_market"),
    (Action, "forage_in_forest"),
    (Action, "patrol"),
    (Event, "route.status_changed"),
    (Capability, "travel"),
    (Capability, "trade"),
    (Capability, "gather"),
    (Capability, "bear_arms"),
];

fn uses() -> Vec<Reference> {
    USES.iter().map(|(kind, id, at)| Reference::new(*kind, id, at)).collect()
}

/// The built-ins, plus the package's own names except `without`.
fn project_vocabulary(without: Option<(SymbolKind, &str)>) -> Vocabulary {
    let mut v = builtin_vocabulary();
    for (kind, id) in OWN.iter().filter(|own| Some(**own) != without) {
        v.define(Symbol::new(*kind, id, "test:reference", "0.1.0", Value::map([])).unwrap()).unwrap();
    }
    v
}

fn unresolved(e: &nexus::NexusError) -> Vec<(String, String, String)> {
    let text = |r: &Value, key: &str| r.get(key).and_then(Value::as_str).unwrap().to_string();
    e.details.get("unresolved").and_then(Value::as_list).unwrap().iter().map(|r| (text(r, "kind"), text(r, "id"), text(r, "at"))).collect()
}

fn triples(refs: &[Reference]) -> Vec<(String, String, String)> {
    refs.iter().map(|r| (r.kind.as_str().to_string(), r.id.clone(), r.at.clone())).collect()
}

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
        // ... and when the subject's goal selection was refused before it began: a decision profile that two rules
        // match alike, or a provider nobody registered, or one that failed (addendum A6.1, A6.4). The correlation id
        // is the decision profile (empty when none resolved).
        "goal.rejected",
        "plan.generated",
        // ... and when an action's candidate set was cut at the limit the plan was made from (spec 10.2: the
        // correlation id is the action, the reason code names the limit).
        "plan.grounded",
        // ... and when the search made no plan (its budget spent, the goal out of reach of the actor's actions, or
        // the planner unable to run): the correlation id is the goal, the reason code the verdict (spec 18, 19).
        "plan.rejected",
        "action.cooldown",
        "fidelity.changed",
        // What the kernel writes when the world's committed event moves an actor's relationship summary, and
        // when it moves an actor's memberships or capabilities (a projection of the world's).
        "relationship.summarized",
        "membership.projected",
        "capability.projected",
        // ... and when it rewrites an actor's belief from the world's committed record.
        "belief.projected",
        // ... and when it rewrites an actor's goal from the world's committed record, when the world names a
        // goal it has no definition for, and when it puts an actor's goal to the world and the world answers.
        "goal.projected",
        "goal.unknown",
        "goal.put",
        // ... and when a narrative request naming an actor was put to the actor's decision point, and how it was answered.
        "narrative.request",
        // ... and when a gap in a provider's event stream was resynchronized from its replacement snapshot (spec 19:
        // provider synchronization; the correlation id is the cursor it moved from and to).
        "provider.resynchronized",
        "assignment.rejected",
        "collective.escalated",
        "reservation.conflict",
        "reservation.expired",
        "reservation.renewed",
        "temporal.changed",
        "outcome.rejected",
        "transaction.discarded",
        "proposal.proposed",
        "proposal.countered",
        "proposal.accepted",
        "proposal.rejected",
        "proposal.expired",
        "proposal.committed",
        // A waiting intent a resynchronization cancelled, and a read refused at the limit on carried events (AN-08).
        "intent.cancelled",
        "observation.backlog",
        "observation.stale",
        // A recorded provider call dropped at the bound (AN-05.T3).
        "decision.record_dropped",
        "decision.deferred",
        // A goal kept against another because it may not be interrupted, and an action under way left to run to its
        // outcome through urgent work (spec 9.2).
        "goal.held",
        "interruption.deferred",
        // What `al_poll` returns after an `agent.create`.
        "agent.created",
        "agent.retired",
    ] {
        assert!(v.contains(Event, event), "event {event} is missing");
    }
    assert_eq!(v.of_kind(Event).count(), 54);
    let selected = v.get(Event, "goal.selected").unwrap();
    assert_eq!(selected.definition.get("correlation").and_then(Value::as_str), Some("goal"));
    let fields: Vec<&str> = selected.definition.get("fields").and_then(Value::as_list).unwrap().iter().filter_map(|f| f.get("name").and_then(Value::as_str)).collect();
    // A decision's events also carry, when the subject resolved to a decision profile, the provider that answered and the work it spent (addendum A6.1, A12).
    assert_eq!(fields, ["reason", "provider", "work"]);
    let timed_out = v.get(Event, "intent.timeout").unwrap();
    assert_eq!(timed_out.definition.get("fields").and_then(Value::as_list).unwrap().len(), 1, "no other event carries them");

    // What `al_receive` accepts.
    let create = v.get(Action, "agent.create").unwrap();
    let parameters: Vec<&str> = create.definition.get("parameters").and_then(Value::as_list).unwrap().iter().filter_map(|p| p.get("name").and_then(Value::as_str)).collect();
    assert_eq!(parameters, ["agent_id", "archetype", "observer_policies", "needs"]);
    let retire = v.get(Action, "agent.retire").unwrap();
    assert_eq!(retire.definition.get("parameters").and_then(Value::as_list).unwrap(),
        [Value::map([("name", "agent_id".into()), ("type", "string".into())])]);
    // ... and the four messages of a negotiation, each an actor's intent the kernel carries out itself (AN-07).
    let actions: Vec<&str> = v.of_kind(Action).map(|s| s.id.as_str()).collect();
    assert_eq!(actions, ["agent.create", "agent.retire", "proposal.accept", "proposal.counter", "proposal.propose", "proposal.reject"]);
    let propose: Vec<&str> = v.get(Action, "proposal.propose").unwrap().definition.get("parameters").and_then(Value::as_list).unwrap().iter().filter_map(|p| p.get("name").and_then(Value::as_str)).collect();
    assert_eq!(propose, ["counterparty", "terms", "expires_tick", "reservations", "capabilities", "commit_action", "max_revisions"]);

    // The facts the kernel itself supplies or teaches: where the agent is, the reference sensor's `open`, and
    // the three an opportunity and the five a place are described by, the route to a place, and what a
    // collective's leader is told of an assignment handed up to it.
    let predicates: Vec<&str> = v.of_kind(Predicate).map(|s| s.id.as_str()).collect();
    assert_eq!(predicates, ["access", "assignment_escalated", "at", "available", "capacity", "hazard", "location", "offers", "open", "proposal_offer", "route", "within"]);
    assert_eq!(v.get(Predicate, "assignment_escalated").unwrap().definition.get("report").and_then(Value::as_str), Some("assignment"));
    assert_eq!(v.get(Predicate, "open").unwrap().definition.get("sensor").and_then(|s| s.get("id")).and_then(Value::as_str), Some("perception:reference_open"));
    // A place's hazard is taught by the reference world's sensor and by the kernel's own location query: one name, one definition saying both.
    let hazard = &v.get(Predicate, "hazard").unwrap().definition;
    assert_eq!(hazard.get("sensor").and_then(|s| s.get("id")).and_then(Value::as_str), Some("perception:place_hazards"));
    assert_eq!((hazard.get("query").and_then(Value::as_str), hazard.get("field").and_then(Value::as_str)), (Some("location"), Some("hazards")));
    assert_eq!(v.get(Predicate, "route").unwrap().definition.get("query").and_then(Value::as_str), Some("route"));

    // The kernel defines no name of the other kinds, and none is invented for it.
    assert_eq!(v.len(), 54 + 6 + 12);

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

// --------------------------------------------------------------------------------------- what a package uses

#[test]
fn a_package_lists_every_shared_name_it_uses_and_where() {
    assert_eq!(triples(&reference().references()), triples(&uses()));
}

#[test]
fn names_private_to_the_kernel_and_single_entities_are_not_references() {
    let refs = reference().references();
    // Needs, goals, rules, profiles, agents, places, groups, archetypes and preferences are not shared symbols.
    for private in ["hunger", "acquire_food", "keep_watch", "market_shut_means_no_food", "guard", "villager", "agent:1", "agent:captain", "settlement", "market", "gate", "group:watch", "caution", "stock", "collective:watch", "perception:route_closed"] {
        assert!(!refs.iter().any(|r| r.id == private), "{private} was reported as a shared name");
    }
    // A rule for every event type, or every predicate, names none.
    assert!(!refs.iter().any(|r| r.id == "*"));
    // A fact key is split at its last dot, as the kernel splits it: the subject is never part of the name.
    assert!(refs.iter().all(|r| !r.id.contains('{') && !r.id.contains("route:")));
}

#[test]
fn the_built_ins_and_the_packages_own_names_resolve_every_reference() {
    let v = project_vocabulary(None);
    let pkg = reference();
    assert_eq!(v.check(&pkg.references()), Vec::<Reference>::new());
    pkg.check_vocabulary(&v).unwrap();
    // The three kernel names the package uses come from the kernel, not from the project.
    for builtin in ["open", "offers", "at"] {
        assert_eq!(v.resolve(Predicate, builtin).unwrap().owner, VOCABULARY_OWNER);
    }
    // The built-ins alone do not cover a package's own names.
    assert_eq!(builtin_vocabulary().check(&pkg.references()).len(), USES.iter().filter(|(_, id, _)| !["open", "offers", "at"].contains(id)).count());
}

#[test]
fn a_missing_declaration_is_reported_at_each_place_it_is_used() {
    let pkg = reference();
    // One of each kind a package can name, spelled out.
    let cases: [((SymbolKind, &str), &[&str]); 4] = [
        ((Predicate, "ordered_to"), &["actions/patrol", "collectives/collective:watch"]),
        ((Action, "trade_at_market"), &["actions/trade_at_market", "action_failure_cooldowns/trade_at_market"]),
        ((Event, "route.status_changed"), &["perception_rules/perception:route_closed"]),
        ((Capability, "bear_arms"), &["actions/patrol", "agents/agent:captain", "agents/agent:guard1", "collectives/collective:watch"]),
    ];
    for ((kind, id), places) in cases {
        let missing = project_vocabulary(Some((kind, id))).check(&pkg.references());
        let expected: Vec<Reference> = places.iter().map(|at| Reference::new(kind, id, at)).collect();
        assert_eq!(missing, expected, "without {} {id}", kind.as_str());
    }
    // And every declaration in turn: exactly its uses, nothing else, and never none.
    for (kind, id) in OWN {
        let missing = project_vocabulary(Some((*kind, id))).check(&pkg.references());
        let expected: Vec<Reference> = uses().into_iter().filter(|r| r.kind == *kind && r.id == *id).collect();
        assert!(!expected.is_empty(), "{} {id} is declared and never used", kind.as_str());
        assert_eq!(missing, expected, "without {} {id}", kind.as_str());
    }
    // The right name under the wrong kind does not resolve.
    let mut wrong = project_vocabulary(Some((Action, "patrol")));
    wrong.define(Symbol::new(Predicate, "patrol", "test:reference", "0.1.0", Value::map([])).unwrap()).unwrap();
    assert_eq!(triples(&wrong.check(&pkg.references())), triples(&[Reference::new(Action, "patrol", "actions/patrol"), Reference::new(Action, "patrol", "profiles/guard")]));
}

#[test]
fn every_place_a_package_can_name_a_symbol_is_collected() {
    // Each edit puts a name nobody declared in one place of the format; exactly that use must be reported.
    let v = project_vocabulary(None);
    let fact = |key: &str| -> (nexus::Text, Value) { (key.into(), true.into()) };
    type Edit = Box<dyn Fn(&mut AgentPackage)>;
    let cases: Vec<(&str, SymbolKind, &str, Edit)> = vec![
        ("goals/acquire_food", Predicate, "x_desired", Box::new(move |p| { p.goals[0].desired_state.extend([fact("agent.x_desired")]); })),
        ("goals/acquire_food", Predicate, "x_eligible", Box::new(move |p| { p.goals[0].eligibility.extend([fact("market.x_eligible")]); })),
        ("goals/acquire_food", Predicate, "x_term", Box::new(|p| p.goals[0].terms.push(animus::UtilityTerm { input: animus::UtilityInput::Belief("market.x_term".into()), weight: 1 }))),
        ("actions/x_action", Action, "x_action", Box::new(|p| p.actions[0].id = "x_action".into())),
        ("actions/travel_to_market", Predicate, "x_pre", Box::new(move |p| { p.actions[0].preconditions.extend([fact("{target}.x_pre")]); })),
        ("actions/travel_to_market", Predicate, "x_effect", Box::new(move |p| { p.actions[0].predicted_effects.extend([fact("agent.x_effect")]); })),
        ("actions/travel_to_market", Capability, "x_capability", Box::new(|p| { p.actions[0].required_capabilities.insert("x_capability".into()); })),
        ("actions/patrol", Predicate, "x_believed", Box::new(|p| p.actions[3].parameters[0].believed = "x_believed".into())),
        ("actions/patrol", Predicate, "x_rank", Box::new(|p| p.actions[3].parameters[0].rank_by = Some("x_rank".into()))),
        ("actions/patrol", Predicate, "x_also", Box::new(|p| p.actions[3].parameters[0].also.push(("x_also".into(), true.into())))),
        ("inference_rules/market_shut_means_no_food", Predicate, "x_premise", Box::new(|p| p.inference_rules[0].premises.push(("market".into(), "x_premise".into(), true.into())))),
        ("inference_rules/market_shut_means_no_food", Predicate, "x_output", Box::new(|p| p.inference_rules[0].output_predicate = "x_output".into())),
        ("agents/agent:1", Capability, "x_held", Box::new(|p| { p.agents[0].capabilities.insert("x_held".into()); })),
        ("agents/agent:1", Predicate, "x_initial", Box::new(|p| p.agents[0].beliefs[0].predicate = "x_initial".into())),
        ("profiles/guard", Action, "x_profiled", Box::new(|p| p.profiles[0].actions.push("x_profiled".into()))),
        ("perception_rules/perception:route_closed", Event, "x.happened", Box::new(|p| p.perception_rules[0].event_type = "x.happened".into())),
        ("perception_rules/perception:route_closed", Predicate, "x_learned", Box::new(|p| p.perception_rules[0].predicate = animus::PerceptionSource::Literal("x_learned".into()))),
        ("action_failure_cooldowns/x_cooled", Action, "x_cooled", Box::new(|p| { p.action_failure_cooldowns.insert("x_cooled".into(), 3); })),
        ("belief_decay/stock", Predicate, "x_fading", Box::new(|p| p.belief_decay[0].predicate = "x_fading".into())),
        ("collectives/collective:watch", Predicate, "x_target", Box::new(|p| p.collectives[0].target_believed = "x_target".into())),
        ("collectives/collective:watch", Predicate, "x_score", Box::new(|p| p.collectives[0].score.push(("x_score".into(), 1)))),
        ("collectives/collective:watch", Predicate, "x_assigns", Box::new(|p| p.collectives[0].assigns = "x_assigns".into())),
        ("collectives/collective:watch", Capability, "x_needed", Box::new(|p| { p.collectives[0].required_capabilities.insert("x_needed".into()); })),
    ];
    for (at, kind, id, edit) in cases {
        let mut pkg = reference();
        edit(&mut pkg);
        assert_eq!(v.check(&pkg.references()), vec![Reference::new(kind, id, at)], "{} {id} at {at}", kind.as_str());
    }
}

// ------------------------------------------------------------------------------------------- the check at load

#[test]
fn loading_against_a_vocabulary_refuses_a_package_that_names_something_unknown() {
    let v = project_vocabulary(Some((Capability, "bear_arms")));
    let expected: Vec<(String, String, String)> = ["actions/patrol", "agents/agent:captain", "agents/agent:guard1", "collectives/collective:watch"]
        .iter()
        .map(|at| ("capability".to_string(), "bear_arms".to_string(), at.to_string()))
        .collect();

    // Reading the exported form.
    let e = AgentPackage::from_value_with_vocabulary(&reference_value(), &v).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownReference);
    assert_eq!(unresolved(&e), expected);
    assert_eq!(e.details.get("package_id").and_then(Value::as_str), Some("test:reference"));
    assert!(e.message.contains("capability bear_arms at actions/patrol"), "{}", e.message);

    // A package already in hand, and a kernel started from one.
    let pkg = reference();
    let e = pkg.check_vocabulary(&v).unwrap_err();
    assert_eq!((e.code, unresolved(&e)), (ErrorCode::UnknownReference, expected.clone()));
    let e = pkg.instantiate_with_vocabulary(&v).err().expect("the kernel is not started");
    assert_eq!((e.code, unresolved(&e)), (ErrorCode::UnknownReference, expected));

    // Every unresolved reference is listed, not only the first: the built-ins alone leave all the package's own.
    let e = pkg.check_vocabulary(&builtin_vocabulary()).unwrap_err();
    let own: Vec<(String, String, String)> = triples(&uses()).into_iter().filter(|(_, id, _)| !["open", "offers", "at"].contains(&id.as_str())).collect();
    assert_eq!(unresolved(&e), own);

    // With everything declared it loads, and runs as the same package loaded without a vocabulary does.
    let full = project_vocabulary(None);
    assert_eq!(AgentPackage::from_value_with_vocabulary(&reference_value(), &full).unwrap(), pkg);
    let mut checked = pkg.instantiate_with_vocabulary(&full).unwrap();
    let mut plain = pkg.instantiate().unwrap();
    checked.step(6, 100).unwrap();
    plain.step(6, 100).unwrap();
    assert_eq!(checked.state_hash(), plain.state_hash());

    // A file that is not a package is still refused for that, before any name is looked up.
    assert_eq!(AgentPackage::from_value_with_vocabulary(&Value::map([("format", "something.else".into())]), &full).unwrap_err().code, ErrorCode::InvalidSchema);
}

#[test]
fn a_package_loads_and_runs_with_no_vocabulary_at_all() {
    // The kernel has to run alone (AN-A001): nothing about loading asks for a vocabulary.
    let pkg = reference();
    assert!(pkg.validate().iter().all(|i| !i.error), "{:?}", pkg.validate());
    let mut kernel = pkg.instantiate().unwrap();
    kernel.step(3, 100).unwrap();
    assert_eq!(kernel.agents["agent:1"].current_goal.as_deref(), Some("acquire_food"));
    assert_eq!(kernel.plans["agent:1"].steps, vec!["travel_to_market", "trade_at_market"]);
    // The collective sent a guard to the gate on the captain's belief, and the order arrived as a belief.
    assert_eq!(kernel.beliefs["agent:guard1"].get("gate", "ordered_to"), &Value::Bool(true));
    // A name no vocabulary holds does not stop it either.
    let mut odd = reference();
    odd.actions[0].required_capabilities.insert("never_declared".into());
    assert!(odd.instantiate().is_ok());
}

// --------------------------------------------------------------------------------- the reference graph world

fn names(list: Option<&Value>) -> Vec<String> {
    list.and_then(Value::as_list).unwrap().iter().map(|f| f.get("name").and_then(Value::as_str).unwrap().to_string()).collect()
}

#[test]
fn the_reference_world_declares_exactly_the_commands_it_accepts_and_the_events_it_emits() {
    let v = reference_world_vocabulary();
    assert_eq!(REFERENCE_WORLD_OWNER, "animus:reference_world");
    assert_eq!(TOPOLOGY_OWNER, "edict:topology");
    assert!(v.symbols().all(|s| s.version == env!("CARGO_PKG_VERSION")));
    assert!(
        v.symbols().filter(|s| s.kind != Capability).all(|s| s.owner == REFERENCE_WORLD_OWNER),
        "the reference world's commands and events are its own"
    );
    let actions: Vec<&str> = v.of_kind(Action).map(|s| s.id.as_str()).collect();
    assert_eq!(actions, ["consume_stock", "produce_stock", "release", "reserve", "travel"]);
    let events: Vec<&str> = v.of_kind(Event).map(|s| s.id.as_str()).collect();
    assert_eq!(events, ["agent.travelled", "location.changed", "resource.consumed", "resource.produced", "resource.released", "resource.reserved", "route.status_changed"]);
    // The kinds of topology it may serve are capability names (spec 6.4). The names are the world's, owned
    // edict:topology (D6 follow-up, ruled 2026-12-04): the reference world republishes them and owns none of them.
    let capabilities: Vec<&str> = v.of_kind(Capability).map(|s| s.id.as_str()).collect();
    assert_eq!(capabilities, ["topology.conditions", "topology.connectivity", "topology.locations", "topology.opportunities", "topology.proximity", "topology.route"]);
    assert!(v.of_kind(Capability).all(|s| s.owner == TOPOLOGY_OWNER), "the topology names are the world's");
    assert_eq!(v.len(), 5 + 7 + 6, "it defines commands, events and the topology names, nothing else");
    assert_eq!(names(v.get(Action, "reserve").unwrap().definition.get("parameters")), ["reservation_id", "location", "resource", "amount", "owner"]);

    // It is a world's vocabulary, separate from the kernel's: the two share no name, so a project that fills the
    // world slot with something else leaves this one out and loses nothing of the kernel's.
    let mut both = builtin_vocabulary();
    both.add_file(&json::parse(&json::encode(&v.to_file(REFERENCE_WORLD_OWNER, env!("CARGO_PKG_VERSION")))).unwrap()).unwrap();
    assert_eq!(both.len(), builtin_vocabulary().len() + v.len());
    assert_eq!(both.imported(VOCABULARY_OWNER).count(), v.len());

    // Drive the world through everything it does. Each declared command is accepted, each event it emits is
    // declared with exactly the payload fields it carries, and each declared event is emitted.
    let mut w = ReferenceGraphWorld::new("world");
    w.add_route("settlement", "market", 2, true);
    w.set_stock("market", "food", 10);
    let s = |x: &str| Value::from(x);
    let commands: Vec<(&str, Value)> = vec![
        ("reserve", Value::map([("reservation_id", s("r1")), ("location", s("market")), ("resource", s("food")), ("amount", 4.into()), ("owner", s("agent:1"))])),
        ("consume_stock", Value::map([("reservation_id", s("r1"))])),
        ("reserve", Value::map([("reservation_id", s("r2")), ("location", s("market")), ("resource", s("food")), ("amount", 1.into()), ("owner", s("agent:1"))])),
        ("release", Value::map([("reservation_id", s("r2"))])),
        ("consume_stock", Value::map([("location", s("market")), ("resource", s("food")), ("amount", 2.into())])),
        ("produce_stock", Value::map([("location", s("market")), ("resource", s("food")), ("amount", 3.into())])),
        ("travel", Value::map([("agent_id", s("agent:1")), ("from", s("settlement")), ("to", s("market"))])),
    ];
    let mut used = std::collections::BTreeSet::new();
    for (i, (command, params)) in commands.iter().enumerate() {
        let declared = names(v.get(Action, command).unwrap_or_else(|| panic!("{command} is not declared")).definition.get("parameters"));
        for key in params.as_map().unwrap().keys() {
            assert!(declared.iter().any(|d| d == key), "{command} was sent {key}, which it does not declare");
        }
        assert_eq!(w.submit(&format!("c{i}"), command, params).unwrap().status, nexus::Status::Completed, "{command}");
        used.insert(*command);
    }
    assert_eq!(used.len(), v.of_kind(Action).count(), "every declared command was sent");
    assert_eq!(w.submit("cx", "teleport", &Value::map([])).unwrap().status, nexus::Status::Rejected, "an undeclared command is refused");
    assert!(!v.contains(Action, "teleport"));
    w.set_route_open("settlement", "market", false, None);
    // A fully described place, so the event carries every field it declares.
    let mut market = Location::new("market");
    market.within = Some("valley".into());
    market.affordances = vec!["trade".into()];
    market.capacity = Some(4);
    market.access = vec!["agent:1".into()];
    market.hazards = vec!["flood".into()];
    w.set_location(market, None);

    let mut emitted = std::collections::BTreeSet::new();
    for e in w.poll_events(0, 100).unwrap() {
        let symbol = v.get(Event, &e.event_type).unwrap_or_else(|| panic!("{} is emitted and not declared", e.event_type));
        let carried: Vec<String> = e.payload.as_map().unwrap().keys().map(|k| k.to_string()).collect();
        let mut declared = names(symbol.definition.get("fields"));
        declared.sort();
        assert_eq!(carried, declared, "the payload of {}", e.event_type);
        emitted.insert(e.event_type);
    }
    assert_eq!(emitted.len(), v.of_kind(Event).count(), "every declared event was emitted: {emitted:?}");
}

#[test]
fn a_package_run_against_the_reference_world_takes_its_event_names_from_it() {
    // The package's perception rule matches the world's `route.status_changed`. With the reference world in the
    // world slot, that name is the world's to declare, not the package's.
    let mut v = project_vocabulary(Some((Event, "route.status_changed")));
    assert_eq!(v.check(&reference().references()), vec![Reference::new(Event, "route.status_changed", "perception_rules/perception:route_closed")]);
    v.add_file(&reference_world_vocabulary().to_file(REFERENCE_WORLD_OWNER, env!("CARGO_PKG_VERSION"))).unwrap();
    reference().check_vocabulary(&v).unwrap();
    assert_eq!(v.resolve(Event, "route.status_changed").unwrap().owner, REFERENCE_WORLD_OWNER);

    // And the rule does fire on the event the world emits under that name: the names agree at run time too.
    let mut world = ReferenceGraphWorld::new("world");
    world.add_route("settlement", "market", 2, true);
    world.set_route_open("settlement", "market", false, None);
    let event = world.poll_events(0, 10).unwrap().pop().unwrap();
    assert!(v.contains(Event, &event.event_type));
    let seen = reference().perception_rules[0].observe(&event.event_type, &event.subject_ids[0], &event.payload, &["agent:1".to_string()], 1, "world");
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].subject.as_str(), seen[0].predicate.as_str(), &seen[0].value), ("route:settlement>market", "passable", &Value::Bool(false)));
}
