//! World provider contract and standalone `ReferenceGraphWorld` provider (spec 6, 14, V-001, V-002, V-008, V-016, V-018).

use crate::beliefs::{PerceptionRecipients, PerceptionRule, PerceptionSource};
use nexus::provider::{PUBLIC_POLICY, WITNESSED};
use nexus::{ErrorCode, Event, NexusError, Receipt, Result, Status, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

/// One authoritative fact from the world. This is NEXUS's `Fact` (NEXUS §8; ANIMUS §6.2): one shape, one name.
pub type WorldFact = nexus::Fact;

// One committed event from the world is NEXUS's `Event` (NEXUS §8): the kernel has no event type of its own, and
// reads an event's visibility by NEXUS's one rule, `nexus::provider::event_readable` (V-005).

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

/// The kinds of topology a world can serve (spec 6.4). A provider says which it serves (`WorldProvider::topology`)
/// and a consumer asks only for those. A graph, a grid, a continuous space, a hierarchy or no spatial model: the
/// kernel keeps none of them and takes what they return as opaque values and quantities. The names are the
/// world's, owned `edict:topology` (D6 follow-up, ruled 2026-12-04): the kernel asks with them and does not own them.
pub mod topology {
    /// Semantic locations and containment.
    pub const LOCATIONS: &str = "topology.locations";
    /// Connectivity and traversal cost.
    pub const CONNECTIVITY: &str = "topology.connectivity";
    /// Route estimation and route validation.
    pub const ROUTE: &str = "topology.route";
    /// Spatial queries and proximity. A graph has no geometry and does not serve it.
    pub const PROXIMITY: &str = "topology.proximity";
    /// Environmental conditions, hazards among them.
    pub const CONDITIONS: &str = "topology.conditions";
    /// Resource availability and interaction opportunities.
    pub const OPPORTUNITIES: &str = "topology.opportunities";
    /// Every kind, in the order the specification lists them.
    pub const ALL: [&str; 6] = [LOCATIONS, CONNECTIVITY, ROUTE, PROXIMITY, CONDITIONS, OPPORTUNITIES];
}

/// A semantic location of the reference world (spec 14.3): what a place exposes, as data. It prescribes nothing.
/// An agent discovers what a place offers through observations or authorized queries (`AnimusKernel::
/// ask_location`), and the world, not the agent, says whether an entity may enter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub id: String,
    /// The place this one is inside, if any (spec 6.4 containment).
    pub within: Option<String>,
    /// The actions the place offers, by action id (affordances).
    pub affordances: Vec<String>,
    /// How many owners may hold a reservation here at once; `None` is no limit.
    pub capacity: Option<i64>,
    /// The access rule: the entities that may enter. Empty: anyone may.
    pub access: Vec<String>,
    /// Named dangers present.
    pub hazards: Vec<String>,
}

impl Location {
    /// A place that exposes nothing yet: anyone may enter, nothing is offered, nothing threatens.
    pub fn new(id: &str) -> Self {
        Location { id: id.into(), within: None, affordances: Vec::new(), capacity: None, access: Vec::new(), hazards: Vec::new() }
    }

    /// Whether the world lets `entity` enter (spec 14.3 access rules): the rule is a list, and membership is the
    /// whole of it.
    pub fn admits(&self, entity: &str) -> bool {
        self.access.is_empty() || self.access.iter().any(|e| e == entity)
    }

    /// What the place exposes, field by field: only what is set, so a bare place exposes nothing.
    pub fn fields(&self) -> Vec<(&'static str, Value)> {
        let mut out = Vec::new();
        if let Some(w) = &self.within {
            out.push((crate::vocabulary::place::WITHIN, w.as_str().into()));
        }
        if !self.affordances.is_empty() {
            out.push((crate::vocabulary::place::OFFERS, Value::List(self.affordances.iter().map(|s| s.as_str().into()).collect())));
        }
        if let Some(c) = self.capacity {
            out.push((crate::vocabulary::place::CAPACITY, c.into()));
        }
        if !self.access.is_empty() {
            out.push((crate::vocabulary::place::ACCESS, Value::List(self.access.iter().map(|s| s.as_str().into()).collect())));
        }
        if !self.hazards.is_empty() {
            out.push((crate::vocabulary::place::HAZARD, Value::List(self.hazards.iter().map(|s| s.as_str().into()).collect())));
        }
        out
    }

