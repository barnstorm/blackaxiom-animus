//! A decision transaction whose decision never reaches the kernel (NEXUS 11: "Commit the associated A-Life decision
//! state only when PWSE commits the tick; otherwise discard or restore it."; addendum A11: "Commit or abort
//! provisional state according to the world's durable transaction decision."). What a collection changed is
//! provisional until it is committed. If the next collection begins with the one before still undecided, that one
//! was not committed: it is discarded, as an abort would have discarded it, and does not stay prepared.

use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::vocabulary::event;
use nexus::provider::ProjectionPage;
use nexus::{cap, DecisionCollector, ErrorCode, Frontier, Observer, Provider, Result, Revision, ServiceDescriptor, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The world as a collection reads it: no facts, no events.
struct Quiet;

impl Provider for Quiet {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 1_000_000 })
    }
    fn query_at(&self, _f: Option<&Frontier>, _q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        Ok(ProjectionPage { frontier: self.get_frontier("world")?, items: vec![] })
    }
    fn read_events(&self, _scope: &str, _after: nexus::Cursor, through: Option<nexus::Cursor>, _filter: &nexus::EventFilter, _o: &Observer, _limit: usize) -> Result<nexus::provider::EventPage> {
        Ok(nexus::provider::EventPage { events: vec![], next_cursor: through.unwrap_or(0), frontier: self.get_frontier("world")? })
    }
}

fn content(k: &mut AnimusKernel) {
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
        preconditions: BTreeMap::new(),
        predicted_effects: BTreeMap::from([("ridge.scouted".to_string(), Value::Bool(true))]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: Vec::new(),
        interruptible: true,
        parameters: Vec::new(),
    });
}

/// A kernel with no world of its own and one scout who wants the ridge scouted.
fn scout() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("provisional", 5));
    k.start().unwrap();
    content(&mut k);
    k.create_agent(AgentRecord::new("agent:a", "scout")).unwrap();
    k
}

/// One collection at `tick` under `tx`: the ids of the intents it returns.
fn collect(k: &mut AnimusKernel, tx: &str, tick: Tick) -> Vec<String> {
    DecisionCollector::collect_decisions(k, tx, tick, &Quiet, &Observer::unrestricted("animus"), 100).unwrap().into_iter().map(|i| i.operation_id).collect()
}

fn prepared(k: &AnimusKernel) -> Vec<&str> {
    k.provisional_tx.keys().map(String::as_str).collect()
}

#[test]
fn a_transaction_never_decided_is_discarded_when_the_next_one_is_collected() {
    let mut k = scout();
    let mut told = scout();
    let before = k.state_hash();

    // Both collect under tx:1. One is told the tick failed; the other is told nothing.
    let first = collect(&mut k, "tx:1", 1);
    assert_eq!(first.len(), 1, "the scout's intent");
    assert_ne!(k.state_hash(), before);
    assert_eq!(collect(&mut told, "tx:1", 1), first);
    DecisionCollector::abort_decisions(&mut told, "tx:1").unwrap();
    assert_eq!(told.state_hash(), before);

    // The next collection. For the kernel told nothing, tx:1 was not committed: what it changed is gone, as for the
    // one that was told, and only the new transaction is prepared.
    let second = collect(&mut k, "tx:2", 2);
    assert_eq!(second, collect(&mut told, "tx:2", 2));
    assert_eq!(prepared(&k), ["tx:2"], "tx:1 does not stay prepared");
    assert_eq!(k.state_hash(), told.state_hash());
    assert_eq!(k.intents, told.intents);
    // The kernel says what it did: one event names the transaction it discarded.
    let discarded: Vec<(String, String, String)> = k.filter_events(None, Some(event::TRANSACTION_DISCARDED)).iter().map(|e| (e.entity.clone(), e.correlation_id.clone(), e.reason_code.clone())).collect();
    assert_eq!(discarded, [("provisional".to_string(), "tx:1".to_string(), "UNDECIDED".to_string())]);
    assert!(told.filter_events(None, Some(event::TRANSACTION_DISCARDED)).is_empty());

    // A decision for tx:1 that arrives now names nothing prepared; tx:2 commits and nothing is left prepared,
    // in the kernel or in what it saves.
    assert_eq!(DecisionCollector::commit_decisions(&mut k, "tx:1").unwrap_err().code, ErrorCode::UnknownReference);
    DecisionCollector::commit_decisions(&mut k, "tx:2").unwrap();
    assert!(prepared(&k).is_empty());
    let saved = k.export_snapshot();
    assert_eq!(saved.get("body").and_then(|b| b.get("provisional_tx")).and_then(Value::as_map).map(|m| m.len()), Some(0));
    assert_eq!(k.intents.len(), 1, "one intent stands: the committed collection's");
}

