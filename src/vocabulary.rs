//! ANIMUS's part of the one shared vocabulary (NEXUS specification 15; authoring guidance section 6).
//!
//! Three things, and nothing that runs:
//!
//! - the names the kernel itself defines, as a `nexus::Vocabulary` ([`builtin_vocabulary`]), and separately
//!   those of the optional reference world ([`reference_world_vocabulary`]);
//! - every shared name an agent package uses, with where it is used ([`AgentPackage::references`]);
//! - a check of those uses against a vocabulary when a package is loaded
//!   ([`AgentPackage::check_vocabulary`]).
//!
//! The kernel does not need a vocabulary. A package loaded without one loads as it always did (AN-A001).
//!
//! The constants here are the kernel's own spellings: the code that logs an event or reads a message uses
//! them, and the vocabulary is built from them, so there is one list.

use crate::agency::AssignmentStatus;
use crate::beliefs::{PerceptionRule, PerceptionSource};
use crate::content::{perception_to_value, split_fact, AgentPackage};
use crate::kernel::AnimusKernel;
use crate::world_provider::{REFERENCE_WORLD_COMMANDS, REFERENCE_WORLD_EVENTS, topology};
use nexus::{ErrorCode, NexusError, Reference, Result, Symbol, SymbolKind, Value, Vocabulary};

/// The owner of every name the kernel defines.
pub const VOCABULARY_OWNER: &str = "animus:core";
/// The version those definitions are taken from: the crate's.
pub const VOCABULARY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The fact the planner supplies from the agent record (spec 10.2): where the agent is. Content reads it like
/// any belief; its predicate is a name the kernel defines.
pub const LOCATION_FACT: &str = "agent.location";

/// What a place exposes (spec 14.3) and the estimate of a route to it (spec 6.4): the predicates the kernel
/// teaches from the reference world's `location.changed` events and from a world's answer to a location or a
/// route query made on an actor's behalf (`AnimusKernel::ask_location`, `AnimusKernel::ask_route`). The place
/// is the subject of each.
pub mod place {
    /// What the place offers: the affordance sensors' own predicate, for a place as for an opportunity. The
    /// location query teaches it of a place; the sensors keep their definition of it.
    pub const OFFERS: &str = crate::life::AFFORDANCE_OFFERS;
    /// How many owners may hold a reservation there at once.
    pub const CAPACITY: &str = "capacity";
    /// Who may enter.
    pub const ACCESS: &str = "access";
    /// What threatens there.
    pub const HAZARD: &str = "hazard";
    /// The place it is inside.
    pub const WITHIN: &str = "within";
    /// The estimate of a route to the place, as the world returned it.
    pub const ROUTE: &str = "route";
}

macro_rules! kernel_events {
    ($($konst:ident = $name:literal, $correlation:literal;)*) => {
        /// The event types the kernel writes to its event log (spec 19). Another part reads them through the
        /// provider contract (`nexus::Provider::read_events`).
        pub mod event {
            $(pub const $konst: &str = $name;)*
        }
        /// `(event type, what its correlation id identifies)`.
        const KERNEL_EVENTS: &[(&str, &str)] = &[$(($name, $correlation)),*];
    };
}

