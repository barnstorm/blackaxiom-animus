//! Agent perception, knowledge, beliefs, inference rules, and episodic memory (spec 8, V-005).
//! Separates authoritative world facts from agent-accessible beliefs.

use nexus::{Shared, SharedMap, Tick, Value};
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// A belief's key, as a store holds it or as a lookup names it, so that a lookup copies neither name.
trait FactKey {
    fn fact(&self) -> (&str, &str);
}

impl FactKey for (String, String) {
    fn fact(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl FactKey for (&str, &str) {
    fn fact(&self) -> (&str, &str) {
        *self
    }
}

impl<'a> Borrow<dyn FactKey + 'a> for (String, String) {
    fn borrow(&self) -> &(dyn FactKey + 'a) {
        self
    }
}

impl PartialEq for dyn FactKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.fact() == other.fact()
    }
}

impl Eq for dyn FactKey + '_ {}

impl PartialOrd for dyn FactKey + '_ {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for dyn FactKey + '_ {
    fn cmp(&self, other: &Self) -> Ordering {
        self.fact().cmp(&other.fact())
    }
}

/// A fact is found in a store by the lead of the two texts it is, the one a `(String, String)` key says.
impl nexus::Lead for dyn FactKey + '_ {
    fn lead(&self) -> u128 {
        self.fact().lead()
    }
}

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
    /// Where this observation came from, for explanations (spec 8 provenance, 19): the event, channel or
    /// informant behind it, as the sensor recorded them. `Null` when nothing is known beyond `source`.
    pub evidence: Value,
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
    /// Evidence of the observation that last set or confirmed the value (`Null` if none was recorded).
    pub evidence: Value,
    /// The world that owns beliefs holds this belief as the actor does: the world took the actor's put of it, or
    /// its own word was the last thing to write it. False for a belief the actor formed or changed and has not put
    /// since, one the world refused, and every belief where no world owns beliefs. Saved only when true.
    pub placed: bool,
}

impl Belief {
    pub fn to_value(&self) -> Value {
        // `evidence` is written only when present, so existing snapshots keep their hash.
        let mut v = Value::map([
            ("subject", self.subject.as_str().into()),
            ("predicate", self.predicate.as_str().into()),
            ("value", self.value.clone()),
            ("confidence", self.confidence.into()),
            ("sources", Value::List(self.sources.iter().map(|s| s.as_str().into()).collect())),
            ("updated_tick", self.updated_tick.into()),
            ("expiry_tick", self.expiry_tick.map_or(Value::Null, Value::from)),
            ("inferred", self.inferred.into()),
        ]);
        if self.evidence != Value::Null {
            if let Value::Map(m) = &mut v {
                m.insert("evidence".into(), self.evidence.clone());
            }
        }
        // As `evidence`: written only when it says something, so a store no world has answered for keeps its hash.
        if self.placed {
            if let Value::Map(m) = &mut v {
                m.insert("placed".into(), true.into());
            }
        }
        v
    }
}

impl Observation {
    pub fn to_value(&self) -> Value {
        // `evidence` is written only when present, like a belief's.
        let mut v = Value::map([
            ("recipient", self.recipient.as_str().into()),
            ("subject", self.subject.as_str().into()),
            ("predicate", self.predicate.as_str().into()),
            ("value", self.value.clone()),
            ("tick", self.tick.into()),
            ("source", self.source.as_str().into()),
            ("confidence", self.confidence.into()),
            ("expiry_tick", self.expiry_tick.map_or(Value::Null, Value::from)),
        ]);
        if self.evidence != Value::Null {
            if let Value::Map(m) = &mut v {
                m.insert("evidence".into(), self.evidence.clone());
            }
        }
        v
    }

