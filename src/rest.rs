//! The actors at rest (work package ANIMUS-WP2): whom the tick visits, and what a stored need is true for.
//!
//! ANIMUS 9.1: "For linear needs, calculate the next threshold-crossing time instead of evaluating every tick."
//! ANIMUS 13: a queue of due work. The tick's visit covers only the ids in `awake`; every other active actor is
//! at rest, and its stored needs are behind by the ticks since it was last brought up to date, corrected by
//! arithmetic ([`AnimusKernel::settle`], 3.4 of the work package) when anything touches it. A stored belief is
//! never behind: an actor whose beliefs fade or expire rests only until the first tick that changes one of them,
//! and is in that tick's visit ([`Rest::until`]).
//!
//! Nothing here is saved, hashed or exported. A restore builds it again: every actor awake, `swept` at the
//! restored tick ([`AnimusKernel::rebuild_rest`]). A prepared transaction captures it with the rest of the
//! cycle and an abort puts it back.

use crate::beliefs::{BeliefDecayRule, BeliefStore, Fading, InferenceRule};
use crate::motivation::NeedRule;
use crate::types::{AgentLifecycle, AgentRecord};
use crate::subjects::Subjects;
use nexus::Tick;
use std::borrow::Cow;

/// Whom the next visit covers, and what the stored needs of the others are true for (section 3.3 of the work
/// package). The invariant: every actor in `agents` whose lifecycle is `Active` is in `awake`, or has an
/// entry in `needs_as_of`, never both; an actor that is not `Active` is in neither.
#[derive(Clone, Debug)]
pub(crate) struct Rest {
    /// The ids the next visit covers, in id order.
    pub(crate) awake: Subjects<()>,
    /// For each active actor NOT in `awake`: the tick its stored needs are true for.
    pub(crate) needs_as_of: Subjects<Tick>,
    /// For each actor at rest that holds a belief something will happen to: the tick it has to be awake for.
    pub(crate) until: nexus::KeyMap<nexus::Label, Tick>,
    /// The same, by the tick: (tick, actor's label). The visit reads who is due from the front of it.
    pub(crate) due: std::collections::BTreeSet<(Tick, u32)>,
    /// The last tick whose visit is finished.
    pub(crate) swept: Tick,
    /// During a visit: the id the walk has reached. None outside a visit.
    pub(crate) walk_at: Option<String>,
    /// The rules as of the last visit.
    pub(crate) rules_seen: (Vec<NeedRule>, Vec<InferenceRule>, Vec<BeliefDecayRule>),
    /// No need is named by two rules in `rules_seen.0`. While this is false no actor may rest, so the closed
    /// form of 3.4 is never used with two rules on one need.
    pub(crate) closed_form: bool,
    /// `rules_seen.1` in labels, in the same order.
    pub(crate) inferences: Vec<crate::beliefs::CompiledInference>,
    /// `rules_seen.2` as a table: how a predicate fades for an archetype.
    pub(crate) decay: DecayTable,
}

impl Rest {
    /// Nobody awake and nobody at rest, the subjects named in `labels`.
    pub(crate) fn new(labels: nexus::Labels) -> Self {
        Rest {
            awake: Subjects::new(labels.clone()),
            needs_as_of: Subjects::new(labels),
            until: Default::default(),
            due: Default::default(),
            swept: 0,
            walk_at: None,
            rules_seen: (Vec::new(), Vec::new(), Vec::new()),
            closed_form: true,
            inferences: Vec::new(),
            decay: DecayTable::default(),
        }
    }

    /// The actor is at rest no longer, or is to be filed anew: it is due at no tick.
    fn not_due(&mut self, actor: nexus::Label) {
        if let Some(tick) = self.until.remove(&actor) {
            self.due.remove(&(tick, actor.raw()));
        }
    }

    /// The actor, going to rest, has to be awake for `tick`.
    fn due_at(&mut self, actor: nexus::Label, tick: Tick) {
        self.not_due(actor);
        self.until.insert(actor, tick);
        self.due.insert((tick, actor.raw()));
    }

    /// Takes out and answers one actor that has to be awake for `now`.
    fn take_due(&mut self, now: Tick) -> Option<nexus::Label> {
        let first = *self.due.first().filter(|(tick, _)| *tick <= now)?;
        let actor = nexus::Label::from_raw(first.1);
        self.not_due(actor);
        Some(actor)
    }
}

