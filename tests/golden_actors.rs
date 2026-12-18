//! Reference harness for work package ANIMUS-WP2 (an actor at rest is not visited).
//!
//! DO NOT EDIT. The master copy is `verify/animus-wp2/golden_actors.rs` in the workspace folder and its SHA-256 is
//! recorded in `WORK-PACKAGE.md`. The verifier overwrites any copy in `tests/` with the master before judging.
//!
//! It drives a kernel the way a host does today: one or several ticks per `step`, observations pushed in, intents
//! taken and answered, needs and rules written directly between steps, an actor suspended, reactivated and retired, a
//! provisional transaction prepared and aborted or committed, a snapshot restored into a second kernel that runs on
//! beside the first. It prints one line per case. The lines printed on the baseline commit are the golden results.
//! A change of representation must print the same lines.
//!
//! Run: `cargo test --release --test golden_actors -- --nocapture --test-threads=1`
//! Cases come from `ANIMUS_GOLDEN_CASES` ("n,ticks,seed;n,ticks,seed") or the defaults below.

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

/// Ids are not zero-padded, so text order and number order differ ("agent:10" < "agent:2").
fn agent(i: u64) -> String {
    format!("agent:{i}")
}

fn package(n: u64) -> AgentPackage {
    let mut agents = Vec::new();
    for i in 0..n {
        // A third of the actors hold only beliefs that no rule fades; the others hold some that fade.
        let mut beliefs = vec![r#"{"subject":"route:settlement>market","predicate":"open","value":true}"#.to_string()];
        if i % 3 != 0 {
            beliefs.push(r#"{"subject":"market","predicate":"has_food","value":true}"#.into());
            beliefs.push(r#"{"subject":"forest","predicate":"has_food","value":true}"#.into());
        }
        if i % 5 == 0 {
            beliefs.push(r#"{"subject":"market","predicate":"open","value":false}"#.into());
        }
        let archetype = if i % 4 == 0 { "guard" } else { "villager" };
        agents.push(format!(
            r#"{{"id":"{}","archetype":"{archetype}","location":"settlement","needs":{{"hunger":{},"rest":{},"calm":{}}},"capabilities":["travel","trade","gather"],"beliefs":[{}]}}"#,
            agent(i), 300 + (i * 37) % 200, (i * 53) % 900, 100 + (i * 11) % 400, beliefs.join(",")
        ));
    }
    let text = format!(
        r#"{{"format":"animus.agent_package","format_version":1,"package_id":"golden:actors","version":"1","seed":7,
  "need_rules":[{{"need":"hunger","rate_per_tick":15,"threshold":400}},{{"need":"rest","rate_per_tick":2,"threshold":950}},{{"need":"calm","rate_per_tick":-3,"threshold":0}}],
  "goals":[{{"id":"acquire_food","priority_class":10,"urgency":500,"preference":100,"expected_benefit":300,"estimated_cost":50,"risk":20,
            "desired_state":{{"agent.has_food":true}},"min_commitment_ticks":5,"need_trigger":{{"need":"hunger","min":400}}}},
           {{"id":"idle","urgency":10,"desired_state":{{"agent.rested":true}}}}],
  "actions":[
    {{"id":"travel_to_market","preconditions":{{"route:settlement>market.open":true}},"predicted_effects":{{"agent.at_market":true}},"cost":2,"duration_ticks":2,"required_capabilities":["travel"]}},
    {{"id":"trade_at_market","preconditions":{{"agent.at_market":true,"market.has_food":true}},"predicted_effects":{{"agent.has_food":true}},"cost":1,"duration_ticks":1,"required_capabilities":["trade"]}},
    {{"id":"forage_in_forest","preconditions":{{"forest.has_food":true}},"predicted_effects":{{"agent.has_food":true}},"cost":5,"duration_ticks":3,"required_capabilities":["gather"]}}],
  "inference_rules":[
    {{"id":"market_shut_means_no_food","premises":[{{"subject":"market","predicate":"open","value":false}}],"output":{{"subject":"market","predicate":"has_food","value":false}},"confidence_factor":900}},
    {{"id":"no_food_means_scarce","premises":[{{"subject":"market","predicate":"has_food","value":false}}],"output":{{"subject":"settlement","predicate":"scarce","value":true}},"confidence_factor":800}}],
  "belief_decay":[{{"id":"stock","predicate":"has_food","per_tick":5,"forget_at":100}},{{"id":"watch","predicate":"crowded","archetype":"guard","per_tick":9}}],
  "fidelity":{{"default":"event_based","hysteresis":100,"min_residence_ticks":2,
    "profiles":{{"individual":{{"decision_interval":2,"observes":"all"}},"event_based":{{"decision_interval":4,"observes":"addressed"}}}},"rules":[]}},
  "agents":[{}]}}"#,
        agents.join(",")
    );
    AgentPackage::from_value(&json::parse(&text).unwrap()).unwrap()
}

struct Run {
    k: AnimusKernel,
    n: u64,
    now: i64,
    chain: String,
    needs_sum: i64,
    dispatched: u64,
    outcomes: u64,
    refused: u64,
}

impl Run {
    fn start(n: u64) -> Run {
        let k = package(n).instantiate().unwrap();
        Run { k, n, now: 0, chain: String::new(), needs_sum: 0, dispatched: 0, outcomes: 0, refused: 0 }
    }

    /// One round of the fixed sequence: what a host does between steps, then a step of one to three ticks.
    fn round(&mut self, rng: &mut Rng, r: u64) {
        let n = self.n;
        for _ in 0..(n / 6).max(1) {
            let recipient = agent(rng.below(n + 1)); // n itself names nobody
            let (subject, predicate) = [("market", "has_food"), ("forest", "has_food"), ("market", "open"), ("route:settlement>market", "open"), ("square", "crowded"), ("well", "dry")][rng.below(6) as usize];
            let expiry_tick = if rng.below(4) == 0 { Some(self.now + 1 + rng.below(12) as i64) } else { None };
            let obs = Observation { recipient, subject: subject.into(), predicate: predicate.into(), value: (rng.below(3) != 0).into(), tick: self.now, source: "golden".into(), confidence: 300 + rng.below(700) as i64, expiry_tick, evidence: Value::Null };
            if self.k.push_observation(obs).is_err() {
                self.refused += 1;
            }
        }
        // A host writes a need directly, as today's public fields allow.
        if r % 5 == 2 {
            let id = agent(rng.below(n));
            if let Some(a) = self.k.agents.get_mut(&id) {
                a.needs.insert(["hunger", "rest", "calm"][rng.below(3) as usize].into(), rng.below(1400) as i64 - 200);
            }
        }
        // A host changes a rule between steps.
        if r % 23 == 11 {
            self.k.need_rules[0].rate_per_tick = 9 + rng.below(12) as i64;
        }
        if r % 31 == 17 {
            self.k.belief_decay[0].per_tick = 3 + rng.below(6) as i64;
        }
        if r % 19 == 7 {
            let _ = self.k.suspend_agent(&agent(rng.below(n)));
        }
        if r % 19 == 12 {
            for i in 0..n {
                let _ = self.k.reactivate_agent(&agent(i));
            }
        }
        if r % 43 == 20 {
            let _ = self.k.retire_agent(&agent(rng.below(n)));
        }
        let tx = format!("tx{r}");
        let provisional = r % 13 == 4 && self.k.prepare_provisional(&tx).is_ok();
        self.now += 1 + if r % 7 == 3 { rng.below(3) as i64 } else { 0 };
        self.k.step(self.now, 1_000_000).unwrap();
        if provisional {
            if rng.below(2) == 0 {
                self.k.abort_provisional(&tx).unwrap();
                self.now = self.k.tick();
            } else {
                self.k.commit_provisional(&tx).unwrap();
            }
        }
        for intent in self.k.take_dispatched() {
            self.dispatched += 1;
            let ok = rng.below(3) != 0;
            let outcome = ActionOutcome { intent_id: intent.intent_id.clone(), outcome_id: format!("outcome:{}", intent.intent_id), status: if ok { IntentStatus::Committed } else { IntentStatus::Failed }, completion_tick: self.k.tick(), effects: Value::Null, event_refs: vec![], reason_code: if ok { "OK" } else { "REFUSED" }.into() };
            if self.k.apply_outcome(outcome).is_ok() {
                self.outcomes += 1;
            }
        }
        // What a host reads directly after a step, as today's public fields allow.
        for (_, a) in self.k.agents.iter() {
            for v in a.needs.values() {
                self.needs_sum = self.needs_sum.wrapping_mul(31).wrapping_add(*v);
            }
        }
        self.chain = json::hash(&Value::List(vec![self.chain.as_str().into(), self.k.state_hash().as_str().into()]));
    }
}

fn events_hash(k: &AnimusKernel) -> (usize, String) {
    let all: Vec<Value> = k.filter_events(None, None).into_iter().map(|e| e.to_value()).collect();
    (all.len(), json::hash(&Value::List(all)))
}

fn case(n: u64, rounds: u64, seed: u64) -> String {
    let mut rng = Rng(seed);
    let mut run = Run::start(n);
    for r in 0..rounds / 2 {
        run.round(&mut rng, r);
    }
    // Save, restore into a second kernel, and run both on: the restored one must stay equal to the one that never stopped.
    let snapshot = run.k.export_snapshot();
    let mut twin = Run::start(n);
    twin.k.restore_snapshot(&snapshot).unwrap();
    twin.k.need_rules = run.k.need_rules.clone();
    twin.k.belief_decay = run.k.belief_decay.clone();
    twin.now = run.now;
    assert_eq!(twin.k.state_hash(), run.k.state_hash(), "a restored kernel has the hash of the one saved");
    let mut twin_rng = Rng(rng.0);
    for r in rounds / 2..rounds {
        run.round(&mut rng, r);
        twin.round(&mut twin_rng, r);
        assert_eq!(twin.k.state_hash(), run.k.state_hash(), "round {r}: a restored kernel stays equal to the one that never stopped");
    }
    let (events, event_hash) = events_hash(&run.k);
    format!(
        "GOLDEN n={n} rounds={rounds} seed={seed} tick={} state={} chain={} events={events} event_hash={event_hash} dispatched={} outcomes={} refused={} needs={}",
        run.k.tick(), run.k.state_hash(), run.chain, run.dispatched, run.outcomes, run.refused, run.needs_sum
    )
}

fn cases() -> Vec<(u64, u64, u64)> {
    let text = std::env::var("ANIMUS_GOLDEN_CASES").unwrap_or_else(|_| "5,60,1;30,90,2;120,50,3;9,300,4".to_string());
    text.split(';').filter(|c| !c.trim().is_empty()).map(|c| { let p: Vec<u64> = c.split(',').map(|x| x.trim().parse().unwrap()).collect(); (p[0], p[1], p[2]) }).collect()
}

#[test]
fn golden_actor_results() {
    let lines: Vec<String> = cases().into_iter().map(|(n, r, seed)| case(n, r, seed)).collect();
    for l in &lines {
        println!("{l}");
    }
    if let Ok(path) = std::env::var("ANIMUS_GOLDEN_EXPECT") {
        let want = std::fs::read_to_string(&path).unwrap();
        let want: Vec<&str> = want.lines().filter(|l| l.starts_with("GOLDEN ")).collect();
        assert_eq!(lines.iter().map(String::as_str).collect::<Vec<_>>(), want, "the results differ from the golden file {path}");
    }
}
