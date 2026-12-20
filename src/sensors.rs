//! Event hooks and compiled sensor operands (spec 8, A9).
use crate::beliefs::{FactTypes, PerceptionRecipients, PerceptionRule, PerceptionSource};
use crate::learning::{LearningRule, Lesson};
use nexus::{Cell, HookKey, KeyMap, Label, TypedEvent, Value, Wire};

struct Path {
    first: Label,
    slot: Option<usize>,
    parts: Vec<String>,
}

pub(crate) struct Sensor {
    pub rule: usize,
    operands: Vec<Option<Path>>,
}

impl Sensor {
    pub fn read(&self, i: usize, event: &TypedEvent, wire: &Wire, projection: &Value) -> Option<Value> {
        let path = self.operands[i].as_ref()?;
        let first = &path.parts[0];
        // Actor aliases are a local projection. Changes are carried outside
        // the row. Neither is a payload slot.
        let value = if first == "agents" || first == nexus::CHANGES_KEY {
            projection.get(first)?.clone()
        } else {
            let cell = match path.slot {
                Some(slot) => event.row.slot(slot),
                None => wire.schemas(|schemas| event.field(path.first, schemas)),
            };
            match cell {
                Cell::Absent => event.row.rest_field(first)?.clone(),
                _ => cell.to_value(&wire.labels().read())?,
            }
        };
        if path.parts.len() == 1 {
            return Some(value);
        }
        path.parts[1..].iter().try_fold(&value, |v, part| v.get(part)).cloned()
    }
}

/// Which of an actor's own records a world event writes when the world commits it (addendum A3, A5.1, A8, A11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Projection {
    Location,
    Relationship,
    Membership,
    Capability,
    Belief,
    Goal,
}

#[derive(Default)]
pub(crate) struct Sensors {
    /// Whether this was compiled for a wire: one made empty reads nothing, and is compiled before it is asked.
    pub ready: bool,
    // Event type, parent holder and repeated records. None if a custom
    // provider uses another schema, in which case projection uses its edge form.
    pub belief_batch: Option<(Label, Label, Label)>,
    /// The projection each event type is read by, for those that have one.
    projected: KeyMap<Label, Projection>,
    /// Every rule read: the perception rules, then the sensors of the learning rules.
    pub rules: Vec<PerceptionRule>,
    learned: Vec<LearningRule>,
    /// What each learning rule does with its evidence, by the rule's id.
    pub lessons: KeyMap<Label, nexus::Shared<Lesson>>,
    code: Vec<Sensor>,
    by_type: KeyMap<HookKey, Vec<usize>>,
    any: Vec<usize>,
    alias_types: nexus::KeySet<Label>,
    alias_all: bool,
    pub ignored: nexus::KeySet<Label>,
}

impl Sensors {
    /// Whether this was compiled from these rules.
    pub fn current(&self, perception: &[PerceptionRule], learning: &[LearningRule]) -> bool {
        self.ready && self.learned == learning && self.rules.len() == perception.len() + learning.len() && self.rules[..perception.len()] == *perception
    }

