//! Acceptance test for work package ANIMUS-WP2. DO NOT EDIT. The master copy is `verify/animus-wp2/rest_twin.rs`.
//!
//! It does not compile on the baseline: it names what the work package adds.
//!   KernelConfig::host_writes_state_directly: bool          // default true: today's behaviour for a host that uses the public fields
//!   AnimusKernel::need(&self, agent_id: &str, need: &str) -> Option<i64>     // the need's value now
//!   AnimusKernel::agent_mut(&mut self, agent_id: &str) -> Option<&mut AgentRecord>   // wakes the actor, then hands it out
//!   AnimusKernel::beliefs_mut(&mut self, agent_id: &str) -> Option<&mut BeliefStore>   // wakes the actor, then hands out its beliefs
//!   AnimusKernel::settle_all(&mut self)                                       // brings every stored need up to now
//!   AnimusKernel::asleep(&self) -> usize                                      // how many active actors the next tick will not visit
//!
//! Two kernels run side by side from the same content and the same inputs. One is left as a host finds it today. The
//! other is told the host does not touch the public fields, so it may leave actors at rest. After every round they must
//! be equal in everything that can be observed.

use animus::beliefs::Observation;
use animus::content::AgentPackage;
use animus::{ActionOutcome, AnimusKernel, IntentStatus};
use nexus::{json, Value};

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

fn agent(i: u64) -> String {
    format!("a:{i}")
}

const NEEDS: [&str; 4] = ["hunger", "rest", "calm", "thirst"];

/// `goals`: with goals and a fidelity policy the actors decide; without, they only live. `restless`: how many hold a
/// belief that fades.
fn package(n: u64, goals: bool, restless: u64) -> AgentPackage {
    let mut agents = Vec::new();
    for i in 0..n {
        let mut beliefs = vec![r#"{"subject":"route:settlement>market","predicate":"open","value":true}"#.to_string(), format!(r#"{{"subject":"place:{}","predicate":"known","value":true}}"#, i % 17)];
        if i < restless {
            beliefs.push(r#"{"subject":"market","predicate":"has_food","value":true}"#.into());
        }
        if i % 5 == 0 {
            beliefs.push(r#"{"subject":"market","predicate":"open","value":false}"#.into());
        }
        agents.push(format!(
            r#"{{"id":"{}","archetype":"{}","location":"settlement","needs":{{"hunger":{},"rest":{},"calm":{}}},"capabilities":["travel","trade","gather"],"beliefs":[{}]}}"#,
            agent(i), if i % 4 == 0 { "guard" } else { "villager" }, 300 + (i * 37) % 200, (i * 53) % 900, 100 + (i * 11) % 400, beliefs.join(",")
        ));
    }
    let decide = if goals {
        r#""goals":[{"id":"acquire_food","priority_class":10,"urgency":500,"preference":100,"expected_benefit":300,"estimated_cost":50,"risk":20,
            "desired_state":{"agent.has_food":true},"min_commitment_ticks":5,"need_trigger":{"need":"hunger","min":400}},
           {"id":"idle","urgency":10,"desired_state":{"agent.rested":true}}],
  "actions":[
    {"id":"travel_to_market","preconditions":{"route:settlement>market.open":true},"predicted_effects":{"agent.at_market":true},"cost":2,"duration_ticks":2,"required_capabilities":["travel"]},
    {"id":"forage_in_forest","preconditions":{"forest.has_food":true},"predicted_effects":{"agent.has_food":true},"cost":5,"duration_ticks":3,"required_capabilities":["gather"]}],
  "fidelity":{"default":"event_based","hysteresis":100,"min_residence_ticks":2,
    "profiles":{"individual":{"decision_interval":2,"observes":"all"},"event_based":{"decision_interval":5,"observes":"addressed"}},"rules":[]},"#
    } else {
        ""
    };
    let text = format!(
        r#"{{"format":"animus.agent_package","format_version":1,"package_id":"twin:actors","version":"1","seed":7,
  "need_rules":[{{"need":"hunger","rate_per_tick":15,"threshold":400}},{{"need":"rest","rate_per_tick":2,"threshold":950}},{{"need":"calm","rate_per_tick":-3,"threshold":0}}],
  {decide}
  "inference_rules":[
    {{"id":"market_shut_means_no_food","premises":[{{"subject":"market","predicate":"open","value":false}}],"output":{{"subject":"market","predicate":"has_food","value":false}},"confidence_factor":900}},
    {{"id":"no_food_means_scarce","premises":[{{"subject":"market","predicate":"has_food","value":false}}],"output":{{"subject":"settlement","predicate":"scarce","value":true}},"confidence_factor":800}}],
  "belief_decay":[{{"id":"stock","predicate":"has_food","per_tick":5,"forget_at":100}},{{"id":"watch","predicate":"crowded","archetype":"guard","per_tick":9}}],
  "agents":[{}]}}"#,
        agents.join(",")
    );
    AgentPackage::from_value(&json::parse(&text).unwrap()).unwrap()
}

