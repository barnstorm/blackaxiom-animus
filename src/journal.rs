//! The operation journal: every intent the kernel issued, and which of them are open (spec 11.1, 11.3); and the
//! decision journal (spec 19).

use crate::kernel::KernelEvent;
use crate::types::ActionIntent;
use crate::vocabulary::event;
use nexus::{Shared, Labels, Label};
use crate::subjects::Subjects;
use crate::rows::{Rows, RowNo};
use std::collections::VecDeque;
use std::ops::Deref;

/// Sparse retry columns. Each actor has just the steps or goals for which it
/// incurred a delay. The names beside the labels are for canonical export.
#[derive(Clone, Debug)]
pub struct Retries<T>(Subjects<Vec<(Label, String, T)>>);

impl<T: Clone> Retries<T> {
    pub fn new(labels: Labels) -> Self { Self(Subjects::new(labels)) }

    pub fn insert(&mut self, (actor, step): (String, String), value: T) {
        let key = self.0.labels().intern(&step);
        let row = self.0.get_or_insert_with(actor, Vec::new);
        match row.binary_search_by(|x| x.1.cmp(&step)) {
            Ok(i) => row[i].2 = value,
            Err(i) => row.insert(i, (key, step, value)),
        }
    }

    pub fn get(&self, (actor, step): &(String, String)) -> Option<&T> {
        let row = self.0.get(actor)?;
        let key = self.0.labels().find(step)?;
        row.iter().find(|x| x.0 == key).map(|x| &x.2)
    }

    pub fn remove(&mut self, (actor, step): &(String, String)) {
        let Some(key) = self.0.labels().find(step) else { return };
        let Some(row) = self.0.get_mut(actor) else { return };
        row.retain(|x| x.0 != key);
        if row.is_empty() { self.0.remove(actor); }
    }

    pub fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn of(&self, actor: &str) -> impl Iterator<Item=(&String, &T)> {
        self.0.get(actor).into_iter().flatten().map(|(_, s, v)| (s,v))
    }

    pub fn iter(&self) -> impl Iterator<Item=((&String, &String), &T)> {
        self.0.iter().flat_map(|(a, row)| row.iter().map(move |(_,s,v)| ((a,s),v)))
    }

    pub fn rebind(&mut self, labels: Labels) {
        let mut new = Self::new(labels);
        for ((actor, step), value) in self.iter() {
            new.insert((actor.clone(),step.clone()),value.clone());
        }
        *self = new;
    }
}

impl<T: Clone + PartialEq> PartialEq for Retries<T> {
    fn eq(&self, other: &Self) -> bool { self.iter().eq(other.iter()) }
}
impl<T: Clone + Eq> Eq for Retries<T> {}

/// Intent rows, and for each actor the row numbers of its open intents. An intent's id is made when the intent
/// is, so it is a row here and not a name in the label space. A mutable borrow can change terminal status.
/// Reconcile its one pending edge on next write.
#[derive(Clone, Debug)]
pub struct IntentJournal {
    all: Rows<ActionIntent>,
    open: Subjects<Vec<RowNo>>,
    written: Option<RowNo>,
    count: usize,
}

impl Default for IntentJournal {
    fn default() -> Self { Self::in_space(Labels::default()) }
}

impl Deref for IntentJournal {
    type Target = Rows<ActionIntent>;
    fn deref(&self) -> &Self::Target { &self.all }
}

impl IntentJournal {
    pub fn new() -> Self { Self::default() }

    pub fn in_space(labels: Labels) -> Self {
        Self { all: Rows::new(), open: Subjects::new(labels), written: None, count: 0 }
    }

    fn link(&mut self, key: RowNo) {
        let Some(intent) = self.all.at(key).filter(|i| !i.status.is_terminal()) else { return };
        self.open.get_or_insert_with(intent.agent_id.clone(), Vec::new).push(key);
        self.count += 1;
    }

    fn unlink(&mut self, key: RowNo) {
        let Some(intent) = self.all.at(key) else { return };
        if let Some(row) = self.open.get_mut(&intent.agent_id) {
            if let Some(i) = row.iter().position(|k| *k == key) {
                row.swap_remove(i);
                self.count -= 1;
            }
            if row.is_empty() { self.open.remove(&intent.agent_id); }
        }
    }

