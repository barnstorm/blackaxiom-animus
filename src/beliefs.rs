//! Agent perception, knowledge, beliefs, inference rules, and episodic memory (spec 8, V-005).
//! Separates authoritative world facts from agent-accessible beliefs.

use nexus::{Tick, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub recipient: String,
    pub subject: String,
    pub predicate: String,
    pub value: Value,
    pub tick: Tick,
    pub source: String,
    pub confidence: i64, // 0..=1000
    pub expiry_tick: Option<Tick>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Belief {
    pub subject: String,
    pub predicate: String,
    pub value: Value,
    pub confidence: i64,
    pub sources: BTreeSet<String>,
    pub updated_tick: Tick,
    pub expiry_tick: Option<Tick>,
    pub inferred: bool,
}

impl Belief {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("subject", self.subject.as_str().into()),
            ("predicate", self.predicate.as_str().into()),
            ("value", self.value.clone()),
            ("confidence", self.confidence.into()),
            ("sources", Value::List(self.sources.iter().map(|s| s.as_str().into()).collect())),
            ("updated_tick", self.updated_tick.into()),
            ("expiry_tick", self.expiry_tick.map_or(Value::Null, Value::from)),
            ("inferred", self.inferred.into()),
        ])
    }
}

/// Declarative inference rule: derives an output belief from input predicates without cyclic confidence inflation (spec 8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceRule {
    pub id: String,
    /// Required `(subject, predicate, expected_value)` premises.
    pub premises: Vec<(String, String, Value)>,
    pub output_subject: String,
    pub output_predicate: String,
    pub output_value: Value,
    /// Confidence multiplier in 0..=1000.
    pub confidence_factor: i64,
}

/// Per-agent belief store, bounded episodic memory, and relationship summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BeliefStore {
    pub beliefs: BTreeMap<(String, String), Belief>,
    pub episodes: VecDeque<Observation>,
    pub max_episodes: usize,
    pub relationships: BTreeMap<String, i64>,
}

impl BeliefStore {
    pub fn new(max_episodes: usize) -> Self {
        BeliefStore {
            beliefs: BTreeMap::new(),
            episodes: VecDeque::new(),
            max_episodes: max_episodes.max(1),
            relationships: BTreeMap::new(),
        }
    }

    /// Applies an observation to the belief store.
    /// Conflicting values reconcile by preferring higher confidence (or fresher tick on ties).
    /// Repeated observations from the same source do not corroborate confidence.
    pub fn observe(&mut self, obs: Observation) {
        let conf = obs.confidence.clamp(0, 1000);
        let key = (obs.subject.clone(), obs.predicate.clone());
        match self.beliefs.get_mut(&key) {
            Some(b) if b.value == obs.value => {
                if b.sources.insert(obs.source.clone()) {
                    b.confidence = (b.confidence + (1000 - b.confidence) * conf / 1000).clamp(0, 1000);
                } else {
                    b.confidence = b.confidence.max(conf);
                }
                b.updated_tick = obs.tick;
                b.expiry_tick = obs.expiry_tick;
                b.inferred = false;
            }
            Some(b) => {
                // Conflicting evidence: replace when new evidence has >= confidence or newer tick with equal confidence
                if conf > b.confidence || (conf == b.confidence && obs.tick >= b.updated_tick) {
                    b.value = obs.value.clone();
                    b.confidence = conf;
                    b.sources = BTreeSet::from([obs.source.clone()]);
                    b.updated_tick = obs.tick;
                    b.expiry_tick = obs.expiry_tick;
                    b.inferred = false;
                }
            }
            None => {
                self.beliefs.insert(
                    key,
                    Belief {
                        subject: obs.subject.clone(),
                        predicate: obs.predicate.clone(),
                        value: obs.value.clone(),
                        confidence: conf,
                        sources: BTreeSet::from([obs.source.clone()]),
                        updated_tick: obs.tick,
                        expiry_tick: obs.expiry_tick,
                        inferred: false,
                    },
                );
            }
        }
        if self.episodes.len() >= self.max_episodes {
            self.episodes.pop_front();
        }
        self.episodes.push_back(obs);
    }

    /// Queries a belief; unknown facts remain `Value::Unknown` (never fabricated from world state).
    pub fn get(&self, subject: &str, predicate: &str) -> &Value {
        self.beliefs
            .get(&(subject.to_string(), predicate.to_string()))
            .map(|b| &b.value)
            .unwrap_or(&Value::Unknown)
    }