kernel_events! {
    AGENT_RETIRED = "agent.retired", "retirement operation";
    ACTIVITY_STARTED = "activity.started", "activity";
    ACTIVITY_SUSPENDED = "activity.suspended", "activity";
    ACTIVITY_RESUMED = "activity.resumed", "activity";
    ROUTINE_OCCURRENCE_CREATED = "routine.occurrence_created", "routine occurrence";
    INTENT_TIMEOUT = "intent.timeout", "intent";
    INTENT_CANCELLED = "intent.cancelled", "intent";
    INTERRUPTION_DEFERRED = "interruption.deferred", "intent";
    OBSERVATION_BACKLOG = "observation.backlog", "the number of committed events carried";
    OBSERVATION_STALE = "observation.stale", "stale observation";
    DECISION_DEFERRED = "decision.deferred", "actor";
    DECISION_RECORD_DROPPED = "decision.record_dropped", "decision job";
    GOAL_SELECTED = "goal.selected", "goal";
    GOAL_HELD = "goal.held", "goal";
    GOAL_REJECTED = "goal.rejected", "decision profile";
    PLAN_GENERATED = "plan.generated", "goal";
    PLAN_GROUNDED = "plan.grounded", "action";
    PLAN_REJECTED = "plan.rejected", "goal";
    ACTION_COOLDOWN = "action.cooldown", "plan step";
    FIDELITY_CHANGED = "fidelity.changed", "fidelity profile";
    RELATIONSHIP_SUMMARIZED = "relationship.summarized", "relationship summary";
    MEMBERSHIP_PROJECTED = "membership.projected", "institution";
    CAPABILITY_PROJECTED = "capability.projected", "capability";
    LOCATION_PROJECTED = "location.projected", "place";
    BELIEF_PROJECTED = "belief.projected", "belief";
    GOAL_PROJECTED = "goal.projected", "goal";
    GOAL_UNKNOWN = "goal.unknown", "goal";
    GOAL_PUT = "goal.put", "goal";
    NARRATIVE_REQUEST = "narrative.request", "narrative request";
    PROVIDER_RESYNCHRONIZED = "provider.resynchronized", "provider stream, old cursor -> new cursor";
    ASSIGNMENT_REJECTED = "assignment.rejected", "assignment";
    COLLECTIVE_ESCALATED = "collective.escalated", "collective";
    RESERVATION_CONFLICT = "reservation.conflict", "resource";
    RESERVATION_EXPIRED = "reservation.expired", "reservation";
    RESERVATION_RENEWED = "reservation.renewed", "reservation";
    TEMPORAL_CHANGED = "temporal.changed", "goal or agent";
    OUTCOME_REJECTED = "outcome.rejected", "intent";
    TRANSACTION_DISCARDED = "transaction.discarded", "decision transaction";
    PROPOSAL_PROPOSED = "proposal.proposed", "proposal";
    PROPOSAL_COUNTERED = "proposal.countered", "proposal";
    PROPOSAL_ACCEPTED = "proposal.accepted", "proposal";
    PROPOSAL_REJECTED = "proposal.rejected", "proposal";
    PROPOSAL_EXPIRED = "proposal.expired", "proposal";
    PROPOSAL_COMMITTED = "proposal.committed", "proposal";
}

/// What a collective's leader is told (addendum A5.3: "Propagate outcomes upward only through permitted reports").
pub mod collective {
    /// An assignment of the collective that ended badly and that the collective's configured response hands up:
    /// the leader comes to believe `<collective>.assignment_escalated = <the assignment's status>`, with the
    /// assignment and the reason as evidence.
    pub const ASSIGNMENT_ESCALATED: &str = "assignment_escalated";
}

/// The names of a negotiation between two actors (BA-CAR-001 AN-07). A proposal and each answer to it is an
/// actor's intent of one of the four action types below, which the kernel itself carries out in its tick against
/// the proposal ledger; what one party put reaches the other as an observation.
pub mod negotiation {
    /// An actor offers terms to another. Parameters: [`COUNTERPARTY`], [`TERMS`], and optionally
    /// [`EXPIRES_TICK`], [`RESERVATIONS`], [`CAPABILITIES`], [`COMMIT_ACTION`] and [`MAX_REVISIONS`].
    pub const PROPOSE: &str = "proposal.propose";
    /// A party puts other terms. Parameters: [`PROPOSAL_ID`], [`REVISION`] (the revision it answers), [`TERMS`].
    pub const COUNTER: &str = "proposal.counter";
    /// A party authorises the terms on the table. Parameters: [`PROPOSAL_ID`], [`REVISION`].
    pub const ACCEPT: &str = "proposal.accept";
    /// A party ends the proposal. Parameters: [`PROPOSAL_ID`], and optionally [`REVISION`] and [`REASON`].
    pub const REJECT: &str = "proposal.reject";
    /// The four message actions.
    pub const MESSAGES: [&str; 4] = [PROPOSE, COUNTER, ACCEPT, REJECT];
    /// Whether `action_type` is one of the messages the kernel carries out itself.
    pub fn is_message(action_type: &str) -> bool {
        MESSAGES.contains(&action_type)
    }

    pub const PROPOSAL_ID: &str = "proposal_id";
    pub const COUNTERPARTY: &str = "counterparty";
    /// A map of the proposal's terms. The reference rule reads the integer ones.
    pub const TERMS: &str = "terms";
    pub const REVISION: &str = "revision";
    /// The tick at which a proposal nobody has settled lapses.
    pub const EXPIRES_TICK: &str = "expires_tick";
    /// The resources the proposal holds reserved while it is open (a list of names).
    pub const RESERVATIONS: &str = "reservations";
    /// The capabilities each party must hold to authorise it (a list of names).
    pub const CAPABILITIES: &str = "capabilities";
    /// The world action the commitment is: named, the commitment is effective only when that action's outcome
    /// is committed. It is issued as the proposer's own intent, with [`PROPOSAL_ID`], [`COUNTERPARTY`] and
    /// [`TERMS`] as its parameters.
    pub const COMMIT_ACTION: &str = "commit_action";
    /// How many revisions the proposal may reach; at the last, a party that objects rejects.
    pub const MAX_REVISIONS: &str = "max_revisions";
    pub const REASON: &str = "reason";

