//! What a save keeps beside the hashed state (spec 17; V-015: save and restore preserve the scheduler, beliefs,
//! plans and outstanding operations): the scheduler's queue with its cancellation tokens and its next token, the
//! observations perceived and not yet delivered, and the activity id counter. Found in the Corvasse game: the week
//! after a load decided nothing and put no belief, because the observations perceived at the saved tick's B4 were
//! dropped with the queue (blackaxiom-vision/baseline/ingame-phase9b, diag_save_load*.log).

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::AgentRecord;
use animus::vocabulary::event;
use nexus::Value;

fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("queues", 1));
    k.create_agent(AgentRecord::new("agent:a", "trader")).unwrap();
    k.create_agent(AgentRecord::new("agent:b", "trader")).unwrap();
    k
}

fn scheduled(k: &AnimusKernel) -> Vec<(String, String)> {
    k.filter_events(None, Some("scheduled.decision")).iter().map(|e| (e.event_type.clone(), e.entity.clone())).collect()
}

#[test]
fn a_snapshot_keeps_the_scheduler_queue_its_tokens_and_the_observations_not_yet_delivered() {
    let mut k = kernel();
    let _kept = k.schedule_event(10, 1, "decision", "agent:a");
    let gone = k.schedule_event(4, 0, "decision", "agent:b");
    assert!(k.cancel_scheduled(gone));
    // Perceived at B4 of the saved tick (in the composition profile the world's events reach the kernel after its
    // step) and waiting for the next one.
    k.push_observation(Observation {
        recipient: "agent:a".into(),
        subject: "market:1".into(),
        predicate: "stock".into(),
        value: 120.into(),
        tick: 3,
        source: "edict:demo".into(),
        confidence: 900,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("queues", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(restored.state_hash(), k.state_hash(), "what is kept beside the state does not change the state's hash");

    // The observation waiting for delivery is delivered by the next step, as it would have been.
    k.start().unwrap();
    restored.start().unwrap();
    k.step(4, 100).unwrap();
    restored.step(4, 100).unwrap();
    assert_eq!(restored.beliefs["agent:a"].get("market:1", "stock").clone(), 120.into(), "the pending observation survived the save");
    assert_eq!(restored.beliefs["agent:a"].to_value(), k.beliefs["agent:a"].to_value());
    assert_eq!(restored.state_hash(), k.state_hash(), "and the two kernels agree from here");

    // The scheduler: the kept event runs at its tick, the cancelled one never, and no token is used twice.
    let next_before = k.schedule_event(20, 0, "check", "agent:a");
    let next_after = restored.schedule_event(20, 0, "check", "agent:a");
    assert_eq!(next_before, next_after, "the next cancellation token continues from the saved one");
    k.step(10, 100).unwrap();
    restored.step(10, 100).unwrap();
    assert_eq!(scheduled(&k), vec![("scheduled.decision".to_string(), "agent:a".to_string())], "the kept event ran and the cancelled one did not");
    assert_eq!(scheduled(&restored), scheduled(&k));
    assert_eq!(restored.state_hash(), k.state_hash());
    assert!(k.filter_events(None, Some(event::GOAL_SELECTED)).is_empty(), "(no goal was selected: the archetype has none)");
}

#[test]
fn a_snapshot_from_before_the_queues_were_saved_loads_with_none() {
    let mut k = kernel();
    let _t = k.schedule_event(10, 1, "decision", "agent:a");
    k.push_observation(Observation {
        recipient: "agent:a".into(),
        subject: "market:1".into(),
        predicate: "stock".into(),
        value: 120.into(),
        tick: 3,
        source: "edict:demo".into(),
        confidence: 900,
        expiry_tick: None,
        evidence: Value::Null,
    })
    .unwrap();
    let Value::Map(mut top) = k.export_snapshot() else { unreachable!() };
    let Value::Map(body) = top.get_mut("body").unwrap() else { unreachable!() };
    for key in ["scheduled_events", "cancelled_tokens", "next_sched_token", "next_activity_seq", "observation_queue", "host_inbox"] {
        body.remove(key);
    }
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
    let mut old = AnimusKernel::new(KernelConfig::new("queues", 1));
    old.restore_snapshot(&Value::Map(top)).unwrap();
    old.start().unwrap();
    old.step(10, 100).unwrap();
    assert!(scheduled(&old).is_empty(), "nothing was scheduled in a save that keeps no queue");
    assert!(old.beliefs["agent:a"].beliefs.is_empty(), "and nothing was pending");
    assert_eq!(old.schedule_event(1, 0, "check", "agent:a"), 1, "the token counter starts afresh");
}