    pub fn confidence(&self, subject: &str, predicate: &str) -> i64 {
        self.beliefs
            .get(&(subject.to_string(), predicate.to_string()))
            .map_or(0, |b| b.confidence)
    }

    /// Applies confidence decay and removes expired beliefs.
    pub fn decay_and_expire(&mut self, tick: Tick, decay_per_step: i64) {
        self.beliefs.retain(|_, b| b.expiry_tick.map_or(true, |exp| tick < exp));
        if decay_per_step > 0 {
            for b in self.beliefs.values_mut() {
                b.confidence = (b.confidence - decay_per_step).max(0);
            }
        }
    }

    /// Evaluates inference rules once per tick, recording provenance (`infer:<rule_id>`)
    /// so cyclic inference cannot inflate confidence without new evidence (spec 8).
    pub fn apply_inferences(&mut self, tick: Tick, rules: &[InferenceRule]) {
        for r in rules {
            let mut min_conf = 1000i64;
            let mut ok = true;
            for (subj, pred, expected) in &r.premises {
                match self.beliefs.get(&(subj.clone(), pred.clone())) {
                    Some(b) if &b.value == expected => {
                        min_conf = min_conf.min(b.confidence);
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                continue;
            }
            let derived_conf = (min_conf * r.confidence_factor.clamp(0, 1000) / 1000).clamp(0, 1000);
            let prov = format!("infer:{}", r.id);
            let key = (r.output_subject.clone(), r.output_predicate.clone());
            match self.beliefs.get_mut(&key) {
                Some(b) if b.sources.contains(&prov) => {
                    // Already inferred from this rule — do not inflate confidence cyclically.
                }
                Some(b) if b.value == r.output_value => {
                    b.sources.insert(prov);
                    b.confidence = b.confidence.max(derived_conf);
                    b.updated_tick = tick;
                }
                None => {
                    self.beliefs.insert(
                        key,
                        Belief {
                            subject: r.output_subject.clone(),
                            predicate: r.output_predicate.clone(),
                            value: r.output_value.clone(),
                            confidence: derived_conf,
                            sources: BTreeSet::from([prov]),
                            updated_tick: tick,
                            expiry_tick: None,
                            inferred: true,
                        },
                    );
                }
                _ => {}
            }
        }
    }

    /// Converts beliefs to a flat symbolic map (`subject.predicate -> value`) for GOAP planning.
    pub fn to_symbolic_state(&self) -> BTreeMap<String, Value> {
        self.beliefs
            .iter()
            .map(|((s, p), b)| (format!("{s}.{p}"), b.value.clone()))
            .collect()
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            (
                "beliefs",
                Value::List(self.beliefs.values().map(Belief::to_value).collect()),
            ),
            (
                "relationships",
                Value::Map(self.relationships.iter().map(|(k, v)| (k.clone(), Value::Int(*v))).collect()),
            ),
        ])
    }

    pub fn from_value(v: &Value) -> Self {
        let mut bs = BeliefStore::new(64);
        if let Some(list) = v.get("beliefs").and_then(Value::as_list) {
            for item in list {
                let Some(subject) = item.get("subject").and_then(Value::as_str) else { continue };
                let Some(predicate) = item.get("predicate").and_then(Value::as_str) else { continue };
                let value = item.get("value").cloned().unwrap_or(Value::Unknown);
                let confidence = item.get("confidence").and_then(Value::as_int).unwrap_or(0);
                let updated_tick = item.get("updated_tick").and_then(Value::as_int).unwrap_or(0);
                let expiry_tick = item.get("expiry_tick").and_then(Value::as_int);
                let inferred = item.get("inferred").and_then(Value::as_bool).unwrap_or(false);
                let sources: BTreeSet<String> = item
                    .get("sources")
                    .and_then(Value::as_list)
                    .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                bs.beliefs.insert(
                    (subject.to_string(), predicate.to_string()),
                    Belief {
                        subject: subject.into(),
                        predicate: predicate.into(),
                        value,
                        confidence,
                        sources,
                        updated_tick,
                        expiry_tick,
                        inferred,
                    },
                );
            }
        }
        if let Some(rm) = v.get("relationships").and_then(Value::as_map) {
            for (k, val) in rm {
                if let Some(i) = val.as_int() {
                    bs.relationships.insert(k.clone(), i);
                }
            }
        }
        bs
    }
}