    /// What a party believes of the terms last put to it: `<proposal>.proposal_offer` is a map of `revision`,
    /// `by` (who put them) and `terms`. A party answers the revision it has perceived, and no other.
    pub const OFFER: &str = "proposal_offer";

    /// The reference rule's reading of an actor's preferences: `offer.<term>.min` and `offer.<term>.max` bound
    /// what it authorises for the integer term `<term>`.
    pub const PREFERENCE_PREFIX: &str = "offer.";
    /// The revisions a proposal may reach when it names no limit.
    pub const DEFAULT_MAX_REVISIONS: u64 = 8;
}

/// The event type logged when an assignment enters `status` (A5.2): `assignment.<status>`.
pub fn assignment_event(status: AssignmentStatus) -> String {
    format!("assignment.{}", status.as_str())
}

/// The world's names the kernel uses and does not define (D6: the `core:` names are the world's). EDICT
/// publishes them in its vocabulary under `edict:core`; a host's own world that owns the same state uses the
/// same names, and the kernel reads and writes no other.
pub mod world {
    /// The action that sets one dimension of the relationship from one entity to another. Parameters:
    /// `from`, `to`, `dimension` and `value` (addendum A8: the kernel asks, the world changes).
    pub const SET_DIMENSION: &str = "core:set_dimension";
    /// The action that records what a holder believes (NEXUS §7: persistent beliefs are the world's in the
    /// integrated profile, with authorised updates from agency; addendum A3, A11). Parameters: `holder` (a world
    /// individual), `proposition` (`{subject, predicate, value}`, what the holder asserts in its own words) or
    /// `fact` (a world record the belief is about), `confidence` (0..=1000), and optionally `source` and
    /// `channel` (where the holder learned it).
    pub const SET_BELIEF: &str = "core:set_belief";
    /// Several beliefs of one holder as one command (EDICT's own name; NEXUS 16: bulk, not a record at a time).
    pub const SET_BELIEFS: &str = "core:set_beliefs";
    /// One event for a batch of a holder's beliefs (EDICT's own name).
    pub const BELIEFS_UPDATED: &str = "beliefs.updated";
    /// The event a world commits when a holder's belief changes, as `core:set_belief` commits it. The holder
    /// and what the belief is about are its subjects, in that order; the payload holds `id`, `holder`,
    /// `subject`, `predicate`, `value`, `confidence` and, when the world says so, `sources` and `fact`. Its
    /// visibility is the holder's own belief policy ([`belief_policy`]), so only the holder reads it.
    pub const BELIEF_UPDATED: &str = "belief.updated";
    /// The observer policy a world scopes a holder's beliefs to begins with this; the rest is the holder
    /// ([`belief_policy`]). An actor's observer holds its own, and whatever else the host granted it (I-06).
    pub const BELIEF_POLICY_PREFIX: &str = "belief:";
    /// The observer policy under which only `holder` reads what it believes: the policy of its `belief.updated`
    /// events and of the answer to `SharedQuery::Beliefs`.
    pub fn belief_policy(holder: &str) -> String {
        format!("{BELIEF_POLICY_PREFIX}{holder}")
    }
    /// The action that sets or cancels an individual's goal (NEXUS §7: persistent goals are the world's in the
    /// integrated profile, with authorised updates from agency; addendum A3, A11). Parameters: `individual` (a
    /// world individual) and `name` (the goal); with `status` `cancelled` it ends a goal the individual holds,
    /// and the world refuses one it does not. The world itself completes or expires what stays active.
    pub const SET_GOAL: &str = "core:set_goal";
    /// The events a world commits for an individual's goal: `goal.set` as `core:set_goal` commits it,
    /// `goal.cancelled` as the command with `status: cancelled` commits it, and `goal.completed` and
    /// `goal.expired` by the world's own evaluation. The individual is the subject; the payload holds `id`,
    /// `individual` and `name`. All four are public.
    pub const GOAL_SET: &str = "goal.set";
    pub const GOAL_CANCELLED: &str = "goal.cancelled";
    pub const GOAL_COMPLETED: &str = "goal.completed";
    pub const GOAL_EXPIRED: &str = "goal.expired";
    /// The event a world commits when a relationship dimension changes. The two parties are its subjects, in
    /// the order `from`, `to`; the payload holds `dimension` and `value`.
    pub const RELATIONSHIP_DIMENSION_CHANGED: &str = "relationship.dimension_changed";
    /// The event a world commits when an individual arrives at a place, as `core:relocate_individual` does.
    /// The individual and the place are its subjects, in that order; the payload holds `individual` and
    /// `place`. It is public. The kernel writes an actor's location from it (AUTH-005: the record follows its
    /// individual).
    pub const INDIVIDUAL_ARRIVED: &str = "individual.arrived";
    /// The attribute of an individual's record that says where it is (EDICT's own name). Asked as
    /// `SharedQuery::EntityAttr` when an actor with no location of its own is taken up beside the stream.
    pub const PLACE_ATTR: &str = "place_id";
    /// The action that makes an individual a member of an institution. Parameters: `institution` and
    /// `individual` (addendum A3, A5.1: membership is the world's; the kernel asks, the world changes).
    pub const ADD_MEMBER: &str = "core:add_member";
    /// The action that ends a membership. Parameters: `institution` and `individual`.
    pub const REMOVE_MEMBER: &str = "core:remove_member";
    /// The events a world commits when a membership starts or ends. The institution and the individual are
    /// its subjects, in that order; the payload holds the membership's `id`.
    pub const MEMBERSHIP_STARTED: &str = "membership.started";
    pub const MEMBERSHIP_ENDED: &str = "membership.ended";
    /// The action that lets a subject do an action, or stops it. Parameters: `subject`, `action`, `effect`
    /// (`allow` or `deny`) (addendum A8: the capabilities that decide whether an action is allowed are the
    /// world's; the kernel asks, the world changes).
    pub const GRANT_AUTHORITY: &str = "core:grant_authority";
    /// The action that ends a grant. Parameter: `grant`, the grant's id.
    pub const REVOKE_AUTHORITY: &str = "core:revoke_authority";
    /// The event a world commits when it grants authority. The subject is the event's subject; the payload
    /// holds the grant's `id` and its `effect`, and, for an actor to know what it was granted, the `action`.
    pub const AUTHORITY_GRANTED: &str = "authority.granted";
    /// The event a world commits when it revokes a grant. The grant and the subject are its subjects, in that
    /// order; the payload holds the grant's `id` and, for an actor to know what it lost, the `action`.
    pub const AUTHORITY_REVOKED: &str = "authority.revoked";
}

