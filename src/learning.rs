//! Learning as content (addendum A8): a world event that moves an estimate an actor holds, instead of setting it.
//!
//! A rule is a sensor rule whose value is evidence. The estimate is the actor's own belief of `subject.predicate`, so
//! goals, targets and conditions read it as they read any belief, and there is no second store of it. What an event
//! may teach is bounded by its visibility, as for every sensor (V-005): evidence an actor may not see never arrives.
//!
//! `given` makes it associative (Hebbian): the lesson counts only while the actor believes those facts. A belief that
//! expires is then the window in which two things count as happening together.
use crate::agency::AdaptationRule;
use crate::beliefs::{FactKey, FactTypes, PerceptionRule, PerceptionSource};
use crate::content::{perception_from_value, perception_to_value, split_fact};
use nexus::{Cell, ErrorCode, Label, LabelSpace, NexusError, Result, Tick, Value};
use std::collections::BTreeMap;

/// How long the key of an applied lesson is kept when the rule does not say.
pub const DEFAULT_KEEP_EVIDENCE: Tick = 1000;
/// Stands for what the lesson is about, in a `given` fact: `{subject}.ringing`.
pub const LESSON_SUBJECT: &str = "{subject}";

/// What A8 asks a rule to declare: its inputs (`sensor`, `given`), its output field (the sensor's subject and
/// predicate) and the owner (each recipient), the formula (a fixed step toward the evidence), bounds, rate, and how
/// long evidence is remembered. The provenance is the event, the rule, and the step, kept with the belief.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearningRule {
    /// What is perceived. Its value is the evidence: a whole number, or true for `max` and false for `min`.
    pub sensor: PerceptionRule,
    /// Facts the actor must believe at that moment, `subject.predicate` or `{subject}.predicate`.
    pub given: BTreeMap<String, Value>,
    /// What the estimate moves toward when `given` does not hold. None: the event then teaches nothing.
    pub otherwise: Option<i64>,
    pub min: i64,
    pub max: i64,
    /// The estimate before the first lesson. The actor holds no belief of it until then.
    pub initial: i64,
    /// How far each lesson moves the estimate toward the evidence, per thousand of the distance.
    pub rate: i64,
    /// An event teaches each actor once; its key is kept this many ticks.
    pub keep_evidence_ticks: Tick,
}

impl LearningRule {
    /// The reference arithmetic with this rule's numbers.
    pub fn arithmetic(&self) -> AdaptationRule {
        AdaptationRule { rule_id: self.sensor.id.clone(), target_field: self.predicate().to_string(), min_value: self.min, max_value: self.max, learning_rate: self.rate }
    }