    /// The record as the world exposes it.
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([("id".into(), self.id.as_str().into())]);
        for (field, value) in [
            ("within", self.within.as_ref().map(|w| w.as_str().into())),
            ("affordances", (!self.affordances.is_empty()).then(|| Value::List(self.affordances.iter().map(|s| s.as_str().into()).collect()))),
            ("capacity", self.capacity.map(Value::from)),
            ("access", (!self.access.is_empty()).then(|| Value::List(self.access.iter().map(|s| s.as_str().into()).collect()))),
            ("hazards", (!self.hazards.is_empty()).then(|| Value::List(self.hazards.iter().map(|s| s.as_str().into()).collect()))),
        ] {
            if let Some(v) = value {
                m.insert(field.into(), v);
            }
        }
        Value::Map(m.into())
    }

    /// Reads a record as `to_value` wrote it; a field that is absent is a field not set.
    pub fn from_value(v: &Value) -> Result<Self> {
        let list = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Ok(Location {
            id: nexus::message::req_str(v, "id")?,
            within: v.get("within").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
            affordances: list("affordances"),
            capacity: v.get("capacity").and_then(Value::as_int),
            access: list("access"),
            hazards: list("hazards"),
        })
    }
}

reference_names! {
    /// The event types the reference graph world emits, with the payload each carries.
    event, REFERENCE_WORLD_EVENTS:
    ROUTE_STATUS_CHANGED = "route.status_changed" { "from": "string"; "to": "string"; "open": "bool"; }
    LOCATION_CHANGED = "location.changed" { "id": "string"; "within": "string", optional: true; "affordances": "list"; "capacity": "int", optional: true; "access": "list"; "hazards": "list"; }
    RESOURCE_RESERVED = "resource.reserved" { "reservation_id": "string"; "amount": "int"; }
    RESOURCE_RELEASED = "resource.released" { "reservation_id": "string"; }
    RESOURCE_CONSUMED = "resource.consumed" { "resource": "string"; "amount": "int"; }
    RESOURCE_PRODUCED = "resource.produced" { "resource": "string"; "amount": "int"; }
    AGENT_TRAVELLED = "agent.travelled" { "from": "string"; "to": "string"; }
}