/// The messages of the C ABI (spec 16): what `al_receive` accepts and what `al_poll` then returns.
///
/// `agent.create` and `agent.created` are an action and an event of the shared vocabulary. The other three are
/// the kinds of message the specification itself names: an inbound event is an `observation`, an executor is
/// handed an `intent` (the envelope of spec 11.1, as the journal writes it) and answers with an `outcome` (spec
/// 11.2). They name the form of a message, not something that exists or happens in a game, and are no symbols.
pub mod message {
    /// The field of every message that says which kind it is.
    pub const TYPE: &str = "type";
    pub const AGENT_CREATE: &str = "agent.create";
    pub const AGENT_RETIRE: &str = "agent.retire";
    pub const AGENT_CREATED: &str = "agent.created";
    /// Inbound: one observation for one recipient, in the fields `Observation::to_value` writes.
    pub const OBSERVATION: &str = "observation";
    /// Outbound: an intent for its executor, in the fields `ActionIntent::to_value` writes. Handed out once.
    pub const INTENT: &str = "intent";
    /// Inbound: an executor's report on an intent, in the fields `ActionOutcome::to_value` writes, with the
    /// reporter's `executor_id` and `execution_epoch` when it says who it is.
    pub const OUTCOME: &str = "outcome";
    /// Outbound: a request that an intent's executor stop it (addendum A4.5: "Request suspension or cancellation
    /// through the execution coordinator"), with `intent_id` and `reason`. Handed out once; the executor answers with
    /// the intent's `outcome`.
    pub const CANCEL: &str = "cancel";
    /// Inbound: urgent work that interrupts an actor's activities in a conflict scope (spec 15: "Interrupt: Request an
    /// execution safe point or cancellation"; addendum A4.5), with `agent_id`, `conflict_scope` and `cause`. Each
    /// interruptible activity of the actor in the scope is suspended: an intent no executor has taken is withdrawn, the
    /// executor of an interruptible one under way is handed a `cancel`, and an uninterruptible one under way runs to its
    /// outcome (spec 9.2). Refused (`AL_INVALID_STATE`), with nothing changed, when an activity in the scope cannot be
    /// interrupted.
    pub const INTERRUPT: &str = "interrupt";
    pub const CONFLICT_SCOPE: &str = "conflict_scope";
    pub const CAUSE: &str = "cause";
    pub const EXECUTOR_ID: &str = "executor_id";
    pub const EXECUTION_EPOCH: &str = "execution_epoch";
    pub const AGENT_ID: &str = "agent_id";
    pub const ARCHETYPE: &str = "archetype";
    pub const OBSERVER_POLICIES: &str = "observer_policies";
    /// The starting levels of a new actor's needs, when `agent.create` names any (a promoted actor enters with the
    /// levels its promotion declares).
    pub const NEEDS: &str = "needs";
}

