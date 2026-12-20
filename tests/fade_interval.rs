//! Beliefs that lose strength once in every so many ticks (spec 8: confidence decay; 9.1: "calculate the next
//! threshold-crossing time instead of evaluating every tick"; 13: a queue of due work), and the rest their holders get
//! in between. A holder at rest must be, in everything that can be observed, what it would be if it were visited on
//! every tick.

use animus::beliefs::{BeliefDecayRule, Observation};
use animus::content::AgentPackage;
use animus::AnimusKernel;
use nexus::{json, Tick, Value};

const RULES: &str = r#"[{"id":"detail","predicate":"took","per_tick":25,"forget_at":200,"interval_ticks":3},
  {"id":"gist","predicate":"wronged_me","per_tick":2,"forget_at":300,"interval_ticks":30},
  {"id":"gossip","predicate":"rumour","per_tick":7},
  {"id":"watch","predicate":"wronged_me","archetype":"guard","per_tick":40,"forget_at":100,"interval_ticks":11}]"#;

fn package(n: u64, rules: &str) -> AgentPackage {
    let agents: Vec<String> = (0..n)
        .map(|i| {
            let held = match i % 4 {
                0 => r#"{"subject":"finn","predicate":"took","value":"cargo"},{"subject":"finn","predicate":"wronged_me","value":true}"#,
                1 => r#"{"subject":"finn","predicate":"wronged_me","value":true}"#,
                2 => r#"{"subject":"finn","predicate":"rumour","value":true}"#,
                _ => r#"{"subject":"finn","predicate":"known","value":true}"#,
            };
            format!(r#"{{"id":"a:{i}","archetype":"{}","needs":{{"hunger":{}}},"beliefs":[{held}]}}"#, if i % 5 == 0 { "guard" } else { "villager" }, i * 37 % 500)
        })
        .collect();
    let text = format!(
        r#"{{"format":"animus.agent_package","format_version":1,"package_id":"fade:actors","version":"1","seed":7,
  "need_rules":[{{"need":"hunger","rate_per_tick":1,"threshold":900}}],
  "inference_rules":[{{"id":"wary","premises":[{{"subject":"finn","predicate":"wronged_me","value":true}}],"output":{{"subject":"finn","predicate":"trusted","value":false}},"confidence_factor":900}}],
  "belief_decay":{rules},"agents":[{}]}}"#,
        agents.join(",")
    );
    AgentPackage::from_value(&json::parse(&text).unwrap()).unwrap()
}

fn kernel(n: u64, host_writes: bool) -> AnimusKernel {
    let mut k = package(n, RULES).instantiate().unwrap();
    k.cfg.host_writes_state_directly = host_writes;
    k
}

fn tell(k: &mut AnimusKernel, who: String, predicate: &str, value: Value, tick: Tick, confidence: i64, expiry_tick: Option<Tick>) {
    let _ = k.push_observation(Observation { recipient: who, subject: "finn".into(), predicate: predicate.into(), value, tick, source: "seen".into(), confidence, expiry_tick, evidence: Value::Null });
}

#[test]
fn a_slow_fade_is_exact_lasts_for_years_and_lets_its_holder_rest() {
    let mut k = kernel(2, false);
    let who = "a:1";
    // 1000 down to 300 by 2 every 30 ticks: forgotten at the 350th step, tick 10500, nearly 29 years of days.
    for now in [1, 29, 30, 31, 59, 60, 365, 3_650, 10_469, 10_470, 10_499] {
        k.step(now, 1_000_000).unwrap();
        assert_eq!(k.beliefs[who].confidence("finn", "wronged_me"), 1000 - 2 * (now / 30), "tick {now}");
    }
    k.step(10_500, 1_000_000).unwrap();
    assert!(!k.beliefs[who].contains("finn", "wronged_me"), "forgotten on the tick it falls due");

    // Told again at 10600, the count starts there, and a rest in between is a rest.
    tell(&mut k, who.into(), "wronged_me", true.into(), 10_600, 800, None);
    k.step(10_601, 1_000_000).unwrap();
    k.step(10_602, 1_000_000).unwrap();
    assert_eq!((k.asleep(), k.beliefs[who].confidence("finn", "wronged_me")), (2, 800));
    k.step(10_629, 1_000_000).unwrap();
    assert_eq!(k.beliefs[who].confidence("finn", "wronged_me"), 800);
    k.step(10_630, 1_000_000).unwrap();
    assert_eq!(k.beliefs[who].confidence("finn", "wronged_me"), 798);
    // What expires is gone on its tick, its holder at rest until then.
    tell(&mut k, who.into(), "known", true.into(), 10_630, 900, Some(10_640));
    k.step(10_639, 1_000_000).unwrap();
    assert_eq!((k.asleep(), k.beliefs[who].contains("finn", "known")), (2, true));
    k.step(10_640, 1_000_000).unwrap();
    assert!(!k.beliefs[who].contains("finn", "known"));
}

