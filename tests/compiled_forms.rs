//! What the compiled forms must keep of the content's text forms: the cases the declared forms allow that a slot
//! does not cover directly (a parameter inside a longer text, two parameters bound to one thing, a rank read through
//! a dotted key), the label space a kernel shares, and the tables the kernel keeps its actors in.

use animus::beliefs::{BeliefStore, Observation};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{plan_for_agent, ActionParam, AgentActionDef, GoalDef};
use animus::subjects::Subjects;
use animus::types::AgentRecord;
use animus::{GoapOutcome, GoapState};
use nexus::{LabelSpace, Labels, Value};
use std::collections::BTreeSet;

fn told(store: &mut BeliefStore, subject: &str, predicate: &str, value: Value) {
    store.observe(Observation { recipient: "agent:1".into(), subject: subject.into(), predicate: predicate.into(), value, tick: 1, source: "test".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
}

fn param(name: &str, believed: &str) -> ActionParam {
    ActionParam { name: name.into(), believed: believed.into(), equals: None, rank_by: None, also: vec![] }
}

fn action(id: &str, parameters: Vec<ActionParam>, preconditions: GoapState, predicted_effects: GoapState) -> AgentActionDef {
    AgentActionDef { id: id.into(), preconditions, predicted_effects, cost: 1, duration_ticks: 1, required_capabilities: BTreeSet::new(), required_reservations: vec![], interruptible: true, parameters }
}

fn goal(desired_state: GoapState) -> GoalDef {
    GoalDef {
        id: "goal".into(),
        priority_class: 1,
        urgency: 0,
        preference: 0,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state,
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: Default::default(),
        terms: vec![],
    }
}

#[test]
fn a_parameter_inside_a_longer_text_is_filled_and_a_parameter_as_a_value_is_what_it_is_bound_to() {
    let mut beliefs = BeliefStore::new(8);
    told(&mut beliefs, "d1", "is_door", true.into());
    told(&mut beliefs, "lock_d1", "open", true.into());
    let pass = action(
        "pass",
        vec![param("n", "is_door")],
        GoapState::from([("lock_{n}.open".into(), true.into())]),
        GoapState::from([("{n}.passed".into(), true.into()), ("last.through".into(), "{n}".into())]),
    );
    let (grounded, cut) = pass.ground_at(&beliefs, None);
    assert!(!cut);
    assert_eq!(grounded.len(), 1);
    assert_eq!(grounded[0].id, "pass?n=d1");
    assert_eq!(grounded[0].preconditions, GoapState::from([("lock_d1.open".into(), true.into())]));
    assert_eq!(grounded[0].effects, GoapState::from([("d1.passed".into(), true.into()), ("last.through".into(), "d1".into())]));

    let agent = AgentRecord::new("agent:1", "walker");
    let plan = plan_for_agent(&agent, &beliefs, &goal(GoapState::from([("last.through".into(), "d1".into())])), &[pass.clone()], 100).unwrap().expect("a plan");
    assert_eq!(plan.steps, vec!["pass?n=d1".to_string()]);
    assert_eq!(plan.dependencies, BTreeSet::from(["lock_d1.open".to_string()]), "the plan rests on the fact the filled key names");

    // The lock shut: the one grounding needs what is not so and nothing makes so.
    let mut shut = BeliefStore::new(8);
    told(&mut shut, "d1", "is_door", true.into());
    told(&mut shut, "lock_d1", "open", false.into());
    let none = plan_for_agent(&agent, &shut, &goal(GoapState::from([("d1.passed".into(), true.into())])), &[pass], 100).unwrap();
    assert!(matches!(none, Err(GoapOutcome::ProvenInfeasible { .. })), "{none:?}");
}

#[test]
fn two_parameters_bound_to_one_thing_name_one_fact_and_the_later_key_has_the_last_word() {
    let swap = action("swap", vec![param("a", "thing"), param("b", "thing")], GoapState::new(), GoapState::from([("{a}.held".into(), true.into()), ("{b}.held".into(), false.into())]));
    let mut one = BeliefStore::new(8);
    told(&mut one, "x", "thing", true.into());
    let (grounded, _) = swap.ground_at(&one, None);
    assert_eq!(grounded.len(), 1);
    assert_eq!(grounded[0].effects, GoapState::from([("x.held".into(), false.into())]), "`{{b}}.held` is written after `{{a}}.held`");
    let agent = AgentRecord::new("agent:1", "hand");
    let wanted = goal(GoapState::from([("x.held".into(), true.into())]));
    assert!(matches!(plan_for_agent(&agent, &one, &wanted, &[swap.clone()], 100).unwrap(), Err(GoapOutcome::ProvenInfeasible { .. })));

    let mut two = one.clone();
    told(&mut two, "y", "thing", true.into());
    let plan = plan_for_agent(&agent, &two, &wanted, &[swap], 100).unwrap().expect("a plan");
    assert_eq!(plan.steps, vec!["swap?a=x&b=y".to_string()]);
}

#[test]
fn a_rank_read_through_a_dotted_key_orders_the_candidates() {
    let mut beliefs = BeliefStore::new(8);
    for (market, score) in [("m1", 3), ("m2", 9), ("m3", 5)] {
        told(&mut beliefs, market, "market", true.into());
        told(&mut beliefs, &format!("{market}.score"), "total", score.into());
    }
    told(&mut beliefs, "m0", "market", true.into());
    let mut to = param("m", "market");
    to.rank_by = Some("score.total".into());
    let go = action("go", vec![to], GoapState::new(), GoapState::from([("agent.at".into(), "{m}".into())]));
    let ids: Vec<String> = go.ground_at(&beliefs, None).0.into_iter().map(|g| g.id).collect();
    assert_eq!(ids, ["go?m=m2", "go?m=m3", "go?m=m1", "go?m=m0"], "highest first, and one with no number last");
}

#[test]
fn free_text_in_a_predicate_declared_to_hold_text_adds_no_name_to_the_shared_space() {
    let labels = Labels::new(LabelSpace::declared(["agent:1", "bridge", "note", "open"]));
    let mut k = AnimusKernel::new(KernelConfig::new("shared", 1));
    k.share_labels(labels.clone(), &["note"]);
    assert!(k.labels().same_space(&labels));
    k.create_agent(AgentRecord::new("agent:1", "reader")).unwrap();
    let before = labels.read().len();
    let store = k.beliefs_mut("agent:1").expect("its store");
    told(store, "bridge", "note", "the bridge was out when I came by last night".into());
    told(store, "bridge", "open", "half".into());
    assert_eq!(labels.find("the bridge was out when I came by last night"), None, "free text is kept as text");
    assert!(labels.find("half").is_some(), "any other text a belief holds is a name");
    assert!(labels.read().len() > before);
    assert_eq!(k.beliefs["agent:1"].get("bridge", "note"), Value::from("the bridge was out when I came by last night"));
    assert_eq!(k.beliefs["agent:1"].get("bridge", "open"), Value::from("half"));
    // The store reads back the same from its written form, in a space of its own.
    let again = BeliefStore::from_value(&k.beliefs["agent:1"].to_value());
    assert_eq!(again, k.beliefs["agent:1"]);
}

#[test]
fn a_table_lists_its_subjects_by_the_text_of_their_ids_and_a_copy_shares_rows_until_one_is_written() {
    let labels = Labels::new(LabelSpace::new());
    let mut table: Subjects<Vec<i64>> = Subjects::logged(labels.clone());
    for id in ["agent:9", "agent:10", "agent:2", "agent:1"] {
        table.insert(id.to_string(), vec![id.len() as i64]);
    }
    assert_eq!(table.keys().map(String::as_str).collect::<Vec<_>>(), ["agent:1", "agent:10", "agent:2", "agent:9"], "the order of the text, not of arrival");
    assert_eq!(table.next_after(None).map(String::as_str), Some("agent:1"));
    assert_eq!(table.next_after(Some("agent:10")).map(String::as_str), Some("agent:2"));
    assert_eq!(table.next_after(Some("agent:15")).map(String::as_str), Some("agent:2"), "an id nobody has is placed by its text");
    assert_eq!(table.next_after(Some("agent:9")), None);
    assert_eq!(table.take_written().len(), 4);

    let kept = table.clone();
    assert_ne!(kept.serial(), table.serial(), "a copy is another table");
    table.get_mut("agent:2").unwrap().push(7);
    table.remove("agent:9");
    assert_eq!(kept["agent:2"], vec![7], "the copy keeps the row as it was");
    assert_eq!(table["agent:2"], vec![7, 7]);
    assert_eq!(kept.len(), 4);
    assert_eq!(table.len(), 3);
    let written = table.take_written();
    assert_eq!(written.len(), 2, "the rows written since the log was last taken: {written:?}");
    assert_eq!(table.label_of("agent:2"), labels.find("agent:2"));
    assert!(table.at(labels.find("agent:9").unwrap()).is_none());
}

#[test]
fn a_kernel_that_joins_a_wire_numbers_names_as_every_other_part_on_it_does() {
    use nexus::vocabulary::{Symbol, SymbolKind, Vocabulary};
    let mut vocabulary = Vocabulary::new();
    for (id, ty) in [("open", "bool"), ("note", "string"), ("at", "entity")] {
        vocabulary.define(Symbol::new(SymbolKind::Predicate, id, "test:pack", "1", Value::map([("type", ty.into())])).unwrap()).unwrap();
    }
    let wire = nexus::Wire::from_vocabulary(&vocabulary);
    let mut k = AnimusKernel::new(KernelConfig::new("joined", 1));
    k.create_agent(AgentRecord::new("agent:1", "reader")).unwrap();
    told(k.beliefs_mut("agent:1").unwrap(), "bridge", "open", true.into());
    nexus::DecisionCollector::join_wire(&mut k, &wire);
    assert!(k.labels().same_space(wire.labels()));
    assert_eq!(k.beliefs["agent:1"].get("bridge", "open"), Value::Bool(true), "what it held before it joined is read into the shared space");
    let open = wire.labels().find("open").expect("declared");
    assert!(wire.labels().read().is_declared(open));
    assert_eq!(k.beliefs["agent:1"].rows()[0].key.predicate(), open, "the kernel's row names the predicate by the wire's number");
    told(k.beliefs_mut("agent:1").unwrap(), "bridge", "note", "mind the third plank".into());
    assert_eq!(wire.labels().find("mind the third plank"), None, "a predicate the vocabulary declares `string` keeps its text as text");
}
