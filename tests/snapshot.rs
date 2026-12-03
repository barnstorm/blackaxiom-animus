//! A kernel restored from its snapshot is the kernel that was saved (spec 17; V-015): each intent in the state it
//! was saved in, and what the kernel keeps to explain an open intent and to go on with it (the basis, the plan
//! step, each provider's cursor, the provisional transaction it is in; addendum A11, A12).

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::{ActionIntent, AgentRecord, IntentStatus};
use animus::world_provider::{ProviderInfo, WorldProvider, WorldSnapshot};
use animus::GoapState;
use nexus::{ErrorCode, Event, Lease, NexusError, Receipt, Result, Status, Tick, Value};
use std::collections::BTreeSet;

fn tell(k: &mut AnimusKernel, agent: &str, subject: &str, predicate: &str, value: Value) {
    k.push_observation(Observation { recipient: agent.into(), subject: subject.into(), predicate: predicate.into(), value, tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null })
        .unwrap();
}

/// A soldier that marches where it believes it was ordered: its first decision dispatches an intent, and the kernel
/// keeps the basis and the plan step behind it.
fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("restore", 11));
    k.create_agent(AgentRecord::new("agent:a", "soldier")).unwrap();
    k.goals.push(GoalDef {
        id: "goal:obey".into(),
        priority_class: 5,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("agent.marched".to_string(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::default(),
        terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "action:march".into(),
        preconditions: [("{target}.ordered_to".to_string(), true.into())].into(),
        predicted_effects: GoapState::from([("agent.marched".to_string(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![ActionParam { name: "target".into(), believed: "ordered_to".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    });
    tell(&mut k, "agent:a", "site:north", "ordered_to", true.into());
    k.start().unwrap();
    k
}

/// A world whose feed has been read up to a cursor: attaching it hands the kernel that cursor (spec 5.2 step 7).
#[derive(Clone, Copy)]
struct World(u64);

impl WorldProvider for World {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "provider:world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "r0".into(), cursor: self.0, watermark: 1000, facts: vec![] })
    }
    fn watermark(&self) -> Tick {
        1000
    }
    fn poll_events(&self, _after_cursor: u64, _limit: usize) -> Result<Vec<Event>> {
        Ok(vec![])
    }
    fn query(&self, _query: &Value) -> Result<Value> {
        Ok(Value::Null)
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "read only"))
    }
    fn status(&self, command_id: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::UnknownReference, command_id))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(*self)
    }
}

const EVERY_STATUS: [IntentStatus; 11] = [
    IntentStatus::Proposed,
    IntentStatus::Validating,
    IntentStatus::Reserved,
    IntentStatus::Rejected,
    IntentStatus::Dispatched,
    IntentStatus::Running,
    IntentStatus::Cancelling,
    IntentStatus::Reconciling,
    IntentStatus::Committed,
    IntentStatus::Failed,
    IntentStatus::Cancelled,
];

fn intent(id: &str, status: IntentStatus) -> ActionIntent {
    ActionIntent {
        intent_id: id.into(),
        agent_id: "agent:a".into(),
        action_type: "action:march".into(),
        parameters: Value::map([("target", "site:north".into())]),
        requested_tick: 1,
        deadline_tick: Some(100),
        expected_revisions: Default::default(),
        idempotency_key: format!("restore/{id}"),
        execution_epoch: 1,
        status,
        executor_id: "executor:default".into(),
        progress: 0,
        reservations: vec![],
    }
}

fn statuses(k: &AnimusKernel) -> Vec<(String, IntentStatus)> {
    k.intents.iter().map(|(id, i)| (id.clone(), i.status)).collect()
}

/// What the snapshot's body keeps under `key`.
fn kept(snapshot: &Value, key: &str) -> Value {
    snapshot.get("body").and_then(|b| b.get(key)).cloned().unwrap_or(Value::Null)
}

fn cursor(k: &AnimusKernel) -> Option<i64> {
    k.canonical_state().get("provider_cursors").and_then(|c| c.get("provider:world")).and_then(Value::as_int)
}

#[test]
fn every_intent_status_survives_a_snapshot() {
    let mut k = kernel();
    k.register_provider(Box::new(World(41))).unwrap();
    // The first decision dispatches an intent the kernel keeps a basis and a plan step for; the executor has it (Running).
    k.step(1, 100).unwrap();
    let sent = k.take_dispatched();
    assert_eq!(sent.len(), 1, "the soldier marches");
    assert!(k.intent_basis.contains_key(&sent[0].intent_id), "the kernel keeps why it was issued");
    // One more intent in every state the journal has (spec 11.2): under the composition an intent is running between
    // B2 and B3, and a world's refusal (Provider::submit) leaves it rejected.
    for (i, status) in EVERY_STATUS.iter().enumerate() {
        let id = format!("intent.other.{i}");
        k.intents.insert(id.clone(), intent(&id, *status));
    }
    // A decision cycle is provisional until the world's tick commits (A11).
    k.prepare_provisional("sess:tx:1").unwrap();
    assert_eq!(cursor(&k), Some(41), "the kernel holds its world's cursor");
    let before = k.canonical_state();

    // Save, and load into a kernel built afresh with the same configuration and no world attached.
    let snapshot = k.export_snapshot();
    let mut restored = kernel();
    restored.restore_snapshot(&snapshot).unwrap();

    assert_eq!(statuses(&restored), statuses(&k), "each intent is in the state it was saved in");
    assert_eq!(restored.intents.len(), 12);
    assert_eq!(restored.intent_basis, k.intent_basis, "the basis of each open intent travels");
    assert_eq!(restored.provisional_tx, k.provisional_tx, "the transaction the kernel is in travels");
    assert_eq!(cursor(&restored), Some(41), "the cursor travels");
    assert_eq!(restored.canonical_state(), before);
    assert_eq!(restored.state_hash(), k.state_hash());
    assert_eq!(kept(&snapshot, "intent_steps").as_map().map(|m| m.len()), Some(1), "the plan step behind the open intent is in the snapshot");
    assert_eq!(kept(&restored.export_snapshot(), "intent_steps"), kept(&snapshot, "intent_steps"), "and travels");
    assert_eq!(restored.export_snapshot(), snapshot, "the snapshot of the restored kernel is the one it was restored from");

    // Through the contract, the restored agency answers of each intent as the saved one does.
    for id in ["intent.other.3", "intent.other.5", "intent.other.6"] {
        let (a, b) = (nexus::Provider::status(&k, id).unwrap().status, nexus::Provider::status(&restored, id).unwrap().status);
        assert_eq!(a, b, "{id}");
    }
    assert_eq!(nexus::Provider::status(&restored, "intent.other.3").unwrap().status, Status::Rejected, "a refused intent is not queued again");
    assert_eq!(nexus::Provider::status(&restored, "intent.other.5").unwrap().status, Status::Running);
}

#[test]
fn a_snapshot_written_before_the_transaction_was_saved_still_loads_and_an_unknown_status_is_refused() {
    let mut k = kernel();
    k.step(1, 100).unwrap();
    k.take_dispatched();
    let Value::Map(mut top) = k.export_snapshot() else { unreachable!() };
    {
        let Value::Map(body) = top.get_mut("body").unwrap() else { unreachable!() };
        body.remove("provisional_tx");
    }
    top.insert("checksum".into(), nexus::json::hash(top.get("body").unwrap()).into());
    let mut old = kernel();
    old.restore_snapshot(&Value::Map(top)).unwrap();
    assert!(old.provisional_tx.is_empty(), "a snapshot from before has no transaction, and loads");
    assert_eq!(old.state_hash(), k.state_hash(), "the state is the same: a transaction is not part of it");

    // A status the kernel does not know is not another state in disguise: the snapshot is refused, as it is.
    let Value::Map(mut top) = k.export_snapshot() else { unreachable!() };
    {
        let Value::Map(body) = top.get_mut("body").unwrap() else { unreachable!() };
        let Value::Map(state) = body.get_mut("state").unwrap() else { unreachable!() };
        let Value::Map(intents) = state.get_mut("intents").unwrap() else { unreachable!() };
        let Value::Map(intent) = intents.get_mut("intent.1").unwrap() else { unreachable!() };
        intent.insert("status".into(), "forgotten".into());
    }
    top.insert("checksum".into(), nexus::json::hash(top.get("body").unwrap()).into());
    let mut refused = kernel();
    assert_eq!(refused.restore_snapshot(&Value::Map(top)).unwrap_err().code, ErrorCode::InvalidSchema);
}

/// The snapshot's `fidelity.leases` is a list of `{agent_id, executor_id, epoch, active}` (spec 17: execution
/// epochs), and stays that shape now that each lease is NEXUS's `Lease` in a `LeaseManager` (the agent is the
/// scope, the executor the holder). A snapshot written before, with those field names, restores each lease with
/// its epoch and its holder; the fences hold, and what the restored kernel writes back is the list it was given.
#[test]
fn a_snapshot_from_before_leases_were_nexus_leases_restores_each_lease_and_its_fences() {
    let written_before = nexus::json::parse(
        r#"[
        {"agent_id": "agent:a", "executor_id": "executor:host", "epoch": 5, "active": true},
        {"agent_id": "agent:b", "executor_id": "executor:default", "epoch": 3, "active": false}
    ]"#,
    )
    .unwrap();
    let mut k = kernel();
    k.create_agent(AgentRecord::new("agent:b", "soldier")).unwrap();
    let Value::Map(mut top) = k.export_snapshot() else { unreachable!() };
    {
        let Value::Map(body) = top.get_mut("body").unwrap() else { unreachable!() };
        let Value::Map(state) = body.get_mut("state").unwrap() else { unreachable!() };
        let Value::Map(fidelity) = state.get_mut("fidelity").unwrap() else { unreachable!() };
        assert!(fidelity.get("leases").and_then(Value::as_list).is_some(), "the kernel writes the leases as a list");
        fidelity.insert("leases".into(), written_before.clone());
    }
    top.insert("checksum".into(), nexus::json::hash(top.get("body").unwrap()).into());
    let mut restored = kernel();
    restored.restore_snapshot(&Value::Map(top)).unwrap();

    assert_eq!(restored.fidelity.leases.current("agent:a"), Some(&Lease { scope: "agent:a".into(), holder: "executor:host".into(), epoch: 5, active: true }));
    assert_eq!(restored.fidelity.leases.current("agent:b"), Some(&Lease { scope: "agent:b".into(), holder: "executor:default".into(), epoch: 3, active: false }));
    assert!(restored.fidelity.leases.current("agent:c").is_none(), "nothing is invented");
    assert!(restored.fidelity.validate_epoch("agent:a", "executor:host", 5).is_ok());
    assert_eq!(restored.fidelity.validate_epoch("agent:a", "executor:host", 4).unwrap_err().code, ErrorCode::NotAuthorised, "an old epoch is fenced off (V-012)");
    assert_eq!(restored.fidelity.validate_epoch("agent:a", "executor:other", 5).unwrap_err().code, ErrorCode::NotAuthorised, "another executor is fenced off");
    assert_eq!(restored.fidelity.validate_epoch("agent:b", "executor:default", 3).unwrap_err().code, ErrorCode::NotAuthorised, "a revoked lease fences its own holder too");

    // The shape is unchanged: the list the restored kernel writes is the one it was given.
    let leases = |k: &AnimusKernel| k.canonical_state().get("fidelity").and_then(|f| f.get("leases")).cloned().unwrap();
    assert_eq!(leases(&restored), written_before);
    // And a grant goes on from the restored epochs: it replaces the active lease under the next one.
    let next = restored.fidelity.grant_lease("agent:a", "executor:game");
    assert_eq!((next.holder.as_str(), next.epoch), ("executor:game", 6));
    assert!(restored.fidelity.validate_epoch("agent:a", "executor:host", 5).is_err(), "the restored holder is fenced off in its turn");
}
