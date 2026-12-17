//! Activities and routines as content (addendum A4.1, A4.4): an activity definition and a routine are authored in
//! the actor package, loaded with the rest, checked against the package's own definitions and the shared
//! vocabulary, and a kernel built from the package carries them: the definitions gate which activities an actor may
//! start, a routine registers for every actor it names so its occurrences start on time, and a committed outcome of
//! an activity's intent counts toward its progress.

use animus::agency::{ActivityInstance, ActivityStatus};
use animus::content::{ActivityDefinition, AgentPackage, AgentSpec, InitialBelief, RoutineSpec};
use animus::kernel::AnimusKernel;
use animus::types::{AgentRecord, IntentStatus};
use animus::vocabulary::builtin_vocabulary;
use nexus::{ErrorCode, Symbol, SymbolKind, Value, Vocabulary};
use std::collections::{BTreeMap, BTreeSet};

fn agent(id: &str, archetype: &str, capabilities: &[&str]) -> AgentSpec {
    AgentSpec {
        id: id.into(),
        archetype: archetype.into(),
        location: None,
        needs: BTreeMap::new(),
        capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        memberships: BTreeSet::new(),
        preferences: BTreeMap::new(),
        beliefs: Vec::<InitialBelief>::new(),
    }
}

fn patrol() -> ActivityDefinition {
    ActivityDefinition {
        id: "activity:patrol".into(),
        version: 1,
        subject_archetypes: vec!["archetype:guard".into()],
        required_capabilities: vec!["watch".into()],
        goals: vec!["goal:safe_wall".into()],
        progress_units: 3,
        conflict_scope: "duty".into(),
        interruptible: true,
    }
}

fn package() -> AgentPackage {
    let mut p = AgentPackage::new("test:acts", "1.0.0", 7);
    // The goal the activity serves, so the package validates as a whole.
    p.goals = vec![animus::motivation::GoalDef { id: "goal:safe_wall".into(), priority_class: 0, urgency: 0, preference: 0, obligation: 0, expected_benefit: 0, estimated_cost: 0, risk: 0,
        desired_state: animus::GoapState::new(), min_commitment_ticks: 1, interruptible: true, need_trigger: None, eligibility: animus::GoapState::new(), terms: vec![] }];
    p.agents = vec![agent("agent:a", "archetype:guard", &["watch"]), agent("agent:b", "archetype:guard", &["watch"]), agent("agent:c", "archetype:clerk", &[])];
    let _ = InitialBelief { subject: String::new(), predicate: String::new(), value: Value::Null, confidence: 0 };
    p.activities = vec![patrol()];
    p.routines = vec![
        RoutineSpec { id: "routine:rounds".into(), archetype: Some("archetype:guard".into()), actor: None, activity: "activity:patrol".into(), interval_ticks: 2, first_tick: Some(2), required_units: None, max_overlap: None, conflict_scope: None },
        RoutineSpec { id: "routine:clerk_walks".into(), archetype: None, actor: Some("agent:c".into()), activity: "activity:patrol".into(), interval_ticks: 5, first_tick: Some(3), required_units: Some(1), max_overlap: Some(2), conflict_scope: Some("errand".into()) },
    ];
    p
}

#[test]
fn an_activity_definition_and_a_routine_are_content_and_round_trip() {
    let p = package();
    let v = p.to_value();
    assert_eq!(v.get("activities").and_then(Value::as_list).map(|l| l.len()), Some(1));
    assert_eq!(v.get("routines").and_then(Value::as_list).map(|l| l.len()), Some(2));
    let again = AgentPackage::from_value(&v).unwrap();
    assert_eq!(again.activities, p.activities);
    assert_eq!(again.routines, p.routines);
    // A package without them is written as it was (no empty sections), so its hash is unchanged.
    let bare = AgentPackage::new("test:bare", "1.0.0", 7).to_value();
    assert!(bare.get("activities").is_none() && bare.get("routines").is_none());
    // The definitions are part of the package's identity.
    let bare = AgentPackage::new("test:acts", "1.0.0", 7);
    assert_ne!(bare.package_hash(), package().package_hash());
}

