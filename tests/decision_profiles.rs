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
use animus::kernel::AnimusKernel;
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::vocabulary::event;
use animus::GoapState;
use nexus::Value;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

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
    StageSetting { provider: provider.into(), budget, version: None }
}

fn profile(id: &str) -> DecisionProfile {
    DecisionProfile { id: id.into(), ..Default::default() }
}

/// A host decision provider: the first goal candidate, and a one-step plan to the first action it is offered. It
/// keeps what it was asked: the stage, the budget and the request's revision.
struct Host {
    name: String,
    asked: Rc<RefCell<Vec<(&'static str, u64, String)>>>,
}

impl Host {
    fn new(name: &str, asked: &Rc<RefCell<Vec<(&'static str, u64, String)>>>) -> Box<Self> {
        Box::new(Host { name: name.into(), asked: asked.clone() })
    }
}

impl animus::decision::DecisionProvider for Host {
    fn name(&self) -> &str {
        &self.name
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> nexus::Result<animus::decision::GoalResult> {
        self.asked.borrow_mut().push(("goal", request.budget, request.revision()));
        Ok(request.candidates.first().map_or(animus::decision::GoalResult::None, |c| animus::decision::GoalResult::Selected(c.goal_id.clone())))
    }
    fn plan(&mut self, request: &animus::decision::PlanRequest) -> nexus::Result<animus::decision::PlanOutcome> {
        self.asked.borrow_mut().push(("plan", request.budget, request.revision()));
        Ok(animus::decision::PlanOutcome { work: Some(1), ..animus::decision::PlanOutcome::planned(animus::ActivePlan { goal_id: request.goal.id.clone(), steps: reaching(request), next_step: 0, cost: 1, dependencies: Default::default(), valid: true }) })
    }
}

/// The plan a host provider gives: for each fact of the goal in turn, the first action that predicts it (a plan the
/// kernel takes: it checks every plan another provider gives, addendum A6.3).
fn reaching(request: &animus::decision::PlanRequest) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();
    for (k, v) in &request.goal.desired_state {
        if let Some(a) = request.actions.iter().find(|a| a.predicted_effects.get(k) == Some(v)) {
            if !steps.contains(&a.id) {
                steps.push(a.id.clone());
            }
        }
    }
    steps
}

fn asked() -> Rc<RefCell<Vec<(&'static str, u64, String)>>> {
    Rc::new(RefCell::new(Vec::new()))
}

/// The decision events of one subject, in order: (type, reason, provider, work).
fn decided(k: &AnimusKernel, who: &str) -> Vec<(String, String, Option<String>, Option<u64>)> {
    k.filter_events(Some(who), None)
        .iter()
        .filter(|e| matches!(e.event_type.as_str(), "goal.selected" | "goal.rejected" | "plan.generated" | "plan.rejected"))
        .map(|e| (e.event_type.clone(), e.reason_code.clone(), e.provider.clone(), e.work))
        .collect()
}

/// A goal four of six one-step actions reach: the reference search expands 43 nodes before it finds the plan.
fn wide_package() -> AgentPackage {
    let mut pkg = AgentPackage::new("wide", "1", 7);
    let mut build = goal("goal:build", "part:1.made");
    build.desired_state = (1..=4).map(|i| (format!("part:{i}.made"), true.into())).collect();
    pkg.goals = vec![build];
    pkg.actions = (1..=6).map(|i| action(&format!("action:step{i}"), &format!("part:{i}.made"))).collect();
    pkg.agents = vec![agent("agent:a", "builder", &[]), agent("agent:b", "builder", &[]), agent("agent:c", "builder", &[])];
    pkg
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

    // Run time: a name only a host could register, and none has. The subject does not decide; one event says which
    // provider it lacked; the others advance.
    let mut pkg = package();
    let mut far = profile("profile:far");
    far.agent = Some("agent:a".into());
    far.goal = Some(stage("host:nowhere", 5));
    far.plan = Some(stage(REFERENCE_PROVIDER, 400));
    pkg.decision_profiles.push(far);
    let mut k = pkg.instantiate().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(
        k.filter_events(Some("agent:a"), Some(event::GOAL_REJECTED)).iter().map(|e| (e.correlation_id.as_str(), e.reason_code.as_str(), e.provider.clone())).collect::<Vec<_>>(),
        vec![("profile:far", "PROVIDER_UNKNOWN", Some("host:nowhere".into()))]
    );
    assert_eq!(k.filter_events(Some("agent:a"), None).len(), 1, "one event, and nothing else happened for the subject");
    assert!(k.agents["agent:a"].current_goal.is_none() && !k.plans.contains_key("agent:a") && k.intents.values().all(|i| i.agent_id != "agent:a"));
    assert!(k.agents["agent:b"].current_goal.is_some() && k.plans.contains_key("agent:b"), "the other subject decides");

    // Registered under that name, it resolves and decides for the subject.
    let mut k = pkg.instantiate().unwrap();
    let asked = asked();
    k.register_decision_provider("host:nowhere", Host::new("host:nowhere", &asked)).unwrap();
    k.step(1, 100).unwrap();
    assert!(k.filter_events(Some("agent:a"), Some(event::GOAL_REJECTED)).is_empty());
    assert_eq!(decided(&k, "agent:a")[0].2.as_deref(), Some("host:nowhere"));
    // Registration refuses an empty name, the kernel's own "reference" (always there), a name already held, and a
    // provider registered under a name but its own; nothing changes on a refusal.
    assert!(k.register_decision_provider("", Host::new("", &asked)).is_err());
    assert!(k.register_decision_provider(REFERENCE_PROVIDER, Host::new(REFERENCE_PROVIDER, &asked)).is_err());
    assert!(k.register_decision_provider("host:nowhere", Host::new("host:nowhere", &asked)).is_err());
    assert!(k.register_decision_provider("host:other", Host::new("host:nowhere", &asked)).is_err());
    assert_eq!(k.decision_provider_names(), vec!["host:nowhere"]);
}

// ------------------------------------------------------------------------- the provider trait and the sequence (A6.2, A6.4)

/// AN-05.T1: "A configured profile invokes at least two different decision provider types in a defined
/// sequence." The loop runs the profile's sequence: the goal stage by the profile's provider, then the decision
/// point, then the plan stage by the profile's provider, then the decision point for the action (D1: the point
/// stays in front of both stages).
#[test]
fn a_profile_invokes_two_provider_types_in_a_defined_sequence() {
    let mut pkg = package();
    let mut mixed = profile("profile:mixed");
    mixed.agent = Some("agent:a".into());
    mixed.goal = Some(stage("host:counting", 10));
    mixed.plan = Some(stage(REFERENCE_PROVIDER, 400));
    pkg.decision_profiles.push(mixed);
    let mut k = pkg.instantiate().unwrap();
    let asked = asked();
    k.register_decision_provider("host:counting", Host::new("host:counting", &asked)).unwrap();
    k.step(1, 100).unwrap();
    // The events, in order: the goal by the host provider, then the plan by the reference, each naming who decided.
    assert_eq!(
        decided(&k, "agent:a"),
        vec![
            ("goal.selected".into(), "PROVIDER".into(), Some("host:counting".into()), None),
            ("plan.generated".into(), "GOAP".into(), Some("reference".into()), Some(2)),
        ]
    );
    // The goal stage went to the host provider alone, within the profile's budget; the plan stage was the reference's search.
    assert_eq!(asked.borrow().iter().map(|(stage, budget, _)| (*stage, *budget)).collect::<Vec<_>>(), vec![("goal", 10)]);
    // The two goals tie in utility and the reference breaks the tie by the lowest id, so the first candidate is the guard's.
    assert_eq!(k.plans["agent:a"].steps, vec!["action:guard"], "the reference planned for the goal the host chose");
    assert!(k.intents.values().any(|i| i.agent_id == "agent:a" && i.action_type == "action:guard"));

    // The decision point stays in front of both stages (D1): it is asked for the goal, with the provider's choice
    // first, then for the action; and its answer stands.
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:counting", Host::new("host:counting", &asked)).unwrap();
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    k.set_decision_point(move |req: &animus::decision::DecisionRequest| {
        seen.borrow_mut().push(req.clone());
        animus::decision::DecisionAnswer::Choose(0)
    });
    k.step(1, 100).unwrap();
    let of_a: Vec<animus::decision::DecisionRequest> = log.borrow().iter().filter(|r| r.agent_id() == "agent:a").cloned().collect();
    let kinds: Vec<String> = of_a.iter().map(|r| r.to_value().get("kind").and_then(Value::as_str).unwrap().to_string()).collect();
    assert_eq!(kinds, vec!["select_goal", "next_action"], "the point follows the goal stage and precedes the action");
    let animus::decision::DecisionRequest::SelectGoal { candidates, .. } = &of_a[0] else { unreachable!() };
    assert_eq!(candidates[0].goal_id, "goal:guard", "the provider's choice is the first candidate the point sees");
    assert_eq!(decided(&k, "agent:a")[0].1, "HOST", "and the point's answer is the decision");
}

/// AN-04.T2: "Two subjects can use different approved decision providers and budgets in one session." Each
/// subject's events name its provider and its expansions, and a profile's budget is the one its stage keeps: a
/// host plan provider's budget of 40 holds where the reference search, needing 43 expansions, runs out at 40
/// and finds the plan at 400.
#[test]
fn two_subjects_use_different_providers_and_budgets_in_one_session() {
    let mut pkg = wide_package();
    let mut a = profile("profile:a");
    a.agent = Some("agent:a".into());
    a.goal = Some(stage("host:counting", 40));
    a.plan = Some(stage("host:canned", 40));
    let mut b = profile("profile:b");
    b.agent = Some("agent:b".into());
    b.goal = Some(stage(REFERENCE_PROVIDER, 10));
    b.plan = Some(stage(REFERENCE_PROVIDER, 400));
    let mut c = profile("profile:c");
    c.agent = Some("agent:c".into());
    c.goal = Some(stage(REFERENCE_PROVIDER, 10));
    c.plan = Some(stage(REFERENCE_PROVIDER, 40));
    pkg.decision_profiles = vec![a, b, c];
    let mut k = pkg.instantiate().unwrap();
    let asked = asked();
    k.register_decision_provider("host:counting", Host::new("host:counting", &asked)).unwrap();
    k.register_decision_provider("host:canned", Host::new("host:canned", &asked)).unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(
        decided(&k, "agent:a"),
        vec![("goal.selected".into(), "PROVIDER".into(), Some("host:counting".into()), None), ("plan.generated".into(), "PROVIDER".into(), Some("host:canned".into()), Some(1))]
    );
    assert_eq!(
        decided(&k, "agent:b"),
        vec![("goal.selected".into(), "UTILITY".into(), Some("reference".into()), None), ("plan.generated".into(), "GOAP".into(), Some("reference".into()), Some(43))]
    );
    assert_eq!(
        decided(&k, "agent:c"),
        vec![("goal.selected".into(), "UTILITY".into(), Some("reference".into()), None), ("plan.rejected".into(), "BUDGET_EXHAUSTED".into(), Some("reference".into()), Some(40))]
    );
    assert_eq!(k.plans["agent:a"].steps, vec!["action:step1", "action:step2", "action:step3", "action:step4"], "the host's plan");
    assert_eq!(k.plans["agent:b"].steps.len(), 4, "the reference's plan, found in 43 expansions");
    assert!(!k.plans.contains_key("agent:c"), "the reference ran out at 40 for agent c");
    // Each host provider was asked within its profile's budget.
    assert_eq!(asked.borrow().iter().map(|(stage, budget, _)| (*stage, *budget)).collect::<Vec<_>>(), vec![("goal", 40), ("plan", 40)]);
    // With no profile bound to a subject the kernel decides as it always did, and its events name no provider.
    pkg.decision_profiles.clear();
    let mut plain = pkg.instantiate().unwrap();
    plain.step(1, 100).unwrap();
    assert!(plain.filter_events(None, None).iter().all(|e| e.provider.is_none() && e.work.is_none()));
    for who in ["agent:a", "agent:b", "agent:c"] {
        assert_eq!(plain.plans[who].steps.len(), 4, "{who} plans with the kernel's own budget");
    }
}

/// AN-04.T3: "Profile identity and version survive restoration." The snapshot records each loaded decision profile's
/// id and version beside the content identity (A12: "decision profiles ... Save content and provider hashes"), and
/// restoring into a kernel with the same content resolves the subject to the same profile and version.
#[test]
fn a_snapshot_preserves_profile_identity_and_version() {
    let mut pkg = package();
    let mut fast = profile("profile:fast");
    fast.version = 3;
    fast.agent = Some("agent:a".into());
    fast.goal = Some(stage(REFERENCE_PROVIDER, 10));
    fast.plan = Some(stage(REFERENCE_PROVIDER, 400));
    pkg.decision_profiles.push(fast);
    let mut k = pkg.instantiate().unwrap();
    k.step(1, 100).unwrap();
    let snap = k.export_snapshot();
    let body = snap.get("body").unwrap();
    assert_eq!(
        body.get("decision_profiles").and_then(|m| m.get("profile:fast")).and_then(Value::as_int),
        Some(3),
        "the snapshot records each decision profile's identity and version"
    );
    let mut restored = pkg.instantiate().unwrap();
    restored.restore_snapshot(&snap).unwrap();
    let resolved = restored.decision_profile_for("agent:a").unwrap().unwrap();
    assert_eq!((resolved.id.as_str(), resolved.version), ("profile:fast", 3));
    assert_eq!(restored.export_snapshot(), snap, "the restored kernel writes the same snapshot");
    // A package with no decision profiles writes no key, keeping prior snapshots byte-identical.
    let plain = package().instantiate().unwrap().export_snapshot();
    assert!(plain.get("body").and_then(|b| b.get("decision_profiles")).is_none());
}

// ------------------------------------------------------------------------- provider failure and budget exhaustion (AN-05.T2)

#[derive(Clone, Copy)]
enum Mode {
    Ok,
    Fail,
    Budget,
    Invalid,
}

/// A host provider whose goal and plan stages can be switched between answering, failing, exhausting their budget,
/// and returning an invalid decision.
struct Faulty {
    name: String,
    goal_mode: Rc<RefCell<Mode>>,
    plan_mode: Rc<RefCell<Mode>>,
}

impl animus::decision::DecisionProvider for Faulty {
    fn name(&self) -> &str {
        &self.name
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> nexus::Result<animus::decision::GoalResult> {
        match *self.goal_mode.borrow() {
            Mode::Ok => Ok(request.candidates.first().map_or(animus::decision::GoalResult::None, |c| animus::decision::GoalResult::Selected(c.goal_id.clone()))),
            Mode::Fail => Err(nexus::NexusError::new(nexus::ErrorCode::Internal, "goal provider failed")),
            Mode::Budget => Ok(animus::decision::GoalResult::BudgetExhausted),
            Mode::Invalid => Ok(animus::decision::GoalResult::Selected("goal:nonexistent".into())),
        }
    }
    fn plan(&mut self, request: &animus::decision::PlanRequest) -> nexus::Result<animus::decision::PlanOutcome> {
        match *self.plan_mode.borrow() {
            Mode::Ok => Ok(animus::decision::PlanOutcome {
                work: Some(1),
                ..animus::decision::PlanOutcome::planned(animus::ActivePlan {
                    goal_id: request.goal.id.clone(),
                    steps: reaching(request),
                    next_step: 0,
                    cost: 1,
                    dependencies: Default::default(),
                    valid: true,
                })
            }),
            Mode::Fail => Err(nexus::NexusError::new(nexus::ErrorCode::Internal, "plan provider failed")),
            Mode::Budget => Ok(animus::decision::PlanOutcome { result: Err(animus::GoapOutcome::BudgetExhausted { expansions: request.budget }), cut: vec![], work: Some(request.budget) }),
            Mode::Invalid => Ok(animus::decision::PlanOutcome::planned(animus::ActivePlan {
                goal_id: request.goal.id.clone(),
                steps: vec!["action:not_offered".into()],
                next_step: 0,
                cost: 1,
                dependencies: Default::default(),
                valid: true,
            })),
        }
    }
}

/// AN-05.T2: "A provider failure or exhausted work budget produces a defined result. It does not commit an invalid
/// decision or prevent unrelated subjects from advancing."
#[test]
fn a_failing_provider_gives_a_defined_result_and_other_subjects_advance() {
    let mut pkg = package();
    let mut a = profile("profile:a");
    a.agent = Some("agent:a".into());
    a.goal = Some(stage("host:flaky", 10));
    a.plan = Some(stage("host:flaky", 40));
    pkg.decision_profiles.push(a);

    // 1. Goal provider failure: after tick 1 establishes a goal and plan, tick 2 fails the goal provider; agent:a
    // keeps its previous goal and plan, logs one goal.rejected (PROVIDER_FAILED, naming the provider), and agent:b
    // still advances.
    let goal_mode = Rc::new(RefCell::new(Mode::Ok));
    let plan_mode = Rc::new(RefCell::new(Mode::Ok));
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:flaky", Box::new(Faulty { name: "host:flaky".into(), goal_mode: goal_mode.clone(), plan_mode: plan_mode.clone() })).unwrap();
    k.step(1, 100).unwrap();
    let prev_goal = k.agents["agent:a"].current_goal.clone();
    let prev_plan = k.plans["agent:a"].clone();
    assert_eq!(prev_goal.as_deref(), Some("goal:guard"));
    // Commit both agents' tick-1 intents so both are free to decide again on tick 2.
    for intent in k.take_dispatched() {
        k.apply_outcome(animus::ActionOutcome {
            intent_id: intent.intent_id,
            outcome_id: format!("ok:{}", intent.agent_id),
            status: animus::IntentStatus::Committed,
            completion_tick: 1,
            effects: Value::Null,
            event_refs: vec![],
            reason_code: "OK".into(),
        })
        .unwrap();
    }
    let after_t1_plan = k.plans["agent:a"].clone();
    *goal_mode.borrow_mut() = Mode::Fail;
    k.step(2, 100).unwrap();
    let t2_a: Vec<_> = k.filter_events(Some("agent:a"), None).into_iter().filter(|e| e.tick == 2).collect();
    assert_eq!(
        t2_a.iter().map(|e| (e.event_type.as_str(), e.reason_code.as_str(), e.provider.as_deref(), e.work)).collect::<Vec<_>>(),
        vec![("goal.rejected", "PROVIDER_FAILED", Some("host:flaky"), None)]
    );
    assert_eq!(k.agents["agent:a"].current_goal, prev_goal, "keeps its previous goal");
    assert_eq!(k.plans["agent:a"], after_t1_plan, "keeps its previous plan");
    let dispatched_t2 = k.take_dispatched();
    assert!(dispatched_t2.iter().all(|i| i.agent_id != "agent:a"), "agent:a issues no intent on provider failure");
    assert!(dispatched_t2.iter().any(|i| i.agent_id == "agent:b"), "unrelated subject agent:b advances");
    let _ = prev_plan;

    // 2. Plan provider failure, invalid plan, and budget exhaustion: agent:a keeps its previous plan, commits no
    // invalid decision, logs plan.rejected naming the provider, and agent:b advances.
    for (mode, expected_reason, expected_work) in [
        (Mode::Fail, "PROVIDER_FAILED", None),
        (Mode::Invalid, "UNKNOWN_ACTION", None),
        (Mode::Budget, "BUDGET_EXHAUSTED", Some(40)),
    ] {
        *goal_mode.borrow_mut() = Mode::Ok;
        *plan_mode.borrow_mut() = Mode::Ok;
        let mut k = pkg.instantiate().unwrap();
        k.register_decision_provider("host:flaky", Box::new(Faulty { name: "host:flaky".into(), goal_mode: goal_mode.clone(), plan_mode: plan_mode.clone() })).unwrap();
        k.step(1, 100).unwrap();
        for intent in k.take_dispatched() {
            k.apply_outcome(animus::ActionOutcome {
                intent_id: intent.intent_id,
                outcome_id: format!("ok:{}", intent.agent_id),
                status: animus::IntentStatus::Committed,
                completion_tick: 1,
                effects: Value::Null,
                event_refs: vec![],
                reason_code: "OK".into(),
            })
            .unwrap();
        }
        let prev_plan = k.plans["agent:a"].clone();
        *plan_mode.borrow_mut() = mode;
        k.step(2, 100).unwrap();
        let t2_a: Vec<_> = k.filter_events(Some("agent:a"), None).into_iter().filter(|e| e.tick == 2).collect();
        assert_eq!(
            t2_a.iter().map(|e| (e.event_type.as_str(), e.reason_code.as_str(), e.provider.as_deref(), e.work)).collect::<Vec<_>>(),
            vec![("plan.rejected", expected_reason, Some("host:flaky"), expected_work)]
        );
        assert_eq!(k.plans["agent:a"], prev_plan, "agent:a keeps its previous plan ({expected_reason})");
        let dispatched_t2 = k.take_dispatched();
        assert!(dispatched_t2.iter().all(|i| i.agent_id != "agent:a"), "no intent dispatched on {expected_reason}");
        assert!(dispatched_t2.iter().any(|i| i.agent_id == "agent:b"), "agent:b advances on {expected_reason}");
    }

    // 3. Goal provider budget exhaustion and invalid goal result: same defined result, other subject advances.
    for (mode, expected_reason) in [(Mode::Budget, "BUDGET_EXHAUSTED"), (Mode::Invalid, "INVALID_RESULT")] {
        *goal_mode.borrow_mut() = mode;
        *plan_mode.borrow_mut() = Mode::Ok;
        let mut k = pkg.instantiate().unwrap();
        k.register_decision_provider("host:flaky", Box::new(Faulty { name: "host:flaky".into(), goal_mode: goal_mode.clone(), plan_mode: plan_mode.clone() })).unwrap();
        k.step(1, 100).unwrap();
        assert_eq!(
            decided(&k, "agent:a"),
            vec![("goal.rejected".into(), expected_reason.into(), Some("host:flaky".into()), None)]
        );
        assert!(k.agents["agent:a"].current_goal.is_none() && !k.plans.contains_key("agent:a"));
        assert!(k.agents["agent:b"].current_goal.is_some() && k.plans.contains_key("agent:b"));
    }
}

// ------------------------------------------------------------------------- recorded replay (A12, AN-V043, AN-05.T3)

/// A deterministic external provider that alternates goals by tick parity and plans the matching action,
/// counting every live call so replay can prove no live dispatch occurred.
struct DeterministicExternal {
    name: String,
    calls: Rc<RefCell<usize>>,
}

impl animus::decision::DecisionProvider for DeterministicExternal {
    fn name(&self) -> &str {
        &self.name
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> nexus::Result<animus::decision::GoalResult> {
        *self.calls.borrow_mut() += 1;
        let pick = if request.tick % 2 == 1 { "goal:hunt" } else { "goal:guard" };
        Ok(animus::decision::GoalResult::Selected(pick.into()))
    }
    fn plan(&mut self, request: &animus::decision::PlanRequest) -> nexus::Result<animus::decision::PlanOutcome> {
        *self.calls.borrow_mut() += 1;
        let step = if request.goal.id == "goal:hunt" { "action:hunt" } else { "action:guard" };
        Ok(animus::decision::PlanOutcome {
            work: Some(3),
            ..animus::decision::PlanOutcome::planned(animus::ActivePlan {
                goal_id: request.goal.id.clone(),
                steps: vec![step.into()],
                next_step: 0,
                cost: 1,
                dependencies: Default::default(),
                valid: true,
            })
        })
    }
}

fn commit_all(k: &mut AnimusKernel, tick: nexus::Tick) {
    for intent in k.take_dispatched() {
        k.apply_outcome(animus::ActionOutcome {
            intent_id: intent.intent_id.clone(),
            outcome_id: format!("ok:{tick}:{}", intent.intent_id),
            status: animus::IntentStatus::Committed,
            completion_tick: tick,
            effects: Value::Null,
            event_refs: vec![],
            reason_code: "OK".into(),
        })
        .unwrap();
    }
}

/// AN-05.T3 / A12 / AN-V043: "Recorded inputs and results permit replay as specified."
/// External provider calls across ticks 1..=5 are recorded; restoring a snapshot at tick 1 and stepping through
/// tick 5 with `RecordedProvider` and no live provider reaches the exact same state hash; a tampered record
/// produces `ReplayMismatch` and changes nothing.
#[test]
fn recorded_results_replay_to_the_same_state_hash_with_no_live_dispatch() {
    let mut pkg = package();
    let mut ext = profile("profile:ext");
    ext.agent = Some("agent:a".into());
    ext.goal = Some(stage("host:det", 10));
    ext.plan = Some(stage("host:det", 50));
    let mut ref_p = profile("profile:ref");
    ref_p.agent = Some("agent:b".into());
    ref_p.goal = Some(stage(REFERENCE_PROVIDER, 10));
    ref_p.plan = Some(stage(REFERENCE_PROVIDER, 50));
    pkg.decision_profiles = vec![ext, ref_p];

    // Live run: ticks 1 to 5, taking a snapshot after tick 1.
    let live_calls = Rc::new(RefCell::new(0usize));
    let mut live = pkg.instantiate().unwrap();
    live.register_decision_provider("host:det", Box::new(DeterministicExternal { name: "host:det".into(), calls: live_calls.clone() })).unwrap();
    live.step(1, 100).unwrap();
    commit_all(&mut live, 1);
    let snap_t1 = live.export_snapshot();
    // The record is the accepted result ledger of the checkpoint (A12): in the snapshot, and given back by a restore.
    let saved: Vec<Value> = live.decision_records().iter().map(animus::decision::DecisionRecord::to_value).collect();
    assert!(!saved.is_empty(), "tick 1 recorded calls");
    assert_eq!(snap_t1.get("body").and_then(|b| b.get("decision_records")), Some(&Value::List(saved)), "the records are in the snapshot");
    for tick in 2..=5 {
        live.step(tick, 100).unwrap();
        commit_all(&mut live, tick);
    }
    let live_hash_t5 = live.state_hash();
    let records = live.decision_records().to_vec();
    assert!(*live_calls.borrow() > 0, "live provider was called");
    assert_eq!(records.len(), *live_calls.borrow(), "every non-reference call is recorded, and no reference call is");
    assert!(records.iter().all(|r| r.provider == "host:det"), "reference provider calls are never recorded");
    // Records round-trip through to_value / from_value for a host.
    let serialized: Vec<Value> = records.iter().map(animus::decision::DecisionRecord::to_value).collect();
    let reloaded: Vec<animus::decision::DecisionRecord> = serialized.iter().map(|v| animus::decision::DecisionRecord::from_value(v).unwrap()).collect();
    assert_eq!(reloaded, records);

    // Replay run: restore snapshot at tick 1, register RecordedProvider (no live provider!), step ticks 2..=5.
    let mut replay = pkg.instantiate().unwrap();
    replay.restore_snapshot(&snap_t1).unwrap();
    assert_eq!(replay.decision_records(), &records[..records.iter().filter(|r| r.tick == 1).count()], "the restored kernel holds the ledger as saved");
    replay.register_decision_provider("host:det", Box::new(animus::decision::RecordedProvider::new("host:det", reloaded.clone()))).unwrap();
    let live_calls_before_replay = *live_calls.borrow();
    for tick in 2..=5 {
        replay.step(tick, 100).unwrap();
        commit_all(&mut replay, tick);
    }
    assert_eq!(*live_calls.borrow(), live_calls_before_replay, "zero live dispatches during replay");
    assert_eq!(replay.state_hash(), live_hash_t5, "replayed state hash at tick 5 matches the live run");

    // Tampered record: modifying a recorded result without matching its hash yields ReplayMismatch and applies
    // nothing to the subject.
    let mut tampered = reloaded.clone();
    let t2_goal = tampered.iter_mut().find(|r| r.tick == 2 && r.stage == animus::decision::DecisionStage::Goal).unwrap();
    t2_goal.result = animus::decision::GoalResult::Selected("goal:hunt".into()).to_value();

    // Direct lookup returns ReplayMismatch.
    let direct = animus::decision::RecordedProvider::new("host:det", tampered.clone());
    let orig_t2_goal = reloaded.iter().find(|r| r.tick == 2 && r.stage == animus::decision::DecisionStage::Goal).unwrap();
    let mismatch = direct.lookup(animus::decision::DecisionStage::Goal, "agent:a", 2, &orig_t2_goal.request_hash).unwrap_err();
    assert!(mismatch.reason.contains("hash"), "mismatch explains why: {mismatch}");

    // Also tampering the request_hash yields ReplayMismatch.
    let mut bad_req = reloaded.clone();
    bad_req.iter_mut().find(|r| r.tick == 2 && r.stage == animus::decision::DecisionStage::Goal).unwrap().request_hash = "tampered".into();
    let direct_req = animus::decision::RecordedProvider::new("host:det", bad_req);
    assert!(direct_req.lookup(animus::decision::DecisionStage::Goal, "agent:a", 2, &orig_t2_goal.request_hash).is_err());

    // Inside the kernel, the tampered record is refused with REPLAY_MISMATCH and changes nothing for agent:a.
    let mut bad = pkg.instantiate().unwrap();
    bad.restore_snapshot(&snap_t1).unwrap();
    let goal_before = bad.agents["agent:a"].current_goal.clone();
    let plan_before = bad.plans["agent:a"].clone();
    bad.register_decision_provider("host:det", Box::new(animus::decision::RecordedProvider::new("host:det", tampered))).unwrap();
    bad.step(2, 100).unwrap();
    let t2_events: Vec<_> = bad.filter_events(Some("agent:a"), None).into_iter().filter(|e| e.tick == 2).collect();
    assert_eq!(
        t2_events.iter().map(|e| (e.event_type.as_str(), e.reason_code.as_str(), e.provider.as_deref())).collect::<Vec<_>>(),
        vec![("goal.rejected", "REPLAY_MISMATCH", Some("host:det"))]
    );
    assert_eq!(bad.agents["agent:a"].current_goal, goal_before, "tampered record changes nothing");
    assert_eq!(bad.plans["agent:a"], plan_before, "tampered record leaves plan untouched");
    assert!(bad.take_dispatched().iter().all(|i| i.agent_id != "agent:a"), "no intent dispatched on mismatch");
}

/// AN-05.T3 / A12: "Recorded results must match job identity, input context, and provider version." A record made
/// under another provider version than the one the replay stands for is refused with `ReplayMismatch` naming both
/// versions, its result and result hash intact; a ledger that mixes two versions stands for no one provider and
/// replays nothing until the version replayed is named (`RecordedProvider::with_version`), and then only that
/// version's records answer. Inside the kernel the subject gets `goal.rejected REPLAY_MISMATCH`, with its goal, plan
/// and intents unchanged.
#[test]
fn a_recorded_result_of_another_provider_version_is_not_replayed() {
    use animus::decision::{DecisionStage, RecordedProvider};
    let mut pkg = package();
    let mut ext = profile("profile:ext");
    ext.agent = Some("agent:a".into());
    ext.goal = Some(stage("host:det", 10));
    ext.plan = Some(stage("host:det", 50));
    pkg.decision_profiles = vec![ext];
    let mut live = pkg.instantiate().unwrap();
    live.register_decision_provider("host:det", Box::new(DeterministicExternal { name: "host:det".into(), calls: Rc::new(RefCell::new(0)) })).unwrap();
    live.step(1, 100).unwrap();
    commit_all(&mut live, 1);
    let snap_t1 = live.export_snapshot();
    for tick in 2..=4 {
        live.step(tick, 100).unwrap();
        commit_all(&mut live, tick);
    }
    let live_hash = live.state_hash();
    let records = live.decision_records().to_vec();
    let recorded_version = records[0].provider_version.clone();
    assert!(records.iter().all(|r| r.provider_version == recorded_version), "the live run used one provider version");
    let t2_goal = |rs: &[animus::decision::DecisionRecord]| rs.iter().find(|r| r.tick == 2 && r.stage == DecisionStage::Goal).unwrap().clone();
    let t3_hash = records.iter().find(|r| r.tick == 3 && r.stage == DecisionStage::Goal).unwrap().request_hash.clone();

    // One tick-2 record claims another provider version; its result and result hash are left as recorded.
    let mut tampered = records.clone();
    let rec = tampered.iter_mut().find(|r| r.tick == 2 && r.stage == DecisionStage::Goal).unwrap();
    rec.provider_version = "9".into();
    assert_eq!(nexus::json::hash(&rec.result), rec.result_hash, "the result and its hash are intact");
    let t2 = t2_goal(&records);

    // Named version: that record is refused, naming both versions; the others still answer.
    let named = RecordedProvider::with_version("host:det", recorded_version.as_str(), tampered.clone());
    let m = named.lookup(DecisionStage::Goal, "agent:a", 2, &t2.request_hash).unwrap_err();
    assert!(m.reason.contains("\"9\"") && m.reason.contains(&format!("{recorded_version:?}")), "the mismatch names both versions: {m}");
    assert!(named.lookup(DecisionStage::Goal, "agent:a", 3, &t3_hash).is_ok(), "a record of the version replayed still answers");
    // The same ledger under the version it does not hold for the rest: everything else is refused instead.
    let other = RecordedProvider::with_version("host:det", "9", tampered.clone());
    assert!(other.lookup(DecisionStage::Goal, "agent:a", 2, &t2.request_hash).is_ok());
    assert!(other.lookup(DecisionStage::Goal, "agent:a", 3, &t3_hash).unwrap_err().reason.contains("version"));
    assert_eq!(animus::decision::DecisionProvider::version(&other), "9");

    // Unnamed, the ledger mixes two versions: no record answers, and the refusal names both.
    let mixed = RecordedProvider::new("host:det", tampered.clone());
    for (tick, hash) in [(2, t2.request_hash.as_str()), (3, t3_hash.as_str())] {
        let m = mixed.lookup(DecisionStage::Goal, "agent:a", tick, hash).unwrap_err();
        assert!(m.reason.contains("mixes provider versions") && m.reason.contains("\"9\"") && m.reason.contains(&format!("{recorded_version:?}")), "{m}");
    }
    // A ledger of one version replays under `new` as before.
    assert!(RecordedProvider::new("host:det", records.clone()).lookup(DecisionStage::Goal, "agent:a", 2, &t2.request_hash).is_ok());

    // A ledger that genuinely mixes two provider versions (the provider was replaced after tick 2).
    let mut upgraded = records.clone();
    for r in upgraded.iter_mut().filter(|r| r.tick >= 3) {
        r.provider_version = "2".into();
    }
    assert!(RecordedProvider::new("host:det", upgraded.clone()).lookup(DecisionStage::Goal, "agent:a", 3, &t3_hash).is_err());
    let v2 = RecordedProvider::with_version("host:det", "2", upgraded.clone());
    assert!(v2.lookup(DecisionStage::Goal, "agent:a", 3, &t3_hash).is_ok());
    assert!(v2.lookup(DecisionStage::Goal, "agent:a", 2, &t2.request_hash).unwrap_err().reason.contains("\"2\""));

    // Inside the kernel: both providers refuse the tick-2 goal with REPLAY_MISMATCH and change nothing for agent:a.
    for provider in [named, mixed] {
        let mut k = pkg.instantiate().unwrap();
        k.restore_snapshot(&snap_t1).unwrap();
        let goal_before = k.agents["agent:a"].current_goal.clone();
        let plan_before = k.plans["agent:a"].clone();
        let of_a = |k: &AnimusKernel| k.intents.values().filter(|i| i.agent_id == "agent:a").cloned().collect::<Vec<_>>();
        let intents_before = of_a(&k);
        k.register_decision_provider("host:det", Box::new(provider)).unwrap();
        k.step(2, 100).unwrap();
        let t2_events: Vec<_> = k.filter_events(Some("agent:a"), None).into_iter().filter(|e| e.tick == 2).collect();
        assert_eq!(
            t2_events.iter().map(|e| (e.event_type.as_str(), e.reason_code.as_str(), e.provider.as_deref())).collect::<Vec<_>>(),
            vec![("goal.rejected", "REPLAY_MISMATCH", Some("host:det"))]
        );
        assert_eq!(k.agents["agent:a"].current_goal, goal_before);
        assert_eq!(k.plans["agent:a"], plan_before);
        assert_eq!(of_a(&k), intents_before, "no intent of agent:a is made or changed");
        assert!(k.take_dispatched().iter().all(|i| i.agent_id != "agent:a"), "nothing is dispatched for agent:a");
        assert_ne!(k.state_hash(), live_hash);
    }
    // The version-consistent ledger reaches the live run's hash, as the replay test shows.
    let mut good = pkg.instantiate().unwrap();
    good.restore_snapshot(&snap_t1).unwrap();
    good.register_decision_provider("host:det", Box::new(RecordedProvider::with_version("host:det", recorded_version.as_str(), records))).unwrap();
    for tick in 2..=4 {
        good.step(tick, 100).unwrap();
        commit_all(&mut good, tick);
    }
    assert_eq!(good.state_hash(), live_hash);
}

/// A host provider the test scripts: the plan it gives (its steps and the work it says it spent), the goal it names
/// (none, when `no_goal`), whether it panics, and its version.
struct Scripted {
    name: String,
    version: String,
    steps: Rc<RefCell<Vec<String>>>,
    work: Rc<RefCell<u64>>,
    panics: Rc<RefCell<bool>>,
    no_goal: Rc<RefCell<bool>>,
}

impl animus::decision::DecisionProvider for Scripted {
    fn name(&self) -> &str {
        &self.name
    }
    fn version(&self) -> &str {
        &self.version
    }
    fn select_goal(&mut self, request: &animus::decision::GoalRequest) -> nexus::Result<animus::decision::GoalResult> {
        if *self.panics.borrow() {
            panic!("the host's goal stage broke");
        }
        if *self.no_goal.borrow() {
            return Ok(animus::decision::GoalResult::None);
        }
        Ok(request.candidates.first().map_or(animus::decision::GoalResult::None, |c| animus::decision::GoalResult::Selected(c.goal_id.clone())))
    }
    fn plan(&mut self, request: &animus::decision::PlanRequest) -> nexus::Result<animus::decision::PlanOutcome> {
        if *self.panics.borrow() {
            panic!("the host's plan stage broke");
        }
        Ok(animus::decision::PlanOutcome {
            work: Some(*self.work.borrow()),
            ..animus::decision::PlanOutcome::planned(animus::ActivePlan { goal_id: request.goal.id.clone(), steps: self.steps.borrow().clone(), next_step: 0, cost: 1, dependencies: Default::default(), valid: true })
        })
    }
}

/// The handles a test scripts a [`Scripted`] provider by.
#[derive(Clone)]
struct Script {
    steps: Rc<RefCell<Vec<String>>>,
    work: Rc<RefCell<u64>>,
    panics: Rc<RefCell<bool>>,
    no_goal: Rc<RefCell<bool>>,
}

impl Script {
    fn new() -> Self {
        Script { steps: Rc::new(RefCell::new(vec![])), work: Rc::new(RefCell::new(1)), panics: Rc::new(RefCell::new(false)), no_goal: Rc::new(RefCell::new(false)) }
    }
    fn provider(&self, name: &str, version: &str) -> Box<Scripted> {
        Box::new(Scripted { name: name.into(), version: version.into(), steps: self.steps.clone(), work: self.work.clone(), panics: self.panics.clone(), no_goal: self.no_goal.clone() })
    }
}

/// The package for the plan checks: agent:a guards home through a host provider for both stages; it cannot climb (it
/// lacks the capability), it can only `bar` a door it believes in, and `guard` needs the door barred first.
fn checked_package() -> AgentPackage {
    let mut pkg = package();
    let mut climb = action("action:climb", "home.safe");
    climb.required_capabilities = BTreeSet::from(["climb".to_string()]);
    let mut bar = action("action:bar", "{door}.barred");
    bar.parameters = vec![animus::motivation::ActionParam { name: "door".into(), believed: "door".into(), equals: None, rank_by: None, also: vec![] }];
    let mut guard = action("action:guard", "home.safe");
    guard.preconditions = GoapState::from([("door:front.barred".to_string(), true.into())]);
    pkg.actions = vec![action("action:hunt", "quarry.caught"), guard, climb, bar];
    pkg.agents[0].beliefs = vec![animus::content::InitialBelief { subject: "door:front".into(), predicate: "door".into(), value: true.into(), confidence: 1000 }];
    pkg.agents[1].beliefs = pkg.agents[0].beliefs.clone();
    let mut a = profile("profile:a");
    a.agent = Some("agent:a".into());
    a.goal = Some(stage("host:script", 10));
    a.plan = Some(stage("host:script", 40));
    pkg.decision_profiles = vec![a];
    pkg
}

/// AN-05.T2: "A provider failure or exhausted work budget produces a defined result. It does not commit an invalid
/// decision or prevent unrelated subjects from advancing." Addendum A6.3: "Before a result enters arbitration, validate
/// its schema ... Reject incompatible or stale results." A plan a host provider gives is checked as the kernel would
/// make one: each step must be offered to the subject, within its capabilities, grounded on what it believes, not cooling
/// down, its preconditions met in order, and the plan must reach the goal within the stage's budget. Each defect is a
/// plan.rejected naming it, no plan and no intent; a provider that panics fails its own call and nothing else; a goal
/// stage that names no goal says so. Before, only the goal and the action ids were checked: a plan with a missing
/// capability, an unbelieved binding, a cooling step, or one that did not reach its goal was dispatched, a panic
/// unwound through the kernel, and a goal stage that named nothing left no trace.
#[test]
fn a_host_plan_is_checked_as_the_kernel_would_make_it_and_a_panic_is_contained() {
    let pkg = checked_package();
    let cases: Vec<(&str, Vec<&str>, u64, Option<&str>)> = vec![
        ("the actor lacks the capability", vec!["action:climb"], 1, Some("MISSING_CAPABILITY")),
        ("a door it does not believe in", vec!["action:bar?door=door:back", "action:guard"], 1, Some("UNBELIEVED_BINDING")),
        ("guard before the door is barred", vec!["action:guard"], 1, Some("PRECONDITION")),
        ("barred and never guarded", vec!["action:bar?door=door:front"], 1, Some("GOAL_NOT_REACHED")),
        ("more work than the stage's budget", vec!["action:bar?door=door:front", "action:guard"], 41, Some("BUDGET_EXCEEDED")),
        ("a sound plan", vec!["action:bar?door=door:front", "action:guard"], 40, None),
    ];
    for (what, steps, work, rejected) in cases {
        let script = Script::new();
        *script.steps.borrow_mut() = steps.iter().map(|s| s.to_string()).collect();
        *script.work.borrow_mut() = work;
        let mut k = pkg.instantiate().unwrap();
        k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
        k.step(1, 100).unwrap();
        let sent = k.take_dispatched();
        assert!(sent.iter().any(|i| i.agent_id == "agent:b"), "{what}: agent:b advances");
        match rejected {
            Some(reason) => {
                assert_eq!(decided(&k, "agent:a").last().map(|d| (d.0.as_str(), d.1.as_str())), Some(("plan.rejected", reason)), "{what}");
                assert!(!k.plans.contains_key("agent:a"), "{what}: no plan taken");
                assert!(sent.iter().all(|i| i.agent_id != "agent:a"), "{what}: nothing dispatched");
            }
            None => {
                assert_eq!(k.plans["agent:a"].steps, steps, "{what}");
                assert!(sent.iter().any(|i| i.agent_id == "agent:a" && i.action_type == "action:bar"), "{what}: the first step goes out");
            }
        }
    }

    // A step cooling down after a failure is not taken again from a host either.
    let script = Script::new();
    *script.steps.borrow_mut() = vec!["action:bar?door=door:front".into(), "action:guard".into()];
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    k.failure_cooldowns.insert(("agent:a".into(), "action:bar?door=door:front".into()), 50);
    k.step(1, 100).unwrap();
    assert_eq!(decided(&k, "agent:a").last().map(|d| d.1.clone()), Some("COOLING_DOWN".to_string()));

    // A provider that panics: its call fails with a defined result, and the other subject goes on.
    let script = Script::new();
    *script.panics.borrow_mut() = true;
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(decided(&k, "agent:a"), vec![("goal.rejected".into(), "PROVIDER_FAILED".into(), Some("host:script".into()), None)]);
    assert!(k.take_dispatched().iter().any(|i| i.agent_id == "agent:b"));
    assert_eq!(k.decision_records().len(), 1, "the failed call is recorded");

    // A goal stage that names no goal says so.
    let script = Script::new();
    *script.no_goal.borrow_mut() = true;
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(decided(&k, "agent:a"), vec![("goal.rejected".into(), "NO_GOAL".into(), Some("host:script".into()), None)]);
}

/// AN-04.T2: "Two subjects can use different approved decision providers and budgets in one session." Addendum A6.1:
/// "Register a provider descriptor with implementation ID, version ... Reject an incompatible required stage." A profile
/// stage that names the provider version it is approved for is decided only by that version: another version of the
/// provider leaves the subject undecided with goal.rejected PROVIDER_VERSION, and the reference provider is version 0.
/// Each recorded call carries the provider's version and its job (A12).
#[test]
fn a_stage_is_decided_only_by_the_provider_version_it_is_approved_for() {
    let mut pkg = checked_package();
    for p in pkg.decision_profiles.iter_mut() {
        for s in p.goal.iter_mut().chain(p.plan.iter_mut()) {
            s.version = Some("2".into());
        }
    }
    let script = Script::new();
    *script.steps.borrow_mut() = vec!["action:bar?door=door:front".into(), "action:guard".into()];
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(decided(&k, "agent:a"), vec![("goal.rejected".into(), "PROVIDER_VERSION".into(), Some("host:script".into()), None)]);
    assert!(k.decision_records().is_empty(), "the unapproved provider was never asked");

    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "2")).unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.plans["agent:a"].steps.len(), 2, "the approved version decides");
    let records = k.decision_records();
    assert_eq!(records.iter().map(|r| (r.provider_version.as_str(), r.job_id.as_str())).collect::<Vec<_>>(), [("2", "agent:a@1/goal"), ("2", "agent:a@1/plan")]);
    let again = animus::decision::DecisionRecord::from_value(&records[0].to_value()).unwrap();
    assert_eq!(&again, &records[0], "the version and the job travel with the record");
}

// These ledger proofs require one evaluation opportunity per participating actor at each logical boundary;
// they are not overload fixtures. Use exactly one unit per actor for each such boundary.
fn step_ledger_fixture(kernel: &mut animus::kernel::AnimusKernel, target: i64) {
    for tick in (kernel.tick() + 1)..=target {
        assert_eq!(kernel.step(tick, kernel.agents.len()).unwrap(), tick);
    }
}

/// AN-05.T3: "Provisional decisions can be aborted without residual changes. Recorded inputs and results permit replay as
/// specified." A cycle decided by a host provider inside a decision transaction is aborted with nothing of it left: no
/// goal, plan, intent or recorded call, the state hash as before. The record is bounded (spec 19): past
/// `MAX_DECISION_RECORDS` the oldest goes with one decision.record_dropped event, and a host takes the records as they
/// come. Before, the abort was shown only on the reference path, and the records grew without bound.
#[test]
fn a_host_decided_cycle_aborts_without_residue_and_the_record_is_bounded() {
    let pkg = checked_package();
    let script = Script::new();
    *script.steps.borrow_mut() = vec!["action:bar?door=door:front".into(), "action:guard".into()];
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    let before = k.state_hash();
    k.prepare_provisional("tx:1").unwrap();
    k.step(1, 100).unwrap();
    assert!(k.plans.contains_key("agent:a") && !k.decision_records().is_empty() && !k.outstanding_intents().is_empty());
    k.abort_provisional("tx:1").unwrap();
    assert_eq!(k.state_hash(), before, "nothing of the cycle is left");
    assert!(k.plans.is_empty() && k.decision_records().is_empty() && k.outstanding_intents().is_empty());
    assert!(k.agents["agent:a"].current_goal.is_none());

    // Bounded: a host that never takes them keeps the newest MAX_DECISION_RECORDS.
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    *script.no_goal.borrow_mut() = true;
    let max = animus::kernel::MAX_DECISION_RECORDS as i64;
    step_ledger_fixture(&mut k, max + 2);
    assert_eq!(k.decision_records().len() as i64, max);
    assert_eq!(k.decision_records()[0].job_id, "agent:a@3/goal", "the two oldest went");
    assert_eq!(k.filter_events(None, Some(event::DECISION_RECORD_DROPPED)).len(), 2);
    let taken = k.take_decision_records();
    assert_eq!(taken.len() as i64, max);
    assert!(k.decision_records().is_empty());
}

/// BA-CAR-001 AN-11.T4 ("The field inventory and round-trip tests cover all state identified as behaviorally relevant")
/// and addendum A12 ("Extend the base checkpoint with ... accepted result ledger"): the record of what the host's
/// providers answered is saved with the kernel and given back by a restore into a new kernel, and the restored kernel
/// goes on with it as the saved one does: at the bound it drops the same oldest records with the same
/// decision.record_dropped events, and a host that takes the records takes the same ones. Before, the record was not
/// in the snapshot, so a restored kernel started it empty, dropped nothing at the bound, and a host taking the
/// records after a load lost the calls made before the save.
#[test]
fn the_accepted_result_ledger_survives_a_restore_and_the_bound_drops_from_it_as_before() {
    let pkg = checked_package();
    let script = Script::new();
    *script.no_goal.borrow_mut() = true;
    let max = animus::kernel::MAX_DECISION_RECORDS as i64;
    let mut k = pkg.instantiate().unwrap();
    k.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    // One goal-stage call a tick, none dropped yet: the ledger is full.
    step_ledger_fixture(&mut k, max);
    assert_eq!(k.decision_records().len() as i64, max);
    assert!(k.filter_events(None, Some(event::DECISION_RECORD_DROPPED)).is_empty());
    let snapshot = k.export_snapshot();
    let mut r = pkg.instantiate().unwrap();
    r.restore_snapshot(&snapshot).unwrap();
    r.register_decision_provider("host:script", script.provider("host:script", "1")).unwrap();
    assert_eq!(r.decision_records(), k.decision_records(), "the ledger comes back as saved");
    assert_eq!(r.state_hash(), k.state_hash());
    for kx in [&mut k, &mut r] {
        step_ledger_fixture(kx, max + 2);
    }
    let dropped = |kx: &animus::kernel::AnimusKernel| kx.filter_events(None, Some(event::DECISION_RECORD_DROPPED)).iter().map(|e| (e.tick, e.correlation_id.clone())).collect::<Vec<_>>();
    assert_eq!(dropped(&r), vec![(max + 1, "agent:a@1/goal".to_string()), (max + 2, "agent:a@2/goal".to_string())], "the restored kernel drops the two oldest at the bound");
    assert_eq!(dropped(&r), dropped(&k));
    assert_eq!(r.decision_records(), k.decision_records());
    assert_eq!(r.state_hash(), k.state_hash());
    assert_eq!(r.take_decision_records(), k.take_decision_records(), "a host takes the same records from either");
}

/// BA-CAR-002 SYS-R03.T3 ("A recorded external answer is consumed exactly once by replay"); NEXUS §19 ("Do not
/// reuse a result for a different request or binding"); ANIMUS Addendum A12. Each `DecisionRecord` in a
/// `RecordedProvider` is consumed at most once: a second lookup of an already-consumed answer fails with
/// `ReplayMismatch`, failed lookups consume nothing, and unconsumed recorded answers are reported on both
/// `RecordedProvider` and `AnimusKernel::unconsumed_decision_records()`.
#[test]
fn sys_r03_t3_recorded_provider_consumes_each_answer_exactly_once_and_reports_unconsumed_records() {
    use animus::decision::{DecisionStage, RecordedProvider};
    let mut pkg = package();
    let mut ext = profile("profile:ext");
    ext.agent = Some("agent:a".into());
    ext.goal = Some(stage("host:det", 10));
    ext.plan = Some(stage("host:det", 50));
    pkg.decision_profiles = vec![ext];

    let live_calls = Rc::new(RefCell::new(0usize));
    let mut live = pkg.instantiate().unwrap();
    live.register_decision_provider("host:det", Box::new(DeterministicExternal { name: "host:det".into(), calls: Rc::clone(&live_calls) })).unwrap();
    live.step(1, 100).unwrap();
    commit_all(&mut live, 1);
    let snap_t1 = live.export_snapshot();
    let t1_count = live.decision_records().len();
    for tick in 2..=3 {
        live.step(tick, 100).unwrap();
        commit_all(&mut live, tick);
    }
    let live_hash_t3 = live.state_hash();
    let post_t1_records = live.decision_records()[t1_count..].to_vec();
    assert!(post_t1_records.len() >= 2, "expected multiple recorded answers for ticks 2..=3: {post_t1_records:?}");

    // 1. Direct RecordedProvider single-use consumption and unconsumed reporting.
    let provider = RecordedProvider::new("host:det", post_t1_records.clone());
    assert_eq!(provider.consumed_count(), 0);
    assert!(!provider.all_consumed());
    assert_eq!(provider.unconsumed_records().len(), post_t1_records.len());
    assert_eq!(provider.verify_all_consumed().unwrap_err().len(), post_t1_records.len());
    let first = &post_t1_records[0];
    // Failed lookup (wrong agent metadata) must NOT consume the record.
    assert!(provider.lookup(first.stage, "agent:wrong", first.tick, &first.request_hash).is_err());
    assert_eq!(provider.consumed_count(), 0, "a failed lookup must not consume a record");
    // First valid lookup succeeds and consumes the record once.
    let got = provider.lookup(first.stage, &first.agent_id, first.tick, &first.request_hash).unwrap();
    assert_eq!(got.job_id, first.job_id);
    assert_eq!(provider.consumed_count(), 1);
    assert_eq!(provider.unconsumed_records().len(), post_t1_records.len() - 1);
    // Second lookup of the exact same record fails with ReplayMismatch.
    let dup_err = provider.lookup(first.stage, &first.agent_id, first.tick, &first.request_hash).unwrap_err();
    assert!(dup_err.reason.contains("already been consumed"), "expected already-consumed ReplayMismatch, got: {dup_err}");
    assert_eq!(provider.consumed_count(), 1);
    // Consuming the rest empties unconsumed_records and satisfies verify_all_consumed.
    for rec in &post_t1_records[1..] {
        provider.lookup(rec.stage, &rec.agent_id, rec.tick, &rec.request_hash).unwrap();
    }
    assert!(provider.all_consumed());
    assert!(provider.unconsumed_records().is_empty());
    assert!(provider.verify_all_consumed().is_ok());

    // Two genuinely identical recorded entries are consumed one by one, and a third lookup is ReplayMismatch.
    let doubled = RecordedProvider::new("host:det", vec![first.clone(), first.clone()]);
    assert!(doubled.lookup(first.stage, &first.agent_id, first.tick, &first.request_hash).is_ok());
    assert_eq!(doubled.unconsumed_records_for_tick(first.tick).len(), 1);
    assert!(doubled.lookup(first.stage, &first.agent_id, first.tick, &first.request_hash).is_ok());
    assert!(doubled.all_consumed());
    let third = doubled.lookup(first.stage, &first.agent_id, first.tick, &first.request_hash).unwrap_err();
    assert!(third.reason.contains("already been consumed"), "{third}");

    // 2. Exact integrated replay through AnimusKernel consumes every recorded answer once (zero unconsumed).
    let mut replay = pkg.instantiate().unwrap();
    replay.restore_snapshot(&snap_t1).unwrap();
    replay.register_decision_provider("host:det", Box::new(RecordedProvider::new("host:det", post_t1_records.clone()))).unwrap();
    for tick in 2..=3 {
        replay.step(tick, 100).unwrap();
        commit_all(&mut replay, tick);
    }
    assert_eq!(replay.state_hash(), live_hash_t3);
    assert!(replay.unconsumed_decision_records().is_empty(), "exact replay leaves zero unconsumed answers");

    // 3. Injected extra unused record is detected and reported by AnimusKernel::unconsumed_decision_records().
    let mut with_extra = post_t1_records.clone();
    let mut extra = first.clone();
    extra.tick = 99;
    extra.job_id = animus::decision::job_id(&extra.agent_id, 99, extra.stage);
    with_extra.push(extra.clone());
    let mut replay_extra = pkg.instantiate().unwrap();
    replay_extra.restore_snapshot(&snap_t1).unwrap();
    replay_extra.register_decision_provider("host:det", Box::new(RecordedProvider::new("host:det", with_extra))).unwrap();
    for tick in 2..=3 {
        replay_extra.step(tick, 100).unwrap();
        commit_all(&mut replay_extra, tick);
    }
    let leftover = replay_extra.unconsumed_decision_records();
    assert_eq!(leftover.get("host:det").map(|v| v.as_slice()), Some(std::slice::from_ref(&extra)), "extra unconsumed answer must be reported: {leftover:?}");

    // 4. Inside the kernel, attempting to reuse an already-consumed record produces goal.rejected REPLAY_MISMATCH
    // with zero mutation to agent:a's goal, plan, or dispatched intents.
    let pre_consumed = RecordedProvider::new("host:det", post_t1_records.clone());
    let t2_goal = post_t1_records.iter().find(|r| r.tick == 2 && r.stage == DecisionStage::Goal).unwrap();
    pre_consumed.lookup(DecisionStage::Goal, &t2_goal.agent_id, 2, &t2_goal.request_hash).unwrap();
    let mut reuse = pkg.instantiate().unwrap();
    reuse.restore_snapshot(&snap_t1).unwrap();
    let goal_before = reuse.agents["agent:a"].current_goal.clone();
    let plan_before = reuse.plans["agent:a"].clone();
    reuse.register_decision_provider("host:det", Box::new(pre_consumed)).unwrap();
    reuse.step(2, 100).unwrap();
    let t2_events: Vec<_> = reuse.filter_events(Some("agent:a"), None).into_iter().filter(|e| e.tick == 2).collect();
    assert_eq!(
        t2_events.iter().map(|e| (e.event_type.as_str(), e.reason_code.as_str(), e.provider.as_deref())).collect::<Vec<_>>(),
        vec![("goal.rejected", "REPLAY_MISMATCH", Some("host:det"))]
    );
    assert_eq!(reuse.agents["agent:a"].current_goal, goal_before);
    assert_eq!(reuse.plans["agent:a"], plan_before);
    assert!(reuse.take_dispatched().iter().all(|i| i.agent_id != "agent:a"));

    // 5. Provisional abort (I-08) releases provisional consumptions so the retried tick consumes each answer once
    // and commits identically; committing finalizes the consumption permanently.
    let mut aborted = pkg.instantiate().unwrap();
    aborted.restore_snapshot(&snap_t1).unwrap();
    aborted.register_decision_provider("host:det", Box::new(RecordedProvider::new("host:det", post_t1_records.clone()))).unwrap();
    aborted.prepare_provisional("tx:fail").unwrap();
    aborted.step(2, 100).unwrap();
    aborted.abort_provisional("tx:fail").unwrap();
    // Retry tick 2 and continue through tick 3 inside committed transactions.
    for tick in 2..=3 {
        let tx = format!("tx:ok:{tick}");
        aborted.prepare_provisional(&tx).unwrap();
        aborted.step(tick, 100).unwrap();
        aborted.commit_provisional(&tx).unwrap();
        commit_all(&mut aborted, tick);
    }
    assert_eq!(aborted.state_hash(), live_hash_t3, "aborted-then-retried replay matches live run");
    assert!(aborted.unconsumed_decision_records().is_empty(), "every recorded answer consumed once after retry");
}
