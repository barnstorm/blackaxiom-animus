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
        preconditions: animus::GoapState::from([(pre.into(), true.into())]),
        predicted_effects: animus::GoapState::from([(post.into(), true.into())]),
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
        let text = nexus::json::encode(&Value::Map(m.into()));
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

/// BA-CAR-002 INT-02.T1 ("The new executor continues from confirmed progress under a new epoch. A late outcome from
/// the old executor is refused"); NEXUS §13 ("Preserve entity identity, progress, resource claims, and operation ID");
/// ANIMUS §12.2 steps 3-8, Addendum A4.2 & A10. Confirmed progress on both open intents and active `ActivityInstance`s
/// is exported in `execution_checkpoint`, preserved and resumed under the new epoch by `hand_off`, survives save and
/// restore, and rejects late old-executor progress reports or outcomes with zero state mutation.
#[test]
fn int_02_t1_handoff_preserves_intent_and_activity_confirmed_progress_under_new_epoch_and_fences_old_executor() {
    use animus::agency::{ActivityInstance, ActivityStatus};
    let (mut k, id) = working();
    // Reset intent progress to 0 and advance it through the fenced executor progress API under epoch 1.
    k.intents.get_mut(&id).unwrap().progress = 0;
    k.intents.get_mut(&id).unwrap().reservations = vec!["res:1".into()];

    // One active persistent activity linked to the open intent, plus one already-completed activity (must not appear
    // in the resumable execution checkpoint).
    let mut shift = ActivityInstance::new("activity.shift", "def:shift", "agent:a", 6, 1);
    shift.goal_refs = vec!["goal:done".into()];
    shift.active_intent_ids = vec![id.clone()];
    shift.reservation_refs = vec!["res:1".into()];
    k.start_activity(shift).unwrap();
    let mut done_act = ActivityInstance::new("activity.past", "def:shift", "agent:a", 1, 0);
    done_act.record_confirmed_progress(1).unwrap();
    done_act.status = ActivityStatus::Completed;
    k.activities.insert(done_act.activity_id.clone(), done_act);

    // Record confirmed progress under the initial executor (epoch 1).
    assert_eq!(k.report_intent_progress_from(&id, 400, DEFAULT_EXECUTOR, 1).unwrap(), 400);
    assert_eq!(k.report_activity_progress_from("activity.shift", 2, DEFAULT_EXECUTOR, 1).unwrap(), 2);
    assert_eq!(k.intents[&id].progress, 400);
    assert_eq!(k.activities["activity.shift"].confirmed_units, 2);
    assert_eq!(k.activities["activity.shift"].executor_id.as_deref(), Some(DEFAULT_EXECUTOR));
    assert_eq!(k.activities["activity.shift"].execution_epoch, Some(1));

    // Invalid progress updates fail closed with zero mutation.
    let before_invalid = k.state_hash();
    assert_eq!(k.report_intent_progress_from(&id, 300, DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.report_intent_progress_from(&id, 1001, DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k.report_activity_progress_from("activity.shift", -1, DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k.state_hash(), before_invalid);

    // Checkpoint includes intent progress AND active (non-terminal) activity confirmed progress.
    let cp1 = ActivityHandoff::execution_checkpoint(&k, "agent:a").unwrap();
    let cp_intents = cp1.get("intents").and_then(Value::as_list).unwrap();
    assert_eq!(cp_intents.len(), 1);
    assert_eq!(cp_intents[0].get("id").and_then(Value::as_str), Some(id.as_str()));
    assert_eq!(cp_intents[0].get("progress"), Some(&Value::Int(400)), "intent confirmed progress in checkpoint: {cp1:?}");
    assert_eq!(cp_intents[0].get("reservations"), Some(&Value::List(vec!["res:1".into()])));
    let cp_acts = cp1.get("activities").and_then(Value::as_list).expect("activities in execution_checkpoint");
    assert_eq!(cp_acts.len(), 1, "only non-terminal activities are in checkpoint: {cp_acts:?}");
    assert_eq!(cp_acts[0].get("activity_id").and_then(Value::as_str), Some("activity.shift"));
    assert_eq!(cp_acts[0].get("confirmed_units"), Some(&Value::Int(2)));
    assert_eq!(cp_acts[0].get("required_units"), Some(&Value::Int(6)));
    assert_eq!(cp_acts[0].get("executor").and_then(Value::as_str), Some(DEFAULT_EXECUTOR));
    assert_eq!(cp_acts[0].get("execution_epoch"), Some(&Value::Int(1)));

    // Handoff at a barrier moves lease, open intent, and active activity to host:embodied at epoch 2.
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&k]).unwrap();
    // Stale checkpoint regressing confirmed progress is refused atomically with zero mutation.
    let mut regressed_cp = cp1.clone();
    if let Value::Map(m) = &mut regressed_cp {
        if let Some(Value::List(acts)) = m.get_mut("activities") {
            if let Some(Value::Map(a)) = acts.get_mut(0) {
                a.insert("confirmed_units".into(), Value::Int(1));
            }
        }
    }
    let bad_req = HandoffRequest { checkpoint: regressed_cp, resource_claims: vec!["res:1".into()], ..request(&k, "host:claim:stale", "host:embodied", 1) };
    let before_bad = k.state_hash();
    assert_eq!(comp.hand_off(&mut k, bad_req).unwrap_err().code, ErrorCode::RevisionConflict);
    assert_eq!(k.state_hash(), before_bad, "regressed checkpoint mutates nothing");

    // Valid handoff transfers confirmed progress under epoch 2, resuming from newer safe-point confirmed progress
    // carried by the checkpoint (intent 450, activity 3).
    let mut safe_cp = cp1.clone();
    if let Value::Map(m) = &mut safe_cp {
        if let Some(Value::List(intents)) = m.get_mut("intents") {
            if let Some(Value::Map(im)) = intents.get_mut(0) {
                im.insert("progress".into(), Value::Int(450));
            }
        }
        if let Some(Value::List(acts)) = m.get_mut("activities") {
            if let Some(Value::Map(am)) = acts.get_mut(0) {
                am.insert("confirmed_units".into(), Value::Int(3));
            }
        }
    }
    let req = HandoffRequest { checkpoint: safe_cp, resource_claims: vec!["res:1".into()], ..request(&k, "host:claim:1", "host:embodied", 1) };
    let receipt = comp.hand_off(&mut k, req).unwrap();
    assert_eq!(receipt.authority_revision.as_deref(), Some("epoch:2"));
    assert_eq!(receipt.details.get("intents"), Some(&Value::List(vec![id.as_str().into()])));
    assert_eq!(receipt.details.get("activities"), Some(&Value::List(vec!["activity.shift".into()])));
    assert_eq!(k.intents[&id].executor_id, "host:embodied");
    assert_eq!(k.intents[&id].execution_epoch, 2);
    assert_eq!(k.intents[&id].progress, 450);
    let act = &k.activities["activity.shift"];
    assert_eq!((act.executor_id.as_deref(), act.execution_epoch, act.confirmed_units, act.status), (Some("host:embodied"), Some(2), 3, ActivityStatus::Active));

    // Next checkpoint reflects transferred executor, epoch 2, and preserved confirmed progress.
    let cp2 = ActivityHandoff::execution_checkpoint(&k, "agent:a").unwrap();
    assert_eq!(cp2.get("intents").and_then(Value::as_list).unwrap()[0].get("progress"), Some(&Value::Int(450)));
    let cp2_act = &cp2.get("activities").and_then(Value::as_list).unwrap()[0];
    assert_eq!((cp2_act.get("confirmed_units"), cp2_act.get("executor").and_then(Value::as_str), cp2_act.get("execution_epoch")), (Some(&Value::Int(3)), Some("host:embodied"), Some(&Value::Int(2))));

    // Late progress reports and late outcomes from the old executor (or wrong epoch/holder) are refused with zero state mutation.
    let before_fenced = k.state_hash();
    assert_eq!(k.report_intent_progress_from(&id, 600, DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.report_intent_progress_from(&id, 600, DEFAULT_EXECUTOR, 2).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.report_intent_progress_from(&id, 600, "host:embodied", 1).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.report_activity_progress_from("activity.shift", 1, DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.report_activity_progress_from("activity.shift", 1, DEFAULT_EXECUTOR, 2).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.report_activity_progress_from("activity.shift", 1, "host:embodied", 1).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.apply_outcome_from(report(&id, "late:1"), DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.state_hash(), before_fenced, "fenced progress/outcomes leave canonical state hash unchanged");
    assert_eq!(k.intents[&id].progress, 450);
    assert_eq!(k.activities["activity.shift"].confirmed_units, 3);

    // New executor continues from confirmed progress under epoch 2.
    assert_eq!(k.report_intent_progress_from(&id, 750, "host:embodied", 2).unwrap(), 750);
    assert_eq!(k.report_activity_progress_from("activity.shift", 2, "host:embodied", 2).unwrap(), 5);
    assert_eq!(k.activities["activity.shift"].status, ActivityStatus::Active);

    // Save/restore mid-execution preserves transferred executor, epoch, and confirmed progress, and keeps fencing epoch 1.
    let snap = k.export_snapshot();
    let (mut restored, _) = working();
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.state_hash(), k.state_hash());
    assert_eq!(restored.intents[&id].progress, 750);
    assert_eq!(restored.activities["activity.shift"].confirmed_units, 5);
    assert_eq!(restored.activities["activity.shift"].executor_id.as_deref(), Some("host:embodied"));
    assert_eq!(restored.activities["activity.shift"].execution_epoch, Some(2));
    assert_eq!(restored.report_activity_progress_from("activity.shift", 1, DEFAULT_EXECUTOR, 1).unwrap_err().code, ErrorCode::NotAuthorised);

    // New executor commits final outcome: completes both the intent and the activity (5 + 1 = 6 required_units).
    assert!(restored.apply_outcome_from(report(&id, "done:2"), "host:embodied", 2).unwrap());
    assert_eq!(restored.intents[&id].status, IntentStatus::Committed);
    assert_eq!(restored.activities["activity.shift"].confirmed_units, 6);
    assert_eq!(restored.activities["activity.shift"].status, ActivityStatus::Completed);
}

/// BA-CAR-002 INT-02.T2 ("Duplicate delivery of the same outcome produces no duplicate effect; conflicting payloads
/// with the same identity are refused"); NEXUS §9 ("Store a canonical semantic payload hash for each operation ID.
/// Return the original receipt on identical duplicate submission. Reject the same ID with a different payload");
/// ANIMUS §11.2, V-009, I-12. Applied outcomes persist their canonical payload hashes in the snapshot across
/// `apply_outcome`, `apply_outcome_from`, C ABI `al_receive`, and `DecisionCollector::apply_outcome`.
#[test]
fn int_02_t2_applied_outcomes_remember_canonical_payload_hash_and_refuse_conflicting_duplicates() {
    use animus::abi::{al_receive, AlInstance, AlView, AL_CONFLICT, AL_OK};
    use animus::types::ActionOutcome;
    let (mut k, id) = working();
    k.agents.get_mut("agent:a").unwrap().needs.insert("hunger".into(), 500);

    let first = ActionOutcome {
        intent_id: id.clone(),
        outcome_id: "out:1".into(),
        status: IntentStatus::Committed,
        completion_tick: 1,
        effects: Value::map([("satisfy_need", "hunger".into()), ("amount", 100.into())]),
        event_refs: vec!["world:ev:1".into()],
        reason_code: "OK".into(),
    };
    assert!(k.apply_outcome(first.clone()).unwrap());
    assert_eq!(k.agents["agent:a"].needs["hunger"], 400);
    assert_eq!(k.plans["agent:a"].next_step, 1);

    // Identical duplicate (including redelivered at a later completion_tick, matching nexus::Intent::payload_hash
    // tick-independence): idempotent no-op with zero state or event-log mutation.
    let hash_after_first = k.state_hash();
    let log_len = k.event_log.len();
    assert!(!k.apply_outcome(first.clone()).unwrap());
    assert!(!k.apply_outcome(ActionOutcome { completion_tick: 9, ..first.clone() }).unwrap());
    assert_eq!(k.state_hash(), hash_after_first);
    assert_eq!(k.agents["agent:a"].needs["hunger"], 400);
    assert_eq!(k.plans["agent:a"].next_step, 1);
    assert_eq!(k.event_log.len(), log_len);

    // Conflicting semantic payloads with the same outcome_id: DuplicateConflict with zero mutation.
    let conflicts = [
        ("status", ActionOutcome { status: IntentStatus::Failed, ..first.clone() }),
        ("reason_code", ActionOutcome { reason_code: "ALT_REASON".into(), ..first.clone() }),
        ("effects", ActionOutcome { effects: Value::map([("satisfy_need", "hunger".into()), ("amount", 200.into())]), ..first.clone() }),
        ("event_refs", ActionOutcome { event_refs: vec!["world:ev:2".into()], ..first.clone() }),
        ("intent_id", ActionOutcome { intent_id: "intent:other".into(), ..first.clone() }),
    ];
    for (field, conflicting) in &conflicts {
        let err = k.apply_outcome(conflicting.clone()).expect_err(&format!("conflicting {field} must fail"));
        assert_eq!(err.code, ErrorCode::DuplicateConflict, "conflicting {field}: {err:?}");
        assert_eq!(k.state_hash(), hash_after_first, "conflicting {field} mutated state");
        assert_eq!(k.event_log.len(), log_len, "conflicting {field} mutated event log");
    }

    // Snapshot persists applied_outcome_hashes; restored kernel enforces identical vs conflicting duplicates.
    let snap = k.export_snapshot();
    let hashes = snap.get("body").and_then(|b| b.get("applied_outcome_hashes")).and_then(Value::as_map).expect("snapshot persists applied_outcome_hashes");
    assert_eq!(hashes.get("out:1").and_then(Value::as_str), Some(first.payload_hash().as_str()));
    let (mut restored, _) = working();
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.state_hash(), hash_after_first);
    assert!(!restored.apply_outcome(first.clone()).unwrap(), "restored kernel treats identical duplicate as no-op");
    for (field, conflicting) in &conflicts {
        let err = restored.apply_outcome(conflicting.clone()).expect_err(&format!("restored conflicting {field} must fail"));
        assert_eq!(err.code, ErrorCode::DuplicateConflict, "restored conflicting {field}: {err:?}");
        assert_eq!(restored.state_hash(), hash_after_first);
    }

    // Through apply_outcome_from and C ABI al_receive after handoff.
    let (k2, id2) = working();
    let mut inst = AlInstance { kernel: k2, outbox: Default::default() };
    let mut comp = Composition::new("sess:h", &Slots { clock: "host:clock".into(), agency: Some("animus:handoff".into()), ..Slots::default() }, &[&inst.kernel]).unwrap();
    let req = request(&inst.kernel, "host:claim:1", "host:view", 1);
    comp.hand_off(&mut inst.kernel, req).unwrap();
    let send = |inst: &mut AlInstance, message: &Value| -> i32 {
        let mut m = message.as_map().cloned().unwrap();
        m.insert("type".into(), "outcome".into());
        let text = nexus::json::encode(&Value::Map(m.into()));
        unsafe { al_receive(inst as *mut AlInstance, AlView { data: text.as_ptr(), len: text.len() }) }
    };
    let good = report(&id2, "done:from");
    assert_eq!(send(&mut inst, &good.to_value_from("host:view", 2)), AL_OK);
    let h2 = inst.kernel.state_hash();
    assert_eq!(send(&mut inst, &good.to_value_from("host:view", 2)), AL_OK, "identical duplicate via ABI is idempotent");
    let bad = ActionOutcome { status: IntentStatus::Failed, reason_code: "FAIL".into(), ..good.clone() };
    assert_eq!(inst.kernel.apply_outcome_from(bad.clone(), "host:view", 2).unwrap_err().code, ErrorCode::DuplicateConflict);
    assert_eq!(send(&mut inst, &bad.to_value_from("host:view", 2)), AL_CONFLICT, "conflicting duplicate via ABI is AL_CONFLICT");
    assert_eq!(inst.kernel.state_hash(), h2);

    // Through DecisionCollector::apply_outcome (public NEXUS contract): identical receipt is idempotent even at a
    // later tick; conflicting receipt for the same operation_id returns DuplicateConflict with zero mutation.
    let (mut k3, id3) = working();
    let mut r_ok = Receipt::new(&id3, Status::Completed);
    r_ok.event_refs = vec!["world:ev:10".into()];
    nexus::DecisionCollector::apply_outcome(&mut k3, &r_ok).unwrap();
    let h3 = k3.state_hash();
    nexus::DecisionCollector::apply_outcome(&mut k3, &r_ok).unwrap();
    assert_eq!(k3.state_hash(), h3);
    let mut r_conflict_status = Receipt::new(&id3, Status::Failed);
    r_conflict_status.event_refs = vec!["world:ev:10".into()];
    assert_eq!(nexus::DecisionCollector::apply_outcome(&mut k3, &r_conflict_status).unwrap_err().code, ErrorCode::DuplicateConflict);
    let mut r_conflict_refs = Receipt::new(&id3, Status::Completed);
    r_conflict_refs.event_refs = vec!["world:ev:99".into()];
    assert_eq!(nexus::DecisionCollector::apply_outcome(&mut k3, &r_conflict_refs).unwrap_err().code, ErrorCode::DuplicateConflict);
    let mut r_conflict_code = Receipt::new(&id3, Status::Completed);
    r_conflict_code.event_refs = vec!["world:ev:10".into()];
    r_conflict_code.code = Some(ErrorCode::PreconditionFailed);
    assert_eq!(nexus::DecisionCollector::apply_outcome(&mut k3, &r_conflict_code).unwrap_err().code, ErrorCode::DuplicateConflict);
    assert_eq!(k3.state_hash(), h3);
    // And identical receipt re-delivered after advancing a tick stays idempotent (Receipt carries no tick).
    k3.step(2, 10).unwrap();
    let h3_t2 = k3.state_hash();
    nexus::DecisionCollector::apply_outcome(&mut k3, &r_ok).unwrap();
    assert_eq!(k3.state_hash(), h3_t2);
}
