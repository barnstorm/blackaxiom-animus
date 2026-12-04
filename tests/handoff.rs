//! Handing an actor between executors at a barrier through the contract (NEXUS 13; AUTH-006, AUTH-007, I-14;
//! ANIMUS spec 12.2): the kernel is the agency that executes the actor's activity, so it implements
//! `nexus::ActivityHandoff` over its leases, and the composition drives it.

use animus::types::{AgentRecord, IntentStatus};
use animus::{AnimusKernel, KernelConfig, DEFAULT_EXECUTOR};
use nexus::ownership::family;
use nexus::{ActivityHandoff, Authority, Composition, ErrorCode, HandoffRequest, Observer, Provider, Receipt, Slots, Status, Tick, Value};
use std::collections::BTreeMap;

fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("handoff", 1));
    k.create_agent(AgentRecord::new("agent:a", "trader")).unwrap();
    k
}

fn request(k: &AnimusKernel, id: &str, to: &str, version: u32) -> HandoffRequest {
    let lease = k.fidelity.leases.current("agent:a").unwrap();
    HandoffRequest {
        actor_id: "agent:a".into(),
        operation_id: id.into(),
        from_executor: lease.holder.clone(),
        to_executor: to.into(),
        revoked_epoch: lease.epoch,
        granted_epoch: lease.epoch + 1,
        checkpoint_version: version,
        checkpoint: ActivityHandoff::execution_checkpoint(k, "agent:a").unwrap(),
        resource_claims: Vec::new(),
    }
}

#[test]
fn a_host_takes_an_actor_at_a_barrier_and_the_old_executor_is_fenced() {
    let mut k = kernel();
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&k]).unwrap();
    assert_eq!(k.fidelity.leases.current("agent:a").unwrap().holder, DEFAULT_EXECUTOR);
    let checkpoint = ActivityHandoff::execution_checkpoint(&k, "agent:a").unwrap();
    assert_eq!(checkpoint.get("agent_id").and_then(Value::as_str), Some("agent:a"));
    assert_eq!(checkpoint.get("executor").and_then(Value::as_str), Some(DEFAULT_EXECUTOR));
    assert_eq!(checkpoint.get("execution_epoch"), Some(&Value::Int(1)));
    assert_eq!(checkpoint.get("intents"), Some(&Value::List(Vec::new())), "nothing outstanding at the safe point");

    let req = request(&k, "host:claim:1", "host:view", 1);
    let r = comp.hand_off(&mut k, req).unwrap();
    assert_eq!((r.status.clone(), r.authority_revision.as_deref()), (Status::Completed, Some("epoch:2")));
    let lease = k.fidelity.leases.current("agent:a").unwrap();
    assert_eq!((lease.holder.as_str(), lease.epoch), ("host:view", 2), "the lease moved at the granted epoch");
    assert_eq!(comp.ownership.owner(family::DECISIONS, Authority::Execution, Some("agent:a")), Some("host:view"), "the execution authority moved with it");
    // I-14: the old executor's epoch is fenced; the new one validates.
    assert_eq!(k.fidelity.validate_epoch("agent:a", DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::NotAuthorised);
    assert!(k.fidelity.validate_epoch("agent:a", "host:view", 2).is_ok());
    // The kernel logged the change of hands.
    assert!(k.event_log.iter().any(|e| e.event_type == "fidelity.changed" && e.entity == "agent:a" && e.reason_code == "handoff"), "{:?}", k.event_log.iter().map(|e| (&e.event_type, &e.reason_code)).collect::<Vec<_>>());
    // And back again: a second hand-off, from the host at epoch 2.
    let req = request(&k, "host:release:1", DEFAULT_EXECUTOR, 1);
    let r = comp.hand_off(&mut k, req).unwrap();
    assert_eq!(r.authority_revision.as_deref(), Some("epoch:3"));
    assert_eq!(comp.ownership.owner(family::DECISIONS, Authority::Execution, Some("agent:a")), Some(DEFAULT_EXECUTOR));
}

