//! Checked arithmetic rejecting overflow across ANIMUS exact accounting and scoring paths
//! (ANIMUS SPECIFICATION.md §3: "Use fixed-point arithmetic for quantities that require exact
//! accounting. Use checked arithmetic. Reject overflow."; tw 405).

use animus::agency::{ActivityInstance, AdaptationEngine, AdaptationRule};
use animus::beliefs::BeliefStore;
use animus::calibration::{CalibrationCheck, OutcomeSummary};
use animus::motivation::{GoalDef, NeedRule, UtilityInput, UtilityTerm};
use animus::reference::{GoapAction, GoapSearch, GoapState, UtilityCandidate, UtilityEvaluator};
use animus::types::AgentRecord;
use animus::world_provider::{command, ReferenceGraphWorld, WorldProvider};
use nexus::{ErrorCode, Status, Value};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn checked_arithmetic_rejects_overflow_across_world_activity_calibration_adaptation_and_motivation() {
    // 1. ReferenceGraphWorld stock production rejects i64 overflow (and non-positive amount) without mutating stock.
    let mut world = ReferenceGraphWorld::new("world");
    world.set_stock("market", "grain", i64::MAX - 5);
    let r = world
        .submit(
            "cmd:overflow",
            command::PRODUCE_STOCK,
            &Value::map([("location", "market".into()), ("resource", "grain".into()), ("amount", 10.into())]),
        )
        .unwrap();
    assert_eq!(r.status, Status::Rejected, "overflowing stock production must be rejected");
    assert_eq!(r.code, Some(ErrorCode::InvalidSchema));
    assert_eq!(world.available_stock("market", "grain"), i64::MAX - 5, "overflow must leave stock unchanged");

    // 2. ActivityInstance::record_confirmed_progress rejects i64 overflow instead of silently saturating.
    let mut act = ActivityInstance::new("activity.1", "work:shift", "agent:1", i64::MAX, 0);
    act.record_confirmed_progress(i64::MAX - 3).unwrap();
    let err = act.record_confirmed_progress(10).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema);
    assert_eq!(act.confirmed_units, i64::MAX - 3, "overflow must leave confirmed_units unchanged");

    // 3. OutcomeSummary::try_of and CalibrationCheck::try_compare reject i64 overflow.
    let huge_records = vec![
        Value::map([("action", "work".into()), ("ok", true.into()), ("duration", i64::MAX.into()), ("measures", Value::map([("grain", i64::MAX.into())]))]),
        Value::map([("action", "work".into()), ("ok", true.into()), ("duration", 10.into()), ("measures", Value::map([("grain", 10.into())]))]),
    ];
    assert_eq!(OutcomeSummary::try_of("work", &huge_records).unwrap_err().code, ErrorCode::InvalidSchema);

    let check = CalibrationCheck {
        id: "cal:1".into(),
        action: "work".into(),
        min_samples: 1,
        max_success_delta: 100,
        max_duration_delta: i64::MAX,
        max_code_delta: None,
        measures: BTreeMap::new(),
        exact: BTreeSet::new(),
    };
    let ok_rec = vec![Value::map([("action", "work".into()), ("ok", true.into()), ("duration", 1.into())])];
    let s = OutcomeSummary::try_of("work", &ok_rec).unwrap();
    assert_eq!(check.try_compare(&s, &s).unwrap_err().code, ErrorCode::InvalidSchema);

    // 4. AdaptationEngine::adapt rejects arithmetic overflow without consuming its idempotency key.
    let mut adapt = AdaptationEngine::default();
    adapt.register_rule(AdaptationRule {
        rule_id: "r:trust".into(),
        target_field: "trust".into(),
        min_value: i64::MIN / 2,
        max_value: i64::MAX / 2,
        learning_rate: 500,
    });
    let err = adapt.adapt("r:trust", "agent:1", "ev:1", i64::MAX, true).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema);
    assert!(!adapt.applied_keys.contains("r:trust:agent:1:ev:1"), "rejected overflow must not burn idempotency key");

    // 5. NeedRule::try_apply and try_next_threshold_tick reject overflow.
    let mut agent = AgentRecord::new("agent:1", "worker");
    let rule = NeedRule { need: "hunger".into(), rate_per_tick: i64::MAX / 2, threshold: 400 };
    assert_eq!(rule.try_apply(&mut agent, 10).unwrap_err().code, ErrorCode::InvalidSchema);
    assert!(!agent.needs.contains_key("hunger"));
    let far_rule = NeedRule { need: "hunger".into(), rate_per_tick: 1, threshold: i64::MAX };
    assert_eq!(far_rule.try_next_threshold_tick(-10, 0).unwrap_err().code, ErrorCode::InvalidSchema);

    // 6. GoalDef::try_breakdown rejects overflow.
    let goal = GoalDef {
        id: "g:huge".into(),
        priority_class: 1,
        urgency: i64::MAX,
        preference: 10,
        obligation: 0,
        expected_benefit: 0,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::new(),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: GoapState::new(),
        terms: vec![UtilityTerm { input: UtilityInput::Need("hunger".into()), weight: i64::MAX }],
    };
    agent.needs.insert("hunger".into(), 10);
    assert_eq!(goal.try_breakdown(&agent, &BeliefStore::default()).unwrap_err().code, ErrorCode::InvalidSchema);

    // 7. UtilityEvaluator::try_evaluate and GoapSearch::try_step reject overflow.
    let mut eval = UtilityEvaluator::default();
    eval.weights.insert("x".into(), i64::MAX);
    let cand = UtilityCandidate {
        id: "c:1".into(),
        eligible: true,
        factors: BTreeMap::from([("x".into(), 2)]),
        payload: Value::Null,
    };
    assert_eq!(eval.try_evaluate(&[cand], 10).unwrap_err().code, ErrorCode::InvalidSchema);

    let mut search = GoapSearch::new(
        GoapState::from([("a".into(), 0.into())]),
        GoapState::from([("a".into(), 2.into())]),
        vec![
            GoapAction { id: "s1".into(), cost: i64::MAX - 1, preconditions: GoapState::from([("a".into(), 0.into())]), effects: GoapState::from([("a".into(), 1.into())]) },
            GoapAction { id: "s2".into(), cost: 10, preconditions: GoapState::from([("a".into(), 1.into())]), effects: GoapState::from([("a".into(), 2.into())]) },
        ],
    )
    .unwrap();
    assert_eq!(search.try_step(10).unwrap_err().code, ErrorCode::InvalidSchema);
}
