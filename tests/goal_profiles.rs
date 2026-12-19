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
        desired_state: GoapState::from([(fact.into(), true.into())]),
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
        predicted_effects: GoapState::from([(fact.into(), true.into())]),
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
    let a_hunt = k.goal_choices("agent:a").into_iter().find(|c| c.goal_id == "goal:hunt").unwrap();
    assert_eq!(a_hunt.utility, 100 + 800 + 200);
    assert!(a_hunt.terms.contains(&("belief:quarry.worth".to_string(), Some(200))));
    let b_hunt = k.goal_choices("agent:b").into_iter().find(|c| c.goal_id == "goal:hunt").unwrap();
    assert!(b_hunt.terms.contains(&("belief:quarry.worth".to_string(), None)), "an unknown belief is reported as unknown");
    assert!(!k.goal_choices("agent:b").iter().find(|c| c.goal_id == "goal:avenge").unwrap().eligible);
}

#[test]
fn an_eligibility_belief_opens_a_goal_and_profiles_limit_goals() {
    let mut k = world();
    observe(&mut k, "agent:b", "agent:b", "insulted_by_quarry", true.into());
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:b"].current_goal.as_deref(), Some("goal:avenge"));
    assert_eq!(k.agents["agent:c"].current_goal.as_deref(), Some("goal:guard"));
    assert_eq!(k.goal_choices("agent:c").len(), 1, "a keeper considers only its profile's goals");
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
        repeat: Default::default(),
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
    assert!(k.goal_choices("agent:fasting").iter().all(|c| c.goal_id != "goal:eat"), "it is not even a candidate");
    assert!(k.filter_events(Some("agent:fasting"), None).iter().all(|e| e.correlation_id != "goal:eat"));
}

