//! The planner leaves out every action no search could take and searches on numbers. Neither may change what it
//! answers (spec 10.2): measured here against the plain way, which grounds every action and searches on the facts
//! themselves, on problems with targets, ranks, conditions on targets, cooled-down steps and small budgets.

use animus::beliefs::{BeliefStore, Observation};
use animus::motivation::{plan_for_agent_counted, ActionParam, AgentActionDef, GoalDef, RANK_SCALE};
use animus::types::AgentRecord;
use animus::{GoapAction, GoapOutcome, GoapState};
use nexus::Value;
use std::collections::{BTreeMap, BTreeSet};

struct Draw(u64);

impl Draw {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len() as u64) as usize]
    }
    fn value(&mut self) -> Value {
        match self.below(4) {
            0 => true.into(),
            1 => false.into(),
            2 => Value::from(self.of(&["place:0", "place:1", "offer:0"])),
            _ => Value::Int(self.below(3) as i64),
        }
    }
}

const SUBJECTS: &[&str] = &["place:0", "place:1", "place:2", "offer:0", "offer:1", "agent", "clock"];
const PREDICATES: &[&str] = &["is_place", "at", "open", "location"];

fn fact(d: &mut Draw, parameters: &[ActionParam]) -> String {
    let subject = match parameters {
        [] => d.of(SUBJECTS).to_string(),
        some => match d.below(3) {
            0 => d.of(SUBJECTS).to_string(),
            _ => format!("{{{}}}", some[d.below(some.len() as u64) as usize].name),
        },
    };
    format!("{subject}.{}", d.of(PREDICATES))
}

fn facts(d: &mut Draw, parameters: &[ActionParam], most: u64) -> GoapState {
    (0..d.below(most + 1))
        .map(|_| {
            let wanted = if parameters.is_empty() || d.one_in(2) { d.value() } else { format!("{{{}}}", parameters[0].name).into() };
            (fact(d, parameters).into(), wanted)
        })
        .collect()
}

fn action(d: &mut Draw, n: usize) -> AgentActionDef {
    let parameters: Vec<ActionParam> = (0..d.below(3))
        .map(|i| ActionParam {
            name: format!("p{i}"),
            believed: d.of(PREDICATES).into(),
            equals: d.one_in(3).then(|| d.value()),
            rank_by: d.one_in(3).then(|| d.of(PREDICATES).into()),
            also: if d.one_in(4) { vec![(d.of(PREDICATES).into(), if d.one_in(3) { "$location".into() } else { d.value() })] } else { vec![] },
        })
        .collect();
    AgentActionDef {
        id: format!("action:{n}"),
        preconditions: facts(d, &parameters, 1),
        predicted_effects: (0..1 + d.below(2)).flat_map(|_| facts(d, &parameters, 2)).collect(),
        cost: d.below(4) as i64,
        duration_ticks: 1,
        required_capabilities: if d.one_in(8) { BTreeSet::from(["skill".to_string()]) } else { BTreeSet::new() },
        required_reservations: vec![],
        interruptible: true,
        parameters,
    }
}

/// The plain way: every action grounded, a uniform-cost search over whole states.
fn plainly(agent: &AgentRecord, beliefs: &BeliefStore, goal: &GoalDef, actions: &[AgentActionDef], excluded: &BTreeSet<String>, budget: u64) -> (GoapOutcome, Vec<String>, Vec<GoapAction>) {
    let mut initial = beliefs.to_symbolic_state();
    if let Some(at) = &agent.location {
        initial.insert("agent.location".into(), at.as_str().into());
    }
    let (mut cut, mut all) = (Vec::new(), Vec::new());
    for a in actions.iter().filter(|a| a.required_capabilities.is_subset(&agent.capabilities)) {
        let (grounded, truncated) = a.ground_at(beliefs, agent.location.as_deref());
        if truncated {
            cut.push(a.id.clone());
        }
        let ranked = a.parameters.iter().any(|p| p.rank_by.is_some());
        all.extend(grounded.into_iter().enumerate().map(|(i, mut g)| {
            g.cost = g.cost * RANK_SCALE + if ranked { i as i64 } else { 0 };
            g
        }));
    }
    all.retain(|g| !excluded.contains(&g.id));
    all.sort_by(|a, b| a.id.cmp(&b.id));
    let mut open = BTreeSet::from([(0i64, Vec::<String>::new(), initial.clone())]);
    let mut best = BTreeMap::from([(initial, 0i64)]);
    let mut expansions = 0;
    while expansions < budget {
        let Some((g, path, state)) = open.pop_first() else { return (GoapOutcome::ProvenInfeasible { expansions }, cut, all) };
        if best.get(&state).is_some_and(|b| g > *b) {
            continue;
        }
        expansions += 1;
        if goal.desired_state.iter().all(|(k, v)| state.get(k) == Some(v)) {
            return (GoapOutcome::Solved { plan: path, cost: g, expansions }, cut, all);
        }
        for a in all.iter().filter(|a| a.applicable(&state)) {
            let next = a.apply(&state);
            if best.get(&next).map_or(true, |b| g + a.cost < *b) {
                best.insert(next.clone(), g + a.cost);
                open.insert((g + a.cost, path.iter().cloned().chain([a.id.clone()]).collect(), next));
            }
        }
    }
    (GoapOutcome::BudgetExhausted { expansions }, cut, all)
}

