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

/// BA-CAR-001 AN-11.T2, spec 7.2, V-004, V-020, GEN-04, GEN-05 at the C ABI (`src/abi.rs`):
/// (1) duplicate `al_receive` `agent.create` returns `AL_CONFLICT` with no duplicate `agent.created` in outbox;
/// (2) `al_register_provider` accepts same-owner re-registration (`AL_OK`), refuses conflicting ownership
/// (`AL_CONFLICT`), and refuses multi-scope conflicts atomically without partially claiming earlier scopes;
/// (3) `al_snapshot` / `al_restore` matches `al_query` `state_hash` immediately and across `al_step` / `al_poll`
/// after live numeric-ID registrations (`activity.5`, `intent.5`, `assignment.5`) as well as non-zero
/// `next_assignment_seq` with empty `assignments`.
#[test]
fn abi_duplicate_registration_and_snapshot_restore_preserve_numeric_id_continuation() {
    use animus::agency::{ActivityInstance, AssignmentRecord, AssignmentStatus, CollectiveAgent, RoutineDef};
    use animus::types::ActionIntent;

    unsafe fn inspect_hash(inst: *mut AlInstance) -> String {
        let q = br#"{"kind":"inspect"}"#;
        let mut buf = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_query(inst, AlView { data: q.as_ptr(), len: q.len() }, &mut buf), AL_OK);
        let v = json::parse_bytes(std::slice::from_raw_parts(buf.data, buf.len)).unwrap();
        al_buffer_free(buf);
        v.get("state_hash").and_then(Value::as_str).unwrap().to_string()
    }

    unsafe fn take_snapshot(inst: *mut AlInstance) -> Vec<u8> {
        let mut buf = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_snapshot(inst, &mut buf), AL_OK);
        let bytes = std::slice::from_raw_parts(buf.data, buf.len).to_vec();
        al_buffer_free(buf);
        bytes
    }

    unsafe fn register_provider_json(inst: *mut AlInstance, body: &str) -> AlStatus {
        al_register_provider(inst, AlView { data: body.as_ptr(), len: body.len() })
    }

    unsafe {
        // 1. Duplicate `agent.create` -> AL_CONFLICT with no extra `agent.created` in outbox; state unchanged.
        let inst = scout();
        assert_eq!(polled(inst).iter().map(kind).collect::<Vec<_>>(), ["agent.created"]);
        let hash_before = inspect_hash(inst);
        assert_eq!(send(inst, r#"{"type":"agent.create","agent_id":"agent:c1","archetype":"scout"}"#), AL_CONFLICT);
        assert!(polled(inst).is_empty(), "duplicate agent.create must not enqueue a second agent.created");
        assert_eq!(inspect_hash(inst), hash_before);

        // 2. `al_register_provider`: same-owner AL_OK, conflicting-owner AL_CONFLICT, and atomic multi-scope rejection.
        assert_eq!(register_provider_json(inst, r#"{"id":"world:a","authority_scopes":["world.facts"]}"#), AL_OK);
        assert_eq!(register_provider_json(inst, r#"{"id":"world:a","authority_scopes":["world.facts"]}"#), AL_OK);
        let hash_before_conflict = inspect_hash(inst);
        assert_eq!(
            register_provider_json(inst, r#"{"id":"world:b","authority_scopes":["world.fresh","world.facts"]}"#),
            AL_CONFLICT,
            "conflicting scope is refused"
        );
        assert_eq!(inspect_hash(inst), hash_before_conflict, "multi-scope conflict must not partially claim world.fresh");
        assert_eq!(
            register_provider_json(inst, r#"{"id":"world:c","authority_scopes":["world.fresh"]}"#),
            AL_OK,
            "world.fresh stayed free after world:b's rejected multi-scope registration"
        );
        al_destroy(inst);

        // 3. `al_snapshot` / `al_restore` twin parity at once and across `al_step` / `al_poll` after numeric-ID live
        // registrations (`activity.5`, `intent.5`, `assignment.5`).
        let make_twin = || {
            let config = br#"{"id":"abi:numeric","seed":19}"#;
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
                eligibility: BTreeMap::from([("ridge.reachable".to_string(), Value::Bool(true))]),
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
            inst
        };

        let live = make_twin();
        assert_eq!(send(live, r#"{"type":"agent.create","agent_id":"agent:a","archetype":"scout"}"#), AL_OK);
        assert_eq!(send(live, r#"{"type":"agent.create","agent_id":"agent:b","archetype":"scout"}"#), AL_OK);
        let _ = polled(live);

        {
            let k = kernel(live);
            k.start_activity(ActivityInstance::new("activity.5", "def:watch", "agent:a", 4, 0)).unwrap();
            let mut routine = RoutineDef::new("routine:shift", "def:shift", "agent:a", 1, 1);
            routine.max_overlap = 10;
            k.register_routine(routine).unwrap();

            k.submit_intent(ActionIntent {
                intent_id: "intent.5".into(),
                agent_id: "agent:b".into(),
                action_type: "scout_ridge".into(),
                parameters: Value::Null,
                requested_tick: 0,
                deadline_tick: Some(50),
                expected_revisions: BTreeMap::new(),
                idempotency_key: "abi-num/intent.5".into(),
                execution_epoch: 1,
                status: IntentStatus::Dispatched,
                executor_id: animus::DEFAULT_EXECUTOR.into(),
                progress: 0,
                reservations: vec![],
            })
            .unwrap();
            // Clear intent.5 from take_dispatched so both twins start with identical outboxes.
            let _ = k.take_dispatched();

            let mut col = CollectiveAgent::new("collective:watch");
            col.members.insert("agent:a".into());
            col.members.insert("agent:b".into());
            col.delegated_scopes.insert("patrol".into());
            col.compulsory_scopes.insert("patrol".into());
            col.assignment_scope = "patrol".into();
            col.autonomous = true;
            k.register_collective(col).unwrap();
            k.propose_assignment(AssignmentRecord {
                assignment_id: "assignment.5".into(),
                issuer_id: "collective:watch".into(),
                recipient_id: "agent:b".into(),
                activity_def_id: "manual_post".into(),
                scope: "patrol".into(),
                priority_class: 1,
                deadline_tick: Some(50),
                compulsory: true,
                status: AssignmentStatus::Proposed,
                cause: "manual".into(),
            })
            .unwrap();
        }

        let snap = take_snapshot(live);
        let restored = make_twin();
        assert_eq!(al_restore(restored, AlView { data: snap.as_ptr(), len: snap.len() }), AL_OK);
        assert_eq!(inspect_hash(restored), inspect_hash(live), "al_restore matches live state_hash immediately");

        for inst in [live, restored] {
            assert_eq!(send(inst, r#"{"type":"observation","recipient":"agent:a","subject":"ridge","predicate":"reachable","value":true,"tick":1,"source":"host","confidence":1000}"#), AL_OK);
            assert_eq!(send(inst, r#"{"type":"observation","recipient":"collective:watch","subject":"ridge","predicate":"reachable","value":true,"tick":1,"source":"host","confidence":1000}"#), AL_OK);
            assert_eq!(al_step(inst, 1, 100), AL_OK);
        }

        let out_live = polled(live);
        let out_restored = polled(restored);
        assert_eq!(out_restored, out_live, "live and restored C ABI twins emit identical outbox messages");
        assert!(
            out_live.iter().any(|m| kind(m) == "intent" && m.get("intent_id") == Some(&Value::from("intent.6"))),
            "next dispatched intent is intent.6: {out_live:?}"
        );
        for inst in [live, restored] {
            let k = kernel(inst);
            assert!(k.activities.contains_key("activity.5") && k.activities.contains_key("activity.6"));
            assert!(k.intents.contains_key("intent.5") && k.intents.contains_key("intent.6"));
            assert!(k.assignments.contains_key("assignment.5") && k.assignments.contains_key("assignment.6"));
        }
        assert_eq!(inspect_hash(restored), inspect_hash(live), "live and restored C ABI twins match state_hash after al_step");

        al_destroy(live);
        al_destroy(restored);

        // 4. `al_snapshot` / `al_restore` also preserves non-zero `next_assignment_seq` when `assignments` is empty.
        let live2 = make_twin();
        assert_eq!(send(live2, r#"{"type":"agent.create","agent_id":"agent:a","archetype":"scout"}"#), AL_OK);
        let _ = polled(live2);
        {
            let k = kernel(live2);
            let mut col = CollectiveAgent::new("collective:watch");
            col.members.insert("agent:a".into());
            col.delegated_scopes.insert("patrol".into());
            col.assignment_scope = "patrol".into();
            col.autonomous = true;
            k.register_collective(col).unwrap();
            k.next_assignment_seq = 2;
        }
        let snap2 = take_snapshot(live2);
        let restored2 = make_twin();
        assert_eq!(al_restore(restored2, AlView { data: snap2.as_ptr(), len: snap2.len() }), AL_OK);
        assert_eq!(inspect_hash(restored2), inspect_hash(live2), "non-zero next_assignment_seq with empty assignments survives al_restore");
        for inst in [live2, restored2] {
            assert_eq!(send(inst, r#"{"type":"observation","recipient":"collective:watch","subject":"ridge","predicate":"reachable","value":true,"tick":1,"source":"host","confidence":1000}"#), AL_OK);
            assert_eq!(al_step(inst, 1, 100), AL_OK);
        }
        assert!(kernel(live2).assignments.contains_key("assignment.2"));
        assert!(kernel(restored2).assignments.contains_key("assignment.2"));
        assert_eq!(inspect_hash(restored2), inspect_hash(live2));
        al_destroy(live2);
        al_destroy(restored2);
    }
}

/// AN-R02.T5 / spec §16: nullable argument errors, output ownership, and the pause/drain lifecycle.
#[test]
fn pause_drain_null_arguments_and_unknown_query_are_answered_with_their_status() {
    use std::ptr::{null, null_mut};
    let view = |s: &'static str| AlView { data: s.as_ptr(), len: s.len() };
    let empty = AlBuffer { data: null_mut(), len: 0 };
    unsafe {
        assert_eq!(al_abi_version(), AL_ABI_VERSION);
        assert_eq!(al_create(view("{}"), null_mut()), AL_INVALID_ARGUMENT);
        assert_eq!(al_register_provider(null_mut(), view("{}")), AL_INVALID_ARGUMENT);
        assert_eq!(al_register_executor(null_mut(), view("{}")), AL_INVALID_ARGUMENT);
        assert_eq!(al_start(null_mut()), AL_INVALID_ARGUMENT);
        assert_eq!(al_step(null_mut(), 1, 100), AL_INVALID_ARGUMENT);
        assert_eq!(al_receive(null_mut(), view("{}")), AL_INVALID_ARGUMENT);
        assert_eq!(al_restore(null_mut(), view("{}")), AL_INVALID_ARGUMENT);
        assert_eq!(al_pause(null_mut()), AL_INVALID_ARGUMENT);
        assert_eq!(al_drain(null_mut()), AL_INVALID_ARGUMENT);
        let mut marker = 42_u8;
        let mut untouched = AlBuffer { data: &mut marker, len: 7 };
        assert_eq!(al_poll(null_mut(), &mut untouched), AL_INVALID_ARGUMENT);
        assert_eq!(al_query(null_mut(), view("{}"), &mut untouched), AL_INVALID_ARGUMENT);
        assert_eq!(al_snapshot(null_mut(), &mut untouched), AL_INVALID_ARGUMENT);
        assert_eq!(untouched.data, &mut marker as *mut u8);
        assert_eq!(untouched.len, 7);
        assert_eq!(marker, 42);

        let mut inst = std::ptr::NonNull::<AlInstance>::dangling().as_ptr();
        assert_eq!(al_create(view("{"), &mut inst), AL_INVALID_ARGUMENT);
        assert!(inst.is_null(), "failed creation clears the output handle");
        al_destroy(inst);
        al_buffer_free(empty);
        assert_eq!(al_create(AlView { data: null(), len: 3 }, &mut inst), AL_INVALID_ARGUMENT);
        assert!(inst.is_null());
        assert_eq!(al_create(view("{}"), &mut inst), AL_OK);
        assert_eq!(al_pause(inst), AL_INVALID_STATE);
        assert_eq!(al_drain(inst), AL_INVALID_STATE);
        assert_eq!(al_step(inst, 1, 100), AL_INVALID_STATE);
        assert_eq!(al_register_provider(inst, view("{}")), AL_INVALID_ARGUMENT);
        assert_eq!(al_register_executor(inst, view("{}")), AL_INVALID_ARGUMENT);
        assert_eq!(al_restore(inst, AlView { data: null(), len: 1 }), AL_INVALID_ARGUMENT);
        assert_eq!(al_start(inst), AL_OK);
        assert_eq!(al_start(inst), AL_INVALID_STATE);
        al_destroy(inst);

        let inst = scout();
        assert_eq!(al_poll(inst, null_mut()), AL_INVALID_ARGUMENT);
        assert_eq!(al_query(inst, view("{}"), null_mut()), AL_INVALID_ARGUMENT);
        assert_eq!(al_snapshot(inst, null_mut()), AL_INVALID_ARGUMENT);
        assert_eq!(polled(inst).iter().map(kind).collect::<Vec<_>>(), ["agent.created"], "null out does not consume the message");
        let mut result = untouched;
        assert_eq!(al_query(inst, view(r#"{"kind":"absent"}"#), &mut result), AL_INVALID_ARGUMENT);
        assert!(result.data.is_null());
        assert_eq!(result.len, 0);
        let inspect = |inst| {
            let mut out = empty;
            assert_eq!(al_query(inst, view("{}"), &mut out), AL_OK);
            let v = json::parse_bytes(std::slice::from_raw_parts(out.data, out.len)).unwrap();
            al_buffer_free(out);
            v
        };
        assert_eq!(al_pause(inst), AL_OK);
        assert_eq!(inspect(inst).get("state").and_then(Value::as_str), Some("PAUSED"));
        assert_eq!(al_pause(inst), AL_INVALID_STATE);
        assert_eq!(al_step(inst, 1, 100), AL_INVALID_STATE);
        assert_eq!(al_start(inst), AL_OK);
        assert_eq!(send(inst, r#"{"type":"observation","recipient":"agent:c1","subject":"ridge","predicate":"reachable","value":true,"tick":1,"source":"host","confidence":1000}"#), AL_OK);
        assert_eq!(al_drain(inst), AL_OK);
        assert_eq!(al_pause(inst), AL_INVALID_STATE);
        assert_eq!(al_start(inst), AL_INVALID_STATE);
        assert_eq!(al_step(inst, 1, 100), AL_OK);
        let state = inspect(inst);
        assert_eq!(state.get("tick"), Some(&Value::Int(1)));
        assert_eq!(state.get("state").and_then(Value::as_str), Some("DRAINING"));
        assert!(polled(inst).is_empty(), "a reachable ridge cannot produce a new intent during drain");
        al_destroy(inst);
    }
}

/// SYS-R04.T6: the public header is the contract a foreign client compiles against (spec 16: "Define the following
/// status codes in the public header"). Every `AL_*` constant it defines is exactly the number the library returns,
/// and neither side names one the other does not.
#[test]
fn the_public_header_defines_the_status_codes_the_library_returns() {
    let header = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("include").join("animus_sdk.h"))
        .expect("include/animus_sdk.h is readable");
    let mut defined: Vec<(String, i64)> = Vec::new();
    for line in header.lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some("#define") {
            continue;
        }
        let name = words.next().unwrap_or_default().to_string();
        let value = words.next().unwrap_or_default();
        if !name.starts_with("AL_") {
            continue;
        }
        let digits = value.trim_end_matches(|c: char| c == 'u' || c == 'U');
        let number = digits.parse().unwrap_or_else(|_| panic!("{}: {} is not a whole number", name, value));
        defined.push((name, number));
    }
    let library: BTreeMap<&str, i64> = [
        ("AL_ABI_VERSION", AL_ABI_VERSION as i64),
        ("AL_OK", AL_OK as i64),
        ("AL_EMPTY", AL_EMPTY as i64),
        ("AL_PENDING", AL_PENDING as i64),
        ("AL_INVALID_ARGUMENT", AL_INVALID_ARGUMENT as i64),
        ("AL_INVALID_STATE", AL_INVALID_STATE as i64),
        ("AL_UNSUPPORTED", AL_UNSUPPORTED as i64),
        ("AL_CONFLICT", AL_CONFLICT as i64),
        ("AL_NOT_FOUND", AL_NOT_FOUND as i64),
        ("AL_BUDGET_EXHAUSTED", AL_BUDGET_EXHAUSTED as i64),
        ("AL_BACKPRESSURE", AL_BACKPRESSURE as i64),
        ("AL_INTERNAL_ERROR", AL_INTERNAL_ERROR as i64),
    ]
    .into_iter()
    .collect();
    let mut header_names: Vec<&str> = defined.iter().map(|(name, _)| name.as_str()).collect();
    header_names.sort_unstable();
    assert_eq!(header_names, library.keys().copied().collect::<Vec<_>>(), "the header and the library name the same constants");
    for (name, number) in &defined {
        assert_eq!(library[name.as_str()], *number, "{name}: the header's number is the one the library returns");
    }
}

/// The directory that holds the library this test was built with.
///
/// `cargo test` builds the cdylib with the test but does not copy it up to `target/<profile>`; only `cargo build` does.
/// So it is looked for where the build leaves it, under the nearest ancestor of this test's executable that holds one:
/// the directory itself, `deps/` (the classic layout) and `build/<package>/<unit>/out/` (the build-directory layout, where
/// the library's unit is a sibling of the test's). Of those the most recently built is the one this run built, so an
/// older copy a past `cargo build` left in the profile directory is not preferred over it.
fn library_dir(lib_name: &str) -> std::path::PathBuf {
    use std::path::PathBuf;
    let exe = std::env::current_exe().expect("current_exe");
    for dir in exe.ancestors().skip(1) {
        let mut found: Vec<PathBuf> = [dir.to_path_buf(), dir.join("deps")]
            .into_iter()
            .map(|d| d.join(lib_name))
            .filter(|p| p.is_file())
            .collect();
        if let Ok(units) = std::fs::read_dir(dir.join("build").join(env!("CARGO_PKG_NAME"))) {
            found.extend(
                units
                    .flatten()
                    .map(|u| u.path().join("out").join(lib_name))
                    .filter(|p| p.is_file()),
            );
        }
        let built = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Some(newest) = found.into_iter().max_by_key(built) {
            return newest.parent().expect("a file has a directory").to_path_buf();
        }
    }
    panic!("no {lib_name} built under any ancestor of {}", exe.display())
}

/// SYS-R04.T6 / V-020: compiles and executes a real C11 client (`tests/c_smoke.c`) against `include/animus_sdk.h`
/// and the built `animus` shared library (`cdylib`), as a foreign-language host does (spec 16: "A foreign-language
/// client creates, steps, queries, and destroys an instance without invalid memory access"; V-020). The client is
/// handed one fixture the harness writes: a snapshot of a schema version this library does not read, with a valid
/// checksum, so that refusal (spec 16: "Reject incompatible major versions"; spec 17: "Reject incompatible state
/// without changing the source snapshot") is exercised from outside the library.
#[test]
fn a_client_compiled_against_the_public_header_owns_releases_refuses_and_lives_the_lifecycle() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let include_dir = manifest_dir.join("include");
    let c_src = manifest_dir.join("tests").join("c_smoke.c");

    #[cfg(target_os = "windows")]
    let lib_name = "animus.dll";
    #[cfg(target_os = "macos")]
    let lib_name = "libanimus.dylib";
    #[cfg(all(unix, not(target_os = "macos")))]
    let lib_name = "libanimus.so";

    let target_profile_dir = library_dir(lib_name);
    let lib_file = target_profile_dir.join(lib_name);

    // The fixture: this kernel's own snapshot with its schema version raised past what the library reads, and the
    // checksum of that body, so that only the version can be the reason of the refusal.
    let unique = format!("animus_c_smoke_{}", std::process::id());
    #[cfg(target_os = "windows")]
    let out_bin = std::env::temp_dir().join(format!("{unique}.exe"));
    #[cfg(not(target_os = "windows"))]
    let out_bin = std::env::temp_dir().join(&unique);
    let fixture = std::env::temp_dir().join(format!("{unique}_unsupported_schema.json"));
    unsafe {
        let mut inst: *mut AlInstance = std::ptr::null_mut();
        assert_eq!(al_create(AlView { data: b"{}".as_ptr(), len: 2 }, &mut inst), AL_OK);
        let mut buffer = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_snapshot(inst, &mut buffer), AL_OK);
        let snapshot = std::str::from_utf8(std::slice::from_raw_parts(buffer.data, buffer.len)).unwrap().to_string();
        al_buffer_free(buffer);
        al_destroy(inst);
        let mut snap: Value = json::parse_bytes(snapshot.as_bytes()).unwrap();
        let Value::Map(fields) = &mut snap else { panic!("a snapshot is an object") };
        let body = fields.get_mut("body").expect("a snapshot carries its body");
        let later = body.get("schema_version").and_then(Value::as_int).expect("the body names its schema version") + 1;
        let Value::Map(body_fields) = &mut *body else { panic!("a snapshot body is an object") };
        body_fields.insert("schema_version".into(), later.into());
        let checksum = json::hash(body);
        fields.insert("checksum".into(), checksum.into());
        std::fs::write(&fixture, json::encode(&snap)).expect("the fixture is written");
    }

    let compiler = ["gcc", "clang", "cc"]
        .into_iter()
        .find(|cc| Command::new(cc).arg("--version").output().map(|o| o.status.success()).unwrap_or(false))
        .expect("a C compiler (gcc, clang, or cc) must be available to run the C11 ABI smoke test");

    let mut compile_cmd = Command::new(compiler);
    compile_cmd
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-I")
        .arg(&include_dir)
        .arg(&c_src)
        .arg(&lib_file)
        .arg("-o")
        .arg(&out_bin);
    #[cfg(all(unix, not(target_os = "macos")))]
    compile_cmd.arg(format!("-Wl,-rpath,{}", target_profile_dir.display()));
    #[cfg(target_os = "macos")]
    compile_cmd.arg(format!("-Wl,-rpath,{}", target_profile_dir.display()));

    let compile_out = compile_cmd.output().expect("failed to invoke C compiler");
    assert!(
        compile_out.status.success(),
        "C11 compilation with {compiler} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let mut run_cmd = Command::new(&out_bin);
    run_cmd.arg(&fixture);
    #[cfg(target_os = "windows")]
    {
        let existing_path = std::env::var_os("PATH").unwrap_or_default();
        let mut new_path = target_profile_dir.as_os_str().to_os_string();
        new_path.push(";");
        new_path.push(existing_path);
        run_cmd.env("PATH", new_path);
    }
    let run_out = run_cmd.output().expect("failed to run compiled C11 smoke binary");
    let _ = std::fs::remove_file(&out_bin);
    let _ = std::fs::remove_file(&fixture);
    assert!(
        run_out.status.success(),
        "compiled C11 smoke test failed (exit {:?}):\nstdout: {}\nstderr: {}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "V-020 C ABI: ownership, buffer release, error handling and lifecycle passed"
    );
}

/// tw 410 (ANIMUS §15: "Implement the following adapter operations when the applicable capabilities are enabled:
/// Attach, Detach, Observe, Execute, Interrupt, Checkpoint, Publish interest"): `HostAdapter` exposes observe,
/// interrupt, checkpoint, and publish_interest, and `AnimusKernel` drives all seven operations through the real
/// runtime path without moving decision state into the adapter.
#[test]
fn host_adapter_supports_observe_interrupt_checkpoint_and_publish_interest() {
    use animus::agency::ActivityInstance;
    use animus::beliefs::Observation;
    use animus::kernel::{AnimusKernel, HostAdapter, KernelConfig};
    use animus::life::{FidelityPolicy, FidelityRule, ObservationDetail, ProfileSettings};
    use animus::motivation::{AgentActionDef, GoalDef};
    use animus::types::{ActionIntent, AgentRecord, FidelityProfile};
    use std::collections::{BTreeMap, BTreeSet};

    struct RichAdapter {
        id: String,
        attached: Vec<String>,
        pending_obs: Vec<Observation>,
        pending_interest: BTreeMap<String, i64>,
        executed: Vec<ActionIntent>,
        interrupted: Vec<(String, String, String)>,
        checkpoints: BTreeMap<String, Value>,
    }

    impl HostAdapter for RichAdapter {
        fn adapter_id(&self) -> &str { &self.id }
        fn attach(&mut self, agent_id: &str) {
            if !self.attached.iter().any(|a| a == agent_id) {
                self.attached.push(agent_id.into());
            }
        }
        fn detach(&mut self, agent_id: &str) { self.attached.retain(|a| a != agent_id); }
        fn on_intent(&mut self, intent: &ActionIntent) { self.executed.push(intent.clone()); }
        fn attached_agents(&self) -> Vec<String> { self.attached.clone() }
        fn observe(&mut self) -> Vec<Observation> { std::mem::take(&mut self.pending_obs) }
        fn interrupt(&mut self, agent_id: &str, conflict_scope: &str, cause: &str) -> nexus::Result<bool> {
            self.interrupted.push((agent_id.into(), conflict_scope.into(), cause.into()));
            Ok(true)
        }
        fn checkpoint(&self, agent_id: &str) -> Option<Value> { self.checkpoints.get(agent_id).cloned() }
        fn publish_interest(&mut self) -> BTreeMap<String, i64> { std::mem::take(&mut self.pending_interest) }
    }

    let mut k = AnimusKernel::new(KernelConfig::new("adapter-full", 7));
    k.goals.push(GoalDef {
        id: "g:patrol".into(),
        priority_class: 10,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: BTreeMap::from([("gate.checked".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::from([("gate.open".into(), true.into())]),
        terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "check_gate".into(),
        preconditions: BTreeMap::from([("gate.open".into(), true.into())]),
        predicted_effects: BTreeMap::from([("gate.checked".into(), true.into())]),
        cost: 1,
        duration_ticks: 3,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![],
    });
    k.fidelity_policy = Some(FidelityPolicy {
        profiles: BTreeMap::from([(
            "embodied".into(),
            ProfileSettings { decision_interval: 1, observes: ObservationDetail::All, executor: "executor:host".into(), max_agents: 10 },
        )]),
        rules: vec![FidelityRule {
            id: "r:near".into(),
            profile: FidelityProfile::Embodied,
            min_demand: 800,
            min_significance: 0,
            archetypes: BTreeSet::new(),
        }],
        default_profile: FidelityProfile::Individual,
        hysteresis: 0,
        min_residence_ticks: 0,
    });
    k.create_agent(AgentRecord::new("agent:1", "guard")).unwrap();
    k.start().unwrap();

    let mut adapter = RichAdapter {
        id: "host:godot".into(),
        attached: vec![],
        pending_obs: vec![Observation {
            recipient: "agent:1".into(),
            subject: "gate".into(),
            predicate: "open".into(),
            value: true.into(),
            tick: 1,
            source: "host:sensor".into(),
            confidence: 1000,
            expiry_tick: None,
            evidence: Value::Null,
        }],
        pending_interest: BTreeMap::from([("agent:1".into(), 900)]),
        executed: vec![],
        interrupted: vec![],
        checkpoints: BTreeMap::from([("agent:1".into(), Value::map([("anim_frame", 42.into())]))]),
    };
    adapter.attach("agent:1");
    assert_eq!(adapter.attached_agents(), vec!["agent:1"]);

    // Step through adapter: Publish interest raises fidelity to Embodied, Observe delivers gate.open,
    // Execute delivers check_gate intent to the adapter.
    k.step_with_adapter(1, 10, &mut adapter).unwrap();
    assert_eq!(k.agents["agent:1"].fidelity, FidelityProfile::Embodied, "publish_interest drove fidelity transition");
    assert_eq!(k.beliefs["agent:1"].get("gate", "open"), &Value::Bool(true), "observe delivered host observation");
    assert_eq!(adapter.executed.len(), 1, "execute handed dispatched intent to host adapter");
    let intent_id = adapter.executed[0].intent_id.clone();

    // Start an activity holding the running intent, capture checkpoint combining kernel & adapter state.
    let mut act = ActivityInstance::new("act.1", "patrol", "agent:1", 3, 1);
    act.conflict_scope = "duty".into();
    act.active_intent_ids = vec![intent_id.clone()];
    k.start_activity(act).unwrap();
    let cp = k.checkpoint_with_adapter("agent:1", &adapter).unwrap();
    assert_eq!(cp.get("host_checkpoint").and_then(|v| v.get("anim_frame")).and_then(Value::as_int), Some(42));
    assert_eq!(cp.get("agent_id").and_then(Value::as_str), Some("agent:1"));

    // Interrupting the activity forwards the cancellation to adapter.interrupt during sync_host_adapter.
    k.interrupt_for_urgent("agent:1", "duty", "alarm").unwrap();
    k.sync_host_adapter(&mut adapter).unwrap();
    assert_eq!(adapter.interrupted.len(), 1, "interrupt must notify host adapter");
    assert_eq!(adapter.interrupted[0].0, "agent:1");
    assert_eq!(adapter.interrupted[0].2, "SUSPENDED");

    // Detach removes representation without removing the persistent agent.
    adapter.detach("agent:1");
    assert!(adapter.attached_agents().is_empty());
    assert!(k.agents.contains_key("agent:1"));
}
