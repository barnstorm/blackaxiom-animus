//! Memberships are the world's when a world is present (NEXUS §7; addendum A3, A5.1; AUTH-005).
//!
//! `AgentRecord.memberships` is then a projection: written from the world's committed events through the provider
//! contract, and changed on the actor's initiative only by asking the world (its own `core:add_member` and
//! `core:remove_member`, submitted through the same contract). As the relationship summaries are
//! (`tests/memory.rs`). Without a world the list is the kernel's own and nothing touches it.

use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::{AgentRecord, DeploymentMode};
use animus::vocabulary::{event, world};
use animus::world_provider::{ProviderInfo, WorldSnapshot, WorldProvider};
use nexus::ownership::family;
use nexus::provider::{ProjectionPage, PUBLIC_POLICY, WITNESSED};
use nexus::{cap, Cursor, DecisionCollector, ErrorCode, Event, Frontier, Intent, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, SharedQuery, Status, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// The visibility NEXUS gives an event by who may see it: a change everyone may see is `public`; one only some
/// may see is `witnessed` and names them under `witnesses` (NEXUS §8).
fn visibility_of(visible_to: &Option<BTreeSet<String>>) -> String {
    match visible_to {
        None => PUBLIC_POLICY.to_string(),
        Some(_) => WITNESSED.to_string(),
    }
}

/// The event's payload as a witnessed event carries it: the given fields, and `witnesses` when only some may see it.
fn payload_of(fields: Value, visible_to: &Option<BTreeSet<String>>) -> Value {
    match visible_to {
        None => fields,
        Some(recipients) => {
            let mut m = fields.as_map().cloned().unwrap_or_default();
            m.insert("witnesses".into(), Value::List(recipients.iter().map(|r| Value::from(r.as_str())).collect()));
            Value::Map(m.into())
        }
    }
}

/// A kernel with two actors: `agent:a` is `person:a` in the world, `agent:b` has no world entity of its own.
fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("membership", 1));
    let mut a = AgentRecord::new("agent:a", "trader");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.create_agent(AgentRecord::new("agent:b", "trader")).unwrap();
    k
}

fn members(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// ---------------------------------------------------------------------------------------- a world reached by contract

/// A world that is neither EDICT nor the reference world, reached only through `nexus::Provider`. It owns
/// memberships: it takes the world's own `core:add_member` and `core:remove_member`, and commits the events a
/// world commits for them (`membership.started`, `membership.ended`, in EDICT's shape) when the test lets it.
#[derive(Clone, Default)]
struct Guilds(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    events: Vec<Event>,
    /// individual -> the institutions it is a member of.
    memberships: BTreeMap<String, BTreeSet<String>>,
    /// Commands taken but not yet committed, as `(action type, parameters)`.
    pending: Vec<(String, Value)>,
    submitted: Vec<(String, Value)>,
}

impl Guilds {
    fn frontier(&self) -> Frontier {
        let inner = self.0.lock().unwrap();
        Frontier { revision: Revision(format!("r{}", inner.events.len())), cursor: inner.events.len() as u64, tick: 1_000_000 }
    }

    /// The world commits an event: the shape `membership.started` and `membership.ended` have, with the
    /// institution and the individual as the subjects, in that order, and the membership's id as the payload.
    fn commit_event(&self, event_type: &str, institution: &str, individual: &str) {
        let mut inner = self.0.lock().unwrap();
        let seq = inner.events.len() as u64 + 1;
        inner.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick: 1,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: vec![institution.into(), individual.into()],
            payload: Value::map([("id", format!("membership:{institution}:{individual}").into())]),
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }

    /// The world makes `individual` a member of `institution` (or ends it), as `core:add_member` and
    /// `core:remove_member` do.
    fn set_membership(&self, institution: &str, individual: &str, joined: bool) {
        {
            let mut inner = self.0.lock().unwrap();
            let set = inner.memberships.entry(individual.into()).or_default();
            if joined {
                set.insert(institution.into());
            } else {
                set.remove(institution);
            }
        }
        self.commit_event(if joined { world::MEMBERSHIP_STARTED } else { world::MEMBERSHIP_ENDED }, institution, individual);
    }

    /// Commits every command taken since the last commit.
    fn commit(&self) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().pending);
        for (action_type, p) in pending {
            let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            match action_type.as_str() {
                world::ADD_MEMBER => self.set_membership(&s("institution"), &s("individual"), true),
                world::REMOVE_MEMBER => self.set_membership(&s("institution"), &s("individual"), false),
                _ => {}
            }
        }
    }

    fn submitted(&self) -> Vec<(String, Value)> {
        self.0.lock().unwrap().submitted.clone()
    }
}

