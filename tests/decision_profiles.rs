//! Decision profiles as content, and the decision providers they name (BA-CAR-001 AN-04.T2, AN-05.T1 to T3;
//! addendum A6.1, A6.2, A9, A12, AN-V043).
//!
//! A decision profile says, for the two stages at which the kernel decides for a subject (which goal it pursues,
//! and how it plans for that goal), which decision provider answers and how much work the stage may spend. It
//! binds to an archetype, an agent, a group or a fidelity profile: the most specific binding wins, and two that
//! match one subject with equal specificity are refused (A6.1: "Resolve each archetype to a profile; permit
//! per-agent, per-group, and per-fidelity overrides. Reject ambiguous overrides."). `"reference"` is the kernel's
//! own goal selection and planner; any other name is a host's, registered by name (AGENTS.md rule 1: a host can
//! fill the slot, and ANIMUS links no decision library). With no profile bound to a subject, and no provider
//! registered, the kernel decides as it always did.

use animus::content::{AgentPackage, AgentSpec, ContentIssue, DecisionProfile, StageSetting};
use animus::decision::REFERENCE_PROVIDER;
use animus::motivation::{AgentActionDef, GoalDef};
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
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }
}

fn action(id: &str, effect: &str) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([(effect.to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    }
}

fn agent(id: &str, archetype: &str, groups: &[&str]) -> AgentSpec {
    AgentSpec {
        id: id.into(),
        archetype: archetype.into(),
        location: None,
        needs: Default::default(),
        capabilities: BTreeSet::new(),
        memberships: groups.iter().map(|g| g.to_string()).collect(),
        preferences: Default::default(),
        beliefs: vec![],
    }
}

/// Two goals and their actions, and two agents: a hunter of the guild and a keeper.
fn package() -> AgentPackage {
    let mut pkg = AgentPackage::new("profiles", "1", 7);
    pkg.goals = vec![goal("goal:hunt", "quarry.caught"), goal("goal:guard", "home.safe")];
    pkg.actions = vec![action("action:hunt", "quarry.caught"), action("action:guard", "home.safe")];
    pkg.agents = vec![agent("agent:a", "hunter", &["guild"]), agent("agent:b", "keeper", &[])];
    pkg
}

fn stage(provider: &str, budget: u64) -> StageSetting {
    StageSetting { provider: provider.into(), budget }
}

fn profile(id: &str) -> DecisionProfile {
    DecisionProfile { id: id.into(), ..Default::default() }
}

fn errors(pkg: &AgentPackage) -> Vec<ContentIssue> {
    pkg.validate().into_iter().filter(|i| i.error).collect()
}

/// What `instantiate` refused, or the kernel when it did not.
fn refusal(pkg: &AgentPackage) -> nexus::NexusError {
    match pkg.instantiate() {
        Err(e) => e,
        Ok(_) => panic!("the package should have been refused"),
    }
}

// ------------------------------------------------------------------------- the profile as content (A6.1, A12)

#[test]
fn a_decision_profile_is_content_and_round_trips() {
    let mut pkg = package();
    let mut p = profile("profile:fast");
    p.version = 3;
    p.archetype = Some("hunter".into());
    p.group = Some("guild".into());
    p.goal = Some(stage("host:counting", 40));
    p.plan = Some(stage(REFERENCE_PROVIDER, 400));
    pkg.decision_profiles.push(p.clone());
    let v = pkg.to_value();
    let written = v.get("decision_profiles").and_then(Value::as_list).unwrap();
    assert_eq!(written[0].get("goal").and_then(|g| g.get("provider")).and_then(Value::as_str), Some("host:counting"));
    assert_eq!((written[0].get("goal").and_then(|g| g.get("budget")).and_then(Value::as_int)), Some(40));
    assert_eq!(written[0].get("version").and_then(Value::as_int), Some(3), "the profile's version is written (A12)");
    let back = AgentPackage::from_value(&v).unwrap();
    assert_eq!(back, pkg, "the profile survives the package format");
    assert_eq!(back.decision_profiles[0].version, 3);
    // A package with none writes no key, so a package written before keeps its hash.
    assert!(package().to_value().get("decision_profiles").is_none());

    // A profile with a version of none is version 1, binds to nobody, and leaves both stages to the kernel's own.
    let bare = DecisionProfile::from_value(&Value::map([("id", "profile:bare".into())])).unwrap();
    assert_eq!((bare.version, bare.specificity()), (1, 0));
    assert_eq!((bare.goal.as_ref().map(|s| s.provider.as_str()), bare.plan.as_ref().map(|s| s.provider.as_str())), (None, None));
    assert_eq!(DecisionProfile::default().version, 1);

    // Invalid references fail validation at their place: an agent and a fidelity profile the package lacks.
    let mut pkg = package();
    let mut lost = profile("profile:lost");
    lost.agent = Some("agent:nobody".into());
    lost.fidelity = Some("galactic".into());
    pkg.decision_profiles.push(lost);
    let issues = pkg.validate();
    for path in ["decision_profiles/profile:lost/agent", "decision_profiles/profile:lost/fidelity"] {
        assert!(issues.iter().any(|i| i.error && i.path == path), "{path} should be an error: {issues:?}");
    }
    assert!(pkg.instantiate().is_err(), "a profile that names what the package lacks refuses the package");

    // An archetype or a group nobody has loads with a warning, since an agent may come later; so does a profile
    // that binds to nothing at all.
    let mut pkg = package();
    let mut far = profile("profile:far");
    far.archetype = Some("smith".into());
    far.group = Some("crew".into());
    pkg.decision_profiles.push(far);
    pkg.decision_profiles.push(profile("profile:nobody"));
    let issues = pkg.validate();
    for path in ["decision_profiles/profile:far/archetype", "decision_profiles/profile:far/group", "decision_profiles/profile:nobody"] {
        let issue = issues.iter().find(|i| i.path == path).unwrap_or_else(|| panic!("{path} should be reported: {issues:?}"));
        assert!(!issue.error, "{path} is a warning");
    }
    assert!(pkg.instantiate().is_ok());

    // A second profile under the same id, a stage that names no provider, and a budget of nothing are errors.
    let mut pkg = package();
    pkg.decision_profiles.push(profile("profile:twice"));
    pkg.decision_profiles.push(profile("profile:twice"));
    let mut mute = profile("profile:mute");
    mute.goal = Some(stage("", 5));
    mute.plan = Some(stage(REFERENCE_PROVIDER, 0));
    pkg.decision_profiles.push(mute);
    let issues = pkg.validate();
    for path in ["decision_profiles/profile:twice", "decision_profiles/profile:mute/goal/provider", "decision_profiles/profile:mute/plan/budget"] {
        assert!(issues.iter().any(|i| i.error && i.path == path), "{path} should be an error: {issues:?}");
    }
}

/// A6.1: "Reject ambiguous overrides." Two rules that match one subject with equal specificity are refused when
/// the package loads, with the place named; the more specific binding wins where there is one (an agent's own
/// rule over a group's or a fidelity's, either over an archetype's); and a subject created later that two rules
/// match alike does not decide, and one kernel event says why.
#[test]
fn an_ambiguous_override_is_refused() {
    let mut pkg = package();
    let mut guild = profile("profile:guild");
    guild.group = Some("guild".into());
    let mut detailed = profile("profile:detailed");
    detailed.fidelity = Some("individual".into());
    // An archetype rule, as the base both others override.
    let mut hunter = profile("profile:hunter");
    hunter.archetype = Some("hunter".into());
    pkg.decision_profiles = vec![guild.clone(), detailed.clone(), hunter.clone()];
    let issues = pkg.validate();
    let refused = issues.iter().find(|i| i.error && i.path == "decision_profiles/profile:guild").unwrap_or_else(|| panic!("the ambiguity should be refused: {issues:?}"));
    assert!(refused.message.contains("profile:detailed") && refused.message.contains("agent:a"), "the error names both rules and the subject: {}", refused.message);
    let err = refusal(&pkg);
    assert!(err.message.contains("decision_profiles/"), "the package is refused with the place: {}", err.message);

    // A rule for the agent alone outranks both.
    let mut own = profile("profile:own");
    own.agent = Some("agent:a".into());
    pkg.decision_profiles.push(own.clone());
    assert!(errors(&pkg).is_empty(), "{:?}", pkg.validate());
    let k = pkg.instantiate().unwrap();
    assert_eq!(k.decision_profile_for("agent:a").unwrap().map(|p| p.id), Some("profile:own".to_string()));
    // The keeper is at the individual fidelity, so the fidelity rule outranks the keeper's archetype (none) and the guild's (no member).
    assert_eq!(k.decision_profile_for("agent:b").unwrap().map(|p| p.id), Some("profile:detailed".to_string()));
    assert_eq!(profile("x").specificity(), 0);
    assert_eq!((own.specificity(), guild.specificity(), detailed.specificity(), hunter.specificity()), (4, 2, 2, 1), "an agent's rule outranks a group's or a fidelity's, which outranks an archetype's");

    // A subject created after the load that two rules match alike: it does not decide, one event says why, and the
    // others decide.
    let mut k = pkg.instantiate().unwrap();
    let mut late = AgentRecord::new("agent:late", "hunter");
    late.memberships.insert("guild".into());
    k.create_agent(late).unwrap();
    k.step(1, 100).unwrap();
    let rejected = k.filter_events(Some("agent:late"), Some(event::GOAL_REJECTED));
    assert_eq!(rejected.iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str())).collect::<Vec<_>>(), vec![("", "AMBIGUOUS_PROFILE")]);
    assert_eq!(k.filter_events(Some("agent:late"), None).len(), 1, "one event");
    assert!(k.agents["agent:late"].current_goal.is_none() && !k.plans.contains_key("agent:late"));
    for other in ["agent:a", "agent:b"] {
        assert!(k.agents[other].current_goal.is_some() && k.plans.contains_key(other), "{other} decides");
    }
}

/// A6.1: "Reject an incompatible required stage." A stage that names no provider can never be answered, by the
/// kernel or by a host: the package is refused at load, at the stage's place. A name only a host could register
/// loads (the kernel cannot know at load what a host will register) and is reported at run time when nobody has.
#[test]
fn an_unknown_provider_is_refused_at_load_and_reported_at_run_time() {
    let mut pkg = package();
    let mut mute = profile("profile:mute");
    mute.agent = Some("agent:a".into());
    mute.goal = Some(stage("", 5));
    pkg.decision_profiles.push(mute);
    let issues = pkg.validate();
    assert!(issues.iter().any(|i| i.error && i.path == "decision_profiles/profile:mute/goal/provider"), "{issues:?}");
    let err = refusal(&pkg);
    assert!(err.message.starts_with("decision_profiles/profile:mute/goal/provider"), "{err}");
}