#[test]
fn a_holder_at_rest_equals_one_visited_on_every_tick() {
    let n = 40;
    for seed in [1u64, 2, 3] {
        let (mut open, mut closed) = (kernel(n, true), kernel(n, false));
        let mut state = seed;
        let mut below = |m: u64| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) % m
        };
        let (mut now, mut most_asleep, mut forgotten) = (0, 0, 0);
        for r in 0..220u64 {
            let mut told = Vec::new();
            for _ in 0..below(3) {
                let predicate = ["took", "wronged_me", "rumour", "known"][below(4) as usize];
                let expiry = (below(3) == 0).then(|| now + 1 + below(40) as Tick);
                told.push((format!("a:{}", below(n)), predicate, below(4) != 0, 300 + below(700) as i64, expiry));
            }
            let (who, pace, jump, abort) = (format!("a:{}", below(n)), 1 + below(40) as Tick, 1 + below(9) as Tick, below(2) == 0);
            for k in [&mut open, &mut closed] {
                // The one is visited whole on every tick: it is stepped one at a time, everybody awake before each.
                let every_tick = k.cfg.host_writes_state_directly;
                for (who, predicate, value, confidence, expiry) in &told {
                    tell(k, who.clone(), predicate, (*value).into(), now, *confidence, *expiry);
                }
                match r % 20 {
                    4 => k.belief_decay[1].interval_ticks = pace,
                    7 => drop(k.suspend_agent(&who)),
                    12 => (0..n).for_each(|i| drop(k.reactivate_agent(&format!("a:{i}")))),
                    15 => {
                        let archetype = k.agents[&who].archetype.clone();
                        k.agent_mut(&who).unwrap().archetype = if archetype == "guard" { "villager".into() } else { "guard".into() };
                    }
                    _ => {}
                }
                if r % 13 == 5 {
                    k.prepare_provisional("tx").unwrap();
                    k.step(now + 1, 1_000_000).unwrap();
                    if abort {
                        k.abort_provisional("tx").unwrap();
                    } else {
                        k.commit_provisional("tx").unwrap();
                    }
                }
                for tick in if every_tick { now + 1 } else { now + jump }..=now + jump {
                    k.step(tick, 1_000_000).unwrap();
                }
                if r == 110 {
                    let (saved, rules) = (k.export_snapshot(), k.belief_decay.clone());
                    *k = kernel(n, every_tick);
                    k.restore_snapshot(&saved).unwrap();
                    k.belief_decay = rules;
                }
            }
            now += jump;
            assert_eq!(closed.tick(), open.tick());
            assert_eq!(closed.export_snapshot(), open.export_snapshot(), "seed {seed} round {r}");
            assert_eq!(closed.state_hash(), open.state_hash(), "seed {seed} round {r}");
            most_asleep = most_asleep.max(closed.asleep());
            forgotten += closed.beliefs.values().filter(|b| !b.contains("finn", "wronged_me")).count();
        }
        assert!(most_asleep > n as usize / 2, "most rest at some time: {most_asleep} of {n}");
        assert!(forgotten > 0, "somebody forgot something");
    }
}

#[test]
fn the_interval_is_declared_content_and_absent_means_every_tick() {
    let plain = package(4, r#"[{"id":"gossip","predicate":"rumour","per_tick":7}]"#);
    let said = package(4, r#"[{"id":"gossip","predicate":"rumour","per_tick":7,"interval_ticks":1}]"#);
    assert_eq!(plain.package_hash(), said.package_hash(), "a package from before the interval keeps its hash");
    assert!(plain.belief_decay[0].to_value().get("interval_ticks").is_none());

    let slow = package(4, RULES);
    assert_eq!(AgentPackage::from_value(&json::parse(&json::encode(&slow.to_value())).unwrap()).unwrap(), slow);
    let refused = package(4, r#"[{"id":"gossip","predicate":"rumour","per_tick":7,"interval_ticks":0}]"#);
    assert!(refused.validate().iter().any(|i| i.error && i.path == "belief_decay/gossip" && i.message.contains("interval_ticks")));
    let text = json::parse(r#"{"id":"gossip","predicate":"rumour","per_tick":7,"interval_ticks":"slow"}"#).unwrap();
    assert!(BeliefDecayRule::from_value(&text).is_err(), "an interval that is no number is refused, not read as every tick");
}

/// Timing. `n` actors who all hold a grudge that fades, and nothing else to do: the mean and the worst time of a tick
/// over ten intervals or 300 ticks. `spread`: the grudges began on different ticks; else all on one, the worst case.
fn tick_nanos(n: u64, interval: Tick, spread: bool) -> (u128, u128) {
    let rules = format!(r#"[{{"id":"gist","predicate":"wronged_me","per_tick":1,"interval_ticks":{interval}}}]"#);
    let mut pkg = package(n, &rules);
    pkg.agents.iter_mut().for_each(|a| a.beliefs[0].predicate = "wronged_me".into());
    let mut k = pkg.instantiate().unwrap();
    k.cfg.host_writes_state_directly = false;
    k.step(1, 1_000_000).unwrap();
    for i in (0..n).filter(|_| spread) {
        assert!(k.beliefs_mut(&format!("a:{i}")).unwrap().update("finn", "wronged_me", |b| b.updated_tick = -(i as Tick % interval)));
    }
    k.step(3, 1_000_000).unwrap();
    let ticks = (interval * 10).clamp(300, 900);
    let (mut total, mut worst) = (0, 0);
    for t in 4..4 + ticks {
        let start = std::time::Instant::now();
        k.step(t, 1_000_000).unwrap();
        let took = start.elapsed().as_nanos();
        (total, worst) = (total + took, worst.max(took));
    }
    (total / ticks as u128, worst)
}

#[test]
#[ignore = "timing: run in release with --ignored"]
fn dormant_grudges_cost_their_steps_not_their_number() {
    for interval in [1, 2, 3, 5, 10, 30, 90] {
        let (mean, worst) = tick_nanos(10_000, interval, true);
        let (mean_one, worst_one) = tick_nanos(10_000, interval, false);
        println!("TIMING actors=10000 interval={interval} spread mean_us={} worst_us={} | all at once mean_us={} worst_us={}", mean / 1000, worst / 1000, mean_one / 1000, worst_one / 1000);
    }
}