#[test]
fn a_routine_registers_for_every_actor_it_names_and_its_occurrences_carry_the_definition() {
    let mut k = package().instantiate().unwrap();
    // One routine per actor the content names: two guards by archetype, the clerk by name.
    assert_eq!(k.routines.len(), 3, "{:?}", k.routines.keys().collect::<Vec<_>>());
    for (rid, r) in &k.routines {
        assert!(rid.starts_with(&format!("{}:", if r.subject_id == "agent:c" { "routine:clerk_walks" } else { "routine:rounds" })), "{rid}");
        assert_eq!(r.activity_def_id, "activity:patrol");
        assert_eq!(r.goal_refs, vec!["goal:safe_wall".to_string()], "the routine cites the definition's goals");
    }
    assert_eq!(k.routines.values().find(|r| r.subject_id == "agent:c").unwrap().required_units, 1, "the routine's own units");
    assert_eq!(k.routines.values().find(|r| r.subject_id == "agent:c").unwrap().conflict_scope, "errand");
    assert!(k.activities.is_empty(), "nothing due before the first tick");
    k.step(2, 100).unwrap();
    let due: Vec<&ActivityInstance> = k.activities.values().filter(|a| a.definition_id == "activity:patrol").collect();
    assert_eq!(due.len(), 2, "the guards' first round at tick 2");
    for a in &due {
        assert_eq!((a.required_units, a.conflict_scope.as_str(), a.goal_refs.clone(), a.interruptible), (3, "duty", vec!["goal:safe_wall".to_string()], true), "from the definition");
        assert_eq!(a.status, ActivityStatus::Active);
    }
    k.step(3, 100).unwrap();
    let clerks: Vec<&ActivityInstance> = k.activities.values().filter(|a| a.subject_id == "agent:c").collect();
    assert_eq!(clerks.len(), 1, "the clerk's walk at tick 3, with the routine's units and scope");
    assert_eq!((clerks[0].required_units, clerks[0].conflict_scope.as_str()), (1, "errand"));
}