/// How many ticks off the next change to an actor's beliefs has to be for it to rest until then. To lay an actor down
/// and wake it again costs about three visits, so one that is due sooner stays awake. A matter of speed only.
const WORTH_RESTING: Tick = 4;

/// Whether any need is named by two of the rules.
fn closed_form_of(rules: &[NeedRule]) -> bool {
    let mut named: Vec<&str> = rules.iter().map(|r| r.need.as_str()).collect();
    named.sort_unstable();
    named.dedup();
    named.len() == rules.len()
}

/// 3.4: one actor's needs over `k` elapsed ticks, exact when no need is named by two rules. One real call of
/// today's rule (`apply(a, 1)`, with its clamp to `0..=1000` and its refusal on overflow), then the closed
/// form for the remaining `k - 1`, computed in `i128` and clamped. A need without a value, or outside
/// `0..=1000` after the real call, is left alone: the same call would refuse or repeat the same result on
/// every later tick.
fn apply_needs_over(a: &mut AgentRecord, rules: &[NeedRule], k: Tick) {
    for rule in rules {
        rule.apply(a, 1);
        if k > 1 {
            if let Some(v) = a.needs.get(&rule.need).copied() {
                if (0..=1000).contains(&v) {
                    let total = v as i128 + rule.rate_per_tick as i128 * (k - 1) as i128;
                    let clamped = total.clamp(0, 1000) as i64;
                    a.needs.insert(rule.need.clone(), clamped);
                }
            }
        }
    }
}

/// Which tick the stored needs a `settle` of `id` now would bring them to: one past `swept` when a visit
/// is under way and has already passed this id (its one tick of the running tick is done), else `swept`.
fn through_of(rest: &Rest, id: &str) -> Tick {
    match &rest.walk_at {
        Some(at) if id <= at.as_str() => rest.swept + 1,
        _ => rest.swept,
    }
}

impl AnimusKernel {
    /// Brings the stored needs of `id` up to date when they are behind (3.3). Reads no other actor.
    fn settle(&mut self, id: &str) {
        let through = through_of(&self.rest, id);
        let Some(t) = self.rest.needs_as_of.get(id).copied() else { return };
        if t >= through {
            return;
        }
        let elapsed = through - t;
        if let Some(a) = self.agents.get_mut(id) {
            apply_needs_over(a, &self.rest.rules_seen.0, elapsed);
        }
        if let Some(entry) = self.rest.needs_as_of.get_mut(id) {
            *entry = through;
        }
    }

    /// Pulls `id` into the next visit: its stored needs are brought up to date, and it leaves the resting
    /// set. An id that names no actor does nothing.
    pub(crate) fn wake_at(&mut self, actor: nexus::Label) {
        if self.rest.awake.has(actor) || !self.agents.has(actor) {
            return;
        }
        let id = self.labels.name(actor);
        self.wake(&id);
    }

    /// As [`wake_at`](Self::wake_at), of the actor by its id.
    pub(crate) fn wake(&mut self, id: &str) {
        // Already awake: by the invariant of `Rest` it has no entry in `needs_as_of`, so there is nothing to
        // settle, to remove or to insert.
        if self.rest.awake.contains_key(id) {
            return;
        }
        if !self.agents.contains_key(id) {
            return;
        }
        self.settle(id);
        self.rest.needs_as_of.remove(id);
        if let Some(actor) = self.agents.label_of(id) {
            self.rest.not_due(actor);
        }
        self.rest.awake.insert(id.to_string(), ());
    }

    /// Pulls every actor into the next visit.
    pub(crate) fn wake_all(&mut self) {
        let ids: Vec<String> = self.agents.iter().map(|(k, _)| k.clone()).collect();
        for id in ids {
            self.wake(&id);
        }
    }

    /// Brings every stored need up to now. A host that reads or writes the actors between steps without the
    /// public fields calls this; `step` does it around the ticks when the host has not promised otherwise.
    pub fn settle_all(&mut self) {
        let ids: Vec<String> = self.rest.needs_as_of.iter().map(|(k, _)| k.clone()).collect();
        for id in ids {
            self.settle(&id);
        }
    }

