//! V-006: "A finite reference domain produces a valid minimum-cost plan with an admissible heuristic and
//! sufficient budget" (spec 22), and spec 10.2: "Use A* or uniform-cost search. Use nonnegative transition
//! costs. Use an admissible heuristic when optimality is required. Use a zero heuristic as the reference
//! admissible heuristic."
//!
//! The reference GOAP search is measured against a brute-force reference: Dijkstra over every reachable state
//! with the action costs and no heuristic. The problems are ORACLE's or01_t3's, drawn by the same generator from
//! the same seeds, so both copies of the search (decision D1 (a): two plan searches in the suite) are measured
//! on the same 1001 problems.

use animus::beliefs::Observation;
use animus::motivation::{plan_for_agent, AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::{plan_goap, GoapAction, GoapOutcome, GoapState};
use nexus::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// One planning problem for the reference comparison.
struct Problem {
    initial: GoapState,
    goal: GoapState,
    actions: Vec<GoapAction>,
}

/// Brute-force reference: Dijkstra over every reachable state with the action costs and no heuristic.
/// `Some(cost)` is the least cost of a state that holds every goal fact; `None` when none is reachable.
fn reference_min_cost(initial: &GoapState, goal: &GoapState, actions: &[GoapAction]) -> Option<i64> {
    let holds_goal = |s: &GoapState| goal.iter().all(|(k, v)| s.get(k) == Some(v));
    let applicable = |a: &GoapAction, s: &GoapState| a.preconditions.iter().all(|(k, v)| s.get(k) == Some(v));
    let mut best: BTreeMap<GoapState, i64> = BTreeMap::from([(initial.clone(), 0)]);
    let mut open: BTreeSet<(i64, GoapState)> = BTreeSet::from([(0, initial.clone())]);
    while let Some((cost, state)) = open.pop_first() {
        if best.get(&state) != Some(&cost) {
            continue; // a shorter path to this state was recorded after this entry
        }
        if holds_goal(&state) {
            return Some(cost);
        }
        for action in actions {
            if !applicable(action, &state) {
                continue;
            }
            let mut next = state.clone();
            for (k, v) in &action.effects {
                next.insert(k.clone(), v.clone());
            }
            let next_cost = cost + action.cost;
            if best.get(&next).map_or(true, |b| next_cost < *b) {
                best.insert(next.clone(), next_cost);
                open.insert((next_cost, next));
            }
        }
    }
    None
}

/// The seeded stream ORACLE's or01_t3 draws its problems from (SplitMix64 from a SHA-256 of the seed and the
/// branch tag), so the problems here are that test's.
struct BranchRng {
    state: u64,
}

impl BranchRng {
    fn seeded(seed: u64, branch_tag: &str) -> Self {
        let mut h = Sha256::new();
        h.update(b"oracle.branch.rng.v1");
        h.update(seed.to_le_bytes());
        h.update(branch_tag.as_bytes());
        let d = h.finalize();
        BranchRng { state: u64::from_le_bytes(d[..8].try_into().unwrap()) }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        if bound <= 1 {
            return 0;
        }
        let zone = u64::MAX - (u64::MAX % bound);
        loop {
            let x = self.next_u64();
            if x < zone {
                return x % bound;
            }
        }
    }
}

/// A bounded problem: 3 to 6 boolean facts, at most 6 actions with costs 0 to 3, and a goal of 1 to 3 facts.
/// Two families, drawn per seed. The random one: 2 to 6 actions with 0 to 2 preconditions and 1 to 3 effects,
/// one of which takes two or three goal facts at their goal values (one, when the goal has one fact) and needs
/// one fact outside the goal changed first. The shaped one is the hand-written case at random costs: 4 to 6
/// facts, 1 to 3 random actions, a setup action that changes one fact outside the goal, a prepared action that
/// needs that fact and takes every goal fact at its goal value, and a direct competitor that takes every goal
/// fact at once with no preconditions.
fn bounded_problem(rng: &mut BranchRng) -> Problem {
    let shaped = rng.below(2) == 1;
    let n_facts = if shaped { 4 + rng.below(3) } else { 3 + rng.below(4) } as usize;
    let facts: Vec<String> = (0..n_facts).map(|i| format!("f{i}")).collect();
    let flip = |rng: &mut BranchRng| Value::Bool(rng.below(2) == 1);
    let initial: GoapState = facts.iter().map(|f| (f.into(), flip(rng))).collect();
    // A shuffled order of the facts, to pick distinct ones.
    let mut order: Vec<usize> = (0..n_facts).collect();
    for i in (1..order.len()).rev() {
        order.swap(i, rng.below((i + 1) as u64) as usize);
    }
    let n_goal = 1 + rng.below(3) as usize;
    let goal: GoapState = order[..n_goal].iter().map(|&k| (facts[k].as_str().into(), flip(rng))).collect();

    let n_random = if shaped { 1 + rng.below(3) } else { 2 + rng.below(5) } as usize;
    let mut actions: Vec<GoapAction> = (0..n_random)
        .map(|i| {
            let n_pre = rng.below(3) as usize;
            let preconditions: GoapState = order[..n_pre].iter().map(|&k| (facts[k].as_str().into(), flip(rng))).collect();
            let n_eff = 1 + rng.below(3) as usize;
            let effects: GoapState = (0..n_eff)
                .map(|e| {
                    let k = order[(n_pre + e) % n_facts];
                    (facts[k].as_str().into(), flip(rng))
                })
                .collect();
            GoapAction { id: format!("act{i}"), cost: rng.below(4) as i64, preconditions, effects }
        })
        .collect();
    let cost = |rng: &mut BranchRng| rng.below(4) as i64;

    if shaped {
        // A fact outside the goal, at the opposite of its initial value, is what the prepared action needs.
        let outside = &facts[order[n_goal]];
        let needed = Value::Bool(initial[outside.as_str()] == Value::Bool(false));
        actions.push(GoapAction {
            id: "setup".into(),
            cost: cost(rng),
            preconditions: GoapState::new(),
            effects: GoapState::from([(outside.into(), needed.clone())]),
        });
        actions.push(GoapAction {
            id: "prepared".into(),
            cost: cost(rng),
            preconditions: GoapState::from([(outside.into(), needed)]),
            effects: goal.clone(),
        });
        actions.push(GoapAction { id: "direct".into(), cost: cost(rng), preconditions: GoapState::new(), effects: goal.clone() });
    } else {
        // One random action takes two or three of the goal facts at their goal values ...
        let wide = rng.below(n_random as u64) as usize;
        let n_hit = if n_goal == 1 { 1 } else { 2 + rng.below((n_goal - 1) as u64) as usize };
        for &k in &order[..n_hit] {
            actions[wide].effects.insert(facts[k].as_str().into(), goal[facts[k].as_str()].clone());
        }
        // ... and needs one fact outside the goal changed first, when there is one.
        if let Some(&k) = order.get(n_goal) {
            let needed = Value::Bool(initial[facts[k].as_str()] == Value::Bool(false));
            actions[wide].preconditions.insert(facts[k].as_str().into(), needed);
        }
    }
    Problem { initial, goal, actions }
}

/// One problem against the reference, through the search and through the kernel's own planning call (the
/// path an actor's plan takes): the same cost when a plan exists, the same disposition when none does.
fn compare(problem: &Problem, label: &str, disagreements: &mut Vec<String>) {
    let reference = reference_min_cost(&problem.initial, &problem.goal, &problem.actions);
    let got = plan_goap(problem.initial.clone(), problem.goal.clone(), problem.actions.clone(), 10_000).unwrap();
    let agrees = match (&reference, &got) {
        (Some(cost), GoapOutcome::Solved { cost: found, .. }) => cost == found,
        (None, GoapOutcome::ProvenInfeasible { .. }) => true,
        _ => false,
    };
    if !agrees {
        disagreements.push(format!("{label}: reference {reference:?}, plan_goap {got:?}"));
    }
    // The same problem as an actor's: an agent that believes the initial state, the goal as its desired state,
    // and the actions as its action definitions.
    let mut beliefs = animus::BeliefStore::new(64);
    for (fact, value) in &problem.initial {
        beliefs.observe(Observation { recipient: "agent:1".into(), subject: "agent:1".into(), predicate: fact.to_string(), value: value.clone(), tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
    }
    let goal = GoalDef {
        id: "goal:g".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: problem.goal.iter().map(|(k, v)| (format!("agent:1.{k}").into(), v.clone())).collect(),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    };
    let actions: Vec<AgentActionDef> = problem
        .actions
        .iter()
        .map(|g| AgentActionDef {
            id: g.id.clone(),
            preconditions: g.preconditions.iter().map(|(k, v)| (format!("agent:1.{k}").into(), v.clone())).collect(),
            predicted_effects: g.effects.iter().map(|(k, v)| (format!("agent:1.{k}").into(), v.clone())).collect(),
            cost: g.cost,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        })
        .collect();
    let planned = plan_for_agent(&AgentRecord::new("agent:1", "worker"), &beliefs, &goal, &actions, 10_000).unwrap();
    match (&reference, &planned) {
        (Some(cost), Ok(plan)) if &plan.cost == cost => {}
        (None, Err(GoapOutcome::ProvenInfeasible { .. })) => {}
        _ => disagreements.push(format!("{label}: through the kernel, reference {reference:?}, plan {planned:?}")),
    }
}

/// V-006, second sentence (spec 10.2: "Use A* or uniform-cost search. Use nonnegative transition costs. Use an
/// admissible heuristic when optimality is required. Use a zero heuristic as the reference admissible heuristic.").
/// The reference planner finds a minimum-cost plan on seeded bounded problems and on a hand-written case, against
/// a brute-force reference search: the same cost, or the same disposition when no plan exists, through the raw
/// search and through the kernel's own planning call.
///
/// The search's heuristic is zero, the reference admissible heuristic the specification names (src/reference.rs,
/// `heuristic`), so the search is uniform-cost by action cost. It was a count of the unsatisfied goal facts,
/// which overestimates the remaining cost when one action takes two or more goal facts, and the search stopped at
/// the costlier plan that took them all at once: 7 of these 1001 problems, the hand-written case among them
/// (`reference Some(2), plan_goap Solved { plan: ["direct"], cost: 3 }`).
#[test]
fn v006_the_reference_planner_returns_a_minimum_cost_plan() {
    // The hand-written case: goal {a, b, c}; setup (1) makes ready; triple (1, needs ready) gives a, b, c;
    // direct (3) gives a, b, c. The minimum is [setup, triple] at 2.
    let goal = GoapState::from([("a".into(), true.into()), ("b".into(), true.into()), ("c".into(), true.into())]);
    let hand_written = Problem {
        initial: GoapState::from([
            ("a".into(), false.into()),
            ("b".into(), false.into()),
            ("c".into(), false.into()),
            ("ready".into(), false.into()),
        ]),
        goal: goal.clone(),
        actions: vec![
            GoapAction { id: "setup".into(), cost: 1, preconditions: GoapState::new(), effects: GoapState::from([("ready".into(), true.into())]) },
            GoapAction { id: "triple".into(), cost: 1, preconditions: GoapState::from([("ready".into(), true.into())]), effects: goal.clone() },
            GoapAction { id: "direct".into(), cost: 3, preconditions: GoapState::new(), effects: goal.clone() },
        ],
    };

    let mut disagreements = Vec::new();
    compare(&hand_written, "the hand-written case", &mut disagreements);
    for seed in 0..1000u64 {
        let problem = bounded_problem(&mut BranchRng::seeded(seed, "or01_t3"));
        compare(&problem, &format!("seed {seed}"), &mut disagreements);
    }
    assert!(
        disagreements.is_empty(),
        "{} problem(s) disagree with the reference search (first {} shown):\n{}",
        disagreements.len(),
        disagreements.len().min(12),
        disagreements.iter().take(12).cloned().collect::<Vec<_>>().join("\n")
    );
}

/// tw 406 (ANIMUS §10.2 "Include the input revision and dependency facts in the result", §10.3 "Reuse the valid
/// suffix when possible"): active plans carry `input_revision` persisted in snapshots, providers returning a stale
/// `input_revision` are refused, and partial invalidation reuses the valid suffix (both directly when entry
/// preconditions already hold and by replanning only the invalidated prefix to join the valid tail).
#[test]
fn plan_reuses_valid_suffix_on_partial_invalidation_and_carries_input_revision() {
    use animus::content::{DecisionProfile, StageSetting};
    use animus::decision::{DecisionProvider, GoalRequest, GoalResult, PlanOutcome, PlanRequest};
    use animus::kernel::{AnimusKernel, KernelConfig};
    use animus::vocabulary::event;

    // 1. Direct valid suffix reuse + prefix-replan suffix splice + persisted input_revision.
    let mut k = AnimusKernel::new(KernelConfig::new("plan-suffix", 1));
    k.goals.push(GoalDef {
        id: "g:buy".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent.has_goods".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    });
    k.actions = vec![
        AgentActionDef {
            id: "route_a".into(),
            preconditions: GoapState::from([("road_a.open".into(), true.into())]),
            predicted_effects: GoapState::from([("agent.at_market".into(), true.into())]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        },
        AgentActionDef {
            id: "route_b".into(),
            preconditions: GoapState::from([("road_b.open".into(), true.into())]),
            predicted_effects: GoapState::from([("agent.at_market".into(), true.into())]),
            cost: 3,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        },
        AgentActionDef {
            id: "buy_goods".into(),
            preconditions: GoapState::from([("agent.at_market".into(), true.into()), ("market.stocked".into(), true.into())]),
            predicted_effects: GoapState::from([("agent.has_goods".into(), true.into())]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::new(),
            required_reservations: vec![],
            interruptible: true,
            parameters: vec![],
        },
    ];
    k.create_agent(AgentRecord::new("agent:1", "trader")).unwrap();
    for (s, p, v) in [("road_a", "open", true), ("road_b", "open", true), ("market", "stocked", true)] {
        k.push_observation(Observation {
            recipient: "agent:1".into(),
            subject: s.into(),
            predicate: p.into(),
            value: v.into(),
            tick: 0,
            source: "w".into(),
            confidence: 1000,
            expiry_tick: None,
            evidence: Value::Null,
        })
        .unwrap();
    }
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["route_a", "buy_goods"]);
    let rev1 = k.plan_input_revision("agent:1").expect("active plan carries input_revision").to_string();
    assert!(!rev1.is_empty());

    // Snapshot preserves plan input_revision.
    let snap = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("plan-suffix", 1));
    restored.goals = k.goals.clone();
    restored.actions = k.actions.clone();
    restored.start().unwrap();
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.plan_input_revision("agent:1"), Some(rev1.as_str()));
    assert_eq!(restored.state_hash(), k.state_hash());

    // Partial invalidation (Case B — prefix invalidated, valid suffix [buy_goods] preserved and spliced onto route_b):
    k.push_observation(Observation {
        recipient: "agent:1".into(),
        subject: "road_a".into(),
        predicate: "open".into(),
        value: false.into(),
        tick: 1,
        source: "scout".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    k.step(2, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["route_b", "buy_goods"]);
    let rev2 = k.plan_input_revision("agent:1").expect("revised plan carries updated input_revision").to_string();
    assert_ne!(rev2, rev1);
    assert!(
        k.filter_events(Some("agent:1"), Some(event::PLAN_GENERATED)).iter().any(|e| e.reason_code == "SUFFIX_REUSED"),
        "partial invalidation must record SUFFIX_REUSED when reusing the valid suffix"
    );

    // Partial invalidation (Case A — direct valid suffix reuse when entry precondition agent.at_market is already true):
    k.push_observation(Observation {
        recipient: "agent:1".into(),
        subject: "road_b".into(),
        predicate: "open".into(),
        value: false.into(),
        tick: 2,
        source: "scout".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    k.push_observation(Observation {
        recipient: "agent:1".into(),
        subject: "agent".into(),
        predicate: "at_market".into(),
        value: true.into(),
        tick: 2,
        source: "w".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    k.step(3, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["buy_goods"], "direct valid suffix reused without scratch replan");

    // 2. Stale input_revision returned by a custom DecisionProvider via plan_with_revision is refused fail-closed.
    struct StalePlanner;
    impl DecisionProvider for StalePlanner {
        fn name(&self) -> &str { "stale:planner" }
        fn select_goal(&mut self, _r: &GoalRequest) -> nexus::Result<GoalResult> { Ok(GoalResult::Selected("g:buy".into())) }
        fn plan(&mut self, r: &PlanRequest) -> nexus::Result<PlanOutcome> {
            Ok(PlanOutcome::planned(animus::motivation::ActivePlan {
                goal_id: r.goal.id.clone(),
                steps: vec!["buy_goods".into()],
                next_step: 0,
                cost: 1,
                dependencies: BTreeSet::new(),
                valid: true,
            }))
        }
        fn plan_with_revision(&mut self, r: &PlanRequest) -> nexus::Result<(PlanOutcome, String)> {
            Ok((self.plan(r)?, "stale:rev:000".into()))
        }
    }
    let mut k2 = AnimusKernel::new(KernelConfig::new("plan-stale-rev", 1));
    k2.goals = k.goals.clone();
    k2.actions = k.actions.clone();
    k2.register_decision_provider("stale:planner", Box::new(StalePlanner)).unwrap();
    k2.decision_profiles.insert(
        "dp:stale".into(),
        DecisionProfile {
            id: "dp:stale".into(),
            version: 1,
            archetype: Some("trader".into()),
            agent: None,
            group: None,
            fidelity: None,
            goal: None,
            plan: Some(StageSetting { provider: "stale:planner".into(), version: None, budget: 100 }),
        },
    );
    k2.create_agent(AgentRecord::new("agent:s", "trader")).unwrap();
    k2.push_observation(Observation {
        recipient: "agent:s".into(),
        subject: "agent".into(),
        predicate: "at_market".into(),
        value: true.into(),
        tick: 0,
        source: "w".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    k2.push_observation(Observation {
        recipient: "agent:s".into(),
        subject: "market".into(),
        predicate: "stocked".into(),
        value: true.into(),
        tick: 0,
        source: "w".into(),
        confidence: 1000,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    k2.start().unwrap();
    k2.step(1, 10).unwrap();
    assert!(!k2.plans.contains_key("agent:s"), "plan with stale input_revision must be rejected");
    assert!(
        k2.filter_events(Some("agent:s"), Some(event::PLAN_REJECTED)).iter().any(|e| e.reason_code == "STALE_REVISION"),
        "stale input_revision refusal must record STALE_REVISION"
    );
}

/// Spec 10.3: "Replan after an invalid action, a changed goal, or a failed outcome that invalidates remaining
/// actions." An actor whose goal is met has a plan of no steps, and nothing of those three happens while the goal
/// stays met: the search is run once, not each time the actor decides. When the goal stops being met the actor
/// plans again, however the belief was written.
#[test]
fn a_met_goal_is_planned_once_and_again_when_it_stops_being_met() {
    use animus::kernel::{AnimusKernel, KernelConfig};
    use animus::vocabulary::event;

    let mut k = AnimusKernel::new(KernelConfig::new("met-goal", 1));
    k.goals.push(GoalDef {
        id: "g:rested".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent.rested".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![],
    });
    k.actions = vec![AgentActionDef {
        id: "sleep".into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([("agent.rested".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    }];
    k.create_agent(AgentRecord::new("agent:1", "villager")).unwrap();
    let told = |k: &mut AnimusKernel, rested: bool, tick: i64| {
        k.push_observation(Observation {
            recipient: "agent:1".into(),
            subject: "agent".into(),
            predicate: "rested".into(),
            value: rested.into(),
            tick,
            source: "w".into(),
            confidence: 1000,
            expiry_tick: None,
            evidence: Value::Null,
        })
        .unwrap();
    };
    let planned = |k: &AnimusKernel| k.filter_events(Some("agent:1"), Some(event::PLAN_GENERATED)).len();
    told(&mut k, true, 0);
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert!(k.plans["agent:1"].steps.is_empty(), "a goal that is met needs no step");
    assert_eq!(planned(&k), 1);
    k.step(6, 10).unwrap();
    assert_eq!(planned(&k), 1, "the goal stayed met for five more ticks: the plan stood and the search was not run again");
    assert!(k.intents.is_empty(), "and nothing was dispatched");

    // The goal stops being met: the actor plans again, and this plan has the step.
    told(&mut k, false, 6);
    k.step(7, 10).unwrap();
    assert_eq!(planned(&k), 2);
    assert_eq!(k.plans["agent:1"].steps, vec!["sleep"]);

    // Written straight into the beliefs, with no observation to mark the plan: the goal is read from what the actor
    // believes when it decides, so the plan of no steps does not stand on a belief that has gone.
    let mut direct = AnimusKernel::new(KernelConfig::new("met-goal-direct", 1));
    direct.goals = k.goals.clone();
    direct.actions = k.actions.clone();
    direct.create_agent(AgentRecord::new("agent:1", "villager")).unwrap();
    told(&mut direct, true, 0);
    direct.start().unwrap();
    direct.step(2, 10).unwrap();
    assert!(direct.plans["agent:1"].steps.is_empty());
    let before = planned(&direct);
    let mut belief = direct.beliefs["agent:1"].belief("agent", "rested").expect("held");
    belief.value = false.into();
    direct.beliefs.get_mut("agent:1").unwrap().put(belief);
    direct.step(3, 10).unwrap();
    assert_eq!(planned(&direct), before + 1);
    assert_eq!(direct.plans["agent:1"].steps, vec!["sleep"]);
}