    /// Reads an observation as `to_value` wrote it; `Null` when it does not name a recipient, subject and predicate.
    pub fn from_value(v: &Value) -> Option<Self> {
        Some(Observation {
            recipient: v.get("recipient")?.as_str()?.to_string(),
            subject: v.get("subject")?.as_str()?.to_string(),
            predicate: v.get("predicate")?.as_str()?.to_string(),
            value: v.get("value").cloned().unwrap_or(Value::Unknown),
            tick: v.get("tick").and_then(Value::as_int).unwrap_or(0),
            source: v.get("source").and_then(Value::as_str).unwrap_or("").to_string(),
            confidence: v.get("confidence").and_then(Value::as_int).unwrap_or(0),
            expiry_tick: v.get("expiry_tick").and_then(Value::as_int),
            evidence: v.get("evidence").cloned().unwrap_or(Value::Null),
        })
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

/// How fast a kind of belief fades when nothing confirms it (spec 8: confidence decay). The most specific rule
/// that matches a belief applies: archetype and predicate, then predicate alone, then archetype alone, then `*`.
/// `per_tick: 0` means the belief never fades, which is how a grudge outlasts a sighting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeliefDecayRule {
    pub id: String,
    /// The predicate this rule covers; `*` covers every predicate.
    pub predicate: String,
    /// Only agents of this archetype, if given.
    pub archetype: Option<String>,
    /// Confidence lost each tick (0..=1000).
    pub per_tick: i64,
    /// The belief is forgotten once its confidence is at or below this (0..=1000).
    pub forget_at: i64,
}

impl BeliefDecayRule {
    fn rank(&self, archetype: &str, predicate: &str) -> Option<u8> {
        let p = if self.predicate == predicate {
            2
        } else if self.predicate == "*" {
            0
        } else {
            return None;
        };
        let a = match &self.archetype {
            Some(a) if a == archetype => 1,
            Some(_) => return None,
            None => 0,
        };
        Some(p + a)
    }

    /// The rule that governs `predicate` for an agent of `archetype`; the first listed wins a tie.
    pub fn select<'a>(rules: &'a [BeliefDecayRule], archetype: &str, predicate: &str) -> Option<&'a BeliefDecayRule> {
        let mut best: Option<(u8, &BeliefDecayRule)> = None;
        for r in rules {
            if let Some(rank) = r.rank(archetype, predicate) {
                if best.map_or(true, |(b, _)| rank > b) {
                    best = Some((rank, r));
                }
            }
        }
        best.map(|(_, r)| r)
    }

    pub fn to_value(&self) -> Value {
        let mut v = Value::map([
            ("id", self.id.as_str().into()),
            ("predicate", self.predicate.as_str().into()),
            ("per_tick", self.per_tick.into()),
            ("forget_at", self.forget_at.into()),
        ]);
        if let (Some(a), Value::Map(m)) = (&self.archetype, &mut v) {
            m.insert("archetype".into(), a.as_str().into());
        }
        v
    }

    pub fn from_value(v: &Value) -> nexus::Result<Self> {
        Ok(BeliefDecayRule {
            id: nexus::message::req_str(v, "id")?,
            predicate: v.get("predicate").and_then(Value::as_str).unwrap_or("*").to_string(),
            archetype: v.get("archetype").and_then(Value::as_str).map(str::to_string),
            per_tick: nexus::message::req_int(v, "per_tick")?,
            forget_at: v.get("forget_at").and_then(Value::as_int).unwrap_or(0),
        })
    }
}

/// Per-agent belief store, bounded episodic memory, and relationship summaries (spec 8).
///
/// Episodic memory is every observation the agent received, newest last, bounded to `max_episodes`. It is read
/// with `recall`, saved with the store, and put to the decision point with the candidates it bears on.
///
/// A relationship summary is a projection of what the world committed about the agent's own relationships
/// (addendum A8: the world owns them). The key is `<other>.<dimension>`; the value is the dimension's value as
/// the world last committed it. The kernel writes it from the world's committed events and never from a local
/// estimate; the agent asks the world to change one (`AnimusKernel::request_relationship_update`).
///
/// A copy shares the beliefs and the episodes with the store it was made from: a decision is put its subject's whole
/// store (spec 10.2: "an immutable belief snapshot"), and each tick keeps every store to go back to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BeliefStore {
    pub beliefs: SharedMap<(String, String), Belief>,
    pub episodes: VecDeque<Shared<Observation>>,
    pub max_episodes: usize,
    pub relationships: BTreeMap<String, i64>,
}

