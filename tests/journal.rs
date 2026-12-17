//! The operation journal's limits and retention (spec 18: "Set finite limits for agents, facts, queue entries,
//! outstanding requests, memory per agent, planning nodes, and message sizes. Expose limits in configuration.
//! Reject new work when a hard limit is reached. Do not remove persistent records to make room unless an explicit
//! retention rule permits removal."), and what reads an actor's open intents (spec 14.2: "Score each candidate by
//! eligibility, suitability, travel cost, and existing obligations").

use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{ActionIntent, ActionOutcome, AgentRecord, IntentStatus};
use animus::{assign_tasks, FactionTask};
use nexus::{Intent, Provider, Status, Value};
use std::collections::{BTreeMap, BTreeSet};

/// `agents` scouts who each want the ridge scouted, and go on wanting it: an intent every tick they are free.
fn scouts(config: KernelConfig, agents: &[&str]) -> AnimusKernel {
    let mut k = AnimusKernel::new(config);
    k.start().unwrap();
    content(&mut k);
    for id in agents {
        let mut a = AgentRecord::new(id, "scout");
        a.capabilities.insert("scout".into());
        a.memberships.insert("guild:scouts".into());
        k.create_agent(a).unwrap();
    }
    k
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
        desired_state: BTreeMap::from([("ridge.scouted".into(), Value::Bool(true))]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: BTreeMap::new(),
        terms: Vec::new(),
    });
    k.actions.push(AgentActionDef {
        id: "scout_ridge".into(),
        preconditions: BTreeMap::new(),
        predicted_effects: BTreeMap::from([("ridge.scouted".into(), Value::Bool(true))]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: Vec::new(),
        interruptible: true,
        parameters: Vec::new(),
    });
}

fn step_once(k: &mut AnimusKernel) {
    let next = k.tick() + 1;
    k.step(next, 100).unwrap();
}

fn outcome(intent_id: &str) -> ActionOutcome {
    ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status: IntentStatus::Committed, completion_tick: 0, effects: Value::Null, event_refs: Vec::new(), reason_code: "OK".into() }
}

/// One tick, and every intent it dispatched closed by its executor.
fn work(k: &mut AnimusKernel) -> Vec<String> {
    step_once(k);
    let taken = k.take_dispatched();
    for intent in &taken {
        assert!(k.apply_outcome(outcome(&intent.intent_id)).unwrap());
    }
    taken.into_iter().map(|i| i.intent_id).collect()
}

fn saved(k: &AnimusKernel) -> Value {
    k.export_snapshot().get("body").cloned().unwrap()
}

fn applied(k: &AnimusKernel) -> Vec<String> {
    saved(k).get("applied_outcomes").and_then(Value::as_list).unwrap().iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
}

fn receipts(k: &AnimusKernel) -> Vec<String> {
    saved(k).get("nexus_receipts").and_then(Value::as_map).unwrap().keys().map(|k| k.to_string()).collect()
}

/// "outstanding requests" are the intents whose outcome is not yet known: the limit holds back new work while
/// that many are open, and an intent that has closed no longer counts against it.
#[test]
fn the_limit_on_outstanding_requests_counts_open_intents() {
    let mut config = KernelConfig::new("journal-limit", 1);
    config.max_outstanding_requests = 1;
    let mut k = scouts(config, &["agent:a", "agent:b"]);
    step_once(&mut k);
    assert_eq!(k.outstanding_intents().len(), 1, "one open request is the limit: agent:b's is not issued");
    assert_eq!(k.outstanding_intents()[0].agent_id, "agent:a");
    let first = k.take_dispatched();
    assert!(k.apply_outcome(outcome(&first[0].intent_id)).unwrap());
    // The closed intent is still in the journal, and does not count: work goes on, tick after tick.
    for _ in 0..5 {
        assert_eq!(work(&mut k).len(), 1);
    }
    assert_eq!(k.intents.len(), 6);
    assert!(k.intents.values().all(|i| i.status == IntentStatus::Committed));
}

