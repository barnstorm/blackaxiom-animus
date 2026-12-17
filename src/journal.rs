//! The operation journal: every intent the kernel issued, and which of them are open (spec 11.1, 11.3); and the
//! decision journal (spec 19).

use crate::kernel::KernelEvent;
use crate::types::ActionIntent;
use crate::vocabulary::event;
use nexus::{Shared, SharedMap};
use std::collections::VecDeque;
use std::ops::Deref;

/// Every intent by its id, as a map of them reads, kept so that asking for the open ones costs what is open and not
/// what was ever issued: the journal keeps closed intents until a retention rule removes them (spec 18), and a tick
/// asks for the open ones for every agent.
#[derive(Clone, Debug, Default)]
pub struct IntentJournal {
    all: SharedMap<String, ActionIntent>,
    /// `(agent, intent)` of every open intent but `written`.
    open: SharedMap<(String, String), ()>,
    /// The intent last given out to be written, whose status is read where it is asked for.
    written: Option<(String, String)>,
}

impl Deref for IntentJournal {
    type Target = SharedMap<String, ActionIntent>;
    fn deref(&self) -> &Self::Target {
        &self.all
    }
}

impl IntentJournal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: String, intent: ActionIntent) {
        self.remove(&id);
        if !intent.status.is_terminal() {
            self.open.insert((intent.agent_id.clone(), id.clone()), ());
        }
        self.all.insert(id, intent);
    }

    /// The intent, writable.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut ActionIntent> {
        let key = (self.all.get(id)?.agent_id.clone(), id.to_string());
        self.settle();
        self.open.remove(&key);
        self.written = Some(key);
        self.all.get_mut(id)
    }

    pub fn remove(&mut self, id: &str) {
        self.settle();
        if let Some(intent) = self.all.remove(id) {
            self.open.remove(&(intent.agent_id.clone(), id.to_string()));
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The open intents, in intent-id order.
    pub fn open(&self) -> Vec<&ActionIntent> {
        let mut open: Vec<(&String, &ActionIntent)> = self.open.keys().chain(self.written_open()).filter_map(|(_, id)| Some((id, self.all.get(id)?))).collect();
        open.sort_by_key(|(id, _)| *id);
        open.into_iter().map(|(_, intent)| intent).collect()
    }

    /// How many intents are open.
    pub fn open_len(&self) -> usize {
        self.open.len() + self.written_open().into_iter().count()
    }

    /// The open intents of one agent, in intent-id order.
    pub fn open_of(&self, agent_id: &str) -> Vec<&ActionIntent> {
        let mut ids: Vec<&String> = self.open.range((agent_id.to_string(), String::new())..).take_while(|((agent, _), _)| agent == agent_id).map(|((_, id), _)| id).collect();
        if let Some((_, id)) = self.written_open().filter(|(agent, _)| agent == agent_id) {
            ids.insert(ids.partition_point(|other| *other < id), id);
        }
        ids.into_iter().filter_map(|id| self.all.get(id)).collect()
    }

    /// The intent last written, when it is open as it stands.
    fn written_open(&self) -> Option<&(String, String)> {
        self.written.as_ref().filter(|(_, id)| self.all.get(id).is_some_and(|i| !i.status.is_terminal()))
    }

    /// Puts the intent last written back among the open ones, when it is open.
    fn settle(&mut self) {
        if let Some(key) = self.written_open().cloned() {
            self.open.insert(key, ());
        }
        self.written = None;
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
    latest: SharedMap<(String, String, String), u64>,
    kept: u64,
}

impl EventLog {
    pub fn push(&mut self, event: KernelEvent) {
        self.kept += 1;
        if matches!(event.event_type.as_str(), event::GOAL_SELECTED | event::PLAN_GENERATED) {
            self.latest.insert((event.entity.clone(), event.event_type.clone(), event.correlation_id.clone()), self.kept);
        }
        self.events.push_back(event.into());
    }

    pub fn pop_front(&mut self) {
        self.events.pop_front();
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
        let at = *self.latest.get(&(entity.to_string(), event_type.to_string(), correlation_id.to_string()))?;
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