#[test]
fn with_definitions_loaded_an_activity_must_name_one_the_actor_may_carry_out() {
    let mut k = package().instantiate().unwrap();
    let e = k.start_activity(ActivityInstance::new("activity.x", "activity:none", "agent:a", 1, 1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownReference);
    let e = k.start_activity(ActivityInstance::new("activity.x", "activity:patrol", "agent:c", 1, 1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotAuthorised, "a clerk does not carry out a guard's activity");
    k.agents.get_mut("agent:a").unwrap().capabilities.clear();
    let e = k.start_activity(ActivityInstance::new("activity.x", "activity:patrol", "agent:a", 1, 1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::PreconditionFailed, "without the capability the definition requires");
    k.agents.get_mut("agent:a").unwrap().capabilities.insert("watch".into());
    let mut mine = ActivityInstance::new("activity.x", "activity:patrol", "agent:a", 1, 1);
    mine.conflict_scope = "mine".into();
    let id = k.start_activity(mine).unwrap();
    assert_eq!(id, "activity.x");
    assert_eq!(k.activities["activity.x"].goal_refs, vec!["goal:safe_wall".to_string()], "an instance of a definition cites its goals");
    assert_eq!(k.activities["activity.x"].conflict_scope, "mine", "and keeps the units and scope it was started with");
    // A kernel that loaded no definitions accepts any, as before.
    let mut bare = animus::kernel::AnimusKernel::new(animus::KernelConfig::new("bare", 1));
    bare.create_agent(AgentRecord::new("agent:z", "worker")).unwrap();
    bare.start_activity(ActivityInstance::new("activity.y", "demo:work_shift", "agent:z", 8, 1)).unwrap();
}

#[test]
fn a_definition_or_routine_that_names_something_the_package_lacks_is_reported_at_its_place() {
    let mut p = package();
    p.activities[0].goals = vec!["goal:none".into()];
    assert!(p.validate().iter().any(|i| i.error && i.path == "activities/activity:patrol/goals"), "{:?}", p.validate());
    let mut p = package();
    p.activities[0].subject_archetypes = vec!["archetype:none".into()];
    assert!(p.validate().iter().any(|i| i.error && i.path == "activities/activity:patrol/subject_archetypes"), "{:?}", p.validate());
    let mut p = package();
    p.routines[0].activity = "activity:none".into();
    assert!(p.validate().iter().any(|i| i.error && i.path == "routines/routine:rounds/activity"), "{:?}", p.validate());
    let mut p = package();
    p.routines[1].actor = Some("agent:none".into());
    assert!(p.validate().iter().any(|i| i.error && i.path == "routines/routine:clerk_walks/actor"), "{:?}", p.validate());
    let mut p = package();
    p.routines[1].archetype = Some("archetype:guard".into());
    assert!(p.validate().iter().any(|i| i.error && i.path == "routines/routine:clerk_walks" && i.message.contains("one of")), "{:?}", p.validate());
    let mut p = package();
    p.routines[1].actor = None;
    assert!(p.validate().iter().any(|i| i.error && i.path == "routines/routine:clerk_walks"), "neither an actor nor an archetype");
    let mut p = package();
    p.routines[1].interval_ticks = 0;
    assert!(p.validate().iter().any(|i| i.error && i.path == "routines/routine:clerk_walks/interval_ticks"), "{:?}", p.validate());
    let mut p = package();
    p.activities.push(patrol());
    assert!(p.validate().iter().any(|i| i.error && i.path == "activities/activity:patrol"), "defined more than once");
    // What does not validate does not start.
    let mut p = package();
    p.routines[0].activity = "activity:none".into();
    assert!(p.instantiate().is_err());
}

/// A4.1: "An activity must not directly commit a world effect. Use the intent and outcome protocol in base §11.
/// Progress must distinguish estimated progress, confirmed progress, and committed effects." The activity's
/// intents are its instance's `active_intent_ids` (A4.2), which the kernel writes as the guard sends the check for the
/// round's goal; a committed outcome of one of them is a committed effect
/// and counts as one confirmed unit of the activity's progress, in the definition's units (its `progress_units` are
/// the confirmed units that complete it), and a failed outcome counts as none.
#[test]
fn a_committed_outcome_of_the_activity_counts_toward_its_progress() {
    let mut k = package().instantiate().unwrap();
    // The guards' goal is reached by one action of theirs.
    k.goals[0].desired_state = animus::GoapState::from([("wall.checked".into(), true.into())]);
    k.actions = vec![animus::motivation::AgentActionDef {
        id: "action:check".into(),
        preconditions: animus::GoapState::new(),
        predicted_effects: animus::GoapState::from([("wall.checked".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    }];
    k.cfg.failure_cooldown_ticks = 0;
    // One round of the guard's: three units complete it.
    k.start_activity(ActivityInstance::new("activity.round", "activity:patrol", "agent:a", 3, 1)).unwrap();
    assert_eq!((k.activities["activity.round"].required_units, k.activities["activity.round"].confirmed_units), (3, 0));

    // Each tick everyone checks the wall once (the goal and the action are everyone's), and the world answers each
    // check. The guard's check is the round's work, as its starter or a routine says it is (A4.2: `active_intent_ids`);
    // the others' checks are not.
    let check = |k: &mut AnimusKernel, tick: i64, commit: bool| -> String {
        for agent in ["agent:a", "agent:b", "agent:c"] {
            // The wall is reported unchecked again, so there is something to do.
            k.push_observation(animus::beliefs::Observation { recipient: agent.into(), subject: "wall".into(), predicate: "checked".into(), value: false.into(), tick, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
        }
        k.step(tick, 100).unwrap();
        let sent = k.take_dispatched();
        assert_eq!(sent.len(), 3, "tick {tick}: one check each");
        let mine = sent.iter().find(|i| i.agent_id == "agent:a").expect("the guard's check").intent_id.clone();
        // The kernel holds the guard's check as the round's: the intent for the activity's goal is its intent.
        assert_eq!(k.activities["activity.round"].active_intent_ids, vec![mine.clone()], "tick {tick}: the round's intent is the guard's check");
        for i in &sent {
            let status = if i.intent_id == mine && !commit { IntentStatus::Failed } else { IntentStatus::Committed };
            k.apply_outcome(animus::ActionOutcome { intent_id: i.intent_id.clone(), outcome_id: format!("outcome:{}", i.intent_id), status, completion_tick: tick, effects: Value::Null, event_refs: vec![], reason_code: if status == IntentStatus::Committed { "OK".into() } else { "REFUSED".into() } }).unwrap();
        }
        mine
    };

    let first = check(&mut k, 1, true);
    assert_eq!(k.activities["activity.round"].confirmed_units, 1, "a committed outcome of the round's intent is one confirmed unit");
    assert_eq!(k.activities["activity.round"].estimated_units, 1);
    assert_eq!(k.activities["activity.round"].status, ActivityStatus::Active);
    let _ = check(&mut k, 2, true);
    assert_eq!(k.activities["activity.round"].confirmed_units, 2);

    // A failed check is no progress.
    let _ = check(&mut k, 3, false);
    assert_eq!(k.activities["activity.round"].confirmed_units, 2, "a failed outcome counts as none");
    assert_eq!(k.activities["activity.round"].status, ActivityStatus::Active);

    // The third committed check completes the round.
    let _ = check(&mut k, 4, true);

    let round = &k.activities["activity.round"];
    assert_eq!((round.confirmed_units, round.status), (3, ActivityStatus::Completed), "three committed effects complete a three-unit round");
    // A fourth cannot count twice: the same outcome again applies once (V-009).
    assert_eq!(k.apply_outcome(animus::ActionOutcome { intent_id: first.clone(), outcome_id: format!("outcome:{first}"), status: IntentStatus::Committed, completion_tick: 1, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap(), false);
}

#[test]
fn the_capabilities_an_activity_requires_are_shared_names() {
    let p = package();
    let uses = p.references();
    let at = uses.iter().find(|r| r.kind == SymbolKind::Capability && r.id == "watch" && r.at == "activities/activity:patrol").expect("the capability is a shared name used at the activity");
    let _ = at;
    let mut v = builtin_vocabulary();
    let e = p.check_vocabulary(&v).unwrap_err();
    let unresolved = e.details.get("unresolved").and_then(Value::as_list).unwrap();
    assert!(unresolved.iter().any(|u| u.get("kind").and_then(Value::as_str) == Some("capability") && u.get("id").and_then(Value::as_str) == Some("watch") && u.get("at").and_then(Value::as_str) == Some("activities/activity:patrol")), "{unresolved:?}");
    v.define(Symbol::new(SymbolKind::Capability, "watch", "test:acts", "1.0.0", Value::Map(BTreeMap::new().into())).unwrap()).unwrap();
    p.check_vocabulary(&v).unwrap();
    let _ = Vocabulary::new();
}
