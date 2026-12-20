//! Agent perception, knowledge, beliefs, inference rules, and episodic memory (spec 8, V-005).
//! Separates authoritative world facts from agent-accessible beliefs.
//!
//! # Layout
//!
//! An actor's beliefs are a table ([`BeliefStore`]): one fixed-width row per fact ([`FactRow`]), indexed by
//! its key ([`FactKey`]: the subject's label and the predicate's label, one number). A value is a cell
//! (`nexus::Cell`): a number, a truth value or a label, compared as numbers. What a belief stands on (its sources,
//! its evidence) and what the actor remembers (its episodes) are beside the rows and are touched when a belief is
//! written, not when it is read. Compiled conditions follow a column offset. Dynamic keys use a numeric index.
//!
//! The text forms here ([`Observation`], [`Belief`]) are the edge: what a host hands in, what a snapshot and the state
//! hash write, what an explanation cites. They are made from the rows, and the rows from them, through the label
//! space the store holds.

use nexus::{Cell, KeySet, Label, LabelSpace, Labels, Shared, Tick, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

/// Which fact a row is about: its subject and its predicate, as one number. Rows are kept in the order of this
/// number, which groups a subject's facts together.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FactKey(u64);

impl FactKey {
    pub fn new(subject: Label, predicate: Label) -> FactKey {
        FactKey((u64::from(subject.raw()) << 32) | u64::from(predicate.raw()))
    }

    pub fn subject(self) -> Label {
        Label::from_raw((self.0 >> 32) as u32)
    }

    pub fn predicate(self) -> Label {
        Label::from_raw(self.0 as u32)
    }

    pub fn raw(self) -> u64 {
        self.0
    }
}

/// One belief, as the table holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactRow {
    pub key: FactKey,
    pub value: Cell,
    pub confidence: i64,
    pub updated_tick: Tick,
    pub expiry_tick: Option<Tick>,
    pub inferred: bool,
    /// See [`Belief::placed`].
    pub placed: bool,
}

/// A belief as an explanation cites it, under the key the explanation names it by: the value, how sure, when, from
/// whom and on what evidence; a belief not held is cited as unknown.
pub(crate) fn cited_value(key: &str, held: Option<(&FactRow, &Arc<Side>)>, space: &LabelSpace) -> Value {
    let Some((row, side)) = held else { return Value::map([("belief", key.into()), ("value", Value::Unknown)]) };
    // The sources in the order of their names, as a belief lists them.
    let sources: BTreeSet<String> = side.sources.iter().map(|s| space.name(*s).to_string()).collect();
    Value::map([
        ("belief", key.into()),
        ("value", row.value.value_or_unknown(space)),
        ("confidence", row.confidence.into()),
        ("updated_tick", row.updated_tick.into()),
        ("sources", Value::List(sources.iter().map(|x| x.as_str().into()).collect())),
        ("evidence", side.evidence.clone()),
    ])
}

/// What a belief stands on: written when the belief is, read by an explanation, a snapshot and an inference that fires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Side {
    /// In the order of the labels' numbers: a source is looked for, never listed, where the actor does its work.
    pub(crate) sources: Vec<Label>,
    pub(crate) evidence: Value,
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

/// An observation as the kernel carries it and an actor remembers it: the same nine things, the names as labels and
/// the value as a cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Obs {
    pub recipient: Label,
    pub subject: Label,
    pub predicate: Label,
    pub value: Cell,
    pub tick: Tick,
    pub source: Label,
    pub confidence: i64,
    pub expiry_tick: Option<Tick>,
    pub evidence: Value,
}

impl Obs {
    pub fn key(&self) -> FactKey {
        FactKey::new(self.subject, self.predicate)
    }

    /// The observation in text.
    pub fn to_observation(&self, space: &LabelSpace) -> Observation {
        Observation {
            recipient: space.name(self.recipient).to_string(),
            subject: space.name(self.subject).to_string(),
            predicate: space.name(self.predicate).to_string(),
            value: self.value.value_or_unknown(space),
            tick: self.tick,
            source: space.name(self.source).to_string(),
            confidence: self.confidence,
            expiry_tick: self.expiry_tick,
            evidence: self.evidence.clone(),
        }
    }
}

/// Which predicates hold free text. Their text is kept as text; every other text a belief holds is a name, and is
/// kept as its label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FactTypes {
    pub text: KeySet<Label>,
}

impl FactTypes {
    /// The cell for `value` believed of `predicate`.
    pub fn cell(&self, predicate: Label, value: &Value, space: &mut LabelSpace) -> Cell {
        if self.text.contains(&predicate) {
            Cell::typed(value, nexus::vocabulary::FieldType::String, space)
        } else {
            Cell::named(value, space)
        }
    }

    /// As [`cell`](Self::cell), adding no name: none when `value` is a name the space does not hold.
    pub fn find_cell(&self, predicate: Label, value: &Value, space: &LabelSpace) -> Option<Cell> {
        if self.text.contains(&predicate) {
            // Free text is kept whole, and names nothing.
            let mut none = LabelSpace::new();
            Some(Cell::typed(value, nexus::vocabulary::FieldType::String, &mut none))
        } else {
            Cell::find_named(value, space)
        }
    }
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

