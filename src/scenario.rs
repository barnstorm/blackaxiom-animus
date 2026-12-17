//! The 14-step Reference Scenario (spec 21):
//! 5 locations (settlement, market, forest, mine, outpost), 100 agents, 3 groups,
//! food shortage -> goal selection -> discovery -> market reservation -> travel/trade ->
//! route closure -> selective information delivery -> informed replan vs uninformed retain ->
//! fidelity transition + resume -> snapshot/restore with outstanding trade -> single commit.

use crate::beliefs::Observation;
use crate::kernel::{AnimusKernel, KernelConfig};
use crate::motivation::{AgentActionDef, GoalDef, NeedRule};
use crate::types::{ActionIntent, ActionOutcome, AgentRecord, FidelityProfile, IntentStatus};
use crate::world_provider::ReferenceGraphWorld;
use nexus::{Result, Value};
use crate::reference::GoapState;
use std::collections::{BTreeMap, BTreeSet};

pub fn run_reference_scenario(seed: u64) -> Result<Value> {
    let mut world = ReferenceGraphWorld::new("world");
    for (a, b, cost) in [
        ("settlement", "market", 2),
        ("settlement", "forest", 3),
        ("market", "outpost", 4),
        ("forest", "mine", 3),
        ("mine", "outpost", 2),
        ("market", "forest", 2),
    ] {
        world.add_route(a, b, cost, true);
    }
    // Step 1: Low food stock at settlement; limited stock at market & forest.
    world.set_stock("settlement", "food", 5);
    world.set_stock("market", "food", 20);
    world.set_stock("forest", "food", 50);

    let mut cfg = KernelConfig::new("reference_scenario", seed);
    cfg.max_agents = 200;
    let mut kernel = AnimusKernel::new(cfg);
    kernel.register_provider(Box::new(world))?;
    kernel.register_executor("executor:abstract");
    kernel.register_executor("executor:embodied");

    kernel.need_rules.push(NeedRule { need: "hunger".into(), rate_per_tick: 15, threshold: 400 });
    kernel.goals.push(GoalDef {
        id: "acquire_food".into(),
        priority_class: 10,
        urgency: 500,
        preference: 100,
        obligation: 0,
        expected_benefit: 300,
        estimated_cost: 50,
        risk: 20,
        desired_state: GoapState::from([("agent.has_food".into(), true.into())]),
        min_commitment_ticks: 5,
        interruptible: true,
        need_trigger: Some(("hunger".into(), 400)),
    eligibility: Default::default(),
    terms: vec![],
    });
    kernel.actions = vec![
        AgentActionDef {
            id: "travel_to_market".into(),
            preconditions: GoapState::from([("route:settlement>market.open".into(), true.into())]),
            predicted_effects: GoapState::from([("agent.at_market".into(), true.into())]),
            cost: 2,
            duration_ticks: 2,
            required_capabilities: BTreeSet::from(["travel".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
        AgentActionDef {
            id: "trade_at_market".into(),
            preconditions: GoapState::from([("agent.at_market".into(), true.into()), ("market.has_food".into(), true.into())]),
            predicted_effects: GoapState::from([("agent.has_food".into(), true.into())]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["trade".into()]),
            required_reservations: vec!["market.food".into()],
            parameters: vec![],
            interruptible: false,
        },
        AgentActionDef {
            id: "forage_in_forest".into(),
            preconditions: GoapState::from([("forest.has_food".into(), true.into())]),
            predicted_effects: GoapState::from([("agent.has_food".into(), true.into())]),
            cost: 5,
            duration_ticks: 3,
            required_capabilities: BTreeSet::from(["gather".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
    ];

    // Create 100 agents across 3 groups.
    for i in 1..=100 {
        let mut a = AgentRecord::new(&format!("agent:{i}"), "villager");
        a.location = Some("settlement".into());
        a.needs.insert("hunger".into(), 380);
        a.capabilities = BTreeSet::from(["travel".into(), "trade".into(), "gather".into()]);
        a.memberships.insert(format!("group:{}", (i % 3) + 1));
        kernel.create_agent(a)?;
        // Initial beliefs: settlement->market open, market & forest have food
        kernel.push_observation(Observation { evidence: nexus::Value::Null,
            recipient: format!("agent:{i}"),
            subject: "route:settlement>market".into(),
            predicate: "open".into(),
            value: true.into(),
            tick: 0,
            source: "world".into(),
            confidence: 1000,
            expiry_tick: None,
        })?;
        kernel.push_observation(Observation { evidence: nexus::Value::Null,
            recipient: format!("agent:{i}"),
            subject: "market".into(),
            predicate: "has_food".into(),
            value: true.into(),
            tick: 0,
            source: "world".into(),
            confidence: 1000,
            expiry_tick: None,
        })?;
        kernel.push_observation(Observation { evidence: nexus::Value::Null,
            recipient: format!("agent:{i}"),
            subject: "forest".into(),
            predicate: "has_food".into(),
            value: true.into(),
            tick: 0,
            source: "world".into(),
            confidence: 1000,
            expiry_tick: None,
        })?;
    }

    kernel.start()?;
    // Steps 2-5: The scenario supplies one decision opportunity per actor at each tick boundary.
    // Tick 1 updates hunger; at tick 2 the actors cross the threshold and choose the market route.
    for tick in 1..=2 {
        kernel.step(tick, 100)?;
    }
    assert_eq!(kernel.plans["agent:1"].steps, vec!["travel_to_market", "trade_at_market"]);
    assert_eq!(kernel.plans["agent:2"].steps, vec!["travel_to_market", "trade_at_market"]);

    // Steps 6-8: Close settlement->market route; deliver information ONLY to agent:1 (not agent:2).
    kernel.push_observation(Observation {
        recipient: "agent:1".into(),
        subject: "route:settlement>market".into(),
        predicate: "open".into(),
        value: false.into(),
        tick: kernel.tick(),
        source: "scout".into(),
        confidence: 1000,
        expiry_tick: None, evidence: nexus::Value::Null
    })?;
    kernel.step(3, 100)?;
    // Informed agent:1 replans to forest; uninformed agent:2 retains prior belief/plan!
    assert_eq!(kernel.plans["agent:1"].steps, vec!["forage_in_forest"]);
    assert_eq!(kernel.plans["agent:2"].steps, vec!["travel_to_market", "trade_at_market"]);

    // Steps 9-12: Increase fidelity of agent:1 to Embodied mid-action, preserve progress, complete, then reduce fidelity.
    let now = kernel.tick();
    let cp_up = {
        let a = kernel.agents.get_mut("agent:1").unwrap();
        kernel.fidelity.transition(a, FidelityProfile::Embodied, "executor:embodied", now, 500, Some("intent.trade.1".into()), vec!["res:m1".into()], true)?
    };
    assert_eq!(cp_up.route_progress, 500);
    assert_eq!(kernel.agents["agent:1"].fidelity, FidelityProfile::Embodied);

    // Step 13-14: Submit an outstanding trade intent, snapshot & restore, then commit outcome once (duplicate ignored).
    let trade_intent = ActionIntent {
        intent_id: "intent.trade.1".into(),
        agent_id: "agent:1".into(),
        action_type: "trade_at_market".into(),
        parameters: Value::Map(BTreeMap::new().into()),
        requested_tick: kernel.tick(),
        deadline_tick: Some(kernel.tick() + 20),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "scenario/trade/1".into(),
        execution_epoch: cp_up.execution_epoch,
        status: IntentStatus::Proposed,
        executor_id: "executor:embodied".into(),
        progress: 500,
        reservations: vec!["res:m1".into()],
    };
    kernel.submit_intent(trade_intent)?;
    let snap = kernel.export_snapshot();

    // Restored under the configuration it was saved under (a restore validates the configuration hash).
    let mut restored = AnimusKernel::new(kernel.cfg.clone());
    restored.restore_snapshot(&snap)?;
    let out = ActionOutcome {
        intent_id: "intent.trade.1".into(),
        outcome_id: "out:trade:1".into(),
        status: IntentStatus::Committed,
        completion_tick: restored.tick(),
        effects: Value::map([("satisfy_need", "hunger".into()), ("amount", 400.into())]),
        event_refs: vec!["world:event:99".into()],
        reason_code: "OK".into(),
    };
    assert_eq!(restored.apply_outcome(out.clone())?, true);
    assert_eq!(restored.apply_outcome(out)?, false); // single commit only!

    // Reduce fidelity back to EventBased
    let rtick = restored.tick();
    {
        let a = restored.agents.get_mut("agent:1").unwrap();
        restored.fidelity.transition(a, FidelityProfile::EventBased, "executor:abstract", rtick, 1000, None, vec![], true)?;
    }

    Ok(Value::map([
        ("agents", (restored.agents.len() as i64).into()),
        ("tick", restored.tick().into()),
        ("informed_plan", "forage_in_forest".into()),
        ("uninformed_plan", "travel_to_market".into()),
        ("final_fidelity", restored.agents["agent:1"].fidelity.as_str().into()),
        ("state_hash", restored.state_hash().as_str().into()),
    ]))
}
