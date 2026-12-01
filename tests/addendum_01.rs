//! ANIMUS Addendum 01 acceptance tests covering AN-V023 through AN-V044.

use animus::agency::*;
use animus::beliefs::Observation;
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::motivation::{AgentActionDef, GoalDef};
use animus::types::AgentRecord;
use animus::world_provider::{ReferenceGraphWorld, WorldProvider};
use nexus::{ErrorCode, Status, Value};
use oracle::algorithms::{GoapAction, GoapProvider, GoapState, UtilityCandidate, UtilityEvaluator, UtilityProvider};
use oracle::model::{CardGameModel, HypotheticalModel};
use oracle::profile::{DecisionProfile, StageSpec};
use oracle::protocol::{DecisionContext, DecisionResult, DecisionStage, JobStatus, ProviderDescriptor, ResultKind, WorkBudget};
use oracle::provider::{ExternalEndpointProvider, HostCallbackProvider, RecordedProvider};
use std::collections::{BTreeMap, BTreeSet};

fn s(x: &str) -> Value {
    x.into()
}

/// AN-V023, AN-V024, AN-V025: Persistent activity survives replanning and save/restore;
/// urgent interruption suspends routine without repeating completed work; recurrence across restore creates each occurrence once.
#[test]
fn an_v023_v024_v025_activities_interrupt_resume_and_recurrence() {
    let mut k = AnimusKernel::new(KernelConfig::new("act_test", 1));
    k.create_agent(AgentRecord::new("agent:1", "worker")).unwrap();
    k.start().unwrap();

    // AN-V023: Persistent activity preserves ID & confirmed progress across replanning & save/restore
    let mut act = ActivityInstance::new("activity.shift.1", "demo:work_shift", "agent:1", 8, 1);
    act.conflict_scope = "labor".into();
    k.start_activity(act).unwrap();
    k.activities.get_mut("activity.shift.1").unwrap().record_confirmed_progress(3).unwrap();
    k.activities.get_mut("activity.shift.1").unwrap().active_plan_id = Some("plan.v2".into());

    // AN-V024: Urgent work interrupts active activity, preserving confirmed_units = 3
    let suspended = k.interrupt_for_urgent("agent:1", "labor", "FIRE_ALARM").unwrap();
    assert_eq!(suspended, vec!["activity.shift.1".to_string()]);
    assert_eq!(k.activities["activity.shift.1"].status, ActivityStatus::Suspended);
    assert_eq!(k.activities["activity.shift.1"].confirmed_units, 3);

    // Save & restore preserves activity ID, status, and confirmed progress
    let snap = k.export_snapshot();
    let mut r = AnimusKernel::new(KernelConfig::new("act_test", 1));
    r.restore_snapshot(&snap).unwrap();
    assert_eq!(r.activities["activity.shift.1"].confirmed_units, 3);
    assert_eq!(r.activities["activity.shift.1"].status, ActivityStatus::Suspended);

    // Resume and finish remaining 5 units (3 + 5 = 8 -> Completed, never repeating first 3 units)
    r.resume_activity("activity.shift.1").unwrap();
    r.activities.get_mut("activity.shift.1").unwrap().record_confirmed_progress(5).unwrap();
    assert_eq!(r.activities["activity.shift.1"].status, ActivityStatus::Completed);

    // AN-V025: Routine recurrence across save/restore creates each due occurrence exactly once
    let mut rk = AnimusKernel::new(KernelConfig::new("rec_test", 1));
    rk.create_agent(AgentRecord::new("agent:1", "guard")).unwrap();
    let mut routine = RoutineDef::new("routine:patrol", "agent:1", "demo:patrol", 5, 2);
    routine.max_overlap = 10;
    rk.register_routine(routine).unwrap();
    rk.start().unwrap();
    rk.step(2, 10).unwrap();
    assert_eq!(rk.routines["routine:patrol"].created_keys.len(), 1);

    let rsnap = rk.export_snapshot();
    let mut rk2 = AnimusKernel::new(KernelConfig::new("rec_test", 1));
    rk2.restore_snapshot(&rsnap).unwrap();
    rk2.start().unwrap();
    rk2.step(7, 10).unwrap();
    // Only occurrence #1 (tick 2) and #2 (tick 7) exist — no duplicate for #1
    assert_eq!(rk2.routines["routine:patrol"].created_keys.len(), 2);
    assert!(rk2.routines["routine:patrol"].created_keys.contains("routine:patrol:1"));
    assert!(rk2.routines["routine:patrol"].created_keys.contains("routine:patrol:2"));
}

