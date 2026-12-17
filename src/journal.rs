//! The operation journal: every intent the kernel issued, and which of them are open (spec 11.1, 11.3).

use crate::types::ActionIntent;
use nexus::SharedMap;
use std::ops::Deref;

/// Every intent by its id, as a map of them reads, kept so that asking for the open ones costs what is open and not
/// what was ever issued: the journal keeps closed intents until a retention rule removes them (spec 18), and a tick
/// asks for the open ones for every agent.
#[derive(Clone, Debug, Default)]
pub struct IntentJournal {
    all: SharedMap<String, ActionIntent>,
    /// `(agent, intent)` of every intent that is open, and of some that were written since the last [`Self::settle`]
    /// and have closed: whoever reads it looks at the intent's status.
    open: SharedMap<(String, String), ()>,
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
        self.open.insert((intent.agent_id.clone(), id.clone()), ());
        self.all.insert(id, intent);
    }

    /// The intent, writable; whatever its status becomes, it is looked at as if open until the journal is settled.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut ActionIntent> {
        let key = (self.all.get(id)?.agent_id.clone(), id.to_string());
        if !self.open.contains_key(&key) {
            self.open.insert(key, ());
        }
        self.all.get_mut(id)
    }

    pub fn remove(&mut self, id: &str) {
        if let Some(intent) = self.all.remove(id) {
            self.open.remove(&(intent.agent_id.clone(), id.to_string()));
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The open intents, in intent-id order.
    pub fn open(&self) -> Vec<&ActionIntent> {
        let mut open: Vec<(&String, &ActionIntent)> = self.open.keys().filter_map(|(_, id)| Some((id, self.all.get(id)?))).filter(|(_, i)| !i.status.is_terminal()).collect();
        open.sort_by_key(|(id, _)| *id);
        open.into_iter().map(|(_, intent)| intent).collect()
    }

    /// The open intents of one agent, in intent-id order.
    pub fn open_of<'a>(&'a self, agent_id: &'a str) -> impl Iterator<Item = &'a ActionIntent> + 'a {
        self.open
            .range((agent_id.to_string(), String::new())..)
            .take_while(move |((agent, _), _)| agent == agent_id)
            .filter_map(|((_, id), _)| self.all.get(id))
            .filter(|i| !i.status.is_terminal())
    }

    /// Lets go of what has closed since it was last called.
    pub fn settle(&mut self) {
        let closed: Vec<(String, String)> = self.open.keys().filter(|(_, id)| self.all.get(id).map_or(true, |i| i.status.is_terminal())).cloned().collect();
        for key in closed {
            self.open.remove(&key);
        }
    }
}

impl FromIterator<(String, ActionIntent)> for IntentJournal {
    fn from_iter<I: IntoIterator<Item = (String, ActionIntent)>>(intents: I) -> Self {
        let mut journal = Self::default();
        for (id, intent) in intents {
            journal.insert(id, intent);
        }
        journal.settle();
        journal
    }
}

impl PartialEq for IntentJournal {
    fn eq(&self, other: &Self) -> bool {
        self.all == other.all
    }
}

impl Eq for IntentJournal {}
