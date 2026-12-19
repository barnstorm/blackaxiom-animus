//! The actors at rest (work package ANIMUS-WP2): whom the tick visits, and what a stored need is true for.
//!
//! ANIMUS 9.1: "For linear needs, calculate the next threshold-crossing time instead of evaluating every tick."
//! ANIMUS 13: a queue of due work. The tick's visit covers only the ids in `awake`; every other active actor is
//! at rest, and its stored needs are behind by the ticks since it was last brought up to date, corrected by
//! arithmetic ([`AnimusKernel::settle`], 3.4 of the work package) when anything touches it. A stored belief is
//! never behind: an actor whose beliefs fade or expire is never at rest.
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
            swept: 0,
            walk_at: None,
            rules_seen: (Vec::new(), Vec::new(), Vec::new()),
            closed_form: true,
            inferences: Vec::new(),
            decay: DecayTable::default(),
        }
    }
}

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
            let rules = self.rest.rules_seen.0.clone();
            apply_needs_over(a, &rules, elapsed);
        }
        if let Some(entry) = self.rest.needs_as_of.get_mut(id) {
            *entry = through;
        }
    }

    /// Pulls `id` into the next visit: its stored needs are brought up to date, and it leaves the resting
    /// set. An id that names no actor does nothing.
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
                    if let Some(plan) = self.plans.get_mut(&id) {
                        let space = self.labels.read();
                        for key in &gone {
                            plan.notify_fact_changed(&format!("{}.{}", space.name(key.subject()), space.name(key.predicate())));
                        }
                    }
                }
            }
            if let Some(pid) = beliefs_world {
                // What a rule formed or changed goes to the world as the actor's belief, with the rule as its
                // source (addendum A6.2: inference proposes belief updates with provenance).
                for (rule, subject, predicate) in &inferred {
                    let formed = self.beliefs.get(&id).and_then(|bs| bs.belief(subject, predicate)).map(|b| (b.value.clone(), b.confidence));
                    if let Some((value, confidence)) = formed {
                        self.offer_belief(pid, &id, subject, predicate, value, confidence, rule, "inference", now);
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
            // belief of its own expires or fades. Then this tick was its last visit until something touches it,
            // and its stored needs are true for this one.
            let may_rest = self.rest.closed_form
                && inferred.is_empty()
                && self.beliefs.get(&id).map_or(true, |bs| !bs.fades(|predicate| self.rest.decay.fading(archetype, predicate)));
            if may_rest {
                self.rest.awake.remove(&id);
                self.rest.needs_as_of.insert(id.clone(), now);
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

use crate::kernel::AnimusKernel;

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
            let fading = Fading { per_tick: r.per_tick, forget_at: r.forget_at };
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

/// The queue of due decisions (spec 13: "a queue of due work"): each active actor under the tick its next decision
/// is due at. The tick reads who is due from the front of it, and does not look at an actor whose tick has not come.
///
/// It follows the actor table by the table's log of written rows, so nothing that writes an actor has to know of
/// it; and it knows by the table's number when the table it sees is another (a transaction put back, a restore),
/// and is then made again from every row. It is derived, and never saved.
#[derive(Default)]
pub(crate) struct DueIndex {
    /// The number of the actor table this follows.
    serial: u64,
    /// (due tick, actor's label).
    by_tick: std::collections::BTreeSet<(Tick, u32)>,
    /// The tick each actor is filed under.
    filed: nexus::KeyMap<nexus::Label, Tick>,
}

impl DueIndex {
    fn file(&mut self, who: nexus::Label, due: Option<Tick>) {
        let was = self.filed.get(&who).copied();
        if was == due {
            return;
        }
        if let Some(was) = was {
            self.by_tick.remove(&(was, who.raw()));
            self.filed.remove(&who);
        }
        if let Some(due) = due {
            self.by_tick.insert((due, who.raw()));
            self.filed.insert(who, due);
        }
    }
}

impl AnimusKernel {
    /// The active actors whose decision is due at `now` and who decide for themselves, in the order of their ids.
    pub(crate) fn due_actors(&mut self, now: Tick) -> Vec<String> {
        self.agents.keep_log();
        let written = self.agents.take_written();
        let due_of = |agents: &Subjects<AgentRecord>, who: nexus::Label| agents.at(who).filter(|a| a.lifecycle == AgentLifecycle::Active).map(|a| a.next_decision_tick);
        if self.due.serial != self.agents.serial() {
            self.due = DueIndex { serial: self.agents.serial(), ..Default::default() };
            for who in self.agents.present() {
                self.due.file(*who, due_of(&self.agents, *who));
            }
        } else {
            for who in written {
                self.due.file(who, due_of(&self.agents, who));
            }
        }
        let mut due: Vec<nexus::Label> = self
            .due
            .by_tick
            .range(..=(now, u32::MAX))
            .map(|(_, raw)| nexus::Label::from_raw(*raw))
            .filter(|who| self.agents.id_at(*who).is_some_and(|id| self.decides_individually(id)))
            .collect();
        let space = self.labels.read();
        due.sort_by_key(|who| space.rank(*who));
        due.into_iter().filter_map(|who| self.agents.id_at(who).cloned()).collect()
    }
}
