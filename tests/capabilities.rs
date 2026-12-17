//! Capabilities are the world's when a world is present (NEXUS §7; addendum A3, A8; AUTH-005).
//!
//! `AgentRecord.capabilities` is then a projection: written from the world's committed grants through the
//! provider contract, and changed on the actor's initiative only by asking the world (its own
//! `core:grant_authority` and `core:revoke_authority`, submitted through the same contract). As the relationship
//! summaries are (`tests/memory.rs`). Without a world the list is the kernel's own and nothing touches it.

use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::{AgentRecord, DeploymentMode};
use animus::vocabulary::{event, world};
use nexus::ownership::family;
use nexus::provider::ProjectionPage;
use nexus::{cap, Cursor, DecisionCollector, ErrorCode, Event, Frontier, Intent, Observer, Provider, Receipt, RecordRef, Result, Revision, ServiceDescriptor, SharedQuery, Status, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// A kernel with two actors: `agent:a` is `person:a` in the world, `agent:b` has no world entity of its own.
fn kernel() -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("capabilities", 1));
    let mut a = AgentRecord::new("agent:a", "trader");
    a.world_entity = Some(RecordRef::new("tiny:world", "person", "a").unwrap());
    k.create_agent(a).unwrap();
    k.create_agent(AgentRecord::new("agent:b", "trader")).unwrap();
    k
}

fn caps(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// ---------------------------------------------------------------------------------------- a world reached by contract

/// A world that is neither EDICT nor the reference world, reached only through `nexus::Provider`. It owns the
/// capabilities that decide whether an action is allowed: it takes the world's own `core:grant_authority` and
/// `core:revoke_authority`, and commits the events a world commits for them when the test lets it.
///
/// The shapes are EDICT's: a grant's subject is the event's subject, a revocation names the grant first and the
/// subject last. EDICT's events carry `id` (and `effect`) but not the action granted; this world's also carry
/// `action`, without which no projection could say which capability an actor gained or lost
/// (`a_grant_that_does_not_say_which_action_it_is_about_is_not_guessed`).
#[derive(Clone, Default)]
struct Grants(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    events: Vec<Event>,
    /// grant id -> `(subject, action)` of each allow grant in force.
    grants: BTreeMap<String, (String, String)>,
    /// Commands taken but not yet committed, as `(action type, parameters)`.
    pending: Vec<(String, Value)>,
    submitted: Vec<(String, Value)>,
}

impl Grants {
    fn frontier(&self) -> Frontier {
        let inner = self.0.lock().unwrap();
        Frontier { revision: Revision(format!("r{}", inner.events.len())), cursor: inner.events.len() as u64, tick: 1_000_000 }
    }

    fn commit_event(&self, event_type: &str, subjects: Vec<&str>, payload: Value) {
        let mut inner = self.0.lock().unwrap();
        let seq = inner.events.len() as u64 + 1;
        inner.events.push(Event {
            event_id: format!("tiny:ev:{seq}"),
            source: "tiny:world".into(),
            sequence: seq,
            tick: 1,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: subjects.into_iter().map(str::to_string).collect(),
            payload,
            cause_event_ids: vec![],
            correlation_id: None,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }

    /// The world lets `subject` do `action` (`allow`), bars it (`deny`), or ends the grant (`None`): what
    /// `core:grant_authority` and `core:revoke_authority` do.
    fn set_grant(&self, id: &str, subject: &str, action: &str, effect: Option<&str>) {
        {
            let mut inner = self.0.lock().unwrap();
            match effect {
                Some("allow") => {
                    inner.grants.insert(id.into(), (subject.into(), action.into()));
                }
                _ => {
                    inner.grants.remove(id);
                }
            }
        }
        let effect = effect.unwrap_or("revoked");
        let subjects: Vec<&str> = if effect == "revoked" { vec![id, subject] } else { vec![subject] };
        self.commit_event(
            if effect == "revoked" { world::AUTHORITY_REVOKED } else { world::AUTHORITY_GRANTED },
            subjects,
            Value::map([("id", id.into()), ("action", action.into()), ("effect", effect.into())]),
        );
    }

    /// Commits every command taken since the last commit.
    fn commit(&self) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().pending);
        for (action_type, p) in pending {
            let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            match action_type.as_str() {
                world::GRANT_AUTHORITY => {
                    let id = format!("grant:{}", self.0.lock().unwrap().grants.len() + 1);
                    self.set_grant(&id, &s("subject"), &s("action"), Some(&s("effect")));
                }
                world::REVOKE_AUTHORITY => {
                    let (subject, action) = self.0.lock().unwrap().grants.get(&s("grant")).cloned().unwrap_or_default();
                    self.set_grant(&s("grant"), &subject, &action, None);
                }
                _ => {}
            }
        }
    }

    fn submitted(&self) -> Vec<(String, Value)> {
        self.0.lock().unwrap().submitted.clone()
    }
}

impl Provider for Grants {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![family::CAPABILITIES.into(), family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into(), cap::ACTION_SUBMIT.into(), cap::ACTION_STATUS.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        // No shared query reaches a grant: the committed event is the only word the kernel gets.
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
        if [world::GRANT_AUTHORITY, world::REVOKE_AUTHORITY].contains(&intent.action_type.as_str()) {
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

fn with_world() -> (Grants, AnimusKernel) {
    let world = Grants::default();
    let mut k = kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    (world, k)
}

// --------------------------------------------------------------------------------- capabilities are a projection

#[test]
fn capabilities_follow_the_grants_the_world_commits_to_the_actor() {
    let (world, mut k) = with_world();
    // The world lets a trade, bars a from gathering, lets a stranger and an institution do things.
    world.set_grant("grant:1", "person:a", "trade", Some("allow"));
    world.set_grant("grant:2", "person:a", "gather", Some("deny"));
    world.set_grant("grant:3", "person:x", "trade", Some("allow"));
    world.set_grant("grant:4", "inst:guild", "vote", Some("allow"));
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&["trade"]), "the actor's own grant; a denial, a stranger's and an institution's are not its capability");
    assert!(k.filter_events(Some("agent:a"), Some(event::CAPABILITY_PROJECTED)).iter().any(|e| e.correlation_id == "trade" && e.reason_code == "ALLOW"), "the projection is logged (spec 19)");
    // The world ends the grant: the capability goes with it.
    world.set_grant("grant:1", "person:a", "trade", None);
    k.step(2, 100).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&[]), "and follows the revocation");
    assert!(k.filter_events(Some("agent:a"), Some(event::CAPABILITY_PROJECTED)).iter().any(|e| e.reason_code == "REVOKED"));
    // Capabilities are in the snapshot, as they always were.
    world.set_grant("grant:5", "agent:b", "travel", Some("allow"));
    k.step(3, 100).unwrap();
    assert_eq!(k.agents["agent:b"].capabilities, caps(&["travel"]), "an actor with no world entity is its own subject");
    let snapshot = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("capabilities", 1));
    restored.restore_snapshot(&snapshot).unwrap();
    assert_eq!(restored.agents["agent:b"].capabilities, caps(&["travel"]), "durable");
    assert_eq!(restored.state_hash(), k.state_hash());
}