impl BeliefStore {
    pub fn new(max_episodes: usize) -> Self {
        BeliefStore {
            beliefs: SharedMap::new(),
            episodes: VecDeque::new(),
            max_episodes: max_episodes.max(1),
            relationships: BTreeMap::new(),
        }
    }

    /// Applies an observation to the belief store.
    /// Conflicting values reconcile by preferring higher confidence (or fresher tick on ties).
    /// Repeated observations from the same source do not corroborate confidence.
    /// Keeps `obs` in episodic memory, dropping the oldest episode over the bound.
    fn observe_memory(&mut self, obs: Shared<Observation>) {
        if self.episodes.len() >= self.max_episodes {
            self.episodes.pop_front();
        }
        self.episodes.push_back(obs);
    }

    /// Takes an observation in: it is remembered, and forms or confirms a belief, or contradicts one and replaces it
    /// when it is at least as sure and as new. Returns whether the belief is another than it was, in anything it says.
    pub fn observe(&mut self, obs: impl Into<Shared<Observation>>) -> bool {
        let obs: Shared<Observation> = obs.into();
        let conf = obs.confidence.clamp(0, 1000);
        let key = (obs.subject.clone(), obs.predicate.clone());
        let changed = match self.beliefs.get(&key) {
            Some(held) if held.value == obs.value => {
                let news = !held.sources.contains(&obs.source);
                let confidence = if news { (held.confidence + (1000 - held.confidence) * conf / 1000).clamp(0, 1000) } else { held.confidence.max(conf) };
                let evidence = (obs.evidence != Value::Null && obs.evidence != held.evidence).then(|| obs.evidence.clone());
                let changed = news || confidence != held.confidence || held.updated_tick != obs.tick || held.expiry_tick != obs.expiry_tick || held.inferred || evidence.is_some();
                if let Some(b) = self.beliefs.get_mut(&key).filter(|_| changed) {
                    if news {
                        b.sources.insert(obs.source.clone());
                    }
                    b.confidence = confidence;
                    b.updated_tick = obs.tick;
                    b.expiry_tick = obs.expiry_tick;
                    b.inferred = false;
                    b.placed = false;
                    if let Some(evidence) = evidence {
                        b.evidence = evidence;
                    }
                }
                changed
            }
            // Conflicting evidence: replace when new evidence has >= confidence or newer tick with equal confidence
            Some(held) if conf < held.confidence || (conf == held.confidence && obs.tick < held.updated_tick) => false,
            _ => {
                let belief = Belief {
                    subject: obs.subject.clone(),
                    predicate: obs.predicate.clone(),
                    value: obs.value.clone(),
                    confidence: conf,
                    sources: BTreeSet::from([obs.source.clone()]),
                    updated_tick: obs.tick,
                    expiry_tick: obs.expiry_tick,
                    inferred: false,
                    evidence: obs.evidence.clone(),
                    placed: false,
                };
                self.beliefs.insert(key, belief);
                true
            }
        };
        self.observe_memory(obs);
        changed
    }

    /// Takes the world's word on a belief already held: its value, how sure it is, its sources when the world says them,
    /// and that it was observed. Answers whether the value is another than it was, or none when there is no such belief.
    pub(crate) fn confirm(&mut self, subject: &str, predicate: &str, value: &Value, confidence: i64, sources: Option<&[&str]>, tick: Tick) -> Option<bool> {
        let b = self.beliefs.get_mut(&(subject, predicate) as &dyn FactKey)?;
        let changed = b.value != *value;
        if changed {
            b.value = value.clone();
        }
        if let Some(said) = sources.filter(|said| b.sources.iter().any(|s| !said.contains(&s.as_str())) || said.iter().any(|s| !b.sources.contains(*s))) {
            b.sources = said.iter().map(|s| s.to_string()).collect();
        }
        b.confidence = confidence;
        b.updated_tick = tick;
        b.inferred = false;
        b.placed = true;
        Some(changed)
    }

