//! Headless ANIMUS CLI: run the reference scenario or benchmark independent agents (spec 19, 21).

use animus::{scenario, AgentRecord, AnimusKernel, KernelConfig};
use nexus::{json, Value};
use std::time::Instant;

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str).unwrap_or("") {
        "scenario" => {
            let report = scenario::run_reference_scenario(7321).map_err(|e| e.message)?;
            println!("{}", json::encode(&report));
        }
        "bench" => {
            let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(100);
            let mut cfg = KernelConfig::new("bench", 1);
            cfg.max_agents = n + 10;
            let mut k = AnimusKernel::new(cfg);
            for i in 0..n {
                let mut a = AgentRecord::new(&format!("agent:{i}"), "traveller");
                a.needs.insert("hunger".into(), 200);
                k.create_agent(a).map_err(|e| e.message)?;
            }
            k.start().map_err(|e| e.message)?;
            let t0 = Instant::now();
            k.step(10, 10_000).map_err(|e| e.message)?;
            let ms = t0.elapsed().as_millis() as i64;
            println!(
                "{}",
                json::encode(&Value::map([
                    ("agents", (n as i64).into()),
                    ("tick", k.tick().into()),
                    ("elapsed_ms", ms.into()),
                    ("state_hash", k.state_hash().as_str().into()),
                ]))
            );
        }
        _ => println!("usage: animus scenario | animus bench <agents>"),
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