    /// Reads a belief as `to_value` wrote it; none when it names no subject and predicate.
    pub fn from_value(item: &Value) -> Option<Belief> {
        Some(Belief {
            subject: item.get("subject")?.as_str()?.to_string(),
            predicate: item.get("predicate")?.as_str()?.to_string(),
            value: item.get("value").cloned().unwrap_or(Value::Unknown),
            confidence: item.get("confidence").and_then(Value::as_int).unwrap_or(0),
            sources: item.get("sources").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            updated_tick: item.get("updated_tick").and_then(Value::as_int).unwrap_or(0),
            expiry_tick: item.get("expiry_tick").and_then(Value::as_int),
            inferred: item.get("inferred").and_then(Value::as_bool).unwrap_or(false),
            evidence: item.get("evidence").cloned().unwrap_or(Value::Null),
            placed: item.get("placed").and_then(Value::as_bool).unwrap_or(false),
        })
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

/// An inference rule as the kernel runs it: each premise a fact key and the cell it must hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledInference {
    /// None for a premise that can never hold: it names something no label stands for.
    pub premises: Vec<Option<(FactKey, Cell)>>,
    pub output: FactKey,
    pub output_value: Cell,
    pub confidence_factor: i64,
    /// The source the rule's conclusion is held from: `infer:<rule id>`.
    pub provenance: Label,
}

impl InferenceRule {
    /// The rule in labels. Every name it uses is added to the space: a rule is declared content, and its names are
    /// few.
    pub fn compile(&self, types: &FactTypes, space: &mut LabelSpace) -> CompiledInference {
        let premises = self
            .premises
            .iter()
            .map(|(subject, predicate, expected)| {
                let predicate = space.intern(predicate);
                Some((FactKey::new(space.intern(subject), predicate), types.cell(predicate, expected, space)))
            })
            .collect();
        let predicate = space.intern(&self.output_predicate);
        CompiledInference {
            premises,
            output: FactKey::new(space.intern(&self.output_subject), predicate),
            output_value: types.cell(predicate, &self.output_value, space),
            confidence_factor: self.confidence_factor,
            provenance: space.intern(&format!("infer:{}", self.id)),
        }
    }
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
    /// Confidence lost each tick (0..=1000), or once in every `interval_ticks` when that is more than one.
    pub per_tick: i64,
    /// How many ticks apart the losses are, counted from when the belief was last confirmed. 1 unless given: a loss
    /// every tick. More makes a belief that lasts longer than 1000 ticks, and lets its holder rest in between.
    pub interval_ticks: Tick,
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
        // Written only when it says something, so a package from before it keeps its hash.
        if let (true, Value::Map(m)) = (self.interval_ticks != 1, &mut v) {
            m.insert("interval_ticks".into(), self.interval_ticks.into());
        }
        v
    }

    pub fn from_value(v: &Value) -> nexus::Result<Self> {
        let interval_ticks = match v.get("interval_ticks") {
            None | Some(Value::Null) => 1,
            Some(_) => nexus::message::req_int(v, "interval_ticks")?,
        };
        Ok(BeliefDecayRule {
            id: nexus::message::req_str(v, "id")?,
            predicate: v.get("predicate").and_then(Value::as_str).unwrap_or("*").to_string(),
            archetype: v.get("archetype").and_then(Value::as_str).map(str::to_string),
            per_tick: nexus::message::req_int(v, "per_tick")?,
            forget_at: v.get("forget_at").and_then(Value::as_int).unwrap_or(0),
            interval_ticks,
        })
    }

    /// What the rule does to a belief it governs.
    pub fn fading(&self) -> Fading {
        Fading { per_tick: self.per_tick, forget_at: self.forget_at, interval: self.interval_ticks.max(1) }
    }
}

/// How a belief of one predicate fades for one archetype: what it loses at each step, how many ticks apart the steps
/// are, and where it is forgotten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fading {
    pub per_tick: i64,
    pub forget_at: i64,
    /// At least 1.
    pub interval: Tick,
}

impl Fading {
    /// Whether a belief confirmed at `updated` loses a step at `tick`. The steps are counted from the confirmation,
    /// so nothing but the belief itself has to be kept, saved or restored to know when they fall.
    fn steps_at(&self, updated: Tick, tick: Tick) -> bool {
        self.per_tick > 0 && updated < tick && (self.interval <= 1 || tick.saturating_sub(updated) % self.interval == 0)
    }

    /// The first tick after `now` at which a belief confirmed at `updated` loses a step.
    fn next_step(&self, updated: Tick, now: Tick) -> Option<Tick> {
        if self.per_tick <= 0 {
            return None;
        }
        let from = now.max(updated);
        if self.interval <= 1 {
            return Some(from.saturating_add(1));
        }
        let steps = from.saturating_sub(updated) / self.interval + 1;
        Some(updated.saturating_add(steps.saturating_mul(self.interval)))
    }
}

/// A profile assigns each statically known fact a compact column number.
/// Actor rows contain offsets only for their own profile. A missing value
/// costs one sentinel, without allocating evidence or a dummy belief.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Columns {
    pub slots: nexus::KeyMap<FactKey, usize>,
}

#[derive(Clone, Debug, Default)]
struct Positions {
    layout: Arc<Columns>,
    offsets: Vec<usize>,
    // Runtime subjects (e.g. the target of a grounded action).
    dynamic: nexus::KeyMap<FactKey, usize>,
}

impl Positions {
    fn put(&mut self, key: FactKey, i: usize) {
        if let Some(&col) = self.layout.slots.get(&key) {
            self.offsets[col] = i;
        } else {
            self.dynamic.insert(key,i);
        }
    }

    fn remove(&mut self, key: FactKey) {
        if let Some(&col) = self.layout.slots.get(&key) {
            self.offsets[col] = usize::MAX;
        } else {
            self.dynamic.remove(&key);
        }
    }
}