    pub fn compile(perception: &[PerceptionRule], learning: &[LearningRule], types: &FactTypes, wire: &Wire) -> Self {
        let rules: Vec<PerceptionRule> = perception.iter().chain(learning.iter().map(|l| &l.sensor)).cloned().collect();
        let lessons = wire.labels().write(|space| learning.iter().map(|l| (space.intern(&l.sensor.id), nexus::Shared::new(Lesson::compile(l, types, space)))).collect());
        let mut sensors = Self {
            rules: rules.clone(),
            learned: learning.to_vec(),
            lessons,
            ready: true,
            ..Self::default()
        };
        use crate::vocabulary::world;
        use nexus::FieldType::{Any, Entity, Int, List, String as FreeText, Symbol};
        if wire.declare_rows(nexus::MessageKind::Event, world::BELIEFS_UPDATED, "beliefs", &[
            ("id", FreeText), ("holder", Entity), ("subject", Entity), ("predicate", Symbol),
            ("value", Any), ("confidence", Int), ("sources", List), ("fact", FreeText),
        ]).is_ok() {
            sensors.belief_batch = Some((
                wire.labels().intern(world::BELIEFS_UPDATED),
                wire.labels().intern("holder"),
                wire.labels().intern("beliefs"),
            ));
        }
        for (event_type, projection) in [
            (world::INDIVIDUAL_ARRIVED, Projection::Location),
            (world::RELATIONSHIP_DIMENSION_CHANGED, Projection::Relationship),
            (world::MEMBERSHIP_STARTED, Projection::Membership),
            (world::MEMBERSHIP_ENDED, Projection::Membership),
            (world::AUTHORITY_GRANTED, Projection::Capability),
            (world::AUTHORITY_REVOKED, Projection::Capability),
            (world::BELIEF_UPDATED, Projection::Belief),
            (world::BELIEFS_UPDATED, Projection::Belief),
            (world::GOAL_SET, Projection::Goal),
            (world::GOAL_CANCELLED, Projection::Goal),
            (world::GOAL_COMPLETED, Projection::Goal),
            (world::GOAL_EXPIRED, Projection::Goal),
        ] {
            sensors.projected.insert(wire.labels().intern(event_type), projection);
        }
        let payload = |s: &PerceptionSource| match s {
            PerceptionSource::Payload(p) => Some(p.clone()),
            _ => None,
        };
        for (i, r) in rules.iter().enumerate() {
            let kind = (r.event_type != "*").then(|| wire.labels().intern(&r.event_type));
            let recipients = match &r.recipients {
                PerceptionRecipients::Payload(p) => Some(p.clone()),
                _ => None,
            };
            let paths = [
                payload(&r.subject),
                payload(&r.predicate),
                payload(&r.value),
                r.confidence_from.clone(),
                recipients,
            ];
            let operands: Vec<_> = paths
                .into_iter()
                .chain(r.evidence_fields.iter().cloned().map(Some))
                .map(|path| {
                    let parts: Vec<_> = path?.split('.').map(str::to_owned).collect();
                    let first = wire.labels().intern(&parts[0]);
                    let slot = kind.and_then(|ty| wire.schemas(|s| s.event(ty)?.slot_of(first)));
                    Some(Path { first, slot, parts })
                })
                .collect();
            if r.repeat == crate::beliefs::Repeat::Ignore {
                sensors.ignored.insert(wire.labels().intern(&r.id));
            }
            if operands.iter().flatten().any(|op| op.parts[0] == "agents") {
                match kind {
                    Some(ty) => {
                        sensors.alias_types.insert(ty);
                    }
                    None => sensors.alias_all = true,
                }
            }
            sensors.code.push(Sensor { rule: i, operands });
            if let Some(ty) = kind {
                sensors.by_type.entry(HookKey::event(ty)).or_default().push(i);
            } else {
                sensors.any.push(i);
            }
        }
        // Merge broadcasts once in declaration order, including interleaved
        // wildcards. An unknown event uses just the wildcard list.
        for bucket in sensors.by_type.values_mut() {
            bucket.extend(&sensors.any);
            bucket.sort_unstable();
        }
        sensors
    }

    /// The projection that reads events of this type, if one does.
    pub fn projection(&self, ty: Label) -> Option<Projection> {
        self.projected.get(&ty).copied()
    }

    /// Whether anything reads events of this type: a perception rule, or a projection. An event nothing reads is
    /// perceived by doing nothing, and is never spelt out.
    pub fn reads(&self, ty: Label) -> bool {
        !self.any.is_empty() || self.projected.contains_key(&ty) || self.by_type.contains_key(&HookKey::event(ty))
    }

    pub fn needs_aliases(&self, ty: Label) -> bool {
        self.alias_all || self.alias_types.contains(&ty)
    }

    pub fn for_event(&self, ty: Label) -> impl Iterator<Item = &Sensor> {
        self.by_type.get(&HookKey::event(ty)).unwrap_or(&self.any).iter().map(|i| &self.code[*i])
    }
}