    /// The actor's record as it stands now: as stored, or a copy with its needs brought up to date when they
    /// are behind. Changes nothing.
    pub(crate) fn settled_agent(&self, id: &str) -> Option<Cow<'_, AgentRecord>> {
        let stored = self.agents.get(id)?;
        let Some(t) = self.rest.needs_as_of.get(id).copied() else { return Some(Cow::Borrowed(stored)) };
        let through = through_of(&self.rest, id);
        if t >= through {
            return Some(Cow::Borrowed(stored));
        }
        let mut copy = stored.clone();
        let rules = self.rest.rules_seen.0.clone();
        apply_needs_over(&mut copy, &rules, through - t);
        Some(Cow::Owned(copy))
    }

    /// The value of one need now (3.5 point 3): what the actor's record would say with its needs settled.
    pub fn need(&self, agent_id: &str, need: &str) -> Option<i64> {
        self.settled_agent(agent_id).and_then(|a| a.needs.get(need).copied())
    }

    /// The actor's record, writable: it is pulled into the next visit first, so a write it receives is not
    /// worked out over later.
    pub fn agent_mut(&mut self, agent_id: &str) -> Option<&mut AgentRecord> {
        self.wake(agent_id);
        self.agents.get_mut(agent_id)
    }

    /// The actor's belief store, writable: the actor is pulled into the next visit first.
    pub fn beliefs_mut(&mut self, agent_id: &str) -> Option<&mut BeliefStore> {
        self.wake(agent_id);
        self.beliefs.get_mut(agent_id)
    }

    /// How many active actors the next visit will not cover: they are at rest.
    pub fn asleep(&self) -> usize {
        self.agents
            .iter()
            .filter(|(id, a)| a.lifecycle == AgentLifecycle::Active && !self.rest.awake.contains_key(id.as_str()))
            .count()
    }

    /// Takes the rules in when they have changed since the last visit: what is behind is settled with the old
    /// rules, every actor is pulled into the next visit, and the new rules are kept.
    pub(crate) fn sync_rules(&mut self) {
        let seen = &self.rest.rules_seen;
        if seen.0 == self.need_rules && seen.1 == self.inference_rules && seen.2 == self.belief_decay {
            return;
        }
        self.settle_all();
        self.wake_all();
        let closed_form = closed_form_of(&self.need_rules);
        self.rest.rules_seen = (self.need_rules.clone(), self.inference_rules.clone(), self.belief_decay.clone());
        self.rest.closed_form = closed_form;
        self.compile_rules();
    }

    /// The inference and decay rules in labels: done when the rules change, never where they are run.
    fn compile_rules(&mut self) {
        let (types, inference, decay) = (&self.fact_types, &self.inference_rules, &self.belief_decay);
        let (inferences, decay) = self.labels.write(|space| (inference.iter().map(|r| r.compile(types, space)).collect(), DecayTable::compile(decay, space)));
        self.rest.inferences = inferences;
        self.rest.decay = decay;
    }

    /// The tick's visit (3.6): walks `awake` in key order with a cursor, not a list made beforehand, so an
    /// actor woken during the walk is visited this tick when its id is still ahead, and otherwise its settle
    /// counts this tick. Each id gets today's loop body unchanged. An id that names nobody, or a nobody active,
    /// leaves both maps. After the walk, the visit is over and `swept` names this tick.
    pub(crate) fn visit(&mut self, now: Tick, beliefs_world: &Option<String>) {
        // Whoever rested until a belief of its own fades or expires at this tick is in this visit.
        while let Some(actor) = self.rest.take_due(now) {
            self.wake_at(actor);
        }
        let mut done: Option<String> = None;
        loop {
            let next = self.rest.awake.next_after(done.as_deref()).cloned();
            let Some(id) = next else { break };
            // Named before anything is done for it: a settle while the walk is here knows how far it came.
            self.rest.walk_at = Some(id.clone());
            let active = self.agents.get(&id).is_some_and(|a| a.lifecycle == AgentLifecycle::Active);
            if !active {
                // Gone, or not active: it leaves both maps (3.3: an actor that is not Active is in neither).
                // The wake discipline has brought it here if anything touched it on the way out.
                self.rest.awake.remove(&id);
                self.rest.needs_as_of.remove(&id);
                done = Some(id);
                continue;
            }
            // -- today's loop body, unchanged, for this one actor --
            let archetype = self.agents.get(&id).and_then(|a| self.labels.find(&a.archetype)).unwrap_or(nexus::Label::NONE);
            let decay = &self.rest.decay;
            let mut inferred: Vec<(String, String, String)> = Vec::new();
            if let Some(bs) = self.beliefs.get_mut(&id) {
                // Fading is the kernel's own working state (spec 8) and is not put to the world: the world's
                // record keeps the last confidence committed for the belief.
                let gone = if decay.is_empty() && !bs.rows().iter().any(|row| row.expiry_tick.is_some()) { Vec::new() } else { bs.fade_by(now, |predicate| decay.fading(archetype, predicate)) };
                inferred = bs
                    .infer(now, &self.rest.inferences)
                    .into_iter()
                    .map(|n| &self.inference_rules[n])
                    .map(|r| (r.id.clone(), r.output_subject.clone(), r.output_predicate.clone()))
                    .collect();
                if !gone.is_empty() {
                    if let Some(holder) = self.labels.find(&id) {
                        for key in &gone {
                            self.plans.fact_changed(holder, *key);
                        }
                    }
                }
            }
            if beliefs_world.is_some() {
                // What a rule formed or changed goes to the world as the actor's belief, with the rule as its
                // source (addendum A6.2: inference proposes belief updates with provenance).
                for (rule, subject, predicate) in &inferred {
                    let formed = self.beliefs.get(&id).and_then(|bs| bs.belief(subject, predicate)).map(|b| (b.value.clone(), b.confidence));
                    if let (Some((value, confidence)), Some(actor)) = (formed, self.agents.label_of(&id)) {
                        let told = crate::beliefs::Observation {
                            recipient: id.clone(),
                            subject: subject.clone(),
                            predicate: predicate.clone(),
                            value,
                            tick: now,
                            source: rule.clone(),
                            confidence,
                            expiry_tick: None,
                            evidence: nexus::Value::map([("channel", "inference".into())]),
                        };
                        let told = self.obs_in(&told);
                        self.offer_belief(actor, &nexus::Shared::new(told), false);
                    }
                }
            }
            if let Some(a) = self.agents.get_mut(&id) {
                for rule in &self.need_rules {
                    rule.apply(a, 1);
                }
            }
            // -- end of the loop body --
            // The actor may rest (3.6): the rules work needs ahead, the rules inferred nothing this tick, and no
            // belief of its own expires or fades in the next few. Then this tick was its last visit until something
            // touches it or a belief of its own is due, and its stored needs are true for this one.
            if self.rest.closed_form && inferred.is_empty() {
                let next = self.beliefs.get(&id).and_then(|bs| bs.next_fade(now, |predicate| self.rest.decay.fading(archetype, predicate)));
                let rests = match next {
                    None => true,
                    Some(tick) if tick < now + WORTH_RESTING => false,
                    Some(tick) => self.agents.label_of(&id).map(|actor| self.rest.due_at(actor, tick)).is_some(),
                };
                if rests {
                    self.rest.awake.remove(&id);
                    self.rest.needs_as_of.insert(id.clone(), now);
                }
            }
            done = Some(id);
        }
        self.rest.walk_at = None;
        self.rest.swept = now;
    }

    /// Builds the resting state again after a restore (3.7): every actor awake, nothing behind, `swept` at the
    /// restored tick, the rules as they now stand. A snapshot holds settled needs (3.5 point 3), so nothing is
    /// lost.
    pub(crate) fn rebuild_rest(&mut self) {
        let mut rest = Rest::new(self.labels.clone());
        rest.swept = self.tick();
        rest.rules_seen = (self.need_rules.clone(), self.inference_rules.clone(), self.belief_decay.clone());
        rest.closed_form = closed_form_of(&self.need_rules);
        let ids: Vec<String> = self.agents.iter().map(|(k, _)| k.clone()).collect();
        for id in ids {
            rest.awake.insert(id, ());
        }
        self.rest = rest;
        self.compile_rules();
    }
}