/// EDICT's `authority.granted` today carries `id` and `effect` and not the action granted, and its
/// `authority.revoked` carries `id` alone. No shared query reaches a grant record. The kernel has no shared way to
/// learn which capability such an event is about, so it writes nothing: it does not guess.
#[test]
fn a_grant_that_does_not_say_which_action_it_is_about_is_not_guessed() {
    let world = Grants::default();
    let mut k = kernel();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    world.commit_event(world::AUTHORITY_GRANTED, vec!["person:a"], Value::map([("id", "grant:9".into()), ("effect", "allow".into())]));
    world.commit_event(world::AUTHORITY_REVOKED, vec!["grant:9", "person:a"], Value::map([("id", "grant:9".into())]));
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&[]), "nothing was written");
    assert!(k.filter_events(Some("agent:a"), Some(event::CAPABILITY_PROJECTED)).is_empty(), "and nothing is logged as projected");
}

// ---------------------------------------------------------------- the world is asked, and the projection follows

#[test]
fn a_capability_grant_is_asked_of_the_world_and_the_projection_follows_its_commit() {
    let (world, mut k) = with_world();
    let r = k.request_capability_grant("tiny:world", "agent:a", "trade", "op:c:1").unwrap();
    assert_eq!(r.status, Status::Queued);
    assert_eq!(
        world.submitted(),
        vec![(world::GRANT_AUTHORITY.into(), Value::map([("subject", "person:a".into()), ("action", "trade".into()), ("effect", "allow".into())]))],
        "the world's own action: an allow of the action to the actor's world entity"
    );
    assert_eq!(k.agents["agent:a"].capabilities, caps(&[]), "a request is not a local copy: the projection waits for the world");
    world.commit();
    k.start().unwrap();
    k.step(1, 100).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&["trade"]), "and follows the commit");

    // Ending a grant is asked of the world by the grant's id, the way the world takes it.
    k.request_capability_revoke("tiny:world", "grant:1", "op:c:2").unwrap();
    assert_eq!(world.submitted()[1], (world::REVOKE_AUTHORITY.into(), Value::map([("grant", "grant:1".into())])));
    assert_eq!(k.agents["agent:a"].capabilities, caps(&["trade"]), "still the world's word until it commits");
    world.commit();
    k.step(2, 100).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&[]));

    // An actor with no world entity is its own subject.
    k.request_capability_grant("tiny:world", "agent:b", "travel", "op:c:3").unwrap();
    assert_eq!(world.submitted()[2].1.get("subject"), Some(&"agent:b".into()));

    // Unknown provider or actor: refused. Observation mode: no state-changing command leaves (V-003).
    assert_eq!(k.request_capability_grant("nowhere", "agent:a", "trade", "op:x").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_capability_grant("tiny:world", "agent:nobody", "trade", "op:y").unwrap_err().code, ErrorCode::UnknownReference);
    assert_eq!(k.request_capability_revoke("nowhere", "grant:1", "op:x2").unwrap_err().code, ErrorCode::UnknownReference);
    k.cfg.deployment_mode = DeploymentMode::Observation;
    assert_eq!(k.request_capability_grant("tiny:world", "agent:a", "trade", "op:z").unwrap_err().code, ErrorCode::NotAuthorised);
    assert_eq!(k.request_capability_revoke("tiny:world", "grant:1", "op:z2").unwrap_err().code, ErrorCode::NotAuthorised);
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
        event_type: world::AUTHORITY_GRANTED.into(),
        actor_id: None,
        subject_ids: vec!["person:a".into()],
        payload: Value::map([("id", "grant:1".into()), ("action", "trade".into()), ("effect", "allow".into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: nexus::provider::PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    DecisionCollector::observe_events(&mut k, &[ev.into()]).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&["trade"]));
}

/// With no world at all the list is the kernel's own: nothing writes it and there is nobody to ask.
#[test]
fn with_no_world_the_list_is_the_kernels_own() {
    let mut k = kernel();
    k.agents.get_mut("agent:a").unwrap().capabilities = caps(&["walk"]);
    k.start().unwrap();
    k.step(3, 100).unwrap();
    assert_eq!(k.agents["agent:a"].capabilities, caps(&["walk"]));
    assert_eq!(k.request_capability_grant("nowhere", "agent:a", "trade", "op:c").unwrap_err().code, ErrorCode::UnknownReference);
}