#[test]
fn a_refused_hand_over_changes_nothing() {
    let mut k = kernel();
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&k]).unwrap();
    let good = request(&k, "host:claim:1", "host:view", 1);
    // A stale revoked epoch or another executor: the lease is not theirs to give up.
    let mut stale = HandoffRequest { revoked_epoch: 7, granted_epoch: 8, ..request(&k, "host:claim:2", "host:view", 1) };
    assert_eq!(comp.hand_off(&mut k, stale).unwrap_err().code, ErrorCode::NotAuthorised);
    stale = HandoffRequest { from_executor: "host:other".into(), ..request(&k, "host:claim:3", "host:view", 1) };
    assert_eq!(comp.hand_off(&mut k, stale).unwrap_err().code, ErrorCode::NotAuthorised);
    // A checkpoint version the kernel does not support.
    let req = request(&k, "host:claim:4", "host:view", 2);
    assert_eq!(comp.hand_off(&mut k, req).unwrap_err().code, ErrorCode::IncompatibleVersion);
    // A granted epoch that is not the next one.
    let mut jump = HandoffRequest { granted_epoch: 5, ..request(&k, "host:claim:5", "host:view", 1) };
    assert_eq!(comp.hand_off(&mut k, jump).unwrap_err().code, ErrorCode::PreconditionFailed);
    // Someone else's checkpoint.
    jump = HandoffRequest { checkpoint: Value::map([("agent_id", "agent:b".into())]), ..request(&k, "host:claim:6", "host:view", 1) };
    assert_eq!(comp.hand_off(&mut k, jump).unwrap_err().code, ErrorCode::InvalidSchema);
    // An unknown actor.
    let mut ghost = HandoffRequest { actor_id: "agent:ghost".into(), checkpoint: Value::map([("agent_id", "agent:ghost".into())]), ..good };
    assert_eq!(comp.hand_off(&mut k, ghost).unwrap_err().code, ErrorCode::UnknownReference);
    let lease = k.fidelity.leases.current("agent:a").unwrap();
    assert_eq!((lease.holder.as_str(), lease.epoch, lease.active), (DEFAULT_EXECUTOR, 1, true), "the prior executor keeps its lease");
    assert_eq!(comp.ownership.owner(family::DECISIONS, Authority::Execution, Some("agent:a")), None, "and no authority moved");
    assert!(!k.event_log.iter().any(|e| e.reason_code == "handoff"));
}

#[test]
fn the_checkpoint_carries_the_outstanding_work_so_the_destination_can_carry_it_on() {
    let mut k = kernel();
    k.start().unwrap();
    k.actions = Vec::new();
    k.submit_intent(animus::types::ActionIntent {
        intent_id: "intent:1".into(),
        agent_id: "agent:a".into(),
        action_type: "example:walk".into(),
        parameters: Value::Null,
        requested_tick: 1,
        deadline_tick: Some(5),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "k1".into(),
        execution_epoch: 1,
        status: IntentStatus::Proposed,
        executor_id: DEFAULT_EXECUTOR.into(),
        progress: 0,
        reservations: vec!["claim:1".into()],
    }).unwrap();
    let checkpoint = ActivityHandoff::execution_checkpoint(&k, "agent:a").unwrap();
    let intents = checkpoint.get("intents").and_then(Value::as_list).unwrap();
    assert_eq!(intents.len(), 1, "{checkpoint:?}");
    assert_eq!(intents[0].get("id").and_then(Value::as_str), Some("intent:1"));
    assert_eq!(intents[0].get("reservations"), Some(&Value::List(vec!["claim:1".into()])));
    assert_eq!(checkpoint.get("tick"), Some(&Value::Int(0)));
}

#[test]
fn the_kernel_advertises_the_capabilities_it_now_implements() {
    let k = kernel();
    let d = Provider::describe(&k);
    assert!(d.has(nexus::cap::EXECUTION_CHECKPOINT) && d.has(nexus::cap::EXECUTION_FENCING));
    let _ = (Tick::default(), Receipt::new("x", Status::Completed), Observer::unrestricted("t"));
}