use crate::kernel::{AnimusKernel, Embodied};

/// How beliefs fade, as a table (spec 8): what [`BeliefDecayRule::select`] answers, found by key. The most specific
/// rule governs: archetype and predicate, then predicate alone, then archetype alone, then every belief. Of two
/// rules as specific, the first listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DecayTable {
    both: nexus::KeyMap<(nexus::Label, nexus::Label), Fading>,
    predicate: nexus::KeyMap<nexus::Label, Fading>,
    archetype: nexus::KeyMap<nexus::Label, Fading>,
    any: Option<Fading>,
}

impl DecayTable {
    pub(crate) fn compile(rules: &[BeliefDecayRule], space: &mut nexus::LabelSpace) -> DecayTable {
        let mut table = DecayTable::default();
        for r in rules {
            let fading = r.fading();
            let archetype = r.archetype.as_deref().map(|a| space.intern(a));
            match (archetype, r.predicate.as_str()) {
                (Some(a), "*") => drop(table.archetype.entry(a).or_insert(fading)),
                (None, "*") => drop(table.any.get_or_insert(fading)),
                (Some(a), p) => drop(table.both.entry((a, space.intern(p))).or_insert(fading)),
                (None, p) => drop(table.predicate.entry(space.intern(p)).or_insert(fading)),
            }
        }
        table
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.both.is_empty() && self.predicate.is_empty() && self.archetype.is_empty() && self.any.is_none()
    }