/// Per-agent belief table, bounded episodic memory, and relationship summaries (spec 8).
///
/// Episodic memory is every observation the agent received, newest last, bounded to `max_episodes`. It is read
/// with `recall`, saved with the store, and put to the decision point with the candidates it bears on.
///
/// A relationship summary is a projection of what the world committed about the agent's own relationships
/// (addendum A8: the world owns them). The key is `<other>.<dimension>`; the value is the dimension's value as
/// the world last committed it. The kernel writes it from the world's committed events and never from a local
/// estimate; the agent asks the world to change one (`AnimusKernel::request_relationship_update`).
#[derive(Clone, Debug)]
pub struct BeliefStore {
    labels: Labels,
    types: Arc<FactTypes>,
    positions: Arc<Positions>,
    /// Dense live rows. Shared with every copy of the store until one of them writes a row: a copy costs nothing, and a
    /// write copies the rows and leaves what stands beside them.
    rows: Arc<Vec<FactRow>>,
    /// Beside the rows, one for each.
    /// One side for each row, each shared with whatever cites it: a copy of the store copies pointers.
    sides: Arc<Vec<Arc<Side>>>,
    episodes: Arc<VecDeque<Shared<Obs>>>,
    pub max_episodes: usize,
    pub relationships: BTreeMap<String, i64>,
    /// Whether no belief has come, gone or changed its value since [`settle`](Self::settle): what was proved from
    /// the beliefs then is true of them still.
    settled: bool,
}

impl Default for BeliefStore {
    fn default() -> Self {
        BeliefStore::new(64)
    }
}

/// Two stores are equal when they say the same: compared row for row in one label space, and by what they write
/// across two.
impl PartialEq for BeliefStore {
    fn eq(&self, other: &Self) -> bool {
        if self.max_episodes != other.max_episodes || self.relationships != other.relationships {
            return false;
        }
        if self.labels.same_space(&other.labels) && self.types == other.types {
            self.len() == other.len() && self.episodes == other.episodes && self.rows.iter().enumerate().all(|(i,r)| {
                other.position(r.key).is_ok_and(|j| other.rows[j] == *r && self.sides[i] == other.sides[j])
            })
        } else {
            self.rows.len() == other.rows.len() && self.episodes.len() == other.episodes.len() && self.to_value() == other.to_value()
        }
    }
}

impl Eq for BeliefStore {}

impl BeliefStore {
    /// A store with a label space of its own: for a store used apart from a kernel.
    pub fn new(max_episodes: usize) -> Self {
        BeliefStore::in_space(Labels::new(LabelSpace::new()), Arc::new(FactTypes::default()), max_episodes)
    }

    /// A store whose names are labels of `labels`: what a kernel gives each of its actors.
    pub fn in_space(labels: Labels, types: Arc<FactTypes>, max_episodes: usize) -> Self {
        BeliefStore { labels, types, positions: Arc::default(), rows: Arc::new(Vec::new()), sides: Arc::new(Vec::new()), episodes: Arc::new(VecDeque::new()), max_episodes: max_episodes.max(1), relationships: BTreeMap::new(), settled: false }
    }

    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    pub fn types(&self) -> &Arc<FactTypes> {
        &self.types
    }

    /// The live rows, in storage order.
    pub fn rows(&self) -> &[FactRow] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn position(&self, key: FactKey) -> Result<usize, usize> {
        let pos = &self.positions;
        match pos.layout.slots.get(&key) {
            Some(&slot) => Some(pos.offsets[slot]).filter(|i| *i != usize::MAX),
            None => pos.dynamic.get(&key).copied(),
        }.ok_or(self.rows.len())
    }

    pub(crate) fn uses(&self, cols: &Arc<Columns>) -> bool {
        Arc::ptr_eq(&self.positions.layout, cols)
    }

    pub(crate) fn bind(&mut self, cols: &Arc<Columns>) {
        if self.uses(cols) { return; }
        let mut pos = Positions { layout: cols.clone(), offsets: vec![usize::MAX; cols.slots.len()], dynamic: Default::default() };
        for (i,row) in self.rows.iter().enumerate() { pos.put(row.key,i); }
        self.positions = Arc::new(pos);
    }

    pub(crate) fn column(&self, index: usize) -> Option<&FactRow> {
        self.rows.get(self.positions.offsets[index])
    }

    fn erase(&mut self, i: usize) {
        self.settled = false;
        let rows = Arc::make_mut(&mut self.rows);
        let key = rows.swap_remove(i).key;
        Arc::make_mut(&mut self.sides).swap_remove(i);
        let pos = Arc::make_mut(&mut self.positions);
        pos.remove(key);
        if let Some(moved) = rows.get(i) { pos.put(moved.key,i); }
    }

    /// The row about `key`, when the actor holds a belief about it.
    pub fn row(&self, key: FactKey) -> Option<&FactRow> {
        self.position(key).ok().map(|i| &self.rows[i])
    }

    /// What the actor believes of `key`: absent when it holds nothing (never fabricated from world state).
    pub fn cell(&self, key: FactKey) -> &Cell {
        const ABSENT: Cell = Cell::Absent;
        self.row(key).map_or(&ABSENT, |r| &r.value)
    }

    /// Whether the belief about `key` is held from `source`.
    pub fn has_source(&self, key: FactKey, source: Label) -> bool {
        self.position(key).is_ok_and(|i| self.sides[i].sources.binary_search(&source).is_ok())
    }

    /// The evidence of the belief about `key` (`Null` when none).
    pub fn evidence(&self, key: FactKey) -> &Value {
        const NULL: Value = Value::Null;
        self.position(key).map_or(&NULL, |i| &self.sides[i].evidence)
    }

    /// Each row with its evidence, in key order.
    pub fn facts(&self) -> impl Iterator<Item = (&FactRow, &Value)> {
        self.rows.iter().zip(self.sides.iter().map(|side| &side.evidence))
    }

    /// Sets the evidence of the belief about `key`; whether there was one.
    pub fn set_evidence(&mut self, key: FactKey, evidence: Value) -> bool {
        match self.position(key) {
            Ok(i) => {
                Arc::make_mut(&mut Arc::make_mut(&mut self.sides)[i]).evidence = evidence;
                true
            }
            Err(_) => false,
        }
    }