fn kernel(n: u64, goals: bool, restless: u64, host_writes: bool) -> AnimusKernel {
    let mut k = package(n, goals, restless).instantiate().unwrap();
    k.cfg.host_writes_state_directly = host_writes;
    k
}

fn events(k: &AnimusKernel) -> Vec<Value> {
    k.filter_events(None, None).into_iter().map(|e| e.to_value()).collect()
}

/// Everything the two must agree on, compared; `when` names the round.
fn same(open: &AnimusKernel, closed: &AnimusKernel, n: u64, when: &str) {
    assert_eq!(closed.tick(), open.tick(), "{when}: tick");
    for i in 0..n {
        let id = agent(i);
        let Some(a) = open.agents.get(&id) else { continue };
        for need in NEEDS {
            assert_eq!(closed.need(&id, need), a.needs.get(need).copied(), "{when}: {id}.{need}");
        }
    }
    assert_eq!(closed.state_hash(), open.state_hash(), "{when}: state hash");
    assert_eq!(closed.canonical_state(), open.canonical_state(), "{when}: canonical state");
    assert_eq!(closed.export_snapshot(), open.export_snapshot(), "{when}: snapshot");
    assert_eq!(events(closed), events(open), "{when}: events");
}

/// The same host actions on one kernel. Only calls and `agent_mut`: no public field of an actor or its beliefs is touched.
fn round(k: &mut AnimusKernel, rng: &mut Rng, n: u64, r: u64, now: &mut i64) -> Vec<String> {
    for _ in 0..(n / 6).max(1) {
        let recipient = agent(rng.below(n + 1));
        let (subject, predicate) = [("market", "has_food"), ("forest", "has_food"), ("market", "open"), ("route:settlement>market", "open"), ("square", "crowded"), ("well", "dry")][rng.below(6) as usize];
        let expiry_tick = if rng.below(4) == 0 { Some(*now + 1 + rng.below(12) as i64) } else { None };
        let _ = k.push_observation(Observation { recipient, subject: subject.into(), predicate: predicate.into(), value: (rng.below(3) != 0).into(), tick: *now, source: "twin".into(), confidence: 300 + rng.below(700) as i64, expiry_tick, evidence: Value::Null });
    }
    if r % 3 == 1 {
        let (id, need, value) = (agent(rng.below(n)), NEEDS[rng.below(4) as usize], rng.below(1600) as i64 - 300);
        if let Some(a) = k.agent_mut(&id) {
            a.needs.insert(need.into(), value);
        }
    }
    if r % 11 == 6 {
        let id = agent(rng.below(n));
        if let Some(a) = k.agent_mut(&id) {
            a.archetype = if a.archetype == "guard" { "villager".into() } else { "guard".into() };
        }
    }
    if r % 17 == 5 {
        let id = agent(rng.below(n));
        if let Some(bs) = k.beliefs_mut(&id) {
            bs.relationships.insert("a:0.trust".into(), r as i64);
        }
    }
    if r % 23 == 11 {
        k.need_rules[0].rate_per_tick = 9 + rng.below(12) as i64;
    }
    if r % 29 == 3 {
        k.need_rules.push(animus::motivation::NeedRule { need: "thirst".into(), rate_per_tick: 4, threshold: 500 });
    }
    if r % 37 == 30 {
        // Two rules on one need: nothing may be worked out ahead while this holds.
        k.need_rules.push(animus::motivation::NeedRule { need: "thirst".into(), rate_per_tick: -1, threshold: 0 });
    }
    if r % 37 == 35 {
        k.need_rules.retain(|rule| rule.rate_per_tick != -1);
    }
    if r % 31 == 17 {
        k.belief_decay[0].per_tick = 3 + rng.below(6) as i64;
    }
    if r % 41 == 9 {
        k.inference_rules.swap(0, 1);
    }
    if r % 19 == 7 {
        let _ = k.suspend_agent(&agent(rng.below(n)));
    }
    if r % 19 == 12 {
        for i in 0..n {
            let _ = k.reactivate_agent(&agent(i));
        }
    }
    if r % 43 == 20 {
        let _ = k.retire_agent(&agent(rng.below(n)));
    }
    let tx = format!("tx{r}");
    let provisional = r % 13 == 4 && k.prepare_provisional(&tx).is_ok();
    *now += 1 + if r % 4 == 3 { rng.below(9) as i64 } else { 0 };
    k.step(*now, 1_000_000).unwrap();
    if provisional {
        if rng.below(2) == 0 {
            k.abort_provisional(&tx).unwrap();
            *now = k.tick();
        } else {
            k.commit_provisional(&tx).unwrap();
        }
    }
    let mut taken = Vec::new();
    for intent in k.take_dispatched() {
        let ok = rng.below(3) != 0;
        let _ = k.apply_outcome(ActionOutcome { intent_id: intent.intent_id.clone(), outcome_id: format!("outcome:{}", intent.intent_id), status: if ok { IntentStatus::Committed } else { IntentStatus::Failed }, completion_tick: k.tick(), effects: Value::Null, event_refs: vec![], reason_code: if ok { "OK" } else { "REFUSED" }.into() });
        taken.push(intent.intent_id);
    }
    taken
}