/// Abstract world provider contract (spec 6.1). External or reference providers implement this trait.
pub trait WorldProvider {
    fn describe(&self) -> ProviderInfo;
    /// The kinds of topology this provider serves (spec 6.4), as `topology::` names. Empty: it serves none, and
    /// the kernel asks it for no space.
    fn topology(&self) -> Vec<String> {
        Vec::new()
    }
    fn snapshot(&self) -> Result<WorldSnapshot>;
    fn watermark(&self) -> Tick;
    /// The events committed after `after_cursor`, in sequence order: the provider's `nexus::Event`s as they are.
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>>;
    /// Whether this provider exposes an event subscription stream (spec §6.1, tw 412). When `false`,
    /// the kernel falls back to snapshot polling and marks observation freshness accordingly.
    fn supports_subscribe(&self) -> bool {
        true
    }
    /// Returns ordered events strictly after `start_cursor` matching `filter` (spec §6.1 `subscribe`, tw 412).
    fn subscribe(&mut self, filter: &nexus::EventFilter, start_cursor: u64) -> Result<Vec<Event>> {
        let events = self.poll_events(start_cursor, 256)?;
        Ok(events.into_iter().filter(|e| filter.matches(e)).collect())
    }
    /// The same page with the cursor to resume from, for a provider that keeps the cursor contract itself (NEXUS
    /// §10): its next cursor advances past events an observer may not read, and it says itself when its history
    /// is gone (`HISTORY_GAP`). The kernel then resumes after that cursor and reads no gap into a sequence the
    /// observer may not read (I-16). `None`: the provider gives no page cursor, and the kernel reads the stream
    /// by its sequence numbers (spec 6.3), resuming after the last event.
    fn poll_page(&self, after_cursor: u64, limit: usize) -> Result<(Vec<Event>, Option<u64>)> {
        Ok((self.poll_events(after_cursor, limit)?, None))
    }
    /// The head of the provider's event stream and the revision of its state there (spec 6.1: "snapshot ... revision,
    /// event cursor"), or `None` for a provider that gives no revision. A kernel that has read and perceived the
    /// stream up to that cursor names that revision in the intents it grounds on this provider's facts (spec 4.3:
    /// "Include expected revisions in commands"; 11.1 `expected_revisions`).
    fn head(&self) -> Option<(u64, String)> {
        None
    }
    fn query(&self, query: &Value) -> Result<Value>;
    /// Puts `query` to the world on an actor's behalf, under that actor's observer (spec 14.3: "An agent discovers
    /// available affordances through its observations or authorized queries"; NEXUS §8: providers filter what an
    /// observer may not read). A world with no notion of observers answers as `query` does.
    fn query_as(&self, query: &Value, _observer: &nexus::Observer) -> Result<Value> {
        self.query(query)
    }
    fn validate(&self, command_type: &str, params: &Value) -> Result<bool>;
    fn submit(&mut self, command_id: &str, command_type: &str, params: &Value) -> Result<Receipt>;
    fn status(&self, command_id: &str) -> Result<Receipt>;
    fn cancel(&mut self, _command_id: &str, _reason: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "cancel not supported"))
    }
    /// Whether this world is the authority reservations are asked of (NEXUS 13: "Reserve resources at their
    /// authoritative owner"; the `reservation.acquire` capability). The kernel asks the first registered provider,
    /// in id order, that says so for every reservation an action or a proposal requires; with none, the kernel's
    /// own capacities decide.
    fn takes_reservations(&self) -> bool {
        false
    }
    /// Reserves `req.quantity` of `req.resource` for `req.owner` on behalf of `req.intent_id` (NEXUS 13: "Include
    /// reservation ID, intent, owner, quantity, expiry, and lease epoch"). A receipt that is not `rejected` or
    /// `failed` grants it; an error or such a receipt refuses it.
    fn acquire_reservation(&mut self, _req: &nexus::Reservation) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "this world takes no reservations"))
    }
    /// Gives a reservation back, under the lease epoch that acquired it.
    fn release_reservation(&mut self, _reservation_id: &str, _lease_epoch: u64) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "this world takes no reservations"))
    }
    /// Extends an active reservation's expiration tick before it expires (spec §11.3, tw 401).
    fn renew_reservation(&mut self, _reservation_id: &str, _new_expiry_tick: Tick, _lease_epoch: u64) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "this world does not support reservation renewal"))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEdge {
    pub from: String,
    pub to: String,
    /// Traversal cost the route is least-cost by (spec 6.4).
    pub cost: i64,
    /// How long the traversal takes, in ticks: a quantity a provider may return.
    pub duration: Tick,
    /// How dangerous the traversal is, 0..=1000: a quantity a provider may return.
    pub risk: i64,
    /// Whether it may be traversed now. Closed is a traversal restriction.
    pub open: bool,
}

impl RouteEdge {
    /// A route of `cost`, taking as long as it costs, with no risk, open.
    pub fn new(from: &str, to: &str, cost: i64) -> Self {
        RouteEdge { from: from.into(), to: to.into(), cost, duration: cost, risk: 0, open: true }
    }
}

/// What the world says of a route it estimated (spec 6.4): the quantities it returns, never a geometry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEstimate {
    pub cost: i64,
    /// The time the whole route takes.
    pub duration: Tick,
    /// The most dangerous stretch of the route.
    pub risk: i64,
    pub path: Vec<String>,
    /// `"closed"` when an edge of it is closed, `"forbidden"` when the destination does not admit the
    /// traveller, and `None` when the route may be taken.
    pub restriction: Option<&'static str>,
}

impl RouteEstimate {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("cost", self.cost.into()),
            ("duration", self.duration.into()),
            ("risk", self.risk.into()),
            ("path", Value::List(self.path.iter().map(|s| s.as_str().into()).collect())),
            ("restriction", self.restriction.map_or(Value::Null, Value::from)),
        ])
    }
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
/// The reference graph world's location sensors (spec 14.3): an event that describes a place (`location.changed`,
/// with the place as `id` and whatever it exposes) teaches whoever may see it how many it holds (`capacity`),
/// who may enter (`access`), what threatens there (`hazard`) and what it is `within`). A field the event does
/// not carry teaches nothing. What the place `offers` is the affordance sensors' predicate, learned from
/// opportunity events as before and from the location query (`AnimusKernel::ask_location`). Agents then use
/// these beliefs with their ordinary goals, actions and decision point.
pub fn location_perception() -> Vec<PerceptionRule> {
    [
        (crate::vocabulary::place::CAPACITY, "capacity"),
        (crate::vocabulary::place::ACCESS, "access"),
        (crate::vocabulary::place::HAZARD, "hazards"),
        (crate::vocabulary::place::WITHIN, "within"),
    ]
    .into_iter()
    .map(|(predicate, field)| PerceptionRule {
        id: format!("perception:place_{field}"),
        event_type: "*".into(),
        subject: PerceptionSource::Payload("id".into()),
        predicate: PerceptionSource::Literal(predicate.into()),
        value: PerceptionSource::Payload(field.into()),
        confidence: 1000,
        confidence_from: None,
        recipients: PerceptionRecipients::Visible,
        expires_after: None,
        evidence_fields: vec![],
        repeat: Default::default(),
    })
    .collect()
}