    /// Marks whether the world holds the belief about `key` as the actor does. What the belief says is as it was.
    pub(crate) fn mark_placed(&mut self, key: FactKey, placed: bool) {
        if let Ok(i) = self.position(key) {
            Arc::make_mut(&mut self.rows)[i].placed = placed;
        }
    }

    /// The key of `subject.predicate`, when both are names the space holds: a fact about anything else is not held.
    pub fn key_of(&self, subject: &str, predicate: &str) -> Option<FactKey> {
        let space = self.labels.read();
        Some(FactKey::new(space.find(subject)?, space.find(predicate)?))
    }

    /// The observation in labels, its names added to the store's space.
    pub fn obs_of(&self, obs: &Observation) -> Obs {
        self.labels.write(|space| {
            let predicate = space.intern(&obs.predicate);
            Obs {
                recipient: space.intern(&obs.recipient),
                subject: space.intern(&obs.subject),
                predicate,
                value: self.types.cell(predicate, &obs.value, space),
                tick: obs.tick,
                source: space.intern(&obs.source),
                confidence: obs.confidence,
                expiry_tick: obs.expiry_tick,
                evidence: obs.evidence.clone(),
            }
        })
    }

    pub(crate) fn settle(&mut self) {
        self.settled = true;
    }

    pub(crate) fn settled(&self) -> bool {
        self.settled
    }

    /// Keeps `obs` in episodic memory, dropping the oldest episode over the bound.
    fn observe_memory(&mut self, obs: Shared<Obs>) {
        let episodes = Arc::make_mut(&mut self.episodes);
        if episodes.len() >= self.max_episodes {
            episodes.pop_front();
        }
        episodes.push_back(obs);
    }

    /// Takes an observation in: it is remembered, and forms or confirms a belief, or contradicts one and replaces it
    /// when it is at least as sure and as new. Returns whether the belief is another than it was, in anything it says.
    /// Conflicting values reconcile by preferring higher confidence (or fresher tick on ties). Repeated observations
    /// from the same source do not corroborate confidence.
    pub fn observe(&mut self, obs: impl Into<Shared<Observation>>) -> bool {
        let obs: Shared<Observation> = obs.into();
        let obs = self.obs_of(&obs);
        self.observe_obs(obs.into())
    }

    /// As [`observe`](Self::observe), of an observation already in labels.
    pub fn observe_obs(&mut self, obs: Shared<Obs>) -> bool {
        let conf = obs.confidence.clamp(0, 1000);
        let key = obs.key();
        let at = self.position(key);
        let changed = match at {
            Ok(i) if self.rows[i].value == obs.value => {
                let (row, side) = (&self.rows[i], &self.sides[i]);
                let source_at = side.sources.binary_search(&obs.source);
                let news = source_at.is_err();
                let confidence = if news { (row.confidence + (1000 - row.confidence) * conf / 1000).clamp(0, 1000) } else { row.confidence.max(conf) };
                let evidence = obs.evidence != Value::Null && obs.evidence != side.evidence;
                let changed = news || confidence != row.confidence || row.updated_tick != obs.tick || row.expiry_tick != obs.expiry_tick || row.inferred || evidence;
                if changed {
                    let row = &mut Arc::make_mut(&mut self.rows)[i];
                    row.confidence = confidence;
                    row.updated_tick = obs.tick;
                    row.expiry_tick = obs.expiry_tick;
                    row.inferred = false;
                    row.placed = false;
                    if news || evidence {
                        let side = Arc::make_mut(&mut Arc::make_mut(&mut self.sides)[i]);
                        if let Err(source_at) = source_at {
                            side.sources.insert(source_at, obs.source);
                        }
                        if evidence {
                            side.evidence = obs.evidence.clone();
                        }
                    }
                }
                changed
            }
            // Conflicting evidence: replace when new evidence has >= confidence or newer tick with equal confidence
            Ok(i) if conf < self.rows[i].confidence || (conf == self.rows[i].confidence && obs.tick < self.rows[i].updated_tick) => false,
            _ => {
                let row = FactRow { key, value: obs.value.clone(), confidence: conf, updated_tick: obs.tick, expiry_tick: obs.expiry_tick, inferred: false, placed: false };
                let side = Side { sources: vec![obs.source], evidence: obs.evidence.clone() };
                self.write_row(at, row, side);
                true
            }
        };
        self.observe_memory(obs);
        changed
    }

    fn write_row(&mut self, at: Result<usize, usize>, row: FactRow, side: Side) {
        self.settled &= at.is_ok_and(|i| self.rows[i].value == row.value);
        let (rows, sides) = (Arc::make_mut(&mut self.rows), Arc::make_mut(&mut self.sides));
        match at {
            Ok(i) => {
                rows[i] = row;
                sides[i] = Arc::new(side);
            }
            Err(i) => {
                debug_assert_eq!(i, rows.len());
                Arc::make_mut(&mut self.positions).put(row.key, i);
                rows.push(row);
                sides.push(Arc::new(side));
            }
        }
    }