    /// How a belief about `predicate` fades for an actor of `archetype`.
    pub(crate) fn fading(&self, archetype: nexus::Label, predicate: nexus::Label) -> Option<Fading> {
        if !self.both.is_empty() {
            if let Some(f) = self.both.get(&(archetype, predicate)) {
                return Some(*f);
            }
        }
        self.predicate.get(&predicate).or_else(|| self.archetype.get(&archetype)).copied().or(self.any)
    }
}

/// What the kernel keeps about its actors beside their rows, so that a tick finds the actors it concerns by a key
/// and never by looking at every actor:
///
/// - the queue of due decisions (spec 13: "a queue of due work"): each active actor under the tick its next decision
///   is due at. The tick reads who is due from the front of it;
/// - who the actors are in their worlds' words ([`Embodied`]): an event finds whom it concerns by the entity it names.
///
/// It follows the actor table by the table's log of written rows, so nothing that writes an actor has to know of
/// it; and it knows by the table's number when the table it sees is another (a transaction put back, a restore, a
/// log that ran over), and is then made again from every row. It is derived, and never saved.
#[derive(Default)]
pub(crate) struct ActorIndex {
    /// The number of the actor table this follows.
    serial: u64,
    /// (due tick, actor's label).
    by_tick: std::collections::BTreeSet<(Tick, u32)>,
    who: std::sync::Arc<Embodied>,
    /// What each actor is filed as: one lookup says whether a written row changed anything kept here.
    filed: nexus::KeyMap<nexus::Label, Filed>,
    /// Whether anything read the index since the tick last looked: an index nobody reads is not kept.
    asked: bool,
}

/// What the index holds of one actor.
struct Filed {
    /// The tick it is filed under in the queue, when it is active.
    due: Option<Tick>,
    /// The id the actor's row is kept under.
    key: String,
    agent_id: String,
    world_entity: Option<nexus::RecordRef>,
    granted: bool,
}

impl Filed {
    fn entity(&self) -> String {
        self.world_entity.as_ref().map(|r| format!("{}:{}", r.namespace, r.local_id)).unwrap_or_else(|| self.agent_id.clone())
    }
}