#[derive(Clone, Debug)]
pub struct ReferenceGraphWorld {
    pub id: String,
    pub read_only: bool,
    pub tick: Tick,
    pub watermark_tick: Tick,
    pub revision: u64,
    /// Semantic locations (spec 14.3), by id. A place a route reaches and nothing has described is bare.
    pub locations: BTreeMap<String, Location>,
    pub routes: BTreeMap<(String, String), RouteEdge>,
    /// `(location, resource) -> total balance`
    pub stocks: BTreeMap<(String, String), i64>,
    /// `reservation_id -> ResourceReservation`
    pub reservations: BTreeMap<String, ResourceReservation>,
    /// The committed events, each numbered once under the world's own ids (`<id>:event:<sequence>`).
    pub events: Vec<Event>,
    pub receipts: BTreeMap<String, Receipt>,
    /// The canonical hash of each command's type and parameters, by command id (NEXUS §9): the same id with another
    /// payload is a conflict, not a replay.
    pub command_hashes: BTreeMap<String, String>,
    next_seq: u64,
    /// Optional fault injection: skip this event sequence to test V-016 gap detection.
    pub inject_gap_at: Option<u64>,
    /// Optional fault injection: fail all operations to test V-017 provider isolation.
    pub unavailable: bool,
    /// Whether the kernel asks this world for the reservations its actors' actions require
    /// (`with_reservation_authority`). Off, the world still reserves on its own `reserve` command.
    pub reservation_authority: bool,
}

impl ReferenceGraphWorld {
    pub fn new(id: &str) -> Self {
        ReferenceGraphWorld {
            id: id.into(),
            read_only: false,
            tick: 0,
            watermark_tick: 1_000_000,
            revision: 0,
            locations: BTreeMap::new(),
            routes: BTreeMap::new(),
            stocks: BTreeMap::new(),
            reservations: BTreeMap::new(),
            events: Vec::new(),
            receipts: BTreeMap::new(),
            command_hashes: BTreeMap::new(),
            next_seq: 1,
            inject_gap_at: None,
            unavailable: false,
            reservation_authority: false,
        }
    }

    /// Makes this world the authority reservations are asked of (NEXUS 13): a required reservation named
    /// `<location>.<resource>` is then one unit of that stock, reserved and released by the world's own `reserve`
    /// and `release` commands.
    pub fn with_reservation_authority(mut self) -> Self {
        self.reservation_authority = true;
        self
    }

    pub fn add_location(&mut self, loc: &str) {
        self.locations.entry(loc.into()).or_insert_with(|| Location::new(loc));
    }

    pub fn add_route(&mut self, from: &str, to: &str, cost: i64, bidirectional: bool) {
        self.add_location(from);
        self.add_location(to);
        self.routes.insert((from.into(), to.into()), RouteEdge::new(from, to, cost));
        if bidirectional {
            self.routes.insert((to.into(), from.into()), RouteEdge::new(to, from, cost));
        }
    }

    /// Describes a place: what it offers, holds, admits and threatens (spec 14.3), and publishes the change so
    /// that whoever may see it learns it (everyone, unless `visible_to` says otherwise).
    pub fn set_location(&mut self, location: Location, visible_to: Option<BTreeSet<String>>) {
        let payload = location.to_value();
        let id = location.id.clone();
        self.locations.insert(id.clone(), location);
        self.revision += 1;
        self.push_event(event::LOCATION_CHANGED, &id, payload, visible_to);
    }

    pub fn location(&self, id: &str) -> Option<&Location> {
        self.locations.get(id)
    }