    /// Takes the world's word on a belief already held: its value, how sure it is, its sources when the world says them,
    /// and that it was observed. Answers whether the value is another than it was, or none when there is no such belief.
    pub(crate) fn confirm(&mut self, subject: &str, predicate: &str, value: &Value, confidence: i64, sources: Option<&[&str]>, tick: Tick) -> Option<bool> {
        let i = self.position(self.key_of(subject, predicate)?).ok()?;
        let (value, sources) = self.labels.write(|space| {
            let value = self.types.cell(self.rows[i].key.predicate(), value, space);
            let mut sources: Option<Vec<Label>> = sources.map(|said| said.iter().map(|s| space.intern(s)).collect());
            if let Some(sources) = &mut sources {
                sources.sort_unstable();
                sources.dedup();
            }
            (value, sources)
        });
        if let Some(said) = sources.filter(|said| *said != self.sides[i].sources) {
            Arc::make_mut(&mut Arc::make_mut(&mut self.sides)[i]).sources = said;
        }
        let row = &mut Arc::make_mut(&mut self.rows)[i];
        let changed = row.value != value;
        if changed {
            row.value = value;
            self.settled = false;
        }
        row.confidence = confidence;
        row.updated_tick = tick;
        row.inferred = false;
        row.placed = true;
        Some(changed)
    }

    /// Queries a belief; unknown facts remain `Value::Unknown` (never fabricated from world state).
    pub fn get(&self, subject: &str, predicate: &str) -> Value {
        match self.key_of(subject, predicate).and_then(|key| self.row(key)) {
            Some(row) => row.value.value_or_unknown(&self.labels.read()),
            None => Value::Unknown,
        }
    }

    /// Whether the actor believes `subject.predicate` is exactly `want`. An unknown belief satisfies nothing. Adds no
    /// name: for a caller with a condition in text.
    pub fn holds(&self, subject: &str, predicate: &str, want: &Value) -> bool {
        let space = self.labels.read();
        let (Some(subject), Some(predicate)) = (space.find(subject), space.find(predicate)) else { return false };
        match self.row(FactKey::new(subject, predicate)) {
            Some(row) if row.value != Cell::Unknown => self.types.find_cell(predicate, want, &space).as_ref() == Some(&row.value),
            _ => false,
        }
    }

    /// The row at `i` as the text form of a belief.
    fn belief_at(&self, i: usize, space: &LabelSpace) -> Belief {
        let (row, side) = (&self.rows[i], &self.sides[i]);
        Belief {
            subject: space.name(row.key.subject()).to_string(),
            predicate: space.name(row.key.predicate()).to_string(),
            value: row.value.value_or_unknown(space),
            confidence: row.confidence,
            sources: side.sources.iter().map(|s| space.name(*s).to_string()).collect(),
            updated_tick: row.updated_tick,
            expiry_tick: row.expiry_tick,
            inferred: row.inferred,
            evidence: side.evidence.clone(),
            placed: row.placed,
        }
    }

    /// What the agent believes of `subject`'s `predicate`, when it holds such a belief.
    pub fn belief(&self, subject: &str, predicate: &str) -> Option<Belief> {
        let i = self.position(self.key_of(subject, predicate)?).ok()?;
        Some(self.belief_at(i, &self.labels.read()))
    }

    /// As [`belief`](Self::belief), of a fact by its key.
    pub fn belief_of(&self, key: FactKey) -> Option<Belief> {
        let i = self.position(key).ok()?;
        Some(self.belief_at(i, &self.labels.read()))
    }

    /// Who the belief about `key` was learned from, when one is held.
    pub(crate) fn sources_of(&self, key: FactKey) -> Option<&[Label]> {
        let i = self.position(key).ok()?;
        Some(&self.sides[i].sources)
    }

    pub fn contains(&self, subject: &str, predicate: &str) -> bool {
        self.key_of(subject, predicate).is_some_and(|key| self.position(key).is_ok())
    }