#[test]
fn the_planner_answers_as_the_plain_way_does() {
    let (mut solved, mut infeasible, mut exhausted, mut cuts, mut long) = (0, 0, 0, 0, 0);
    for seed in 0..5000u64 {
        let d = &mut Draw(seed.wrapping_mul(2654435761) + 17);
        let mut agent = AgentRecord::new("agent:1", "worker");
        agent.location = (!d.one_in(4)).then(|| d.of(&["place:0", "place:1"]).to_string());
        if d.one_in(2) {
            agent.capabilities.insert("skill".into());
        }
        let mut beliefs = BeliefStore::new(64);
        let crowd = if d.one_in(20) { 70 } else { 0 };
        let told = (0..4 + d.below(14)).map(|_| (d.of(SUBJECTS).to_string(), d.of(PREDICATES).to_string(), d.value())).collect::<Vec<_>>();
        for (subject, predicate, value) in told.into_iter().chain((0..crowd).map(|i| (format!("place:x{i}"), "is_place".to_string(), true.into()))) {
            beliefs.observe(Observation { recipient: "agent:1".into(), subject, predicate, value, tick: 1, source: "test".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
        }
        let mut actions: Vec<AgentActionDef> = (0..1 + d.below(5) as usize).map(|n| action(d, n)).collect();
        for n in 1..actions.len() {
            // Often an action needs what the one before it makes, so that there are plans of several steps.
            if !d.one_in(3) {
                let made = actions[n - 1].ground(&beliefs).into_iter().next().map(|g| g.effects).unwrap_or_default();
                if !made.is_empty() {
                    actions[n].preconditions = made;
                }
            }
        }
        let mut desired_state = facts(d, &[], 2);
        if d.one_in(2) {
            // What some action produces, so that there is often something to plan for.
            let grounded: Vec<GoapAction> = actions.iter().flat_map(|a| a.ground(&beliefs)).collect();
            let last = grounded.len().saturating_sub(1 + d.below(3) as usize);
            if let Some(g) = grounded.get(last) {
                desired_state = g.effects.clone();
            }
        }
        let goal = GoalDef {
            id: "goal:g".into(), priority_class: 1, urgency: 500, preference: 0, obligation: 0, expected_benefit: 0, estimated_cost: 0, risk: 0,
            desired_state, min_commitment_ticks: 1, interruptible: true, need_trigger: None, eligibility: GoapState::new(), terms: vec![],
        };
        let excluded: BTreeSet<String> = actions.iter().flat_map(|a| a.ground(&beliefs)).filter(|_| d.one_in(6)).map(|g| g.id).collect();
        let budget = if d.one_in(5) { d.below(6) } else if crowd > 0 { 12 } else { 200 };

        let (outcome, cut, all) = plainly(&agent, &beliefs, &goal, &actions, &excluded, budget);
        let (answer, answer_cut, work) = plan_for_agent_counted(&agent, &beliefs, &goal, &actions, &excluded, budget).unwrap();
        assert_eq!(answer_cut, cut, "seed {seed}");
        cuts += usize::from(!cut.is_empty());
        match (answer, outcome) {
            (Ok(plan), GoapOutcome::Solved { plan: steps, cost, expansions }) => {
                let rests_on: BTreeSet<String> = steps.iter().flat_map(|id| all.iter().find(|a| &a.id == id).unwrap().preconditions.keys().map(|k| k.to_string())).collect();
                assert_eq!((plan.steps, plan.cost, plan.dependencies, work), (steps.clone(), cost / RANK_SCALE, rests_on, expansions), "seed {seed}");
                solved += 1;
                long += usize::from(steps.len() > 1);
            }
            (Err(refused), outcome) => {
                assert_eq!(refused, outcome, "seed {seed}");
                match refused {
                    GoapOutcome::ProvenInfeasible { .. } => infeasible += 1,
                    _ => exhausted += 1,
                }
            }
            (answer, outcome) => panic!("seed {seed}: {answer:?}, and plainly {outcome:?}"),
        }
    }
    println!("{solved} solved, {long} of more than one step; {infeasible} infeasible; {exhausted} out of budget; {cuts} cut");
    assert!(solved > 1000 && long > 100 && infeasible > 500 && exhausted > 100 && cuts > 20, "{solved} {long} {infeasible} {exhausted} {cuts}");
}