    /// Queries a belief; unknown facts remain `Value::Unknown` (never fabricated from world state).
    pub fn get(&self, subject: &str, predicate: &str) -> &Value {
        self.belief(subject, predicate).map(|b| &b.value).unwrap_or(&Value::Unknown)
    }

    /// What the agent believes of `subject`'s `predicate`, when it holds such a belief.
    pub fn belief(&self, subject: &str, predicate: &str) -> Option<&Belief> {
        self.beliefs.get(&(subject, predicate) as &dyn FactKey)
    }

    pub fn confidence(&self, subject: &str, predicate: &str) -> i64 {
        self.belief(subject, predicate)
            .map_or(0, |b| b.confidence)
    }

    /// One tick of fading for an agent of `archetype` (spec 8): removes expired beliefs, lowers the confidence of
    /// each observed belief by its decay rule, and forgets a belief that falls to its rule's floor. Returns the
    /// fact keys (`subject.predicate`) that were removed, so plans resting on them can be invalidated. Inferred
    /// beliefs are left alone (they stand on their premises), and so is a belief confirmed this tick.
    pub fn fade(&mut self, tick: Tick, archetype: &str, rules: &[BeliefDecayRule]) -> Vec<String> {
        // Only a belief that fades is written, or it would be copied for every tick that only looks at it.
        let mut faded: Vec<((String, String), Option<i64>)> = Vec::new();
        for (key, b) in &self.beliefs {
            if b.expiry_tick.map_or(false, |exp| tick >= exp) {
                faded.push((key.clone(), None));
                continue;
            }
            if b.inferred || b.updated_tick >= tick {
                continue;
            }
            if let Some(r) = BeliefDecayRule::select(rules, archetype, &key.1).filter(|r| r.per_tick > 0) {
                let left = (b.confidence - r.per_tick).max(0);
                if left <= r.forget_at.max(0) {
                    faded.push((key.clone(), None));
                } else if left != b.confidence {
                    faded.push((key.clone(), Some(left)));
                }
            }
        }
        let mut gone = Vec::new();
        for (key, left) in faded {
            match left {
                None => {
                    self.beliefs.remove(&key);
                    gone.push(format!("{}.{}", key.0, key.1));
                }
                Some(left) => {
                    if let Some(b) = self.beliefs.get_mut(&key) {
                        b.confidence = left;
                        b.placed = false;
                    }
                }
            }
        }
        gone
    }

