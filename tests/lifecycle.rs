//! Instance lifecycle initialization, state transitions, graceful draining, shutdown, and failure
//! handling (ANIMUS SPECIFICATION.md §5.2; tw 404).

use animus::agency::{ActivityInstance, AssignmentRecord, CollectiveAgent};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{ActionIntent, ActionOutcome, AgentRecord, InstanceState, IntentStatus};
use animus::world_provider::ReferenceGraphWorld;
use nexus::{ErrorCode, Value};
use std::collections::{BTreeMap, BTreeSet};

fn minimal_kernel(id: &str) -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new(id, 7));
    k.goals.push(GoalDef {
        id: "g:work".into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: BTreeMap::from([("done".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::new(),
        terms: Vec::new(),
    });
    k.actions.push(AgentActionDef {
        id: "a:work".into(),
        preconditions: BTreeMap::new(),
        predicted_effects: BTreeMap::from([("done".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: Vec::new(),
        interruptible: true,
        parameters: Vec::new(),
    });
    k.create_agent(AgentRecord::new("agent:1", "worker")).unwrap();
    k
}

#[test]
fn lifecycle_initializes_drains_records_outstanding_work_stops_and_rejects_invalid_state_operations() {
    let mut k = minimal_kernel("life:1");
    assert_eq!(k.state, InstanceState::Created);
    assert_eq!(k.step(1, 10).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.pause().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.drain().unwrap_err().code, ErrorCode::InvalidTransition);

    // Pre-existing overdue intent is reconciled during initialization step 8 before entering Ready.
    let overdue = ActionIntent {
        intent_id: "intent:pre".into(),
        agent_id: "agent:1".into(),
        action_type: "a:work".into(),
        parameters: Value::Map(BTreeMap::new().into()),
        requested_tick: 0,
        deadline_tick: Some(-1),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "k/pre".into(),
        execution_epoch: 1,
        status: IntentStatus::Dispatched,
        executor_id: "executor:default".into(),
        progress: 0,
        reservations: vec![],
    };
    k.submit_intent(overdue).unwrap();

    // 10-step initialization transitions Created -> Initializing -> Ready.
    k.initialize().unwrap();
    assert_eq!(k.state, InstanceState::Ready);
    assert_eq!(k.intents["intent:pre"].status, IntentStatus::Reconciling, "step 8 reconciles overdue operations");
    assert_eq!(k.initialize().unwrap_err().code, ErrorCode::InvalidTransition, "cannot initialize twice");
    assert_eq!(k.step(1, 10).unwrap_err().code, ErrorCode::InvalidTransition, "cannot step in Ready");

    // Settle the pre-existing intent so tick 1 dispatches fresh work.
    k.apply_outcome(ActionOutcome {
        intent_id: "intent:pre".into(),
        outcome_id: "out:pre".into(),
        status: IntentStatus::Cancelled,
        completion_tick: 0,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "RECONCILED".into(),
    })
    .unwrap();

    // Ready -> Running -> Paused -> Running
    k.start().unwrap();
    assert_eq!(k.state, InstanceState::Running);
    assert_eq!(k.start().unwrap_err().code, ErrorCode::InvalidTransition);
    k.pause().unwrap();
    assert_eq!(k.state, InstanceState::Paused);
    assert_eq!(k.step(1, 10).unwrap_err().code, ErrorCode::InvalidTransition);
    k.start().unwrap();
    assert_eq!(k.state, InstanceState::Running);

    // Dispatch one intent on tick 1 and leave it running.
    k.step(1, 10).unwrap();
    let dispatched = k.take_dispatched();
    assert_eq!(dispatched.len(), 1);
    let running_id = dispatched[0].intent_id.clone();

    // Enter graceful drain: records outstanding work, refuses new work, allows settling outcomes, suppresses new intents.
    k.drain().unwrap();
    assert_eq!(k.state, InstanceState::Draining);
    assert_eq!(k.drain_outstanding_work(), vec![running_id.clone()]);
    assert_eq!(k.pause().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.start().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.create_agent(AgentRecord::new("agent:late", "worker")).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(
        k.start_activity(ActivityInstance::new("act:late", "work", "agent:1", 1, 1)).unwrap_err().code,
        ErrorCode::InvalidTransition
    );
    let mut g = CollectiveAgent::new("group:1");
    g.members.insert("agent:1".into());
    g.delegated_scopes.insert("ops".into());
    k.register_collective(g).unwrap();
    assert_eq!(
        k.propose_assignment(AssignmentRecord {
            assignment_id: "asgn:late".into(),
            issuer_id: "group:1".into(),
            recipient_id: "agent:1".into(),
            activity_def_id: "work".into(),
            scope: "ops".into(),
            priority_class: 1,
            deadline_tick: Some(10),
            compulsory: false,
            status: animus::AssignmentStatus::Proposed,
            cause: "test".into(),
        })
        .unwrap_err()
        .code,
        ErrorCode::InvalidTransition
    );
    assert_eq!(
        k.submit_intent(ActionIntent {
            intent_id: "intent:late".into(),
            agent_id: "agent:1".into(),
            action_type: "a:work".into(),
            parameters: Value::Map(BTreeMap::new().into()),
            requested_tick: 1,
            deadline_tick: None,
            expected_revisions: BTreeMap::new(),
            idempotency_key: "k/late".into(),
            execution_epoch: 1,
            status: IntentStatus::Proposed,
            executor_id: "executor:default".into(),
            progress: 0,
            reservations: vec![],
        })
        .unwrap_err()
        .code,
        ErrorCode::InvalidTransition
    );

    // Cannot stop while outstanding intents remain.
    assert_eq!(k.stop().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.state, InstanceState::Draining);

    // Stepping while draining suppresses new intents.
    k.step(2, 10).unwrap();
    assert!(k.take_dispatched().is_empty());

    // Settle the outstanding intent, then complete shutdown to Stopped.
    k.apply_outcome(ActionOutcome {
        intent_id: running_id,
        outcome_id: "out:1".into(),
        status: IntentStatus::Committed,
        completion_tick: 2,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "OK".into(),
    })
    .unwrap();
    assert!(k.drain_outstanding_work().is_empty());
    k.stop().unwrap();
    assert_eq!(k.state, InstanceState::Stopped);

    // Stopped rejects operational transitions and new mutations.
    assert_eq!(k.start().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.step(3, 10).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.drain().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.pause().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.stop().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.create_agent(AgentRecord::new("agent:after", "worker")).unwrap_err().code, ErrorCode::InvalidTransition);
}

#[test]
fn failed_initialization_enters_failed_state_and_refuses_operations() {
    // 1. Invalid configuration fails initialization and enters Failed.
    let mut bad_cfg = KernelConfig::new("", 1);
    bad_cfg.max_agents = 0;
    let mut k = AnimusKernel::new(bad_cfg);
    assert_eq!(k.initialize().unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k.state, InstanceState::Failed);
    assert_eq!(k.start().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.step(1, 10).unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.drain().unwrap_err().code, ErrorCode::InvalidTransition);
    assert_eq!(k.create_agent(AgentRecord::new("a", "w")).unwrap_err().code, ErrorCode::InvalidTransition);

    // 2. Duplicate goal schema id fails initialization and enters Failed.
    let mut k2 = minimal_kernel("life:dup");
    let dup = k2.goals[0].clone();
    k2.goals.push(dup);
    assert_eq!(k2.start().unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(k2.state, InstanceState::Failed);

    // 3. Unavailable world provider fails initialization step 7 and enters Failed.
    let mut k3 = AnimusKernel::new(KernelConfig::new("life:prov", 1));
    let mut w = ReferenceGraphWorld::new("world:down");
    k3.register_provider(Box::new(w.clone())).unwrap();
    // Simulate provider becoming unavailable before initialize step 7.
    k3.provider_mut("world:down").unwrap();
    let mut k4 = AnimusKernel::new(KernelConfig::new("life:prov2", 1));
    w.unavailable = true;
    k4.register_provider(Box::new(w)).unwrap();
    assert_eq!(k4.initialize().unwrap_err().code, ErrorCode::ProviderUnavailable);
    assert_eq!(k4.state, InstanceState::Failed);
}
