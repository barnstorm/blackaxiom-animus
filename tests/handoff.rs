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
    let ghost = HandoffRequest { actor_id: "agent:ghost".into(), checkpoint: Value::map([("agent_id", "agent:ghost".into())]), ..good };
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

/// A kernel whose one actor plans two steps and has the first one out, taken by its executor (Running).
fn working() -> (AnimusKernel, String) {
    use animus::beliefs::Observation;
    use animus::motivation::{AgentActionDef, GoalDef};
    use std::collections::BTreeSet;
    let mut k = AnimusKernel::new(KernelConfig::new("handoff", 1));
    let mut a = AgentRecord::new("agent:a", "worker");
    a.capabilities = BTreeSet::from(["work".into()]);
    k.create_agent(a).unwrap();
    k.goals.push(GoalDef {
        id: "goal:done".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: animus::GoapState::from([("job.done".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: Default::default(),
        terms: vec![],
    });
    let step = |id: &str, pre: &str, post: &str| AgentActionDef {
        id: id.into(),
        preconditions: animus::GoapState::from([(pre.to_string(), true.into())]),
        predicted_effects: animus::GoapState::from([(post.to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::from(["work".into()]),
        required_reservations: vec![],
        parameters: vec![],
        interruptible: true,
    };
    k.actions = vec![step("action:prepare", "job.open", "job.ready"), step("action:finish", "job.ready", "job.done")];
    k.push_observation(Observation { recipient: "agent:a".into(), subject: "job".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    k.start().unwrap();
    k.step(1, 10).unwrap();
    let out = k.take_dispatched();
    assert_eq!(out.iter().map(|i| (i.action_type.as_str(), i.executor_id.as_str(), i.execution_epoch)).collect::<Vec<_>>(), vec![("action:prepare", DEFAULT_EXECUTOR, 1)]);
    let id = out[0].intent_id.clone();
    k.intents.get_mut(&id).unwrap().progress = 400;
    (k, id)
}

fn report(intent_id: &str, outcome_id: &str) -> animus::types::ActionOutcome {
    animus::types::ActionOutcome { intent_id: intent_id.into(), outcome_id: outcome_id.into(), status: IntentStatus::Committed, completion_tick: 1, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }
}

/// NEXUS 13: "Preserve entity identity, progress, resource claims, and operation ID"; I-14: "Revoked epoch cannot
/// commit effects"; ANIMUS 12.2 step 8: "Resume execution from the checkpoint", and "Reject stale executor commands
/// with an old epoch". An intent that is open at a hand-over goes with the actor: it keeps its
/// id, its state and its progress and belongs to the new executor at the granted epoch, so that executor reports its
/// outcome and every earlier one is fenced. A claim, a second claim, the outcome under the new executor, a release.
#[test]
fn an_open_intent_follows_the_actor_to_the_new_executor_which_reports_its_outcome() {
    let (mut k, id) = working();
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&k]).unwrap();

    // The first claim, with the intent open.
    let req = request(&k, "host:claim:1", "host:view", 1);
    assert_eq!(req.checkpoint.get("intents").and_then(Value::as_list).map(|l| l.len()), Some(1), "the checkpoint carries the open intent");
    let r = comp.hand_off(&mut k, req).unwrap();
    assert_eq!(r.details.get("intents"), Some(&Value::List(vec![id.as_str().into()])), "the receipt names the intents that moved: {:?}", r.details);
    let i = &k.intents[&id];
    assert_eq!((i.executor_id.as_str(), i.execution_epoch, i.status, i.progress), ("host:view", 2, IntentStatus::Running, 400), "the open intent belongs to the new executor at the granted epoch, with its state and progress");
    let checkpoint = ActivityHandoff::execution_checkpoint(&k, "agent:a").unwrap();
    let listed = &checkpoint.get("intents").and_then(Value::as_list).unwrap()[0];
    assert_eq!((listed.get("id").and_then(Value::as_str), listed.get("executor").and_then(Value::as_str), listed.get("execution_epoch")), (Some(id.as_str()), Some("host:view"), Some(&Value::Int(2))), "and the next checkpoint says so");

    // The second claim: the intent moves again, under the same id.
    let req = request(&k, "host:claim:2", "host:other", 1);
    comp.hand_off(&mut k, req).unwrap();
    let i = &k.intents[&id];
    assert_eq!((i.executor_id.as_str(), i.execution_epoch, i.status, i.progress), ("host:other", 3, IntentStatus::Running, 400));
    assert_eq!(k.intents.len(), 1, "no second intent stands in for it");

    // A late report from either earlier executor is fenced and changes nothing (I-14).
    let before = k.state_hash();
    for (n, (executor, epoch)) in [(DEFAULT_EXECUTOR, 1u64), ("host:view", 2)].into_iter().enumerate() {
        let err = k.apply_outcome_from(report(&id, &format!("late:{n}")), executor, epoch).unwrap_err();
        assert_eq!(err.code, ErrorCode::NotAuthorised, "{executor} at epoch {epoch} is fenced");
    }
    assert_eq!(k.apply_outcome_from(report(&id, "late:name"), "host:view", 3).unwrap_err().code, ErrorCode::NotAuthorised, "the current epoch under another executor's name is refused too");
    assert_eq!(k.state_hash(), before, "a fenced report changes nothing");
    assert_eq!(k.intents[&id].status, IntentStatus::Running);
    assert_eq!(k.event_log.iter().filter(|e| e.event_type == "outcome.rejected" && e.reason_code == "STALE_EPOCH" && e.correlation_id == id).count(), 3, "each refusal is recorded");
    assert!(!k.at_safe_point("agent:a"), "the intent is still open");

    // The executor that holds the actor reports the outcome, once.
    assert!(k.apply_outcome_from(report(&id, "done:1"), "host:other", 3).unwrap());
    assert!(!k.apply_outcome_from(report(&id, "done:1"), "host:other", 3).unwrap(), "a duplicate delivery applies nothing");
    assert_eq!(k.intents[&id].status, IntentStatus::Committed);
    assert_eq!(k.plans["agent:a"].next_step, 1, "the plan moved on by one step, once");

    // The release: the actor is at a safe point and goes back to the abstract executor.
    assert!(k.at_safe_point("agent:a"));
    let req = request(&k, "host:release:1", DEFAULT_EXECUTOR, 1);
    assert_eq!(comp.hand_off(&mut k, req).unwrap().authority_revision.as_deref(), Some("epoch:4"));
    k.step(2, 10).unwrap();
    let next = k.take_dispatched();
    assert_eq!(next.iter().map(|i| (i.action_type.as_str(), i.executor_id.as_str(), i.execution_epoch)).collect::<Vec<_>>(), vec![("action:finish", DEFAULT_EXECUTOR, 4)], "and its next intent carries the released lease");
}

/// The report that names no executor is the word of the intent's executor of record (the world's receipt through the
/// contract, `DecisionCollector::apply_outcome`): after a hand-over that is the executor holding the actor, so the
/// report is taken, where the intent used to stay with the fenced executor for good and no report could close it.
#[test]
fn after_a_hand_over_the_intents_own_report_closes_it() {
    let (mut k, id) = working();
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&k]).unwrap();
    let req = request(&k, "host:claim:1", "host:view", 1);
    comp.hand_off(&mut k, req).unwrap();
    let mut receipt = Receipt::new(&id, Status::Completed);
    receipt.event_refs = vec!["world:event:9".into()];
    nexus::DecisionCollector::apply_outcome(&mut k, &receipt).unwrap();
    assert_eq!(k.intents[&id].status, IntentStatus::Committed);
    assert!(k.at_safe_point("agent:a"));
    assert!(!k.event_log.iter().any(|e| e.event_type == "outcome.rejected"));
}

/// BA-CAR-001 AN-10.T3, "Stale executor outcomes are rejected"; spec 12.2, "Reject stale executor commands with an old
/// epoch"; I-14, "Revoked epoch cannot commit effects". An outcome message carries the executor that reports it and the
/// epoch of the lease it acted under, and the kernel refuses one from an executor the hand-over fenced, with nothing
/// changed; the executor that holds the actor reports the same way. One named without the other is refused as malformed.
#[test]
fn an_outcome_names_its_executor_and_epoch_and_a_fenced_one_is_refused() {
    use animus::types::ActionOutcome;
    let (mut k, id) = working();
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&k]).unwrap();
    let req = request(&k, "host:claim:1", "host:view", 1);
    comp.hand_off(&mut k, req).unwrap();

    // An outcome message as an executor sends it, read back as the kernel reads one.
    let deliver = |k: &mut animus::AnimusKernel, message: &Value| -> Result<bool, nexus::NexusError> {
        let outcome = ActionOutcome::from_value(message)?;
        match ActionOutcome::reporter_of(message)? {
            Some((executor, epoch)) => k.apply_outcome_from(outcome, &executor, epoch),
            None => k.apply_outcome(outcome),
        }
    };
    let from = |executor: &str, epoch: u64, outcome_id: &str| report(&id, outcome_id).to_value_from(executor, epoch);
    // The fenced executor reports under its own name and old epoch: refused, nothing changes.
    let before = k.state_hash();
    assert_eq!(deliver(&mut k, &from(DEFAULT_EXECUTOR, 1, "late:1")).unwrap_err().code, ErrorCode::NotAuthorised);
    // The new executor's name under the revoked epoch, and the old name under the current epoch, are refused too.
    assert_eq!(deliver(&mut k, &from("host:view", 1, "late:2")).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(deliver(&mut k, &from(DEFAULT_EXECUTOR, 2, "late:3")).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.state_hash(), before, "a fenced report changes nothing");
    assert_eq!(k.intents[&id].status, IntentStatus::Running);
    assert_eq!(k.event_log.iter().filter(|e| e.event_type == "outcome.rejected" && e.reason_code == "STALE_EPOCH" && e.correlation_id == id).count(), 3);

    // One named without the other is malformed.
    let mut half = report(&id, "half:1").to_value();
    if let Value::Map(m) = &mut half {
        m.insert("executor_id".into(), "host:view".into());
    }
    assert_eq!(deliver(&mut k, &half).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k.state_hash(), before);

    // The executor and epoch travel with the message.
    let good = from("host:view", 2, "done:1");
    assert_eq!((good.get("executor_id").and_then(Value::as_str), good.get("execution_epoch")), (Some("host:view"), Some(&Value::Int(2))));
    assert_eq!(ActionOutcome::reporter_of(&good).unwrap(), Some(("host:view".to_string(), 2)));

    // The executor that holds the actor is taken, once.
    assert!(deliver(&mut k, &good).unwrap());
    assert!(!deliver(&mut k, &good).unwrap(), "a duplicate delivery applies nothing");
    assert_eq!(k.intents[&id].status, IntentStatus::Committed);
    assert_eq!(k.plans["agent:a"].next_step, 1);
}

/// BA-CAR-001 AN-10.T3, "Stale executor outcomes are rejected"; spec 12.2, "Reject stale executor commands with an old
/// epoch"; I-14, "Revoked epoch cannot commit effects". An outcome message of spec 11.2 names no executor. Before a
/// hand-over it can only be the word of the executor the intent went to, and it is taken as before. After a hand-over
/// moved the intent to a new lease, an unnamed report could be the fenced executor's: through the C ABI it is refused
/// (`AL_CONFLICT`, `NotAuthorised`) with one `outcome.rejected` (`REPORTER_REQUIRED`) and the state hash unchanged,
/// also after a save and restore, while the new executor's report under its own name and epoch is applied once and
/// the world's receipt (`DecisionCollector::apply_outcome`) stays the authority's.
#[test]
fn after_a_hand_over_an_outcome_that_names_no_executor_is_refused() {
    use animus::abi::{al_receive, AlInstance, AlView, AL_CONFLICT, AL_OK};
    let send = |inst: &mut AlInstance, message: &Value| -> i32 {
        let mut m = message.as_map().cloned().unwrap();
        m.insert("type".into(), "outcome".into());
        let text = nexus::json::encode(&Value::Map(m));
        unsafe { al_receive(inst as *mut AlInstance, AlView { data: text.as_ptr(), len: text.len() }) }
    };

    // No hand-over: the unnamed report is the word of the executor the intent went to.
    let (k, id) = working();
    let mut plain = AlInstance { kernel: k, outbox: Default::default() };
    assert_eq!(send(&mut plain, &report(&id, "plain:1").to_value()), AL_OK);
    assert_eq!(plain.kernel.intents[&id].status, IntentStatus::Committed);

    let (k, id) = working();
    let mut inst = AlInstance { kernel: k, outbox: Default::default() };
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&inst.kernel]).unwrap();
    let req = request(&inst.kernel, "host:claim:1", "host:view", 1);
    comp.hand_off(&mut inst.kernel, req).unwrap();

    // The fenced executor's report as spec 11.2 shapes it, naming nobody: refused, nothing changes.
    let before = inst.kernel.state_hash();
    assert_eq!(send(&mut inst, &report(&id, "late:anon").to_value()), AL_CONFLICT);
    assert_eq!(inst.kernel.apply_outcome(report(&id, "late:anon:2")).unwrap_err().code, ErrorCode::NotAuthorised, "the same through the kernel's own call");
    assert_eq!(inst.kernel.state_hash(), before, "an unattributed report changes nothing");
    assert_eq!(inst.kernel.intents[&id].status, IntentStatus::Running);
    assert_eq!(inst.kernel.plans["agent:a"].next_step, 0);
    let refusals = |k: &AnimusKernel| k.event_log.iter().filter(|e| e.event_type == "outcome.rejected" && e.reason_code == "REPORTER_REQUIRED" && e.correlation_id == id).count();
    assert_eq!(refusals(&inst.kernel), 2, "each refusal is recorded");

    // The marker survives a save: a restored kernel refuses the same report.
    let snap = inst.kernel.export_snapshot();
    let (mut restored, _) = working();
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.apply_outcome(report(&id, "late:anon:3")).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(restored.state_hash(), before);

    // The executor that holds the actor reports under its own name and epoch: applied once.
    let named = report(&id, "done:1").to_value_from("host:view", 2);
    assert_eq!(send(&mut inst, &named), AL_OK);
    assert_eq!(send(&mut inst, &named), AL_OK, "a duplicate is answered and applies nothing");
    assert_eq!(inst.kernel.intents[&id].status, IntentStatus::Committed);
    assert_eq!(inst.kernel.plans["agent:a"].next_step, 1, "the plan moved on by one step, once");

    // The world's receipt through the contract is the authority's word, named or not.
    let mut receipt = Receipt::new(&id, Status::Completed);
    receipt.event_refs = vec!["world:event:1".into()];
    nexus::DecisionCollector::apply_outcome(&mut restored, &receipt).unwrap();
    assert_eq!(restored.intents[&id].status, IntentStatus::Committed);
}