    /// Evaluates inference rules once per tick, recording provenance (`infer:<rule_id>`)
    /// so cyclic inference cannot inflate confidence without new evidence (spec 8). Returns the rules that
    /// formed or changed a belief this tick, in rule order: what an owner of the beliefs elsewhere is told
    /// (addendum A6.2: inference proposes belief updates with provenance).
    pub fn apply_inferences<'a>(&mut self, tick: Tick, rules: &'a [InferenceRule]) -> Vec<&'a InferenceRule> {
        let mut fired = Vec::new();
        for r in rules {
            let mut min_conf = 1000i64;
            let mut ok = true;
            let mut premise_events: Vec<String> = Vec::new();
            for (subj, pred, expected) in &r.premises {
                match self.belief(subj, pred) {
                    Some(b) if &b.value == expected => {
                        min_conf = min_conf.min(b.confidence);
                        for key in ["event", "event_id"] {
                            if let Some(id) = b.evidence.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                if !premise_events.iter().any(|e| e == id) {
                                    premise_events.push(id.to_string());
                                }
                            }
                        }
                        if let Some(list) = b.evidence.get("cause_events").and_then(Value::as_list) {
                            for id in list.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
                                if !premise_events.iter().any(|e| e == id) {
                                    premise_events.push(id.to_string());
                                }
                            }
                        }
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
                    b.placed = false;
                    fired.push(r);
                }
                None => {
                    fired.push(r);
                    let mut evidence = BTreeMap::from([("inferred_by".into(), Value::from(prov.as_str()))]);
                    if !premise_events.is_empty() {
                        evidence.insert("cause_events".into(), Value::List(premise_events.into_iter().map(Value::from).collect()));
                    }
                    self.beliefs.insert(
                        key,
                        Belief {
                            subject: r.output_subject.clone(),
                            predicate: r.output_predicate.clone(),
                            value: r.output_value.clone(),
                            confidence: derived_conf,
                            evidence: Value::Map(evidence.into()),
                            sources: BTreeSet::from([prov]),
                            updated_tick: tick,
                            expiry_tick: None,
                            inferred: true,
                            placed: false,
                        },
                    );
                }
                _ => {}
            }
        }
        fired
    }

    /// Converts beliefs to a flat symbolic map (`subject.predicate -> value`) for GOAP planning.
    /// What the agent remembers about `subject.predicate`: each episode, oldest first, as data.
    pub fn recall(&self, subject: &str, predicate: &str) -> Vec<Value> {
        self.episodes.iter().filter(|e| e.subject == subject && e.predicate == predicate).map(|o| o.to_value()).collect()
    }

    /// Everything the agent remembers about `subject`, whatever the predicate, oldest first.
    pub fn recall_about(&self, subject: &str) -> Vec<Value> {
        self.episodes.iter().filter(|e| e.subject == subject).map(|o| o.to_value()).collect()
    }

    /// Subjects for which a belief about `predicate` is held (with exactly `equals`, if given), in canonical order.
    /// An unknown value never counts as a candidate.
    pub fn subjects_with(&self, predicate: &str, equals: Option<&Value>) -> Vec<&str> {
        self.beliefs
            .iter()
            .filter(|((_, p), b)| p == predicate && b.value != Value::Unknown && equals.map_or(true, |e| &b.value == e))
            .map(|((s, _), _)| s.as_str())
            .collect()
    }

    /// Every belief the agent holds about `subject`, cited as `cite` does, in canonical order.
    pub fn cite_all(&self, subject: &str) -> Vec<Value> {
        self.beliefs.iter().filter(|((s, _), _)| s == subject).map(|((s, p), _)| self.cite(&format!("{s}.{p}"))).collect()
    }

    /// A belief as an explanation cites it: `subject.predicate`, value, confidence, tick and evidence. An unheld
    /// belief is cited as unknown, so an explanation can say the actor did not know.
    pub fn cite(&self, key: &str) -> Value {
        let found = key.rsplit_once('.').and_then(|(s, p)| self.belief(s, p));
        match found {
            Some(b) => Value::map([
                ("belief", key.into()),
                ("value", b.value.clone()),
                ("confidence", b.confidence.into()),
                ("updated_tick", b.updated_tick.into()),
                ("sources", Value::List(b.sources.iter().map(|x| x.as_str().into()).collect())),
                ("evidence", b.evidence.clone()),
            ]),
            None => Value::map([("belief", key.into()), ("value", Value::Unknown)]),
        }
    }

    pub fn to_symbolic_state(&self) -> BTreeMap<nexus::Text, Value> {
        self.beliefs
            .iter()
            .map(|((s, p), b)| (nexus::Text::joined(&[s, ".", p]), b.value.clone()))
            .collect()
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("beliefs".into(), Value::List(self.beliefs.values().map(Belief::to_value).collect()));
        m.insert(
            "relationships".into(),
            Value::Map(self.relationships.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect()),
        );
        // The bound on memory, written when it is not the reference 64, so a store saved before keeps its hash.
        if self.max_episodes != 64 {
            m.insert("max_episodes".into(), Value::Int(self.max_episodes as i64));
        }
        // Written only when there is any, so a snapshot from before memory was saved keeps its hash.
        if !self.episodes.is_empty() {
            m.insert("episodes".into(), Value::List(self.episodes.iter().map(|o| o.to_value()).collect()));
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Self {
        let mut bs = BeliefStore::new(v.get("max_episodes").and_then(Value::as_int).map_or(64, |n| n.max(1) as usize));
        for e in v.get("episodes").and_then(Value::as_list).into_iter().flatten() {
            if let Some(obs) = Observation::from_value(e) {
                bs.observe_memory(obs.into());
            }
        }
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
                        evidence: item.get("evidence").cloned().unwrap_or(Value::Null),
                        placed: item.get("placed").and_then(Value::as_bool).unwrap_or(false),
                    },
                );
            }
        }
        if let Some(rm) = v.get("relationships").and_then(Value::as_map) {
            for (k, val) in rm {
                if let Some(i) = val.as_int() {
                    bs.relationships.insert(k.to_string(), i);
                }
            }
        }
        bs
    }
}

