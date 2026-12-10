//! Per-archetype goals and actions, belief eligibility, and utility from weighted inputs (spec 9.2, A6.1).

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, ArchetypeProfile, GoalDef, UtilityInput, UtilityTerm};
use animus::types::AgentRecord;
use animus::AgentPackage;
use nexus::Value;
use animus::GoapState;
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

fn action(id: &str, fact: &str) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([(fact.to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    }
}

fn observe(k: &mut AnimusKernel, who: &str, subject: &str, predicate: &str, value: Value) {
    k.push_observation(Observation { recipient: who.into(), subject: subject.into(), predicate: predicate.into(), value, tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
}

fn world() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("profiles", 4));
    let mut hunter = goal("goal:hunt", "quarry.caught");
    // Wanting to hunt rises with the agent's aggression and with how much it believes the quarry is worth.
    hunter.terms = vec![
        UtilityTerm { input: UtilityInput::Preference("aggression".into()), weight: 1000 },
        UtilityTerm { input: UtilityInput::Belief("quarry.worth".into()), weight: 500 },
    ];
    let mut guard = goal("goal:guard", "home.safe");
    guard.terms = vec![UtilityTerm { input: UtilityInput::Preference("caution".into()), weight: 1000 }];
    let mut avenge = goal("goal:avenge", "insult.answered");
    avenge.urgency = 5000;
    avenge.eligibility = GoapState::from([("agent:b.insulted_by_quarry".into(), true.into())]);
    k.goals = vec![hunter, guard, avenge];
    k.actions = vec![action("action:hunt", "quarry.caught"), action("action:guard", "home.safe"), action("action:answer", "insult.answered")];
    k.profiles.insert("archetype:soldier".into(), ArchetypeProfile { id: "archetype:soldier".into(), goals: vec!["goal:hunt".into(), "goal:guard".into(), "goal:avenge".into()], actions: vec![] });
    k.profiles.insert("archetype:keeper".into(), ArchetypeProfile { id: "archetype:keeper".into(), goals: vec!["goal:guard".into()], actions: vec!["action:guard".into()] });
    let mut a = AgentRecord::new("agent:a", "archetype:soldier");
    a.preferences.insert("aggression".into(), 800);
    a.preferences.insert("caution".into(), 200);
    let mut b = AgentRecord::new("agent:b", "archetype:soldier");
    b.preferences.insert("aggression".into(), 100);
    b.preferences.insert("caution".into(), 900);
    k.create_agent(a).unwrap();
    k.create_agent(b).unwrap();
    k.create_agent(AgentRecord::new("agent:c", "archetype:keeper")).unwrap();
    observe(&mut k, "agent:a", "quarry", "worth", 400.into());
    k
}

#[test]
fn preferences_and_beliefs_drive_different_choices_and_the_trace_says_why() {
    let mut k = world();
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:hunt"));
    assert_eq!(k.agents["agent:b"].current_goal.as_deref(), Some("goal:guard"));
    let a_hunt = k.goal_choices["agent:a"].iter().find(|c| c.goal_id == "goal:hunt").unwrap();
    assert_eq!(a_hunt.utility, 100 + 800 + 200);
    assert!(a_hunt.terms.contains(&("belief:quarry.worth".to_string(), Some(200))));
    let b_hunt = k.goal_choices["agent:b"].iter().find(|c| c.goal_id == "goal:hunt").unwrap();
    assert!(b_hunt.terms.contains(&("belief:quarry.worth".to_string(), None)), "an unknown belief is reported as unknown");
    assert!(!k.goal_choices["agent:b"].iter().find(|c| c.goal_id == "goal:avenge").unwrap().eligible);
}

#[test]
fn an_eligibility_belief_opens_a_goal_and_profiles_limit_goals() {
    let mut k = world();
    observe(&mut k, "agent:b", "agent:b", "insulted_by_quarry", true.into());
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:b"].current_goal.as_deref(), Some("goal:avenge"));
    assert_eq!(k.agents["agent:c"].current_goal.as_deref(), Some("goal:guard"));
    assert_eq!(k.goal_choices["agent:c"].len(), 1, "a keeper considers only its profile's goals");
    k.profile_overrides.insert("agent:c".into(), "archetype:soldier".into());
    assert_eq!(k.profile_for("agent:c").0.len(), 3, "a per-agent override replaces the archetype's profile");
}

#[test]
fn goals_profiles_and_overrides_survive_the_package_format() {
    let k = world();
    let mut pkg = AgentPackage::new("pkg", "1", 4);
    pkg.goals = k.goals.clone();
    pkg.actions = k.actions.clone();
    pkg.profiles = k.profiles.values().cloned().collect();
    pkg.profile_overrides.insert("agent:x".into(), "archetype:none".into());
    pkg.perception_rules.push(animus::PerceptionRule {
        id: "perception:seen".into(),
        event_type: "example:seen".into(),
        subject: animus::PerceptionSource::Payload("who".into()),
        predicate: animus::PerceptionSource::Literal("seen_at".into()),
        value: animus::PerceptionSource::Payload("where".into()),
        confidence: 800,
        confidence_from: Some("sure".into()),
        recipients: animus::PerceptionRecipients::Payload("witnesses".into()),
        expires_after: Some(4),
        evidence_fields: vec!["event_id".into()],
    });
    let back = AgentPackage::from_value(&pkg.to_value()).unwrap();
    assert_eq!(back, pkg);
    let issues = back.validate();
    assert!(issues.iter().any(|i| i.error && i.path.starts_with("profile_overrides/agent:x")), "{issues:?}");
    // A package without the newer fields keeps the same shape, so packages written before them keep their hash.
    let plain = AgentPackage::new("pkg", "1", 4).to_value();
    assert!(plain.get("profiles").is_none() && plain.get("profile_overrides").is_none() && plain.get("perception_rules").is_none());
    assert!(goal("g", "x").to_value().get("terms").is_none() && action("a", "x").to_value().get("parameters").is_none());
}

/// AN-04.T1: "A subject cannot select a goal excluded by its profile, even when the need threshold is met." Two
/// subjects with the same need over the threshold of a goal that would win on utility: the one whose profile excludes it
/// selects the other goal, and its events never name the excluded one; the one whose profile admits it selects it.
#[test]
fn an_excluded_goal_is_not_selected_even_with_its_need_over_the_threshold() {
    let mut k = AnimusKernel::new(KernelConfig::new("excluded", 4));
    let mut eat = goal("goal:eat", "belly.full");
    eat.urgency = 9000;
    eat.need_trigger = Some(("hunger".into(), 400));
    let idle = goal("goal:idle", "time.passed");
    k.goals = vec![eat, idle];
    k.actions = vec![action("action:eat", "belly.full"), action("action:idle", "time.passed")];
    k.profiles.insert("faster".into(), ArchetypeProfile { id: "faster".into(), goals: vec!["goal:idle".into()], actions: vec![] });
    for (id, archetype) in [("agent:fasting", "faster"), ("agent:eating", "eater")] {
        let mut a = AgentRecord::new(id, archetype);
        a.needs.insert("hunger".into(), 900);
        k.create_agent(a).unwrap();
    }
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:eating"].current_goal.as_deref(), Some("goal:eat"), "the need is over the threshold and the goal wins on utility");
    assert_eq!(k.agents["agent:fasting"].current_goal.as_deref(), Some("goal:idle"), "the profile excludes it");
    assert!(k.goal_choices["agent:fasting"].iter().all(|c| c.goal_id != "goal:eat"), "it is not even a candidate");
    assert!(k.filter_events(Some("agent:fasting"), None).iter().all(|e| e.correlation_id != "goal:eat"));
}