fn field(name: &str, kind: &str) -> Value {
    Value::map([("name", name.into()), ("type", kind.into())])
}

/// Every name the kernel itself defines and that content, a host or another part may use, owned by
/// [`VOCABULARY_OWNER`] at [`VOCABULARY_VERSION`].
///
/// - `event`: the types the kernel logs, and `agent.created`, which `al_poll` returns.
/// - `action`: `agent.create`, which `al_receive` acts on, and the four messages of a negotiation. (The C ABI's
///   `observation`, `intent` and `outcome` are kinds of message, not symbols: see [`message`].)
/// - `predicate`: where the agent is; what the kernel's own sensors teach (the reference `open` sensor, the three
///   an opportunity is described by, and the five a place is described by); and the estimate of a route to a
///   place, which a query teaches. A predicate taught by a sensor and by a query has one definition saying both.
///
/// The kernel defines no name of any other kind. `scheduled.<kind>` events are left out: their second half is
/// whatever the caller of `schedule_event` passed.
pub fn builtin_vocabulary() -> Vocabulary {
    let mut v = Vocabulary::new();
    let mut define = |kind: SymbolKind, id: &str, definition: Value| {
        let symbol = Symbol::new(kind, id, VOCABULARY_OWNER, VOCABULARY_VERSION, definition).expect("the kernel's own names are valid symbols");
        v.define(symbol).expect("the kernel defines each of its names once");
    };

    // As `read_events` delivers them: the affected entity is the actor and the subject, the payload holds the
    // reason code, and the correlation id identifies what the event is about.
    let logged = |correlation: &str, fields: Vec<Value>| Value::map([("fields", Value::List(fields)), ("correlation", correlation.into())]);
    let optional = |name: &str, kind: &str| Value::map([("name", name.into()), ("type", kind.into()), ("optional", true.into())]);
    for (name, correlation) in KERNEL_EVENTS {
        // A decision's events also say which provider answered the subject's stage and the work it spent, written
        // when the subject resolved to a decision profile (addendum A6.1, A12).
        let fields = match *name {
            event::GOAL_SELECTED | event::GOAL_REJECTED | event::PLAN_GENERATED | event::PLAN_REJECTED => vec![field("reason", "string"), optional("provider", "string"), optional("work", "int")],
            _ => vec![field("reason", "string")],
        };
        define(SymbolKind::Event, name, logged(correlation, fields));
    }
    for status in AssignmentStatus::ALL {
        define(SymbolKind::Event, &assignment_event(status), logged("assignment", vec![field("reason", "string")]));
    }

    define(
        SymbolKind::Action,
        message::AGENT_CREATE,
        Value::map([(
            "parameters",
            Value::List(vec![
                field(message::AGENT_ID, "string"),
                Value::map([("name", message::ARCHETYPE.into()), ("type", "string".into()), ("optional", true.into())]),
                // What the host lets the actor read besides its own beliefs and what is public or witnessed (I-06).
                Value::map([("name", message::OBSERVER_POLICIES.into()), ("type", "list".into()), ("optional", true.into())]),
                // The starting levels of the actor's needs (a promoted actor enters with the declared levels).
                Value::map([("name", message::NEEDS.into()), ("type", "map".into()), ("optional", true.into())]),
            ]),
        )]),
    );
    define(SymbolKind::Action, message::AGENT_RETIRE, Value::map([("parameters", Value::List(vec![field(message::AGENT_ID, "string")]))]));
    define(SymbolKind::Event, message::AGENT_CREATED, Value::map([("fields", Value::List(vec![field(message::AGENT_ID, "string")]))]));
    // The four messages of a negotiation, each an actor's intent the kernel carries out itself (AN-07).
    let optional_parameter = |name: &str, kind: &str| Value::map([("name", name.into()), ("type", kind.into()), ("optional", true.into())]);
    define(
        SymbolKind::Action,
        negotiation::PROPOSE,
        Value::map([(
            "parameters",
            Value::List(vec![
                field(negotiation::COUNTERPARTY, "string"),
                field(negotiation::TERMS, "map"),
                optional_parameter(negotiation::EXPIRES_TICK, "int"),
                optional_parameter(negotiation::RESERVATIONS, "list"),
                optional_parameter(negotiation::CAPABILITIES, "list"),
                optional_parameter(negotiation::COMMIT_ACTION, "string"),
                optional_parameter(negotiation::MAX_REVISIONS, "int"),
            ]),
        )]),
    );
    define(SymbolKind::Action, negotiation::COUNTER, Value::map([("parameters", Value::List(vec![field(negotiation::PROPOSAL_ID, "string"), field(negotiation::REVISION, "int"), field(negotiation::TERMS, "map")]))]));
    define(SymbolKind::Action, negotiation::ACCEPT, Value::map([("parameters", Value::List(vec![field(negotiation::PROPOSAL_ID, "string"), field(negotiation::REVISION, "int")]))]));
    define(
        SymbolKind::Action,
        negotiation::REJECT,
        Value::map([("parameters", Value::List(vec![field(negotiation::PROPOSAL_ID, "string"), optional_parameter(negotiation::REVISION, "int"), optional_parameter(negotiation::REASON, "string")]))]),
    );

    let (_, location) = split_fact(LOCATION_FACT).expect("subject.predicate");
    // Where an actor is is a place: a name, held as its label. Text it is not, and typed as text it was filled into
    // every action bound to a place and compared letter by letter.
    define(SymbolKind::Predicate, location, Value::map([("fact", LOCATION_FACT.into()), ("type", "entity".into())]));
    // A sensor the kernel supplies teaches a fixed predicate: the reference `open` sensor, the three an
    // opportunity is described by, and the five a place is described by. The rule is the definition. Where the
    // kernel also asks the world for the same thing on an actor's behalf (`AnimusKernel::ask_location`), the
    // definition says so: one name, one definition.
    // (`offers` is left as the affordance sensors define it: the location query teaches it too, and a name
    // keeps the definition it has.)
    let asked = |predicate: &str| match predicate {
        place::CAPACITY => Some(("location", "capacity", "int")),
        place::ACCESS => Some(("location", "access", "list")),
        place::HAZARD => Some(("location", "hazards", "list")),
        place::WITHIN => Some(("location", "within", "string")),
        _ => None,
    };
    for rule in std::iter::once(PerceptionRule::reference_open()).chain(crate::life::affordance_perception()).chain(crate::world_provider::location_perception()) {
        if let PerceptionSource::Literal(Value::Str(predicate)) = &rule.predicate {
            let mut definition = std::collections::BTreeMap::from([("sensor".into(), perception_to_value(&rule))]);
            if let Some((query, field, kind)) = asked(predicate) {
                definition.extend([("query".into(), query.into()), ("field".into(), field.into()), ("type".into(), kind.into())]);
            }
            define(SymbolKind::Predicate, predicate, Value::Map(definition.into()));
        }
    }
    // The estimate of a route to a place, which only a query teaches.
    define(SymbolKind::Predicate, place::ROUTE, Value::map([("query", "route".into()), ("type", "map".into())]));
    // The terms last put to a party of a proposal: the subject is the proposal.
    define(SymbolKind::Predicate, negotiation::OFFER, Value::map([("report", "proposal".into()), ("type", "map".into())]));
    // What a collective's leader is told of an assignment handed up to it: the subject is the collective.
    define(SymbolKind::Predicate, collective::ASSIGNMENT_ESCALATED, Value::map([("report", "assignment".into()), ("type", "string".into())]));
    v
}

