//! A goal's and an action's interruption policy at run time (spec 9.2: "Each goal definition must include ... priority
//! class, interruption policy, completion predicate"; "A critical interruption must cancel or suspend only actions that
//! permit interruption. An uninterruptible operation must finish or reach a declared safe boundary before the next
//! conflicting action begins"; addendum A4.5: "When urgent work interrupts an activity: 1. Check the interruption policy
//! and the active action's safe boundary"; A6.4: "Give applicable hard constraints and interruption rules precedence over
//! scores").
//!
//! - An uninterruptible goal is not replaced, by a goal of a higher priority class or of a higher utility, before its
//!   boundary: it is met (its desired state is believed), it is no longer eligible, or it failed (the plan stage proved
//!   no plan reaches it). Neither the goal stage's provider nor the host's decision point is asked to replace it.
//! - An uninterruptible action under way is not stopped by urgent work: no cancellation is asked of its executor, it
//!   runs to its outcome, and its outcome counts; the activity it serves is suspended when that outcome comes.
//! - Interruptible ones behave as before, beside each case.
//! - Both hold across a save and a restore, and nothing is sent or counted twice.
//!
//! Driven through the kernel's tick and, where a host would, the C ABI (`al_receive`, `al_step`, `al_poll`). The ABI has
//! no message that carries content, so goals and actions are put on the instance's kernel, as `tests/abi.rs` does.

use animus::abi::*;
use animus::agency::{ActivityInstance, ActivityStatus, AssignmentStatus, CollectiveAgent};
use animus::vocabulary::assignment_event;
use animus::beliefs::Observation;
use animus::content::{DecisionProfile, StageSetting};
use animus::decision::{DecisionAnswer, DecisionRequest, GoalRequest, GoalResult, PlanOutcome, PlanRequest};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::{ActionOutcome, AgentRecord, IntentStatus};
use nexus::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

// ------------------------------------------------------------------------------------------------------ content

fn state(key: &str) -> BTreeMap<String, Value> {
    if key.is_empty() {
        BTreeMap::new()
    } else {
        BTreeMap::from([(key.to_string(), Value::Bool(true))])
    }
}

fn goal(id: &str, priority_class: i64, benefit: i64, desired: &str, eligibility: &str, interruptible: bool) -> GoalDef {
    GoalDef {
        id: id.into(),
        priority_class,
        urgency: 0,
        preference: 0,
        obligation: 0,
        expected_benefit: benefit,
        estimated_cost: 0,
        risk: 0,
        desired_state: state(desired),
        min_commitment_ticks: 0,
        interruptible,
        need_trigger: None,
        eligibility: state(eligibility),
        terms: Vec::new(),
    }
}

fn action(id: &str, pre: &str, eff: &str, interruptible: bool) -> AgentActionDef {
    AgentActionDef {
        id: id.into(),
        preconditions: state(pre),
        predicted_effects: state(eff),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::new(),
        required_reservations: Vec::new(),
        interruptible,
        parameters: Vec::new(),
    }
}

/// A guard on duty: guarding the gate (taking the post, then standing watch) is a goal of class 1 worth 100. Fleeing a
/// fire is an emergency (class 2), and a feast is of the guard's own class and worth 900, far past the hysteresis. Each
/// is eligible only once the guard believes its condition.
fn content(k: &mut AnimusKernel, guard_interruptible: bool, watch_interruptible: bool) {
    k.goals = vec![
        goal("goal:guard", 1, 100, "gate.guarded", "duty.on", guard_interruptible),
        goal("goal:flee", 2, 50, "self.safe", "fire.near", true),
        goal("goal:feast", 1, 900, "feast.eaten", "feast.ready", true),
    ];
    k.actions = vec![
        action("take_post", "post.open", "post.taken", true),
        action("stand_watch", "post.taken", "gate.guarded", watch_interruptible),
        action("run_away", "", "self.safe", true),
        action("eat", "", "feast.eaten", true),
    ];
}

fn observation(recipient: &str, fact: &str, value: bool, tick: i64) -> String {
    let (subject, predicate) = fact.rsplit_once('.').unwrap();
    format!(r#"{{"type":"observation","recipient":"{recipient}","subject":"{subject}","predicate":"{predicate}","value":{value},"tick":{tick},"source":"host","confidence":1000}}"#)
}

fn tell(k: &mut AnimusKernel, recipient: &str, fact: &str, value: bool) {
    let t = k.tick();
    k.push_observation(Observation::from_value(&json::parse(&observation(recipient, fact, value, t)).unwrap()).unwrap()).unwrap();
}

fn held(k: &AnimusKernel, who: &str) -> Vec<(String, String)> {
    k.filter_events(Some(who), Some("goal.held")).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect()
}

fn goal_of(k: &AnimusKernel, who: &str) -> Option<String> {
    k.agents[who].current_goal.clone()
}

// -------------------------------------------------------------------------------------------------------- C ABI

unsafe fn kernel<'a>(inst: *mut AlInstance) -> &'a mut AnimusKernel {
    &mut (*inst).kernel
}

unsafe fn send(inst: *mut AlInstance, message: &str) -> AlStatus {
    al_receive(inst, AlView { data: message.as_ptr(), len: message.len() })
}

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

fn kind(m: &Value) -> &str {
    m.get("type").and_then(Value::as_str).unwrap()
}

fn text<'a>(m: &'a Value, key: &str) -> &'a str {
    m.get(key).and_then(Value::as_str).unwrap()
}

