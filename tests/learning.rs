//! Learning rules declared as content (addendum A8; AN-V032: "Repeated permitted evidence updates the configured
//! estimate within bounds; duplicate or concealed evidence does not").
use animus::types::AgentRecord;
use animus::{AgentPackage, AnimusKernel, LearningRule};
use nexus::provider::{event_readable, EventPage, ProjectionPage, PUBLIC_POLICY};
use nexus::{cap, Cursor, Event, Frontier, Intent, Observer, Provider, Receipt, Result, Revision, ServiceDescriptor, Tick, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

fn v(text: &str) -> Value {
    nexus::json::parse(text).unwrap()
}

/// A world that only publishes events.
#[derive(Clone, Default)]
struct World(Arc<Mutex<Vec<Event>>>);

impl World {
    fn publish(&self, ty: &str, subject: &str, payload: &str, visibility: &str) {
        let sequence = self.0.lock().unwrap().len() as u64 + 1;
        self.repeat(&format!("world:ev:{sequence}"), ty, subject, payload, visibility);
    }
    fn repeat(&self, id: &str, ty: &str, subject: &str, payload: &str, visibility: &str) {
        let mut events = self.0.lock().unwrap();
        let sequence = events.len() as u64 + 1;
        events.push(Event {
            event_id: id.into(), source: "tiny:world".into(), sequence, tick: 0, event_type: ty.into(), actor_id: None,
            subject_ids: vec![subject.into()], payload: v(payload), cause_event_ids: vec![], correlation_id: None,
            visibility: visibility.into(), schema_version: 1,
        });
    }
    fn frontier(&self) -> Frontier {
        let n = self.0.lock().unwrap().len();
        Frontier { revision: Revision(format!("r{n}")), cursor: n as u64, tick: 1_000_000 }
    }
}

impl Provider for World {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("tiny:world", "tiny_world", "1");
        d.authority_scopes = vec![nexus::ownership::family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }
    fn query_at(&self, _f: Option<&Frontier>, _q: &Value, _o: &Observer) -> Result<ProjectionPage> {
        Ok(ProjectionPage { frontier: self.frontier(), items: vec![] })
    }
    fn read_events(&self, _scope: &str, after: Cursor, through: Option<Cursor>, filter: &nexus::EventFilter, o: &Observer, limit: usize) -> Result<EventPage> {
        let all = self.0.lock().unwrap().clone();
        let events = all.iter().filter(|e| e.sequence > after).take(limit).filter(|e| event_readable(e, o) && filter.matches(e) && through.map_or(true, |t| e.sequence <= t)).cloned().map(Into::into).collect();
        Ok(EventPage { events, next_cursor: all.len() as u64, frontier: self.frontier() })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        Ok(Receipt::rejected(&intent.operation_id, &nexus::NexusError::new(nexus::ErrorCode::Unsupported, "not taken")))
    }
    fn status(&self, id: &str) -> Result<Receipt> {
        Err(nexus::NexusError::new(nexus::ErrorCode::UnknownReference, id))
    }
}

fn rule(text: &str) -> LearningRule {
    LearningRule::from_value(&v(text)).unwrap()
}

/// How far a courier is trusted, from deliveries that came or did not.
fn trust() -> LearningRule {
    rule(r#"{"id": "learning:trust", "event_type": "t:delivered", "subject": {"event_subject": true}, "predicate": {"value": "trust"},
        "value": {"payload": "came"}, "recipients": {"payload": "to"}, "rate": 500, "initial": 400, "evidence_fields": ["parcel"]}"#)
}

fn package(rules: Vec<LearningRule>) -> AgentPackage {
    let mut p = AgentPackage::new("pkg:learning", "1", 1);
    p.learning_rules = rules;
    p
}

fn start(p: &AgentPackage) -> (World, AnimusKernel) {
    let mut k = p.instantiate().unwrap();
    for id in ["agent:a", "agent:b"] {
        k.create_agent(AgentRecord::new(id, "t:any")).unwrap();
    }
    let world = World::default();
    k.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    (world, k)
}

fn held(k: &AnimusKernel, who: &str, subject: &str, predicate: &str) -> Option<i64> {
    k.beliefs[who].belief(subject, predicate).and_then(|b| b.value.as_int())
}

fn errors(p: &AgentPackage) -> Vec<String> {
    p.validate().into_iter().filter(|i| i.error).map(|i| i.path).collect()
}

#[test]
fn evidence_moves_the_estimate_of_those_it_reached_and_of_nobody_else() {
    let (world, mut k) = start(&package(vec![trust()]));
    world.publish("t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"], "parcel": "p1"}"#, PUBLIC_POLICY);
    k.step(1, 100).unwrap();
    assert_eq!(held(&k, "agent:a", "c:1", "trust"), Some(700), "half of the way from 400 to 1000");
    assert_eq!(held(&k, "agent:b", "c:1", "trust"), None, "the payload does not name it");
    let b = k.beliefs["agent:a"].belief("c:1", "trust").unwrap();
    let said = |key: &str| b.evidence.get(key).cloned();
    assert_eq!((said("rule"), said("event"), said("parcel")), (Some("learning:trust".into()), Some("world:ev:1".into()), Some("p1".into())));
    assert_eq!((said("from"), said("toward")), (Some(400.into()), Some(1000.into())));
    // Concealed from the actor: the world names it, and does not let it read the event.
    world.publish("t:delivered", "c:1", r#"{"came": false, "to": ["agent:a"]}"#, "policy:secret");
    k.step(2, 100).unwrap();
    assert_eq!(held(&k, "agent:a", "c:1", "trust"), Some(700));
    world.publish("t:delivered", "c:1", r#"{"came": "late", "to": ["agent:a"]}"#, PUBLIC_POLICY);
    world.publish("t:delivered", "c:1", r#"{"came": false, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    k.step(3, 100).unwrap();
    assert_eq!(held(&k, "agent:a", "c:1", "trust"), Some(350), "text is no evidence; false is the lowest");
}

#[test]
fn lessons_of_one_tick_add_up_and_one_event_teaches_once() {
    let (world, mut k) = start(&package(vec![trust()]));
    for _ in 0..2 {
        world.publish("t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    }
    world.repeat("world:ev:2", "t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    k.step(1, 100).unwrap();
    assert_eq!(held(&k, "agent:a", "c:1", "trust"), Some(850), "400, 700, 850, and the repeat is nothing");
    for n in 0..60 {
        world.publish("t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
        k.step(2 + n, 100).unwrap();
        assert!(held(&k, "agent:a", "c:1", "trust").unwrap() <= 1000);
    }
}

/// Everyone one event teaches shares one record of it.
#[test]
fn an_event_that_teaches_many_is_remembered_once() {
    let p = package(vec![trust()]);
    let (world, mut k) = start(&p);
    for _ in 0..2 {
        world.repeat("world:ev:1", "t:delivered", "c:1", r#"{"came": true, "to": ["agent:b", "agent:a"]}"#, PUBLIC_POLICY);
    }
    k.step(1, 100).unwrap();
    assert_eq!((held(&k, "agent:a", "c:1", "trust"), held(&k, "agent:b", "c:1", "trust")), (Some(700), Some(700)));
    let record = &k.adaptation.taught["world:ev:1"]["learning:trust"];
    assert_eq!((k.adaptation.taught.len(), record.actors.len()), (1, 2));
    let mut r = p.instantiate().unwrap();
    r.restore_snapshot(&k.export_snapshot()).unwrap();
    assert_eq!(r.adaptation.taught["world:ev:1"]["learning:trust"].actors.len(), 2);
    r.step(102, 200).unwrap();
    assert!(r.adaptation.taught.is_empty(), "a restored record is forgotten on time too");
}

#[test]
fn evidence_is_remembered_as_long_as_the_rule_says() {
    let (world, mut k) = start(&package(vec![LearningRule { keep_evidence_ticks: 3, ..trust() }]));
    world.publish("t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    k.step(1, 100).unwrap();
    assert_eq!(k.adaptation.taught.len(), 1);
    k.step(3, 100).unwrap();
    assert_eq!(k.adaptation.taught.len(), 1);
    k.step(4, 100).unwrap();
    assert!(k.adaptation.taught.is_empty());
    assert_eq!(held(&k, "agent:a", "c:1", "trust"), Some(700), "what it learned stays");
}

#[test]
fn a_restored_actor_goes_on_from_what_it_learned_and_from_which_events() {
    let p = package(vec![trust()]);
    let (world, mut k) = start(&p);
    world.publish("t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    k.step(1, 100).unwrap();
    let snap = k.export_snapshot();
    let mut r = p.instantiate().unwrap();
    r.restore_snapshot(&snap).unwrap();
    r.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    assert_eq!(r.state_hash(), k.state_hash());
    world.repeat("world:ev:1", "t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    world.publish("t:delivered", "c:1", r#"{"came": false, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    for k in [&mut k, &mut r] {
        k.step(2, 100).unwrap();
        assert_eq!(held(k, "agent:a", "c:1", "trust"), Some(350));
    }
    assert_eq!(r.state_hash(), k.state_hash());
}

/// The observed estimate and the event's duplicate key have independent lifetimes.
#[test]
fn a_private_estimate_fades_across_restore_without_relearning_old_evidence() {
    let mut p = package(vec![trust()]);
    p.belief_decay.push(animus::beliefs::BeliefDecayRule::from_value(&v(
        r#"{"id":"fade:trust","predicate":"trust","per_tick":400,"forget_at":200,"interval_ticks":3}"#,
    )).unwrap());
    let (world, mut live) = start(&p);
    live.cfg.host_writes_state_directly = false;
    let delivered = r#"{"came":true,"to":["agent:a"]}"#;
    world.publish("t:delivered", "c:1", delivered, PUBLIC_POLICY);
    live.step(4, 100).unwrap();
    assert_eq!(live.beliefs["agent:a"].confidence("c:1", "trust"), 600);
    live.step(5, 100).unwrap();

    let mut restored = p.instantiate().unwrap();
    restored.cfg.host_writes_state_directly = false;
    restored.restore_snapshot(&live.export_snapshot()).unwrap();
    restored.register_nexus_provider(Box::new(world.clone()), Observer::unrestricted("animus")).unwrap();
    let mut check = |tick, value, confidence| {
        for k in [&mut live, &mut restored] {
            k.step(tick, 100).unwrap();
            assert_eq!(held(k, "agent:a", "c:1", "trust"), value, "tick {tick}");
            assert_eq!(k.beliefs["agent:a"].confidence("c:1", "trust"), confidence, "tick {tick}");
            assert_eq!(held(k, "agent:b", "c:1", "trust"), None, "tick {tick}");
        }
        assert_eq!(restored.state_hash(), live.state_hash(), "tick {tick}");
    };
    let retry = || world.repeat("world:ev:1", "t:delivered", "c:1", delivered, PUBLIC_POLICY);
    retry();
    world.publish("t:delivered", "c:1", r#"{"came":false,"to":["agent:a","agent:b"]}"#, "policy:secret");
    check(6, Some(700), 600);
    check(7, None, 0);
    retry();
    check(8, None, 0);
    // Fresh evidence starts from 400. A reminder then restarts the interval at tick 10.
    world.publish("t:delivered", "c:1", r#"{"came":false,"to":["agent:a"]}"#, PUBLIC_POLICY);
    check(9, Some(200), 1000);
    world.publish("t:delivered", "c:1", delivered, PUBLIC_POLICY);
    check(10, Some(600), 1000);
    check(12, Some(600), 1000);
    check(13, Some(600), 600);
}

/// Things that happen together become linked, and come apart when they happen apart (Hebbian). How close together
/// counts is how long the first is believed.
#[test]
fn what_happens_together_is_associated() {
    let mut p = package(vec![rule(
        r#"{"id": "learning:bell", "event_type": "t:fed", "subject": {"payload": "near"}, "predicate": {"value": "means_food"}, "value": {"value": true},
            "given": {"{subject}.ringing": true}, "otherwise": 0, "rate": 500}"#,
    )]);
    p.perception_rules.push(animus::content::perception_from_value(&v(r#"{"id": "perception:ring", "event_type": "t:rang", "subject": {"event_subject": true}, "predicate": {"value": "ringing"}, "value": {"value": true}, "expires_after": 2}"#)).unwrap());
    let (world, mut k) = start(&p);
    let fed = || world.publish("t:fed", "dish", r#"{"near": "bell:1"}"#, PUBLIC_POLICY);
    let ring = || world.publish("t:rang", "bell:1", "{}", PUBLIC_POLICY);
    let link = |k: &AnimusKernel| held(k, "agent:a", "bell:1", "means_food");
    ring();
    fed();
    k.step(1, 100).unwrap();
    assert_eq!(link(&k), Some(500), "in one tick, in the order they happened");
    ring();
    k.step(2, 100).unwrap();
    fed();
    k.step(3, 100).unwrap();
    assert_eq!(link(&k), Some(750), "a tick apart is still together");
    fed();
    k.step(10, 100).unwrap();
    assert_eq!(link(&k), Some(375), "fed with no bell: the link weakens");
    // Without `otherwise`, what happens apart teaches nothing.
    p.learning_rules[0].otherwise = None;
    let (world, mut k) = start(&p);
    world.publish("t:fed", "dish", r#"{"near": "bell:1"}"#, PUBLIC_POLICY);
    k.step(1, 100).unwrap();
    assert_eq!(link(&k), None);
}

/// One goal serves every opponent: its weight reads what was learned of whoever another belief names.
#[test]
fn a_goal_weighs_what_was_learned_of_whoever_is_across() {
    let mut p = package(vec![trust()]);
    for (id, terms) in [("goal:guard", r#"[{"input": {"belief": "{agent.across}.trust"}, "weight": -1000}]"#), ("goal:trade", "[]")] {
        p.goals.push(animus::GoalDef::from_value(&v(&format!(r#"{{"id": "{id}", "urgency": {}, "desired_state": {{"agent.done": true}}, "terms": {terms}}}"#, if id == "goal:guard" { 500 } else { 100 }))).unwrap());
    }
    assert_eq!(errors(&p), Vec::<String>::new());
    let (world, mut k) = start(&p);
    let sit = |k: &mut AnimusKernel, who: &str| {
        let tick = k.tick();
        k.beliefs.get_mut("agent:a").unwrap().observe(animus::Observation { recipient: "agent:a".into(), subject: "agent".into(), predicate: "across".into(), value: who.into(), tick, source: "host".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null });
    };
    world.publish("t:delivered", "c:1", r#"{"came": true, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    world.publish("t:delivered", "c:2", r#"{"came": false, "to": ["agent:a"]}"#, PUBLIC_POLICY);
    k.step(1, 100).unwrap();
    for (who, utility) in [("c:1", 500 - 700), ("c:2", 500 - 200), ("c:3", 500)] {
        sit(&mut k, who);
        let goal = k.goals.iter().find(|g| g.id == "goal:guard").unwrap().clone();
        let told = goal.breakdown(&k.agents["agent:a"], &k.beliefs["agent:a"]);
        assert_eq!(told.utility, utility, "{who}: {told:?}");
        let best = k.goals.iter().map(|g| (g.breakdown(&k.agents["agent:a"], &k.beliefs["agent:a"]).utility, g.id.clone())).max().unwrap().1;
        k.agent_mut("agent:a").unwrap().next_decision_tick = 0;
        k.agent_mut("agent:a").unwrap().current_goal = None;
        let next: Tick = k.tick() + 1;
        k.step(next, 100).unwrap();
        assert_eq!(k.agents["agent:a"].current_goal.as_deref(), Some(best.as_str()), "{who}: the compiled goal says what the reference says");
    }
}

#[test]
fn a_rule_is_content_and_a_faulty_one_is_refused_where_it_is_wrong() {
    let p = package(vec![trust()]);
    let again = AgentPackage::from_value(&p.to_value()).unwrap();
    assert_eq!(again.learning_rules, p.learning_rules);
    assert!(!nexus::json::encode(&package(vec![]).to_value()).contains("learning_rules"), "a package without one is written as it was");
    assert_eq!(errors(&p), Vec::<String>::new());
    let fault = |change: fn(&mut LearningRule)| {
        let mut r = trust();
        change(&mut r);
        errors(&package(vec![r]))
    };
    let at = |key: &str| vec![format!("learning_rules/learning:trust/{key}")];
    assert_eq!(fault(|r| r.rate = 0), at("rate"));
    assert_eq!(fault(|r| r.rate = 1001), at("rate"));
    assert_eq!(fault(|r| (r.max, r.initial, r.rate) = (3, 0, 100)), at("rate"), "a step of less than one never moves it");
    assert_eq!(fault(|r| r.initial = 1001), at("initial"));
    assert_eq!(fault(|r| r.otherwise = Some(0)), at("otherwise"));
    assert_eq!(fault(|r| r.keep_evidence_ticks = 0), at("keep_evidence_ticks"));
    assert_eq!(fault(|r| { r.given.insert("ringing".into(), true.into()); }), at("given"));
    assert_eq!(fault(|r| r.sensor.evidence_fields = vec!["from".into()]), at("evidence_fields"));
    assert_eq!(errors(&package(vec![trust(), trust()])).len(), 2, "one id, two rules");
    assert!(LearningRule::from_value(&v(r#"{"id": "x", "event_type": "e", "subject": {"value": "a"}, "predicate": {"value": "b"}, "value": {"value": 1}}"#)).is_err(), "the rate is declared, not guessed");
}
