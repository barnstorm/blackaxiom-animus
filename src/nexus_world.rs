//! ANIMUS reading a world through NEXUS's provider contract (NEXUS §8, §12.2; ARC-005).
//!
//! Any world that implements `nexus::Provider` (EDICT, the game's own world, an external service) can be
//! given to the kernel through `NexusWorld`, which adapts the contract to the kernel's `WorldProvider`.
//! The adapter reads facts and events through the shared query shapes (`nexus::SharedQuery`) and never
//! looks at another engine's types. This module links only NEXUS.

use crate::world_provider::{ProviderInfo, WorldEvent, WorldFact, WorldProvider, WorldSnapshot};
use nexus::provider::PUBLIC_POLICY;
use nexus::{cap, ErrorCode, Event, Intent, NexusError, Observer, Provider, Receipt, Result, SharedQuery, Value};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// A `nexus::Provider` as the kernel's world. Shared so the kernel can hold it as `Box<dyn WorldProvider>`
/// and still clone it for a checkpoint or a branch.
#[derive(Clone)]
pub struct NexusWorld {
    provider: Rc<RefCell<Box<dyn Provider>>>,
    observer: Observer,
    id: String,
    supports_submit: bool,
    supports_cancel: bool,
    scopes: Vec<String>,
    /// The kinds of topology the provider advertises (spec 6.4): its `topology.` capabilities.
    topology: Vec<String>,
}

impl std::fmt::Debug for NexusWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NexusWorld").field("id", &self.id).finish()
    }
}

/// Converts a NEXUS event into the kernel's world event. The subject is the first named subject, else the
/// actor. A `public` event reaches everyone; any other policy reaches the entities the event names.
///
/// An event about several parties (a dealing between two) carries them all in its payload under `subjects`, in
/// the event's order: the kernel's world event has one `subject`, and a summary of the actor's dealings needs
/// to know who the other party was.
pub fn to_world_event(e: &Event) -> WorldEvent {
    let subject = e.subject_ids.first().cloned().or_else(|| e.actor_id.clone()).unwrap_or_default();
    let visible_to = if e.visibility == PUBLIC_POLICY {
        None
    } else {
        Some(e.subject_ids.iter().chain(e.actor_id.iter()).cloned().collect::<BTreeSet<_>>())
    };
    let payload = match (&e.payload, e.subject_ids.len() > 1) {
        (Value::Map(m), true) => {
            let mut m = m.clone();
            m.insert("subjects".into(), Value::List(e.subject_ids.iter().map(|s| Value::from(s.as_str())).collect()));
            Value::Map(m)
        }
        (Value::Null, true) => Value::map([("subjects", Value::List(e.subject_ids.iter().map(|s| Value::from(s.as_str())).collect()))]),
        _ => e.payload.clone(),
    };
    WorldEvent { sequence: e.sequence, tick: e.tick, event_type: e.event_type.clone(), subject, payload, visible_to }
}

impl NexusWorld {
    /// Wraps a provider; everything the kernel does with its world goes through the contract.
    pub fn new(provider: Box<dyn Provider>, observer: Observer) -> Self {
        let d = provider.describe();
        NexusWorld {
            provider: Rc::new(RefCell::new(provider)),
            observer,
            id: d.instance_id.clone(),
            supports_submit: d.capabilities.contains(cap::ACTION_SUBMIT),
            supports_cancel: d.capabilities.contains(cap::ACTION_CANCEL),
            scopes: d.authority_scopes.clone(),
            topology: d.capabilities.iter().filter(|c| c.starts_with("topology.")).cloned().collect(),
        }
    }

    pub fn provider_id(&self) -> &str {
        &self.id
    }

    fn intent(&self, command_id: &str, command_type: &str, params: &Value) -> Intent {
        Intent {
            operation_id: command_id.into(),
            issuer_id: format!("animus:via:{id}", id = self.id),
            actor_ref: None,
            action_type: command_type.into(),
            schema_version: 1,
            effective_tick: None,
            expected_revision: None,
            execution_epoch: None,
            parameters: params.clone(),
        }
    }

    fn borrowed(&self) -> std::cell::Ref<'_, Box<dyn Provider>> {
        self.provider.borrow()
    }
}

impl WorldProvider for NexusWorld {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: self.id.clone(), read_only: !self.supports_submit, supports_cancel: self.supports_cancel, authority_scopes: self.scopes.clone() }
    }

    fn topology(&self) -> Vec<String> {
        self.topology.clone()
    }

    fn snapshot(&self) -> Result<WorldSnapshot> {
        let page = self.borrowed().query_at(None, &SharedQuery::Facts { subject: None, predicate: None }.to_value(), &self.observer)?;
        let facts = page.items.iter().map(WorldFact::from_value).collect::<Result<Vec<_>>>()?;
        Ok(WorldSnapshot { revision: page.frontier.revision.0.clone(), cursor: page.frontier.cursor, watermark: page.frontier.tick, facts })
    }

    fn watermark(&self) -> nexus::Tick {
        self.borrowed().get_frontier("world").map(|f| f.tick).unwrap_or(0)
    }

    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<WorldEvent>> {
        let page = self.borrowed().read_events(after_cursor, limit, &self.observer)?;
        Ok(page.events.iter().map(to_world_event).collect())
    }

    fn query(&self, query: &Value) -> Result<Value> {
        let page = self.borrowed().query_at(None, query, &self.observer)?;
        Ok(match page.items.len() {
            0 => Value::Null,
            1 => page.items[0].clone(),
            _ => Value::List(page.items),
        })
    }

    fn validate(&self, command_type: &str, params: &Value) -> Result<bool> {
        let intent = self.intent("validate", command_type, params);
        let v = self.borrowed().validate(&intent)?;
        Ok(v.ok)
    }

    fn submit(&mut self, command_id: &str, command_type: &str, params: &Value) -> Result<Receipt> {
        if !self.supports_submit {
            return Err(NexusError::new(ErrorCode::Unsupported, format!("world {id} does not accept submissions", id = self.id)));
        }
        let intent = self.intent(command_id, command_type, params);
        self.provider.borrow_mut().submit(&intent)
    }

    fn status(&self, command_id: &str) -> Result<Receipt> {
        self.borrowed().status(command_id)
    }

    fn cancel(&mut self, command_id: &str, reason: &str) -> Result<Receipt> {
        if !self.supports_cancel {
            return Err(NexusError::new(ErrorCode::Unsupported, "cancel not supported"));
        }
        self.provider.borrow_mut().cancel(command_id, reason)
    }

    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}
