//! A kernel restored from its snapshot is the kernel that was saved (spec 17; V-015): each intent in the state it
//! was saved in, and what the kernel keeps to explain an open intent and to go on with it (the basis, the plan
//! step, each provider's cursor, the provisional transaction it is in; addendum A11, A12).

use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::{ActionIntent, AgentRecord, IntentStatus};
use animus::world_provider::{ProviderInfo, WorldProvider, WorldSnapshot};
use animus::GoapState;
use nexus::{DecisionCollector, ErrorCode, Event, Intent, Lease, NexusError, Provider, Receipt, Result, Status, Tick, Value};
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
        desired_state: GoapState::from([("agent.marched".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::default(),
        terms: vec![],
    });
    k.actions.push(AgentActionDef {
        id: "action:march".into(),
        preconditions: [("{target}.ordered_to".into(), true.into())].into(),
        predicted_effects: GoapState::from([("agent.marched".into(), true.into())]),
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
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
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
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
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
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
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

/// A host's action for the soldier, as a NEXUS intent through the contract (NEXUS §9): the same operation id
/// replayed is the same operation, and is answered from its receipt.
fn host_intent(id: &str, parameters: Value) -> Intent {
    Intent {
        operation_id: id.into(),
        issuer_id: "host".into(),
        actor_ref: Some("agent:a".into()),
        action_type: "action:march".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: Some(1),
        parameters,
    }
}

/// A submission replayed after a restore is answered from its receipt, and nothing is dispatched twice (spec 17:
/// "Record the command identifier and idempotency key before dispatch"; NEXUS §9: a replay is answered from its
/// receipt). The kernel's receipts of what it answered through `Provider::submit` are saved with the snapshot.
#[test]
fn a_replayed_submission_after_a_restore_is_answered_from_its_receipt_and_nothing_is_dispatched_twice() {
    use animus::vocabulary::message;
    let mut k = kernel();
    let march = host_intent("op:y", Value::map([("target", "site:north".into())]));
    let create = Intent {
        operation_id: "op:create".into(),
        issuer_id: "host".into(),
        actor_ref: None,
        action_type: message::AGENT_CREATE.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([("agent_id", "agent:b".into()), ("archetype", "soldier".into())]),
    };
    let first = Provider::submit(&mut k, &march).unwrap();
    assert_eq!(first.status, Status::Accepted);
    assert_eq!(k.take_dispatched().len(), 1, "the intent was handed to its executor once");
    // The world answers, and the march is committed.
    DecisionCollector::apply_outcome(&mut k, &Receipt::new("op:y", Status::Completed)).unwrap();
    assert_eq!(k.intents["op:y"].status, IntentStatus::Committed);
    let created = Provider::submit(&mut k, &create).unwrap();
    assert_eq!(created.status, Status::Completed);
    // Live, a replay is answered from the receipt and changes nothing.
    assert_eq!(Provider::submit(&mut k, &march).unwrap(), first);
    assert_eq!(Provider::submit(&mut k, &create).unwrap(), created);
    assert!(k.take_dispatched().is_empty());

    let snapshot = k.export_snapshot();
    let mut restored = kernel();
    restored.restore_snapshot(&snapshot).unwrap();

    // After the restore the same holds: the replay gets the receipt the first submission got, the committed intent
    // is not set dispatching again, and no agent is created twice.
    assert_eq!(Provider::submit(&mut restored, &march).unwrap(), first, "a replayed submission is answered from its receipt");
    assert_eq!(restored.intents["op:y"].status, IntentStatus::Committed, "and the committed intent stays committed");
    assert!(restored.take_dispatched().is_empty(), "nothing is handed to an executor twice");
    assert_eq!(Provider::submit(&mut restored, &create).unwrap(), created, "a replayed agent.create gets its receipt, not a refusal");
    assert_eq!(restored.agents.len(), k.agents.len());
    assert_eq!(Provider::status(&restored, "op:y").unwrap(), Provider::status(&k, "op:y").unwrap());
    // The same id with another payload is a conflict on both, as it is live.
    let other = host_intent("op:y", Value::map([("target", "site:south".into())]));
    assert_eq!(Provider::submit(&mut restored, &other).unwrap_err().code, ErrorCode::DuplicateConflict);
    assert_eq!(Provider::submit(&mut k, &other).unwrap_err().code, ErrorCode::DuplicateConflict);
    // What the restored kernel saves again carries the receipts it was given.
    assert_eq!(kept(&restored.export_snapshot(), "nexus_receipts"), kept(&snapshot, "nexus_receipts"));
    assert!(!kept(&snapshot, "nexus_receipts").as_map().unwrap_or(&Default::default()).is_empty(), "the snapshot keeps the receipts");
}

/// `snapshot` with `damage` done to its body and the checksum made to match, so the damage is in a record.
fn damaged(snapshot: &Value, damage: impl FnOnce(&mut Value)) -> Value {
    let Value::Map(mut top) = snapshot.clone() else { unreachable!() };
    {
        let Some(body) = top.get_mut("body") else { unreachable!() };
        damage(body);
    }
    let checksum = nexus::json::hash(top.get("body").unwrap());
    top.insert("checksum".into(), checksum.into());
    Value::Map(top)
}

/// A path into a snapshot body: `at(body, &["state", "intents", "intent.1"])`.
fn at<'a>(v: &'a mut Value, path: &[&str]) -> &'a mut Value {
    let mut cur = v;
    for key in path {
        let Value::Map(m) = cur else { unreachable!("no map at {key}") };
        cur = m.get_mut(*key).unwrap_or_else(|| panic!("no {key}"));
    }
    cur
}

/// A damaged snapshot is refused and the kernel is exactly as it was (spec 17: "Reject incompatible state without
/// changing the source snapshot"). The restore builds the new state beside the old one and swaps only when every
/// record parsed: a checksum mismatch, and a damaged record wherever it sits in the snapshot, leave the tick, the
/// agents, the belief stores, the plans, the activities, the leases, the intents, the queue and the receipts as they
/// were, state hash equal.
#[test]
fn a_damaged_snapshot_is_refused_without_partial_restoration() {
    // The kernel that is restored into: seven ticks in, two agents, an intent out, an observation waiting, and a
    // belief receipt it keeps beside its state.
    let mut c = kernel();
    c.create_agent(AgentRecord::new("agent:c", "trader")).unwrap();
    c.step(7, 100).unwrap();
    c.take_dispatched();
    tell(&mut c, "agent:c", "market:1", "stock", 120.into());
    c.belief_receipts.insert("cmd:x".into(), Receipt::new("cmd:x", Status::Completed));
    let before = c.export_snapshot();
    let hash = c.state_hash();
    let visible = |k: &AnimusKernel| (k.tick(), k.agents.keys().cloned().collect::<Vec<_>>(), k.intents.keys().cloned().collect::<Vec<_>>(), k.beliefs.keys().cloned().collect::<Vec<_>>(), k.fidelity.leases.current("agent:c").map(|l| l.epoch));
    let was = visible(&c);
    assert_eq!(was.0, 7, "C is seven ticks in");

    // Another kernel's snapshot, sound, to restore from: it would replace all of that.
    let mut b = kernel();
    let _ = Provider::submit(&mut b, &host_intent("op:y", Value::map([("target", "site:north".into())]))).unwrap();
    b.step(2, 100).unwrap();
    b.take_dispatched();
    let good = b.export_snapshot();
    let mut probe = kernel();
    probe.restore_snapshot(&good).unwrap();
    assert_eq!(probe.tick(), 2, "the sound snapshot does restore");

    // A checksum mismatch is refused before anything changes.
    let Value::Map(mut top) = good.clone() else { unreachable!() };
    top.insert("checksum".into(), "not the checksum".into());
    assert_eq!(c.restore_snapshot(&Value::Map(top)).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(c.export_snapshot(), before);
    assert_eq!(c.state_hash(), hash);

    // A damaged record is refused with the kernel as it was, wherever the record sits: an intent in a state the
    // kernel does not know, an agent whose world entity is not a record reference, a counter that is not there,
    // and a receipt in a status the contract does not know.
    let set = |body: &mut Value, path: &[&str], key: &str, value: Value| {
        let Value::Map(m) = at(body, path) else { unreachable!() };
        m.insert(key.into(), value);
    };
    /// Rewrites the first status it finds under `v` to one nothing knows.
    fn forget_a_status(v: &mut Value) -> bool {
        match v {
            Value::Map(m) => {
                if m.contains_key("status") {
                    m.insert("status".into(), "forgotten".into());
                    return true;
                }
                m.values_mut().any(forget_a_status)
            }
            Value::List(l) => l.iter_mut().any(forget_a_status),
            _ => false,
        }
    }
    let damages: Vec<(&str, Box<dyn FnOnce(&mut Value)>)> = vec![
        ("an intent status the kernel does not know", Box::new(|body| {
            let Value::Map(m) = at(body, &["state", "intents"]) else { unreachable!() };
            let id = m.keys().next().expect("an intent").clone();
            set(body, &["state", "intents", &id], "status", "forgotten".into());
        })), 
        ("an agent whose world entity is not a record reference", Box::new(|body| set(body, &["state", "agents", "agent:a"], "world_entity", Value::Map(Default::default())))),
        ("a counter the snapshot does not carry", Box::new(|body| {
            let Value::Map(m) = body else { unreachable!() };
            m.remove("next_intent_seq");
        })),
        ("a receipt in a status the contract does not know", Box::new(|body| {
            assert!(forget_a_status(at(body, &["nexus_receipts"])), "the snapshot carries the receipts");
        })),
    ];
    for (what, damage) in damages {
        let bad = damaged(&good, damage);
        assert_eq!(c.restore_snapshot(&bad).unwrap_err().code, ErrorCode::InvalidSchema, "{what} is refused");
        assert_eq!(c.export_snapshot(), before, "{what}: everything the kernel would save is as it was");
        assert_eq!(c.state_hash(), hash, "{what}");
        assert_eq!(visible(&c), was, "{what}: tick, agents, intents, belief stores and leases are C's own");
        assert_eq!(c.belief_receipts.len(), 1, "{what}: what a restore clears was not touched");
    }

    // And a sound snapshot still replaces all of it.
    c.restore_snapshot(&good).unwrap();
    assert_eq!(c.tick(), 2);
    assert_eq!(c.export_snapshot(), good);
    assert!(c.belief_receipts.is_empty(), "a restore clears what belonged to the replaced state");
}