impl ActorIndex {
    /// Files the actor as its row stands now, or takes it out when it has none. A row written with nothing of what
    /// is kept here changed (the usual write: a need, a goal, a step) costs the one lookup.
    fn file(&mut self, agents: &Subjects<AgentRecord>, at: nexus::Label) {
        let row = agents.at(at);
        let due = row.filter(|a| a.lifecycle == AgentLifecycle::Active).map(|a| a.next_decision_tick);
        if let (Some(was), Some(a)) = (self.filed.get_mut(&at), row) {
            if was.granted != a.observer_policies.is_empty() && was.world_entity == a.world_entity && was.agent_id == a.agent_id {
                if was.due != due {
                    if let Some(tick) = was.due {
                        self.by_tick.remove(&(tick, at.raw()));
                    }
                    if let Some(tick) = due {
                        self.by_tick.insert((tick, at.raw()));
                    }
                    was.due = due;
                }
                return;
            }
        }
        let was = self.filed.remove(&at);
        let now = row.zip(agents.id_at(at)).map(|(a, key)| Filed { due, key: key.clone(), agent_id: a.agent_id.clone(), world_entity: a.world_entity.clone(), granted: !a.observer_policies.is_empty() });
        let who = std::sync::Arc::make_mut(&mut self.who);
        // The entities whose actor in a world may be another now.
        let mut touched: Vec<(String, String)> = Vec::new();
        if let Some(was) = &was {
            if let Some(tick) = was.due {
                self.by_tick.remove(&(tick, at.raw()));
            }
            let entity = was.entity();
            if let Some(list) = who.by_entity.get_mut(&entity) {
                if let Ok(i) = list.binary_search(&was.key) {
                    list.remove(i);
                }
                if list.is_empty() {
                    who.by_entity.remove(&entity);
                }
            }
            if was.granted {
                if let Ok(i) = who.granted.binary_search(&was.key) {
                    who.granted.remove(i);
                }
            }
            if let Some(world) = &was.world_entity {
                touched.push((world.instance_id.clone(), entity));
            }
        }
        if let Some(now) = now {
            if let Some(tick) = now.due {
                self.by_tick.insert((tick, at.raw()));
            }
            let entity = now.entity();
            let list = who.by_entity.entry(entity.clone()).or_default();
            if let Err(i) = list.binary_search(&now.key) {
                list.insert(i, now.key.clone());
            }
            if now.granted {
                if let Err(i) = who.granted.binary_search(&now.key) {
                    who.granted.insert(i, now.key.clone());
                }
            }
            if let Some(world) = &now.world_entity {
                touched.push((world.instance_id.clone(), entity));
            }
            self.filed.insert(at, now);
        }
        for (world, entity) in touched {
            // The last actor, in id order, whose entity in that world this is.
            let holder = who.by_entity.get(&entity).and_then(|list| {
                list.iter().rev().filter_map(|key| agents.get(key)).find(|a| a.entity_id() == entity && a.world_entity.as_ref().is_some_and(|e| e.instance_id == world)).map(|a| a.agent_id.clone())
            });
            match holder {
                Some(id) => {
                    who.by_world.entry(world).or_default().insert(entity, id);
                }
                None => {
                    if let Some(actors) = who.by_world.get_mut(&world) {
                        actors.remove(&entity);
                        if actors.is_empty() {
                            who.by_world.remove(&world);
                        }
                    }
                }
            }
        }
    }
}

impl AnimusKernel {
    /// Brings the index up to the actor table as it stands: the rows written since it was last asked, or every row
    /// when the table is another.
    pub(crate) fn follow_actors(&mut self) {
        self.agents.keep_log();
        let mut written = self.agents.take_written();
        if self.index.serial != self.agents.serial() {
            self.index = ActorIndex { serial: self.agents.serial(), ..Default::default() };
            for at in self.agents.present().to_vec() {
                self.index.file(&self.agents, at);
            }
        } else {
            // A row named twice is filed twice; the second time costs the lookup.
            for at in written.drain(..) {
                self.index.file(&self.agents, at);
            }
            self.agents.give_back_log(written);
        }
        self.index.asked = true;
    }

    /// Once a tick, when the tick itself read nothing of the index: it is kept up while something reads it (events
    /// arriving), and let go when nothing has since the last tick, so a kernel with no goals and no events pays
    /// nothing for it. It is made again from every row when it is next read.
    pub(crate) fn keep_or_drop_index(&mut self) {
        if std::mem::take(&mut self.index.asked) {
            self.follow_actors();
            self.index.asked = false;
        } else if self.index.serial != 0 {
            self.index = ActorIndex::default();
            self.agents.take_written();
        } else {
            self.agents.take_written();
        }
    }

    /// The active actors whose decision is due at `now` and who decide for themselves, in the order of their ids.
    pub(crate) fn due_actors(&mut self, now: Tick) -> Vec<String> {
        self.follow_actors();
        let mut due: Vec<nexus::Label> = self
            .index
            .by_tick
            .range(..=(now, u32::MAX))
            .map(|(_, raw)| nexus::Label::from_raw(*raw))
            .filter(|who| self.agents.id_at(*who).is_some_and(|id| self.decides_individually(id)))
            .collect();
        let space = self.labels.read();
        due.sort_by_key(|who| space.rank(*who));
        due.into_iter().filter_map(|who| self.agents.id_at(who).cloned()).collect()
    }

    /// Who the actors are in their worlds' words, as they stand now. A batch of events keeps the one it was given:
    /// what the batch writes is in the next one.
    pub(crate) fn embodied(&mut self) -> std::sync::Arc<Embodied> {
        self.follow_actors();
        self.index.who.clone()
    }

    /// The same, made from every row: what the index must equal.
    #[cfg(test)]
    pub(crate) fn embodied_afresh(&self) -> Embodied {
        let mut who = Embodied::default();
        for (id, agent) in self.agents.iter() {
            let named = agent.entity_id();
            if let Some(entity) = &agent.world_entity {
                who.by_world.entry(entity.instance_id.clone()).or_default().insert(named.clone(), agent.agent_id.clone());
            }
            if !agent.observer_policies.is_empty() {
                who.granted.push(id.clone());
            }
            who.by_entity.entry(named).or_default().push(id.clone());
        }
        who
    }
}