fn twin(n: u64, goals: bool, rounds: u64, seed: u64) -> usize {
    let (mut open, mut closed) = (kernel(n, goals, n / 3, true), kernel(n, goals, n / 3, false));
    let (mut rng_a, mut rng_b, mut now_a, mut now_b) = (Rng(seed), Rng(seed), 0i64, 0i64);
    let mut most_asleep = 0;
    same(&open, &closed, n, "start");
    for r in 0..rounds {
        let when = format!("n={n} goals={goals} seed={seed} round {r}");
        let (a, b) = (round(&mut open, &mut rng_a, n, r, &mut now_a), round(&mut closed, &mut rng_b, n, r, &mut now_b));
        assert_eq!(b, a, "{when}: intents dispatched");
        same(&open, &closed, n, &when);
        most_asleep = most_asleep.max(closed.asleep());
        if r == rounds / 2 {
            // A snapshot of the one restores into the other's kind, and they go on equal.
            let snapshot = closed.export_snapshot();
            let (rules, decay, infer) = (closed.need_rules.clone(), closed.belief_decay.clone(), closed.inference_rules.clone());
            closed = kernel(n, goals, n / 3, false);
            closed.restore_snapshot(&snapshot).unwrap();
            (closed.need_rules, closed.belief_decay, closed.inference_rules) = (rules, decay, infer);
            let snapshot = open.export_snapshot();
            let (rules, decay, infer) = (open.need_rules.clone(), open.belief_decay.clone(), open.inference_rules.clone());
            open = kernel(n, goals, n / 3, true);
            open.restore_snapshot(&snapshot).unwrap();
            (open.need_rules, open.belief_decay, open.inference_rules) = (rules, decay, infer);
            same(&open, &closed, n, &format!("{when}: restored"));
        }
    }
    closed.settle_all();
    same(&open, &closed, n, "settled at the end");
    most_asleep
}