impl Provider for Guilds {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![family::MEMBERSHIPS.into(), family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        // No shared query reaches a membership: the committed event is the only word the kernel gets.
        SharedQuery::try_from_value(q)?.expect("a shared query");
        Ok(ProjectionPage { frontier: self.frontier(), items: vec![] })
    }
    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        assert_eq!(scope, nexus::journal::WORLD, "the mock keeps the world journal");
        let (events, next_cursor) = {
            let inner = self.0.lock().unwrap();
            (inner.events.iter().filter(|e| e.sequence > after).take(limit).filter(|e| o.may_read(&e.visibility) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect(), inner.events.len() as u64)
        };
        Ok(nexus::provider::EventPage { events, next_cursor, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        let mut inner = self.0.lock().unwrap();
        inner.submitted.push((intent.action_type.clone(), intent.parameters.clone()));
        if [world::ADD_MEMBER, world::REMOVE_MEMBER].contains(&intent.action_type.as_str()) {
            inner.pending.push((intent.action_type.clone(), intent.parameters.clone()));
            Ok(Receipt::new(&intent.operation_id, Status::Queued))
        } else {
            Ok(Receipt::rejected(&intent.operation_id, &nexus::NexusError::new(ErrorCode::Unsupported, "not taken")))
        }
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        Ok(Receipt::new(operation_id, Status::Queued))
    }
}

fn with_world() -> (Guilds, AnimusKernel) {
    let world = Guilds::default();
    let mut k = kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    (world, k)
}

// --------------------------------------------------------------------------------- memberships are a projection

#[test]
fn memberships_follow_what_the_world_commits_about_the_actor() {
    let (world, mut k) = with_world();
    // The world commits: a joins the guild, a stranger joins the guild, b (its own entity) joins the watch.
    world.set_membership("inst:guild", "person:a", true);
    world.set_membership("inst:guild", "person:x", true);
    world.set_membership("inst:watch", "agent:b", true);
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&["inst:guild"]), "the actor's own membership, as the world committed it");
    assert_eq!(k.agents["agent:b"].memberships, members(&["inst:watch"]), "an actor with no world entity is its own entity");
    assert!(k.filter_events(Some("agent:a"), Some(event::MEMBERSHIP_PROJECTED)).iter().any(|e| e.correlation_id == "inst:guild" && e.reason_code == "STARTED"), "the projection is logged (spec 19)");
    // The projection follows a later change.
    world.set_membership("inst:guild", "person:a", false);
    k.step(2, 100).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&[]), "and follows the ending");
    assert!(k.filter_events(Some("agent:a"), Some(event::MEMBERSHIP_PROJECTED)).iter().any(|e| e.reason_code == "ENDED"));
    // Memberships are in the snapshot, as they always were.
    world.set_membership("inst:guild", "person:a", true);
    k.step(3, 100).unwrap();
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("membership", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(restored.agents["agent:a"].memberships, members(&["inst:guild"]), "durable");
    assert_eq!(restored.state_hash(), k.state_hash());
}

/// A provider that only reports the events a test hands it.
struct Events(Vec<Event>);

impl WorldProvider for Events {
    fn describe(&self) -> ProviderInfo {
        ProviderInfo { id: "world".into(), read_only: true, supports_cancel: false, authority_scopes: vec![family::MEMBERSHIPS.into()] }
    }
    fn snapshot(&self) -> Result<WorldSnapshot> {
        Ok(WorldSnapshot { revision: "0".into(), cursor: 0, watermark: 1_000_000, facts: vec![] })
    }
    fn watermark(&self) -> Tick {
        1_000_000
    }
    fn poll_events(&self, after_cursor: u64, limit: usize) -> Result<Vec<Event>> {
        Ok(self.0.iter().filter(|e| e.sequence > after_cursor).take(limit).cloned().collect())
    }
    fn query(&self, _query: &Value) -> Result<Value> {
        Ok(Value::Null)
    }
    fn validate(&self, _command_type: &str, _params: &Value) -> Result<bool> {
        Ok(true)
    }
    fn submit(&mut self, _command_id: &str, _command_type: &str, _params: &Value) -> Result<Receipt> {
        Err(nexus::NexusError::new(ErrorCode::Unsupported, "read only"))
    }
    fn status(&self, command_id: &str) -> Result<Receipt> {
        Err(nexus::NexusError::new(ErrorCode::UnknownReference, command_id))
    }
    fn boxed_clone(&self) -> Box<dyn WorldProvider> {
        Box::new(Events(self.0.clone()))
    }
}