#[cfg(test)]
mod tests {
    use crate::kernel::{AnimusKernel, KernelConfig};
    use crate::types::{AgentLifecycle, AgentRecord};
    use nexus::RecordRef;

    fn actor(id: &str, world: Option<(&str, &str)>) -> AgentRecord {
        let mut a = AgentRecord::new(id, "walker");
        a.world_entity = world.map(|(world, local)| RecordRef::new(world, "person", local).unwrap());
        a
    }

    /// The index the kernel keeps equals one made from every row, after each kind of write an actor can get.
    #[test]
    fn the_actor_index_follows_every_write_to_an_actor() {
        let mut k = AnimusKernel::new(KernelConfig::new("index", 1));
        let check = |k: &mut AnimusKernel, what: &str| {
            let kept = k.embodied();
            assert_eq!(*kept, k.embodied_afresh(), "{what}");
        };
        check(&mut k, "nobody");
        for (id, world) in [("agent:2", Some(("w1", "x"))), ("agent:1", Some(("w1", "x"))), ("agent:10", None), ("agent:3", Some(("w2", "x")))] {
            k.create_agent(actor(id, world)).unwrap();
        }
        check(&mut k, "four actors, two of them one entity in one world");
        assert_eq!(k.embodied().by_world["w1"]["person:x"], "agent:2", "the last in id order answers for the entity");

        k.agents.get_mut("agent:2").unwrap().world_entity = Some(RecordRef::new("w3", "person", "y").unwrap());
        check(&mut k, "one of the two moved to another world and entity");
        assert_eq!(k.embodied().by_world["w1"]["person:x"], "agent:1");

        k.agents.get_mut("agent:10").unwrap().observer_policies.insert("policy:watch".into());
        k.agents.get_mut("agent:1").unwrap().observer_policies.insert("policy:watch".into());
        check(&mut k, "two granted a policy");
        assert_eq!(k.embodied().granted, ["agent:1", "agent:10"]);
        k.agents.get_mut("agent:1").unwrap().observer_policies.clear();
        k.agents.get_mut("agent:1").unwrap().world_entity = None;
        check(&mut k, "a grant withdrawn and an entity given up");
        assert!(!k.embodied().by_world.contains_key("w1"), "a world nobody is in is not kept");

        k.agents.remove("agent:3");
        check(&mut k, "an actor gone");
        let kept = k.agents.clone();
        k.agents.get_mut("agent:10").unwrap().world_entity = Some(RecordRef::new("w1", "person", "z").unwrap());
        check(&mut k, "written after a copy was taken");
        k.agents = kept;
        check(&mut k, "the copy put back");
        for a in k.agents.values_mut() {
            a.world_entity = Some(RecordRef::new("w9", "person", "all").unwrap());
        }
        check(&mut k, "every row written at once");
        assert_eq!(k.embodied().by_entity["person:all"], ["agent:1", "agent:10", "agent:2"]);
    }

    /// The queue names an actor when its tick has come, and not one suspended or whose tick was put off.
    #[test]
    fn the_due_queue_follows_the_tick_and_the_lifecycle_of_each_actor() {
        let mut k = AnimusKernel::new(KernelConfig::new("due", 1));
        for id in ["agent:b", "agent:a", "agent:c"] {
            k.create_agent(actor(id, None)).unwrap();
            k.agents.get_mut(id).unwrap().next_decision_tick = 5;
        }
        assert!(k.due_actors(4).is_empty());
        assert_eq!(k.due_actors(5), ["agent:a", "agent:b", "agent:c"], "in the order of their ids");
        k.agents.get_mut("agent:b").unwrap().next_decision_tick = 9;
        k.agents.get_mut("agent:c").unwrap().lifecycle = AgentLifecycle::Suspended;
        assert_eq!(k.due_actors(8), ["agent:a"]);
        assert_eq!(k.due_actors(9), ["agent:a", "agent:b"]);
        k.agents.get_mut("agent:c").unwrap().lifecycle = AgentLifecycle::Active;
        k.agents.remove("agent:a");
        assert_eq!(k.due_actors(9), ["agent:b", "agent:c"]);
    }
}
