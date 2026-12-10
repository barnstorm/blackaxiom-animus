//! Fidelity selection and host hand-over (spec 12, A10), collectives that assign their members (A5), and
//! opportunities an agent chooses among (spec 14.3).

use animus::beliefs::Observation;
use animus::content::AgentPackage;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{ActionParam, AgentActionDef, GoalDef};
use animus::types::{ActionOutcome, AgentRecord, FidelityProfile, IntentStatus};
use animus::world_provider::{ProviderInfo, WorldProvider, WorldSnapshot};
use animus::{CollectiveDef, FidelityPolicy, DEFAULT_EXECUTOR};
use nexus::provider::{PUBLIC_POLICY, WITNESSED};
use nexus::{json, Value};
use animus::GoapState;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

fn tell(k: &mut AnimusKernel, agent: &str, subject: &str, predicate: &str, value: Value) {
    k.push_observation(Observation { recipient: agent.into(), subject: subject.into(), predicate: predicate.into(), value, tick: 0, source: "setup".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null })
        .unwrap();
}

fn believed(k: &AnimusKernel, agent: &str, subject: &str, predicate: &str) -> Value {
    k.beliefs[agent].get(subject, predicate).clone()
}

fn goal(id: &str, class: i64, wants: (&str, Value), only_if: Option<(&str, Value)>) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class: class,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([(wants.0.to_string(), wants.1)]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
        eligibility: only_if.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        terms: vec![],
    }
}

fn action(id: &str, param: Option<ActionParam>, requires: &[(&str, Value)], makes: (&str, Value)) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: requires.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        predicted_effects: GoapState::from([(makes.0.to_string(), makes.1)]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: vec![],
        interruptible: true,
        parameters: param.into_iter().collect(),
    }
}

fn outcome(k: &mut AnimusKernel, intent_id: &str, ok: bool) {
    let status = if ok { IntentStatus::Committed } else { IntentStatus::Failed };
    k.apply_outcome(ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status, completion_tick: k.tick(), effects: Value::Null, event_refs: vec![], reason_code: if ok { "OK" } else { "REFUSED" }.into() })
        .unwrap();
}

// ------------------------------------------------------------------------------------------------- fidelity

/// The visibility NEXUS gives an event by who may see it: a change everyone may see is `public`; one only some
/// may see is `witnessed` and names them under `witnesses` (NEXUS §8).
fn visibility_of(visible_to: &Option<BTreeSet<String>>) -> String {
    match visible_to {
        None => PUBLIC_POLICY.to_string(),
        Some(_) => WITNESSED.to_string(),
    }
}

/// The event's payload as a witnessed event carries it: the given fields, and `witnesses` when only some may see it.
fn payload_of(fields: Value, visible_to: &Option<BTreeSet<String>>) -> Value {
    match visible_to {
        None => fields,
        Some(recipients) => {
            let mut m = fields.as_map().cloned().unwrap_or_default();
            m.insert("witnesses".into(), Value::List(recipients.iter().map(|r| Value::from(r.as_str())).collect()));
            Value::Map(m)
        }
    }
}

const POLICY: &str = r#"{
  "default": "event_based", "hysteresis": 100, "min_residence_ticks": 2,
  "profiles": {
    "embodied":    {"decision_interval": 1, "observes": "all", "executor": "executor:host", "max_agents": 1},
    "event_based": {"decision_interval": 4, "observes": "addressed"}
  },
  "rules": [{"id": "watched", "profile": "embodied", "min_demand": 700}]
}"#;

fn policy() -> FidelityPolicy {
    FidelityPolicy::from_value(&json::parse(POLICY).unwrap()).unwrap()
}

/// Three agents that always want something they can never get, so each decision is visible as a goal evaluation.
fn watched_kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("fidelity", 5));
    for id in ["agent:1", "agent:2", "agent:3"] {
        let mut a = AgentRecord::new(id, "resident");
        a.fidelity = FidelityProfile::EventBased;
        k.create_agent(a).unwrap();
    }
    k.goals.push(goal("goal:work", 1, ("agent.paid", true.into()), None));
    k.actions.push(action("action:work", None, &[], ("agent.paid", true.into())));
    k.fidelity_policy = Some(policy());
    k
}