/// With no retention rule nothing is removed. With one (`journal_retention_ticks`), a closed intent, its outcome
/// id and its contract receipt are kept for that many ticks after it closed, so a repeated outcome or a repeated
/// submission inside the window is still recognised, and are then removed; an open intent is never removed,
/// however old. A kernel restored inside the window prunes as the uninterrupted one does.
#[test]
fn closed_journal_records_are_removed_only_under_an_explicit_retention_rule() {
    // No rule: everything stays.
    let mut k = scouts(KernelConfig::new("journal-keep", 1), &["agent:a"]);
    for _ in 0..12 {
        work(&mut k);
    }
    assert_eq!((k.intents.len(), applied(&k).len()), (12, 12));
    assert!(!k.apply_outcome(outcome("intent.1")).unwrap(), "a duplicate of the first outcome is still a duplicate");

    // A rule of three ticks.
    let mut config = KernelConfig::new("journal-prune", 1);
    config.journal_retention_ticks = Some(3);
    let mut k = scouts(config.clone(), &["agent:a", "agent:b"]);
    // Agent b's first intent is taken by its executor and never reported: it stays open throughout.
    step_once(&mut k);
    let taken = k.take_dispatched();
    let (a1, b1) = (taken[0].intent_id.clone(), taken[1].intent_id.clone());
    assert_eq!((taken[0].agent_id.as_str(), taken[1].agent_id.as_str()), ("agent:a", "agent:b"));
    assert!(k.apply_outcome(outcome(&a1)).unwrap());
    // A message through the contract, carried out and closed at tick 2: its receipt is in the journal too.
    let ask = Intent {
        operation_id: "op:hello".into(),
        issuer_id: "host".into(),
        actor_ref: Some("agent:a".into()),
        action_type: animus::vocabulary::negotiation::PROPOSE.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: Some(1),
        parameters: Value::map([("counterparty", "agent:b".into()), ("terms", Value::map([("price", 1.into())]))]),
    };
    assert_eq!(Provider::submit(&mut k, &ask).unwrap().status, Status::Accepted);
    assert_eq!(receipts(&k), vec!["op:hello"]);

    // Ticks 2 to 4: inside the window of the intent closed at tick 1.
    for _ in 0..3 {
        work(&mut k);
        assert!(k.intents.contains_key(&a1), "tick {}", k.tick());
        assert!(!k.apply_outcome(outcome(&a1)).unwrap(), "a repeated outcome is recognised, tick {}", k.tick());
    }
    assert!(applied(&k).contains(&format!("outcome:{a1}")));
    assert_eq!(Provider::submit(&mut k, &ask).unwrap().status, Status::Accepted, "a replayed submission is answered from its receipt");
    assert_eq!(k.negotiations.proposals.len(), 1);

    // Saved inside the window; both go on.
    let snapshot = k.export_snapshot();
    let mut r = AnimusKernel::new(config);
    r.start().unwrap();
    content(&mut r);
    r.restore_snapshot(&snapshot).unwrap();
    assert_eq!(r.state_hash(), k.state_hash());
    for kernel in [&mut k, &mut r] {
        // Tick 5: the intent closed at tick 1 has been closed more than three ticks. It, its outcome id and
        // nothing else go; the message closed at tick 2 is still there.
        work(kernel);
        assert!(!kernel.intents.contains_key(&a1));
        assert!(!applied(kernel).contains(&format!("outcome:{a1}")));
        assert!(kernel.intents.contains_key("op:hello") && receipts(kernel) == vec!["op:hello"]);
        // Past the window the intent is unknown: a report of it is refused and leaves no record behind.
        assert_eq!(kernel.apply_outcome(outcome(&a1)).unwrap_err().code, nexus::ErrorCode::UnknownReference);
        assert!(!applied(kernel).contains(&format!("outcome:{a1}")));
        // Tick 6: the message and its receipt go.
        work(kernel);
        assert!(!kernel.intents.contains_key("op:hello"));
        assert!(receipts(kernel).is_empty());
        for _ in 0..6 {
            work(kernel);
        }
        // The open intent is as old as any and is not a closed record: it stays, and its outcome still lands.
        assert_eq!(kernel.intents[&b1].status, IntentStatus::Running);
        assert!(kernel.intents.len() <= 5, "the journal holds the open intent and the window: {:?}", kernel.intents.keys().collect::<Vec<_>>());
        assert!(kernel.apply_outcome(outcome(&b1)).unwrap());
    }
    assert_eq!(r.state_hash(), k.state_hash());
    assert_eq!(r.intents, k.intents);
    assert_eq!(applied(&r), applied(&k));
    // Intent ids are never reused, whatever was removed (spec 7.2).
    let issued = k.export_snapshot().get("body").and_then(|b| b.get("next_intent_seq")).and_then(Value::as_int).unwrap();
    let next: Vec<String> = work(&mut k);
    assert!(!next.is_empty());
    assert!(next.iter().all(|id| id.strip_prefix("intent.").and_then(|n| n.parse::<i64>().ok()).unwrap() >= issued), "{next:?} from {issued}");
    assert!(issued > k.intents.len() as i64 + 5, "more were issued than the journal now holds");
}

