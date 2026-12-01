//! Failure cooldowns (spec 9 goal selection, 10.3 replanning): an action that fails on some targets is left out of
//! the agent's plans for a while, so the agent tries something else instead of repeating what the owner refused.
//! When the cooldown ends, the agent may try it again.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
use nexus::Value;
use oracle::algorithms::GoapState;
use std::collections::BTreeSet;

fn believe(k: &mut AnimusKernel, subject: &str) {
    k.push_observation(Observation { recipient: "agent:1".into(), subject: subject.into(), predicate: "restless".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
}

fn kernel(cooldown: i64) -> AnimusKernel {
    let mut cfg = KernelConfig::new("cooldown", 3);
    cfg.failure_cooldown_ticks = cooldown;
    let mut k = AnimusKernel::new(cfg);
    k.create_agent(AgentRecord::new("agent:1", "keeper")).unwrap();
    k.goals.push(GoalDef {
        id: "goal:quiet".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("town.quiet".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: Default::default(),
        terms: vec![],
    });
    k.actions = vec![AgentActionDef {
        id: "action:calm".into(),
        preconditions: GoapState::from([("{target}.restless".into(), true.into())]),
        predicted_effects: GoapState::from([("town.quiet".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "restless".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    }];
    believe(&mut k, "place:a");
    believe(&mut k, "place:b");
    k.start().unwrap();
    k
}

/// Steps one tick; the agent's dispatched target, which the owner then refuses.
fn refused_target(k: &mut AnimusKernel, tick: i64) -> Option<String> {
    k.step(tick, 10).unwrap();
    let sent = k.take_dispatched();
    let i = sent.first()?;
    k.apply_outcome(ActionOutcome { intent_id: i.intent_id.clone(), outcome_id: format!("o{tick}"), status: IntentStatus::Failed, completion_tick: tick, effects: Value::Null, event_refs: vec![], reason_code: "REFUSED".into() }).unwrap();
    i.parameters.get("target").and_then(Value::as_str).map(str::to_string)
}

#[test]
fn a_refused_target_is_left_alone_until_the_cooldown_ends() {
    let mut k = kernel(3);
    let tried: Vec<Option<String>> = (1..=6).map(|t| refused_target(&mut k, t)).collect();
    let a = Some("place:a".to_string());
    let b = Some("place:b".to_string());
    // a fails at 1 (cooling until 4), b fails at 2 (until 5), nothing at 3, a again at 4, b at 5, nothing at 6.
    assert_eq!(tried, vec![a.clone(), b.clone(), None, a, b, None], "{:?}", k.failure_cooldowns);
}

#[test]
fn without_a_cooldown_the_agent_repeats_itself() {
    let mut k = kernel(0);
    let tried: Vec<Option<String>> = (1..=3).map(|t| refused_target(&mut k, t)).collect();
    assert!(tried.iter().all(|t| t.as_deref() == Some("place:a")), "{tried:?}");
}

#[test]
fn candidates_can_be_ranked_by_a_believed_number() {
    let mut k = kernel(3);
    if let Some(a) = k.actions.first_mut() {
        a.parameters[0].rank_by = Some("unrest".into());
    }
    for (place, unrest) in [("place:a", 2), ("place:b", 7)] {
        k.push_observation(Observation { recipient: "agent:1".into(), subject: place.into(), predicate: "unrest".into(), value: unrest.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    }
    // The most unruly first, then the other once that one is refused.
    let tried: Vec<Option<String>> = (1..=2).map(|t| refused_target(&mut k, t)).collect();
    assert_eq!(tried, vec![Some("place:b".to_string()), Some("place:a".to_string())]);
    let a = k.actions[0].clone();
    assert_eq!(animus::motivation::AgentActionDef::from_value(&a.to_value()).unwrap(), a, "rank_by survives the package format");
}

#[test]
fn an_action_may_set_its_own_cooldown() {
    // The package default is 3, but this action's own cooldown is 1: refused at 1, it may try the same target at 2.
    let mut k = kernel(3);
    k.action_failure_cooldowns.insert("action:calm".into(), 1);
    let tried: Vec<Option<String>> = (1..=3).map(|t| refused_target(&mut k, t)).collect();
    assert_eq!(tried, vec![Some("place:a".to_string()), Some("place:a".to_string()), Some("place:a".to_string())], "a cooldown of 1 frees the target the next tick");
}

#[test]
fn a_cooldown_survives_a_snapshot() {
    let mut k = kernel(3);
    assert_eq!(refused_target(&mut k, 1).as_deref(), Some("place:a"));
    let snap = k.export_snapshot();
    let mut restored = kernel(3);
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.failure_cooldowns, k.failure_cooldowns);
    // Both go on the same way: the cooled target is avoided after the load too.
    assert_eq!(refused_target(&mut restored, 2), refused_target(&mut k, 2));
    assert_eq!(restored.export_snapshot(), k.export_snapshot());
}
