//! ANIMUS reading a world through NEXUS's provider contract (NEXUS §8, §12.2; ARC-005).
//!
//! Any world that implements `nexus::Provider` (EDICT, the game's own world, an external service) can be
//! given to the kernel through `NexusWorld`, which adapts the contract to the kernel's `WorldProvider`.
//! The adapter reads facts and events through the shared query shapes (`nexus::SharedQuery`) and never
//! looks at another engine's types. This module links only NEXUS.

use crate::world_provider::{ProviderInfo, WorldFact, WorldProvider, WorldSnapshot};
use nexus::{cap, ErrorCode, Intent, NexusError, Observer, Provider, Receipt, Result, SharedQuery, Value};
use std::cell::RefCell;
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
    /// Whether the provider advertises `reservation.acquire` (NEXUS 13).
    advertises_reservations: bool,
    /// The provider's reservation contract, when the host handed it over (`with_reservations`).
    reservations: Option<Rc<RefCell<dyn nexus::ReservationProvider>>>,
}

impl std::fmt::Debug for NexusWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NexusWorld").field("id", &self.id).finish()
    }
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
            advertises_reservations: d.capabilities.contains(cap::RESERVATION_ACQUIRE),
            reservations: None,
        }
    }

    /// Hands the adapter the world's reservation contract (NEXUS 13, `nexus::ReservationProvider`; it is a
    /// contract of its own, which `nexus::Provider` does not carry). The kernel then asks this world for the
    /// reservations its actors' actions require, when the world advertises `reservation.acquire`.
    pub fn with_reservations(mut self, reservations: Rc<RefCell<dyn nexus::ReservationProvider>>) -> Self {
        self.reservations = Some(reservations);
        self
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
            expected_revisions: Default::default(),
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

    /// The provider's events as they are: NEXUS's `Event` is the kernel's event too, and the kernel reads
    /// each one's parties and visibility off it (`subject_ids`, `actor_id`, `visibility`, `witnesses`).
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<nexus::Event>> {
        Ok(self.poll_page(after_cursor, limit)?.0)
    }

    /// The page as the contract gives it: its events and its own next cursor, which advances past events the
    /// observer may not read (NEXUS §10, I-16). A world that answers `HISTORY_GAP` is resynchronized, not held
    /// as failed.
    fn poll_page(&self, after_cursor: u64, limit: usize) -> Result<(Vec<nexus::Event>, Option<u64>)> {
        let page = self.borrowed().read_events(nexus::journal::WORLD, after_cursor, None, &nexus::EventFilter::any(), &self.observer, limit)?;
        Ok((page.events.into_iter().map(nexus::Shared::into_inner).collect(), Some(page.next_cursor)))
    }

    /// The world journal's frontier: its cursor and the revision of the world there (NEXUS §8 `get_frontier`).
    fn head(&self) -> Option<(u64, String)> {
        self.borrowed().get_frontier(nexus::journal::WORLD).ok().map(|f| (f.cursor, f.revision.0))
    }

    fn query(&self, query: &Value) -> Result<Value> {
        self.query_as(query, &self.observer)
    }

    /// The query under the observer given, not the kernel's: what an actor asks, it may see only what it may read.
    fn query_as(&self, query: &Value, observer: &Observer) -> Result<Value> {
        let page = self.borrowed().query_at(None, query, observer)?;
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

    fn takes_reservations(&self) -> bool {
        self.advertises_reservations && self.reservations.is_some()
    }

    fn acquire_reservation(&mut self, req: &nexus::Reservation) -> Result<Receipt> {
        match &self.reservations {
            Some(r) => r.borrow_mut().acquire_reservation(req.clone()),
            None => Err(NexusError::new(ErrorCode::Unsupported, "this world takes no reservations")),
        }
    }

    fn release_reservation(&mut self, reservation_id: &str, lease_epoch: u64) -> Result<Receipt> {
        match &self.reservations {
            Some(r) => r.borrow_mut().release_reservation(reservation_id, lease_epoch),
            None => Err(NexusError::new(ErrorCode::Unsupported, "this world takes no reservations")),
        }
    }

    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}
