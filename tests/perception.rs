//! Sensor rules turn provider events into observations (spec 5.3 step 3, 8). Visibility always bounds them (V-005).

use animus::{PerceptionRecipients, PerceptionRule, PerceptionSource};
use nexus::Value;

fn s(x: &str) -> Value {
    x.into()
}

fn rule() -> PerceptionRule {
    PerceptionRule {
        id: "perception:witness".into(),
        event_type: "example:seen".into(),
        subject: PerceptionSource::Payload("who".into()),
        predicate: PerceptionSource::Literal(s("seen_at")),
        value: PerceptionSource::Payload("where.place".into()),
        confidence: 700,
        confidence_from: None,
        recipients: PerceptionRecipients::Payload("witnesses".into()),
        expires_after: Some(10),
        evidence_fields: vec!["who".into(), "witnesses".into()],
        repeat: Default::default(),
    }
}

#[test]
fn a_rule_reads_subject_value_and_recipients_from_the_event() {
    let payload = Value::map([
        ("who", s("person:a")),
        ("where", Value::map([("place", s("place:yard"))])),
        ("witnesses", Value::List(vec![s("agent:1"), s("agent:2"), s("agent:3")])),
    ]);
    let visible = vec!["agent:1".to_string(), "agent:3".to_string()];
    let obs = rule().observe("example:seen", "event-subject", &payload, &visible, 5, "provider:w");
    let who: Vec<&str> = obs.iter().map(|o| o.recipient.as_str()).collect();
    assert_eq!(who, vec!["agent:1", "agent:3"], "a named witness outside the event's visibility perceives nothing");
    assert_eq!(obs[0].subject, "person:a");
    assert_eq!(obs[0].predicate, "seen_at");
    assert_eq!(obs[0].value, s("place:yard"));
    assert_eq!(obs[0].confidence, 700);
    assert_eq!(obs[0].expiry_tick, Some(15));
    assert_eq!(obs[0].source, "provider:w");
    assert_eq!(obs[0].evidence.get("event_type"), Some(&s("example:seen")), "evidence names what was seen");
    assert_eq!(obs[0].evidence.get("rule"), Some(&s("perception:witness")));
    assert_eq!(obs[0].evidence.get("who"), Some(&s("person:a")));
}

#[test]
fn a_rule_ignores_other_event_types_and_missing_fields() {
    let visible = vec!["agent:1".to_string()];
    let payload = Value::map([("who", s("person:a")), ("witnesses", s("agent:1"))]);
    assert!(rule().observe("example:other", "x", &payload, &visible, 1, "w").is_empty());
    assert!(rule().observe("example:seen", "x", &payload, &visible, 1, "w").is_empty(), "no value field, no observation");
}

#[test]
fn the_reference_open_sensor_tells_every_visible_agent() {
    let visible = vec!["agent:1".to_string(), "agent:2".to_string()];
    let obs = PerceptionRule::reference_open().observe("route.changed", "route:a", &Value::map([("open", false.into())]), &visible, 3, "w");
    assert_eq!(obs.len(), 2);
    assert!(obs.iter().all(|o| o.subject == "route:a" && o.predicate == "open" && o.value == Value::Bool(false)));
    assert!(PerceptionRule::reference_open().observe("route.changed", "route:a", &Value::map([]), &visible, 3, "w").is_empty());
}

#[test]
fn predicate_and_confidence_can_come_from_the_event() {
    let mut r = rule();
    r.predicate = PerceptionSource::Payload("what".into());
    r.confidence_from = Some("sure".into());
    let payload = Value::map([("who", s("person:a")), ("what", s("hidden_at")), ("where", Value::map([("place", s("place:yard"))])), ("sure", 450.into()), ("witnesses", s("agent:1"))]);
    let obs = r.observe("example:seen", "x", &payload, &["agent:1".to_string()], 1, "w");
    assert_eq!((obs[0].predicate.as_str(), obs[0].confidence), ("hidden_at", 450));
}