/// The owner of the names the reference graph world defines. They are a world's names, not the kernel's: a
/// project whose world is something else does not load them.
pub const REFERENCE_WORLD_OWNER: &str = "animus:reference_world";

/// The owner of the shared topology capability names: the kinds of space a world can serve (spec 6.4). Ruled
/// 2026-12-04 (D6 follow-up): the world knows and describes its facts, so the names are the world's, with the
/// world engine as their owner. The kernel and its reference world use the names and do not own them.
pub const TOPOLOGY_OWNER: &str = "edict:topology";

/// The names of the optional reference world provider (ARC-004), for a project that puts it in the world slot:
/// the commands it accepts as `action` symbols with their parameters, and the events it emits as `event`
/// symbols with their payload fields. Owned by [`REFERENCE_WORLD_OWNER`] at [`VOCABULARY_VERSION`].
///
/// It shares no name with [`builtin_vocabulary`]. Its `open` fact is the kernel's `open` predicate, which the
/// kernel's vocabulary defines; its `stock.<resource>` facts take their second half from content.
pub fn reference_world_vocabulary() -> Vocabulary {
    let mut v = Vocabulary::new();
    let typed = |fields: &[(&str, &str, bool)]| {
        Value::List(
            fields
                .iter()
                .map(|(name, kind, optional)| {
                    let mut f = vec![("name", Value::from(*name)), ("type", Value::from(*kind))];
                    if *optional {
                        f.push(("optional", true.into()));
                    }
                    Value::map(f)
                })
                .collect(),
        )
    };
    for (kind, list, table) in [(SymbolKind::Action, "parameters", REFERENCE_WORLD_COMMANDS), (SymbolKind::Event, "fields", REFERENCE_WORLD_EVENTS)] {
        for (name, fields) in table {
            let symbol = Symbol::new(kind, name, REFERENCE_WORLD_OWNER, VOCABULARY_VERSION, Value::map([(list, typed(fields))])).expect("the reference world's names are valid symbols");
            v.define(symbol).expect("the reference world defines each of its names once");
        }
    }
    // The kinds of topology a world can serve (spec 6.4), as `capability` names a provider advertises and a
    // consumer asks for. The names are the world's ([`TOPOLOGY_OWNER`], D6 ruled 2026-12-04), not this world's
    // own: it serves five of the six and republishes them. Which a world serves is its own to say
    // (`WorldProvider::topology`); this one does not serve proximity.
    for (name, label) in [
        (topology::LOCATIONS, "Semantic locations and containment"),
        (topology::CONNECTIVITY, "Connectivity and traversal cost"),
        (topology::ROUTE, "Route estimation and route validation"),
        (topology::PROXIMITY, "Spatial queries and proximity"),
        (topology::CONDITIONS, "Environmental conditions"),
        (topology::OPPORTUNITIES, "Resource availability and interaction opportunities"),
    ] {
        let symbol = Symbol::new(SymbolKind::Capability, name, TOPOLOGY_OWNER, VOCABULARY_VERSION, Value::Map(std::collections::BTreeMap::new().into()))
            .expect("a topology name is a valid symbol")
            .with_label(label);
        v.define(symbol).expect("each name is defined once");
    }
    v
}