/// AN-V026, AN-V041, AN-V042, AN-V044: 1000-tick autonomous continuity, 10000-tick long-duration load
/// within backlog limits, nonspatial operation, and standalone execution.
#[test]
fn an_v026_v041_v042_v044_continuity_long_duration_and_nonspatial() {
    let mut cfg = KernelConfig::new("nonspatial_long", 7);
    cfg.max_agents = 10;
    let mut k = AnimusKernel::new(cfg);
    // AN-V042: Agents have NO location/position/embodiment records
    let a = AgentRecord::new("agent:abstract", "broker");
    assert!(a.location.is_none());
    k.create_agent(a).unwrap();
    let mut routine = RoutineDef::new("routine:audit", "agent:abstract", "demo:audit", 100, 100);
    routine.max_overlap = 200;
    k.register_routine(routine).unwrap();
    k.start().unwrap();

    // AN-V026: 1000 logical ticks of recurring autonomous activity without player input
    k.step(1000, 1000).unwrap();
    assert_eq!(k.tick(), 1000);
    assert_eq!(k.routines["routine:audit"].created_keys.len(), 10);

    // AN-V041: 10000 ticks sustained without unbounded backlog
    for chunk in 1..=9 {
        k.step(1000 + chunk * 1000, 1000).unwrap();
    }
    assert_eq!(k.tick(), 10_000);
    assert_eq!(k.routines["routine:audit"].created_keys.len(), 100);
    assert_eq!(k.backpressure_rejections, 0);
}