    pub fn insert(&mut self, id: String, intent: ActionIntent) {
        self.settle();
        if let Some(key) = self.all.row_of(&id) { self.unlink(key); }
        let key = self.all.insert(id, intent);
        self.link(key);
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut ActionIntent> {
        let key = self.all.row_of(id)?;
        if self.written != Some(key) {
            self.settle();
            self.unlink(key);
            self.written = Some(key);
        }
        self.all.at_mut(key)
    }

    pub fn remove(&mut self, id: &str) {
        self.settle();
        if let Some(key) = self.all.row_of(id) {
            self.unlink(key);
            self.all.take_at(key);
        }
    }

    pub fn clear(&mut self) { *self = Self::in_space(self.open.labels().clone()); }

    pub fn open(&self) -> Vec<&ActionIntent> {
        let mut open: Vec<_> = self.open.values().flatten().filter_map(|k| self.all.at(*k)).chain(self.written_open()).collect();
        open.sort_by_key(|i| &i.intent_id);
        open
    }

    pub fn open_len(&self) -> usize { self.count + usize::from(self.written_open().is_some()) }

    pub fn open_of(&self, agent_id: &str) -> Vec<&ActionIntent> {
        let mut open: Vec<_> = self.open.get(agent_id).into_iter().flatten().filter_map(|k| self.all.at(*k))
            .chain(self.written_open().filter(|i| i.agent_id == agent_id)).collect();
        open.sort_by_key(|i| &i.intent_id);
        open
    }

    fn written_open(&self) -> Option<&ActionIntent> {
        self.all.at(self.written?).filter(|i| !i.status.is_terminal())
    }

    fn settle(&mut self) {
        if let Some(key) = self.written.take() { self.link(key); }
    }
}

impl FromIterator<(String, ActionIntent)> for IntentJournal {
    fn from_iter<I: IntoIterator<Item = (String, ActionIntent)>>(intents: I) -> Self {
        let mut journal = Self::default();
        for (id, intent) in intents {
            journal.insert(id, intent);
        }
        journal
    }
}

impl PartialEq for IntentJournal {
    fn eq(&self, other: &Self) -> bool {
        self.all == other.all
    }
}

impl Eq for IntentJournal {}

/// The decision journal's kept events, oldest first, and where the latest word on each actor's goals and plans is among
/// them, so that an event can name what caused it without the journal being read back.
#[derive(Clone, Debug, Default)]
pub struct EventLog {
    events: VecDeque<Shared<KernelEvent>>,
    /// Entity, event type and correlation id of each goal and plan event, and how many events had been kept with it.
    latest: nexus::KeyMap<(Label, Label, Label), u64>,
    labels: Labels,
    kept: u64,
}

impl EventLog {
    pub fn push(&mut self, event: KernelEvent) {
        self.kept += 1;
        if matches!(event.event_type.as_str(), event::GOAL_SELECTED | event::PLAN_GENERATED) {
            let key = self.labels.write(|s| (s.intern(&event.entity), s.intern(&event.event_type), s.intern(&event.correlation_id)));
            self.latest.insert(key, self.kept);
        }
        self.events.push_back(event.into());
    }

    pub fn pop_front(&mut self) {
        if let Some(e) = self.events.pop_front() {
            if matches!(e.event_type.as_str(), event::GOAL_SELECTED | event::PLAN_GENERATED) {
                let space = self.labels.read();
                let key = (space.find(&e.entity).unwrap(), space.find(&e.event_type).unwrap(), space.find(&e.correlation_id).unwrap());
                if self.latest.get(&key) == Some(&(self.kept - self.events.len() as u64)) {
                    self.latest.remove(&key);
                }
            }
        }
    }

    pub fn clear(&mut self) {
        *self = EventLog::default();
    }

    /// The newest event, to say more of; who it is about, its type and what it answers stay as they were pushed.
    pub fn last_mut(&mut self) -> Option<&mut KernelEvent> {
        self.events.back_mut().map(|e| &mut **e)
    }

    /// Which of the kept events is the latest goal or plan event of `entity` that answers `correlation_id`.
    pub fn latest(&self, entity: &str, event_type: &str, correlation_id: &str) -> Option<usize> {
        let space = self.labels.read();
        let at = *self.latest.get(&(space.find(entity)?, space.find(event_type)?, space.find(correlation_id)?))?;
        let gone = self.kept - self.events.len() as u64;
        (at > gone).then(|| (at - gone - 1) as usize)
    }
}

impl Deref for EventLog {
    type Target = VecDeque<Shared<KernelEvent>>;

    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl FromIterator<KernelEvent> for EventLog {
    fn from_iter<I: IntoIterator<Item = KernelEvent>>(events: I) -> EventLog {
        let mut log = EventLog::default();
        events.into_iter().for_each(|e| log.push(e));
        log
    }
}