/// Collects references in order, each `(kind, name, place)` once.
#[derive(Default)]
struct Uses(Vec<Reference>, std::collections::BTreeSet<Reference>);

impl Uses {
    fn name(&mut self, kind: SymbolKind, id: &str, at: &str) {
        if id.is_empty() {
            return;
        }
        let r = Reference::new(kind, id, at);
        // The set answers "already collected" without reading every reference collected so far.
        if self.1.insert(r.clone()) {
            self.0.push(r);
        }
    }

    /// A fact key (`subject.predicate`): the predicate is the shared name. The subject is one entity, a
    /// parameter, or the agent itself.
    fn fact<'a, K: AsRef<str> + 'a>(&mut self, keys: impl IntoIterator<Item = &'a K>, at: &str) {
        for key in keys {
            if let Some((_, predicate)) = split_fact(key.as_ref()) {
                self.name(SymbolKind::Predicate, predicate, at);
            }
        }
    }
}

impl AgentPackage {
    /// Every use of a shared name in the package: its kind, its name, and the definition that uses it as
    /// `<section>/<definition id>` (the paths `validate` reports under). In section order; a name used twice by
    /// one definition is listed once for it.
    ///
    /// A package can name symbols of four kinds:
    ///
    /// - `predicate`: the predicate half of every fact key (split at its last dot, as the kernel splits it) in a
    ///   goal's desired state, eligibility and belief terms, and in an action's preconditions and predicted
    ///   effects; what a parameter's candidates are believed, ranked by and also believed; an inference rule's
    ///   premises and output; an agent's initial beliefs; the fixed predicate a perception rule teaches; the
    ///   predicate a decay rule covers; and a collective's target, score and assignment beliefs.
    /// - `action`: each action the package defines (an intent carries its id as the action type), and each
    ///   action a profile or a failure cooldown names.
    /// - `event`: the event type a perception rule matches.
    /// - `capability`: what an action or a collective requires and what an agent holds.
    ///
    /// Not listed: names private to the kernel (needs, goals, rules, profiles, collectives), single entities
    /// (agents, subjects, places, groups), the wildcard `*`, and values.
    pub fn references(&self) -> Vec<Reference> {
        let mut uses = Uses::default();
        for g in &self.goals {
            let at = format!("goals/{}", g.id);
            uses.fact(g.desired_state.keys(), &at);
            uses.fact(g.eligibility.keys(), &at);
            if let Some(comp) = self.goal_completion_predicates.get(&g.id) {
                uses.fact(comp.keys(), &at);
            }
            uses.fact(
                g.terms.iter().filter_map(|t| match &t.input {
                    crate::motivation::UtilityInput::Belief(key) => Some(key),
                    _ => None,
                }),
                &at,
            );
            for t in &g.terms {
                if let crate::motivation::UtilityInput::Belief(key) = &t.input {
                    if let Some((_, predicate)) = crate::motivation::through(key).and_then(|(named_by, _)| split_fact(named_by)) {
                        uses.name(SymbolKind::Predicate, predicate, &at);
                    }
                }
            }
        }
        for a in &self.actions {
            let at = format!("actions/{}", a.id);
            uses.name(SymbolKind::Action, &a.id, &at);
            for p in &a.parameters {
                uses.name(SymbolKind::Predicate, &p.believed, &at);
                if let Some(rank) = &p.rank_by {
                    uses.name(SymbolKind::Predicate, rank, &at);
                }
                for (predicate, _) in &p.also {
                    uses.name(SymbolKind::Predicate, predicate, &at);
                }
            }
            uses.fact(a.preconditions.keys(), &at);
            uses.fact(a.predicted_effects.keys(), &at);
            for c in &a.required_capabilities {
                uses.name(SymbolKind::Capability, c, &at);
            }
        }
        for r in &self.inference_rules {
            let at = format!("inference_rules/{}", r.id);
            for (_, predicate, _) in &r.premises {
                uses.name(SymbolKind::Predicate, predicate, &at);
            }
            uses.name(SymbolKind::Predicate, &r.output_predicate, &at);
        }
        for a in &self.agents {
            let at = format!("agents/{}", a.id);
            for c in &a.capabilities {
                uses.name(SymbolKind::Capability, c, &at);
            }
            for b in &a.beliefs {
                uses.name(SymbolKind::Predicate, &b.predicate, &at);
            }
        }
        for p in &self.profiles {
            let at = format!("profiles/{}", p.id);
            for a in &p.actions {
                uses.name(SymbolKind::Action, a, &at);
            }
        }
        for r in &self.perception_rules {
            let at = format!("perception_rules/{}", r.id);
            if r.event_type != "*" {
                uses.name(SymbolKind::Event, &r.event_type, &at);
            }
            if let PerceptionSource::Literal(Value::Str(predicate)) = &r.predicate {
                uses.name(SymbolKind::Predicate, predicate, &at);
            }
        }
        for r in &self.learning_rules {
            let at = format!("learning_rules/{}", r.sensor.id);
            uses.name(SymbolKind::Event, &r.sensor.event_type, &at);
            uses.name(SymbolKind::Predicate, r.predicate(), &at);
            uses.fact(r.given.keys(), &at);
        }
        for action in self.action_failure_cooldowns.keys() {
            uses.name(SymbolKind::Action, action, &format!("action_failure_cooldowns/{action}"));
        }
        for d in &self.activities {
            let at = format!("activities/{}", d.id);
            for c in &d.required_capabilities {
                uses.name(SymbolKind::Capability, c, &at);
            }
        }
        for r in &self.belief_decay {
            if r.predicate != "*" {
                uses.name(SymbolKind::Predicate, &r.predicate, &format!("belief_decay/{}", r.id));
            }
        }
        for c in &self.collectives {
            let at = format!("collectives/{}", c.id);
            uses.name(SymbolKind::Predicate, &c.target_believed, &at);
            for (predicate, _) in &c.score {
                uses.name(SymbolKind::Predicate, predicate, &at);
            }
            uses.name(SymbolKind::Predicate, &c.assigns, &at);
            for cap in &c.required_capabilities {
                uses.name(SymbolKind::Capability, cap, &at);
            }
        }
        uses.0
    }

