//! A goal no plan reaches does not stop its actor (spec 9.2: "failure cooldowns"; 13): it is set aside until the actor
//! believes something else, the actor turns to its next goal, and nothing is searched again while nothing changes.

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::GoapState;
use nexus::{Tick, Value};

fn goal(id: &str, class: i64, wants: &str) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: class as _,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([(wants.into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    }
}

fn action(id: &str, gives: &str, on: Option<(&str, &str)>) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([(gives.into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: Default::default(),
        required_reservations: vec![],
        interruptible: true,
        parameters: on.map(|(name, believed)| ActionParam { name: name.into(), believed: believed.into(), equals: Some(true.into()), rank_by: None, also: vec![] }).into_iter().collect(),
    }
}

/// Somebody with a score to settle, whenever the one who wronged them comes by, and a living to earn.
fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("grudge", 1));
    k.goals = vec![goal("goal:get_even", 2, "agent.even"), goal("goal:earn", 1, "agent.paid")];
    k.actions = vec![action("confront", "agent.even", Some(("rival", "here"))), action("work", "agent.paid", None)];
    k.create_agent(AgentRecord::new("agent:a", "worker")).unwrap();
    k
}

fn here(rival: &str, tick: Tick) -> Observation {
    Observation { recipient: "agent:a".into(), subject: rival.into(), predicate: "here".into(), value: true.into(), tick, source: "eyes".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }
}

fn intents(k: &AnimusKernel, action: &str) -> usize {
    k.intents.values().filter(|i| i.action_type == action).count()
}

#[test]
fn an_actor_turns_to_its_next_goal_and_takes_the_first_up_again_when_it_learns_something() {
    let mut k = kernel();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    k.step(2, 100).unwrap();
    assert_eq!((intents(&k, "confront"), intents(&k, "work")), (0, 1), "there is nobody to confront, so it works");

    k.push_observation(here("person:b", 2)).unwrap();
    k.step(3, 100).unwrap();
    assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some("goal:get_even"), "the one who wronged it is here: that comes first again");
}

#[test]
fn what_is_out_of_reach_is_searched_once_while_nothing_changes() {
    let mut k = AnimusKernel::new(KernelConfig::new("grudge", 1));
    k.goals = vec![goal("goal:get_even", 2, "agent.even"), goal("goal:rest", 1, "agent.rested")];
    k.actions = vec![action("confront", "agent.even", Some(("rival", "here"))), action("sleep", "agent.rested", Some(("bed", "free")))];
    k.create_agent(AgentRecord::new("agent:a", "worker")).unwrap();
    k.start().unwrap();
    for t in 1..=90 {
        k.step(t, 100).unwrap();
    }
    let rejected = k.filter_events(Some("agent:a"), Some("plan.rejected")).len();
    assert_eq!(rejected, 2, "each goal once in ninety ticks");
}

#[test]
fn a_goal_set_aside_is_set_aside_in_a_restored_kernel_too() {
    let mut k = kernel();
    k.start().unwrap();
    for t in 1..=3 {
        k.step(t, 100).unwrap();
    }
    let saved = k.export_snapshot();
    let mut restored = kernel();
    restored.restore_snapshot(&saved).unwrap();
    restored.start().unwrap();
    assert_eq!(restored.state_hash(), k.state_hash());
    for t in 4..=12 {
        if t == 8 {
            k.push_observation(here("person:b", t)).unwrap();
            restored.push_observation(here("person:b", t)).unwrap();
        }
        k.step(t, 100).unwrap();
        restored.step(t, 100).unwrap();
        assert_eq!(restored.state_hash(), k.state_hash(), "tick {t}");
    }
}