/// The reference task module scores a candidate's existing obligations (spec 14.2) from the intents it has open,
/// which the kernel counts; an actor's record keeps no list of its own.
#[test]
fn task_assignment_scores_the_intents_an_actor_has_open() {
    let mut k = scouts(KernelConfig::new("journal-tasks", 1), &["agent:a", "agent:b"]);
    let task = vec![FactionTask { task_id: "task:watch".into(), faction_id: "guild:scouts".into(), required_capabilities: BTreeSet::from(["scout".to_string()]), capacity: 1, reward: 300, deadline_tick: 20 }];
    // Nobody is busy: the tie goes to the first by id.
    assert_eq!(k.open_intent_counts(), BTreeMap::new());
    assert_eq!(assign_tasks(&task, &k.agents, &BTreeMap::new(), &k.open_intent_counts(), k.tick())[0].agent_id, "agent:a");
    // Agent a has an intent open and agent b's has closed: b is the better candidate, by 50 for each open intent.
    step_once(&mut k);
    let taken: Vec<ActionIntent> = k.take_dispatched();
    let b = taken.iter().find(|i| i.agent_id == "agent:b").unwrap();
    assert!(k.apply_outcome(outcome(&b.intent_id)).unwrap());
    assert_eq!(k.open_intent_counts(), BTreeMap::from([("agent:a".to_string(), 1)]));
    let assigned = assign_tasks(&task, &k.agents, &BTreeMap::new(), &k.open_intent_counts(), k.tick());
    assert_eq!((assigned[0].agent_id.as_str(), assigned[0].score), ("agent:b", 300));
    let alone: BTreeMap<String, AgentRecord> = k.agents.iter().filter(|(id, _)| id.as_str() == "agent:a").map(|(id, a)| (id.clone(), a.clone())).collect();
    assert_eq!(assign_tasks(&task, &alone, &BTreeMap::new(), &k.open_intent_counts(), k.tick())[0].score, 250);
}

/// Spec 5 step 3 ("Register providers and executors") and the C ABI's `al_register_executor`: the kernel keeps
/// the executors a host registered, and says which they are.
#[test]
fn registered_executors_can_be_read_back() {
    let mut k = AnimusKernel::new(KernelConfig::new("journal-executors", 1));
    assert!(k.registered_executors().is_empty());
    k.register_executor("executor:embodied");
    k.register_executor("executor:abstract");
    k.register_executor("executor:embodied");
    assert_eq!(k.registered_executors(), vec!["executor:abstract", "executor:embodied"]);
}