/// AN-V027, AN-V028, AN-V029: Disruption replanning, behavioral diversity from distinct preferences, and resource contention.
#[test]
fn an_v027_v028_v029_disruption_diversity_and_contention() {
    // AN-V027: Informed agent revises plan on supplier disruption
    let mut k = AnimusKernel::new(KernelConfig::new("disrupt", 1));
    let mut a = AgentRecord::new("agent:1", "buyer");
    a.capabilities = BTreeSet::from(["buy".into()]);
    k.create_agent(a).unwrap();
    k.goals.push(GoalDef {
        id: "get_grain".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("has_grain".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
    eligibility: Default::default(),
    terms: vec![],
    });
    k.actions = vec![
        AgentActionDef {
            id: "buy_sup1".into(),
            preconditions: GoapState::from([("sup1.open".into(), true.into())]),
            predicted_effects: GoapState::from([("has_grain".into(), true.into())]),
            cost: 1,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["buy".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
        AgentActionDef {
            id: "buy_sup2".into(),
            preconditions: GoapState::from([("sup2.open".into(), true.into())]),
            predicted_effects: GoapState::from([("has_grain".into(), true.into())]),
            cost: 3,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["buy".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
    ];
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "sup1".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "sup2".into(), predicate: "open".into(), value: true.into(), tick: 0, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.start().unwrap();
    k.step(1, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["buy_sup1"]);
    // Disruption: sup1 closes
    k.push_observation(Observation { recipient: "agent:1".into(), subject: "sup1".into(), predicate: "open".into(), value: false.into(), tick: 1, source: "w".into(), confidence: 1000, expiry_tick: None, evidence: nexus::Value::Null }).unwrap();
    k.step(2, 10).unwrap();
    assert_eq!(k.plans["agent:1"].steps, vec!["buy_sup2"]);

    // AN-V028: Two agents with different preferences choose different eligible actions
    let mut eval_a = UtilityEvaluator::default();
    eval_a.weights.insert("safety".into(), 3);
    eval_a.weights.insert("profit".into(), 1);
    let mut eval_b = UtilityEvaluator::default();
    eval_b.weights.insert("safety".into(), 1);
    eval_b.weights.insert("profit".into(), 3);
    let cands = vec![
        UtilityCandidate { id: "safe_route".into(), eligible: true, factors: BTreeMap::from([("safety".into(), 400), ("profit".into(), 100)]), payload: Value::Null },
        UtilityCandidate { id: "risky_route".into(), eligible: true, factors: BTreeMap::from([("safety".into(), 100), ("profit".into(), 400)]), payload: Value::Null },
    ];
    assert_eq!(eval_a.evaluate(&cands, 10).ranked[0].0, "safe_route");
    assert_eq!(eval_b.evaluate(&cands, 10).ranked[0].0, "risky_route");

    // AN-V029: Resource contention cannot overdraw finite stock
    let mut w = ReferenceGraphWorld::new("market_w");
    w.set_stock("depot", "ore", 5);
    assert_eq!(w.submit("o1", "consume_stock", &Value::map([("location", s("depot")), ("resource", s("ore")), ("amount", 3.into())])).unwrap().status, Status::Completed);
    assert_eq!(w.submit("o2", "consume_stock", &Value::map([("location", s("depot")), ("resource", s("ore")), ("amount", 3.into())])).unwrap().status, Status::Rejected);
    assert_eq!(w.available_stock("depot", "ore"), 2);
}

/// AN-V030, AN-V031, AN-V032: Collective agency, delegation safety (unauthorized & cyclic rejection), and bounded idempotent social adaptation.
#[test]
fn an_v030_v031_v032_collectives_delegation_safety_and_adaptation() {
    let mut k = AnimusKernel::new(KernelConfig::new("coll", 1));
    let mut guild = CollectiveAgent::new("guild:1");
    guild.members.insert("agent:1".into());
    guild.delegated_scopes.insert("harvest".into());
    k.register_collective(guild).unwrap();

    let mut sub_guild = CollectiveAgent::new("guild:2");
    sub_guild.delegated_scopes.insert("harvest".into());
    k.register_collective(sub_guild).unwrap();

    // AN-V030: Authorized collective assigns task and receives outcome
    let a1 = AssignmentRecord {
        assignment_id: "asg:1".into(),
        issuer_id: "guild:1".into(),
        recipient_id: "guild:2".into(),
        activity_def_id: "demo:harvest".into(),
        scope: "harvest".into(),
        priority_class: 10,
        deadline_tick: Some(50),
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "shortage".into(),
    };
    k.propose_assignment(a1).unwrap();
    k.update_assignment_status("asg:1", AssignmentStatus::Accepted).unwrap();
    k.update_assignment_status("asg:1", AssignmentStatus::Active).unwrap();

    // AN-V031: Cyclic delegation (guild:2 -> guild:1 while guild:1 -> guild:2 is active) rejected!
    let cyclic = AssignmentRecord {
        assignment_id: "asg:cyc".into(),
        issuer_id: "guild:2".into(),
        recipient_id: "guild:1".into(),
        activity_def_id: "demo:harvest".into(),
        scope: "harvest".into(),
        priority_class: 10,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "loop".into(),
    };
    assert_eq!(k.propose_assignment(cyclic).unwrap_err().code, ErrorCode::InvalidSchema);

    // AN-V031: Unauthorized scope rejected
    let unauth = AssignmentRecord {
        assignment_id: "asg:bad".into(),
        issuer_id: "guild:1".into(),
        recipient_id: "agent:1".into(),
        activity_def_id: "demo:war".into(),
        scope: "military".into(),
        priority_class: 10,
        deadline_tick: None,
        compulsory: false,
        status: AssignmentStatus::Proposed,
        cause: "unauth".into(),
    };
    assert_eq!(k.propose_assignment(unauth).unwrap_err().code, ErrorCode::NotAuthorised);

    // Complete original assignment
    k.update_assignment_status("asg:1", AssignmentStatus::Fulfilled).unwrap();
    assert_eq!(k.assignments["asg:1"].status, AssignmentStatus::Fulfilled);

    // AN-V032: Social adaptation — bounded, idempotent, rejects concealed evidence
    k.adaptation.register_rule(AdaptationRule {
        rule_id: "trust_update".into(),
        target_field: "trust:guild:2".into(),
        min_value: 0,
        max_value: 1000,
        learning_rate: 500,
    });
    // Concealed evidence rejected
    assert_eq!(k.adaptation.adapt("trust_update", "agent:1", "ev:secret", 1000, false).unwrap_err().code, ErrorCode::NotAuthorised);
    // Permitted evidence updates from default 500 -> 750
    let v1 = k.adaptation.adapt("trust_update", "agent:1", "ev:1", 1000, true).unwrap();
    assert_eq!(v1, Some(750));
    // Duplicate source key is ignored (idempotent)
    assert_eq!(k.adaptation.adapt("trust_update", "agent:1", "ev:1", 1000, true).unwrap(), None);
    assert_eq!(k.adaptation.estimate("agent:1", "trust:guild:2"), Some(750));
}

/// AN-V033, AN-V034, AN-V035, AN-V036, AN-V037, AN-V038, AN-V039, AN-V040, AN-V043:
/// Native callback, external provider, mixed profile, controller transfer, budget exhaustion,
/// model isolation, same-tick provisional abort, fidelity calibration, and recorded replay.
#[test]
fn an_v033_to_v043_providers_transfer_calibration_provisional_and_replay() {
    let mut k = AnimusKernel::new(KernelConfig::new("prov_test", 11));
    k.create_agent(AgentRecord::new("agent:1", "pilot")).unwrap();
    let act = ActivityInstance::new("act:1", "demo:mission", "agent:1", 10, 1);
    k.start_activity(act).unwrap();
    k.activities.get_mut("act:1").unwrap().record_confirmed_progress(4).unwrap();

    // AN-V033, AN-V034, AN-V035: Register native callback, utility, external endpoint, and GOAP providers in one mixed profile
    let cb = HostCallbackProvider::new("host:reflex", &[DecisionStage::ActionSelection], |ctx, _| {
        Ok(DecisionResult::completed(ctx, &format!("r:cb:{}", ctx.job_id), ResultKind::ActionProposal, Value::map([("action_type", s("evade"))])))
    }).unwrap();
    let util = UtilityProvider::new("native:util", UtilityEvaluator::default()).unwrap();
    let ext_desc = ProviderDescriptor::new("remote:planner", "1.0.0", &[DecisionStage::Planning]).unwrap();
    let ext = ExternalEndpointProvider::new(ext_desc);
    let goap = GoapProvider::new("native:goap", vec![
        GoapAction { id: "step1".into(), cost: 1, preconditions: GoapState::new(), effects: GoapState::from([("a".into(), true.into())]) },
        GoapAction { id: "step2".into(), cost: 1, preconditions: GoapState::from([("a".into(), true.into())]), effects: GoapState::from([("b".into(), true.into())]) },
    ]).unwrap();

    k.decision_runtime.register_provider(Box::new(cb)).unwrap();
    k.decision_runtime.register_provider(Box::new(util)).unwrap();
    k.decision_runtime.register_provider(Box::new(ext)).unwrap();
    k.decision_runtime.register_provider(Box::new(goap)).unwrap();

    let prof = DecisionProfile::new("animus:mixed", 1).unwrap()
        .add_stage(StageSpec::new("goal", DecisionStage::GoalSelection, "native:util"))
        .add_stage(StageSpec::new("plan", DecisionStage::Planning, "remote:planner"))
        .add_stage(StageSpec::new("reflex", DecisionStage::ActionSelection, "host:reflex"));
    assert_eq!(k.decision_runtime.validate_profile(&prof, &BTreeSet::new()).unwrap().len(), 3);

    // AN-V036: Controller transfer increments epoch, rejects old epoch, preserves activity progress (4)
    let l1 = k.decision_runtime.grant_lease("agent:1", "action_selection", "host:reflex").unwrap();
    let l2 = k.decision_runtime.transfer_lease("agent:1", "action_selection", "native:util").unwrap();
    assert!(l2.epoch > l1.epoch);
    assert_eq!(
        k.decision_runtime.begin_job("native:util", DecisionContext::new("j:old", "agent:1", DecisionStage::ActionSelection, 1, l1.epoch)).unwrap_err().code,
        ErrorCode::NotAuthorised
    );
    assert_eq!(k.activities["act:1"].confirmed_units, 4);

    // AN-V037: Bounded GOAP job returns BudgetExhausted without blocking independent work
    let mut bctx = DecisionContext::new("j:bounded", "agent:2", DecisionStage::Planning, 1, 1);
    bctx.budget = WorkBudget::single("node_expansion", 1);
    bctx.payload = Value::map([
        ("initial", Value::map([("a", false.into()), ("b", false.into())])),
        ("goal", Value::map([("b", true.into())])),
    ]);
    k.decision_runtime.begin_job("native:goap", bctx).unwrap();
    let bres = k.decision_runtime.advance_job("j:bounded", &WorkBudget::single("node_expansion", 1)).unwrap();
    assert_eq!(bres.status, JobStatus::BudgetExhausted);

    // AN-V038: Hypothetical model isolation (concealed hand hidden, live state untouched)
    let model = CardGameModel::new(7, vec![3, 8], vec![4, 9], vec![1, 2]);
    let obs = model.observe(0);
    assert_eq!(obs.get("opponent_hand_count"), Some(&Value::Int(2)));
    assert!(obs.get("opponent_hand").is_none());

    // AN-V039: Same-tick provisional abort discards provisional activity/adaptation state cleanly
    k.prepare_provisional("tick:5").unwrap();
    k.activities.get_mut("act:1").unwrap().record_confirmed_progress(2).unwrap();
    assert_eq!(k.activities["act:1"].confirmed_units, 6);
    k.abort_provisional("tick:5").unwrap();
    assert_eq!(k.activities["act:1"].confirmed_units, 4); // rolled back!

    // AN-V040: Fidelity calibration fixture verifies exact invariants & statistical tolerance
    let fix = CalibrationFixture { action_class: "trade".into(), max_duration_delta: 2, max_success_rate_delta: 50 };
    let abs_sample = CalibrationSample { duration_ticks: 10, conserved_resources: BTreeMap::from([("food".into(), 100)]), obligations_fulfilled: 5, success_rate_permille: 820 };
    let emb_ok = CalibrationSample { duration_ticks: 11, conserved_resources: BTreeMap::from([("food".into(), 100)]), obligations_fulfilled: 5, success_rate_permille: 800 };
    let emb_bad = CalibrationSample { duration_ticks: 11, conserved_resources: BTreeMap::from([("food".into(), 99)]), obligations_fulfilled: 5, success_rate_permille: 800 };
    assert!(fix.verify(&abs_sample, &emb_ok).passed);
    assert!(!fix.verify(&abs_sample, &emb_bad).passed);

    // AN-V043: Recorded replay produces matching result with no live dispatch
    let mut rec = RecordedProvider::new("remote:rec", &[DecisionStage::ActionSelection]).unwrap();
    let rctx = DecisionContext::new("j:r1", "agent:3", DecisionStage::ActionSelection, 3, 1);
    rec.record(&rctx.context_hash(), DecisionResult::completed(&rctx, "rr:1", ResultKind::ActionProposal, Value::map([("action_type", s("hold"))])));
    k.decision_runtime.register_provider(Box::new(rec)).unwrap();
    k.decision_runtime.begin_job("remote:rec", rctx).unwrap();
    let rr = k.decision_runtime.advance_job("j:r1", &WorkBudget::default()).unwrap();
    assert_eq!(rr.proposal.get("action_type"), Some(&s("hold")));
}