#[test]
fn a_kernel_that_lets_actors_rest_equals_one_that_does_not() {
    for (n, goals, rounds, seed) in [(7, true, 120, 1), (40, true, 90, 2), (40, false, 90, 3), (90, false, 60, 4), (11, true, 260, 5)] {
        let most_asleep = twin(n, goals, rounds, seed);
        if !goals {
            assert!(most_asleep > 0, "n={n} seed={seed}: with nothing to decide, some actor must have been left at rest");
        }
    }
}

#[test]
fn only_the_actors_with_something_to_do_are_awake() {
    // No goals, so nobody decides. 50 actors hold a belief that fades; the other 350 hold nothing that changes by itself.
    let mut k = kernel(400, false, 50, false);
    for t in 1..=6 {
        k.step(t, 1_000_000).unwrap();
    }
    assert_eq!(k.asleep(), 350, "the actors with nothing that fades are at rest");
    // An observation wakes the one it is for, and no other; it rests again once nothing of its own is left to do.
    k.push_observation(Observation { recipient: agent(399), subject: "well".into(), predicate: "dry".into(), value: true.into(), tick: 6, source: "twin".into(), confidence: 900, expiry_tick: None, evidence: Value::Null }).unwrap();
    k.step(7, 1_000_000).unwrap();
    k.step(8, 1_000_000).unwrap();
    k.step(9, 1_000_000).unwrap();
    assert_eq!(k.asleep(), 350);
    // Its needs were still counted while it rested: hunger rises 15 a tick from 300 + (399 * 37) % 200 = 463 and stops at 1000.
    assert_eq!(k.need(&agent(399), "hunger"), Some((463 + 15 * 9).min(1000)));
    // The default leaves nobody behind at the end of a step, whatever the host reads.
    let mut open = kernel(400, false, 50, true);
    open.step(6, 1_000_000).unwrap();
    open.push_observation(Observation { recipient: agent(399), subject: "well".into(), predicate: "dry".into(), value: true.into(), tick: 6, source: "twin".into(), confidence: 900, expiry_tick: None, evidence: Value::Null }).unwrap();
    open.step(9, 1_000_000).unwrap();
    assert_eq!(open.agents[&agent(399)].needs["hunger"], (463 + 15 * 9).min(1000));
    assert_eq!(open.state_hash(), k.state_hash());
}

/// Timing. `n` actors, 200 of which hold a belief that fades. Nobody decides. Prints the mean time of one tick.
fn tick_nanos(n: u64) -> u128 {
    let mut k = kernel(n, false, 200, false);
    for t in 1..=6 {
        k.step(t, 1_000_000).unwrap();
    }
    assert_eq!(k.asleep() as u64, n - 200);
    let rounds = 60;
    let start = std::time::Instant::now();
    for t in 7..7 + rounds {
        k.step(t, 1_000_000).unwrap();
    }
    let per = start.elapsed().as_nanos() / rounds as u128;
    assert_eq!(k.asleep() as u64, n - 200);
    if n <= 2_000 {
        let mut open = kernel(n, false, 200, true);
        for t in 1..7 + rounds {
            open.step(t, 1_000_000).unwrap();
        }
        assert_eq!(k.state_hash(), open.state_hash(), "the timed kernel is equal to one that visits every actor");
    }
    per
}

#[test]
#[ignore = "timing: run in release with --ignored"]
fn a_tick_costs_the_actors_that_are_awake_not_the_actors_that_exist() {
    let small = tick_nanos(2_000);
    let large = tick_nanos(20_000);
    let ratio_x100 = large * 100 / small.max(1);
    println!("TIMING actors=2000 awake=200 tick_ns={small}");
    println!("TIMING actors=20000 awake=200 tick_ns={large}");
    println!("TIMING ratio_x100={ratio_x100}");
    if std::env::var("ANIMUS_ENFORCE_RATIO").is_ok() {
        assert!(ratio_x100 <= 200, "ten times the actors at rest made a tick {ratio_x100}/100 times slower; the limit is 2.00");
    }
}
