//! Calibration (A10): the outcomes an action has when the simulation resolves it, against the outcomes it has
//! when a host carries it out.

use animus::calibration::{CalibrationCheck, OutcomeSummary};
use nexus::{json, Value};

fn record(action: &str, ok: bool, code: &str, duration: i64, measures: &[(&'static str, i64)]) -> Value {
    Value::map([
        ("action", action.into()),
        ("ok", ok.into()),
        ("code", code.into()),
        ("duration", duration.into()),
        ("measures", Value::map(measures.iter().map(|(k, v)| (*k, Value::from(*v))).collect::<Vec<_>>())),
    ])
}

fn finding<'a>(report: &'a Value, what: &str) -> &'a Value {
    report.get("findings").and_then(Value::as_list).unwrap().iter().find(|f| f.get("what").and_then(Value::as_str) == Some(what)).unwrap_or_else(|| panic!("no finding {what}"))
}

#[test]
fn records_of_one_action_are_summarised_as_rates_and_means() {
    let records = vec![
        record("action:raid", true, "OK", 2, &[("goods", 10), ("harm", 1)]),
        record("action:raid", true, "OK", 4, &[("goods", 10)]),
        record("action:raid", false, "REPELLED", 3, &[("goods", 0), ("harm", 4)]),
        record("action:raid", false, "", 3, &[]),
        record("action:trade", true, "OK", 1, &[("goods", 99)]),
    ];
    let s = OutcomeSummary::of("action:raid", &records);
    assert_eq!((s.samples, s.success_permille, s.mean_duration_milli), (4, 500, 3000));
    assert_eq!(s.codes, [("OK".to_string(), 500), ("REPELLED".to_string(), 250), ("FAILED".to_string(), 250)].into_iter().collect());
    // A measure's mean is over the records that carry it.
    assert_eq!((s.measures["goods"], s.measures["harm"]), (6666, 2500));
    assert_eq!(OutcomeSummary::of("action:none", &records).samples, 0);
}

#[test]
fn a_check_passes_within_its_tolerances_and_says_what_is_outside_them() {
    let check = CalibrationCheck::from_value(
        &json::parse(r#"{"id":"calibration:raid","action":"action:raid","min_samples":4,"max_success_delta":100,"max_duration_delta":1,
                        "max_code_delta":150,"measures":{"harm":1},"exact":["goods"]}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(CalibrationCheck::from_value(&check.to_value()).unwrap(), check);
    let abstract_side: Vec<Value> = (0..10).map(|i| record("action:raid", i < 6, if i < 6 { "OK" } else { "REPELLED" }, 2, &[("goods", 10), ("harm", 2)])).collect();
    let close: Vec<Value> = (0..10).map(|i| record("action:raid", i < 7, if i < 7 { "OK" } else { "REPELLED" }, 3, &[("goods", 10), ("harm", 3)])).collect();
    let a = OutcomeSummary::of("action:raid", &abstract_side);

    let r = check.compare(&a, &OutcomeSummary::of("action:raid", &close));
    assert_eq!(r.get("passed"), Some(&Value::Bool(true)), "{}", json::encode(&r));
    assert_eq!(finding(&r, "success_permille").get("delta"), Some(&Value::Int(100)));
    assert_eq!(finding(&r, "mean_duration_milli").get("delta"), Some(&Value::Int(1000)));
    assert_eq!(finding(&r, "code:REPELLED").get("delta"), Some(&Value::Int(100)));

    // In play the raid succeeds far more often, a new way of failing appears, and goods are not conserved.
    let far: Vec<Value> = (0..10).map(|i| record("action:raid", i < 9, if i < 9 { "OK" } else { "AMBUSHED" }, 2, &[("goods", 12), ("harm", 2)])).collect();
    let r = check.compare(&a, &OutcomeSummary::of("action:raid", &far));
    assert_eq!(r.get("passed"), Some(&Value::Bool(false)));
    let reason = r.get("reason").and_then(Value::as_str).unwrap();
    for what in ["success_permille", "measure:goods", "code:OK", "code:REPELLED"] {
        assert!(reason.contains(what), "{reason}");
        assert_eq!(finding(&r, what).get("passed"), Some(&Value::Bool(false)));
    }
    assert!(!reason.contains("code:AMBUSHED"), "100 permille of a new code is inside 150: {reason}");
    assert_eq!(finding(&r, "mean_duration_milli").get("passed"), Some(&Value::Bool(true)));

    // Too few outcomes on one side is a failure to measure, never a pass.
    let few = OutcomeSummary::of("action:raid", &abstract_side[..3]);
    let r = check.compare(&a, &few);
    assert_eq!(r.get("passed"), Some(&Value::Bool(false)));
    assert!(r.get("reason").and_then(Value::as_str).unwrap().starts_with("too few outcomes"));
}