/// Where a perception rule takes a value from (spec 8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PerceptionSource {
    /// The event's subject.
    EventSubject,
    /// A payload field; a dotted path reads nested maps. A missing field means the rule does not apply.
    Payload(String),
    /// A fixed value.
    Literal(Value),
}

/// Who perceives an event (spec 5.3 step 3, 8). Visibility always applies: an agent outside an event's
/// `visible_to` never perceives it, whatever the rule says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PerceptionRecipients {
    /// Every agent permitted by the event's visibility.
    Visible,
    /// The agents named by a payload field (one id or a list), within the event's visibility.
    Payload(String),
}

/// What becomes of an observation that tells an actor what it already holds (addendum A9: "Coalesce equivalent
/// wake-up requests while preserving required observations and outcomes": the rule says which of its observations
/// are required).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    /// It is remembered as an episode, the belief's tick and evidence follow it, and it is put to the world that
    /// owns beliefs again. It brings no decision (spec 10.3, 13).
    #[default]
    Remember,
    /// It is dropped whole: nothing is remembered, written or put, and the actor is not woken. For a fact a world
    /// tells over and over where being told again carries nothing (where a thing is, what it offers). Dropped only
    /// when the actor holds the fact exactly as told, and the world that owns beliefs, where there is one and the
    /// actor's beliefs are put to it, holds it too. An observation that expires moves the expiry and is never a
    /// repeat.
    Ignore,
}

/// A sensor rule: turns a provider event into an observation for each recipient (spec 8: sensor providers for
/// direct perception, messages, public information). The kernel applies every matching rule to every polled event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerceptionRule {
    pub id: String,
    /// Event type to match; `*` matches every type.
    pub event_type: String,
    pub subject: PerceptionSource,
    /// The predicate learned; a fixed name is `Literal`. A source that is not text means the rule does not apply.
    pub predicate: PerceptionSource,
    pub value: PerceptionSource,
    /// Confidence 0..=1000, used when `confidence_from` is absent or does not hold an integer.
    pub confidence: i64,
    /// Optional payload path holding the confidence (for a world that already grades what an observer learned).
    pub confidence_from: Option<String>,
    pub recipients: PerceptionRecipients,
    /// Ticks until the observation expires, if it should.
    pub expires_after: Option<Tick>,
    /// Payload paths copied into the observation's evidence, beside the event type and the rule id, so an
    /// explanation can say what was seen and who passed it on.
    pub evidence_fields: Vec<String>,
    /// What becomes of an observation of this rule that tells an actor what it already holds.
    pub repeat: Repeat,
}

impl PerceptionRule {
    /// The reference graph world's sensor: any event whose payload carries `open` tells every permitted agent
    /// whether the event's subject is open.
    pub fn reference_open() -> PerceptionRule {
        PerceptionRule {
            id: "perception:reference_open".into(),
            event_type: "*".into(),
            subject: PerceptionSource::EventSubject,
            predicate: PerceptionSource::Literal("open".into()),
            value: PerceptionSource::Payload("open".into()),
            confidence: 1000,
            confidence_from: None,
            recipients: PerceptionRecipients::Visible,
            expires_after: None,
            evidence_fields: vec![],
            repeat: Repeat::Remember,
        }
    }

