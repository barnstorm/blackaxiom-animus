//! The C ABI's message exchange (spec 16: "`al_poll` returns outbound provider queries, commands, executor intents,
//! and notifications. `al_receive` accepts corresponding responses and inbound events."). An observation and an
//! executor's outcome enter through `al_receive`; the intent the outcome answers leaves through `al_poll`.
//!
//! The ABI has no message that carries content, so the goal and the action are put on the instance's kernel here.

use animus::abi::*;
use animus::kernel::AnimusKernel;
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::IntentStatus;
use nexus::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The instance's kernel, for what the ABI has no message for (content) and for looking at the result.
unsafe fn kernel<'a>(inst: *mut AlInstance) -> &'a mut AnimusKernel {
    &mut (*inst).kernel
}

unsafe fn send(inst: *mut AlInstance, message: &str) -> AlStatus {
    al_receive(inst, AlView { data: message.as_ptr(), len: message.len() })
}

/// Everything `al_poll` has, in order.
unsafe fn polled(inst: *mut AlInstance) -> Vec<Value> {
    let mut out = Vec::new();
    loop {
        let mut buffer = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        match al_poll(inst, &mut buffer) {
            AL_OK => {
                out.push(json::parse_bytes(std::slice::from_raw_parts(buffer.data, buffer.len)).unwrap());
                al_buffer_free(buffer);
            }
            AL_EMPTY => return out,
            other => panic!("al_poll: {other}"),
        }
    }
}