    /// Sets a route's cost, duration, risk and openness, publishing a change of openness as `set_route_open` does.
    pub fn set_route(&mut self, edge: RouteEdge, visible_to: Option<BTreeSet<String>>) {
        let (from, to, open) = (edge.from.clone(), edge.to.clone(), edge.open);
        self.add_location(&from);
        self.add_location(&to);
        let was = self.routes.get(&(from.clone(), to.clone())).map(|e| e.open);
        self.routes.insert((from.clone(), to.clone()), edge);
        self.revision += 1;
        if was != Some(open) {
            self.push_event(event::ROUTE_STATUS_CHANGED, &format!("route:{from}>{to}"), Value::map([("from", from.into()), ("to", to.into()), ("open", open.into())]), visible_to);
        }
    }

    /// The least-cost route from `from` to `to`: over open edges, or over any edge when `open_only` is false.
    /// Uniform-cost; equal costs keep canonical order. Duration is the time of the whole route, risk its worst
    /// stretch.
    pub fn estimate(&self, from: &str, to: &str, open_only: bool) -> Option<RouteEstimate> {
        let mut best: BTreeMap<String, RouteEstimate> = BTreeMap::new();
        let mut frontier: BTreeSet<(i64, Vec<String>)> = BTreeSet::new();
        frontier.insert((0, vec![from.into()]));
        best.insert(from.into(), RouteEstimate { cost: 0, duration: 0, risk: 0, path: vec![from.into()], restriction: None });
        while let Some((cost, path)) = frontier.pop_first() {
            let cur = path.last()?;
            let so_far = best.get(cur)?;
            if cost > so_far.cost {
                continue;
            }
            if cur == to {
                return Some(so_far.clone());
            }
            let so_far = so_far.clone();
            for ((f, t), edge) in &self.routes {
                if f == cur && (!open_only || edge.open) {
                    let mut np = path.clone();
                    np.push(t.clone());
                    let next = RouteEstimate { cost: cost + edge.cost, duration: so_far.duration + edge.duration, risk: so_far.risk.max(edge.risk), path: np, restriction: None };
                    if best.get(t).map_or(true, |b| next.cost < b.cost) {
                        frontier.insert((next.cost, next.path.clone()));
                        best.insert(t.clone(), next);
                    }
                }
            }
        }
        None
    }

    /// Estimates the route for `who` (anyone when `None`): the least-cost open route, else the least-cost closed
    /// one marked restricted; a destination that does not admit the traveller marks it forbidden.
    pub fn route_for(&self, from: &str, to: &str, who: Option<&str>) -> Option<RouteEstimate> {
        let (estimate, closed) = match self.estimate(from, to, true) {
            Some(e) => (e, false),
            None => (self.estimate(from, to, false)?, true),
        };
        let forbidden = !closed && who.map_or(false, |w| !self.admits(to, w));
        Some(RouteEstimate {
            restriction: if closed {
                Some("closed")
            } else if forbidden {
                Some("forbidden")
            } else {
                None
            },
            ..estimate
        })
    }

    /// Whether the world lets `entity` into `place` (spec 14.3): an undescribed place admits anyone.
    pub fn admits(&self, place: &str, entity: &str) -> bool {
        self.locations.get(place).map_or(true, |l| l.admits(entity))
    }

    /// Whether an entity may travel `from` to `to`: an open route, and the destination's leave to enter.
    pub fn admits_travel(&self, who: Option<&str>, from: &str, to: &str) -> bool {
        self.estimate(from, to, true).is_some() && who.map_or(true, |w| self.admits(to, w))
    }