    /// The predicate of the estimate.
    pub fn predicate(&self) -> &str {
        match &self.sensor.predicate {
            PerceptionSource::Literal(v) => v.as_str().unwrap_or_default(),
            _ => "",
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = perception_to_value(&self.sensor).as_map().cloned().unwrap_or_default();
        for key in ["confidence", "confidence_from", "expires_after", "repeat"] {
            m.remove(key);
        }
        m.insert("given".into(), Value::Map(self.given.iter().map(|(k, v)| (k.as_str().into(), v.clone())).collect()));
        m.insert("otherwise".into(), self.otherwise.map_or(Value::Null, Value::from));
        for (key, n) in [("min", self.min), ("max", self.max), ("initial", self.initial), ("rate", self.rate), ("keep_evidence_ticks", self.keep_evidence_ticks)] {
            m.insert(key.into(), n.into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<LearningRule> {
        let bad = |m: String| NexusError::new(ErrorCode::InvalidSchema, m);
        let int = |key: &str, default: Option<i64>| match (v.get(key), default) {
            (Some(x), _) if x.as_int().is_some() => Ok(x.as_int().expect("checked")),
            (None | Some(Value::Null), Some(d)) => Ok(d),
            (None | Some(Value::Null), None) => Err(bad(format!("a learning rule needs {key}"))),
            _ => Err(bad(format!("{key} is a whole number"))),
        };
        let min = int("min", Some(0))?;
        // What belongs to a fact told outright is not read: a lesson is neither more nor less sure, nor forgotten by itself.
        let sensor = PerceptionRule { confidence: 1000, confidence_from: None, expires_after: None, repeat: Default::default(), ..perception_from_value(v)? };
        Ok(LearningRule {
            sensor,
            given: match v.get("given") {
                None | Some(Value::Null) => BTreeMap::new(),
                Some(Value::Map(m)) => m.iter().map(|(k, x)| (k.to_string(), x.clone())).collect(),
                Some(_) => return Err(bad("given is a map of subject.predicate to a value".into())),
            },
            otherwise: match v.get("otherwise") {
                None | Some(Value::Null) => None,
                Some(_) => Some(int("otherwise", None)?),
            },
            min,
            max: int("max", Some(1000))?,
            initial: int("initial", Some(min))?,
            rate: int("rate", None)?,
            keep_evidence_ticks: int("keep_evidence_ticks", Some(DEFAULT_KEEP_EVIDENCE))?,
        })
    }

    /// What is wrong with the rule, as (key, message). Each would make it refuse, or teach nothing.
    pub fn faults(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if self.sensor.event_type == "*" {
            out.push(("event_type", "a lesson comes from one type of event, not from every event".into()));
        }
        if self.predicate().is_empty() {
            out.push(("predicate", "a learning rule names its estimate: {\"value\": \"name\"}".into()));
        }
        if self.min >= self.max {
            out.push(("min", format!("min {} must be below max {}", self.min, self.max)));
        }
        for (key, n) in [("initial", Some(self.initial)), ("otherwise", self.otherwise)] {
            if n.is_some_and(|n| !(self.min..=self.max).contains(&n)) {
                out.push((key, format!("{key} must be from {} to {}", self.min, self.max)));
            }
        }
        if !(1..=1000).contains(&self.rate) {
            out.push(("rate", "rate must be from 1 to 1000, per thousand of the distance".into()));
        }
        if self.min < self.max && (1..=1000).contains(&self.rate) && self.max.saturating_sub(self.min).saturating_mul(self.rate) < 1000 {
            out.push(("rate", format!("no lesson moves the estimate: {} per thousand of the whole range {} to {} is less than 1", self.rate, self.min, self.max)));
        }
        if self.keep_evidence_ticks < 1 {
            out.push(("keep_evidence_ticks", "evidence is remembered for at least one tick".into()));
        }
        if self.otherwise.is_some() && self.given.is_empty() {
            out.push(("otherwise", "otherwise says what happens when given does not hold, and the rule has no given".into()));
        }
        if let PerceptionSource::Literal(v) = &self.sensor.value {
            if !matches!(v, Value::Int(_) | Value::Bool(_)) {
                out.push(("value", "the evidence is a whole number, true or false".into()));
            }
        }
        for fact in self.given.keys().filter(|f| split_fact(f).is_none()) {
            out.push(("given", format!("fact {fact:?} must look like subject.predicate")));
        }
        if let Some(f) = self.sensor.evidence_fields.iter().find(|f| matches!(f.as_str(), "rule" | "event" | "event_type" | "from" | "toward")) {
            out.push(("evidence_fields", format!("{f:?} is written by the rule itself")));
        }
        out
    }
}

#[derive(Clone, Debug)]
enum Given {
    Fixed(FactKey),
    /// `{subject}.predicate`: of whatever the lesson is about.
    OfSubject(Label),
}

/// A learning rule as the kernel runs it.
#[derive(Clone, Debug)]
pub(crate) struct Lesson {
    given: Vec<(Given, Cell)>,
    otherwise: Option<i64>,
    pub initial: i64,
    pub keep: Tick,
    pub arithmetic: AdaptationRule,
}

impl Lesson {
    pub fn compile(rule: &LearningRule, types: &FactTypes, space: &mut LabelSpace) -> Lesson {
        let given = rule.given.iter().filter_map(|(fact, value)| {
            let (subject, predicate) = split_fact(fact)?;
            let predicate = space.intern(predicate);
            let cell = types.cell(predicate, value, space);
            let of = if subject == LESSON_SUBJECT { Given::OfSubject(predicate) } else { Given::Fixed(FactKey::new(space.intern(subject), predicate)) };
            Some((of, cell))
        });
        Lesson { given: given.collect(), otherwise: rule.otherwise, initial: rule.initial, keep: rule.keep_evidence_ticks, arithmetic: rule.arithmetic() }
    }

    /// What the estimate moves toward, for evidence `seen` about `subject`; none when the event teaches nothing.
    /// `holds` answers whether the actor believes a fact with that value now.
    pub fn toward(&self, seen: &Cell, subject: Label, holds: impl Fn(FactKey, &Cell) -> bool) -> Option<i64> {
        let evidence = match seen {
            Cell::Int(n) => *n,
            Cell::Bool(true) => self.arithmetic.max_value,
            Cell::Bool(false) => self.arithmetic.min_value,
            _ => return None,
        };
        let together = self.given.iter().all(|(of, value)| {
            let key = match of {
                Given::Fixed(key) => *key,
                Given::OfSubject(predicate) => FactKey::new(subject, *predicate),
            };
            holds(key, value)
        });
        if together { Some(evidence) } else { self.otherwise }
    }
}
