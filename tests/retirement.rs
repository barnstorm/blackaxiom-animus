//! Historical 558, spec §7.2 / NEXUS §8: an authorized host can retire an actor without reusing its identity.
use animus::abi::*;
use animus::{AgentLifecycle, AgentRecord, AnimusKernel, KernelConfig};
use nexus::{Checkpoint, ErrorCode, EventFilter, Intent, Observer, Provider, Status, Value};

fn operation(id: &str, action: &str, agent: &str) -> Intent {
    Intent {
        operation_id: id.into(), issuer_id: "test:host".into(), actor_ref: None,
        action_type: action.into(), schema_version: 1, effective_tick: None,
        expected_revisions: Default::default(), execution_epoch: None,
        parameters: Value::map([("agent_id", agent.into())]),
    }
}

#[test]
fn retirement_over_provider_contract_is_authoritative_idempotent_and_restores_tombstones() {
    let make = || AnimusKernel::new(KernelConfig::new("test:retirement", 1));
    let mut k = make();
    k.start().unwrap();
    k.create_agent(AgentRecord::new("a", "test")).unwrap();
    k.create_agent(AgentRecord::new("b", "test")).unwrap();
    let retire = operation("retire-a", "agent.retire", "a");
    let denied = Intent { actor_ref: Some("b".into()), operation_id: "unauthorized".into(), ..retire.clone() };
    let refusal = k.submit(&denied).unwrap();
    assert_eq!((refusal.status, refusal.code), (Status::Rejected, Some(ErrorCode::NotAuthorised)));
    assert_eq!(k.agents["a"].lifecycle, AgentLifecycle::Active);
    let unknown = k.submit(&operation("unknown", "agent.retire", "missing")).unwrap();
    assert_eq!((unknown.status, unknown.code), (Status::Rejected, Some(ErrorCode::UnknownReference)));

    let old_shape = Intent { schema_version: 2, operation_id: "wrong-schema".into(), ..retire.clone() };
    let wrong_schema = k.submit(&old_shape).unwrap();
    assert_eq!((wrong_schema.status, wrong_schema.code), (Status::Rejected, Some(ErrorCode::IncompatibleVersion)));
    k.register_routine(animus::RoutineDef::new("routine:a", "a", "shift", 1, 1)).unwrap();
    let action = animus::ActionIntent {
        intent_id: "work:a".into(), agent_id: "a".into(), action_type: "start".into(), parameters: Value::Null,
        requested_tick: 0, deadline_tick: None, expected_revisions: Default::default(), idempotency_key: "work:a".into(),
        execution_epoch: 1, status: animus::IntentStatus::Proposed, executor_id: animus::DEFAULT_EXECUTOR.into(), progress: 0, reservations: vec![],
    };
    k.submit_intent(action.clone()).unwrap();
    let busy = k.submit(&operation("unsafe-to-retire", "agent.retire", "a")).unwrap();
    assert_eq!((busy.status, busy.code), (Status::Rejected, Some(ErrorCode::InvalidTransition)));
    assert_eq!(k.agents["a"].lifecycle, AgentLifecycle::Active);
    k.apply_outcome(animus::ActionOutcome { intent_id: action.intent_id.clone(), outcome_id: "work:ended".into(), status: animus::IntentStatus::Committed, completion_tick: 0, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();

    let receipt = k.submit(&retire).unwrap();
    assert_eq!(receipt.status, Status::Completed);
    assert_eq!(k.agents["a"].lifecycle, AgentLifecycle::Retired);
    assert_eq!(k.agents["b"].lifecycle, AgentLifecycle::Active);
    assert_eq!(k.status("retire-a").unwrap(), receipt);
    assert_eq!(k.submit(&retire).unwrap(), receipt);
    let conflict = operation("retire-a", "agent.retire", "b");
    assert_eq!(k.submit(&conflict).unwrap_err().code, ErrorCode::DuplicateConflict);
    let events = k.read_events(nexus::journal::DECISION, 0, None, &EventFilter::any(), &Observer::unrestricted("test:host"), 20).unwrap();
    let retirements: Vec<_> = events.events.into_iter().filter(|e| e.event_type == "agent.retired").collect();
    assert_eq!(retirements.len(), 1);
    assert_eq!(retirements[0].subject_ids, ["a"]);
    assert_eq!(retirements[0].correlation_id.as_deref(), Some("retire-a"));
    assert_eq!(receipt.event_refs, [retirements[0].event_id.clone()]);
    let next = animus::ActionIntent { intent_id: "after-retirement".into(), ..action };
    assert_eq!(k.submit_intent(next).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.start_activity(animus::ActivityInstance::new("activity:a", "shift", "a", 1, 0)).unwrap_err().code, ErrorCode::InvalidTransition);
    k.step(2, 10).unwrap();
    assert!(k.activities.is_empty(), "a due routine cannot start work for a retired actor");

    let mut copy = make();
    copy.restore_checkpoint(&k.export_checkpoint().unwrap()).unwrap();
    assert_eq!(copy.agents["a"].lifecycle, AgentLifecycle::Retired);
    assert_eq!(copy.submit(&retire).unwrap(), receipt);
    let reused = copy.submit(&operation("new-a", "agent.create", "a")).unwrap();
    assert_eq!((reused.status, reused.code), (Status::Rejected, Some(ErrorCode::DuplicateConflict)));
    assert_eq!(copy.agents["a"].lifecycle, AgentLifecycle::Retired);
}

#[test]
fn retirement_over_c_abi_reports_lifecycle_and_keeps_tombstone_after_restore() {
    let view = |s: &'static str| AlView {data:s.as_ptr(),len:s.len()};
    let mut handle = std::ptr::null_mut();
    let mut out = AlBuffer { data: std::ptr::null_mut(), len: 0 };
    unsafe {
        assert_eq!(al_create(view("{}"), &mut handle), AL_OK);
        assert_eq!(al_start(handle), AL_OK);
        let create = view(r#"{"type":"agent.create","agent_id":"a"}"#);
        assert_eq!(al_receive(handle, create), AL_OK);
        assert_eq!(al_poll(handle, &mut out), AL_OK);
        al_buffer_free(out);
        assert_eq!(al_receive(handle, view(r#"{"type":"agent.retire"}"#)), AL_INVALID_ARGUMENT);
        assert_eq!(al_receive(handle, view(r#"{"type":"agent.retire","agent_id":"missing"}"#)), AL_NOT_FOUND);
        let retire = view(r#"{"type":"agent.retire","agent_id":"a"}"#);
        assert_eq!(al_receive(handle, retire), AL_OK);
        assert_eq!(al_poll(handle, &mut out), AL_OK);
        let notification = nexus::json::parse_bytes(std::slice::from_raw_parts(out.data, out.len)).unwrap();
        al_buffer_free(out);
        assert_eq!(notification, Value::map([("type", "agent.retired".into()), ("agent_id", "a".into())]));
        assert_eq!(al_receive(handle, retire), AL_INVALID_STATE);
        assert_eq!(al_poll(handle, &mut out), AL_EMPTY);
        assert_eq!(al_snapshot(handle, &mut out), AL_OK);
        let mut restored = std::ptr::null_mut();
        assert_eq!(al_create(view("{}"), &mut restored), AL_OK);
        assert_eq!(al_restore(restored, AlView { data: out.data, len: out.len }), AL_OK);
        al_buffer_free(out);
        assert_eq!(al_receive(restored, create), AL_CONFLICT);
        assert_eq!(al_query(restored, view(r#"{"kind":"agents"}"#), &mut out), AL_OK);
        let docs = nexus::json::parse_bytes(std::slice::from_raw_parts(out.data, out.len)).unwrap();
        al_buffer_free(out);
        assert_eq!(docs.as_list().unwrap()[0].get("lifecycle"), Some(&Value::from("retired")));
        al_destroy(restored);
        al_destroy(handle);
    }
}
