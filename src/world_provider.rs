//! World provider contract and standalone `ReferenceGraphWorld` provider (spec 6, 14, V-001, V-002, V-008, V-016, V-018).

use nexus::{ErrorCode, NexusError, Receipt, Result, Status, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

/// One authoritative fact from the world. This is NEXUS's `Fact` (NEXUS §8; ANIMUS §6.2): one shape, one name.
pub type WorldFact = nexus::Fact;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldEvent {
    pub sequence: u64,
    pub tick: Tick,
    pub event_type: String,
    pub subject: String,
    pub payload: Value,
    /// When `None`, event is public; when `Some(set)`, only listed recipients may observe it (V-005).
    pub visible_to: Option<BTreeSet<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldSnapshot {
    pub revision: String,
    pub cursor: u64,
    pub watermark: Tick,
    pub facts: Vec<WorldFact>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderInfo {
    pub id: String,
    pub read_only: bool,
    pub supports_cancel: bool,
    pub authority_scopes: Vec<String>,
}

macro_rules! reference_names {
    ($(#[$doc:meta])* $module:ident, $table:ident: $($konst:ident = $name:literal { $($field:literal: $kind:literal $(, optional: $optional:literal)?;)* })*) => {
        $(#[$doc])*
        pub mod $module {
            $(pub const $konst: &str = $name;)*
        }
        /// `(name, [(field, type, optional)])`.
        pub const $table: &[(&str, &[(&str, &str, bool)])] = &[$(($name, &[$(($field, $kind, false $(|| $optional)?)),*])),*];
    };
}

reference_names! {
    /// The commands the reference graph world accepts (spec 6.1 `submit`, 14.1). The kernel's trade coordinator
    /// sends four of them to whichever providers it is given.
    command, REFERENCE_WORLD_COMMANDS:
    RESERVE = "reserve" { "reservation_id": "string"; "location": "string"; "resource": "string"; "amount": "int"; "owner": "string"; }
    RELEASE = "release" { "reservation_id": "string"; }
    CONSUME_STOCK = "consume_stock" { "reservation_id": "string", optional: true; "location": "string", optional: true; "resource": "string", optional: true; "amount": "int", optional: true; }
    PRODUCE_STOCK = "produce_stock" { "location": "string"; "resource": "string"; "amount": "int"; }
    TRAVEL = "travel" { "agent_id": "string"; "from": "string"; "to": "string"; }
}

reference_names! {
    /// The event types the reference graph world emits, with the payload each carries.
    event, REFERENCE_WORLD_EVENTS:
    ROUTE_STATUS_CHANGED = "route.status_changed" { "from": "string"; "to": "string"; "open": "bool"; }
    RESOURCE_RESERVED = "resource.reserved" { "reservation_id": "string"; "amount": "int"; }
    RESOURCE_RELEASED = "resource.released" { "reservation_id": "string"; }
    RESOURCE_CONSUMED = "resource.consumed" { "resource": "string"; "amount": "int"; }
    RESOURCE_PRODUCED = "resource.produced" { "resource": "string"; "amount": "int"; }
    AGENT_TRAVELLED = "agent.travelled" { "from": "string"; "to": "string"; }
}

/// Abstract world provider contract (spec 6.1). External or reference providers implement this trait.
pub trait WorldProvider {
    fn describe(&self) -> ProviderInfo;
    fn snapshot(&self) -> Result<WorldSnapshot>;
    fn watermark(&self) -> Tick;
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<WorldEvent>>;
    fn query(&self, query: &Value) -> Result<Value>;
    fn validate(&self, command_type: &str, params: &Value) -> Result<bool>;
    fn submit(&mut self, command_id: &str, command_type: &str, params: &Value) -> Result<Receipt>;
    fn status(&self, command_id: &str) -> Result<Receipt>;
    fn cancel(&mut self, _command_id: &str, _reason: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "cancel not supported"))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEdge {
    pub from: String,
    pub to: String,
    pub cost: i64,
    pub open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceReservation {
    pub id: String,
    pub location: String,
    pub resource: String,
    pub amount: i64,
    pub owner: String,
    pub expires_tick: Tick,
}

/// Standalone reference graph world provider (spec 6, 14, 21).
/// Supports locations, routes (with open/close), resource stocks, atomic reservations (V-008),
/// idempotent commands (V-009, V-010), sequence-numbered events (V-016), and watermark control (V-018).
#[derive(Clone, Debug)]
pub struct ReferenceGraphWorld {
    pub id: String,
    pub read_only: bool,
    pub tick: Tick,
    pub watermark_tick: Tick,
    pub revision: u64,
    pub locations: BTreeSet<String>,
    pub routes: BTreeMap<(String, String), RouteEdge>,
    /// `(location, resource) -> total balance`
    pub stocks: BTreeMap<(String, String), i64>,
    /// `reservation_id -> ResourceReservation`
    pub reservations: BTreeMap<String, ResourceReservation>,
    pub events: Vec<WorldEvent>,
    pub receipts: BTreeMap<String, Receipt>,
    next_seq: u64,
    /// Optional fault injection: skip this event sequence to test V-016 gap detection.
    pub inject_gap_at: Option<u64>,
    /// Optional fault injection: fail all operations to test V-017 provider isolation.
    pub unavailable: bool,
}

impl ReferenceGraphWorld {
    pub fn new(id: &str) -> Self {
        ReferenceGraphWorld {
            id: id.into(),
            read_only: false,
            tick: 0,
            watermark_tick: 1_000_000,
            revision: 0,
            locations: BTreeSet::new(),
            routes: BTreeMap::new(),
            stocks: BTreeMap::new(),
            reservations: BTreeMap::new(),
            events: Vec::new(),
            receipts: BTreeMap::new(),
            next_seq: 1,
            inject_gap_at: None,
            unavailable: false,
        }
    }

    pub fn add_location(&mut self, loc: &str) {
        self.locations.insert(loc.into());
    }

    pub fn add_route(&mut self, from: &str, to: &str, cost: i64, bidirectional: bool) {
        self.locations.insert(from.into());
        self.locations.insert(to.into());
        self.routes.insert((from.into(), to.into()), RouteEdge { from: from.into(), to: to.into(), cost, open: true });
        if bidirectional {
            self.routes.insert((to.into(), from.into()), RouteEdge { from: to.into(), to: from.into(), cost, open: true });
        }
    }

    pub fn set_route_open(&mut self, from: &str, to: &str, open: bool, visible_to: Option<BTreeSet<String>>) {
        if let Some(e) = self.routes.get_mut(&(from.into(), to.into())) {
            e.open = open;
            self.revision += 1;
            self.push_event(
                event::ROUTE_STATUS_CHANGED,
                &format!("route:{from}>{to}"),
                Value::map([("from", from.into()), ("to", to.into()), ("open", open.into())]),
                visible_to,
            );
        }
    }

    pub fn set_stock(&mut self, loc: &str, resource: &str, amount: i64) {
        self.stocks.insert((loc.into(), resource.into()), amount);
        self.revision += 1;
    }

    pub fn available_stock(&self, loc: &str, resource: &str) -> i64 {
        let total = self.stocks.get(&(loc.into(), resource.into())).copied().unwrap_or(0);
        let reserved: i64 = self
            .reservations
            .values()
            .filter(|r| r.location == loc && r.resource == resource)
            .map(|r| r.amount)
            .sum();
        total - reserved
    }

    fn push_event(&mut self, event_type: &str, subject: &str, payload: Value, visible_to: Option<BTreeSet<String>>) -> u64 {
        let mut seq = self.next_seq;
        if self.inject_gap_at == Some(seq) {
            // Simulate a dropped sequence number for gap-detection testing (V-016).
            seq += 1;
            self.inject_gap_at = None;
        }
        self.next_seq = seq + 1;
        self.events.push(WorldEvent {
            sequence: seq,
            tick: self.tick,
            event_type: event_type.into(),
            subject: subject.into(),
            payload,
            visible_to,
        });
        seq
    }

    /// Least-cost open route between two locations.
    pub fn route_cost(&self, from: &str, to: &str) -> Option<(i64, Vec<String>)> {
        let mut best: BTreeMap<String, (i64, Vec<String>)> = BTreeMap::new();
        let mut open: BTreeSet<(i64, Vec<String>)> = BTreeSet::new();
        open.insert((0, vec![from.into()]));
        best.insert(from.into(), (0, vec![from.into()]));
        while let Some((cost, path)) = open.pop_first() {
            let cur = path.last().unwrap().clone();
            if cur == to {
                return Some((cost, path));
            }
            for ((f, t), edge) in &self.routes {
                if f == &cur && edge.open {
                    let mut np = path.clone();
                    np.push(t.clone());
                    let cand = (cost + edge.cost, np);
                    if best.get(t).map_or(true, |b| cand < *b) {
                        best.insert(t.clone(), cand.clone());
                        open.insert(cand);
                    }
                }
            }
        }
        None
    }
}

impl WorldProvider for ReferenceGraphWorld {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.id.clone(),
            read_only: self.read_only,
            supports_cancel: true,
            authority_scopes: vec![format!("{}.topology", self.id), format!("{}.inventory", self.id)],
        }
    }

    fn snapshot(&self) -> Result<WorldSnapshot> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        let mut facts = Vec::new();
        let rev = format!("r{}", self.revision);
        for ((loc, res), qty) in &self.stocks {
            facts.push(WorldFact {
                subject: loc.clone(),
                predicate: format!("stock.{res}"),
                arguments: Vec::new(),
                value: Value::Int(*qty),
                effective_tick: self.tick,
                revision: rev.clone(),
                authority: format!("{}.inventory", self.id),
            });
        }
        for ((f, t), edge) in &self.routes {
            facts.push(WorldFact {
                subject: format!("route:{f}>{t}"),
                predicate: "open".into(),
                arguments: Vec::new(),
                value: Value::Bool(edge.open),
                effective_tick: self.tick,
                revision: rev.clone(),
                authority: format!("{}.topology", self.id),
            });
        }
        Ok(WorldSnapshot {
            revision: rev,
            cursor: self.events.last().map_or(0, |e| e.sequence),
            watermark: self.watermark_tick,
            facts,
        })
    }

    fn watermark(&self) -> Tick {
        self.watermark_tick
    }

    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<WorldEvent>> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        Ok(self.events.iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }

    fn query(&self, query: &Value) -> Result<Value> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        let kind = query.get("kind").and_then(Value::as_str).unwrap_or("");
        match kind {
            "stock" => {
                let loc = query.get("location").and_then(Value::as_str).unwrap_or("");
                let res = query.get("resource").and_then(Value::as_str).unwrap_or("");
                let total = self.stocks.get(&(loc.into(), res.into())).copied().unwrap_or(0);
                let avail = self.available_stock(loc, res);
                Ok(Value::map([("total", total.into()), ("available", avail.into()), ("revision", format!("r{}", self.revision).as_str().into())]))
            }
            "route" => {
                let from = query.get("from").and_then(Value::as_str).unwrap_or("");
                let to = query.get("to").and_then(Value::as_str).unwrap_or("");
                match self.route_cost(from, to) {
                    Some((cost, path)) => Ok(Value::map([
                        ("cost", cost.into()),
                        ("path", Value::List(path.into_iter().map(Value::from).collect())),
                    ])),
                    None => Ok(Value::Null),
                }
            }
            other => Err(NexusError::new(ErrorCode::InvalidSchema, format!("unknown world query {other:?}"))),
        }
    }

    fn validate(&self, command_type: &str, params: &Value) -> Result<bool> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        if self.read_only {
            return Ok(false);
        }
        let s = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("");
        let n = |k: &str| params.get(k).and_then(Value::as_int).unwrap_or(0);
        Ok(match command_type {
            command::RESERVE | command::CONSUME_STOCK => n("amount") > 0 && self.available_stock(s("location"), s("resource")) >= n("amount"),
            command::RELEASE => self.reservations.contains_key(s("reservation_id")),
            command::PRODUCE_STOCK => n("amount") > 0,
            command::TRAVEL => self.route_cost(s("from"), s("to")).is_some(),
            _ => false,
        })
    }

    fn submit(&mut self, command_id: &str, command_type: &str, params: &Value) -> Result<Receipt> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        if self.read_only {
            return Err(NexusError::new(ErrorCode::NotAuthorised, "read-only provider rejects commands"));
        }
        // Idempotent receipt lookup (V-009, V-010)
        if let Some(prev) = self.receipts.get(command_id) {
            return Ok(prev.clone());
        }
        let s = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let n = |k: &str| params.get(k).and_then(Value::as_int).unwrap_or(0);
        let res = match command_type {
            command::RESERVE => {
                let (res_id, loc, resource, amount, owner) = (s("reservation_id"), s("location"), s("resource"), n("amount"), s("owner"));
                if amount <= 0 || self.available_stock(&loc, &resource) < amount {
                    Err(NexusError::new(ErrorCode::InsufficientResource, format!("insufficient {resource} at {loc}")))
                } else {
                    self.reservations.insert(
                        res_id.clone(),
                        ResourceReservation { id: res_id.clone(), location: loc.clone(), resource: resource.clone(), amount, owner, expires_tick: self.tick + 100 },
                    );
                    self.revision += 1;
                    let seq = self.push_event(event::RESOURCE_RESERVED, &loc, Value::map([("reservation_id", res_id.as_str().into()), ("amount", amount.into())]), None);
                    Ok(seq)
                }
            }
            command::RELEASE => {
                let res_id = s("reservation_id");
                if self.reservations.remove(&res_id).is_some() {
                    self.revision += 1;
                    let seq = self.push_event(event::RESOURCE_RELEASED, &res_id, Value::map([("reservation_id", res_id.as_str().into())]), None);
                    Ok(seq)
                } else {
                    Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown reservation {res_id}")))
                }
            }
            command::CONSUME_STOCK => {
                let (loc, resource, amount) = (s("location"), s("resource"), n("amount"));
                let res_id = s("reservation_id");
                if !res_id.is_empty() {
                    let r = self
                        .reservations
                        .remove(&res_id)
                        .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown reservation {res_id}")))?;
                    let bal = self.stocks.get(&(r.location.clone(), r.resource.clone())).copied().unwrap_or(0);
                    if bal < r.amount {
                        return Err(NexusError::new(ErrorCode::InsufficientResource, "reserved balance missing"));
                    }
                    self.stocks.insert((r.location.clone(), r.resource.clone()), bal - r.amount);
                    self.revision += 1;
                    let seq = self.push_event(event::RESOURCE_CONSUMED, &r.location, Value::map([("resource", r.resource.as_str().into()), ("amount", r.amount.into())]), None);
                    Ok(seq)
                } else if amount <= 0 || self.available_stock(&loc, &resource) < amount {
                    Err(NexusError::new(ErrorCode::InsufficientResource, format!("insufficient {resource} at {loc}")))
                } else {
                    let bal = self.stocks.get(&(loc.clone(), resource.clone())).copied().unwrap_or(0);
                    self.stocks.insert((loc.clone(), resource.clone()), bal - amount);
                    self.revision += 1;
                    let seq = self.push_event(event::RESOURCE_CONSUMED, &loc, Value::map([("resource", resource.as_str().into()), ("amount", amount.into())]), None);
                    Ok(seq)
                }
            }
            command::PRODUCE_STOCK => {
                let (loc, resource, amount) = (s("location"), s("resource"), n("amount"));
                let bal = self.stocks.get(&(loc.clone(), resource.clone())).copied().unwrap_or(0);
                self.stocks.insert((loc.clone(), resource.clone()), bal + amount);
                self.revision += 1;
                let seq = self.push_event(event::RESOURCE_PRODUCED, &loc, Value::map([("resource", resource.as_str().into()), ("amount", amount.into())]), None);
                Ok(seq)
            }
            command::TRAVEL => {
                let (from, to) = (s("from"), s("to"));
                if self.route_cost(&from, &to).is_none() {
                    Err(NexusError::new(ErrorCode::PreconditionFailed, format!("no open route from {from} to {to}")))
                } else {
                    self.revision += 1;
                    let seq = self.push_event(event::AGENT_TRAVELLED, &s("agent_id"), Value::map([("from", from.as_str().into()), ("to", to.as_str().into())]), None);
                    Ok(seq)
                }
            }
            other => Err(NexusError::new(ErrorCode::InvalidSchema, format!("unknown world command {other:?}"))),
        };
        let mut receipt = match res {
            Ok(seq) => {
                let mut r = Receipt::new(command_id, Status::Completed);
                r.event_refs = vec![format!("{}:event:{seq}", self.id)];
                r
            }
            Err(e) => Receipt::rejected(command_id, &e),
        };
        receipt.authority_revision = Some(format!("r{}", self.revision));
        self.receipts.insert(command_id.into(), receipt.clone());
        Ok(receipt)
    }

    fn status(&self, command_id: &str) -> Result<Receipt> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        self.receipts
            .get(command_id)
            .cloned()
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown command {command_id}")))
    }

    fn cancel(&mut self, command_id: &str, reason: &str) -> Result<Receipt> {
        let mut r = Receipt::new(command_id, Status::Cancelled);
        r.message = reason.into();
        self.receipts.insert(command_id.into(), r.clone());
        Ok(r)
    }

    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}