/// An instance with one scout who wants the ridge scouted and can scout it once it believes the ridge reachable.
unsafe fn scout() -> *mut AlInstance {
    let config = br#"{"id":"abi:exchange","seed":3}"#;
    let mut inst: *mut AlInstance = std::ptr::null_mut();
    assert_eq!(al_create(AlView { data: config.as_ptr(), len: config.len() }, &mut inst), AL_OK);
    let executor = br#"{"id":"executor:default"}"#;
    assert_eq!(al_register_executor(inst, AlView { data: executor.as_ptr(), len: executor.len() }), AL_OK);
    assert_eq!(al_start(inst), AL_OK);
    let k = kernel(inst);
    k.goals.push(GoalDef {
        id: "goal:scout".into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: BTreeMap::from([("ridge.scouted".to_string(), Value::Bool(true))]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::new(),
        terms: Vec::new(),
    });
    k.actions.push(AgentActionDef {
        id: "scout_ridge".into(),
        preconditions: BTreeMap::from([("ridge.reachable".to_string(), Value::Bool(true))]),
        predicted_effects: BTreeMap::from([("ridge.scouted".to_string(), Value::Bool(true))]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: Vec::new(),
        interruptible: true,
        parameters: Vec::new(),
    });
    assert_eq!(send(inst, r#"{"type":"agent.create","agent_id":"agent:c1","archetype":"scout"}"#), AL_OK);
    inst
}

fn kind(message: &Value) -> &str {
    message.get("type").and_then(Value::as_str).unwrap()
}

#[test]
fn an_observation_goes_in_an_intent_comes_out_and_its_outcome_goes_in() {
    unsafe {
        let inst = scout();
        assert_eq!(polled(inst).iter().map(kind).collect::<Vec<_>>(), ["agent.created"]);

        // Nothing the actor believes makes the ridge reachable: it issues nothing.
        assert_eq!(al_step(inst, 2, 100), AL_OK);
        assert!(polled(inst).is_empty());

        // The inbound event: an observation for the actor. It is a belief after the next step, and the step it
        // makes possible leaves as an executor intent.
        assert_eq!(send(inst, r#"{"type":"observation","recipient":"agent:c1","subject":"ridge","predicate":"reachable","value":true,"tick":2,"source":"host","confidence":1000}"#), AL_OK);
        assert_eq!(al_step(inst, 3, 100), AL_OK);
        assert_eq!(kernel(inst).beliefs["agent:c1"].get("ridge", "reachable"), &Value::Bool(true));
        let out = polled(inst);
        assert_eq!(out.iter().map(kind).collect::<Vec<_>>(), ["intent"]);
        let intent = &out[0];
        let intent_id = intent.get("intent_id").and_then(Value::as_str).unwrap().to_string();
        assert_eq!(
            (intent.get("agent_id").and_then(Value::as_str), intent.get("action_type").and_then(Value::as_str), intent.get("executor_id").and_then(Value::as_str), intent.get("execution_epoch").and_then(Value::as_int)),
            (Some("agent:c1"), Some("scout_ridge"), Some("executor:default"), Some(1))
        );
        // An intent is handed out once.
        assert_eq!(al_step(inst, 4, 100), AL_OK);
        assert!(polled(inst).is_empty());
        assert_eq!(kernel(inst).intents[&intent_id].status, IntentStatus::Running);

        // The response: the executor's outcome. From an executor that does not hold the actor's lease it is
        // refused and changes nothing; an outcome naming no known intent is not found.
        let stale = format!(r#"{{"type":"outcome","intent_id":"{intent_id}","outcome_id":"outcome:stale","status":"committed","completion_tick":4,"reason_code":"OK","executor_id":"executor:other","execution_epoch":1}}"#);
        assert_eq!(send(inst, &stale), AL_CONFLICT);
        assert_eq!(kernel(inst).intents[&intent_id].status, IntentStatus::Running);
        assert_eq!(send(inst, r#"{"type":"outcome","intent_id":"intent.none","outcome_id":"outcome:none","status":"committed","completion_tick":4,"reason_code":"OK"}"#), AL_NOT_FOUND);
        // From the executor the intent went to, it closes the intent; the same outcome again changes nothing.
        let done = format!(
            r#"{{"type":"outcome","intent_id":"{intent_id}","outcome_id":"outcome:1","status":"committed","completion_tick":4,"effects":{{"ridge.scouted":true}},"event_refs":["world:event.9"],"reason_code":"OK","executor_id":"executor:default","execution_epoch":1}}"#
        );
        assert_eq!(send(inst, &done), AL_OK);
        assert_eq!(kernel(inst).intents[&intent_id].status, IntentStatus::Committed);
        let hash = kernel(inst).state_hash();
        assert_eq!(send(inst, &done), AL_OK);
        assert_eq!(kernel(inst).state_hash(), hash);
        // An outcome that names no executor is taken as the intent's own executor's, as `apply_outcome` takes it.
        assert_eq!(al_step(inst, 5, 100), AL_OK);
        let next = polled(inst);
        assert_eq!(next.iter().map(kind).collect::<Vec<_>>(), ["intent"]);
        let second = next[0].get("intent_id").and_then(Value::as_str).unwrap().to_string();
        assert_ne!(second, intent_id);
        assert_eq!(send(inst, &format!(r#"{{"type":"outcome","intent_id":"{second}","outcome_id":"outcome:2","status":"failed","completion_tick":5,"reason_code":"BLOCKED"}}"#)), AL_OK);
        assert_eq!(kernel(inst).intents[&second].status, IntentStatus::Failed);
        al_destroy(inst);
    }
}

#[test]
fn a_full_queue_an_unknown_message_and_a_malformed_one_are_each_answered_with_their_status() {
    unsafe {
        let inst = scout();
        kernel(inst).cfg.max_queue_depth = 2;
        let observation = |n: i64| format!(r#"{{"type":"observation","recipient":"agent:c1","subject":"post:{n}","predicate":"manned","value":true,"tick":0,"source":"host","confidence":1000}}"#);
        assert_eq!(send(inst, &observation(1)), AL_OK);
        assert_eq!(send(inst, &observation(2)), AL_OK);
        // The queue is full: the third is refused, not dropped in silence (spec 16 names the status).
        assert_eq!(send(inst, &observation(3)), AL_BACKPRESSURE);
        assert_eq!(kernel(inst).backpressure_rejections, 1);
        assert_eq!(al_step(inst, 1, 100), AL_OK);
        assert_eq!(send(inst, &observation(3)), AL_OK);
        assert_eq!(al_step(inst, 2, 100), AL_OK);
        let beliefs = &kernel(inst).beliefs["agent:c1"];
        assert!((1..=3).all(|n| beliefs.get(&format!("post:{n}"), "manned") == &Value::Bool(true)));

        // A message of a type the kernel does not take is refused; it was accepted and dropped.
        assert_eq!(send(inst, r#"{"type":"weather.report","rain":true}"#), AL_UNSUPPORTED);
        // An observation for nobody the kernel holds is not found, where delivery would have dropped it.
        assert_eq!(send(inst, r#"{"type":"observation","recipient":"agent:nobody","subject":"post:4","predicate":"manned","value":true}"#), AL_NOT_FOUND);
        // An observation or an outcome missing what it must say is an invalid argument (spec 11.2: "A terminal
        // outcome must include the intent identifier, status, completion tick, actual effects or committed event
        // references, consumed resources, and reason code").
        assert_eq!(send(inst, r#"{"type":"observation","recipient":"agent:c1","subject":"post:4"}"#), AL_INVALID_ARGUMENT);
        assert_eq!(send(inst, r#"{"type":"outcome","intent_id":"intent.1","status":"committed","completion_tick":2,"reason_code":"OK"}"#), AL_INVALID_ARGUMENT);
        assert_eq!(send(inst, r#"{"type":"outcome","intent_id":"intent.1","outcome_id":"o","status":"finished","completion_tick":2,"reason_code":"OK"}"#), AL_INVALID_ARGUMENT);
        assert_eq!(send(inst, r#"{"type":"outcome","intent_id":"intent.1","outcome_id":"o","status":"committed","reason_code":"OK"}"#), AL_INVALID_ARGUMENT);
        assert_eq!(send(inst, r#"{"type":"outcome","intent_id":"intent.1","outcome_id":"o","status":"committed","completion_tick":2}"#), AL_INVALID_ARGUMENT);
        assert_eq!(send(inst, r#"{"type":"outcome","intent_id":"intent.1","outcome_id":"o","status":"committed","completion_tick":2,"reason_code":"OK","executor_id":"executor:default"}"#), AL_INVALID_ARGUMENT);
        // None of them left anything behind.
        assert!(kernel(inst).intents.is_empty() && polled(inst).iter().all(|m| kind(m) == "agent.created"));
        al_destroy(inst);
    }
}

/// BA-CAR-001 AN-11.T1, T3: what waited in the outbox belonged to the state a restore replaces. A notification of the
/// old state is not news of the new one; before, `al_restore` left it to be polled after the restore.
#[test]
fn a_restore_clears_the_outbox() {
    unsafe {
        let inst = scout();
        let mut buffer = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_snapshot(inst, &mut buffer), AL_OK);
        let saved = std::slice::from_raw_parts(buffer.data, buffer.len).to_vec();
        al_buffer_free(buffer);
        assert_eq!(send(inst, r#"{"type":"agent.create","agent_id":"agent:late","archetype":"scout"}"#), AL_OK);
        assert_eq!(al_restore(inst, AlView { data: saved.as_ptr(), len: saved.len() }), AL_OK);
        assert!(polled(inst).is_empty(), "nothing of the replaced state is polled");
        assert!(!kernel(inst).agents.contains_key("agent:late"));
        al_destroy(inst);
    }
}

/// AN-06.T3 at the C ABI (addendum A4.5: "Request suspension or cancellation through the execution coordinator"): the
/// scout's executor has the scouting under way when the goal's deadline moves before the scouting can finish; the
/// next step hands the executor a `cancel` message for that intent, once, and the executor answers with the outcome.
#[test]
fn a_cancellation_asked_of_an_executor_leaves_through_the_outbox_once() {
    unsafe {
        let inst = scout();
        let _ = polled(inst);
        assert_eq!(send(inst, r#"{"type":"observation","recipient":"agent:c1","subject":"ridge","predicate":"reachable","value":true,"tick":1,"source":"host","confidence":1000}"#), AL_OK);
        assert_eq!(al_step(inst, 2, 100), AL_OK);
        let out = polled(inst);
        let intent_id = out.iter().find(|m| kind(m) == "intent").and_then(|m| m.get("intent_id")).and_then(Value::as_str).unwrap().to_string();
        let now = kernel(inst).tick();
        kernel(inst).report_temporal_change("goal:scout", animus::motivation::TemporalConstraint { earliest_tick: None, deadline_tick: Some(now - 1) });
        assert_eq!(al_step(inst, now + 1, 100), AL_OK);
        let cancels: Vec<(String, String)> = polled(inst).iter().filter(|m| kind(m) == "cancel").map(|m| (m.get("intent_id").and_then(Value::as_str).unwrap().to_string(), m.get("reason").and_then(Value::as_str).unwrap().to_string())).collect();
        assert_eq!(cancels, vec![(intent_id.clone(), "WINDOW_CHANGED".to_string())]);
        assert_eq!(al_step(inst, now + 2, 100), AL_OK);
        assert!(polled(inst).iter().all(|m| kind(m) != "cancel"), "handed out once");
        assert_eq!(send(inst, &format!(r#"{{"type":"outcome","intent_id":"{intent_id}","outcome_id":"stopped","status":"cancelled","completion_tick":{now},"effects":null,"event_refs":[],"reason_code":"STOPPED"}}"#)), AL_OK);
        assert_eq!(kernel(inst).intents[&intent_id].status, IntentStatus::Cancelled);
        al_destroy(inst);
    }
}