/// A kernel restored from a save made inside a transaction holds that transaction and nothing to go back to. The
/// next collection closes it all the same: it does not stay prepared beside the new one.
#[test]
fn a_transaction_restored_undecided_is_closed_by_the_next_collection() {
    let mut k = scout();
    collect(&mut k, "tx:1", 1);
    let saved = k.export_snapshot();
    let mut r = AnimusKernel::new(KernelConfig::new("provisional", 5));
    r.start().unwrap();
    content(&mut r);
    r.restore_snapshot(&saved).unwrap();
    assert_eq!(prepared(&r), ["tx:1"]);
    collect(&mut r, "tx:2", 2);
    assert_eq!(prepared(&r), ["tx:2"]);
    DecisionCollector::commit_decisions(&mut r, "tx:2").unwrap();
    assert!(prepared(&r).is_empty());
    // The same transaction prepared twice is still refused.
    r.prepare_provisional("tx:3").unwrap();
    assert_eq!(r.prepare_provisional("tx:3").unwrap_err().code, ErrorCode::DuplicateConflict);
    assert_eq!(prepared(&r), ["tx:3"]);
}

/// tw 583 (NEXUS §11, addendum A11): a failed `collect_decisions` must not leave its transaction
/// prepared in `provisional_tx` or leak mutated state; and a transaction left prepared when
/// `commit_decisions` failed after the world committed must retry cleanly (directly or after
/// save/restore) to the exact same state hash as an uninterrupted commit, leaving no prepared residue.
#[test]
fn failed_collect_rolls_back_provisional_tx_and_retried_commit_after_restore_matches_uninterrupted() {
    // 1. Failing collect_decisions (paused kernel, and past tick) leaves provisional_tx empty and state unchanged.
    let mut paused = scout();
    paused.pause().unwrap();
    let paused_before = paused.state_hash();
    let err = DecisionCollector::collect_decisions(&mut paused, "tx:paused", 1, &Quiet, &Observer::unrestricted("animus"), 100).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidTransition);
    assert!(prepared(&paused).is_empty(), "failed collect_decisions must not leave provisional_tx prepared: {:?}", prepared(&paused));
    assert_eq!(paused.state_hash(), paused_before, "failed collect_decisions must leave state unchanged");

    let mut past = scout();
    collect(&mut past, "tx:1", 2);
    DecisionCollector::commit_decisions(&mut past, "tx:1").unwrap();
    let past_before = past.state_hash();
    let err = DecisionCollector::collect_decisions(&mut past, "tx:past", 1, &Quiet, &Observer::unrestricted("animus"), 100).unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert!(prepared(&past).is_empty(), "past-tick failed collect_decisions must not leave tx:past prepared: {:?}", prepared(&past));
    assert_eq!(past.state_hash(), past_before, "past-tick failed collect_decisions must leave state unchanged");

    // 2. After world commits tick 1, an errant/failed commit_decisions does not corrupt the prepared tx;
    // saving and restoring before retrying commit_decisions commits cleanly with zero prepared residue and
    // matches the uninterrupted commit's state hash.
    let mut uninterrupted = scout();
    let intents_u = collect(&mut uninterrupted, "tx:1", 1);
    DecisionCollector::commit_decisions(&mut uninterrupted, "tx:1").unwrap();

    let mut retried = scout();
    let intents_r = collect(&mut retried, "tx:1", 1);
    assert_eq!(intents_r, intents_u);
    assert_eq!(DecisionCollector::commit_decisions(&mut retried, "tx:wrong").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(prepared(&retried), ["tx:1"], "wrong tx_id refusal must keep tx:1 prepared for retry");

    let snap = retried.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("provisional", 5));
    restored.start().unwrap();
    content(&mut restored);
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(prepared(&restored), ["tx:1"]);
    DecisionCollector::commit_decisions(&mut restored, "tx:1").unwrap();
    assert!(prepared(&restored).is_empty(), "retried commit after restore must clear provisional_tx");
    assert_eq!(restored.state_hash(), uninterrupted.state_hash(), "retried commit after restore must match uninterrupted state");
    // A subsequent collection commits cleanly without spurious transaction.discarded events.
    assert!(restored.filter_events(None, Some(event::TRANSACTION_DISCARDED)).is_empty());
    let next_u = collect(&mut uninterrupted, "tx:2", 2);
    let next_r = collect(&mut restored, "tx:2", 2);
    assert_eq!(next_r, next_u);
    DecisionCollector::commit_decisions(&mut uninterrupted, "tx:2").unwrap();
    DecisionCollector::commit_decisions(&mut restored, "tx:2").unwrap();
    assert_eq!(restored.state_hash(), uninterrupted.state_hash());
}