/// tw 408 (ANIMUS §9.2 "Each goal definition must include ... completion predicate, and retry policy"):
/// `completion_predicate` is evaluated separately from planning `desired_state`, round-trips through
/// AgentPackage JSON and vocabulary references, and goal `retry_policy` enforces backoff and max_retries.
#[test]
fn goal_completion_predicate_and_retry_policy_govern_completion_and_retries() {
    use animus::motivation::RetryPolicy;
    use animus::vocabulary::event;

    // 1. Package JSON round-trip and vocabulary reference extraction for completion_predicate & retry_policy.
    let mut pkg = AgentPackage::new("pkg:goal-fields", "1.0.0", 7);
    let mut g_main = goal("goal:deliver", "parcel.staged");
    g_main.priority_class = 10;
    g_main.interruptible = false;
    let mut g_fallback = goal("goal:rest", "agent.rested");
    g_fallback.priority_class = 1;
    pkg.goals = vec![g_main, g_fallback];
    pkg.actions = vec![action("action:stage", "parcel.staged"), action("action:rest", "agent.rested")];
    pkg.goal_completion_predicates.insert("goal:deliver".into(), GoapState::from([("parcel.signed".into(), true.into())]));
    pkg.goal_retry_policies.insert("goal:deliver".into(), RetryPolicy { max_retries: 2, backoff_ticks: 2 });
    pkg.agents.push(animus::content::AgentSpec {
        id: "agent:courier".into(),
        archetype: "courier".into(),
        location: None,
        needs: Default::default(),
        capabilities: Default::default(),
        memberships: Default::default(),
        preferences: Default::default(),
        beliefs: vec![],
    });
    assert!(pkg.validate().iter().all(|i| !i.error), "{:?}", pkg.validate());
    let encoded = pkg.to_value();
    let deliver_json = encoded
        .get("goals")
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .find(|g| g.get("id").and_then(Value::as_str) == Some("goal:deliver"))
        .unwrap();
    assert!(deliver_json.get("completion_predicate").is_some());
    assert!(deliver_json.get("retry_policy").is_some());
    let decoded = AgentPackage::from_value(&encoded).unwrap();
    assert_eq!(decoded.goal_completion_predicates, pkg.goal_completion_predicates);
    assert_eq!(decoded.goal_retry_policies, pkg.goal_retry_policies);
    assert!(
        decoded.references().iter().any(|r| r.id == "signed" && r.at == "goals/goal:deliver"),
        "completion_predicate predicates must appear in AgentPackage::references()"
    );

    // 2. Separate completion_predicate: desired_state satisfied does NOT complete goal until completion_predicate holds.
    let mut k = decoded.instantiate().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.agents["agent:courier"].current_goal.as_deref(), Some("goal:deliver"));
    let sent = k.take_dispatched();
    assert_eq!(sent.len(), 1);
    k.apply_outcome(animus::types::ActionOutcome {
        intent_id: sent[0].intent_id.clone(),
        outcome_id: "o1".into(),
        status: animus::types::IntentStatus::Committed,
        completion_tick: 1,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "OK".into(),
    })
    .unwrap();
    // Planning desired_state is true, but completion_predicate (parcel.signed) is NOT true yet!
    observe(&mut k, "agent:courier", "parcel", "staged", true.into());
    // Add an urgent competing goal to prove the uninterruptible goal stays held until completion_predicate is met.
    let mut g_urgent = goal("goal:urgent", "alarm.answered");
    g_urgent.priority_class = 50;
    k.goals.push(g_urgent);
    k.step(2, 10).unwrap();
    assert_eq!(
        k.agents["agent:courier"].current_goal.as_deref(),
        Some("goal:deliver"),
        "uninterruptible goal stays held while completion_predicate is false even if desired_state holds"
    );
    // Once completion_predicate holds, the goal is complete and releases the held goal!
    observe(&mut k, "agent:courier", "parcel", "signed", true.into());
    k.step(3, 10).unwrap();
    assert_eq!(
        k.agents["agent:courier"].current_goal.as_deref(),
        Some("goal:urgent"),
        "once completion_predicate holds, the held goal completes and releases the actor"
    );

    // 3. Goal retry_policy: infeasible goal backs off, retries after backoff_ticks, and exhausts at max_retries.
    let mut k2 = AnimusKernel::new(KernelConfig::new("goal-retry", 1));
    let mut g_hard = goal("goal:hard", "impossible.fact");
    g_hard.priority_class = 10;
    let mut g_easy = goal("goal:easy", "easy.fact");
    g_easy.priority_class = 1;
    k2.goals = vec![g_hard, g_easy];
    k2.actions = vec![action("action:easy", "easy.fact")];
    k2.set_goal_retry_policy("goal:hard", RetryPolicy { max_retries: 2, backoff_ticks: 2 });
    k2.create_agent(AgentRecord::new("agent:r", "worker")).unwrap();
    k2.start().unwrap();

    // Tick 1: selects goal:hard, planner proves infeasible -> failure #1, backs off until tick 3 (tick 2 selects goal:easy).
    k2.step(1, 10).unwrap();
    assert_eq!(k2.agents["agent:r"].current_goal.as_deref(), Some("goal:hard"));
    k2.step(2, 10).unwrap();
    assert_eq!(k2.agents["agent:r"].current_goal.as_deref(), Some("goal:easy"), "during backoff goal:hard is skipped for goal:easy");
    // Settle easy intent so tick 3 can retry goal:hard.
    for i in k2.take_dispatched() {
        k2.apply_outcome(animus::types::ActionOutcome {
            intent_id: i.intent_id,
            outcome_id: "oe1".into(),
            status: animus::types::IntentStatus::Committed,
            completion_tick: 2,
            effects: Value::Null,
            event_refs: vec![],
            reason_code: "OK".into(),
        })
        .unwrap();
    }
    // Tick 3: backoff expired -> retries goal:hard -> fails #2 -> max_retries (2) exhausted!
    k2.step(3, 10).unwrap();
    assert_eq!(k2.agents["agent:r"].current_goal.as_deref(), Some("goal:hard"));
    assert!(
        k2.filter_events(Some("agent:r"), Some(event::GOAL_REJECTED)).iter().any(|e| e.reason_code == "RETRY_EXHAUSTED"),
        "exhausting goal max_retries must record RETRY_EXHAUSTED"
    );
    // Survives snapshot save/restore and never selects goal:hard again even after backoff passes!
    let snap = k2.export_snapshot();
    let mut r2 = AnimusKernel::new(KernelConfig::new("goal-retry", 1));
    r2.goals = k2.goals.clone();
    r2.actions = k2.actions.clone();
    r2.set_goal_retry_policy("goal:hard", RetryPolicy { max_retries: 2, backoff_ticks: 2 });
    r2.start().unwrap();
    r2.restore_snapshot(&snap).unwrap();
    assert_eq!(r2.state_hash(), k2.state_hash());
    for t in 4..=8 {
        r2.step(t, 10).unwrap();
        assert_eq!(r2.agents["agent:r"].current_goal.as_deref(), Some("goal:easy"), "exhausted goal:hard must stay excluded at tick {t}");
        for i in r2.take_dispatched() {
            r2.apply_outcome(animus::types::ActionOutcome {
                intent_id: i.intent_id,
                outcome_id: format!("oe{t}"),
                status: animus::types::IntentStatus::Committed,
                completion_tick: t,
                effects: Value::Null,
                event_refs: vec![],
                reason_code: "OK".into(),
            })
            .unwrap();
        }
    }
}