    /// The places of the rows in canonical order: by the subject's text, then the predicate's.
    fn canonical(&self, space: &LabelSpace) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by_key(|i| (space.rank(self.rows[*i].key.subject()), space.rank(self.rows[*i].key.predicate())));
        order
    }

    /// Every belief, in canonical order.
    pub fn beliefs(&self) -> Vec<Belief> {
        let space = self.labels.read();
        self.canonical(&space).into_iter().map(|i| self.belief_at(i, &space)).collect()
    }

    /// Holds `belief` as given, in place of whatever was held of the same fact.
    pub fn put(&mut self, belief: Belief) {
        let (row, side) = self.labels.write(|space| {
            let predicate = space.intern(&belief.predicate);
            let mut sources: Vec<Label> = belief.sources.iter().map(|s| space.intern(s)).collect();
            sources.sort_unstable();
            sources.dedup();
            let row = FactRow {
                key: FactKey::new(space.intern(&belief.subject), predicate),
                value: self.types.cell(predicate, &belief.value, space),
                confidence: belief.confidence,
                updated_tick: belief.updated_tick,
                expiry_tick: belief.expiry_tick,
                inferred: belief.inferred,
                placed: belief.placed,
            };
            (row, Side { sources, evidence: belief.evidence })
        });
        self.write_row(self.position(row.key), row, side);
    }

    /// Changes the belief held of `subject.predicate` with `change`; whether there was one.
    pub fn update(&mut self, subject: &str, predicate: &str, change: impl FnOnce(&mut Belief)) -> bool {
        let Some(mut belief) = self.belief(subject, predicate) else { return false };
        change(&mut belief);
        if belief.subject != subject || belief.predicate != predicate {
            self.forget(subject, predicate);
        }
        self.put(belief);
        true
    }

    /// Drops the belief held of `subject.predicate`; whether there was one.
    pub fn forget(&mut self, subject: &str, predicate: &str) -> bool {
        match self.key_of(subject, predicate) {
            Some(key) => self.forget_key(key),
            None => false,
        }
    }

    pub fn forget_key(&mut self, key: FactKey) -> bool {
        match self.position(key) {
            Ok(i) => {
                self.erase(i);
                true
            }
            Err(_) => false,
        }
    }

    pub fn confidence(&self, subject: &str, predicate: &str) -> i64 {
        self.key_of(subject, predicate).and_then(|key| self.row(key)).map_or(0, |r| r.confidence)
    }

    /// One tick of fading (spec 8): removes expired beliefs, lowers the confidence of each observed belief by what
    /// `fading` says of its predicate when a step of it falls on this tick, and forgets a belief that falls to its
    /// floor. Returns the keys that were removed, so plans resting on them can be invalidated. Inferred beliefs are
    /// left alone (they stand on their premises), and so is a belief confirmed this tick.
    pub fn fade_by(&mut self, tick: Tick, mut fading: impl FnMut(Label) -> Option<Fading>) -> Vec<FactKey> {
        let mut gone = Vec::new();
        let mut i = 0;
        while i < self.rows.len() {
            let row = &self.rows[i];
            let mut forget = row.expiry_tick.is_some_and(|exp| tick >= exp);
            if !forget && !row.inferred && row.updated_tick < tick {
                if let Some(f) = fading(row.key.predicate()).filter(|f| f.steps_at(row.updated_tick, tick)) {
                    let left = (row.confidence - f.per_tick).max(0);
                    if left <= f.forget_at.max(0) {
                        forget = true;
                    } else if left != row.confidence {
                        let row = &mut Arc::make_mut(&mut self.rows)[i];
                        row.confidence = left;
                        row.placed = false;
                    }
                }
            }
            if forget {
                gone.push(self.rows[i].key);
                self.erase(i);
            } else {
                i += 1;
            }
        }
        gone
    }

    /// The first tick after `now` at which [`fade_by`](Self::fade_by) would change a belief held, as they stand: one
    /// expires, or one that was observed loses a step. None when none ever would. On every tick before it `fade_by`
    /// does nothing.
    pub fn next_fade(&self, now: Tick, mut fading: impl FnMut(Label) -> Option<Fading>) -> Option<Tick> {
        let soonest = now.saturating_add(1);
        let mut next: Option<Tick> = None;
        for row in self.rows.iter() {
            let expires = row.expiry_tick.map(|at| at.max(soonest));
            let steps = if row.inferred { None } else { fading(row.key.predicate()).and_then(|f| f.next_step(row.updated_tick, now)) };
            for at in [expires, steps].into_iter().flatten() {
                if at <= soonest {
                    return Some(soonest);
                }
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }
        next
    }

    /// [`fade_by`](Self::fade_by) for an agent of `archetype` under `rules`, the most specific rule governing each
    /// belief. Returns the fact keys (`subject.predicate`) that were removed, in canonical order.
    pub fn fade(&mut self, tick: Tick, archetype: &str, rules: &[BeliefDecayRule]) -> Vec<String> {
        let labels = self.labels.clone();
        let space = labels.read();
        let mut gone = self.fade_by(tick, |predicate| BeliefDecayRule::select(rules, archetype, space.name(predicate)).map(BeliefDecayRule::fading));
        gone.sort_by_key(|key| (space.rank(key.subject()), space.rank(key.predicate())));
        gone.into_iter().map(|key| format!("{}.{}", space.name(key.subject()), space.name(key.predicate()))).collect()
    }

    /// Evaluates inference rules once per tick, recording provenance (`infer:<rule_id>`)
    /// so cyclic inference cannot inflate confidence without new evidence (spec 8). Returns the places in `rules` of
    /// those that formed or changed a belief this tick, in rule order: what an owner of the beliefs elsewhere is told
    /// (addendum A6.2: inference proposes belief updates with provenance).
    pub fn infer(&mut self, tick: Tick, rules: &[CompiledInference]) -> Vec<usize> {
        let mut fired = Vec::new();
        'rules: for (n, r) in rules.iter().enumerate() {
            let mut min_conf = 1000i64;
            for premise in &r.premises {
                let Some((key, expected)) = premise else { continue 'rules };
                match self.row(*key) {
                    Some(row) if row.value == *expected => min_conf = min_conf.min(row.confidence),
                    _ => continue 'rules,
                }
            }
            let derived_conf = (min_conf * r.confidence_factor.clamp(0, 1000) / 1000).clamp(0, 1000);
            match self.position(r.output) {
                Ok(i) => {
                    match self.sides[i].sources.binary_search(&r.provenance) {
                        // Already inferred from this rule: do not inflate confidence cyclically.
                        Ok(_) => {}
                        Err(at) if self.rows[i].value == r.output_value => {
                            Arc::make_mut(&mut Arc::make_mut(&mut self.sides)[i]).sources.insert(at, r.provenance);
                            let row = &mut Arc::make_mut(&mut self.rows)[i];
                            row.confidence = row.confidence.max(derived_conf);
                            row.updated_tick = tick;
                            row.placed = false;
                            fired.push(n);
                        }
                        Err(_) => {}
                    }
                }
                Err(at) => {
                    fired.push(n);
                    // The events behind the premises, in premise order, each once.
                    let mut premise_events: Vec<Value> = Vec::new();
                    let mut cite = |id: &Value| {
                        if id.as_str().is_some_and(|s| !s.is_empty()) && !premise_events.contains(id) {
                            premise_events.push(id.clone());
                        }
                    };
                    for (key, _) in r.premises.iter().flatten() {
                        let evidence = self.evidence(*key);
                        for field in ["event", "event_id"] {
                            evidence.get(field).into_iter().for_each(&mut cite);
                        }
                        evidence.get("cause_events").and_then(Value::as_list).into_iter().flatten().for_each(&mut cite);
                    }
                    let provenance = self.labels.name(r.provenance);
                    let mut evidence = BTreeMap::from([("inferred_by".into(), Value::from(&*provenance))]);
                    if !premise_events.is_empty() {
                        evidence.insert("cause_events".into(), Value::List(premise_events));
                    }
                    let row = FactRow { key: r.output, value: r.output_value.clone(), confidence: derived_conf, updated_tick: tick, expiry_tick: None, inferred: true, placed: false };
                    self.write_row(Err(at), row, Side { sources: vec![r.provenance], evidence: Value::Map(evidence.into()) });
                }
            }
        }
        fired
    }

    /// [`infer`](Self::infer) with rules in text: the rules that fired, in rule order.
    pub fn apply_inferences<'a>(&mut self, tick: Tick, rules: &'a [InferenceRule]) -> Vec<&'a InferenceRule> {
        let compiled: Vec<CompiledInference> = self.labels.write(|space| rules.iter().map(|r| r.compile(&self.types, space)).collect());
        self.infer(tick, &compiled).into_iter().map(|n| &rules[n]).collect()
    }

    /// Every episode, oldest first.
    pub fn episodes(&self) -> Vec<Observation> {
        let space = self.labels.read();
        self.episodes.iter().map(|o| o.to_observation(&space)).collect()
    }

    pub fn episode_count(&self) -> usize {
        self.episodes.len()
    }

    /// What the agent remembers about `subject.predicate`: each episode, oldest first, as data.
    pub fn recall(&self, subject: &str, predicate: &str) -> Vec<Value> {
        let Some(key) = self.key_of(subject, predicate) else { return Vec::new() };
        let space = self.labels.read();
        self.episodes.iter().filter(|e| e.key() == key).map(|o| o.to_observation(&space).to_value()).collect()
    }

    /// Everything the agent remembers about `subject`, whatever the predicate, oldest first.
    pub fn recall_about(&self, subject: &str) -> Vec<Value> {
        let space = self.labels.read();
        let Some(subject) = space.find(subject) else { return Vec::new() };
        self.episodes.iter().filter(|e| e.subject == subject).map(|o| o.to_observation(&space).to_value()).collect()
    }

    /// The subjects of which a belief about `predicate` is held (holding exactly `equals`, if given). An unknown
    /// value never counts as a candidate. In key order: put them in canonical order where the order matters.
    pub fn subjects_holding<'a>(&'a self, predicate: Label, equals: Option<&'a Cell>) -> impl Iterator<Item = Label> + 'a {
        self.rows
            .iter()
            .filter(move |row| row.key.predicate() == predicate && row.value != Cell::Unknown && equals.map_or(true, |e| row.value == *e))
            .map(|row| row.key.subject())
    }

    /// Subjects for which a belief about `predicate` is held (with exactly `equals`, if given), in canonical order.
    /// An unknown value never counts as a candidate.
    pub fn subjects_with(&self, predicate: &str, equals: Option<&Value>) -> Vec<String> {
        let space = self.labels.read();
        let Some(predicate) = space.find(predicate) else { return Vec::new() };
        let equals = match equals {
            None => None,
            Some(value) => match self.types.find_cell(predicate, value, &space) {
                Some(cell) => Some(cell),
                None => return Vec::new(),
            },
        };
        let mut subjects: Vec<Label> = self.subjects_holding(predicate, equals.as_ref()).collect();
        subjects.sort_by_key(|s| space.rank(*s));
        subjects.into_iter().map(|s| space.name(s).to_string()).collect()
    }

    /// Every belief the agent holds about `subject`, cited as `cite` does, in canonical order.
    pub fn cite_all(&self, subject: &str) -> Vec<Value> {
        let space = self.labels.read();
        let Some(subject) = space.find(subject) else { return Vec::new() };
        self.canonical(&space).into_iter().filter(|i| self.rows[*i].key.subject() == subject).map(|i| self.cite_at(i, &space)).collect()
    }

    fn cite_at(&self, i: usize, space: &LabelSpace) -> Value {
        let row = &self.rows[i];
        cited_value(&format!("{}.{}", space.name(row.key.subject()), space.name(row.key.predicate())), Some((row, &self.sides[i])), space)
    }

    /// What a citation of the fact about `key` is made from, as the belief stands now: kept by what decides, and
    /// turned into the citation ([`cited_value`]) only where an explanation is read.
    pub(crate) fn cite_parts(&self, key: FactKey) -> Option<(FactRow, Arc<Side>)> {
        self.position(key).ok().map(|i| (self.rows[i].clone(), self.sides[i].clone()))
    }

    /// A belief as an explanation cites it: `subject.predicate`, value, confidence, tick and evidence. An unheld
    /// belief is cited as unknown, so an explanation can say the actor did not know.
    pub fn cite(&self, key: &str) -> Value {
        let found = key.rsplit_once('.').and_then(|(s, p)| self.key_of(s, p)).and_then(|k| self.position(k).ok());
        match found {
            Some(i) => {
                let mut cited = self.cite_at(i, &self.labels.read());
                if let Value::Map(m) = &mut cited {
                    m.insert("belief".into(), key.into());
                }
                cited
            }
            None => Value::map([("belief", key.into()), ("value", Value::Unknown)]),
        }
    }

    /// As [`cite`](Self::cite), of a fact by its key.
    pub fn cite_key(&self, key: FactKey) -> Value {
        let space = self.labels.read();
        match self.position(key) {
            Ok(i) => self.cite_at(i, &space),
            Err(_) => Value::map([("belief", format!("{}.{}", space.name(key.subject()), space.name(key.predicate())).into()), ("value", Value::Unknown)]),
        }
    }

    /// The beliefs as a flat symbolic map (`subject.predicate -> value`): the text form of a planning state.
    pub fn to_symbolic_state(&self) -> BTreeMap<nexus::Text, Value> {
        let space = self.labels.read();
        self.rows
            .iter()
            .map(|row| (nexus::Text::joined(&[space.name(row.key.subject()), ".", space.name(row.key.predicate())]), row.value.value_or_unknown(&space)))
            .collect()
    }

    pub fn to_value(&self) -> Value {
        let space = self.labels.read();
        let mut m = BTreeMap::new();
        m.insert("beliefs".into(), Value::List(self.canonical(&space).into_iter().map(|i| self.belief_at(i, &space).to_value()).collect()));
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
            m.insert("episodes".into(), Value::List(self.episodes.iter().map(|o| o.to_observation(&space).to_value()).collect()));
        }
        Value::Map(m.into())
    }

    /// Reads a store `to_value` wrote, into a label space of its own.
    pub fn from_value(v: &Value) -> Self {
        BeliefStore::from_value_in(v, Labels::new(LabelSpace::new()), Arc::new(FactTypes::default()))
    }

    /// Reads a store `to_value` wrote, its names made labels of `labels`.
    pub fn from_value_in(v: &Value, labels: Labels, types: Arc<FactTypes>) -> Self {
        let mut bs = BeliefStore::in_space(labels, types, v.get("max_episodes").and_then(Value::as_int).map_or(64, |n| n.max(1) as usize));
        for e in v.get("episodes").and_then(Value::as_list).into_iter().flatten() {
            if let Some(obs) = Observation::from_value(e) {
                let obs = bs.obs_of(&obs);
                bs.observe_memory(obs.into());
            }
        }
        for item in v.get("beliefs").and_then(Value::as_list).into_iter().flatten() {
            if let Some(belief) = Belief::from_value(item) {
                bs.put(belief);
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

    /// The observations this rule produces for one event. `visible` is the set of agents the event may reach.
    pub fn observe(&self, event_type: &str, subject: &str, payload: &Value, visible: &[String], tick: Tick, source: &str) -> Vec<Observation> {
        self.observe_event("", event_type, subject, payload, visible, tick, source)
    }

    /// As [`observe`](Self::observe), of the event `event_id` (none when empty), which each observation cites.
    pub(crate) fn observe_event(&self, event_id: &str, event_type: &str, subject: &str, payload: &Value, visible: &[String], tick: Tick, source: &str) -> Vec<Observation> {
        if self.event_type != "*" && self.event_type != event_type {
            return Vec::new();
        }
        let seen = self.see(event_id, event_type, subject, || visible.to_vec(), |id| visible.iter().any(|v| v == id).then(|| id.to_string()), tick,
            |_,path| path.split('.').try_fold(payload, |cur, seg| cur.get(seg)).cloned());
        let Some(seen) = seen else { return Vec::new() };
        seen.recipients
            .iter()
            .map(|r| Observation {
                recipient: r.clone(),
                subject: seen.subject.clone(),
                predicate: seen.predicate.clone(),
                value: seen.value.clone(),
                tick,
                source: source.to_string(),
                confidence: seen.confidence,
                expiry_tick: seen.expiry_tick,
                evidence: seen.evidence.clone(),
            })
            .collect()
    }

    /// What the rule makes of one event: what is learned, once, and who learns it. None when the rule does not
    /// apply or reaches nobody. `audience` is everyone the event may reach, asked for only when the rule tells
    /// them all; `named` is the recipient an id in the payload names, when the event may reach it. `field` reads
    /// operand `n` of the rule (the subject, predicate, value, confidence, recipients, then each evidence field).
    pub(crate) fn see<R>(&self, event_id: &str, event_type: &str, subject: &str,
        audience: impl FnOnce() -> Vec<R>, named: impl Fn(&str) -> Option<R>,
        tick: Tick, field: impl Fn(usize,&str)->Option<Value>) -> Option<Seen<R>> {
        let read = |n, src: &PerceptionSource| match src {
            PerceptionSource::EventSubject => Some(subject.into()),
            PerceptionSource::Literal(v) => Some(v.clone()),
            PerceptionSource::Payload(path) => field(n,path),
        };
        let (Some(subj), Some(value)) = (read(0, &self.subject), read(2, &self.value)) else {
            return None;
        };
        let subj = subj.as_str().map(str::to_string)?;
        let predicate = read(1, &self.predicate).and_then(|p| p.as_str().map(str::to_string))?;
        let confidence = self
            .confidence_from
            .as_ref()
            .and_then(|path| field(3,path))
            .and_then(|v| v.as_int())
            .unwrap_or(self.confidence);
        let recipients: Vec<R> = match &self.recipients {
            PerceptionRecipients::Visible => audience(),
            PerceptionRecipients::Payload(path) => match field(4, path) {
                Some(Value::Str(s)) => named(&s).into_iter().collect(),
                Some(Value::List(l)) => l.iter().filter_map(Value::as_str).filter_map(|id| named(id)).collect(),
                _ => Vec::new(),
            },
        };
        if recipients.is_empty() { return None; }
        let mut evidence = BTreeMap::from([("event_type".into(), Value::from(event_type)), ("rule".into(), Value::from(self.id.as_str()))]);
        for (i,path) in self.evidence_fields.iter().enumerate() {
            if let Some(v) = field(5+i,path) {
                evidence.insert(path.into(), v);
            }
        }
        if !event_id.is_empty() {
            evidence.entry("event".into()).or_insert_with(|| event_id.into());
        }
        Some(Seen {
            subject: subj,
            predicate,
            value,
            confidence: confidence.clamp(0, 1000),
            expiry_tick: self.expires_after.map(|e| tick + e),
            evidence: Value::Map(evidence.into()),
            recipients,
        })
    }
}

/// What a perception rule makes of one event ([`PerceptionRule::see`]): one thing learned, and each recipient of it.
pub(crate) struct Seen<R> {
    pub subject: String,
    pub predicate: String,
    pub value: Value,
    pub confidence: i64,
    pub expiry_tick: Option<Tick>,
    pub evidence: Value,
    pub recipients: Vec<R>,
}