#[test]
fn a_membership_the_actor_may_not_see_is_not_its_projection() {
    let mut k = kernel();
    let change = |sequence: u64, institution: &str, individual: &str, visible_to: Option<BTreeSet<String>>| Event {
        event_id: format!("world:event:{sequence}"),
        source: "world".into(),
        sequence,
        tick: 1,
        event_type: world::MEMBERSHIP_STARTED.into(),
        actor_id: None,
        subject_ids: vec![institution.into(), individual.into()],
        payload: payload_of(Value::map([("id", format!("membership:{institution}:{individual}").into())]), &visible_to),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: visibility_of(&visible_to),
        schema_version: 1,
    };
    let events = vec![
        change(1, "inst:council", "person:a", Some(BTreeSet::from(["inst:council".to_string()]))),
        change(2, "inst:guild", "person:a", None),
    ];
    k.register_provider(Box::new(Events(events))).unwrap();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&["inst:guild"]), "a concealed membership is not the actor's to learn from; a public one is");
}

// ---------------------------------------------------------------- the world is asked, and the projection follows

#[test]
fn a_membership_is_asked_of_the_world_and_the_projection_follows_its_commit() {
    let (world, mut k) = with_world();
    let r = k.request_membership("tiny:world", "agent:a", "inst:guild", "op:m:1").unwrap();
    assert_eq!(r.status, Status::Queued);
    assert_eq!(
        world.submitted(),
        vec![(world::ADD_MEMBER.into(), Value::map([("institution", "inst:guild".into()), ("individual", "person:a".into())]))],
        "the world's own action, with the actor's world entity"
    );
    assert_eq!(k.agents["agent:a"].memberships, members(&[]), "a request is not a local copy: the projection waits for the world");
    world.commit();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&["inst:guild"]), "and follows the commit");

    // Laying the membership down is asked the same way, and lands the same way.
    k.request_membership_end("tiny:world", "agent:a", "inst:guild", "op:m:2").unwrap();
    assert_eq!(world.submitted()[1], (world::REMOVE_MEMBER.into(), Value::map([("institution", "inst:guild".into()), ("individual", "person:a".into())])));
    assert_eq!(k.agents["agent:a"].memberships, members(&["inst:guild"]), "still the world's word until it commits");
    world.commit();
    k.step(2, 100).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&[]));

    // An actor with no world entity asks under its own id.
    k.request_membership("tiny:world", "agent:b", "inst:watch", "op:m:3").unwrap();
    assert_eq!(world.submitted()[2].1.get("individual"), Some(&"agent:b".into()));

    // Unknown provider or actor: refused. Observation mode: no state-changing command leaves (V-003).
    assert_eq!(k.request_membership("nowhere", "agent:a", "inst:guild", "op:x").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_membership("tiny:world", "agent:nobody", "inst:guild", "op:y").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_membership_end("nowhere", "agent:a", "inst:guild", "op:x2").unwrap_err().code, ErrorCode::UnknownReference);
    k.cfg.deployment_mode = DeploymentMode::Observation;
    assert_eq!(k.request_membership("tiny:world", "agent:a", "inst:guild", "op:z").unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.request_membership_end("tiny:world", "agent:a", "inst:watch", "op:z2").unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(world.submitted().len(), 3, "nothing left in observation mode");
}

// ------------------------------------------------------------- the same-tick profile, and no world at all

/// Without a world of its own, the kernel perceives what the composition delivers at B4 through the contract;
/// the projection is written there as it is from a polled event.
#[test]
fn in_the_same_tick_profile_the_projection_is_written_from_the_events_the_composition_delivers() {
    let mut k = kernel();
    assert!(k.provider_mut("nexus").is_none(), "no world of its own");
    let ev = Event {
        event_id: "edict:ev:1".into(),
        source: "edict:world".into(),
        sequence: 1,
        tick: 1,
        event_type: world::MEMBERSHIP_STARTED.into(),
        actor_id: None,
        subject_ids: vec!["inst:guild".into(), "person:a".into()],
        payload: Value::map([("id", "membership:inst:guild:person:a".into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: nexus::provider::PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    DecisionCollector::observe_events(&mut k, &[ev.into()]).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&["inst:guild"]));
}

/// With no world at all the list is the kernel's own: nothing writes it and there is nobody to ask.
#[test]
fn with_no_world_the_list_is_the_kernels_own() {
    let mut k = kernel();
    k.agents.get_mut("agent:a").unwrap().memberships = members(&["group:home"]);
    k.start().unwrap();
    k.step(3, 100).unwrap();
    assert_eq!(k.agents["agent:a"].memberships, members(&["group:home"]));
    assert_eq!(k.request_membership("nowhere", "agent:a", "inst:guild", "op:m").unwrap_err().code, ErrorCode::UnknownReference);
}