/// tw 409 (ANIMUS SPECIFICATION.md §11.2: "A terminal outcome must include the intent identifier,
/// status, completion tick, actual effects or committed event references, consumed resources, and
/// reason code"): explicit `consumed_resources` round-trips as a top-level outcome field, rejects
/// negative or malformed amounts, is hashed into `payload_hash` (refusing conflicting duplicates),
/// persists across snapshots, and is pruned under explicit journal retention.
#[test]
fn terminal_outcome_records_and_validates_consumed_resources() {
    let mut cfg = KernelConfig::new("journal-consumed", 1);
    cfg.journal_retention_ticks = Some(2);
    let mut k = scouts(cfg.clone(), &["agent:a"]);
    step_once(&mut k);
    let dispatched = k.take_dispatched();
    let intent_id = dispatched[0].intent_id.clone();

    // Malformed / negative consumed_resources are rejected fail-closed with zero state mutation.
    let bad_neg = Value::map([
        ("intent_id", intent_id.as_str().into()),
        ("outcome_id", "out:bad".into()),
        ("status", "committed".into()),
        ("completion_tick", 1.into()),
        ("effects", Value::Null),
        ("event_refs", Value::List(vec![])),
        ("consumed_resources", Value::map([("rations", (-5).into())])),
        ("reason_code", "OK".into()),
    ]);
    assert_eq!(ActionOutcome::from_value(&bad_neg).unwrap_err().code, nexus::ErrorCode::InvalidSchema);
    let bad_type = Value::map([
        ("intent_id", intent_id.as_str().into()),
        ("outcome_id", "out:bad2".into()),
        ("status", "committed".into()),
        ("completion_tick", 1.into()),
        ("consumed_resources", Value::List(vec![1.into()])),
        ("reason_code", "OK".into()),
    ]);
    assert_eq!(ActionOutcome::from_value(&bad_type).unwrap_err().code, nexus::ErrorCode::InvalidSchema);

    // Valid consumed_resources round-trips through wire value and C ABI/kernel application.
    let resources = BTreeMap::from([("rations".to_string(), 2i64), ("torches".to_string(), 1i64)]);
    let out = ActionOutcome {
        intent_id: intent_id.clone(),
        outcome_id: "out:1".into(),
        status: IntentStatus::Committed,
        completion_tick: 1,
        effects: Value::map([("ridge.scouted", true.into())]),
        event_refs: vec!["world:ev:1".into()],
        reason_code: "OK".into(),
    }
    .with_consumed_resources(resources.clone())
    .unwrap();
    let encoded = out.to_value();
    assert_eq!(
        encoded.get("consumed_resources"),
        Some(&Value::map([("rations", 2.into()), ("torches", 1.into())])),
        "consumed_resources must be serialized as an explicit top-level outcome field"
    );
    assert_eq!(
        encoded.get("effects"),
        Some(&Value::map([("ridge.scouted", true.into())])),
        "actual effects must stay separate from consumed_resources on the wire"
    );
    let parsed = ActionOutcome::from_value(&encoded).unwrap();
    assert_eq!(parsed.consumed_resources().unwrap(), resources);

    assert!(k.apply_outcome(parsed.clone()).unwrap());
    assert_eq!(k.consumed_resources_for(&intent_id), Some(&resources));

    // Identical redelivery is idempotent; conflicting consumed_resources under the same outcome_id is refused.
    assert!(!k.apply_outcome(parsed).unwrap());
    let conflicting = ActionOutcome {
        intent_id: intent_id.clone(),
        outcome_id: "out:1".into(),
        status: IntentStatus::Committed,
        completion_tick: 1,
        effects: Value::map([("ridge.scouted", true.into())]),
        event_refs: vec!["world:ev:1".into()],
        reason_code: "OK".into(),
    }
    .with_consumed_resources(BTreeMap::from([("rations".to_string(), 99i64)]))
    .unwrap();
    assert_eq!(k.apply_outcome(conflicting).unwrap_err().code, nexus::ErrorCode::DuplicateConflict);
    assert_eq!(k.consumed_resources_for(&intent_id), Some(&resources));

    // Survives snapshot save/restore and matches state hash.
    let snap = k.export_snapshot();
    let mut restored = AnimusKernel::new(cfg);
    restored.start().unwrap();
    content(&mut restored);
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.consumed_resources_for(&intent_id), Some(&resources));
    assert_eq!(restored.state_hash(), k.state_hash());

    // Pruned together with the closed intent once retention window elapses.
    for _ in 0..4 {
        work(&mut k);
    }
    assert_eq!(k.consumed_resources_for(&intent_id), None);
}