/// The intents an `al_poll` handed out, as (intent id, action).
fn intents(out: &[Value]) -> Vec<(String, String)> {
    out.iter().filter(|m| kind(m) == "intent").map(|m| (text(m, "intent_id").to_string(), text(m, "action_type").to_string())).collect()
}

fn cancels(out: &[Value]) -> Vec<(String, String)> {
    out.iter().filter(|m| kind(m) == "cancel").map(|m| (text(m, "intent_id").to_string(), text(m, "reason").to_string())).collect()
}

unsafe fn committed(inst: *mut AlInstance, intent_id: &str, outcome_id: &str) -> AlStatus {
    let t = kernel(inst).tick();
    send(inst, &format!(r#"{{"type":"outcome","intent_id":"{intent_id}","outcome_id":"{outcome_id}","status":"committed","completion_tick":{t},"reason_code":"OK"}}"#))
}

/// An instance with the guard's content and one guard on duty who believes the post open.
unsafe fn guard_instance(id: &str, guard_interruptible: bool, watch_interruptible: bool) -> *mut AlInstance {
    let config = format!(r#"{{"id":"{id}","seed":5}}"#);
    let mut inst: *mut AlInstance = std::ptr::null_mut();
    assert_eq!(al_create(AlView { data: config.as_ptr(), len: config.len() }, &mut inst), AL_OK);
    let executor = br#"{"id":"executor:default"}"#;
    assert_eq!(al_register_executor(inst, AlView { data: executor.as_ptr(), len: executor.len() }), AL_OK);
    assert_eq!(al_start(inst), AL_OK);
    content(kernel(inst), guard_interruptible, watch_interruptible);
    inst
}

unsafe fn on_duty(inst: *mut AlInstance) {
    assert_eq!(send(inst, r#"{"type":"agent.create","agent_id":"agent:g","archetype":"guard"}"#), AL_OK);
    assert_eq!(send(inst, &observation("agent:g", "duty.on", true, 0)), AL_OK);
    assert_eq!(send(inst, &observation("agent:g", "post.open", true, 0)), AL_OK);
    assert_eq!(polled(inst).iter().map(kind).collect::<Vec<_>>(), ["agent.created"]);
}

unsafe fn snapshot(inst: *mut AlInstance) -> Vec<u8> {
    let mut buffer = AlBuffer { data: std::ptr::null_mut(), len: 0 };
    assert_eq!(al_snapshot(inst, &mut buffer), AL_OK);
    let saved = std::slice::from_raw_parts(buffer.data, buffer.len).to_vec();
    al_buffer_free(buffer);
    saved
}

unsafe fn restore(inst: *mut AlInstance, saved: &[u8]) {
    assert_eq!(al_restore(inst, AlView { data: saved.as_ptr(), len: saved.len() }), AL_OK);
}

// ------------------------------------------------------------------------------------------------------- goals

/// The guard takes the post; while it does, an emergency (a fire: a goal of a higher priority class) or a better goal of
/// its own class (a feast worth 900 against 100) becomes eligible. Returns the actions handed out at each of three steps,
/// the guard's goal after each, and the `goal.held` events.
unsafe fn guard_run(guard_interruptible: bool, alarm: &str) -> (Vec<Vec<String>>, Vec<Option<String>>, Vec<(String, String)>) {
    let inst = guard_instance("interrupt:goal", guard_interruptible, true);
    on_duty(inst);
    let mut sent = Vec::new();
    let mut goals = Vec::new();

    assert_eq!(al_step(inst, 1, 100), AL_OK);
    let first = intents(&polled(inst));
    sent.push(first.iter().map(|(_, a)| a.clone()).collect());
    goals.push(goal_of(kernel(inst), "agent:g"));
    assert_eq!(committed(inst, &first[0].0, "o:post"), AL_OK);
    assert_eq!(send(inst, &observation("agent:g", alarm, true, 1)), AL_OK);

    assert_eq!(al_step(inst, 2, 100), AL_OK);
    let second = intents(&polled(inst));
    sent.push(second.iter().map(|(_, a)| a.clone()).collect());
    goals.push(goal_of(kernel(inst), "agent:g"));
    // The step that went out is done, and the world tells the guard what it did.
    assert_eq!(committed(inst, &second[0].0, "o:second"), AL_OK);
    let done = match second[0].1.as_str() {
        "stand_watch" => "gate.guarded",
        "run_away" => "self.safe",
        _ => "feast.eaten",
    };
    assert_eq!(send(inst, &observation("agent:g", done, true, 2)), AL_OK);

    assert_eq!(al_step(inst, 3, 100), AL_OK);
    sent.push(intents(&polled(inst)).into_iter().map(|(_, a)| a).collect());
    goals.push(goal_of(kernel(inst), "agent:g"));
    let events = held(kernel(inst), "agent:g");
    al_destroy(inst);
    (sent, goals, events)
}

/// "An uninterruptible goal is not replaced by a higher-scoring goal before its defined boundary." Against an
/// emergency (a higher priority class) and against a far higher utility in its own class, the uninterruptible guard
/// stands watch after taking the post, and only once it believes the gate guarded (its completion predicate) does it
/// take up the other goal. The interruptible guard, as before, drops the gate for the other goal at once.
#[test]
fn an_uninterruptible_goal_is_not_replaced_by_an_emergency_or_a_higher_utility_before_it_is_met() {
    unsafe {
        for (alarm, other, other_action) in [("fire.near", "goal:flee", "run_away"), ("feast.ready", "goal:feast", "eat")] {
            let (sent, goals, events) = guard_run(false, alarm);
            assert_eq!(sent, vec![vec!["take_post".to_string()], vec!["stand_watch".into()], vec![other_action.into()]], "{alarm}: the watch is stood, then the other goal");
            assert_eq!(goals, vec![Some("goal:guard".to_string()), Some("goal:guard".into()), Some(other.into())], "{alarm}");
            assert_eq!(events, vec![("goal:guard".to_string(), "UNINTERRUPTIBLE".to_string())], "{alarm}: the hold is said once, the decision it held off");

            let (sent, goals, events) = guard_run(true, alarm);
            assert_eq!(sent, vec![vec!["take_post".to_string()], vec![other_action.into()], vec![]], "{alarm}: interruptible, the other goal at once (as before)");
            assert_eq!(goals[1], Some(other.to_string()), "{alarm}");
            assert!(events.is_empty());
        }
    }
}

/// The goal's other boundaries (spec 9.2: an eligibility predicate; a failed goal is one no plan reaches, spec 10.2:
/// "Do not report that a goal is impossible unless the search proves that result"). Losing its eligibility ends the
/// hold at the next decision. A guard that believes the post closed has no plan for the gate (plan.rejected
/// PROVEN_INFEASIBLE): the failed goal does not hold the guard, and the feast is taken up as soon as it is eligible.
/// Once a plan for the goal is made again, it holds again: a search that ran out of budget is no failure.
#[test]
fn an_uninterruptible_goal_is_released_when_it_is_no_longer_eligible_or_has_failed() {
    // Eligibility.
    let mut k = AnimusKernel::new(KernelConfig::new("interrupt:eligibility", 5));
    k.start().unwrap();
    content(&mut k, false, true);
    k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
    tell(&mut k, "agent:g", "duty.on", true);
    tell(&mut k, "agent:g", "post.open", true);
    k.step(1, 100).unwrap();
    let post = k.take_dispatched();
    assert_eq!(post.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["take_post"]);
    tell(&mut k, "agent:g", "feast.ready", true);
    k.step(2, 100).unwrap();
    assert_eq!(goal_of(&k, "agent:g").as_deref(), Some("goal:guard"), "held while the post is being taken");
    assert!(k.take_dispatched().is_empty(), "the post is still being taken");
    tell(&mut k, "agent:g", "duty.on", false);
    k.step(3, 100).unwrap();
    assert_eq!(goal_of(&k, "agent:g").as_deref(), Some("goal:feast"), "off duty, the guard is no longer held");
    k.apply_outcome(ActionOutcome { intent_id: post[0].intent_id.clone(), outcome_id: "o:post".into(), status: IntentStatus::Committed, completion_tick: 3, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
    k.step(4, 100).unwrap();
    assert_eq!(k.take_dispatched().iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["eat"]);

    // Failure.
    let mut k = AnimusKernel::new(KernelConfig::new("interrupt:failure", 5));
    k.start().unwrap();
    content(&mut k, false, true);
    k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
    tell(&mut k, "agent:g", "duty.on", true);
    k.step(1, 100).unwrap();
    assert_eq!(goal_of(&k, "agent:g").as_deref(), Some("goal:guard"));
    let rejected: Vec<String> = k.filter_events(Some("agent:g"), Some("plan.rejected")).iter().map(|e| e.reason_code.clone()).collect();
    assert_eq!(rejected, ["PROVEN_INFEASIBLE"]);
    tell(&mut k, "agent:g", "feast.ready", true);
    k.step(2, 100).unwrap();
    assert_eq!(goal_of(&k, "agent:g").as_deref(), Some("goal:feast"), "a goal that failed holds nobody");
    assert!(held(&k, "agent:g").is_empty());
    assert_eq!(k.take_dispatched().iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["eat"]);

    // A goal planned again after a failure holds again.
    let mut k = AnimusKernel::new(KernelConfig::new("interrupt:replanned", 5));
    k.start().unwrap();
    content(&mut k, false, true);
    k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
    tell(&mut k, "agent:g", "duty.on", true);
    k.step(1, 100).unwrap();
    tell(&mut k, "agent:g", "post.open", true);
    k.step(2, 100).unwrap();
    assert_eq!(k.take_dispatched().iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["take_post"], "planned after all");
    tell(&mut k, "agent:g", "feast.ready", true);
    k.step(3, 100).unwrap();
    assert_eq!(goal_of(&k, "agent:g").as_deref(), Some("goal:guard"), "held again");
    assert_eq!(held(&k, "agent:g"), vec![("goal:guard".to_string(), "UNINTERRUPTIBLE".to_string())]);
}

/// A provider that always names the feast when it is offered, and keeps what it was asked.
struct Feaster {
    asked: Rc<RefCell<Vec<Vec<String>>>>,
}

impl animus::decision::DecisionProvider for Feaster {
    fn name(&self) -> &str {
        "host:feaster"
    }
    fn select_goal(&mut self, request: &GoalRequest) -> nexus::Result<GoalResult> {
        self.asked.borrow_mut().push(request.candidates.iter().map(|c| c.goal_id.clone()).collect());
        let pick = request.candidates.iter().find(|c| c.goal_id == "goal:feast").or(request.candidates.first());
        Ok(pick.map_or(GoalResult::None, |c| GoalResult::Selected(c.goal_id.clone())))
    }
    fn plan(&mut self, _request: &PlanRequest) -> nexus::Result<PlanOutcome> {
        Err(nexus::NexusError::new(nexus::ErrorCode::Unsupported, "goals only"))
    }
}

/// A6.4: "Give applicable hard constraints and interruption rules precedence over scores." While the uninterruptible
/// guard is held, neither the goal stage's provider nor the host's decision point is put the choice of a goal: the
/// feast they would pick is not taken. The decision point still chooses the guard's next action. At the boundary both
/// are asked again, and their choice is taken. With an interruptible guard they are asked, and the feast is taken at once.
#[test]
fn neither_a_provider_nor_the_decision_point_replaces_a_held_goal() {
    for guard_interruptible in [false, true] {
        let mut k = AnimusKernel::new(KernelConfig::new("interrupt:deciders", 5));
        k.start().unwrap();
        content(&mut k, guard_interruptible, true);
        let asked = Rc::new(RefCell::new(Vec::new()));
        k.register_decision_provider("host:feaster", Box::new(Feaster { asked: asked.clone() })).unwrap();
        k.decision_profiles.insert(
            "profile:guard".into(),
            DecisionProfile { id: "profile:guard".into(), archetype: Some("guard".into()), goal: Some(StageSetting { provider: "host:feaster".into(), budget: 10, version: None }), ..Default::default() },
        );
        let points: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let seen = points.clone();
        k.set_decision_point(move |request: &DecisionRequest| {
            match request {
                DecisionRequest::SelectGoal { candidates, .. } => {
                    seen.borrow_mut().push("select_goal".into());
                    return DecisionAnswer::Choose(candidates.iter().position(|c| c.goal_id == "goal:feast").unwrap_or(0));
                }
                DecisionRequest::NextAction { .. } => seen.borrow_mut().push("next_action".into()),
                _ => {}
            }
            DecisionAnswer::Choose(0)
        });
        k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
        tell(&mut k, "agent:g", "duty.on", true);
        tell(&mut k, "agent:g", "post.open", true);
        k.step(1, 100).unwrap();
        let post = k.take_dispatched();
        k.apply_outcome(ActionOutcome { intent_id: post[0].intent_id.clone(), outcome_id: "o:post".into(), status: IntentStatus::Committed, completion_tick: 1, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
        assert_eq!(asked.borrow().len(), 1);
        points.borrow_mut().clear();
        tell(&mut k, "agent:g", "feast.ready", true);
        k.step(2, 100).unwrap();
        let second: Vec<String> = k.take_dispatched().into_iter().map(|i| i.action_type).collect();
        if guard_interruptible {
            assert_eq!(asked.borrow().len(), 2, "the provider is asked");
            assert_eq!(*points.borrow(), ["select_goal", "next_action"]);
            assert_eq!((goal_of(&k, "agent:g").as_deref(), second), (Some("goal:feast"), vec!["eat".to_string()]));
            continue;
        }
        assert_eq!(asked.borrow().len(), 1, "the provider is not asked to replace the held goal");
        assert_eq!(*points.borrow(), ["next_action"], "nor is the decision point; it still chooses the next action");
        assert_eq!((goal_of(&k, "agent:g").as_deref(), second.clone()), (Some("goal:guard"), vec!["stand_watch".to_string()]));
        let watch = k.intents.values().find(|i| i.action_type == "stand_watch").unwrap().intent_id.clone();
        k.apply_outcome(ActionOutcome { intent_id: watch, outcome_id: "o:watch".into(), status: IntentStatus::Committed, completion_tick: 2, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
        tell(&mut k, "agent:g", "gate.guarded", true);
        k.step(3, 100).unwrap();
        assert_eq!(asked.borrow().len(), 2, "met, the guard's goal is put to the provider again");
        assert_eq!((goal_of(&k, "agent:g").as_deref(), k.take_dispatched().into_iter().map(|i| i.action_type).collect::<Vec<_>>()), (Some("goal:feast"), vec!["eat".to_string()]));
    }
}

/// A collective decides as an actor does (A5: "the same lifecycle, observation, decision, intent, and outcome
/// interfaces as an individual agent"): its uninterruptible goal holds against an emergency it is told of until the goal
/// is met; an interruptible one is dropped at once; one that failed holds it no longer, before or after a save.
#[test]
fn a_collective_uninterruptible_goal_holds_as_an_actor_does() {
    for guard_interruptible in [false, true] {
        let mut k = AnimusKernel::new(KernelConfig::new("interrupt:collective", 5));
        k.start().unwrap();
        content(&mut k, guard_interruptible, true);
        k.create_agent(AgentRecord::new("agent:m", "guard")).unwrap();
        let mut watch = CollectiveAgent::new("collective:watch");
        watch.members.insert("agent:m".into());
        watch.delegated_scopes.insert("*".into());
        watch.autonomous = true;
        watch.collective_goals = vec!["goal:guard".into(), "goal:flee".into()];
        k.register_collective(watch).unwrap();
        tell(&mut k, "collective:watch", "duty.on", true);
        tell(&mut k, "collective:watch", "post.open", true);
        k.step(1, 100).unwrap();
        assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:guard"));
        tell(&mut k, "collective:watch", "fire.near", true);
        k.step(2, 100).unwrap();
        let active = k.collectives["collective:watch"].active_goal.clone();
        if guard_interruptible {
            assert_eq!(active.as_deref(), Some("goal:flee"), "as before, the emergency at once");
            continue;
        }
        assert_eq!(active.as_deref(), Some("goal:guard"), "held");
        assert_eq!(held(&k, "collective:watch"), vec![("goal:guard".to_string(), "UNINTERRUPTIBLE".to_string())]);
        tell(&mut k, "collective:watch", "gate.guarded", true);
        k.step(3, 100).unwrap();
        assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:flee"), "met, it is released");
    }

    // A collective's goal that failed (no plan reaches the gate: the post is closed) holds it no longer, across a save.
    let watch_kernel = || {
        let mut k = AnimusKernel::new(KernelConfig::new("interrupt:collective-failed", 5));
        k.start().unwrap();
        content(&mut k, false, true);
        k
    };
    let mut k = watch_kernel();
    k.create_agent(AgentRecord::new("agent:m", "guard")).unwrap();
    let mut watch = CollectiveAgent::new("collective:watch");
    watch.members.insert("agent:m".into());
    watch.delegated_scopes.insert("*".into());
    watch.autonomous = true;
    watch.collective_goals = vec!["goal:guard".into(), "goal:flee".into()];
    k.register_collective(watch).unwrap();
    tell(&mut k, "collective:watch", "duty.on", true);
    k.step(1, 100).unwrap();
    assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:guard"));
    assert_eq!(k.filter_events(Some("collective:watch"), Some("plan.rejected")).iter().map(|e| e.reason_code.as_str()).collect::<Vec<_>>(), ["PROVEN_INFEASIBLE"]);
    assert_eq!(k.collectives["collective:watch"].failed_goal.as_deref(), Some("goal:guard"));
    let saved = k.export_snapshot();
    let mut k = watch_kernel();
    k.restore_snapshot(&saved).unwrap();
    assert_eq!(k.collectives["collective:watch"].failed_goal.as_deref(), Some("goal:guard"), "saved and restored");
    tell(&mut k, "collective:watch", "fire.near", true);
    k.step(2, 100).unwrap();
    assert_eq!(k.collectives["collective:watch"].active_goal.as_deref(), Some("goal:flee"), "a goal that failed holds nobody");
    assert_eq!(k.collectives["collective:watch"].failed_goal, None, "and the mark goes with it");
    assert!(held(&k, "collective:watch").is_empty());
}

/// An actor held by an uninterruptible goal is not drawn off it by a collective's assignment: one it may decline it
/// declines by default (`UNINTERRUPTIBLE`), and a compulsory one it is bound to accept waits, its step unsent, until the
/// goal is met (A5.2: "The kernel must not bypass a recipient's execution constraints"; spec 9.2: "An uninterruptible
/// operation must finish ... before the next conflicting action begins"). An interruptible actor takes the order, of a
/// higher priority class than its own goal, and does it at once, as before.
#[test]
fn an_assignment_does_not_draw_an_actor_off_its_held_goal() {
    for (guard_interruptible, compulsory) in [(false, false), (false, true), (true, false)] {
        let mut k = AnimusKernel::new(KernelConfig::new("interrupt:assignment", 5));
        k.start().unwrap();
        content(&mut k, guard_interruptible, true);
        k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
        tell(&mut k, "agent:g", "duty.on", true);
        tell(&mut k, "agent:g", "post.open", true);
        k.step(1, 100).unwrap();
        let post = k.take_dispatched();
        k.apply_outcome(ActionOutcome { intent_id: post[0].intent_id.clone(), outcome_id: "o:post".into(), status: IntentStatus::Committed, completion_tick: 1, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();

        // The crew wants the feast eaten and orders its one member to it, at priority class 9.
        let mut crew = CollectiveAgent::new("collective:crew");
        crew.members.insert("agent:g".into());
        crew.delegated_scopes.insert("*".into());
        crew.autonomous = true;
        crew.priority_class = 9;
        crew.compulsory = compulsory;
        crew.collective_goals = vec!["goal:feast".into()];
        k.register_collective(crew).unwrap();
        tell(&mut k, "collective:crew", "feast.ready", true);
        k.step(2, 100).unwrap();
        let sent: Vec<String> = k.take_dispatched().into_iter().map(|i| i.action_type).collect();
        let order = &k.assignments["assignment.0"];
        assert_eq!((order.recipient_id.as_str(), order.activity_def_id.as_str()), ("agent:g", "eat"));
        let declined = reasons(&k, "assignment.0", AssignmentStatus::Declined);
        if guard_interruptible {
            assert_eq!(order.status, AssignmentStatus::Active, "as before, the order is taken");
            assert_eq!(sent, ["eat"], "and done at once");
            continue;
        }
        assert_eq!(goal_of(&k, "agent:g").as_deref(), Some("goal:guard"));
        if !compulsory {
            assert_eq!(declined, ["UNINTERRUPTIBLE"], "declined because the goal holds");
            assert_eq!(sent, ["stand_watch"]);
            continue;
        }
        assert_eq!((order.status, reasons(&k, "assignment.0", AssignmentStatus::Accepted)), (AssignmentStatus::Active, vec!["COMPULSORY".to_string()]));
        assert_eq!(sent, ["stand_watch"], "the held goal's step, not the order's");
        let watch = k.intents.values().find(|i| i.action_type == "stand_watch").unwrap().intent_id.clone();
        k.apply_outcome(ActionOutcome { intent_id: watch, outcome_id: "o:watch".into(), status: IntentStatus::Committed, completion_tick: 2, effects: Value::Null, event_refs: vec![], reason_code: "OK".into() }).unwrap();
        tell(&mut k, "agent:g", "gate.guarded", true);
        k.step(3, 100).unwrap();
        assert_eq!(k.take_dispatched().into_iter().map(|i| i.action_type).collect::<Vec<_>>(), ["eat"], "met, the order's step goes out");
    }
}

fn reasons(k: &AnimusKernel, assignment_id: &str, status: AssignmentStatus) -> Vec<String> {
    k.filter_events(None, Some(&assignment_event(status))).iter().filter(|e| e.correlation_id == assignment_id).map(|e| e.reason_code.clone()).collect()
}

// ------------------------------------------------------------------------------------------------------ actions

/// The guard's duty is an activity of three units in the conflict scope `post`, serving the guard's goal. Returns once
/// the post is taken (one unit) and the watch is under way: its executor has it.
unsafe fn watching(inst: *mut AlInstance) -> String {
    on_duty(inst);
    let mut watch = ActivityInstance::new("activity.watch", "watch", "agent:g", 3, 0);
    watch.goal_refs = vec!["goal:guard".into()];
    watch.conflict_scope = "post".into();
    kernel(inst).start_activity(watch).unwrap();
    assert_eq!(al_step(inst, 1, 100), AL_OK);
    let post = intents(&polled(inst));
    assert_eq!(post.iter().map(|(_, a)| a.as_str()).collect::<Vec<_>>(), ["take_post"]);
    assert_eq!(committed(inst, &post[0].0, "o:post"), AL_OK);
    assert_eq!(al_step(inst, 2, 100), AL_OK);
    let watch = intents(&polled(inst));
    assert_eq!(watch.iter().map(|(_, a)| a.as_str()).collect::<Vec<_>>(), ["stand_watch"]);
    assert_eq!(kernel(inst).intents[&watch[0].0].status, IntentStatus::Running, "the executor has it");
    watch[0].0.clone()
}

fn activity(k: &AnimusKernel) -> (ActivityStatus, i64, Vec<String>) {
    let a = &k.activities["activity.watch"];
    (a.status, a.confirmed_units, a.active_intent_ids.clone())
}

/// "An uninterruptible action in progress is not interrupted by urgency and runs to its outcome" (spec 9.2; A4.5 step
/// 1). Urgent work arrives through `al_receive` (`interrupt`, naming the actor and the conflict scope) while the watch is
/// under way. Interruptible, as before: its executor is handed a `cancel` at the next poll, and the activity is suspended
/// when the executor answers. Uninterruptible: no `cancel` is ever handed out, the activity waits suspending, nothing
/// else is sent, the watch's outcome counts as progress, and the activity is suspended when it comes; a second delivery
/// of that outcome changes nothing; resumed, the activity's next step is not the watch again.
#[test]
fn an_uninterruptible_action_under_way_is_not_stopped_by_urgent_work_and_runs_to_its_outcome() {
    unsafe {
        // Interruptible: as before.
        let inst = guard_instance("interrupt:action", false, true);
        let watch = watching(inst);
        assert_eq!(send(inst, r#"{"type":"interrupt","agent_id":"agent:g","conflict_scope":"post","cause":"FIRE"}"#), AL_OK);
        assert_eq!(al_step(inst, 3, 100), AL_OK);
        assert_eq!(cancels(&polled(inst)), vec![(watch.clone(), "SUSPENDED".to_string())]);
        assert_eq!(activity(kernel(inst)).0, ActivityStatus::Suspending);
        let t = kernel(inst).tick();
        assert_eq!(send(inst, &format!(r#"{{"type":"outcome","intent_id":"{watch}","outcome_id":"o:stopped","status":"cancelled","completion_tick":{t},"reason_code":"STOPPED"}}"#)), AL_OK);
        assert_eq!(activity(kernel(inst)), (ActivityStatus::Suspended, 1, vec![]), "only the post counts");
        al_destroy(inst);

        // Uninterruptible.
        let inst = guard_instance("interrupt:action", false, false);
        let watch = watching(inst);
        assert_eq!(send(inst, r#"{"type":"interrupt","agent_id":"agent:g","conflict_scope":"post","cause":"FIRE"}"#), AL_OK);
        assert_eq!(activity(kernel(inst)), (ActivityStatus::Suspending, 1, vec![watch.clone()]), "it waits for the watch");
        let deferred: Vec<(String, String)> = kernel(inst).filter_events(Some("agent:g"), Some("interruption.deferred")).iter().map(|e| (e.correlation_id.clone(), e.reason_code.clone())).collect();
        assert_eq!(deferred, vec![(watch.clone(), "UNINTERRUPTIBLE".to_string())]);
        for t in 3..5 {
            assert_eq!(al_step(inst, t, 100), AL_OK);
            assert!(polled(inst).is_empty(), "tick {t}: no cancel, and nothing else sent");
            assert_eq!(kernel(inst).intents[&watch].status, IntentStatus::Running);
        }
        assert!(kernel(inst).take_cancellations().is_empty());
        assert_eq!(committed(inst, &watch, "o:watch"), AL_OK);
        assert_eq!(activity(kernel(inst)), (ActivityStatus::Suspended, 2, vec![]), "its outcome counts, then the activity is suspended");
        let hash = kernel(inst).state_hash();
        assert_eq!(committed(inst, &watch, "o:watch"), AL_OK);
        assert_eq!(kernel(inst).state_hash(), hash, "a second delivery changes nothing");
        let done: Vec<String> = kernel(inst).intents.values().filter(|i| i.status == IntentStatus::Committed).map(|i| i.action_type.clone()).collect();
        assert_eq!(done, ["take_post", "stand_watch"], "each once");
        al_destroy(inst);
    }
}

/// The interruption is refused, nothing changed, when the activity itself is uninterruptible (as before); and an
/// uninterruptible action that no executor has taken yet has not begun: it is withdrawn as an interruptible one is,
/// its reservation released. An `interrupt` that names no actor is malformed.
#[test]
fn an_uninterruptible_action_not_yet_taken_is_withdrawn_and_a_malformed_interrupt_is_refused() {
    let mut k = AnimusKernel::new(KernelConfig::new("interrupt:untaken", 5));
    k.start().unwrap();
    content(&mut k, false, false);
    k.create_agent(AgentRecord::new("agent:g", "guard")).unwrap();
    tell(&mut k, "agent:g", "duty.on", true);
    tell(&mut k, "agent:g", "post.open", true);
    tell(&mut k, "agent:g", "post.taken", true);
    let mut watch = ActivityInstance::new("activity.watch", "watch", "agent:g", 2, 0);
    watch.goal_refs = vec!["goal:guard".into()];
    watch.conflict_scope = "post".into();
    k.start_activity(watch).unwrap();
    k.step(1, 100).unwrap();
    let untaken: Vec<_> = k.intents.values().filter(|i| i.status == IntentStatus::Dispatched).cloned().collect();
    assert_eq!(untaken.iter().map(|i| i.action_type.as_str()).collect::<Vec<_>>(), ["stand_watch"]);
    k.interrupt_for_urgent("agent:g", "post", "FIRE").unwrap();
    assert_eq!(k.intents[&untaken[0].intent_id].status, IntentStatus::Cancelled, "not begun, it is withdrawn");
    assert_eq!(activity(&k).0, ActivityStatus::Suspended);

    unsafe {
        let inst = guard_instance("interrupt:malformed", false, false);
        on_duty(inst);
        assert_eq!(send(inst, r#"{"type":"interrupt","conflict_scope":"post","cause":"FIRE"}"#), AL_INVALID_ARGUMENT);
        let mut fixed = ActivityInstance::new("activity.fixed", "watch", "agent:g", 2, 0);
        fixed.conflict_scope = "post".into();
        fixed.interruptible = false;
        kernel(inst).start_activity(fixed).unwrap();
        let hash = kernel(inst).state_hash();
        assert_eq!(send(inst, r#"{"type":"interrupt","agent_id":"agent:g","conflict_scope":"post","cause":"FIRE"}"#), AL_INVALID_STATE);
        assert_eq!(kernel(inst).state_hash(), hash, "a refused interruption changes nothing");
        al_destroy(inst);
    }
}

// --------------------------------------------------------------------------------------------- save and restore

/// Both rules hold across a save and a restore, and nothing is sent or counted twice. Saved with the guard held and its
/// watch under way, and the watch suspending for urgent work: the restored instance hands out no cancel and no second
/// watch, the watch's outcome counts once, the guard stays on its goal until the gate is guarded, and the restored
/// instance ends where the one that was never saved ends, hash for hash. A goal that failed before the save holds
/// nobody after it.
#[test]
fn a_held_goal_and_an_action_running_to_its_outcome_survive_a_save_and_a_restore() {
    unsafe {
        let run = |inst: *mut AlInstance, watch: &str| -> (Vec<Vec<String>>, Option<String>, (ActivityStatus, i64, Vec<String>), String) {
            let mut sent = Vec::new();
            assert_eq!(al_step(inst, 4, 100), AL_OK);
            let out = polled(inst);
            assert!(cancels(&out).is_empty(), "no cancel after the restore either");
            sent.push(intents(&out).into_iter().map(|(_, a)| a).collect());
            assert_eq!(goal_of(kernel(inst), "agent:g").as_deref(), Some("goal:guard"));
            assert_eq!(committed(inst, watch, "o:watch"), AL_OK);
            assert_eq!(committed(inst, watch, "o:watch"), AL_OK);
            assert_eq!(send(inst, &observation("agent:g", "gate.guarded", true, 4)), AL_OK);
            let progress = activity(kernel(inst));
            kernel(inst).resume_activity("activity.watch").ok();
            assert_eq!(al_step(inst, 5, 100), AL_OK);
            sent.push(intents(&polled(inst)).into_iter().map(|(_, a)| a).collect());
            // The canonical state: a restore lifts the activity counter past the activities it holds, which an
            // activity a host started by its own id leaves behind in the saved kernel (a loose end of the snapshot, not
            // of this rule); everything an actor decides by is compared.
            (sent, goal_of(kernel(inst), "agent:g"), progress, json::encode(&kernel(inst).canonical_state()))
        };

        let inst = guard_instance("interrupt:restore", false, false);
        let watch = watching(inst);
        assert_eq!(send(inst, &observation("agent:g", "fire.near", true, 2)), AL_OK);
        assert_eq!(send(inst, r#"{"type":"interrupt","agent_id":"agent:g","conflict_scope":"post","cause":"FIRE"}"#), AL_OK);
        assert_eq!(al_step(inst, 3, 100), AL_OK);
        assert!(polled(inst).is_empty());
        let saved = snapshot(inst);
        let uninterrupted = run(inst, &watch);
        al_destroy(inst);

        let restored = guard_instance("interrupt:restore", false, false);
        restore(restored, &saved);
        assert_eq!(kernel(restored).intents[&watch].status, IntentStatus::Running);
        assert_eq!(activity(kernel(restored)), (ActivityStatus::Suspending, 1, vec![watch.clone()]));
        let after = run(restored, &watch);
        assert_eq!(after.0, vec![Vec::<String>::new(), vec!["run_away".to_string()]], "nothing until the watch is done; then the fire");
        assert_eq!(after.1.as_deref(), Some("goal:flee"));
        assert_eq!(after.2, (ActivityStatus::Suspended, 2, vec![]), "the watch counted once");
        assert_eq!(after, uninterrupted, "the restored instance goes on as the saved one did");
        let done: Vec<String> = kernel(restored).intents.values().filter(|i| i.status == IntentStatus::Committed).map(|i| i.action_type.clone()).collect();
        assert_eq!(done, ["take_post", "stand_watch"]);
        al_destroy(restored);

        // A goal that failed before the save.
        let inst = guard_instance("interrupt:failed", false, true);
        assert_eq!(send(inst, r#"{"type":"agent.create","agent_id":"agent:g","archetype":"guard"}"#), AL_OK);
        assert_eq!(send(inst, &observation("agent:g", "duty.on", true, 0)), AL_OK);
        assert_eq!(al_step(inst, 1, 100), AL_OK);
        assert_eq!(goal_of(kernel(inst), "agent:g").as_deref(), Some("goal:guard"));
        let saved = snapshot(inst);
        al_destroy(inst);
        let restored = guard_instance("interrupt:failed", false, true);
        restore(restored, &saved);
        assert_eq!(send(restored, &observation("agent:g", "feast.ready", true, 1)), AL_OK);
        assert_eq!(al_step(restored, 2, 100), AL_OK);
        assert_eq!(goal_of(kernel(restored), "agent:g").as_deref(), Some("goal:feast"), "the failure was saved");
        assert_eq!(intents(&polled(restored)).into_iter().map(|(_, a)| a).collect::<Vec<_>>(), ["eat"]);
        // The journal is restored with the kernel (snapshot schema 3): the goal's failure before the save is in it; after
        // the restore nothing is rejected again.
        assert_eq!(kernel(restored).filter_events(Some("agent:g"), Some("plan.rejected")).iter().filter(|e| e.tick > 1).count(), 0, "not planned again first");
        al_destroy(restored);
    }
}