#[test]
fn the_policy_round_trips_and_rejects_nonsense() {
    let p = policy();
    assert_eq!(FidelityPolicy::from_value(&p.to_value()).unwrap(), p);
    assert!(FidelityPolicy::from_value(&json::parse(r#"{"default":"dreaming"}"#).unwrap()).is_err());
    assert!(FidelityPolicy::from_value(&json::parse(r#"{"profiles":{"embodied":{"observes":"some"}}}"#).unwrap()).is_err());
    let mut bad = policy();
    bad.rules[0].min_demand = 2000;
    assert!(bad.issues(&BTreeSet::new()).iter().any(|i| i.0 && i.1 == "fidelity/rules/watched"));
}

#[test]
fn a_profile_sets_how_often_an_agent_decides_and_an_outcome_wakes_it() {
    let mut k = watched_kernel();
    k.start().unwrap();
    // At four ticks between decisions the agent sends its first intent at tick 1 and, once that is answered,
    // decides again at once rather than waiting out the interval.
    k.step(1, 100).unwrap();
    let sent = k.take_dispatched();
    assert_eq!(sent.len(), 3);
    assert_eq!(k.agents["agent:1"].next_decision_tick, 5);
    k.step(3, 100).unwrap();
    assert!(k.take_dispatched().is_empty(), "nobody decides between intervals while an outcome is awaited");
    outcome(&mut k, &sent[0].intent_id, false);
    assert_eq!(k.agents["agent:1"].next_decision_tick, 3, "an outcome is a decision event");
    // The others are still waiting on theirs, and would not be due before tick 5 in any case.
    assert_eq!(k.agents["agent:2"].next_decision_tick, 5);

    // Without a policy every agent decides every tick, as before.
    let mut plain = watched_kernel();
    plain.fidelity_policy = None;
    plain.start().unwrap();
    plain.step(1, 100).unwrap();
    assert_eq!(plain.agents["agent:1"].next_decision_tick, 2);
}

/// A provider that only reports the events a test hands it.
struct Events(Arc<Mutex<Vec<nexus::Event>>>);

impl WorldProvider for Events {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![] }
    }
    fn snapshot(&self) -> nexus::Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "0".into(), cursor: 0, watermark: 1_000_000, facts: vec![] })
    }
    fn watermark(&self) -> nexus::Tick {
        1_000_000
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> nexus::Result<Vec<nexus::Event>> {
        Ok(self.0.lock().unwrap().iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }
    fn query(&self, _query: &Value) -> nexus::Result<Value> {
        Ok(Value::Null)
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> nexus::Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> nexus::Result<nexus::Receipt> {
        Err(nexus::NexusError::new(nexus::ErrorCode::Unsupported, "read only"))
    }
    fn status(&self, command_id: &str) -> nexus::Result<nexus::Receipt> {
        Err(nexus::NexusError::new(nexus::ErrorCode::UnknownReference, command_id))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(Events(Arc::new(Mutex::new(self.0.lock().unwrap().clone()))))
    }
}

#[test]
fn an_agent_held_at_low_detail_hears_only_what_is_addressed_to_it() {
    let mut k = watched_kernel();
    let gate = |sequence: u64, subject: &str, visible_to: Option<BTreeSet<String>>| nexus::Event {
        event_id: format!("world:event:{sequence}"),
        source: "world".into(),
        sequence,
        tick: 1,
        event_type: "gate.changed".into(),
        actor_id: None,
        subject_ids: vec![subject.into()],
        payload: payload_of(Value::map([("open", false.into())]), &visible_to),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: visibility_of(&visible_to),
        schema_version: 1,
    };
    let events = vec![gate(1, "route:a>b", None), gate(2, "route:c>d", Some(BTreeSet::from(["agent:1".to_string()])))];
    k.register_provider(Box::new(Events(Arc::new(Mutex::new(events))))).unwrap();
    k.set_observation_demand("agent:2", 900).unwrap();
    k.agents.get_mut("agent:2").unwrap().fidelity = FidelityProfile::Embodied;
    k.start().unwrap();
    k.step(2, 100).unwrap();
    // agent:1 (event-based) misses the broadcast but gets what was sent to it; agent:2 (embodied) hears the broadcast.
    assert_eq!(believed(&k, "agent:1", "route:a>b", "open"), Value::Unknown);
    assert_eq!(believed(&k, "agent:1", "route:c>d", "open"), Value::Bool(false));
    assert_eq!(believed(&k, "agent:2", "route:a>b", "open"), Value::Bool(false));
    assert_eq!(believed(&k, "agent:2", "route:c>d", "open"), Value::Unknown, "it was not addressed to agent:2");
}

#[test]
fn demand_budget_hysteresis_and_residence_choose_the_profile() {
    let mut k = watched_kernel();
    k.goals.clear();
    k.start().unwrap();
    k.set_observation_demand("agent:1", 800).unwrap();
    k.set_observation_demand("agent:2", 900).unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:2"].fidelity, FidelityProfile::EventBased, "nobody moves before the minimum residence is up");
    k.step(2, 100).unwrap();
    // One embodied place: the more observed agent gets it, the other falls through to the default.
    assert_eq!(k.agents["agent:2"].fidelity, FidelityProfile::Embodied);
    assert_eq!(k.agents["agent:1"].fidelity, FidelityProfile::EventBased);
    let lease = k.fidelity.leases.current("agent:2").unwrap().clone();
    assert_eq!((lease.holder.as_str(), lease.epoch), ("executor:host", 2), "a new executor under a new epoch");
    assert!(k.fidelity.validate_epoch("agent:2", DEFAULT_EXECUTOR, 1).is_err(), "the old executor is fenced off");
    assert!(k.event_log.iter().any(|e| e.event_type == "fidelity.changed" && e.entity == "agent:2" && e.reason_code == "watched"));

    // A little less demand is within the hysteresis; a lot less is not, but the minimum residence still holds it.
    k.set_observation_demand("agent:2", 650).unwrap();
    k.set_observation_demand("agent:1", 600).unwrap();
    k.step(3, 100).unwrap();
    assert_eq!(k.agents["agent:2"].fidelity, FidelityProfile::Embodied, "650 is within the hysteresis of 100 below 700");
    k.set_observation_demand("agent:2", 100).unwrap();
    k.set_observation_demand("agent:1", 800).unwrap();
    k.step(4, 100).unwrap();
    // Two ticks after it arrived, the less observed agent leaves, and its place goes to the more observed one.
    assert_eq!(k.agents["agent:2"].fidelity, FidelityProfile::EventBased);
    assert_eq!(k.agents["agent:1"].fidelity, FidelityProfile::Embodied);

    // A pinned agent stays where it is whatever the demand.
    k.agents.get_mut("agent:3").unwrap().fidelity_pinned = true;
    k.set_observation_demand("agent:3", 1000).unwrap();
    k.step(6, 100).unwrap();
    assert_eq!(k.agents["agent:3"].fidelity, FidelityProfile::EventBased);
}

#[test]
fn a_host_takes_an_agent_at_a_safe_point_and_gives_it_back_under_a_new_epoch() {
    let mut k = watched_kernel();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    let sent = k.take_dispatched();
    let mine = sent.iter().find(|i| i.agent_id == "agent:3").unwrap().intent_id.clone();
    assert_eq!(k.intents[&mine].executor_id, DEFAULT_EXECUTOR);

    // The agent has an intent out: the request waits for its outcome (spec 12.2 step 2).
    assert_eq!(k.request_fidelity("agent:3", FidelityProfile::Embodied, Some("executor:game")).unwrap(), None);
    k.step(2, 100).unwrap();
    assert_eq!(k.agents["agent:3"].fidelity, FidelityProfile::EventBased);
    outcome(&mut k, &mine, true);
    k.step(3, 100).unwrap();
    assert_eq!(k.agents["agent:3"].fidelity, FidelityProfile::Embodied, "taken at the first safe point, despite no demand");
    let taken = k.fidelity.leases.current("agent:3").unwrap().clone();
    assert_eq!(taken.holder, "executor:game");
    // Its next intent is the host's to carry out, under the host's epoch.
    let next = k.take_dispatched().into_iter().find(|i| i.agent_id == "agent:3").expect("the agent keeps acting");
    assert_eq!((next.executor_id.as_str(), next.execution_epoch), ("executor:game", taken.epoch));

    // A snapshot keeps the request.
    let mut copy = watched_kernel();
    copy.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(copy.fidelity_requests, k.fidelity_requests);

    // Given back mid-action, it returns to the policy's choice when the action ends, fenced by a newer epoch.
    assert_eq!(k.withdraw_fidelity_request("agent:3").unwrap(), None);
    assert!(k.withdraw_fidelity_request("agent:3").is_err(), "it is no longer held");
    k.step(4, 100).unwrap();
    assert_eq!(k.agents["agent:3"].fidelity, FidelityProfile::Embodied, "not at a safe point yet");
    outcome(&mut k, &next.intent_id, true);
    k.step(5, 100).unwrap();
    assert_eq!(k.agents["agent:3"].fidelity, FidelityProfile::EventBased);
    let back = k.fidelity.leases.current("agent:3").unwrap().clone();
    assert_eq!(back.holder, DEFAULT_EXECUTOR);
    assert!(back.epoch > taken.epoch);
    assert!(k.fidelity.validate_epoch("agent:3", "executor:game", taken.epoch).is_err(), "the host's old lease no longer works");
    assert!(k.fidelity_released.is_empty());

    // At a safe point both are immediate.
    assert!(k.request_fidelity("agent:1", FidelityProfile::Embodied, None).is_ok());
}

// ----------------------------------------------------------------------------------------------- collectives

const COMPANY: &str = r#"{
  "id": "collective:company", "group": "company", "speaks_for": "agent:captain",
  "targets": {"believed": "unrest", "equals": true}, "score": [{"belief": "notice", "weight": 10}],
  "per_target": 1, "max_active": 2, "assigns": "ordered_to", "lease_ticks": 6, "interval": 1, "priority_class": 5
}"#;

fn company() -> CollectiveDef {
    CollectiveDef::from_value(&json::parse(COMPANY).unwrap()).unwrap()
}

/// A captain and three soldiers. A soldier marches where it believes it has been ordered.
fn company_kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("company", 9));
    k.create_agent(AgentRecord::new("agent:captain", "captain")).unwrap();
    for id in ["agent:s1", "agent:s2", "agent:s3"] {
        let mut a = AgentRecord::new(id, "soldier");
        a.memberships.insert("company".into());
        k.create_agent(a).unwrap();
    }
    k.goals.push(goal("goal:obey", 5, ("agent.marched", true.into()), None));
    let order = ActionParam { name: "target".into(), believed: "ordered_to".into(), equals: Some(true.into()), rank_by: None, also: vec![] };
    k.actions.push(action("action:march", Some(order), &[("{target}.ordered_to", true.into())], ("agent.marched", true.into())));
    k.profiles.insert("captain".into(), animus::ArchetypeProfile { id: "captain".into(), goals: vec!["goal:none".into()], actions: vec![] });
    k.collective_defs.push(company());
    for (site, unrest, notice) in [("site:a", true, 3), ("site:b", true, 8), ("site:c", false, 9), ("site:d", true, 1)] {
        tell(&mut k, "agent:captain", site, "unrest", unrest.into());
        tell(&mut k, "agent:captain", site, "notice", notice.into());
    }
    k.start().unwrap();
    k
}

fn open(k: &AnimusKernel) -> Vec<(String, String, String)> {
    let v = k.assignments_value();
    v.as_list()
        .unwrap()
        .iter()
        .filter(|a| a.get("status").and_then(Value::as_str) == Some("active"))
        .map(|a| {
            let f = |key: &str| a.get(key).and_then(Value::as_str).unwrap().to_string();
            (f("recipient"), f("target"), f("id"))
        })
        .collect()
}

#[test]
fn a_collective_definition_round_trips() {
    let c = company();
    assert_eq!(CollectiveDef::from_value(&c.to_value()).unwrap(), c);
    assert!(CollectiveDef::from_value(&json::parse(r#"{"id":"c","group":"g","assigns":"x"}"#).unwrap()).is_err(), "it needs targets");
}

#[test]
fn a_collective_ranks_what_its_leader_believes_and_orders_reach_members_as_beliefs() {
    let mut k = company_kernel();
    k.step(1, 100).unwrap();
    // Two at a time, the worst unrest first. site:c is quiet as far as the captain believes; site:d ranks last.
    let now: Vec<(String, String)> = open(&k).into_iter().map(|(m, t, _)| (m, t)).collect();
    assert_eq!(now, vec![("agent:s1".to_string(), "site:b".to_string()), ("agent:s2".to_string(), "site:a".to_string())]);
    assert!(k.take_dispatched().is_empty(), "an order is an observation: it is acted on the tick after it is given");

    k.step(2, 100).unwrap();
    let sent = k.take_dispatched();
    let of = |agent: &str| sent.iter().find(|i| i.agent_id == agent).map(|i| (i.action_type.clone(), i.parameters.get("target").cloned()));
    assert_eq!(of("agent:s1"), Some(("action:march".to_string(), Some("site:b".into()))));
    assert_eq!(of("agent:s2"), Some(("action:march".to_string(), Some("site:a".into()))));
    assert_eq!(of("agent:s3"), None, "the third soldier has no orders, so nothing to do");
    // Why the soldier marched: its order, and what the captain believed when giving it.
    let s1 = sent.iter().find(|i| i.agent_id == "agent:s1").unwrap();
    let basis = json::encode(&k.intent_basis[&s1.intent_id]);
    assert!(basis.contains("collective:company") && basis.contains("site:b.notice"), "{basis}");

    // A committed march fulfils the order: the soldier is told it is over, and the captain hears how it went.
    outcome(&mut k, &s1.intent_id, true);
    // A refused one fails it, and that target is left alone for one lease.
    let s2 = sent.iter().find(|i| i.agent_id == "agent:s2").unwrap();
    outcome(&mut k, &s2.intent_id, false);
    k.step(3, 100).unwrap();
    assert_eq!(believed(&k, "agent:s1", "site:b", "ordered_to"), Value::Bool(false));
    assert_eq!(believed(&k, "agent:captain", "site:b", "ordered_to_outcome"), "fulfilled".into());
    assert_eq!(believed(&k, "agent:captain", "site:a", "ordered_to_outcome"), "failed".into());
    // The captain still believes there is unrest at site:b, so it sends someone again; site:a is cooling; site:d is next.
    let now: Vec<(String, String)> = open(&k).into_iter().map(|(m, t, _)| (m, t)).collect();
    assert_eq!(now, vec![("agent:s1".to_string(), "site:b".to_string()), ("agent:s2".to_string(), "site:d".to_string())]);
    assert_eq!(k.collectives["collective:company"].members.len(), 3);

    // Once the captain learns site:b is quiet, nobody new is sent there; orders already given run out their lease.
    tell(&mut k, "agent:captain", "site:b", "unrest", false.into());
    for i in k.take_dispatched() {
        outcome(&mut k, &i.intent_id, true);
    }
    k.step(12, 100).unwrap();
    let targets: BTreeSet<String> = open(&k).into_iter().map(|(_, t, _)| t).collect();
    assert!(!targets.contains("site:b") && !targets.contains("site:c"), "{targets:?}");
}

#[test]
fn a_member_with_more_important_business_declines_unless_ordered() {
    let mut k = company_kernel();
    // s1 is tending a wound, which outranks the company's orders.
    k.goals.push(goal("goal:mend", 9, ("agent.mended", true.into()), Some(("agent.wounded", true.into()))));
    tell(&mut k, "agent:s1", "agent", "wounded", true.into());
    k.step(1, 100).unwrap();
    let now: Vec<(String, String)> = open(&k).into_iter().map(|(m, t, _)| (m, t)).collect();
    assert_eq!(now, vec![("agent:s2".to_string(), "site:b".to_string()), ("agent:s3".to_string(), "site:a".to_string())]);
    assert!(k.assignments_value().as_list().unwrap().iter().any(|a| a.get("recipient") == Some(&"agent:s1".into()) && a.get("status") == Some(&"declined".into())));

    // A compulsory assignment is not the member's to decline.
    let mut k = company_kernel();
    k.collective_defs[0].compulsory = true;
    k.goals.push(goal("goal:mend", 9, ("agent.mended", true.into()), Some(("agent.wounded", true.into()))));
    tell(&mut k, "agent:s1", "agent", "wounded", true.into());
    k.step(2, 100).unwrap();
    assert_eq!(open(&k)[0].0, "agent:s1");
}

#[test]
fn an_unanswered_order_expires_and_assignments_survive_a_snapshot() {
    let mut k = company_kernel();
    k.actions.clear(); // nobody can march, so no order is ever carried out
    k.step(2, 100).unwrap();
    assert_eq!(open(&k).len(), 2);
    let mut copy = company_kernel();
    copy.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(copy.assignments_value(), k.assignments_value());
    assert_eq!(copy.state_hash(), k.state_hash());
    k.step(8, 100).unwrap();
    let expired = k.assignments_value().as_list().unwrap().iter().filter(|a| a.get("status") == Some(&"expired".into())).count();
    assert_eq!(expired, 2, "the first two orders ran out their lease of six ticks");
    assert_eq!(believed(&k, "agent:captain", "site:b", "ordered_to_outcome"), "expired".into());
}

/// Spec 13: "Carry deferred work forward." An order a collective gives, and the word that it is over, are
/// observations the kernel makes itself: when they do not fit the observation queue they are carried, not
/// dropped, so every member hears its order and the leader hears how each went (V-021).
#[test]
fn orders_and_their_end_that_do_not_fit_the_queue_are_carried_not_dropped() {
    let mut k = company_kernel();
    k.actions.clear(); // nobody can march, so every order runs out its lease
    k.cfg.max_queue_depth = 1;
    k.step(1, 100).unwrap();
    assert_eq!(open(&k).len(), 2);
    assert_eq!(k.backpressure_rejections, 0, "nothing was refused");
    assert_eq!(k.deferred_observations(), 1, "the second order waits for the queue");
    k.step(2, 100).unwrap();
    assert_eq!(believed(&k, "agent:s1", "site:b", "ordered_to"), true.into(), "the first soldier heard its order");
    assert_eq!(believed(&k, "agent:s2", "site:a", "ordered_to"), true.into(), "and so did the second: its order was carried, not dropped");
    assert_eq!(k.deferred_observations(), 0);
    k.step(8, 100).unwrap();
    let expired = k.assignments_value().as_list().unwrap().iter().filter(|a| a.get("status") == Some(&"expired".into())).count();
    assert_eq!(expired, 2, "both orders ran out their lease");
    assert_eq!(believed(&k, "agent:s1", "site:b", "ordered_to"), false.into(), "each soldier is told its orders are over");
    assert_eq!(believed(&k, "agent:s2", "site:a", "ordered_to"), false.into());
    assert_eq!(believed(&k, "agent:captain", "site:a", "ordered_to_outcome"), "expired".into(), "and the captain hears how each went");
    assert_eq!(believed(&k, "agent:captain", "site:b", "ordered_to_outcome"), "expired".into());
    assert_eq!(k.backpressure_rejections, 0, "nothing was refused on the way");
    assert_eq!(k.deferred_observations(), 0);
}

#[test]
fn a_package_carries_fidelity_and_collectives_and_checks_them() {
    let doc = format!(
        r#"{{"format":"animus.agent_package","format_version":1,"package_id":"test:life","version":"1","seed":3,
            "goals":[{{"id":"goal:obey","priority_class":5,"urgency":500,"desired_state":{{"agent.marched":true}}}}],
            "actions":[{{"id":"action:march","preconditions":{{"{{target}}.ordered_to":true}},"predicted_effects":{{"agent.marched":true}},
                        "parameters":[{{"name":"target","believed":"ordered_to","equals":true,"also":{{"at":"$location"}}}}]}}],
            "agents":[{{"id":"agent:captain","archetype":"captain"}},{{"id":"agent:s1","archetype":"soldier","memberships":["company"]}}],
            "fidelity":{POLICY},"collectives":[{COMPANY}]}}"#
    );
    let pkg = AgentPackage::from_value(&json::parse(&doc).unwrap()).unwrap();
    assert!(pkg.validate().iter().all(|i| !i.error), "{:?}", pkg.validate());
    let again = AgentPackage::from_value(&json::parse(&json::encode(&pkg.to_value())).unwrap()).unwrap();
    assert_eq!(again, pkg);
    let k = pkg.instantiate().unwrap();
    assert!(k.fidelity_policy.is_some());
    assert_eq!(k.collective_defs.len(), 1);
    assert_eq!(k.actions[0].parameters[0].also, vec![("at".to_string(), Value::from("$location"))]);

    let mut bad = pkg.clone();
    bad.collectives[0].speaks_for = Some("agent:nobody".into());
    assert!(bad.validate().iter().any(|i| i.error && i.path == "collectives/collective:company/speaks_for"));
    let mut idle = pkg.clone();
    idle.collectives[0].assigns = "sent_to".into();
    assert!(idle.validate().iter().any(|i| !i.error && i.path == "collectives/collective:company/assigns"), "an order nobody reads is dead content");
}

// ----------------------------------------------------------------------------------------------- affordances

#[test]
fn an_agent_chooses_among_the_opportunities_it_knows_of_where_it_is() {
    let mut k = AnimusKernel::new(KernelConfig::new("affordance", 2));
    let mut a = AgentRecord::new("agent:1", "smith");
    a.location = Some("place:forge".into());
    k.create_agent(a).unwrap();
    k.goals.push(goal("goal:work", 1, ("agent.working", true.into()), None));
    let slot = ActionParam {
        name: "target".into(),
        believed: "available".into(),
        equals: Some(true.into()),
        rank_by: None,
        also: vec![("offers".into(), "example:smith".into()), ("at".into(), "$location".into())],
    };
    k.actions.push(action("action:take", Some(slot), &[("{target}.available", true.into())], ("agent.working", true.into())));
    // Three opportunities: the right work elsewhere, other work here, and the right work here.
    for (offer, offers, at) in [("offer:far", "example:smith", "place:yard"), ("offer:stall", "example:trade", "place:forge"), ("offer:anvil", "example:smith", "place:forge")] {
        tell(&mut k, "agent:1", offer, "available", true.into());
        tell(&mut k, "agent:1", offer, "offers", offers.into());
        tell(&mut k, "agent:1", offer, "at", at.into());
    }
    k.start().unwrap();
    k.step(2, 100).unwrap();
    let sent = k.take_dispatched();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].parameters.get("target"), Some(&"offer:anvil".into()));
    // The agent's known opportunities can be listed, and the intent cites what it believed of the one it chose.
    assert_eq!(k.affordances("agent:1").len(), 3);
    let basis = json::encode(&k.intent_basis[&sent[0].intent_id]);
    assert!(basis.contains("offer:anvil.offers") && basis.contains("offer:anvil.at"), "{basis}");

    // The reference sensors turn an offer event into those three beliefs.
    let rules = animus::affordance_perception();
    let payload = json::parse(r#"{"offer":"offer:x","action":"example:smith","place":"place:forge","available":true}"#).unwrap();
    let learned: Vec<(String, Value)> = rules.iter().flat_map(|r| r.observe("offer.opened", "offer:x", &payload, &["agent:1".to_string()], 1, "world")).map(|o| (o.predicate, o.value)).collect();
    assert_eq!(learned, vec![("available".to_string(), Value::Bool(true)), ("offers".to_string(), "example:smith".into()), ("at".to_string(), "place:forge".into())]);
}

/// A5.1: "Do not infer that membership grants access to private beliefs" (BA-CAR-001 AN-01.T1: "from permitted
/// observations"). A company whose content names nobody it speaks for decides on what is addressed to it: its soldiers
/// and the captain believe there is unrest, and it orders nothing; told of unrest at site:a itself, it sends a soldier
/// there. Before, it pooled every member's private beliefs.
#[test]
fn a_collective_that_speaks_for_nobody_decides_on_what_it_is_told() {
    let mut k = company_kernel();
    k.collective_defs[0].speaks_for = None;
    for s in ["agent:s1", "agent:s2", "agent:s3"] {
        tell(&mut k, s, "site:b", "unrest", true.into());
        tell(&mut k, s, "site:b", "notice", 8.into());
    }
    k.step(1, 100).unwrap();
    assert!(open(&k).is_empty(), "its members' beliefs are theirs: {:?}", open(&k));
    tell(&mut k, "collective:company", "site:a", "unrest", true.into());
    tell(&mut k, "collective:company", "site:a", "notice", 5.into());
    k.step(2, 100).unwrap();
    let targets: Vec<String> = open(&k).into_iter().map(|(_, t, _)| t).collect();
    assert_eq!(targets, vec!["site:a".to_string()], "what it was told, and nothing else");
}