    /// Checks every shared name the package uses against `vocabulary`. Fails with `UNKNOWN_REFERENCE` if any
    /// names nothing; the error's details hold `package_id` and `unresolved`, a list of every such use as
    /// `{kind, id, at}`, in the order of [`AgentPackage::references`].
    ///
    /// The vocabulary is used as given. For the kernel's own names to resolve, it must hold
    /// [`builtin_vocabulary`].
    pub fn check_vocabulary(&self, vocabulary: &Vocabulary) -> Result<()> {
        let missing = vocabulary.check(&self.references());
        if missing.is_empty() {
            return Ok(());
        }
        let listed: Vec<String> = missing.iter().map(|r| format!("{} {} at {}", r.kind.as_str(), r.id, r.at)).collect();
        Err(NexusError::new(ErrorCode::UnknownReference, format!("package {} uses {} name(s) the vocabulary does not define: {}", self.package_id, missing.len(), listed.join("; ")))
            .with_details(Value::map([("package_id", self.package_id.as_str().into()), ("unresolved", Value::List(missing.iter().map(Reference::to_value).collect()))])))
    }

    /// Reads a package as [`AgentPackage::from_value`] does, then checks it with
    /// [`AgentPackage::check_vocabulary`].
    pub fn from_value_with_vocabulary(v: &Value, vocabulary: &Vocabulary) -> Result<AgentPackage> {
        let package = AgentPackage::from_value(v)?;
        package.check_vocabulary(vocabulary)?;
        Ok(package)
    }

    /// Checks the package with [`AgentPackage::check_vocabulary`], then starts a kernel as
    /// [`AgentPackage::instantiate`] does. The kernel keeps nothing of the vocabulary.
    pub fn instantiate_with_vocabulary(&self, vocabulary: &Vocabulary) -> Result<AnimusKernel> {
        self.check_vocabulary(vocabulary)?;
        self.instantiate()
    }
}