    fn read(src: &PerceptionSource, subject: &str, payload: &Value) -> Option<Value> {
        match src {
            PerceptionSource::EventSubject => Some(subject.into()),
            PerceptionSource::Literal(v) => Some(v.clone()),
            PerceptionSource::Payload(path) => path.split('.').try_fold(payload, |cur, seg| cur.get(seg)).cloned(),
        }
    }

    /// Whether the rule could make something of an event that says `payload`: it is of the rule's type and holds every
    /// field the rule reads. A composition adds the actors' own names under `agents` only for a rule that could, so a
    /// field there counts as held. Asked before who may see the event, which is the dearer question.
    pub(crate) fn applies(&self, event_type: &str, payload: &Value) -> bool {
        let held = |path: &str| path.split('.').next() == Some("agents") || path.split('.').try_fold(payload, |cur, seg| cur.get(seg)).is_some();
        let read = |src: &PerceptionSource| if let PerceptionSource::Payload(path) = src { held(path) } else { true };
        (self.event_type == "*" || self.event_type == event_type)
            && read(&self.subject)
            && read(&self.predicate)
            && read(&self.value)
            && if let PerceptionRecipients::Payload(path) = &self.recipients { held(path) } else { true }
    }

    /// The observations this rule produces for one event. `visible` is the set of agents the event may reach.
    pub fn observe(&self, event_type: &str, subject: &str, payload: &Value, visible: &[String], tick: Tick, source: &str) -> Vec<Observation> {
        self.observe_event("", event_type, subject, payload, visible, tick, source)
    }

    /// As [`observe`](Self::observe), of the event `event_id` (none when empty), which each observation cites.
    pub(crate) fn observe_event(&self, event_id: &str, event_type: &str, subject: &str, payload: &Value, visible: &[String], tick: Tick, source: &str) -> Vec<Observation> {
        if self.event_type != "*" && self.event_type != event_type {
            return Vec::new();
        }
        let (Some(subj), Some(value)) = (Self::read(&self.subject, subject, payload), Self::read(&self.value, subject, payload)) else {
            return Vec::new();
        };
        let Some(subj) = subj.as_str().map(str::to_string) else { return Vec::new() };
        let Some(predicate) = Self::read(&self.predicate, subject, payload).and_then(|p| p.as_str().map(str::to_string)) else {
            return Vec::new();
        };
        let confidence = self
            .confidence_from
            .as_ref()
            .and_then(|path| path.split('.').try_fold(payload, |cur, seg| cur.get(seg)))
            .and_then(Value::as_int)
            .unwrap_or(self.confidence);
        let recipients: Vec<String> = match &self.recipients {
            PerceptionRecipients::Visible => visible.to_vec(),
            PerceptionRecipients::Payload(path) => {
                let named: Vec<String> = match path.split('.').try_fold(payload, |cur, seg| cur.get(seg)) {
                    Some(Value::Str(s)) => vec![s.to_string()],
                    Some(Value::List(l)) => l.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                    _ => Vec::new(),
                };
                named.into_iter().filter(|r| visible.contains(r)).collect()
            }
        };
        let mut evidence = BTreeMap::from([("event_type".into(), Value::from(event_type)), ("rule".into(), Value::from(self.id.as_str()))]);
        for path in &self.evidence_fields {
            if let Some(v) = path.split('.').try_fold(payload, |cur, seg| cur.get(seg)) {
                evidence.insert(path.into(), v.clone());
            }
        }
        if !event_id.is_empty() {
            evidence.entry("event".into()).or_insert_with(|| event_id.into());
        }
        let evidence = Value::Map(evidence.into());
        recipients
            .into_iter()
            .map(|r| Observation {
                evidence: evidence.clone(),
                recipient: r,
                subject: subj.clone(),
                predicate: predicate.clone(),
                value: value.clone(),
                tick,
                source: source.to_string(),
                confidence: confidence.clamp(0, 1000),
                expiry_tick: self.expires_after.map(|e| tick + e)
            })
            .collect()
    }
}