    /// Whether `owner` may hold one more reservation at `place`, within the place's capacity (spec 14.3).
    pub fn has_room(&self, place: &str, owner: &str) -> bool {
        let Some(capacity) = self.locations.get(place).and_then(|l| l.capacity) else { return true };
        let holds = self.reservations.values().any(|r| r.location == place && r.owner == owner);
        let holders = self.reservations.values().filter(|r| r.location == place && r.owner != owner).map(|r| r.owner.clone()).collect::<BTreeSet<_>>().len() as i64;
        holds || holders < capacity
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

    pub fn checked_available_stock(&self, loc: &str, resource: &str) -> Result<i64> {
        let total = self.stocks.get(&(loc.into(), resource.into())).copied().unwrap_or(0);
        let reserved = self
            .reservations
            .values()
            .filter(|r| r.location == loc && r.resource == resource)
            .try_fold(0i64, |acc, r| acc.checked_add(r.amount))
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "reserved stock arithmetic overflow"))?;
        total.checked_sub(reserved).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "available stock arithmetic overflow"))
    }

    pub fn available_stock(&self, loc: &str, resource: &str) -> i64 {
        self.checked_available_stock(loc, resource).unwrap_or(0)
    }

    /// Expires all reservations whose `expires_tick <= self.tick`, restoring available stock and emitting
    /// `resource.released` with `reason: "EXPIRED"` (spec §11.3, §18; tw 401).
    pub fn expire_reservations(&mut self) -> Vec<String> {
        let expired: Vec<String> = self
            .reservations
            .iter()
            .filter(|(_, r)| r.expires_tick <= self.tick)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            self.reservations.remove(id);
            self.revision += 1;
            self.push_event(
                event::RESOURCE_RELEASED,
                id,
                Value::map([("reservation_id", id.as_str().into()), ("reason", "EXPIRED".into())]),
                None,
            );
        }
        expired
    }

    /// Advances the reference world's logical tick (and watermark if trailing) and expires overdue reservations
    /// (spec §11.3, tw 401).
    pub fn advance_to(&mut self, tick: Tick) -> Vec<String> {
        if tick > self.tick {
            self.tick = tick;
            if self.watermark_tick < tick {
                self.watermark_tick = tick;
            }
        }
        self.expire_reservations()
    }

    fn push_event(&mut self, event_type: &str, subject: &str, payload: Value, visible_to: Option<BTreeSet<String>>) -> u64 {
        let mut seq = self.next_seq;
        if self.inject_gap_at == Some(seq) {
            // Simulate a dropped sequence number for gap-detection testing (V-016).
            seq += 1;
            self.inject_gap_at = None;
        }
        self.next_seq = seq + 1;
        // A change everyone may see is `public`; a change only some may see is `witnessed` and names them under
        // `witnesses` (NEXUS §8), as the ids the kernel's observers carry. Who may read it is NEXUS's one rule.
        let (visibility, payload) = match visible_to {
            None => (PUBLIC_POLICY.to_string(), payload),
            Some(recipients) => {
                // A witnessed event's payload is a map: it carries `witnesses`.
                let mut fields = payload.as_map().cloned().unwrap_or_default();
                fields.insert("witnesses".into(), Value::List(recipients.iter().map(|r| Value::from(r.as_str())).collect()));
                (WITNESSED.to_string(), Value::Map(fields.into()))
            }
        };
        self.events.push(Event {
            event_id: format!("{}:event:{}", self.id, seq),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: vec![subject.into()],
            payload,
            cause_event_ids: Vec::new(),
            correlation_id: None,
            visibility,
            schema_version: 1,
        });
        seq
    }

    /// Least-cost open route between two locations: its cost and its path.
    pub fn route_cost(&self, from: &str, to: &str) -> Option<(i64, Vec<String>)> {
        self.estimate(from, to, true).map(|e| (e.cost, e.path))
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

    fn topology(&self) -> Vec<String> {
        // A graph serves locations, connectivity, routes, conditions (hazards) and opportunities (stocks and
        // offers); it has no geometry, so it does not serve proximity.
        [topology::LOCATIONS, topology::CONNECTIVITY, topology::ROUTE, topology::CONDITIONS, topology::OPPORTUNITIES].iter().map(|s| s.to_string()).collect()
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
        // What each place exposes (spec 14.3), as facts under the same authority; a bare place exposes none.
        for loc in self.locations.values() {
            for (predicate, value) in loc.fields() {
                facts.push(WorldFact {
                    subject: loc.id.clone(),
                    predicate: predicate.into(),
                    arguments: Vec::new(),
                    value,
                    effective_tick: self.tick,
                    revision: rev.clone(),
                    authority: format!("{}.topology", self.id),
                });
            }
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

    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        Ok(self.events.iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }

    fn subscribe(&mut self, filter: &nexus::EventFilter, start_cursor: u64) -> Result<Vec<Event>> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        Ok(self.events.iter().filter(|e| e.sequence > start_cursor && filter.matches(e)).cloned().collect())
    }

    /// The last event's sequence and the revision the snapshot names (`r<n>`).
    fn head(&self) -> Option<(u64, String)> {
        (!self.unavailable).then(|| (self.events.last().map_or(0, |e| e.sequence), format!("r{}", self.revision)))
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
            // What a place exposes (spec 14.3); an unknown place is no place.
            "location" => {
                let place = query.get("location").and_then(Value::as_str).unwrap_or("");
                Ok(self.locations.get(place).map_or(Value::Null, Location::to_value))
            }
            // A route estimated for `who`, when the query names the traveller (spec 6.4).
            "route" => {
                let (from, to) = (query.get("from").and_then(Value::as_str).unwrap_or(""), query.get("to").and_then(Value::as_str).unwrap_or(""));
                let who = query.get("who").and_then(Value::as_str);
                Ok(self.route_for(from, to, who).map(|e| e.to_value()).unwrap_or(Value::Null))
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
        let opt = |k: &str| params.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
        let n = |k: &str| params.get(k).and_then(Value::as_int).unwrap_or(0);
        Ok(match command_type {
            command::RESERVE | command::CONSUME_STOCK => n("amount") > 0 && self.available_stock(s("location"), s("resource")) >= n("amount"),
            command::RELEASE => self.reservations.contains_key(s("reservation_id")),
            command::PRODUCE_STOCK => n("amount") > 0,
            // The world validates travel (spec 6.4, 14.3): an open route, and the destination's leave to enter.
            command::TRAVEL => self.admits_travel(opt("agent_id"), s("from"), s("to")),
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
        // Idempotent receipt lookup (V-009, V-010): the same command again gets its receipt; the same id with another
        // payload is a conflict (NEXUS §9).
        let hash = nexus::json::hash(&Value::map([("type", command_type.into()), ("parameters", params.clone())]));
        if let Some(prev) = self.receipts.get(command_id) {
            if self.command_hashes.get(command_id).map_or(true, |h| *h == hash) {
                return Ok(prev.clone());
            }
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("{command_id} reused with a different payload")));
        }
        self.command_hashes.insert(command_id.into(), hash);
        let s = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let n = |k: &str| params.get(k).and_then(Value::as_int).unwrap_or(0);
        let opt = |k: &str| params.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
        let res = match command_type {
            command::RESERVE => {
                let (res_id, loc, resource, amount, owner) = (s("reservation_id"), s("location"), s("resource"), n("amount"), s("owner"));
                let capacity = self.locations.get(&loc).and_then(|l| l.capacity).filter(|_| !self.has_room(&loc, &owner));
                let avail = self.checked_available_stock(&loc, &resource);
                let expires_tick = params
                    .get("expires_tick")
                    .and_then(Value::as_int)
                    .map(Ok)
                    .unwrap_or_else(|| self.tick.checked_add(100).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "reservation expiry arithmetic overflow")));
                match (avail, expires_tick) {
                    (Err(e), _) | (_, Err(e)) => Err(e),
                    (Ok(avail), _) if amount <= 0 || avail < amount => {
                        Err(NexusError::new(ErrorCode::InsufficientResource, format!("insufficient {resource} at {loc}")))
                    }
                    _ if capacity.is_some() => {
                        let capacity = capacity.unwrap();
                        // Limited capacity (spec 14.3): the place holds no more owners of reservations.
                        Err(NexusError::new(ErrorCode::WorkLimitReached, format!("{loc} holds at most {capacity} owners")))
                    }
                    (Ok(_), Ok(expires_tick)) => {
                        self.reservations.insert(
                            res_id.clone(),
                            ResourceReservation { id: res_id.clone(), location: loc.clone(), resource: resource.clone(), amount, owner, expires_tick },
                        );
                        self.revision += 1;
                        let seq = self.push_event(event::RESOURCE_RESERVED, &loc, Value::map([("reservation_id", res_id.as_str().into()), ("amount", amount.into())]), None);
                        Ok(seq)
                    }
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
                    let next = bal.checked_sub(r.amount).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "stock arithmetic overflow"))?;
                    self.stocks.insert((r.location.clone(), r.resource.clone()), next);
                    self.revision += 1;
                    let seq = self.push_event(event::RESOURCE_CONSUMED, &r.location, Value::map([("resource", r.resource.as_str().into()), ("amount", r.amount.into())]), None);
                    Ok(seq)
                } else {
                    match self.checked_available_stock(&loc, &resource) {
                        Err(e) => Err(e),
                        Ok(avail) if amount <= 0 || avail < amount => {
                            Err(NexusError::new(ErrorCode::InsufficientResource, format!("insufficient {resource} at {loc}")))
                        }
                        Ok(_) => {
                            let bal = self.stocks.get(&(loc.clone(), resource.clone())).copied().unwrap_or(0);
                            match bal.checked_sub(amount) {
                                Some(next) => {
                                    self.stocks.insert((loc.clone(), resource.clone()), next);
                                    self.revision += 1;
                                    let seq = self.push_event(event::RESOURCE_CONSUMED, &loc, Value::map([("resource", resource.as_str().into()), ("amount", amount.into())]), None);
                                    Ok(seq)
                                }
                                None => Err(NexusError::new(ErrorCode::InvalidSchema, "stock arithmetic overflow")),
                            }
                        }
                    }
                }
            }
            command::PRODUCE_STOCK => {
                let (loc, resource, amount) = (s("location"), s("resource"), n("amount"));
                if amount <= 0 {
                    Err(NexusError::new(ErrorCode::InvalidSchema, "produce_stock amount must be positive"))
                } else {
                    let bal = self.stocks.get(&(loc.clone(), resource.clone())).copied().unwrap_or(0);
                    match bal.checked_add(amount) {
                        Some(next) => {
                            self.stocks.insert((loc.clone(), resource.clone()), next);
                            self.revision += 1;
                            let seq = self.push_event(event::RESOURCE_PRODUCED, &loc, Value::map([("resource", resource.as_str().into()), ("amount", amount.into())]), None);
                            Ok(seq)
                        }
                        None => Err(NexusError::new(ErrorCode::InvalidSchema, "stock arithmetic overflow")),
                    }
                }
            }
            command::TRAVEL => {
                let (from, to) = (s("from"), s("to"));
                let refused = opt("agent_id").filter(|who| !self.admits(&to, who));
                if self.route_cost(&from, &to).is_none() {
                    Err(NexusError::new(ErrorCode::PreconditionFailed, format!("no open route from {from} to {to}")))
                } else if let Some(who) = refused {
                    // The access rule is the world's to apply (spec 14.3).
                    Err(NexusError::new(ErrorCode::NotAuthorised, format!("{who} may not enter {to}")))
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

    fn takes_reservations(&self) -> bool {
        self.reservation_authority
    }

    /// One reservation as the world's own `reserve` command: the resource `<location>.<resource>`, the quantity
    /// as the amount, under the reservation's id.
    fn acquire_reservation(&mut self, req: &nexus::Reservation) -> Result<Receipt> {
        let (location, resource) = req.resource.split_once('.').ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("{} is not <location>.<resource>", req.resource)))?;
        let mut params = Value::map([
            ("reservation_id", req.reservation_id.as_str().into()),
            ("location", location.into()),
            ("resource", resource.into()),
            ("amount", req.quantity.into()),
            ("owner", req.owner.as_str().into()),
        ]);
        if let (Some(exp), Value::Map(m)) = (req.expiry_tick, &mut params) {
            m.insert("expires_tick".into(), exp.into());
        }
        self.submit(&req.reservation_id, command::RESERVE, &params)
    }

    fn release_reservation(&mut self, reservation_id: &str, _lease_epoch: u64) -> Result<Receipt> {
        self.submit(&format!("{reservation_id}:release"), command::RELEASE, &Value::map([("reservation_id", reservation_id.into())]))
    }

    fn renew_reservation(&mut self, reservation_id: &str, new_expiry_tick: Tick, _lease_epoch: u64) -> Result<Receipt> {
        if self.unavailable {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("provider {} unavailable", self.id)));
        }
        if self.read_only {
            return Err(NexusError::new(ErrorCode::NotAuthorised, "read-only provider rejects renewal"));
        }
        if new_expiry_tick <= self.tick {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("renewal expiry {new_expiry_tick} must be after tick {}", self.tick)));
        }
        let res = self
            .reservations
            .get_mut(reservation_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown reservation {reservation_id}")))?;
        if res.expires_tick <= self.tick {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("reservation {reservation_id} already expired")));
        }
        res.expires_tick = new_expiry_tick;
        self.revision += 1;
        let mut r = Receipt::new(&format!("{reservation_id}:renew:{new_expiry_tick}"), Status::Completed);
        r.authority_revision = Some(format!("r{}", self.revision));
        Ok(r)
    }

    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(self.clone())
    }
}
