//! ANIMUS's part of the one shared vocabulary (NEXUS specification 15; authoring guidance section 6): the names
//! the kernel itself defines, as a `nexus::Vocabulary` ([`builtin_vocabulary`]).
//!
//! The kernel does not need a vocabulary to run (AN-A001).
//!
//! The constants here are the kernel's own spellings: the code that logs an event or reads a message uses
//! them, and the vocabulary is built from them, so there is one list.

use crate::agency::AssignmentStatus;
use crate::beliefs::{PerceptionRule, PerceptionSource};
use crate::content::{perception_to_value, split_fact};
use nexus::{Symbol, SymbolKind, Value, Vocabulary};

/// The owner of every name the kernel defines.
pub const VOCABULARY_OWNER: &str = "animus:core";
/// The version those definitions are taken from: the crate's.
pub const VOCABULARY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The fact the planner supplies from the agent record (spec 10.2): where the agent is. Content reads it like
/// any belief; its predicate is a name the kernel defines.
pub const LOCATION_FACT: &str = "agent.location";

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
    ACTIVITY_STARTED = "activity.started", "activity";
    ACTIVITY_SUSPENDED = "activity.suspended", "activity";
    ACTIVITY_RESUMED = "activity.resumed", "activity";
    ROUTINE_OCCURRENCE_CREATED = "routine.occurrence_created", "routine occurrence";
    INTENT_TIMEOUT = "intent.timeout", "intent";
    GOAL_SELECTED = "goal.selected", "goal";
    PLAN_GENERATED = "plan.generated", "goal";
    ACTION_COOLDOWN = "action.cooldown", "plan step";
    FIDELITY_CHANGED = "fidelity.changed", "fidelity profile";
}

/// The event type logged when an assignment enters `status` (A5.2): `assignment.<status>`.
pub fn assignment_event(status: AssignmentStatus) -> String {
    format!("assignment.{}", status.as_str())
}

/// The messages of the C ABI (spec 16): what `al_receive` accepts and what `al_poll` then returns.
pub mod message {
    pub const AGENT_CREATE: &str = "agent.create";
    pub const AGENT_CREATED: &str = "agent.created";
    pub const AGENT_ID: &str = "agent_id";
    pub const ARCHETYPE: &str = "archetype";
}

fn field(name: &str, kind: &str) -> Value {
    Value::map([("name", name.into()), ("type", kind.into())])
}

/// Every name the kernel itself defines and that content, a host or another part may use, owned by
/// [`VOCABULARY_OWNER`] at [`VOCABULARY_VERSION`].
///
/// - `event`: the types the kernel logs, and the one message `al_poll` returns.
/// - `action`: the one message `al_receive` acts on.
/// - `predicate`: where the agent is, and what the kernel's own sensors teach (the reference `open` sensor and
///   the three an opportunity is described by).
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
    let logged = |correlation: &str| Value::map([("fields", Value::List(vec![field("reason", "text")])), ("correlation", correlation.into())]);
    for (name, correlation) in KERNEL_EVENTS {
        define(SymbolKind::Event, name, logged(correlation));
    }
    for status in AssignmentStatus::ALL {
        define(SymbolKind::Event, &assignment_event(status), logged("assignment"));
    }

    define(
        SymbolKind::Action,
        message::AGENT_CREATE,
        Value::map([("parameters", Value::List(vec![field(message::AGENT_ID, "text"), Value::map([("name", message::ARCHETYPE.into()), ("type", "text".into()), ("optional", true.into())])]))]),
    );
    define(SymbolKind::Event, message::AGENT_CREATED, Value::map([("fields", Value::List(vec![field(message::AGENT_ID, "text")]))]));

    let (_, location) = split_fact(LOCATION_FACT).expect("subject.predicate");
    define(SymbolKind::Predicate, location, Value::map([("fact", LOCATION_FACT.into()), ("type", "text".into())]));
    // A sensor the kernel supplies teaches a fixed predicate. The rule is the definition.
    for rule in std::iter::once(PerceptionRule::reference_open()).chain(crate::life::affordance_perception()) {
        if let PerceptionSource::Literal(Value::Str(predicate)) = &rule.predicate {
            define(SymbolKind::Predicate, predicate, Value::map([("sensor", perception_to_value(&rule))]));
        }
    }
    v
}
